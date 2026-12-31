// 4thwall check: this PC
// check.ts - every test in the repo. Pull requests run it in parts (.github/workflows/checks.yml).
//
//   bun tools/check.ts [--list] [--rust | --rust-only [--changed=<commit>] | --no-rust]
//   bun tools/check.ts --pre-push <base-sha> <head-sha> [--list] [--no-cache]
//
// `--pre-push` (run by `land`, or by hand before push) derives affected TS tests from the real
// module/cross-process graph and runs only relevant TS lints; `land` owns repository hygiene.
// Successful suite results (and `openark hygiene-check` itself) are reused from
// target/openark-check-cache only for exact input/environment/tool matches; failures never cache.
// Trunk/PR CI keep independent full coverage: full `--no-rust` TS/lints, hygiene, Native CLI
// integration, and path-selected Blood packages/builds/game-files/GPU (see AGENTS.md).
//
// Runs, all in one pool of parallel processes (one per suite, per-suite time printed as each ends):
//   - every `*.test.ts` in the repo (gate/plan.ts finds them; no hand list), one `bun test` each;
//   - every Rust test binary of every Cargo workspace (built once per workspace with
//     `cargo test --no-run --profile fast` + its `test-features`), plus each workspace's doctests;
//     crates marked `test-os` in their Cargo.toml run only on that OS (Linux-only server crates on
//     the Linux runner, Windows-only payload/installer on this PC), and the skip is printed by name;
//   - hygiene-check, tsc (root + ark-render), the prologue and symbol checks, and repo-check;
//     a workspace marked `paused` in its Cargo.toml (replaced by Blood) is left out, and named;
//   - Cargo is skipped by default so Blood workers never fill 16 GB boxes with `target/`;
//     pass `--rust` to include Cargo alongside TS/lints, `--rust-only` for just Cargo, or `--no-rust` (default);
//     `--changed=<commit>` tests only the crates built from what changed since then (what the queue runs on main);
//   - on Linux, a non-test build of each Linux-only server crate the change reaches, so code only tests use
//     fails here and not when the server library is built. Nothing is built or tested on the game host.
// Then the 10 slowest tests. Tests run with a private LOCALAPPDATA/APPDATA/TEMP (gate/run.ts).
import { existsSync, mkdirSync, rmSync } from "node:fs";
import { availableParallelism } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { cargoTestArgs, cargoWorkspaces, changedBetween, changedSince, cleanCheckoutAt, onlyReached, gateOs, linuxCrates, runnableDocExamples, tsTestFiles, type CargoWorkspace } from "./gate/plan.ts";
import { indexRepoGraph, type RepoGraph } from "./gate/affected.ts";
import { createCacheContext, readCachedResult, suiteCacheKey, tsTestFileOf, writeCachedResult, type CacheContext, type CacheKeySpec } from "./gate/cache.ts";
import { recordBuilds } from "./command-perf.ts";
import { bunSuiteCounts, parseLibtest, Pool, sandboxEnv, slowest, type Suite, type SuiteResult } from "./gate/run.ts";

const cwd = fileURLToPath(new URL("../", import.meta.url));

/**
 * New git worktrees have no node_modules, so `tsc` and the tests failed until an agent noticed and
 * ran `bun install` by hand. Install from the lockfile wherever one is missing (root + ark-render).
 */
export function missingDeps(root: string): string[] {
  return [".", "ark-render"].filter((d) => existsSync(path.join(root, d, "bun.lock")) && !existsSync(path.join(root, d, "node_modules")));
}

/** A TS test runs from its package root (the nearest dir with package.json), as `bun test` there would. */
export function packageRoot(root: string, file: string): string {
  for (let d = path.posix.dirname(file); d !== "."; d = path.posix.dirname(d)) {
    if (existsSync(path.join(root, d, "package.json"))) return d;
  }
  return ".";
}

/**
 * repo-check findings about the code in this commit fail the gate; findings about this machine's
 * checkout (unmerged branches, extra worktrees, dirty files) are printed only, so the same commit
 * passes in any worktree.
 */
const CODE_FINDING = /^(doc drift|dumb wait|no LF line endings|missing repeatable check command)/;
export function repoCheckFindings(out: string): { code: string[]; hygiene: string[] } | null {
  const start = out.indexOf("{");
  const end = out.lastIndexOf("}");
  if (start === -1 || end < start) return null;
  try {
    const j = JSON.parse(out.slice(start, end + 1));
    const all: string[] = [...(j.errors ?? []), ...(j.warnings ?? [])];
    return { code: all.filter((m) => CODE_FINDING.test(m)), hygiene: (j.errors ?? []).filter((m: string) => !CODE_FINDING.test(m)) };
  } catch {
    return null;
  }
}

/** Bun's 5 s default is too short for the tests that drive real git/bun processes while cargo builds on every core; 60 s still fails a hang. */
const TS_TEST_TIMEOUT_MS = 60_000;
const SUITE_TIMEOUT_MS = 5 * 60_000;

export function tsSuites(root: string, env: Record<string, string>, junitDir: string): Suite[] {
  return tsTestFiles(root).map((file) => {
    const pkg = packageRoot(root, file);
    const junit = path.join(junitDir, `${file.replace(/[\\/]/g, "_")}.xml`);
    return {
      name: `ts   ${file}`,
      cmd: [process.execPath, "test", `./${path.posix.relative(pkg, file)}`, "--timeout", String(TS_TEST_TIMEOUT_MS), "--reporter=junit", `--reporter-outfile=${junit}`],
      cwd: path.join(root, pkg),
      env,
      timeoutMs: SUITE_TIMEOUT_MS,
      parse: (out) => bunSuiteCounts(junit, out),
    };
  });
}

export function staticSuites(root: string, rust = true): Suite[] {
  const bun = process.execPath;
  const cargo = Bun.which("cargo.exe") ?? Bun.which("cargo") ?? "cargo";
  const suites: Suite[] = [
    { name: "lint hygiene-check", cmd: [bun, "tools/openark.ts", "hygiene-check"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    // Root tools/site typecheck. It caught tools/pack-patcher.ts calling removed variables.
    { name: "lint tsc (root)", cmd: [bun, "x", "tsc", "--noEmit", "-p", "."], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    { name: "lint tsc (ark-render)", cmd: [bun, "x", "tsc", "--noEmit", "-p", "."], cwd: path.join(root, "ark-render"), timeoutMs: SUITE_TIMEOUT_MS },
    // Keep the root workspace and ark-server-net free of clippy rot.
    ...(rust ? [{ name: "lint clippy (workspace)", cmd: [cargo, "clippy", "--workspace", "--profile", "fast", "--lib", "--", "-D", "warnings"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    { name: "lint clippy (ark-server-net)", cmd: [cargo, "clippy", "--manifest-path", "games/evolved/ark-server-net/Cargo.toml", "--profile", "fast", "--lib", "--", "-D", "warnings"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS }] : []),
    // Every hook prologue paired with its symbol; compared with ShooterGame.exe where its PDB exists (skips elsewhere).
    { name: "lint prologues", cmd: [bun, "ark-render/tools/prologues.ts"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    // Every symbol name the payload source writes resolves in ShooterGame.pdb (PDB part skips where there is none).
    { name: "lint symbols", cmd: [bun, "ark-render/tools/symbols.ts"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    // No perf change on by default without a recorded A/B showing the world behaves like stock (Stage 55).
  ];
  const repoCheck = Bun.which("repo-check");
  if (repoCheck && repoCheckRunnable(repoCheck)) {
    suites.push({
      name: "lint repo-check",
      cmd: [repoCheck, "--json", "--no-lost-work", "."],
      cwd: root,
      timeoutMs: SUITE_TIMEOUT_MS,
      parse: (out) => {
        const f = repoCheckFindings(out);
        if (f?.hygiene.length) console.log(`     repo-check (checkout, not failing): ${f.hygiene.join("; ")}`);
        return { pass: 0, fail: f ? f.code.length : 1, skip: 0, times: [] };
      },
    });
  } else console.log("skip lint repo-check (not on PATH here; it lives in ~/4thwall on Jon's PC)");
  // `/// Stock `Class::Function`` tags name real stock symbols, and new or changed Rust that clearly
  // recreates a stock function says which one (.portmap.toml; skips where the private decompile is absent).
  const portmap = Bun.which("portmap");
  if (portmap) suites.push({ name: "lint portmap (stock tags)", cmd: [portmap, "lint", "--changed"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS });
  else console.log("skip lint portmap (not on PATH here; Better Rust Dev installs it on Jon's PC)");
  return suites;
}

/** The non-test build of the Linux-only crates among `workspaces` (`cargo test` builds the test profile, where
 *  code only tests use counts as used; `warnings = deny` catches it in this one). */
export function linuxBuildSuites(root: string, workspaces: CargoWorkspace[], crates = linuxCrates(root)): Suite[] {
  const cargo = Bun.which("cargo.exe") ?? Bun.which("cargo") ?? "cargo";
  const render = workspaces.find((w) => w.dir === "ark-render");
  if (!render || render.skip) return [];
  const names = crates.map((c) => c.name).filter((n) => !render.only || render.only.includes(n));
  if (!names.length) return [];
  return [{ name: `lint linux build (${names.join(" ")})`, cmd: [cargo, "build", "--manifest-path", render.manifest, "--profile", "fast", ...names.flatMap((n) => ["-p", n])], cwd: root, timeoutMs: SUITE_TIMEOUT_MS }];
}

/** A stale host wrapper for an external tool (missing script target) cannot run the check; skip by name. */
function repoCheckRunnable(bin: string): boolean {
  try {
    const r = Bun.spawnSync([bin, "--help"], { stdout: "pipe", stderr: "pipe", timeout: 5000 });
    const out = `${r.stdout?.toString() ?? ""}${r.stderr?.toString() ?? ""}`;
    return !/Cannot find module|MODULE_NOT_FOUND/.test(out);
  } catch {
    return false;
  }
}

/** The Rust lints: clippy, and the Linux-only crates' non-test build. */
export const isRustLint = (s: Suite): boolean => /^lint (clippy|linux build)/.test(s.name);

interface CargoArtifact {
  reason: string;
  manifest_path?: string;
  executable?: string | null;
  profile?: { test: boolean };
  target?: { name: string; kind: string[] };
}

/** Test binaries from `cargo test --no-run --message-format=json` output. */
export function testBinaries(root: string, jsonLines: string): { name: string; exe: string; crateDir: string }[] {
  const out: { name: string; exe: string; crateDir: string }[] = [];
  for (const line of jsonLines.split("\n")) {
    if (!line.startsWith("{")) continue;
    let a: CargoArtifact;
    try {
      a = JSON.parse(line);
    } catch {
      continue;
    }
    if (a.reason !== "compiler-artifact" || !a.executable || !a.profile?.test || !a.manifest_path || !a.target) continue;
    const crateDir = path.dirname(a.manifest_path);
    const rel = path.relative(root, crateDir).replace(/\\/g, "/") || ".";
    out.push({ name: `${rel} ${a.target.kind.join(",")} ${a.target.name}`, exe: a.executable, crateDir });
  }
  return out;
}

// These two loopback probes lost A2S requests during concurrent Windows
// builds. Move just the named tests out of the pool, keeping their original
// deadlines and assertions. A stale selector must fail the gate.
export function splitQueryProbe(suite:Suite): Suite | undefined {
  const test = suite.name==="rust games/evolved/ark-server lib ark_server"
    ? "tests::net_trace_jsonl_and_stock_post_join_smoke_pass"
    : suite.name==="rust ark-render/crates/panel bin ark"
      ? "handover::switch::tests::mock_bidirectional_cpp_to_rust_to_cpp_and_fail_closed_abort" : undefined;
  if (!test) return;
  const cmd=[...suite.cmd,"--exact",test];
  suite.cmd.push("--exact","--skip",test);
  return {...suite,name:suite.name+" (A2S)",cmd,parse:text=>{
    const counts=parseLibtest(text);
    if (counts.pass!==1 || counts.skip || !counts.times.some(t=>t.test===test)) counts.fail=Math.max(1,counts.fail);
    return counts;
  }};
}

/** Builds each workspace's tests (cargo serializes builds on the shared target dir), queueing its binaries as soon as it is built. */
async function cargoLane(root: string, workspaces: CargoWorkspace[], pool: Pool, env: Record<string, string>, onDone: (r: SuiteResult) => void) {
  const cargo = Bun.which("cargo.exe") ?? Bun.which("cargo") ?? "cargo";
  // libtest's per-test times (`--report-time`) sit behind -Z unstable-options; RUSTC_BOOTSTRAP=1 is
  // read by the test binary at run time only (nothing is compiled differently).
  const testEnv = { ...env, RUSTC_BOOTSTRAP: "1", RUST_BACKTRACE: "1" };
  const isolated: Suite[] = [];
  const testThreads = String(Math.max(2, Math.min(4, Math.floor(availableParallelism() / 6))));
  for (const ws of workspaces) {
    if (ws.skip) {
      console.log(`skip rust ${ws.dir} (${ws.skip})`);
      continue;
    }
    for (const e of ws.excluded) console.log(`skip rust ${ws.dir} package ${e.name} (runs on ${e.os.join("/")} only)`);
    const t0 = performance.now();
    const p = Bun.spawn([cargo, ...cargoTestArgs(ws), "--no-run", "--message-format=json-render-diagnostics"], { cwd: root, stdout: "pipe", stderr: "pipe" });
    const [out, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
    const build: SuiteResult = { name: `build ${ws.dir} (cargo test --no-run)`, ok: code === 0, ms: performance.now() - t0, output: err, timedOut: false };
    pool.results.push(build);
    onDone(build);
    if (code !== 0) continue;
    for (const b of testBinaries(root, out)) {
      // The WinHTTP benchmark compares sequential timings, and full_parity_20_clients budgets
      // tick latency. Other tests and concurrent Cargo builds starve them, so each runs alone.
      const benchmark = (process.platform === "win32" && b.name.endsWith(" ark_payload")) || b.name.endsWith(" full_parity_20_clients");
      const suite: Suite = {
        name: `rust ${b.name}`,
        cmd: [b.exe, "--test-threads", benchmark ? "1" : testThreads, "-Z", "unstable-options", "--report-time"],
        cwd: b.crateDir,
        env: { ...testEnv, CARGO_MANIFEST_DIR: b.crateDir },
        timeoutMs: SUITE_TIMEOUT_MS,
        parse: parseLibtest,
      };
      const probe = process.platform === "win32" ? splitQueryProbe(suite) : undefined;
      if (probe) isolated.push(probe);
      if (benchmark) isolated.push(suite);
      else pool.push(suite);
    }
  }
  // Doctests last: they need cargo (and its build lock) again, and every workspace's binaries are already running.
  for (const ws of workspaces.filter((w) => !w.skip)) {
    const examples = runnableDocExamples(root, ws);
    if (!examples.length) {
      console.log(`skip rust ${ws.dir} doctests (no runnable doc example; every fence is ignore/text)`);
      continue;
    }
    pool.push({ name: `rust ${ws.dir} doctests`, cmd: [cargo, ...cargoTestArgs(ws), "--doc"], cwd: root, env: testEnv, timeoutMs: SUITE_TIMEOUT_MS, parse: parseLibtest });
  }
  for (const suite of isolated) {
    await pool.drained();
    pool.push(suite);
  }
}

export function suiteLine(r: SuiteResult): string {
  const c = r.counts;
  // "fail" only where something did: the merge queue quotes the first lines that say it, and "0 fail" hid the real one.
  const counts = c ? `${c.pass} pass${r.ok ? "" : ` / ${c.fail} fail`}${c.skip ? ` / ${c.skip} skipped` : ""}` : r.ok ? "ok" : "failed";
  const shown = r.cached ? (c ? `${counts}, cached` : "cached ok") : counts;
  const line = `${r.ok ? "ok  " : "FAIL"} ${(r.ms / 1000).toFixed(1).padStart(6)} s  ${r.name}  (${r.timedOut ? "TIMED OUT" : shown})`;
  if (r.ok) return line;
  // Name the first failure while other builds run. Keep the full tail
  // at the end too, for ready --json and other consumers of the last lines.
  const clue = r.output.match(/^(?:test .+ \.\.\. FAILED|\(fail\)|(?:.*? )?error(?:\[E\d+\]| TS\d+)?: |thread .* panicked at).*$/m);
  return clue ? line + "  " + clue[0].slice(0, 240) : line;
}

/** Static suites relevant to the changed files (mirrors door.json lint/typecheck `when` rules). */
export function relevantStaticSuites(suites: Suite[], changed: string[]): Suite[] {
  const files = changed.map((f) => f.replaceAll("\\", "/").replace(/^\.\//, ""));
  const any = (re: RegExp) => files.some((f) => re.test(f));
  return suites.filter((s) => {
    switch (s.name) {
      case "lint hygiene-check":
        // land/door runs the repository hygiene gate itself before fast checks; pre-push must
        // not repeat it (and cache reuse should cover the tests/typecheck it owns).
        return false;
      case "lint tsc (root)":
        return files.some((f) => !f.startsWith("ark-render/") && (/\.[tj]sx?$/.test(f) || f === "tsconfig.json" || f === "package.json" || f === "bun.lock"));
      case "lint tsc (ark-render)":
        return files.some((f) => f.startsWith("ark-render/") && (/\.[tj]sx?$/.test(f) || f === "ark-render/tsconfig.json" || f === "ark-render/package.json" || f === "ark-render/bun.lock"));
      case "lint prologues":
      case "lint symbols":
        return any(/^ark-render\/.*\.rs$/) || any(/^ark-render\/tools\/(?:prologues|symbols)[^/]*\.ts$/);
      case "lint repo-check":
        return any(/\.(?:ts|tsx|mts|cts|js|mjs|cjs|rs|blood|md|json|toml|yml|yaml|sh)$/);
      case "lint portmap (stock tags)":
        return any(/\.rs$|Cargo\.(?:toml|lock)$/);
      default:
        return true;
    }
  });
}

function cacheSpecFor(suite: Suite): CacheKeySpec | null {
  if (suite.name.startsWith("ts ")) {
    const testFile = tsTestFileOf(suite);
    return testFile ? { kind: "test", testFile } : null;
  }
  if (suite.name.startsWith("lint ")) return { kind: "repo" };
  return null;
}

export interface PreparedSuiteCache {
  ctx: CacheContext;
  keys: Map<string, string>;
  hits: SuiteResult[];
  queued: Suite[];
}

export function prepareSuiteCache(
  root: string,
  graph: RepoGraph,
  suites: Suite[],
  opts: { enabled?: boolean; env?: Record<string, string | undefined>; cacheDir?: string } = {},
): PreparedSuiteCache {
  const ctx = createCacheContext(root, graph, opts);
  const keys = new Map<string, string>();
  const hits: SuiteResult[] = [];
  const queued: Suite[] = [];
  for (const suite of suites) {
    const spec = cacheSpecFor(suite);
    let key: string | null = null;
    if (ctx.enabled && spec) {
      try {
        key = suiteCacheKey(ctx, suite, spec);
      } catch {
        key = null;
      }
    }
    if (key) {
      keys.set(suite.name, key);
      const hit = readCachedResult(ctx, key, suite);
      if (hit) {
        hits.push(hit);
        continue;
      }
    }
    queued.push(suite);
  }
  return { ctx, keys, hits, queued };
}

export function saveSuiteCache(prepared: PreparedSuiteCache, suites: Suite[], results: SuiteResult[]): void {
  if (!prepared.ctx.enabled) return;
  const byName = new Map(results.map((r) => [r.name, r]));
  for (const suite of suites) {
    const key = prepared.keys.get(suite.name);
    if (!key) continue;
    const result = byName.get(suite.name);
    if (!result || result.cached) continue;
    writeCachedResult(prepared.ctx, key, suite, result);
  }
}

async function runPrePush(root: string, rawArgv: string[]): Promise<number> {
  const idx = rawArgv.indexOf("--pre-push");
  const after = rawArgv.slice(idx + 1);
  const extra: string[] = [...rawArgv.slice(0, idx)];
  const [base, head, ...tail] = after;
  if (!base || !head || base.startsWith("-") || head.startsWith("-")) {
    console.error("check: --pre-push needs <base-sha> <head-sha>");
    return 2;
  }
  const flags = [...extra, ...tail];
  const allowed = new Set(["--list", "--no-cache"]);
  const unknown = flags.filter((f) => !allowed.has(f));
  if (unknown.length) {
    console.error(`check: unknown option(s) for --pre-push: ${unknown.join(" ")}`);
    return 2;
  }
  const listOnly = flags.includes("--list");
  const noCache = flags.includes("--no-cache");
  const checkout = cleanCheckoutAt(root, head);
  if (!checkout.ok) {
    console.error(`check: --pre-push requires the checked-out clean head: ${checkout.detail}`);
    return 2;
  }
  let changed: string[];
  try {
    changed = changedBetween(root, base, head);
  } catch (e) {
    console.error(`check: --pre-push: ${(e as Error).message}`);
    return 2;
  }
  const graph = indexRepoGraph(root);
  const affectedTests = graph.affected(changed);
  const run = new Date().toISOString().replace(/[:.]/g, "-");
  const { env, dir: sandbox } = sandboxEnv(run);
  const junitDir = path.join(sandbox, "junit");
  mkdirSync(junitDir, { recursive: true });
  const tsSuitesAll = tsSuites(root, env, junitDir);
  const affectedSet = new Set(affectedTests);
  const tsSelected = tsSuitesAll.filter((s) => {
    const f = tsTestFileOf(s);
    return Boolean(f && affectedSet.has(f));
  });
  const staticSelected = relevantStaticSuites(staticSuites(root, false), changed);
  const suites = [...staticSelected, ...tsSelected];
  const os = gateOs();
  console.log(`check: pre-push ${changed.length} changed file(s) -> ${affectedTests.length} affected TS test file(s), ${staticSelected.length} lint(s) on ${os}`);
  for (const f of changed) console.log(`  changed ${f}`);
  if (listOnly) {
    for (const s of suites) console.log(`${s.name}: ${s.cmd.join(" ")}  (cwd ${path.relative(root, s.cwd) || "."})`);
    return 0;
  }
  if (!suites.length) {
    console.log("[pre-push] nothing affected; ok");
    rmSync(sandbox, { recursive: true, force: true });
    return 0;
  }
  const t0 = performance.now();
  const print = (r: SuiteResult) => console.log(suiteLine(r));
  const cache = prepareSuiteCache(root, graph, suites, { enabled: !noCache });
  for (const hit of cache.hits) print(hit);
  const pool = new Pool(Math.max(4, Math.min(12, Math.floor(availableParallelism() / 2))), print);
  pool.results.push(...cache.hits);
  pool.push(...cache.queued);
  await pool.drained();
  saveSuiteCache(cache, suites, pool.results);
  const wall = (performance.now() - t0) / 1000;
  const results = pool.results;
  const failed = results.filter((r) => !r.ok);
  for (const f of failed) console.log(`\n---- ${f.name} ----\n${f.output.trim().split("\n").slice(-80).join("\n")}`);
  const pass = results.reduce((a, r) => a + (r.counts?.pass ?? 0), 0);
  const hits = results.filter((r) => r.cached).length;
  console.log(`[pre-push] ${failed.length ? `FAILED ${failed.length}/${results.length}` : `all ${results.length} suites ok`} (${hits} cached) in ${wall.toFixed(1)} s wall; ${pass} tests passed`);
  if (!failed.length) rmSync(sandbox, { recursive: true, force: true });
  return failed.length ? 1 : 0;
}

if (import.meta.main) {
  for (const dir of missingDeps(cwd)) {
    console.log(`check: ${dir}/node_modules missing (new worktree); bun install --frozen-lockfile`);
    const code = await Bun.spawn([process.execPath, "install", "--frozen-lockfile"], { cwd: path.join(cwd, dir), stdout: "inherit", stderr: "inherit" }).exited;
    if (code !== 0) process.exit(code);
  }
  if (process.argv.includes("--pre-push")) {
    process.exit(await runPrePush(cwd, process.argv.slice(2)));
  }
  const os = gateOs();
  const rustOnly = process.argv.includes("--rust-only");
  const rust = (process.argv.includes("--rust") || rustOnly) && !process.argv.includes("--no-rust");
  const all = rust ? cargoWorkspaces(cwd, os) : [];
  const changed = process.argv.find((a) => a.startsWith("--changed="))?.slice("--changed=".length);
  const workspaces = changed ? onlyReached(cwd, all, changedSince(cwd, changed)) : all;
  const reachesRust = workspaces.some((ws) => !ws.skip);
  const run = new Date().toISOString().replace(/[:.]/g, "-");
  const { env, dir: sandbox } = sandboxEnv(run);
  const junitDir = path.join(sandbox, "junit");
  mkdirSync(junitDir, { recursive: true });
  const ts = rustOnly ? [] : tsSuites(cwd, env, junitDir);
  const lints = staticSuites(cwd, rust).filter((s) => !rustOnly || (reachesRust && isRustLint(s)));
  if (os === "linux" && rust) lints.push(...linuxBuildSuites(cwd, workspaces).filter(() => !rustOnly || reachesRust));
  if (process.argv.includes("--list")) {
    for (const s of [...lints, ...ts]) console.log(`${s.name}: ${s.cmd.join(" ")}  (cwd ${path.relative(cwd, s.cwd) || "."})`);
    for (const ws of workspaces) {
      console.log(ws.skip ? `skip rust ${ws.dir}: ${ws.skip}` : `rust ${ws.dir}: cargo ${cargoTestArgs(ws).join(" ")} (each test binary its own suite, then --doc)`);
    }
    process.exit(0);
  }
  console.log(`check: ${ts.length} TS test files, ${workspaces.length} Cargo workspaces, ${lints.length} lints on ${os}; test sandbox ${sandbox}`);
  const t0 = performance.now();
  const print = (r: SuiteResult) => console.log(suiteLine(r));
  // Keep total concurrent threads near hardware cores (each Rust binary runs up to `testThreads`
  // worker threads, so spawning `availableParallelism()` binaries at once oversubscribes by ~10-20x
  // and starves real-time latency tests like `full_parity_20_clients` and loopback WinHTTP benches).
  const pool = new Pool(Math.max(4, Math.min(12, Math.floor(availableParallelism() / 2))), print);
  // Reuse exact successful results for unchanged inputs (manual runs and land pre-push).
  const cacheable = [...lints, ...ts];
  const cache = prepareSuiteCache(cwd, indexRepoGraph(cwd), cacheable, { enabled: !process.argv.includes("--no-cache") });
  for (const hit of cache.hits) print(hit);
  pool.results.push(...cache.hits);
  // Slowest first so they never start last: lints (tsc, repo-check) and the largest TS files.
  pool.push(...cache.queued);
  await cargoLane(cwd, workspaces, pool, env, print);
  await pool.drained();
  saveSuiteCache(cache, cacheable, pool.results);
  const wall = (performance.now() - t0) / 1000;
  const results = pool.results;
  try { recordBuilds(cwd, os, results); }
  catch (e) { console.warn("Could not record local build timings", e); }
  const failed = results.filter((r) => !r.ok);
  for (const f of failed) console.log(`\n---- ${f.name} ----\n${f.output.trim().split("\n").slice(-80).join("\n")}`);
  const sum = (prefix: string) =>
    results.filter((r) => r.name.startsWith(prefix)).reduce((a, r) => ({ suites: a.suites + 1, pass: a.pass + (r.counts?.pass ?? 0), skip: a.skip + (r.counts?.skip ?? 0) }), { suites: 0, pass: 0, skip: 0 });
  const t = sum("ts ");
  const rs = sum("rust ");
  console.log(`\nslowest tests:`);
  for (const s of slowest(results)) console.log(`  ${(s.ms / 1000).toFixed(2).padStart(6)} s  ${s.test}  [${s.suite.replace(/^\w+\s+/, "")}]`);
  console.log(`\ntests passed: ${t.pass} TS in ${t.suites} files, ${rs.pass} Rust in ${rs.suites} binaries/doctest runs (${t.skip + rs.skip} skipped/ignored)`);
  for (const f of failed) console.log(suiteLine(f));
  console.log(`[check] ${failed.length ? `FAILED ${failed.length}/${results.length}` : `all ${results.length} suites ok`} in ${wall.toFixed(1)} s wall on ${os}`);
  if (!failed.length) rmSync(sandbox, { recursive: true, force: true });
  process.exit(failed.length ? 1 : 0);
}

// 4thwall check: this PC
// check.ts - the one offline test gate: every test in the repo, run by `openark ready`, `openark land`
// and GitHub CI (.github/workflows/check.yml runs this same file on Linux).
//
//   bun tools/check.ts [--list]
//
// Runs, all in one pool of parallel processes (one per suite, per-suite time printed as each ends):
//   - every `*.test.ts` in the repo (gate/plan.ts finds them; no hand list), one `bun test` each;
//   - every Rust test binary of every Cargo workspace (built once per workspace with
//     `cargo test --no-run --profile fast` + its `test-features`), plus each workspace's doctests;
//     crates marked `test-os` in their Cargo.toml run only on that OS (Linux-only server crates in
//     CI, Windows-only payload/installer on this PC), and the skip is printed by name;
//   - hygiene-check, tsc (root + ark-render), the prologue and symbol checks, and repo-check;
//   - on Windows, the Linux lane: Linux-only crates changed since origin/main (or the code they share)
//     are tested and fast-built on the box (gate/linux.ts), so a Linux-only bug never waits for CI.
// Then the 10 slowest tests. Tests run with a private LOCALAPPDATA/APPDATA/TEMP (gate/run.ts).
import { existsSync, mkdirSync, rmSync } from "node:fs";
import { availableParallelism } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { cargoTestArgs, cargoWorkspaces, changedSinceMain, gateOs, linuxCrates, linuxCratesTouched, pcTsTestFiles, pcWorkspaces, runnableDocExamples, tsTestFiles, type CargoWorkspace } from "./gate/plan.ts";
import { contentTree, recordPass } from "./gate/pass.ts";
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

export function tsSuites(root: string, env: Record<string, string>, junitDir: string, files: string[] = tsTestFiles(root)): Suite[] {
  return files.map((file) => {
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

// Land tests the proposed main before it pushes. Outside that window an unpushed trunk is a real error.
export function expectedLandExit(code: number, stdout: string, run: string | undefined): boolean {
  if (!run || code !== 1) return false;
  try {
    const { errors } = JSON.parse(stdout);
    return Array.isArray(errors) && errors.length === 1 && typeof errors[0] === "string" &&
      /^unpushed trunk: local main is [1-9]\d* commits? ahead of origin\/main\b/.test(errors[0]);
  } catch {
    return false;
  }
}

export function staticSuites(root: string): Suite[] {
  const bun = process.execPath;
  const cargo = Bun.which("cargo.exe") ?? Bun.which("cargo") ?? "cargo";
  const suites: Suite[] = [
    { name: "lint hygiene-check", cmd: [bun, "tools/openark.ts", "hygiene-check"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    // Root tools/site typecheck. It caught tools/pack-patcher.ts calling removed variables.
    { name: "lint tsc (root)", cmd: [bun, "x", "tsc", "--noEmit", "-p", "."], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    { name: "lint tsc (ark-render)", cmd: [bun, "x", "tsc", "--noEmit", "-p", "."], cwd: path.join(root, "ark-render"), timeoutMs: SUITE_TIMEOUT_MS },
    // Keep pure-Rust ark-server, ark-server-net, and root workspace free of clippy rot.
    { name: "lint clippy (workspace)", cmd: [cargo, "clippy", "--workspace", "--profile", "fast", "--lib", "--", "-D", "warnings"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    { name: "lint clippy (ark-server-net)", cmd: [cargo, "clippy", "--manifest-path", "games/evolved/ark-server-net/Cargo.toml", "--profile", "fast", "--lib", "--", "-D", "warnings"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    { name: "lint clippy (ark-server)", cmd: [cargo, "clippy", "--manifest-path", "games/evolved/ark-server/Cargo.toml", "--profile", "fast", "--lib", "--", "-D", "warnings"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    // Every hook prologue paired with its symbol; compared with ShooterGame.exe where its PDB exists (skips elsewhere).
    { name: "lint prologues", cmd: [bun, "ark-render/tools/prologues.ts"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    // Every symbol name the payload source writes resolves in ShooterGame.pdb (PDB part skips where there is none).
    { name: "lint symbols", cmd: [bun, "ark-render/tools/symbols.ts"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    // Every stock RPC param, struct schema, and outbound call site checked against ShooterGame.pdb (PDB part skips elsewhere).
    { name: "lint wire-pdb", cmd: [bun, "tools/wire-pdb-lint.ts"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
    // No perf change on by default without a recorded A/B showing the world behaves like stock (Stage 55).
    { name: "lint parity gate", cmd: [bun, "tools/parity/gate.ts"], cwd: root, timeoutMs: SUITE_TIMEOUT_MS },
  ];
  const repoCheck = Bun.which("repo-check");
  if (repoCheck) {
    suites.push({
      name: "lint repo-check",
      cmd: [repoCheck, "--json", "--no-lost-work", "."],
      expectedExit: (code, out) => expectedLandExit(code, out, process.env.OPENARK_VERIFYING_LAND),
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

/** `vps test` plus one fast build per crate on a shared box; a cold box workspace builds from scratch. */
const LINUX_LANE_TIMEOUT_MS = 20 * 60_000;

/** The Linux lane as a suite (gate/linux.ts), for the crates a Windows gate can't build. */
export function linuxSuite(root: string, crates: string[]): Suite {
  return { name: `linux ${crates.join(" ")} on the box (vps test + fast build)`, cmd: [process.execPath, "tools/gate/linux.ts", ...crates], cwd: root, timeoutMs: LINUX_LANE_TIMEOUT_MS };
}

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

/**
 * Tests that assert a wall-clock deadline run in the serial lane: after the parallel pool drains, one suite at a
 * time with one test thread, on every OS, every run. In the pool ~12 suites share the cores and these missed their
 * deadlines only because the gate starved them (Dec 20-21: run after run went red on a different few). A whole
 * binary when all its tests are timed; otherwise just the named tests, which its pooled run then skips. No retry:
 * a deadline that fails in the serial lane fails the gate. A name that matches no test fails it too.
 */
export const SERIAL_LANE: { suite: string; tests?: string[]; why: string }[] = [
  { suite: "rust games/evolved/ark-server test full_parity_20_clients", why: "20-client stress < 5 s: 14.6 s pooled, 3.75 s alone (Dec 21)" },
  { suite: "rust games/evolved/ark-server test live_world_sync_e2e", why: "world sync + UDP round trip: 14.8 s pooled, 1.3 s alone" },
  { suite: "rust games/evolved/ark-native-diag test oracles_e2e", why: "two diff oracles < 10 ms each: 2.4 s pooled, 0.19 s alone" },
  { suite: "rust games/evolved/ark-server-net test wire_proxy_diff", why: "loopback relay with receive deadlines" },
  {
    suite: "rust games/evolved/ark-server lib ark_server",
    tests: ["tests::net_trace_jsonl_and_stock_post_join_smoke_pass", "tests::standby_gate_go_reloads_delta_and_abort_never_binds_ports"],
    why: "loopback A2S probes with a 2 s receive timeout",
  },
  { suite: "rust ark-render/crates/panel bin ark", tests: ["handover::switch::tests::mock_bidirectional_cpp_to_rust_to_cpp_and_fail_closed_abort"], why: "loopback A2S probe" },
];

/** `--test-threads <n>` in a libtest command set to `n` (libtest refuses the flag twice). */
function withThreads(cmd: string[], n: string): string[] {
  const i = cmd.indexOf("--test-threads");
  return i < 0 ? [...cmd, "--test-threads", n] : [...cmd.slice(0, i + 1), n, ...cmd.slice(i + 2)];
}

/**
 * The serial-lane part of a Rust suite, or undefined when none of it is timed. For named tests the pooled `suite`
 * is changed in place to skip them; `whole` means the entire suite moved to the lane (do not pool it).
 */
export function splitSerial(suite: Suite): { serial: Suite; whole: boolean } | undefined {
  const entry = SERIAL_LANE.find((e) => e.suite === suite.name);
  if (!entry) return;
  if (!entry.tests) return { serial: { ...suite, name: `${suite.name} (serial)`, cmd: withThreads(suite.cmd, "1") }, whole: true };
  const tests = entry.tests;
  const serial: Suite = {
    ...suite,
    name: `${suite.name} (serial: ${tests.length === 1 ? tests[0] : `${tests.length} timed tests`})`,
    cmd: [...withThreads(suite.cmd, "1"), "--exact", ...tests],
    parse: (text) => {
      const c = parseLibtest(text);
      // Every named test ran and passed; a stale name (filtered to nothing) or an ignored one fails the gate.
      if (c.pass !== tests.length || c.skip || !tests.every((t) => c.times.some((x) => x.test === t))) c.fail = Math.max(1, c.fail);
      return c;
    },
  };
  suite.cmd.push("--exact", ...tests.flatMap((t) => ["--skip", t]));
  return { serial, whole: false };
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
      // The WinHTTP benchmark compares sequential timings. Other tests and
      // concurrent Cargo builds can starve just one half of the measurement.
      const benchmark = process.platform === "win32" && b.name.endsWith(" ark_payload");
      const suite: Suite = {
        name: `rust ${b.name}`,
        cmd: [b.exe, "--test-threads", benchmark ? "1" : testThreads, "-Z", "unstable-options", "--report-time"],
        cwd: b.crateDir,
        env: { ...testEnv, CARGO_MANIFEST_DIR: b.crateDir },
        timeoutMs: SUITE_TIMEOUT_MS,
        parse: parseLibtest,
      };
      const lane = splitSerial(suite);
      if (lane) isolated.push(lane.serial);
      if (benchmark) isolated.push(suite);
      else if (!lane?.whole) pool.push(suite);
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
  const counts = c ? `${c.pass} pass / ${c.fail} fail${c.skip ? ` / ${c.skip} skipped` : ""}` : r.ok ? "ok" : "failed";
  const line = `${r.ok ? "ok  " : "FAIL"} ${(r.ms / 1000).toFixed(1).padStart(6)} s  ${r.name}  (${r.timedOut ? "TIMED OUT" : counts})`;
  if (r.ok) return line;
  // Name the first failure while other builds run. Keep the full tail
  // at the end too, for ready --json and other consumers of the last lines.
  const clue = r.output.match(/^(?:test .+ \.\.\. FAILED|\(fail\)|(?:.*? )?error(?:\[E\d+\]| TS\d+)?: |thread .* panicked at).*$/m);
  return clue ? line + "  " + clue[0].slice(0, 240) : line;
}

/** Lints only this PC can run (ShooterGame.pdb, PC-only tools): the PC part runs them, the Linux part skips them. */
export const PC_LINTS = ["lint prologues", "lint symbols", "lint wire-pdb", "lint repo-check", "lint portmap (stock tags)"];

/**
 * On Jon's PC the gate runs through compute (gate/compute.ts), which queues PC work for a PC slot under its Job Object
 * ceiling and sends the rest to the Linux boxes. Dec 21: six workers' gates started on the PC directly, outside compute,
 * and each ran 30+ min at 99% CPU. True when this run must hand itself to compute instead of starting any suite here.
 */
export function mustRouteThroughCompute(platform: string, env: Record<string, string | undefined>, hasCompute: boolean, argv: string[]): boolean {
  return platform === "win32" && hasCompute && !env.COMPUTE_JOB_ID && !argv.includes("--list");
}

if (import.meta.main) {
  const env0 = process.env;
  if (mustRouteThroughCompute(process.platform, env0, Boolean(env0.OPENARK_COMPUTE || Bun.which("compute")), process.argv)) {
    // A direct `bun tools/check.ts` / `bun run check` / `openark check` on the PC: the same gate, routed.
    console.log("check: on this PC the gate runs through compute (Linux part on a Linux box, PC part queued for a PC slot): bun tools/gate/compute.ts");
    const code = await Bun.spawn([process.execPath, path.join(cwd, "tools", "gate", "compute.ts"), ...process.argv.slice(2).filter((a) => a === "--json")], { cwd, stdout: "inherit", stderr: "inherit", stdin: "ignore" }).exited;
    process.exit(code);
  }
  const part = process.argv.includes("--part") ? process.argv[process.argv.indexOf("--part") + 1] : "all";
  if (part !== "all" && part !== "pc") {
    console.error(`check: --part ${part}: only "pc" (the Linux part is a plain run on a Linux box)`);
    process.exit(2);
  }
  const pcPart = part === "pc";
  if (pcPart && gateOs() !== "windows") {
    console.error("check: --part pc runs on the Windows PC only");
    process.exit(2);
  }
  for (const dir of missingDeps(cwd)) {
    console.log(`check: ${dir}/node_modules missing (new worktree); bun install --frozen-lockfile`);
    const code = await Bun.spawn([process.execPath, "install", "--frozen-lockfile"], { cwd: path.join(cwd, dir), stdout: "inherit", stderr: "inherit" }).exited;
    if (code !== 0) process.exit(code);
  }
  const os = gateOs();
  const workspaces = pcPart ? pcWorkspaces(cwd) : cargoWorkspaces(cwd, os);
  const run = new Date().toISOString().replace(/[:.]/g, "-");
  const { env, dir: sandbox } = sandboxEnv(run);
  const junitDir = path.join(sandbox, "junit");
  mkdirSync(junitDir, { recursive: true });
  const ts = tsSuites(cwd, env, junitDir, pcPart ? pcTsTestFiles(cwd) : tsTestFiles(cwd));
  const lints = staticSuites(cwd).filter((s) => !pcPart || PC_LINTS.includes(s.name));
  if (os === "windows" && !pcPart) {
    const linux = linuxCratesTouched(linuxCrates(cwd), changedSinceMain(cwd), cwd).map((c) => c.name);
    if (linux.length) lints.push(linuxSuite(cwd, linux));
    else console.log("skip linux lane (no Linux-only crate, nor the code they share, changed since origin/main)");
  }
  if (process.argv.includes("--list")) {
    for (const s of [...lints, ...ts]) console.log(`${s.name}: ${s.cmd.join(" ")}  (cwd ${path.relative(cwd, s.cwd) || "."})`);
    for (const ws of workspaces) {
      console.log(ws.skip ? `skip rust ${ws.dir}: ${ws.skip}` : `rust ${ws.dir}: cargo ${cargoTestArgs(ws).join(" ")} (each test binary its own suite, then --doc)`);
    }
    process.exit(0);
  }
  console.log(`check${pcPart ? " (PC part: what a Linux box cannot run)" : ""}: ${ts.length} TS test files, ${workspaces.filter((w) => !w.skip).length} Cargo workspaces, ${lints.length} lints on ${os}; test sandbox ${sandbox}`);
  const t0 = performance.now();
  // What this run tests; recorded on a pass only if nothing changed on disk meanwhile.
  const treeAtStart = contentTree(cwd);
  const print = (r: SuiteResult) => console.log(suiteLine(r));
  // Keep total concurrent threads near hardware cores (each Rust binary runs up to `testThreads`
  // worker threads, so spawning `availableParallelism()` binaries at once oversubscribes by ~10-20x
  // and starves real-time latency tests like `full_parity_20_clients` and loopback WinHTTP benches).
  const pool = new Pool(Math.max(4, Math.min(12, Math.floor(availableParallelism() / 2))), print);
  // Slowest first so they never start last: lints (tsc, repo-check) and the largest TS files.
  pool.push(...lints, ...ts);
  await cargoLane(cwd, workspaces, pool, env, print);
  await pool.drained();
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
  if (!failed.length) {
    rmSync(sandbox, { recursive: true, force: true });
    const tree = contentTree(cwd);
    // The PC part alone is half a gate: gate/compute.ts records the pass once both parts passed on this tree.
    if (pcPart) console.log(`[check] PC part passed on tree ${tree?.slice(0, 12) ?? "?"}`);
    else if (tree && tree === treeAtStart) {
      const head = Bun.spawnSync(["git", "rev-parse", "HEAD"], { cwd }).stdout.toString().trim();
      recordPass(cwd, { tree, os, head, at: new Date().toISOString(), wallS: Math.round(wall) });
      console.log(`next: openark ready (commit first; it reuses this pass while the tree stays ${tree.slice(0, 12)})`);
    } else if (treeAtStart) console.log("next: files changed during this run, so `openark ready` runs the gate again");
  }
  process.exit(failed.length ? 1 : 0);
}

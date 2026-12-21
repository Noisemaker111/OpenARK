// `openark parity`: A/B a performance change against stock on testmaps booted from one save copy.
//   openark parity list                      cases and what the gate needs
//   openark parity run <case> [<case>...] [--map TheIsland] [--empty 60] [--route 240] [--seed 1] [--libs <dir>] [--host <ssh>] [--keep] [--background]
//   openark parity run --engine-b rust [--maps TheIsland,Gen2,...]   concurrent multi-map batch, one scoreboard
//   openark parity run --engine-b rust --save-stock-baseline <dir>   live run that also saves Stock ground truth (<dir>/<map>.json)
//   openark parity run --engine-b rust --against-baseline <dir> [--fast-rust]  Rust-only replay vs the saved trace (debug only, never a record)
//   openark parity status [<id>]             concurrent runs on the box (state, pinned CPUs, last lines); collects finished runs
//   openark parity wait <id>                 follows a run to its end, collects it, ends with one PARITY line
//   openark parity collect <id>              copies a finished run's records into tools/parity/records/
//   openark parity down <id>                 stops a run; its testmaps are torn down and CPU pins released
//   openark parity diff [--exact] <a.jsonl> <b.jsonl>  compare probes or check every Rust sample for drift
//   openark parity explain <report> [--diag <jsonl>] [--json]  group Stock-vs-Rust diffs by subsystem
//   openark parity gate [--release]          the check.ts / app-release gate
// A run: this PC resolves the cases, hashes the code they cover and builds this checkout's arkfix +
// livemods on the box; then the run itself (box.ts, bundled) starts immediately under systemd-run
// with zero lease queue wait (spilling off-box to ARK_PARITY_OVERFLOW_HOSTS when the game host's RAM/CPUs
// are full). On the box: cases sharing an identical stock baseline share one stock testmap, independent
// waves execute concurrently on disjoint pinned CPU cores (`AllowedCPUs=`), measuring per-process
// CPU-s + per-unit cgroup PSI + RSS + world parity; then testmaps tear down and CPU pins release.
import { spawn } from "node:child_process";
import { flag } from "../openark-shared.ts";
import { createHash, randomBytes } from "node:crypto";
import { appendFileSync, closeSync, copyFileSync, existsSync, mkdirSync, openSync, readdirSync, readFileSync, rmSync, watch, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { pidAlive } from "../lock.ts";
import { refuseLiveHost } from "../../ark-render/tools/lib/env.ts";
import { SSH_HOST } from "../../ark-render/tools/lib/ssh.ts";
import { buildServerLibs, type ServerBuild } from "../../ark-render/tools/vps/live.ts";
import { arkfixBits, cases, findCase, hex, ROOT, STOCK_TICK, type Side } from "./cases.ts";
import { compare, verdictTable } from "./diff.ts";
import { gateText, parityGate } from "./gate.ts";
import { codeHash, HASH_V } from "./ledger.ts";
import { parityExplain } from "./parity.ts";
import { exactProbeDiff } from "./exact.ts";
import { parseProbe } from "./probe.ts";
import { boxStatus, type CollectResult, collect, collected, down, follow, launch, OUT, owner, parityBuildEnv, selectParityHost } from "./remote.ts";
import {
  BASELINE_REPLAY_HEADER,
  buildRustServerOffBox,
  DEFAULT_RUST_PARITY_HOST,
  hasRustSide,
  parseBaselineArgs,
  parseEngineB,
  type ParityRunPlan,
  readStockBaseline,
  resolveHostServerLibs,
  RUST_ENGINE_BIN,
  stockBaselineReportName,
  uploadRustBinary,
  validateStockBaseline,
  writeStockBaseline,
} from "./rust-engine.ts";
import { bootReclaims, bootReclaimWaitS, groupByBaseline, type PlanSide, runDir, unitOf } from "./steps.ts";

// The steps moved to steps.ts (shared with the box driver); tests and tools import them from here too.
export * from "./steps.ts";

/** Explain the final structure total without changing the gate. A partial
 * histogram must never turn an omitted class into a zero count. */
export function structureBreakdown(a: unknown, b: unknown) {
  function read(value: unknown) {
    const row = value as {structures?:number; structure_classes?:Record<string,number>} | undefined;
    const counts = row?.structure_classes;
    if (!counts || typeof counts !== "object" || Array.isArray(counts)) return;
    const entries = Object.entries(counts);
    if (!entries.every(([name,n])=>name && Number.isSafeInteger(n) && n>=0) ||
        entries.reduce((sum,[,n])=>sum+n,0)!==row.structures) return;
    return new Map(entries);
  }
  const left=read(a),right=read(b);
  if (!left || !right) return;
  return [...new Set([...left.keys(),...right.keys()])].sort().flatMap(name=>{
    const first=left.get(name)??0, second=right.get(name)??0;
    return first===second ? [] : [{name,first,second,delta:second-first}];
  });
}

/** Case ids in `run` args: everything that is not a flag or a flag's value (incl. `--engine-b`, `--rust-bin`, `--report-out`). */
export function caseArgs(rest: string[]): string[] {
  const valued = new Set(["--map", "--maps", "--empty", "--route", "--seed", "--libs", "--host", "--mods", "--engine-b", "--rust-bin", "--report-out", "--save-stock-baseline", "--against-baseline"]);
  return rest.filter((x, i) => !x.startsWith("--") && !valued.has(rest[i - 1] ?? ""));
}

/** `--maps Map1,Map2,...` from CLI args: trimmed, de-duplicated, order-preserving; `[]` when absent. */
export function parseMaps(args: string[]): string[] {
  const i = args.indexOf("--maps");
  if (i < 0) return [];
  const raw = (args[i + 1] ?? "").trim();
  if (!raw || raw.startsWith("--")) throw new Error("--maps needs a comma-separated map list (e.g. --maps TheIsland,Gen2)");
  const maps = [...new Set(raw.split(",").map((s) => s.trim()).filter(Boolean))];
  if (!maps.length) throw new Error("--maps needs at least one map name");
  return maps;
}

function stripValuedFlag(args: string[], name: string): string[] {
  const out: string[] = [];
  for (let i = 0; i < args.length; i++) {
    if (args[i] === name) {
      i++;
      continue;
    }
    out.push(args[i]!);
  }
  return out;
}

export interface MapBatchRow {
  map: string;
  id: string;
  ok: boolean;
  detail: string;
}

/** The one compact scoreboard a `--maps` batch prints on exit. */
export function formatMapsScoreboard(rows: MapBatchRow[]): string {
  const lines = ["maps scoreboard:", `  ${"map".padEnd(20)} ${"run".padEnd(10)} status detail`];
  for (const r of rows) lines.push(`  ${r.map.padEnd(20)} ${r.id.padEnd(10)} ${r.ok ? "PASS" : "FAIL"}   ${r.detail}`);
  const passed = rows.filter((r) => r.ok).length;
  lines.push(`${passed}/${rows.length} map(s) passed`);
  return lines.join("\n");
}

/** Runs one plan per map concurrently (the box claim allocator keeps CPUs disjoint) and collects rows in plan order. */
export async function runMapsBatch(
  plans: ParityRunPlan[],
  launchOne: (plan: ParityRunPlan) => Promise<{ ok: boolean; detail: string }>,
): Promise<MapBatchRow[]> {
  return await Promise.all(
    plans.map(async (plan) => {
      try {
        const r = await launchOne(plan);
        return { map: plan.map, id: plan.id, ok: r.ok, detail: r.detail };
      } catch (e) {
        return { map: plan.map, id: plan.id, ok: false, detail: (e instanceof Error ? e.message : String(e)).split("\n")[0]! };
      }
    }),
  );
}

/** Files a collected `stock-baseline-<map>.json` report as `<dir>/<map>.json` (never the official records dir). */
export function copyStockBaselineReport(reportPath: string, dir: string, map: string): string {
  if (!existsSync(reportPath)) throw new Error(`no stock baseline report at ${reportPath}; the live run did not save one`);
  const baseline = validateStockBaseline(JSON.parse(readFileSync(reportPath, "utf8")) as unknown, map);
  return writeStockBaseline(dir, map, baseline);
}

const DONE_STATES = new Set(["done", "failed", "stopped"]);

/** Collision-free 6-char run id so two `parity run` calls started in the same millisecond never collide. */
export function newRunId(): string {
  return `${Date.now().toString(36).slice(-4)}${randomBytes(2).toString("hex").slice(0, 2)}`;
}

/** The cases resolved on this PC (masks, code hashes, boot reclaim); the build is filled in later. */
export function planRun(ids: string[], args: string[], quiet = false): ParityRunPlan {
  const engineB = parseEngineB(args);
  const resolvedIds = ids.length ? ids : engineB === "rust" ? ["rust-vs-stock"] : [];
  if (!resolvedIds.length) throw new Error("openark parity run <case> [<case>...]: name at least one case (openark parity list)");
  const list = resolvedIds.map(findCase);
  const useRust = engineB === "rust" || list.some((c) => c.b.engine === "rust");
  if (useRust && list.length !== 1) {
    throw new Error("--engine-b rust runs one comparison case at a time (e.g. openark parity run --engine-b rust --map TheIsland)");
  }
  const baselineArgs = parseBaselineArgs(args);
  if ((baselineArgs.saveDir || baselineArgs.againstDir) && !useRust) {
    throw new Error("--save-stock-baseline / --against-baseline are Rust-baseline flags: pass --engine-b rust");
  }
  const mapName = flag(args, "--map", "TheIsland");
  const baseline = baselineArgs.againstDir ? readStockBaseline(baselineArgs.againstDir, mapName) : undefined;
  if (baseline && !quiet) console.log(BASELINE_REPLAY_HEADER);
  const bits = arkfixBits();
  const side = (s: Side): PlanSide => ({ mask: hex(s.mask), idle: s.idle, ...(s.tick ? { tick: s.tick } : {}), ...(s.freezeWild ? { freeze_wild: true as const } : {}), reclaims: bootReclaims(s.mask, bits) });
  const commit = Bun.spawnSync(["git", "rev-parse", "--short", "HEAD"], { cwd: ROOT }).stdout.toString().trim();
  const id = newRunId();
  const modsIdx = args.indexOf("--mods");
  const modsRaw = modsIdx >= 0 ? (args[modsIdx + 1] ?? "").trim() : undefined;
  const mods = modsRaw === undefined ? undefined : /^(none|off|-)$/i.test(modsRaw) ? "" : modsRaw;
  const plan: ParityRunPlan = {
    id,
    at: new Date().toISOString(),
    commit,
    owner: owner(),
    map: mapName,
    empty: baseline && !args.includes("--empty") ? baseline.seconds.empty : Number(flag(args, "--empty", "60")),
    route: baseline && !args.includes("--route") ? baseline.seconds.route : Number(flag(args, "--route", "240")),
    seed: baseline && !args.includes("--seed") ? baseline.seed : Number(flag(args, "--seed", "1")),
    keep: args.includes("--keep"),
    build: { arkfix: "", livemods: "", hashes: { arkfix: "", livemods: "" } },
    waitS: bootReclaimWaitS(),
    hash_v: HASH_V,
    cases: list.map((c) => ({
      id: c.id,
      says: c.says,
      expect: useRust ? "measure" : c.expect,
      ...(c.bits ? { bits: c.bits } : {}),
      code_hash: codeHash(c.covers),
      a: useRust ? { ...side(c.a), mask: "0", idle: 0, tick: c.a.tick ?? STOCK_TICK, reclaims: false } : side(c.a),
      b: useRust ? { ...side(c.b), mask: "0", idle: 0, tick: c.b.tick ?? STOCK_TICK, reclaims: false } : side(c.b),
    })),
    ...(useRust
      ? {
          rust: {
            binary: `${runDir(id)}/${RUST_ENGINE_BIN}`,
            sha256: "",
            size_bytes: 0,
            place: "",
            build_ms: 0,
            engine_b: "rust" as const,
            tick_hz: list[0]!.b.tick ?? STOCK_TICK,
            host: flag(args, "--host", "") || DEFAULT_RUST_PARITY_HOST,
            ...(mods !== undefined ? { mods } : {}),
            ...(baselineArgs.saveDir ? { saveStockBaseline: true as const } : {}),
            ...(baseline ? { mode: "baseline-replay" as const, fastRust: baselineArgs.fastRust, baseline } : {}),
          },
        }
      : {}),
  };
  if (!quiet) {
    const tick = (s: PlanSide) => (s.tick ? ` tick ${s.tick}` : "");
    for (const c of plan.cases) {
      const bDesc = useRust ? `Rust ark-server${tick(c.b)}` : `mask ${c.b.mask} idle ${c.b.idle}${tick(c.b)}`;
      console.log(`parity ${c.id}: ${c.says}\n  A mask ${c.a.mask} idle ${c.a.idle}${tick(c.a)} | B ${bDesc} | code ${c.code_hash}`);
    }
  }
  return plan;
}

/** One plan per `--maps` entry (each with its own `--map` and run id), or the single plan without `--maps`. */
export function plansForMaps(ids: string[], args: string[], quiet = false): ParityRunPlan[] {
  const maps = parseMaps(args);
  if (!maps.length) return [planRun(ids, args, quiet)];
  if (args.includes("--map")) throw new Error("--maps and --map together are ambiguous: use --maps <m1,m2,...> alone");
  const base = stripValuedFlag(args, "--maps");
  return maps.map((m) => planRun(ids, [...base, "--map", m], quiet));
}

const SERVER_BUILD_PATHS = [
  "ark-render/crates/arkfix",
  "ark-render/crates/livemods",
  "ark-render/crates/panel",
  "ark-render/crates/arkswarm",
  "ark-render/crates/arkhook",
  "ark-render/crates/ark-net-fast",
  "games/evolved/ark-server-abi",
  "helpers",
];

/** Exact fingerprint of the server crates in THIS worktree (HEAD + dirty file contents). */
function serverTreeFingerprint(): string {
  const head = Bun.spawnSync(["git", "rev-parse", "HEAD"], { cwd: ROOT }).stdout.toString().trim();
  const status = Bun.spawnSync(["git", "status", "--porcelain", "--", ...SERVER_BUILD_PATHS], { cwd: ROOT }).stdout.toString();
  const h = createHash("sha256").update(`${head}\0${status}\0`);
  for (const line of status.split("\n").filter(Boolean)) {
    const file = line.slice(3).trim();
    const abs = resolve(ROOT, file);
    if (existsSync(abs)) {
      try {
        h.update(file).update("\0").update(readFileSync(abs)).update("\0");
      } catch {}
    }
  }
  return h.digest("hex").slice(0, 24);
}

/** Marker line the `_build-libs` child prints its `ServerBuild` JSON on (Stage 120). */
export const BUILD_LIBS_MARKER = "PARITY_BUILD_JSON";

/** How a parity build runs on a non-default parity host: a fresh `_build-libs` child whose env forces
 *  `ARK_SSH_HOST=<host>` (ssh.ts reads it at import, so setting it in this process would be too late),
 *  guaranteeing the `.so` build/stage/upload lands on the launch host and never leaks to the game host. */
export function buildLibsChildSpec(host: string, libs?: string, base: Record<string, string | undefined> = process.env): { command: string; args: string[]; env: Record<string, string | undefined> } {
  return { command: process.execPath, args: [import.meta.path, "_build-libs", libs ?? "", host], env: parityBuildEnv(host, base) };
}

/** The `ServerBuild` JSON from a `_build-libs` child's output (last marker line wins). */
export function parseBuildLibsOutput(out: string): ServerBuild {
  const lines = out.split(/\r?\n/).filter((l) => l.startsWith(`${BUILD_LIBS_MARKER} `));
  if (!lines.length) throw new Error(`parity build child printed no ${BUILD_LIBS_MARKER} line:\n${out.trim().split("\n").slice(-20).join("\n")}`);
  return JSON.parse(lines.at(-1)!.slice(BUILD_LIBS_MARKER.length + 1)) as ServerBuild;
}

async function buildLibsOnHost(libs: string | undefined, host: string, say: (s: string) => void): Promise<ServerBuild> {
  const spec = buildLibsChildSpec(host, libs);
  say(`building server libs on ${host} (ARK_SSH_HOST=${host})`);
  return await new Promise<ServerBuild>((done, fail) => {
    const p = spawn(spec.command, spec.args, { cwd: ROOT, env: spec.env, stdio: ["ignore", "pipe", "pipe"], windowsHide: true });
    let out = "";
    let pending = "";
    const pump = (src: NodeJS.ReadableStream, isErr: boolean) =>
      src.on("data", (d) => {
        const text = String(d);
        if (isErr) {
          for (const l of text.split(/\r?\n/)) if (l.trim()) say(l);
          return;
        }
        out += text;
        pending += text;
        const lines = pending.split(/\r?\n/);
        pending = lines.pop() ?? "";
        for (const l of lines) if (l.trim() && !l.startsWith(`${BUILD_LIBS_MARKER} `)) say(l);
      });
    pump(p.stdout, false);
    pump(p.stderr, true);
    p.on("error", (e) => fail(new Error(`parity build child on ${host} failed to start: ${e.message}`)));
    p.on("close", (code) => {
      if (code !== 0) return fail(new Error(`parity build on ${host} failed (exit ${code}):\n${out.trim().split("\n").slice(-20).join("\n")}`));
      try {
        done(parseBuildLibsOutput(out));
      } catch (e) {
        fail(e);
      }
    });
  });
}

/** Single-flight `buildServerLibs` within ONE worktree so two concurrent `parity run` processes from the
 *  exact same checkout don't race `rm -f target/release/libarkfix.so` in live.ts. Different worktrees have
 *  separate `target/parity/` and separate VPS `$WS` dirs and build 100% in parallel. When `host` is given and
 *  differs from this process's `SSH_HOST`, the build runs in a child with `ARK_SSH_HOST=<host>` (see
 *  `buildLibsChildSpec`) and the single-flight lock/cache are per-host so two hosts never share artifacts. */
async function buildServerLibsSafe(libs: string | undefined, say: (s: string) => void, host?: string): Promise<ServerBuild> {
  const targetHost = host?.trim() || undefined;
  // In the _build-libs child SSH_HOST is the parity host; in this process it would be the live game host.
  refuseLiveHost(targetHost ?? SSH_HOST, "a parity build");
  if (targetHost && targetHost !== SSH_HOST) return buildLibsOnHost(libs, targetHost, say);
  if (libs) return buildServerLibs(libs);
  mkdirSync(OUT, { recursive: true });
  const suffix = targetHost && targetHost !== SSH_HOST ? `-${targetHost.replace(/[^a-zA-Z0-9_-]/g, "_")}` : "";
  const lockFile = resolve(OUT, `build${suffix}.lock`);
  const lastFile = resolve(OUT, `last-build${suffix}.json`);
  const fp = serverTreeFingerprint();
  let waited = false;

  for (;;) {
    try {
      const fd = openSync(lockFile, "wx");
      writeFileSync(fd, JSON.stringify({ pid: process.pid, fp, at: new Date().toISOString() }));
      closeSync(fd);
      break;
    } catch {
      let holderPid = 0;
      try {
        holderPid = Number(JSON.parse(readFileSync(lockFile, "utf8")).pid) || 0;
      } catch {}
      if (holderPid && !pidAlive(holderPid)) {
        try {
          rmSync(lockFile, { force: true });
        } catch {}
        continue;
      }
      if (!waited) {
        waited = true;
        say(`another parity run in this worktree (pid ${holderPid || "?"}) is building the server libs; waiting on fs.watch to share its immutable artifacts`);
      }
      await new Promise<void>((done) => {
        let settled = false;
        const finish = () => {
          if (settled) return;
          settled = true;
          clearTimeout(t);
          try {
            w.close();
          } catch {}
          done();
        };
        const w = watch(OUT, () => {
          if (!existsSync(lockFile)) finish();
        });
        const t = setTimeout(finish, 3000);
        if (!existsSync(lockFile)) finish();
      });
      // If the sibling build finished for this exact worktree fingerprint, reuse its immutable dir!
      if (existsSync(lastFile)) {
        try {
          const prev = JSON.parse(readFileSync(lastFile, "utf8")) as { fp: string; build: ServerBuild };
          if (prev.fp === fp && prev.build?.arkfix && prev.build?.livemods) {
            say(`reusing concurrent build's immutable libs (${prev.build.hashes.arkfix?.slice(0, 12)})`);
            return prev.build;
          }
        } catch {}
      }
    }
  }

  try {
    const build = await buildServerLibs();
    writeFileSync(lastFile, JSON.stringify({ fp, build }, null, 2));
    return build;
  } finally {
    try {
      rmSync(lockFile, { force: true });
    } catch {}
  }
}

interface LaunchOpts { libs?: string; host?: string; rustBin?: string; reportOut?: string }

/** Builds this checkout's server artifacts, selects the parity host, and launches immediately. */
async function buildAndLaunch(plan: ParityRunPlan, opts: LaunchOpts, say: (s: string) => void): Promise<string> {
  if (hasRustSide(plan)) {
    const targetHost = refuseLiveHost(opts.host || plan.rust!.host || DEFAULT_RUST_PARITY_HOST, "a Rust parity run");
    plan.rust!.host = targetHost;
    // 1. Build release `games/evolved/ark-server` strictly on Linux cloud compute (or use `--rust-bin`),
    //    and upload directly to `/srv/ark/parity/runs/<id>/ark-server` on `targetHost` (zero game-host load).
    let localRustPath: string;
    let builtPlace = "prebuilt";
    let buildMs = 0;
    let cleanupDir: string | null = null;
    if (opts.rustBin) {
      localRustPath = resolve(opts.rustBin);
      if (!existsSync(localRustPath)) throw new Error(`--rust-bin not found: ${localRustPath}`);
      say(`using prebuilt ark-server binary: ${localRustPath}`);
    } else {
      const built = await buildRustServerOffBox(targetHost, say);
      localRustPath = built.localPath;
      builtPlace = built.place;
      buildMs = built.buildMs;
      cleanupDir = dirname(localRustPath);
    }
    try {
      const uploaded = await uploadRustBinary(localRustPath, plan.rust!.binary, targetHost, say);
      plan.rust!.sha256 = uploaded.sha256;
      plan.rust!.size_bytes = uploaded.sizeBytes;
      plan.rust!.place = builtPlace;
      plan.rust!.build_ms = buildMs;
    } finally {
      if (cleanupDir) rmSync(cleanupDir, { recursive: true, force: true });
    }
    // 2. Resolve Side A's Stage-105 libarkfix.so + liblivemods.so directly on `targetHost` (zero game-host SSH).
    const libs = await resolveHostServerLibs(targetHost, plan.id, opts.libs, say);
    plan.build = { arkfix: libs.arkfix, livemods: libs.livemods, hashes: libs.hashes };
    await launch(plan, targetHost);
    say(`${LAUNCHED} ${unitOf(plan.id)} on ${targetHost}`);
    return targetHost;
  }

  // Select the parity host BEFORE building (Stage 120): the resolved host (explicit `--host`, else the probed
  // default `offboxHost()`) is propagated into `ARK_SSH_HOST` for the build, so built `.so` artifacts land on the
  // same host `launch` copies them on — never on the game host while the run launches off-box.
  const neededMaps = groupByBaseline(plan.cases).reduce((s, g) => s + g.length + 1, 0);
  const target = await selectParityHost(neededMaps, opts.host, say);
  say(opts.libs ? `using prebuilt libs from ${opts.libs} on ${target.host}` : `building arkfix + livemods (release) on ${target.host}`);
  const build = await buildServerLibsSafe(opts.libs, say, target.host);
  plan.build = { arkfix: build.arkfix, livemods: build.livemods, hashes: { arkfix: build.hashes.arkfix!, livemods: build.hashes.livemods! } };
  say(`built ${build.compiled}: arkfix ${plan.build.hashes.arkfix.slice(0, 12)} livemods ${plan.build.hashes.livemods.slice(0, 12)}`);
  await launch(plan, target.host);
  say(`${LAUNCHED} ${unitOf(plan.id)} on ${target.host}`);
  return target.host;
}

/** `--background`: the build and launch run in a detached launcher (target/parity/launch/<id>.log), so
 *  `run` returns at once; once launched the run lives on the box. `status` and `wait` read the log. */
const LAUNCHES = resolve(OUT, "launch");
const LAUNCHED = "LAUNCHED";
const LAUNCH_FAILED = "LAUNCH FAILED";
const launchLog = (id: string) => resolve(LAUNCHES, `${id}.log`);

function launchDetached(plan: ParityRunPlan, opts: LaunchOpts) {
  mkdirSync(LAUNCHES, { recursive: true });
  writeFileSync(resolve(LAUNCHES, `${plan.id}.json`), JSON.stringify({ plan, opts }, null, 2));
  const out = openSync(launchLog(plan.id), "a");
  // An explicit `--host` propagates into the detached launcher's env too; with no explicit host the launcher still
  // probes/selects first (falling back to the game host when the off-box host is unreachable) and propagates via its build child.
  const env = opts.host ? parityBuildEnv(opts.host) : process.env;
  const c = spawn(process.execPath, [import.meta.path, "_launch", plan.id], { cwd: ROOT, detached: true, stdio: ["ignore", out, out], windowsHide: true, env });
  c.unref();
  writeFileSync(resolve(LAUNCHES, `${plan.id}.pid`), String(c.pid));
}

/** A background launch not yet on the box: its state and last line; null once launched. */
export function launchState(log: string, alive: boolean): { state: "building" | "failed"; line: string } | null {
  const lines = log.trim().split("\n").filter(Boolean);
  if (lines.some((l) => l.includes(`] ${LAUNCHED} `))) return null;
  const failed = lines.find((l) => l.includes(`] ${LAUNCH_FAILED}`));
  if (failed) return { state: "failed", line: failed };
  if (alive) return { state: "building", line: lines.at(-1) ?? "starting" };
  return { state: "failed", line: `${LAUNCH_FAILED}: the launcher exited without launching (${lines.at(-1) ?? "no output"})` };
}

function localLaunch(id: string) {
  if (!existsSync(launchLog(id))) return null;
  const pid = Number(readFileSync(resolve(LAUNCHES, `${id}.pid`), "utf8"));
  return launchState(readFileSync(launchLog(id), "utf8"), pidAlive(pid));
}

/** Waits on the launcher's log (each write is an event) until a background launch is on the box
 *  (true) or failed; a launcher that dies without a last line is caught by its pid. */
async function launched(id: string): Promise<boolean> {
  let shown = 0;
  const step = () => {
    const lines = existsSync(launchLog(id)) ? readFileSync(launchLog(id), "utf8").split("\n").filter(Boolean) : [];
    for (const l of lines.slice(shown)) console.log(`  ${l}`);
    shown = lines.length;
    return localLaunch(id);
  };
  let s = step();
  if (s?.state === "building") {
    await new Promise<void>((done) => {
      const check = () => {
        s = step();
        if (s?.state === "building") return;
        w.close();
        clearInterval(t);
        done();
      };
      const w = watch(LAUNCHES, check);
      const t = setInterval(check, 15_000);
    });
  }
  if (s?.state === "failed") console.log(`PARITY ${id} FAILED: ${s.line}`);
  return !s;
}

/** Prints what a finished run left and returns its exit code (0: done with no unexpected verdict). */
function report(id: string, c: CollectResult, reportOut?: string): number {
  if (!c.result) {
    console.log(`PARITY ${id} ${c.status?.state ?? "UNKNOWN"}: not finished (openark parity status ${id})`);
    return 1;
  }
  for (const f of c.records) console.log(`  recorded ${f}`);
  if (c.reports?.length) {
    for (const r of c.reports) console.log(`  report ${r}`);
    if (reportOut) {
      const wantJson = reportOut.toLowerCase().endsWith(".json");
      const pick = c.reports.find((p) => p.toLowerCase().endsWith(wantJson ? ".json" : ".txt")) ?? c.reports[0];
      if (pick) {
        mkdirSync(dirname(resolve(reportOut)), { recursive: true });
        copyFileSync(pick, resolve(reportOut));
        console.log(`  copied report -> ${resolve(reportOut)}`);
      }
    }
  }
  if (c.files.length) console.log(`  probe rows ${c.files.join(", ")}`);
  console.log(c.result.line);
  return c.result.state === "done" && !c.result.unexpected.length ? 0 : 1;
}

async function followToEnd(id: string, host?: string, reportOut?: string): Promise<number> {
  process.on("SIGINT", () => {
    console.log(`\nstopped following; run ${id} goes on on the box: openark parity wait ${id} | status ${id} | down ${id}`);
    process.exit(130);
  });
  if (!(await launched(id))) return 1;
  return report(id, await follow(id, undefined, host), reportOut);
}

const age = (iso?: string) => (iso ? `${Math.round((Date.now() - Date.parse(iso)) / 60000)} min` : "?");

async function status(id?: string) {
  // Background launches still building on this PC's side, before the box knows them.
  const local = existsSync(LAUNCHES) ? readdirSync(LAUNCHES).filter((f) => f.endsWith(".log")).map((f) => f.slice(0, -4)) : [];
  for (const l of local.filter((x) => !id || x === id)) {
    const s = localLaunch(l);
    if (s) console.log(`${l}  ${s.state.padEnd(12)} launcher on this PC: ${s.line}`);
  }
  const s = await boxStatus(id);
  const activeCount = s.runs.filter((r) => r.active === "active" || r.active === "activating").length;
  const cpuSummary = s.cpus.length ? s.cpus.map((c) => `cpu${c.cpu}:${c.testmap}`).join(" ") : "none";
  console.log(`concurrent runs active: ${activeCount} | pinned CPUs: ${cpuSummary}`);
  if (!s.runs.length) console.log(id ? `no run ${id} on the box` : "no parity runs on the box");
  const me = owner();
  for (const r of s.runs) {
    const st = r.status;
    console.log(`${r.id}  ${(st?.state ?? "?").padEnd(12)} unit ${r.active.padEnd(8)} ${st?.cases.join(" ") ?? ""} (started ${age(st?.started)} ago, updated ${age(st?.updated)} ago)`);
    if (st?.step) console.log(`    ${st.step}`);
    if (st && !DONE_STATES.has(st.state) && r.active !== "active" && r.active !== "activating" && r.active !== "deactivating") {
      console.log(`    its unit is ${r.active} but it never wrote an end: the driver died; openark parity down ${r.id} removes what is left`);
    }
    for (const l of r.log.slice(-2)) console.log(`    | ${l}`);
    // Finished runs this checkout started: file their records here.
    if (st && DONE_STATES.has(st.state) && st.owner.host === me.host && st.owner.root === me.root && !collected(r.id)) {
      const c = await collect(r.id);
      console.log(`    collected: ${c.records.length} record(s) into tools/parity/records/; ${c.result?.line ?? ""}`);
    }
  }
}

async function main(argv: string[]) {
  const [sub, ...rest] = argv;
  if (sub === "list" || !sub) {
    for (const c of cases()) console.log(`${c.id.padEnd(34)} expect ${c.expect.padEnd(7)} ${c.says}`);
    return;
  }
  if (sub === "run") {
    const ids = caseArgs(rest);
    const baselineArgs = parseBaselineArgs(rest);
    const plans = plansForMaps(ids, rest, parseMaps(rest).length > 0);
    const opts: LaunchOpts = {
      libs: flag(rest, "--libs", "") || undefined,
      host: flag(rest, "--host", "") || undefined,
      rustBin: flag(rest, "--rust-bin", "") || undefined,
      reportOut: flag(rest, "--report-out", "") || undefined,
    };
    const saveBaselineFor = (plan: ParityRunPlan) => {
      if (!baselineArgs.saveDir) return;
      const from = resolve(OUT, stockBaselineReportName(plan.map));
      console.log(`  saved stock baseline -> ${copyStockBaselineReport(from, baselineArgs.saveDir, plan.map)}`);
    };
    if (rest.includes("--background")) {
      for (const plan of plans) {
        launchDetached(plan, opts);
        const caseLabel = plan.cases.map((c) => c.id).join(" ");
        console.log(`PARITY ${plan.id} STARTED: builds off-box, then runs concurrently (unit ${unitOf(plan.id)}): ${caseLabel} map=${plan.map}`);
        console.log(`  progress: openark parity status ${plan.id}\n  its end (one PARITY line; files the records): openark parity wait ${plan.id}\n  stop it: openark parity down ${plan.id}`);
      }
      if (plans.length > 1) console.log(formatMapsScoreboard(plans.map((p) => ({ map: p.map, id: p.id, ok: true, detail: "STARTED (background)" }))));
      return;
    }
    if (plans.length > 1) {
      const rows = await runMapsBatch(plans, async (plan) => {
        const host = await buildAndLaunch(plan, opts, (s) => console.log(`  [${plan.map}] ${s}`));
        console.log(`PARITY ${plan.id} STARTED on ${host} (unit ${unitOf(plan.id)}): ${plan.cases.map((c) => c.id).join(" ")} map=${plan.map}`);
        const code = await followToEnd(plan.id, host, opts.reportOut);
        if (code === 0) saveBaselineFor(plan);
        return { ok: code === 0, detail: code === 0 ? "done" : `exit ${code} (see PARITY line)` };
      });
      console.log(formatMapsScoreboard(rows));
      process.exit(rows.every((r) => r.ok) ? 0 : 1);
    }
    const plan = plans[0]!;
    const host = await buildAndLaunch(plan, opts, (s) => console.log(`  ${s}`));
    console.log(`PARITY ${plan.id} STARTED on ${host} (unit ${unitOf(plan.id)}): ${plan.cases.map((c) => c.id).join(" ")}`);
    const code = await followToEnd(plan.id, host, opts.reportOut);
    if (code === 0) saveBaselineFor(plan);
    process.exit(code);
  }
  if (sub === "_build-libs") {
    // Child of `buildLibsOnHost` (Stage 120): spawned with `ARK_SSH_HOST=<parity host>` so this process's
    // `SSH_HOST` IS the parity host and `buildServerLibs` builds/stages there; prints the build as JSON.
    const libs = rest[0] || undefined;
    const host = rest[1]?.trim();
    if (host && host !== SSH_HOST) throw new Error(`_build-libs asked for host ${host} but ARK_SSH_HOST gave ${SSH_HOST}; refusing to build on the wrong host`);
    const build = await buildServerLibsSafe(libs, (s) => console.error(s), host);
    console.log(`${BUILD_LIBS_MARKER} ${JSON.stringify(build)}`);
    return;
  }
  if (sub === "_launch") {
    // The detached launcher of `run --background` (launchDetached).
    const id = rest[0]!;
    const raw = JSON.parse(readFileSync(resolve(LAUNCHES, `${id}.json`), "utf8")) as { plan?: ParityRunPlan; opts?: LaunchOpts } & Partial<ParityRunPlan>;
    const plan = (raw.plan ?? raw) as ParityRunPlan;
    const opts = raw.opts ?? {};
    const say = (s: string) => appendFileSync(launchLog(id), `[${new Date().toISOString().slice(11, 19)}] ${s}\n`);
    try {
      await buildAndLaunch(plan, opts, say);
    } catch (e) {
      say(`${LAUNCH_FAILED}: ${(e instanceof Error ? e.message : String(e)).split("\n").join(" | ")}`);
      process.exit(1);
    }
    return;
  }
  if (sub === "status") return status(rest[0]);
  if (sub === "wait" || sub === "collect") {
    const id = rest[0];
    if (!id) throw new Error(`openark parity ${sub} <id> (openark parity status lists runs)`);
    process.exit(sub === "wait" ? await followToEnd(id) : report(id, await collect(id)));
  }
  if (sub === "down") {
    if (!rest[0]) throw new Error("openark parity down <id> (openark parity status lists runs)");
    console.log((await down(rest[0])).trim());
    return;
  }
  if (sub === "diff" && rest.includes("--exact")) {
    const files = rest.filter(x => x !== "--exact");
    if (files.length !== 2) throw Error("openark parity diff --exact <first.jsonl> <second.jsonl>");
    const read = (file: string) => readFileSync(resolve(import.meta.dir, "../..", file), "utf8");
    const result = exactProbeDiff(read(files[0]!), read(files[1]!));
    console.log(JSON.stringify(result, null, 2));
    process.exit(Object.keys(result.changes).length ? 1 : 0);
  }
  if (sub === "diff") {
    const read=(file:string)=>parseProbe(readFileSync(resolve(import.meta.dir,"../..",file),"utf8"));
    const a=read(rest[0]!), b=read(rest[1]!);
    const v = compare(a,b);
    console.log(verdictTable(v));
    for (const phase of ["empty","route"]) {
      const changes=structureBreakdown(a.samples.filter(s=>s.phase===phase).at(-1),b.samples.filter(s=>s.phase===phase).at(-1));
      if (changes?.length) console.log(phase,"structure counts by class",changes);
    }
    process.exit(v.pass ? 0 : 1);
  }
  if (sub === "explain") {
    process.exit(parityExplain(rest));
  }
  if (sub === "gate") {
    const g = parityGate(rest.includes("--release"));
    console.log(gateText(g));
    process.exit(g.errors.length ? 1 : 0);
  }
  throw new Error(
    "usage: openark parity list | run [<case>...] [--engine-b cpp|rust] [--map M | --maps M,M,...] [--mods id,id|none] [--empty S] [--route S] [--seed N] [--libs D] [--rust-bin P] [--report-out P] [--host H] [--keep] [--background] [--save-stock-baseline DIR] [--against-baseline DIR [--fast-rust]] | status [<id>] | wait <id> | collect <id> | down <id> | diff [--exact] <a> <b> | explain <report-or-dir> [--diag <jsonl>] [--json] [--plan] | gate [--release]",
  );
}

if (import.meta.main) {
  main(process.argv.slice(2)).catch((e) => {
    console.error(e instanceof Error ? e.message : e);
    process.exit(1);
  });
}

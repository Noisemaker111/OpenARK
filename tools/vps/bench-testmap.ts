// Remote testmap benchmark runner (`vps.ts bench-testmap`) over `watch-run ssh` capturing RSS/PSS/swap/CPU/tickrate/perf counters.
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { stageTestmapName } from "../lib/env.ts";
import { ARK_BIN, shQuote, SSH_HOST, sshExec } from "../lib/ssh.ts";

export const BENCH_TESTMAP_MARKER = "___BENCH_TESTMAP_JSON___";
export const DEFAULT_DWELL_SECS = 15;
export const MAX_DWELL_SECS = 600;

export interface BenchTestmapOptions {
  map: string;
  testmap: string;
  cpu: boolean;
  ram: boolean;
  perf: boolean;
  dwell: number;
  json: boolean;
  dryRun: boolean;
}

export interface SmapsRollupMetrics {
  rss_mb: number | null;
  pss_mb: number | null;
  pss_anon_mb: number | null;
  private_dirty_mb: number | null;
  private_clean_mb: number | null;
  shared_clean_mb: number | null;
  shared_dirty_mb: number | null;
  swap_mb: number | null;
  swap_pss_mb: number | null;
}

export interface ProcStatSample {
  pid: number;
  comm: string;
  state: string;
  minflt: number;
  majflt: number;
  utime_ticks: number;
  stime_ticks: number;
  threads: number;
}

export interface PerfCounters {
  available: boolean;
  note?: string | null;
  task_clock_ms: number | null;
  context_switches: number | null;
  cpu_migrations: number | null;
  page_faults: number | null;
  cycles: number | null;
  instructions: number | null;
  ipc: number | null;
  branches: number | null;
  branch_misses: number | null;
  branch_miss_pct: number | null;
  cache_references: number | null;
  cache_misses: number | null;
  cache_miss_pct: number | null;
  sched_run_ms?: number | null;
  sched_wait_ms?: number | null;
  sched_slices?: number | null;
  voluntary_ctxt_switches?: number | null;
  nonvoluntary_ctxt_switches?: number | null;
}

export interface BenchTestmapRam {
  rss_mb: number | null;
  pss_mb: number | null;
  swap_mb: number | null;
  swap_pss_mb: number | null;
  private_dirty_mb: number | null;
  shared_clean_mb: number | null;
  total_rss_plus_swap_mb: number | null;
  rss_delta_mb: number | null;
  pss_delta_mb: number | null;
  swap_delta_mb: number | null;
  peak_rss_mb: number | null;
}

export interface BenchTestmapCpu {
  user_pct: number | null;
  sys_pct: number | null;
  total_pct: number | null;
  threads: number | null;
  minor_faults_per_sec: number | null;
  major_faults_per_sec: number | null;
}

export interface BenchTestmapTick {
  target_hz: number | null;
  tick_hz: number | null;
  mean_ms: number | null;
  p50_ms: number | null;
  p95_ms: number | null;
  p99_ms: number | null;
  max_ms: number | null;
  hitches_100ms: number | null;
  hitches_500ms: number | null;
  world_clock_rate: number | null;
  hottest_phase: string | null;
  diag_hitches_during_dwell: number | null;
  online_players: number | null;
  wild_dinos: number | null;
  tamed_dinos: number | null;
  total_actors: number | null;
  uobject_count: number | null;
}

export interface BenchTestmapResult {
  ok: boolean;
  error?: string | null;
  testmap: string;
  map: string;
  state: string;
  unit?: string | null;
  pid: number | null;
  dwell_requested_s: number;
  dwell_actual_s: number;
  clk_tck?: number;
  sections: {
    cpu: boolean;
    ram: boolean;
    perf: boolean;
  };
  ram: BenchTestmapRam | null;
  cpu: BenchTestmapCpu | null;
  tick: BenchTestmapTick | null;
  perf: PerfCounters | null;
  arkbench?: ArkbenchWindow | null;
}

interface ArkbenchWindow {
  samples: number;
  frames: number;
  gt_cpu_ms: number;
  work_p99_median_ms: number;
  work_max_ms: number;
}

/** Reduce complete per-second libarkbench rows. The file may also contain earlier runs. */
export function summarizeArkbenchWindow(raw: string, startMs: number, endMs: number): ArkbenchWindow | null {
  const first = Math.ceil(startMs / 1000) + 1;
  const last = Math.floor(endMs / 1000) - 1;
  let frames = 0;
  let cpuUs = 0;
  let maxUs = 0;
  const p99Us: number[] = [];
  for (const line of raw.trim().split("\n")) {
    const fields = line.trim().split(/\s+/).map(Number);
    if (fields.length !== 10 || !fields.every(Number.isFinite)) continue;
    const [second, ticks, , p99, max, , , , , cpu] = fields;
    if (second < first || second > last || ticks <= 0) continue;
    frames += ticks;
    cpuUs += cpu * ticks;
    maxUs = Math.max(maxUs, max);
    p99Us.push(p99);
  }
  if (!frames) return null;
  p99Us.sort((a, b) => a - b);
  const mid = Math.floor(p99Us.length / 2);
  const median = p99Us.length % 2 ? p99Us[mid] : (p99Us[mid - 1] + p99Us[mid]) / 2;
  return { samples: p99Us.length, frames, gt_cpu_ms: cpuUs / frames / 1000, work_p99_median_ms: median / 1000, work_max_ms: maxUs / 1000 };
}

export function benchTestmapUsage(): string {
  return `Usage:
  bun tools/vps.ts bench-testmap --map <name> [--testmap <alias>] [--cpu] [--ram] [--perf] [--dwell <sec>] [--json] [--dry-run]

Options:
  --map <name>        Map name (default testmap alias: stage-<normalized-map>)
  --testmap <alias>   Explicit managed testmap alias on the VPS (never touches live maps)
  --cpu               Measure /proc/<pid>/stat user/sys/total CPU% and fault rates
  --ram               Measure /proc/<pid>/smaps_rollup RSS/PSS/Swap/Private_Dirty
  --perf              Capture perf stat hardware/software counters (with /proc/schedstat fallback)
  --dwell <sec>       Measurement window in seconds (default: ${DEFAULT_DWELL_SECS}, max: ${MAX_DWELL_SECS})
  --json              Emit machine-readable JSON
  --dry-run           Print the watch-run ssh invocation without connecting to the VPS

When none of --cpu, --ram, --perf are given, both --cpu and --ram are enabled by default.`;
}

export function parseBenchTestmapArgs(args: string[]): BenchTestmapOptions {
  let map = "";
  let testmap = "";
  let cpu = false;
  let ram = false;
  let perf = false;
  let dwell = DEFAULT_DWELL_SECS;
  let json = false;
  let dryRun = false;

  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--map") {
      if (i + 1 >= args.length || args[i + 1].startsWith("-")) {
        throw new Error("--map requires a map name");
      }
      map = args[++i];
    } else if (a.startsWith("--map=")) {
      map = a.slice("--map=".length);
    } else if (a === "--testmap") {
      if (i + 1 >= args.length || args[i + 1].startsWith("-")) {
        throw new Error("--testmap requires an alias");
      }
      testmap = args[++i];
    } else if (a.startsWith("--testmap=")) {
      testmap = a.slice("--testmap=".length);
    } else if (a === "--cpu") {
      cpu = true;
    } else if (a === "--ram") {
      ram = true;
    } else if (a === "--perf") {
      perf = true;
    } else if (a === "--dwell") {
      if (i + 1 >= args.length) throw new Error("--dwell requires a number of seconds");
      dwell = Number(args[++i]);
    } else if (a.startsWith("--dwell=")) {
      dwell = Number(a.slice("--dwell=".length));
    } else if (a === "--json") {
      json = true;
    } else if (a === "--dry-run") {
      dryRun = true;
    } else {
      throw new Error(`Unknown bench-testmap option: ${a}`);
    }
  }

  if (!map && !testmap) {
    throw new Error("bench-testmap requires --map <name> (or --testmap <alias>)");
  }
  if (!Number.isFinite(dwell) || dwell <= 0 || dwell > MAX_DWELL_SECS) {
    throw new Error(`--dwell must be a positive number <= ${MAX_DWELL_SECS} (got ${dwell})`);
  }

  const resolvedTestmap = testmap || stageTestmapName(map);
  if (!/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$/.test(resolvedTestmap)) {
    throw new Error(`Invalid testmap alias: ${resolvedTestmap}`);
  }

  // Default to both CPU and RAM when no specific section flags were requested.
  if (!cpu && !ram && !perf) {
    cpu = true;
    ram = true;
  }

  return {
    map: map || resolvedTestmap,
    testmap: resolvedTestmap,
    cpu,
    ram,
    perf,
    dwell,
    json,
    dryRun,
  };
}

/** Parses `/proc/<pid>/smaps_rollup` into MiB metrics. */
export function parseSmapsRollup(text: string): SmapsRollupMetrics {
  const kb = new Map<string, number>();
  for (const raw of text.split(/\r?\n/)) {
    const m = /^([A-Za-z_]+):\s+(\d+)\s+kB/.exec(raw.trim());
    if (m) kb.set(m[1], Number(m[2]));
  }
  const toMb = (key: string): number | null => {
    const v = kb.get(key);
    return v === undefined ? null : Math.round((v / 1024) * 100) / 100;
  };
  return {
    rss_mb: toMb("Rss"),
    pss_mb: toMb("Pss"),
    pss_anon_mb: toMb("Pss_Anon"),
    private_dirty_mb: toMb("Private_Dirty"),
    private_clean_mb: toMb("Private_Clean"),
    shared_clean_mb: toMb("Shared_Clean"),
    shared_dirty_mb: toMb("Shared_Dirty"),
    swap_mb: toMb("Swap"),
    swap_pss_mb: toMb("SwapPss"),
  };
}

/** Parses `/proc/<pid>/stat` safely even when comm contains spaces or parentheses. */
export function parseProcStat(text: string): ProcStatSample | null {
  const trimmed = text.trim();
  const lpar = trimmed.indexOf("(");
  const rpar = trimmed.lastIndexOf(")");
  if (lpar < 0 || rpar <= lpar) return null;
  const pid = Number(trimmed.slice(0, lpar).trim());
  const comm = trimmed.slice(lpar + 1, rpar);
  const fields = trimmed.slice(rpar + 1).trim().split(/\s+/);
  // fields[0] = state (field #3 in proc(5)), so field #N is at index N - 3:
  // #10 minflt -> 7, #12 majflt -> 9, #14 utime -> 11, #15 stime -> 12, #20 num_threads -> 17
  if (fields.length < 18 || !Number.isFinite(pid)) return null;
  return {
    pid,
    comm,
    state: fields[0],
    minflt: Number(fields[7]) || 0,
    majflt: Number(fields[9]) || 0,
    utime_ticks: Number(fields[11]) || 0,
    stime_ticks: Number(fields[12]) || 0,
    threads: Number(fields[17]) || 0,
  };
}

/** Parses `perf stat -x ,` CSV output (usually printed on stderr) into structured counters. */
export function parsePerfStatCsv(text: string): PerfCounters {
  const vals = new Map<string, number>();
  let note: string | null = null;

  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line) continue;
    if (
      line.startsWith("WARNING:") ||
      line.includes("perf_event_paranoid") ||
      line.includes("Access to performance monitoring") ||
      line.includes("not found for kernel")
    ) {
      note = note ? `${note}; ${line}` : line;
      continue;
    }
    const parts = line.split(",");
    if (parts.length < 3) continue;
    const rawVal = parts[0].trim();
    const event = parts[2].trim().replace(/:[a-zA-Z]+$/, "");
    if (!event || rawVal.startsWith("<")) continue;
    const num = Number(rawVal);
    if (Number.isFinite(num)) {
      vals.set(event, num);
    }
  }

  const get = (k: string): number | null => (vals.has(k) ? vals.get(k)! : null);
  const cycles = get("cycles");
  const instructions = get("instructions");
  const branches = get("branches");
  const branchMisses = get("branch-misses");
  const cacheRefs = get("cache-references");
  const cacheMisses = get("cache-misses");

  const round2 = (n: number) => Math.round(n * 100) / 100;
  const round3 = (n: number) => Math.round(n * 1000) / 1000;

  return {
    available: vals.size > 0,
    note,
    task_clock_ms: get("task-clock") !== null ? round2(get("task-clock")!) : null,
    context_switches: get("context-switches"),
    cpu_migrations: get("cpu-migrations"),
    page_faults: get("page-faults"),
    cycles,
    instructions,
    ipc: cycles && cycles > 0 && instructions !== null ? round3(instructions / cycles) : null,
    branches,
    branch_misses: branchMisses,
    branch_miss_pct: branches && branches > 0 && branchMisses !== null ? round2((branchMisses * 100) / branches) : null,
    cache_references: cacheRefs,
    cache_misses: cacheMisses,
    cache_miss_pct: cacheRefs && cacheRefs > 0 && cacheMisses !== null ? round2((cacheMisses * 100) / cacheRefs) : null,
  };
}

/**
 * Transport limits that broke bench-testmap (it exited in ~0.13 s with
 * "bash: -c: line 39: unexpected EOF while looking for matching \`''"):
 *   - Windows OpenSSH truncates the remote command at ~8 KiB, and `watch-run ssh` wraps it in its own
 *     ~38-line supervisor, so only ~6.1 KiB of command survives. The old 13.4 KiB inline `bun -e '…'`
 *     collector was cut mid-quote and bash died before any dwell.
 *   - `watch-run ssh` does not forward stdin, so the script cannot be piped through it either.
 * So the collector is a STATIC script uploaded once per content hash over plain `ssh` stdin (no quoting
 * layer ever sees its text), and the per-run config travels as one base64 argv word (shell-safe alphabet).
 */
export const WATCH_RUN_SSH_MAX_CMD_BYTES = 6000;
export const BENCH_TESTMAP_REMOTE_DIR = "/tmp/ark-bench-testmap";

export interface BenchTestmapConfig {
  arkBin: string;
  map: string;
  testmap: string;
  cpu: boolean;
  ram: boolean;
  perf: boolean;
  dwell: number;
  marker: string;
}

export function benchTestmapConfig(opts: BenchTestmapOptions, arkBin = ARK_BIN): BenchTestmapConfig {
  return {
    arkBin,
    map: opts.map,
    testmap: opts.testmap,
    cpu: opts.cpu,
    ram: opts.ram,
    perf: opts.perf,
    dwell: opts.dwell,
    marker: BENCH_TESTMAP_MARKER,
  };
}

/** Base64 (A-Za-z0-9+/=) is inert in every shell layer: PowerShell, CreateProcess, watch-run, remote bash. */
export function encodeBenchTestmapConfig(cfg: BenchTestmapConfig): string {
  return Buffer.from(JSON.stringify(cfg), "utf8").toString("base64");
}

/** Content-addressed remote path, so a changed collector can never run stale code. */
export function benchTestmapRemotePath(script = buildBenchTestmapRemoteScript()): string {
  const sha = createHash("sha256").update(script).digest("hex").slice(0, 16);
  return `${BENCH_TESTMAP_REMOTE_DIR}/collector-${sha}.js`;
}

/** Plain-ssh upload command; the script body arrives on stdin and is renamed into place atomically. */
export function buildBenchTestmapUploadCommand(remotePath: string): string {
  const dir = remotePath.slice(0, remotePath.lastIndexOf("/"));
  return `mkdir -p ${shQuote(dir)} && cat > ${shQuote(remotePath + ".tmp")} && mv -f ${shQuote(remotePath + ".tmp")} ${shQuote(remotePath)}`;
}

/**
 * The measurement window always lasts the full dwell. `perf stat --timeout` normally ends with it, but when
 * perf is missing or denied it exits at once; the old race (`perf.then(clearTimeout)`) then cut the window
 * to ~0.05 s. Injected verbatim into the collector via `toString()`, so the tested code is the shipped code.
 */
export async function waitDwellWindow(dwellMs: number, perf: Promise<unknown> | null): Promise<void> {
  await Promise.all([
    new Promise((done) => setTimeout(done, dwellMs)), // watch-run: ok (explicit --dwell measurement window)
    perf,
  ]);
}

/**
 * The static remote Bun collector executed on the VPS over `watch-run ssh` (config = base64 argv[2]).
 * Strictly read-only against managed testmaps (`ark testmap status <alias> --json` + `/proc/<pid>`);
 * never touches live cluster maps and uses no shell `sleep` loops.
 */
export function buildBenchTestmapRemoteScript(): string {
  // Note: kept compact & pure-Bun (zero shell sleep loops). Uses fs.watch on state_dir + one dwell timer.
  return `const fs = require("node:fs");
const path = require("node:path");
const { spawn, spawnSync } = require("node:child_process");
const cfg = JSON.parse(Buffer.from(process.argv[2] || "", "base64").toString("utf8"));
const emit = (obj, code = 0) => {
  console.log(cfg.marker);
  console.log(JSON.stringify(obj));
  process.exit(code);
};
const r2 = (n) => Math.round(n * 100) / 100;
const r3 = (n) => Math.round(n * 1000) / 1000;
const readText = (p) => { try { return fs.readFileSync(p, "utf8"); } catch { return ""; } };
const readJson = (p) => { try { return JSON.parse(fs.readFileSync(p, "utf8")); } catch { return null; } };
const summarizeArkbenchWindow = ${summarizeArkbenchWindow.toString()};
const parseSmaps = (txt) => {
  const m = new Map();
  for (const line of txt.split(/\\r?\\n/)) {
    const hit = /^([A-Za-z_]+):\\s+(\\d+)\\s+kB/.exec(line.trim());
    if (hit) m.set(hit[1], Number(hit[2]));
  }
  const mb = (k) => (m.has(k) ? r2(m.get(k) / 1024) : null);
  return {
    rss_mb: mb("Rss"),
    pss_mb: mb("Pss"),
    pss_anon_mb: mb("Pss_Anon"),
    private_dirty_mb: mb("Private_Dirty"),
    private_clean_mb: mb("Private_Clean"),
    shared_clean_mb: mb("Shared_Clean"),
    shared_dirty_mb: mb("Shared_Dirty"),
    swap_mb: mb("Swap"),
    swap_pss_mb: mb("SwapPss"),
  };
};
const parseStat = (txt) => {
  const s = txt.trim();
  const l = s.indexOf("("), r = s.lastIndexOf(")");
  if (l < 0 || r <= l) return null;
  const f = s.slice(r + 1).trim().split(/\\s+/);
  if (f.length < 18) return null;
  return {
    pid: Number(s.slice(0, l).trim()),
    comm: s.slice(l + 1, r),
    state: f[0],
    minflt: Number(f[7]) || 0,
    majflt: Number(f[9]) || 0,
    utime: Number(f[11]) || 0,
    stime: Number(f[12]) || 0,
    threads: Number(f[17]) || 0,
  };
};
const parseStatusCtxt = (txt) => {
  let vol = null, nonvol = null;
  for (const line of txt.split(/\\r?\\n/)) {
    const mv = /^voluntary_ctxt_switches:\\s+(\\d+)/.exec(line);
    if (mv) vol = Number(mv[1]);
    const mn = /^nonvoluntary_ctxt_switches:\\s+(\\d+)/.exec(line);
    if (mn) nonvol = Number(mn[1]);
  }
  return { vol, nonvol };
};
const parseSchedstat = (txt) => {
  const p = txt.trim().split(/\\s+/).map(Number);
  if (p.length < 3 || p.some((x) => !Number.isFinite(x))) return null;
  return { run_ns: p[0], wait_ns: p[1], slices: p[2] };
};
const parsePerf = (txt) => {
  const vals = new Map();
  let note = null;
  for (const raw of txt.split(/\\r?\\n/)) {
    const line = raw.trim();
    if (!line) continue;
    if (line.startsWith("WARNING:") || line.includes("perf_event_paranoid") || line.includes("Access to performance monitoring") || line.includes("not found for kernel")) {
      note = note ? note + "; " + line : line;
      continue;
    }
    const p = line.split(",");
    if (p.length < 3) continue;
    const v = p[0].trim();
    const ev = p[2].trim().replace(/:[a-zA-Z]+$/, "");
    if (!ev || v.startsWith("<")) continue;
    const n = Number(v);
    if (Number.isFinite(n)) vals.set(ev, n);
  }
  const g = (k) => (vals.has(k) ? vals.get(k) : null);
  const cyc = g("cycles"), ins = g("instructions"), br = g("branches"), brm = g("branch-misses"), cr = g("cache-references"), cm = g("cache-misses");
  return {
    available: vals.size > 0,
    note,
    task_clock_ms: g("task-clock") !== null ? r2(g("task-clock")) : null,
    context_switches: g("context-switches"),
    cpu_migrations: g("cpu-migrations"),
    page_faults: g("page-faults"),
    cycles: cyc,
    instructions: ins,
    ipc: cyc && cyc > 0 && ins !== null ? r3(ins / cyc) : null,
    branches: br,
    branch_misses: brm,
    branch_miss_pct: br && br > 0 && brm !== null ? r2((brm * 100) / br) : null,
    cache_references: cr,
    cache_misses: cm,
    cache_miss_pct: cr && cr > 0 && cm !== null ? r2((cm * 100) / cr) : null,
  };
};
const waitDwellWindow = ${waitDwellWindow.toString()};
const resolvePerfBin = () => {
  try {
    const dirs = fs.readdirSync("/usr/lib/linux-tools").sort().reverse();
    for (const d of dirs) {
      const p = path.join("/usr/lib/linux-tools", d, "perf");
      if (fs.existsSync(p)) return p;
    }
  } catch {}
  return "perf";
};

const stRes = spawnSync(cfg.arkBin, ["testmap", "status", cfg.testmap, "--json"], { encoding: "utf8" });
if (stRes.status !== 0) {
  emit({
    ok: false,
    error: (stRes.stderr || stRes.stdout || "ark testmap status failed").trim(),
    testmap: cfg.testmap,
    map: cfg.map,
    state: "missing",
    pid: null,
    dwell_requested_s: cfg.dwell,
    dwell_actual_s: 0,
    sections: { cpu: cfg.cpu, ram: cfg.ram, perf: cfg.perf },
    ram: null,
    cpu: null,
    tick: null,
    perf: null,
  }, 1);
}
const tm = JSON.parse(stRes.stdout);
const unit = tm.unit || ("ark-test-" + cfg.testmap + ".service");
const pidRes = spawnSync("systemctl", ["--user", "show", "-p", "MainPID", "--value", unit], { encoding: "utf8" });
const pid = Number((pidRes.stdout || "").trim()) || 0;
if (!pid || !fs.existsSync("/proc/" + pid + "/stat")) {
  emit({
    ok: false,
    error: "testmap '" + cfg.testmap + "' is " + (tm.state || "inactive") + " (no active server PID; start it with: bun tools/vps.ts testmap up " + cfg.testmap + " --map " + (tm.map || cfg.map) + " --wait)",
    testmap: cfg.testmap,
    map: tm.map || cfg.map,
    state: tm.state || "inactive",
    unit,
    pid: null,
    dwell_requested_s: cfg.dwell,
    dwell_actual_s: 0,
    sections: { cpu: cfg.cpu, ram: cfg.ram, perf: cfg.perf },
    ram: null,
    cpu: null,
    tick: null,
    perf: null,
  }, 1);
}

const clkRes = spawnSync("getconf", ["CLK_TCK"], { encoding: "utf8" });
const clkTck = Number((clkRes.stdout || "").trim()) || 100;
const stateDir = tm.state_dir || ("/srv/ark/testmaps/" + cfg.testmap + "/state");
const diagPath = path.join(stateDir, "server-diag.jsonl");
const telemPath = path.join(stateDir, "telemetry-latest.json");
const diagStartSize = fs.existsSync(diagPath) ? fs.statSync(diagPath).size : 0;

const t0 = performance.now();
const wallStart = Date.now();
const stat0 = parseStat(readText("/proc/" + pid + "/stat"));
const smaps0 = cfg.ram ? parseSmaps(readText("/proc/" + pid + "/smaps_rollup")) : null;
const ctxt0 = cfg.perf ? parseStatusCtxt(readText("/proc/" + pid + "/status")) : null;
const sched0 = cfg.perf ? parseSchedstat(readText("/proc/" + pid + "/schedstat")) : null;
let peakRssMb = smaps0 && smaps0.rss_mb !== null ? smaps0.rss_mb : null;

let perfPromise = null;
if (cfg.perf) {
  const perfBin = resolvePerfBin();
  const dwellMs = Math.max(100, Math.round(cfg.dwell * 1000));
  perfPromise = new Promise((resolvePerf) => {
    let errText = "";
    try {
      const p = spawn(perfBin, [
        "stat", "-p", String(pid), "-x", ",",
        "--timeout", String(dwellMs),
        "-e", "task-clock,context-switches,cpu-migrations,page-faults,cycles,instructions,branches,branch-misses,cache-references,cache-misses",
      ], { stdio: ["ignore", "pipe", "pipe"] });
      p.stdout.on("data", (d) => { errText += d.toString("utf8"); });
      p.stderr.on("data", (d) => { errText += d.toString("utf8"); });
      p.on("error", (e) => resolvePerf(String(e.message || e)));
      p.on("close", () => resolvePerf(errText));
    } catch (e) {
      resolvePerf(String(e && e.message ? e.message : e));
    }
  });
}

(async () => {
  const dwellMs = Math.max(100, Math.round(cfg.dwell * 1000));
  let watcher = null;
  if (cfg.ram && fs.existsSync(stateDir)) {
    try {
      watcher = fs.watch(stateDir, () => {
        const s = parseSmaps(readText("/proc/" + pid + "/smaps_rollup"));
        if (s.rss_mb !== null && (peakRssMb === null || s.rss_mb > peakRssMb)) peakRssMb = s.rss_mb;
      });
    } catch {}
  }
  await waitDwellWindow(dwellMs, perfPromise);
  if (watcher) { try { watcher.close(); } catch {} }

  const actualS = Math.max(0.05, (performance.now() - t0) / 1000);
  const wallEnd = Date.now();
  const stat1 = parseStat(readText("/proc/" + pid + "/stat"));
  const smaps1 = cfg.ram ? parseSmaps(readText("/proc/" + pid + "/smaps_rollup")) : null;
  const ctxt1 = cfg.perf ? parseStatusCtxt(readText("/proc/" + pid + "/status")) : null;
  const sched1 = cfg.perf ? parseSchedstat(readText("/proc/" + pid + "/schedstat")) : null;
  const perfRaw = perfPromise ? await perfPromise : null;

  if (smaps1 && smaps1.rss_mb !== null && (peakRssMb === null || smaps1.rss_mb > peakRssMb)) {
    peakRssMb = smaps1.rss_mb;
  }

  let ramOut = null;
  if (cfg.ram && smaps1) {
    const tot = smaps1.rss_mb !== null ? r2(smaps1.rss_mb + (smaps1.swap_mb || 0)) : null;
    ramOut = {
      rss_mb: smaps1.rss_mb,
      pss_mb: smaps1.pss_mb,
      swap_mb: smaps1.swap_mb,
      swap_pss_mb: smaps1.swap_pss_mb,
      private_dirty_mb: smaps1.private_dirty_mb,
      shared_clean_mb: smaps1.shared_clean_mb,
      total_rss_plus_swap_mb: tot,
      rss_delta_mb: smaps0 && smaps0.rss_mb !== null && smaps1.rss_mb !== null ? r2(smaps1.rss_mb - smaps0.rss_mb) : null,
      pss_delta_mb: smaps0 && smaps0.pss_mb !== null && smaps1.pss_mb !== null ? r2(smaps1.pss_mb - smaps0.pss_mb) : null,
      swap_delta_mb: smaps0 && smaps0.swap_mb !== null && smaps1.swap_mb !== null ? r2(smaps1.swap_mb - smaps0.swap_mb) : null,
      peak_rss_mb: peakRssMb,
    };
  }

  let cpuOut = null;
  if (cfg.cpu && stat0 && stat1) {
    const du = Math.max(0, stat1.utime - stat0.utime);
    const ds = Math.max(0, stat1.stime - stat0.stime);
    const userPct = r2((du / clkTck / actualS) * 100);
    const sysPct = r2((ds / clkTck / actualS) * 100);
    cpuOut = {
      user_pct: userPct,
      sys_pct: sysPct,
      total_pct: r2(userPct + sysPct),
      threads: stat1.threads,
      minor_faults_per_sec: r2(Math.max(0, stat1.minflt - stat0.minflt) / actualS),
      major_faults_per_sec: r2(Math.max(0, stat1.majflt - stat0.majflt) / actualS),
    };
  }

  const telem = readJson(telemPath);
  let lastHeartbeat = null;
  let dwellHitches = 0;
  if (fs.existsSync(diagPath)) {
    const allDiag = readText(diagPath);
    const lines = allDiag.trim().split(/\\r?\\n/).filter(Boolean);
    for (let i = lines.length - 1; i >= 0; i--) {
      try {
        const rec = JSON.parse(lines[i]);
        if (rec.kind === "heartbeat") { lastHeartbeat = rec; break; }
      } catch {}
    }
    const buf = fs.readFileSync(diagPath);
    if (buf.length > diagStartSize) {
      const tail = buf.subarray(diagStartSize).toString("utf8");
      for (const line of tail.split(/\\r?\\n/)) {
        if (line.includes('"kind":"hitch"')) dwellHitches++;
      }
    }
  }
  const tickOut = (telem || lastHeartbeat) ? {
    target_hz: telem && telem.tick ? (telem.tick.target_hz ?? null) : null,
    tick_hz: telem && telem.tick && telem.tick.tick_hz != null ? r2(telem.tick.tick_hz) : (lastHeartbeat ? lastHeartbeat.tick_hz ?? null : null),
    mean_ms: telem && telem.tick && telem.tick.mean_ms != null ? r2(telem.tick.mean_ms) : (lastHeartbeat ? lastHeartbeat.mean_ms ?? null : null),
    p50_ms: telem && telem.tick && telem.tick.p50_ms != null ? r2(telem.tick.p50_ms) : null,
    p95_ms: telem && telem.tick && telem.tick.p95_ms != null ? r2(telem.tick.p95_ms) : (lastHeartbeat ? lastHeartbeat.p95_ms ?? null : null),
    p99_ms: telem && telem.tick && telem.tick.p99_ms != null ? r2(telem.tick.p99_ms) : null,
    max_ms: telem && telem.tick && telem.tick.max_ms != null ? r2(telem.tick.max_ms) : (lastHeartbeat ? lastHeartbeat.max_ms ?? null : null),
    hitches_100ms: telem && telem.tick ? (telem.tick.hitches_100ms ?? null) : null,
    hitches_500ms: telem && telem.tick ? (telem.tick.hitches_500ms ?? null) : null,
    world_clock_rate: telem && telem.tick && telem.tick.world_clock_rate != null ? r3(telem.tick.world_clock_rate) : null,
    hottest_phase: lastHeartbeat ? (lastHeartbeat.hottest_phase ?? null) : null,
    diag_hitches_during_dwell: dwellHitches,
    online_players: telem && telem.world ? (telem.world.online_players ?? null) : null,
    wild_dinos: telem && telem.world ? (telem.world.wild_dinos ?? null) : null,
    tamed_dinos: telem && telem.world ? (telem.world.tamed_dinos ?? null) : null,
    total_actors: telem && telem.world ? (telem.world.total_actors ?? null) : null,
    uobject_count: telem && telem.world ? (telem.world.uobject_count ?? null) : null,
  } : null;

  let perfOut = null;
  if (cfg.perf) {
    perfOut = parsePerf(perfRaw || "");
    if (sched0 && sched1) {
      perfOut.sched_run_ms = r2(Math.max(0, sched1.run_ns - sched0.run_ns) / 1e6);
      perfOut.sched_wait_ms = r2(Math.max(0, sched1.wait_ns - sched0.wait_ns) / 1e6);
      perfOut.sched_slices = Math.max(0, sched1.slices - sched0.slices);
    }
    if (ctxt0 && ctxt1 && ctxt0.vol !== null && ctxt1.vol !== null) {
      perfOut.voluntary_ctxt_switches = Math.max(0, ctxt1.vol - ctxt0.vol);
    }
    if (ctxt0 && ctxt1 && ctxt0.nonvol !== null && ctxt1.nonvol !== null) {
      perfOut.nonvoluntary_ctxt_switches = Math.max(0, ctxt1.nonvol - ctxt0.nonvol);
    }
  }

  emit({
    ok: true,
    testmap: cfg.testmap,
    map: tm.map || cfg.map,
    state: tm.state || "active",
    unit,
    pid,
    dwell_requested_s: cfg.dwell,
    dwell_actual_s: r2(actualS),
    clk_tck: clkTck,
    sections: { cpu: cfg.cpu, ram: cfg.ram, perf: cfg.perf },
    ram: ramOut,
    cpu: cpuOut,
    tick: tickOut,
    perf: perfOut,
    arkbench: summarizeArkbenchWindow(readText("/srv/ark/bench/test-" + cfg.testmap + ".stats"), wallStart, wallEnd),
  }, 0);
})();`;
}

/** Builds exact `watch-run ssh ...` arguments so no detached grandchild or SSH pipe can ever hang. */
export function buildBenchTestmapWatchRunArgs(
  opts: BenchTestmapOptions,
  sshHost = SSH_HOST,
  arkBin = ARK_BIN,
): string[] {
  const remoteCmd = `bun ${shQuote(benchTestmapRemotePath())} ${encodeBenchTestmapConfig(benchTestmapConfig(opts, arkBin))}`;
  if (Buffer.byteLength(remoteCmd) > WATCH_RUN_SSH_MAX_CMD_BYTES) {
    throw new Error(`bench-testmap remote command is ${Buffer.byteLength(remoteCmd)} B, over the ${WATCH_RUN_SSH_MAX_CMD_BYTES} B watch-run ssh budget`);
  }
  const stallSec = Math.max(30, Math.ceil(opts.dwell) + 30);
  const timeoutSec = Math.ceil(opts.dwell) + 90;
  return [
    "ssh",
    "--stall",
    `${stallSec}s`,
    "--timeout",
    `${timeoutSec}s`,
    "--kill-after",
    "5s",
    "-o",
    "BatchMode=yes",
    sshHost,
    "--",
    remoteCmd,
  ];
}

/** Extracts and validates the JSON payload emitted by the remote bench-testmap collector. */
export function parseBenchTestmapOutput(stdout: string): BenchTestmapResult {
  const idx = stdout.lastIndexOf(BENCH_TESTMAP_MARKER);
  if (idx < 0) {
    throw new Error(`Missing ${BENCH_TESTMAP_MARKER} in remote output:\n${stdout.trim().slice(0, 400)}`);
  }
  const rawJson = stdout.slice(idx + BENCH_TESTMAP_MARKER.length).trim();
  const parsed = JSON.parse(rawJson) as BenchTestmapResult;
  if (typeof parsed !== "object" || parsed === null || typeof parsed.testmap !== "string") {
    throw new Error("Malformed bench-testmap JSON payload");
  }
  return parsed;
}

const fmtNum = (n: number | null | undefined, digits = 1, suffix = ""): string =>
  n === null || n === undefined || !Number.isFinite(n) ? "n/a" : `${n.toFixed(digits)}${suffix}`;

const fmtDelta = (n: number | null | undefined, digits = 1, suffix = ""): string => {
  if (n === null || n === undefined || !Number.isFinite(n)) return "";
  const sign = n >= 0 ? "+" : "";
  return ` (${sign}${n.toFixed(digits)}${suffix})`;
};

/** Formats a compact, scannable multi-line summary of the benchmark run. */
export function formatBenchTestmapSummary(r: BenchTestmapResult): string {
  if (!r.ok) {
    return `[bench-testmap] ${r.testmap} (${r.map}, state=${r.state}): ERROR — ${r.error ?? "unknown failure"}`;
  }
  const lines: string[] = [];
  lines.push(
    `bench-testmap ${r.testmap} (${r.map}, state=${r.state}, pid=${r.pid ?? "?"}, dwell=${r.dwell_actual_s.toFixed(2)}s/${r.dwell_requested_s}s)`,
  );

  if (r.ram) {
    const m = r.ram;
    lines.push(
      `  RAM:  RSS ${fmtNum(m.rss_mb, 1, " MiB")}${fmtDelta(m.rss_delta_mb, 1, " MiB")} | PSS ${fmtNum(m.pss_mb, 1, " MiB")} | Swap ${fmtNum(m.swap_mb, 1, " MiB")} | PrivDirty ${fmtNum(m.private_dirty_mb, 1, " MiB")} | PeakRSS ${fmtNum(m.peak_rss_mb, 1, " MiB")}`,
    );
  }

  if (r.cpu) {
    const c = r.cpu;
    lines.push(
      `  CPU:  total ${fmtNum(c.total_pct, 2, "%")} (user ${fmtNum(c.user_pct, 2, "%")}, sys ${fmtNum(c.sys_pct, 2, "%")}) | threads ${c.threads ?? "?"} | faults min=${fmtNum(c.minor_faults_per_sec, 1, "/s")} maj=${fmtNum(c.major_faults_per_sec, 1, "/s")}`,
    );
  }

  if (r.tick) {
    const t = r.tick;
    const worldParts = [
      t.online_players !== null ? `players=${t.online_players}` : "",
      t.wild_dinos !== null ? `wild=${t.wild_dinos}` : "",
      t.total_actors !== null ? `actors=${t.total_actors}` : "",
      t.uobject_count !== null ? `uobjs=${t.uobject_count}` : "",
    ].filter(Boolean);
    lines.push(
      `  Tick: ${fmtNum(t.tick_hz, 2, " Hz")} (target ${fmtNum(t.target_hz, 0, " Hz")}) | mean ${fmtNum(t.mean_ms, 2, " ms")} | p50 ${fmtNum(t.p50_ms, 2, " ms")} | p95 ${fmtNum(t.p95_ms, 2, " ms")} | p99 ${fmtNum(t.p99_ms, 2, " ms")} | hitches(>100ms=${t.hitches_100ms ?? "?"}, dwell=${t.diag_hitches_during_dwell ?? 0})${t.hottest_phase ? ` | hot=${t.hottest_phase}` : ""}`,
    );
    if (worldParts.length) {
      lines.push(`  World: ${worldParts.join(" | ")}`);
    }
  }

  if (r.perf) {
    const p = r.perf;
    if (p.available) {
      lines.push(
        `  Perf: IPC ${fmtNum(p.ipc, 3)} | cycles ${p.cycles ?? "n/a"} | insns ${p.instructions ?? "n/a"} | cache-miss ${fmtNum(p.cache_miss_pct, 2, "%")} | branch-miss ${fmtNum(p.branch_miss_pct, 2, "%")} | ctxt ${p.context_switches ?? "n/a"} | task-clock ${fmtNum(p.task_clock_ms, 1, " ms")}`,
      );
    } else {
      const fb = [
        p.sched_run_ms !== undefined && p.sched_run_ms !== null ? `sched-run=${p.sched_run_ms.toFixed(1)}ms` : "",
        p.sched_wait_ms !== undefined && p.sched_wait_ms !== null ? `sched-wait=${p.sched_wait_ms.toFixed(1)}ms` : "",
        p.voluntary_ctxt_switches !== undefined && p.voluntary_ctxt_switches !== null ? `vol-ctxt=${p.voluntary_ctxt_switches}` : "",
        p.nonvoluntary_ctxt_switches !== undefined && p.nonvoluntary_ctxt_switches !== null ? `nonvol-ctxt=${p.nonvoluntary_ctxt_switches}` : "",
      ].filter(Boolean);
      lines.push(
        `  Perf: hw counters unavailable (${p.note || "perf restricted"})${fb.length ? ` | proc fallback: ${fb.join(", ")}` : ""}`,
      );
    }
  }

  return lines.join("\n");
}

export async function cmdBenchTestmap(args: string[]): Promise<void> {
  if (args.includes("-h") || args.includes("--help")) {
    console.log(benchTestmapUsage());
    process.exit(0);
  }

  let opts: BenchTestmapOptions;
  try {
    opts = parseBenchTestmapArgs(args);
  } catch (e) {
    console.error(`[bench-testmap] ${e instanceof Error ? e.message : String(e)}\n\n${benchTestmapUsage()}`);
    process.exit(2);
  }

  const watchRunArgs = buildBenchTestmapWatchRunArgs(opts, SSH_HOST, ARK_BIN);
  if (opts.dryRun) {
    if (opts.json) {
      console.log(JSON.stringify({ dry_run: true, options: opts, command: ["watch-run", ...watchRunArgs] }, null, 2));
    } else {
      console.log(`[bench-testmap] dry-run: testmap=${opts.testmap} map=${opts.map} dwell=${opts.dwell}s sections=${JSON.stringify({ cpu: opts.cpu, ram: opts.ram, perf: opts.perf })}`);
      console.log(`watch-run ${watchRunArgs.join(" ")}`);
    }
    process.exit(0);
  }

  const script = buildBenchTestmapRemoteScript();
  const remotePath = benchTestmapRemotePath(script);
  const up = sshExec(buildBenchTestmapUploadCommand(remotePath), { input: script, capture: true });
  if (up.status !== 0) {
    console.error(`[bench-testmap] collector upload to ${SSH_HOST}:${remotePath} failed (exit ${up.status}): ${String(up.stderr).trim()}`);
    process.exit(1);
  }

  const res = spawnSync("watch-run", watchRunArgs, {
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  });

  if (res.error) {
    console.error(`[bench-testmap] failed to launch watch-run: ${res.error.message}`);
    process.exit(1);
  }

  const stdout = res.stdout ?? "";
  const stderr = res.stderr ?? "";
  try {
    const parsed = parseBenchTestmapOutput(stdout);
    if (opts.json) {
      console.log(JSON.stringify(parsed, null, 2));
    } else {
      console.log(formatBenchTestmapSummary(parsed));
    }
    process.exit(parsed.ok ? 0 : 1);
  } catch (e) {
    console.error(`[bench-testmap] ${e instanceof Error ? e.message : String(e)}`);
    if (stderr.trim()) console.error(stderr.trim());
    process.exit(res.status || 1);
  }
}

// Native Rust `ark-server` parity engine (`--engine-b rust`):
//   1. Builds release `games/evolved/ark-server` exclusively on Linux cloud compute (`compute run`,
//      never Jon's local cargo.exe and never `build-box`) and uploads the binary to the parity host
//      (`/srv/ark/parity/runs/<id>/ark-server`) with SHA-256 verification.
//   2. Builds or resolves Side A's `libarkfix.so` + `liblivemods.so` directly on the target parity
//      host (e.g. `game-server`) or via cloud compute without ever touching `build-box`.
//   3. On the parity host (called from `box.ts`), boots Side A (stock C++ `ShooterGameServer`,
//      `ARKFIX_MASK=0`) and Side B (native Rust `ark-server --parity-out`) from the exact same
//      byte-identical `.ark` save copy, config, mods, seed, and empty/route durations on disjoint
//      pinned CPU cores (`AllowedCPUs=` + `taskset`), measures OS CPU-s, steady/peak RSS, PSS,
//      boot time, tick ms/FPS, and `.ark` save size identically for both sides, feeds both JSONL
//      traces directly into `tools/parity/diff.ts`, and produces a complete JSON + text report.
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, isAbsolute, join, resolve, sep } from "node:path";
import { shQuote, SSH_OPTS, withCargoPath } from "../../ark-render/tools/lib/ssh.ts";
import {
  BOX_TRIPLE,
  COMPUTE_NEED,
  COMPUTE_NO_MACHINE,
  COMPUTE_PREFLIGHT_FAILED,
  compiledCrates,
  computeCommand,
  glibcFits,
} from "../../ark-render/tools/vps/offbox.ts";
import { ROOT, STOCK_TICK } from "./cases.ts";
import { compare, type MetricDiff, type ParityVerdict, verdictTable } from "./diff.ts";
import { floorText, movementFloor } from "./floor.ts";
import type { Boot, ParityRecord, Resources } from "./ledger.ts";
import { type PhaseSummary, parseProbe, type ProbeRun } from "./probe.ts";
import {
  bootScript,
  bootText,
  bootVerdict,
  claimCpusScript,
  hostBusy,
  hostScript,
  hostText,
  measureScript,
  parseClaimCpus,
  parseHost,
  parseMeasure,
  parseSettle,
  peekScript,
  pinCpuScript,
  planStart,
  PROGRESS_LINE,
  ramSlots,
  recordSide,
  releaseCpusScript,
  requestText,
  resources,
  type RunPlan,
  settleScript,
  sideOfPlan,
  testmapPrefix,
  tickAtBoot,
  upWithMask,
} from "./steps.ts";
import { type Exec, type PlanResult, PSI_WARN_PCT, type WaveHooks } from "./wave.ts";

export const RUST_ENGINE_BIN = "ark-server";
export const RUST_COMPUTE_NEED = COMPUTE_NEED;
export const DEFAULT_RUST_PARITY_HOST = "game-server";

/** Standalone crates required to compile `games/evolved/ark-server` on Linux cloud compute. */
export const RUST_SERVER_CRATES = [
  "helpers/ark-contracts",
  "games/evolved/ue-archive",
  "games/evolved/ark-save",
  "games/evolved/ark-package",
  "games/evolved/ark-world",
  "games/evolved/ark-physics",
  "games/evolved/ark-movement",
  "games/evolved/ark-bpvm",
  "games/evolved/ark-bp-thunks",
  "games/evolved/ark-handover",
  "games/evolved/ark-server-net",
  "games/evolved/ark-ai",
  "games/evolved/ark-gameplay",
  "games/evolved/ark-mods-runtime",
  "games/evolved/ark-native-diag",
  "games/evolved/ark-server",
] as const;

export type EngineKind = "cpp" | "rust";

export interface RustEnginePlan {
  /** Remote path to the uploaded release `ark-server` binary inside the run dir. */
  binary: string;
  /** SHA-256 of the uploaded `ark-server` binary. */
  sha256: string;
  /** File size of the uploaded `ark-server` binary in bytes. */
  size_bytes: number;
  /** Where cloud compute built it (e.g. `boat:bx_...` or `prebuilt`). */
  place: string;
  /** Cloud build wall time in ms (0 when using `--rust-bin`). */
  build_ms: number;
  engine_b: "rust";
  /** Target tick rate for Side B (`ark-server --tick-hz`). */
  tick_hz: number;
  /** Optional host name recorded in the report. */
  host?: string;
  /** Optional explicit comma-separated Workshop mod IDs (or `""` for vanilla) passed to both sides. */
  mods?: string;
  /** `"baseline-replay"` when Side A is a saved Stock trace (debug iteration only; never an official record). */
  mode?: "live" | "baseline-replay";
  /** Pass `--no-sleep` to `ark-server` (baseline-replay fast Rust iteration). */
  fastRust?: boolean;
  /** A live run also emits the Stock baseline report the PC files under `--save-stock-baseline <dir>`. */
  saveStockBaseline?: boolean;
  /** The saved Stock ground truth a baseline-replay run grades against (embedded by the PC). */
  baseline?: StockBaseline;
}

/** Printed in every baseline-replay run: the saved trace is for fast iteration, never a landing proof. */
export const BASELINE_REPLAY_HEADER = "[baseline-replay — debug iteration only; run live A/B for final proof]";

/** TTL for a remote `ark-server` systemd unit: an interrupted run can never leave an orphan behind. */
export const RUST_UNIT_RUNTIME_MAX_SEC = 1800;

export interface StockBaselineSideA {
  boot_ms?: number | null;
  boot_cpu_s?: number | null;
  cpu_pct_empty?: number | null;
  cpu_pct_route?: number | null;
  cpu_s_empty?: number | null;
  cpu_s_route?: number | null;
  cpu_pin?: string | null;
  rss_mb?: number | null;
  rss_peak_mb?: number | null;
  save_bytes?: number | null;
}

/** Saved Stock C++ ground truth for one map: `<dir>/<map>.json` from `--save-stock-baseline`. */
export interface StockBaseline {
  schema: 1;
  mode: "stock-baseline";
  map: string;
  seed: number;
  seconds: { empty: number; route: number };
  tick_hz: number;
  start_world: number;
  waypoints: number[][];
  /** Full Stock C++ probe trace (`stock-trace.jsonl` content), graded verbatim by `diff.ts`. */
  stock_trace_jsonl: string;
  save_sha256?: string;
  save_bytes?: number | null;
  /** Remote `.ark` on the parity host the saving run booted Rust from (replay starts from the same bytes). */
  save_file_remote?: string;
  config_dir_remote?: string;
  active_mods?: string;
  commit?: string;
  saved_at: string;
  side_a?: StockBaselineSideA;
}

export const OFFICIAL_RECORDS_DIR = resolve(ROOT, "tools", "parity", "records");

/** Baseline dirs are explicit user-chosen ground-truth stores, never the official parity records. */
export function assertNotOfficialRecordsDir(dir: string): string {
  const abs = isAbsolute(dir) ? resolve(dir) : resolve(ROOT, dir);
  if (abs === OFFICIAL_RECORDS_DIR || abs.startsWith(`${OFFICIAL_RECORDS_DIR}${sep}`)) {
    throw new Error(`refusing to use the official parity records dir as a stock baseline dir: ${abs} (baseline-replay is debug iteration only, never an official record)`);
  }
  return abs;
}

export const baselineFileName = (map: string) => `${map}.json`;
export const stockBaselineReportName = (map: string) => `stock-baseline-${map.toLowerCase()}.json`;
export const baselinePath = (dir: string, map: string) => join(assertNotOfficialRecordsDir(dir), baselineFileName(map));

function baselineFlagValue(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  if (i < 0) return undefined;
  const v = (args[i + 1] ?? "").trim();
  if (!v || v.startsWith("--")) throw new Error(`${name} needs a directory value`);
  return v;
}

/** `--save-stock-baseline <dir>` / `--against-baseline <dir>` / `--fast-rust` from CLI args. */
export function parseBaselineArgs(args: string[]): { saveDir?: string; againstDir?: string; fastRust: boolean } {
  const saveDir = baselineFlagValue(args, "--save-stock-baseline");
  const againstDir = baselineFlagValue(args, "--against-baseline");
  const fastRust = args.includes("--fast-rust");
  if (saveDir && againstDir) throw new Error("--save-stock-baseline and --against-baseline are mutually exclusive (save from a live run, or replay a saved one)");
  if (fastRust && !againstDir) throw new Error("--fast-rust passes --no-sleep to ark-server and only makes sense with --against-baseline <dir>");
  if (saveDir) assertNotOfficialRecordsDir(saveDir);
  if (againstDir) assertNotOfficialRecordsDir(againstDir);
  return { ...(saveDir ? { saveDir } : {}), ...(againstDir ? { againstDir } : {}), fastRust };
}

export function validateStockBaseline(raw: unknown, map?: string): StockBaseline {
  const b = raw as Partial<StockBaseline> | null;
  if (!b || b.schema !== 1 || b.mode !== "stock-baseline") throw new Error("not a stock baseline (schema 1, mode 'stock-baseline' expected)");
  if (!b.map || typeof b.map !== "string") throw new Error("stock baseline has no map");
  if (map && b.map !== map) throw new Error(`stock baseline is for map ${b.map}, not ${map}`);
  if (!Number.isFinite(b.start_world)) throw new Error(`stock baseline for ${b.map} has no finite start_world`);
  if (!Array.isArray(b.waypoints) || !b.waypoints.every((w) => Array.isArray(w) && w.length >= 3 && w.every((n) => Number.isFinite(n)))) {
    throw new Error(`stock baseline for ${b.map} has malformed waypoints`);
  }
  if (!b.stock_trace_jsonl?.trim()) throw new Error(`stock baseline for ${b.map} carries no stock trace`);
  if (!Number.isFinite(b.seed) || !b.seconds || !Number.isFinite(b.seconds.empty) || !Number.isFinite(b.seconds.route)) {
    throw new Error(`stock baseline for ${b.map} has no seed/seconds timing config`);
  }
  return b as StockBaseline;
}

/** Builds the baseline object a live Stock run saves for later `--against-baseline` replay. */
export function buildStockBaseline(input: {
  map: string;
  seed: number;
  seconds: { empty: number; route: number };
  tickHz: number;
  startWorld: number;
  waypoints: number[][];
  stockTraceJsonl: string;
  saveSha256?: string;
  saveBytes?: number | null;
  saveFileRemote?: string;
  configDirRemote?: string;
  activeMods?: string;
  commit?: string;
  savedAt?: string;
  sideA?: StockBaselineSideA;
}): StockBaseline {
  return validateStockBaseline({
    schema: 1,
    mode: "stock-baseline",
    map: input.map,
    seed: input.seed,
    seconds: input.seconds,
    tick_hz: input.tickHz,
    start_world: input.startWorld,
    waypoints: input.waypoints,
    stock_trace_jsonl: input.stockTraceJsonl,
    ...(input.saveSha256 ? { save_sha256: input.saveSha256 } : {}),
    ...(input.saveBytes !== undefined ? { save_bytes: input.saveBytes } : {}),
    ...(input.saveFileRemote ? { save_file_remote: input.saveFileRemote } : {}),
    ...(input.configDirRemote ? { config_dir_remote: input.configDirRemote } : {}),
    ...(input.activeMods !== undefined ? { active_mods: input.activeMods } : {}),
    ...(input.commit ? { commit: input.commit } : {}),
    saved_at: input.savedAt ?? new Date().toISOString(),
    ...(input.sideA ? { side_a: input.sideA } : {}),
  });
}

/** Reads `<dir>/<map>.json` (refusing the official records dir) and validates it for `map`. */
export function readStockBaseline(dir: string, map: string): StockBaseline {
  const path = baselinePath(dir, map);
  if (!existsSync(path)) throw new Error(`no stock baseline at ${path} (save one first: openark parity run --engine-b rust --save-stock-baseline <dir>)`);
  return validateStockBaseline(JSON.parse(readFileSync(path, "utf8")) as unknown, map);
}

/** Writes `<dir>/<map>.json`, creating the dir; never the official records dir. Returns the path. */
export function writeStockBaseline(dir: string, map: string, baseline: StockBaseline): string {
  const valid = validateStockBaseline(baseline, map);
  const path = baselinePath(dir, map);
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, `${JSON.stringify(valid, null, 2)}\n`);
  return path;
}

/** The `systemd-run --user` prefix for a remote `ark-server` unit, TTL-bounded so no orphan survives. */
export function rustSystemdRunPrefix(unitName: string, cpuPin: string, workDir: string, runtimeMaxSec = RUST_UNIT_RUNTIME_MAX_SEC): string {
  const unit = `ark-test-${unitName}.service`;
  return `systemd-run --user --quiet --unit=${shQuote(unit)} -p RemainAfterExit=yes -p RuntimeMaxSec=${runtimeMaxSec} -p AllowedCPUs=${shQuote(cpuPin)} -p CPUAccounting=yes -p MemoryAccounting=yes -p WorkingDirectory=${shQuote(workDir)}`;
}

export type ParityRunPlan = RunPlan & { rust?: RustEnginePlan };

export interface RustEngineBuild {
  localPath: string;
  sha256: string;
  sizeBytes: number;
  place: string;
  buildMs: number;
  glibc: string;
  compiled: string[];
}

export interface RustProcSample {
  t: number;
  ticks: number;
  rss_kb: number;
  pss_kb: number;
  hwm_kb: number;
  psi_us: number | null;
  pin: string | null;
}

export interface RustStdoutSummary {
  verdict: string | null;
  map: string | null;
  cold_boot_ms: number | null;
  steady_rss_mib: number | null;
  ticks: number | null;
  target_hz: number | null;
  tick_mean_ms: number | null;
  tick_p95_ms: number | null;
  tick_p99_ms: number | null;
  tick_max_ms: number | null;
  save_export_mb: number | null;
  save_reparse_identical: boolean | null;
}

export interface RustMeasureParsed {
  timedOut: boolean;
  hz: number;
  t0: number | null;
  tEnd: number | null;
  exitCode: number;
  cgroupCpuNs: number | null;
  cgroupMemPeakBytes: number | null;
  saveBytes: number | null;
  samples: RustProcSample[];
  stdout: string;
  summary: RustStdoutSummary;
  parityJsonl: string;
  diagJsonl: string;
}

export interface SideReportMetrics {
  engine: "cpp-stock" | "rust-ark-server";
  cpu_pin: string | null;
  boot_ms: number | null;
  boot_cpu_s: number | null;
  cpu_pct_empty: number | null;
  cpu_pct_route: number | null;
  cpu_s_empty: number | null;
  cpu_s_route: number | null;
  cpu_s_total: number | null;
  cpu_psi_some_pct_empty: number | null;
  cpu_psi_some_pct_route: number | null;
  rss_mb: number | null;
  rss_peak_mb: number | null;
  pss_mb: number | null;
  fps_empty: number | null;
  fps_route: number | null;
  tick_mean_ms: number | null;
  tick_p95_ms: number | null;
  tick_p99_ms: number | null;
  tick_max_ms: number | null;
  save_bytes: number | null;
  save_mb: number | null;
}

export interface WorldComparisonRow {
  metric: string;
  phase: "empty" | "route" | "info";
  a: number | null;
  b: number | null;
  delta: number | null;
  ok: boolean | null;
  why?: string;
}

export interface StockVsRustReport {
  schema: 1;
  run_id: string;
  at: string;
  commit: string;
  host: string;
  map: string;
  active_mods?: string;
  freeze_wild?: boolean;
  /** `"baseline-replay"` for saved-baseline debug runs (never an official record). */
  mode?: "baseline-replay";
  save_sha256: string;
  seconds: { empty: number; route: number };
  seed: number;
  rust_binary_sha256: string;
  rust_binary_bytes: number;
  rust_build_place: string;
  arkfix_sha256: string;
  livemods_sha256: string;
  side_a: SideReportMetrics;
  side_b: SideReportMetrics;
  rust_boot_diag?: Record<string, string>;
  world: WorldComparisonRow[];
  verdict: {
    status: "PASS" | "FAIL" | "INVALID";
    pass: boolean;
    problems: string[];
    failed_count: number;
    total_metrics: number;
    failed: MetricDiff[];
    metrics: MetricDiff[];
  };
  table: string;
}

export interface RustPlanResult extends PlanResult {
  /** Extra named report files written under `<runDir>/reports/<name>` and fetched by `collect`. */
  reports: Record<string, string>;
}

/** Parses `--engine-b <cpp|rust>` from CLI args; defaults to `"cpp"`. */
export function parseEngineB(args: string[]): EngineKind {
  const i = args.indexOf("--engine-b");
  if (i < 0) return "cpp";
  const raw = (args[i + 1] ?? "").trim().toLowerCase();
  if (raw === "cpp" || raw === "rust") return raw;
  throw new Error(`--engine-b must be 'cpp' or 'rust' (got '${raw || ""}')`);
}

/** True when a run plan uses native Rust `ark-server` as Side B. */
export function hasRustSide(plan: ParityRunPlan): boolean {
  return plan.rust?.engine_b === "rust";
}

/**
 * Generates the remote Linux bash script run via `compute` to build release `games/evolved/ark-server`
 * into a warm persistent cache workspace (`$BASE/ws` + `$BASE/target`), copying only the compiled
 * binary into `$PWD/<outRel>/ark-server` for `--out`.
 */
export function rustBuildScript(outRel: string, crates: readonly string[] = RUST_SERVER_CRATES): string {
  const quotedCrates = crates.map(shQuote).join(" ");
  const minimalRootManifest = [
    "[workspace]",
    'resolver = "3"',
    'members = ["helpers/ark-contracts", "games/evolved/ark-package", "games/evolved/ark-save", "games/evolved/ue-archive"]',
    "",
    "[workspace.lints.rust]",
    'warnings = "deny"',
    "",
  ].join("\n");
  return `set -euo pipefail
OUT="$PWD/${outRel}"
BASE="\${CARGO_TARGET_DIR:-$HOME/.cache/openark-rust-server}-arkserver"
S="$BASE/ws"
mkdir -p "$BASE" "$S" "$BASE/target"
if command -v flock >/dev/null 2>&1; then exec 9>"$BASE/lock"; flock 9; fi
if command -v rsync >/dev/null 2>&1; then
  rsync -rlp --checksum --delete --exclude=target --exclude=node_modules --exclude=.git -R ${quotedCrates} "$S/"
else
  rm -rf "$S/helpers" "$S/games"
  tar --exclude=target --exclude=node_modules --exclude=.git -cf - ${quotedCrates} | tar -C "$S" -xf -
fi
cat > "$S/Cargo.toml" <<'EOF'
${minimalRootManifest}EOF
CARGO_TARGET_DIR="$BASE/target" nice -n 5 cargo build --manifest-path "$S/games/evolved/ark-server/Cargo.toml" --target ${BOX_TRIPLE} --release --bin ${RUST_ENGINE_BIN} 2>&1
BIN="$BASE/target/${BOX_TRIPLE}/release/${RUST_ENGINE_BIN}"
rm -rf "$OUT" && mkdir -p "$OUT"
cp "$BIN" "$OUT/${RUST_ENGINE_BIN}"
chmod 755 "$OUT/${RUST_ENGINE_BIN}"
echo "RUST_ENGINE_GLIBC $(objdump -T "$BIN" 2>/dev/null | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1 || true)"
echo "RUST_ENGINE_SHA256 $(sha256sum "$BIN" | cut -c1-64)"
echo "RUST_ENGINE_BYTES $(stat -c%s "$BIN")"
`;
}

/** Builds the `compute` CLI argv to run `script` on Linux cloud compute and return `<outRel>/**`. */
export function rustComputeArgs(script: string, outRel: string, need = RUST_COMPUTE_NEED): string[] {
  const b64 = Buffer.from(script, "utf8").toString("base64");
  return ["--need", need, "--out", `${outRel}/**`, "bash", "-c", `echo ${b64} | base64 -d | bash`];
}

/** Runs SSH directly to `host` using repo-standard `SSH_OPTS` (never touches `build-box` unless `host === "ark"`). */
export async function sshToHost(
  host: string,
  cmd: string,
  o: { input?: string | Buffer; onLine?: (l: string) => void } = {},
): Promise<string> {
  let partial = "";
  const emit = o.onLine
    ? (chunk: Buffer) => {
        const lines = (partial + chunk.toString("utf8")).split("\n");
        partial = lines.pop() ?? "";
        for (const l of lines) o.onLine!(l);
      }
    : undefined;
  return await new Promise<string>((ok, fail) => {
    const p = spawn("ssh", [...SSH_OPTS, host, withCargoPath(`bash -c ${shQuote(cmd)} 2>&1`)], {
      stdio: [o.input !== undefined ? "pipe" : "ignore", "pipe", "pipe"],
      windowsHide: true,
    });
    const chunks: Buffer[] = [];
    const take = (d: Buffer) => {
      chunks.push(d);
      emit?.(d);
    };
    p.stdout!.on("data", take);
    p.stderr!.on("data", take);
    if (o.input !== undefined) {
      p.stdin!.write(o.input);
      p.stdin!.end();
    }
    p.on("error", (e) => fail(new Error(`ssh ${host} failed: ${e.message}`)));
    p.on("close", (code) => {
      const out = Buffer.concat(chunks).toString("utf8");
      if (code !== 0) fail(new Error(`remote step on ${host} failed (exit ${code}):\n${out.trim().split("\n").slice(-20).join("\n")}`));
      else ok(out);
    });
  });
}

/** Reads glibc version directly from `host` (e.g. `game-server`), never touching `build-box`. */
export async function hostGlibcVersion(host: string): Promise<string> {
  const out = await sshToHost(host, "getconf GNU_LIBC_VERSION");
  return out.match(/glibc (\S+)/)?.[1] ?? "";
}

/**
 * Builds release `games/evolved/ark-server` strictly on Linux cloud compute (`compute run`).
 * Never runs local `cargo.exe` and never builds on `build-box` or the parity host.
 */
export async function buildRustServerOffBox(
  targetHost: string,
  say: (s: string) => void = console.log,
): Promise<RustEngineBuild> {
  const cmd = computeCommand();
  if (!cmd) {
    throw new Error("compute CLI is not installed on PATH; --engine-b rust requires Linux cloud compute (never local cargo.exe or build-box)");
  }
  const label = `${process.pid}-${Date.now().toString(36)}`;
  const outRel = `target/parity/rust-build/${label}`;
  const script = rustBuildScript(outRel);
  const args = rustComputeArgs(script, outRel);
  say(`building release games/evolved/ark-server on Linux cloud compute (${RUST_COMPUTE_NEED})`);
  const t0 = performance.now();
  const { code, log } = await new Promise<{ code: number; log: string }>((done) => {
    const p = spawn(cmd[0]!, [...cmd.slice(1), ...args], {
      cwd: ROOT,
      stdio: ["ignore", "pipe", "pipe"],
      windowsHide: true,
    });
    let out = "";
    let pending = "";
    const handle = (chunk: Buffer) => {
      const text = chunk.toString("utf8");
      out += text;
      pending += text;
      const lines = pending.split(/\r?\n/);
      pending = lines.pop() ?? "";
      for (const l of lines) {
        if (/^(compute:|RUST_ENGINE_)|\s*(Compiling ark-|Finished |error(\[|:))/.test(l)) {
          say(`  ${l.trim()}`);
        }
      }
    };
    p.stdout.on("data", handle);
    p.stderr.on("data", handle);
    p.on("error", (e) => done({ code: 127, log: `${out}\n${e.message}` }));
    p.on("close", (c) => done({ code: c ?? 1, log: out }));
  });
  const buildMs = Math.round(performance.now() - t0);
  const place = log.match(/compute: ran on \S+ \(([^)]+)\)/)?.[1] ?? "compute";
  if (code === COMPUTE_NO_MACHINE || code === COMPUTE_PREFLIGHT_FAILED) {
    const why = log.match(/compute: degraded:[^\n]*/)?.[0] ?? `exit ${code}`;
    throw new Error(`Linux cloud compute had no machine for ark-server build (${why}); refusing to fall back to local cargo or build-box`);
  }
  const localPath = resolve(ROOT, outRel, RUST_ENGINE_BIN);
  if (code !== 0 || !existsSync(localPath)) {
    rmSync(resolve(ROOT, outRel), { recursive: true, force: true });
    const tail = log.trim().split(/\r?\n/).slice(-30).join("\n");
    throw new Error(`ark-server release build on compute (${place}) failed (exit ${code}):\n${tail}`);
  }
  const glibc = log.match(/^RUST_ENGINE_GLIBC GLIBC_(\S+)/m)?.[1] ?? "";
  const targetGlibc = await hostGlibcVersion(targetHost);
  if (glibc && targetGlibc && !glibcFits(glibc, targetGlibc)) {
    rmSync(resolve(ROOT, outRel), { recursive: true, force: true });
    throw new Error(`ark-server built on ${place} requires GLIBC_${glibc}, but ${targetHost} has glibc ${targetGlibc}`);
  }
  const bytes = readFileSync(localPath);
  const sha256 = createHash("sha256").update(bytes).digest("hex");
  const sizeBytes = statSync(localPath).size;
  say(`built ark-server on ${place} in ${(buildMs / 1000).toFixed(1)} s (${(sizeBytes / 1_048_576).toFixed(2)} MiB, sha256 ${sha256.slice(0, 12)}, GLIBC_${glibc || "?"} <= ${targetGlibc || "?"})`);
  return { localPath, sha256, sizeBytes, place, buildMs, glibc, compiled: compiledCrates(log) };
}

/** Uploads the compiled `ark-server` binary to `<remotePath>` on `host` and verifies its SHA-256. */
export async function uploadRustBinary(
  localPath: string,
  remotePath: string,
  host: string,
  say?: (s: string) => void,
): Promise<{ sha256: string; sizeBytes: number }> {
  const buf = readFileSync(localPath);
  const localSha = createHash("sha256").update(buf).digest("hex");
  const remoteDir = dirname(remotePath).replace(/\\/g, "/");
  say?.(`uploading ark-server (${(buf.length / 1_048_576).toFixed(2)} MiB) to ${host}:${remotePath}`);
  const out = await sshToHost(
    host,
    `mkdir -p ${shQuote(remoteDir)} && cat > ${shQuote(remotePath)} && chmod 755 ${shQuote(remotePath)} && sha256sum ${shQuote(remotePath)}`,
    { input: buf },
  );
  const remoteSha = out.match(/([0-9a-f]{64})/)?.[1] ?? "";
  if (remoteSha !== localSha) {
    throw new Error(`uploaded ark-server SHA-256 mismatch on ${host}: got ${remoteSha.slice(0, 12)}, expected ${localSha.slice(0, 12)}`);
  }
  return { sha256: localSha, sizeBytes: buf.length };
}

/**
 * Resolves `libarkfix.so` + `liblivemods.so` directly on `host` (e.g. `game-server`) without
 * ever touching `build-box`: uses explicit `--libs`, else the newest parity run's libs on `host`
 * (or builds them on Linux cloud compute and uploads directly to `host`).
 */
export async function resolveHostServerLibs(
  host: string,
  runId: string,
  explicitLibs: string | undefined,
  say: (s: string) => void,
): Promise<{ arkfix: string; livemods: string; hashes: { arkfix: string; livemods: string }; compiled: string }> {
  if (explicitLibs) {
    const dir = explicitLibs.replace(/\/+$/, "");
    const out = await sshToHost(
      host,
      `set -eu; f1=${shQuote(`${dir}/libarkfix.so`)}; f2=${shQuote(`${dir}/liblivemods.so`)}; test -f "$f1" && test -f "$f2"; echo "LIB1 $(sha256sum "$f1" | cut -c1-64)"; echo "LIB2 $(sha256sum "$f2" | cut -c1-64)"`,
    );
    const h1 = out.match(/^LIB1 ([0-9a-f]{64})$/m)?.[1];
    const h2 = out.match(/^LIB2 ([0-9a-f]{64})$/m)?.[1];
    if (!h1 || !h2) throw new Error(`missing libarkfix.so or liblivemods.so in ${dir} on ${host}`);
    return { arkfix: `${dir}/libarkfix.so`, livemods: `${dir}/liblivemods.so`, hashes: { arkfix: h1, livemods: h2 }, compiled: `prebuilt on ${host} (${dir})` };
  }

  // Check if `host` already has fresh Stage-105 parity libs from a recent run on `host` itself
  // (avoids touching build-box while Side A runs with ARKFIX_MASK=0 stock + livemods parity probe).
  const probe = await sshToHost(
    host,
    `for d in $(ls -1dt /srv/ark/parity/runs/*/libs 2>/dev/null); do
  if [ -f "$d/libarkfix.so" ] && [ -f "$d/liblivemods.so" ]; then
    echo "FOUND $d $(sha256sum "$d/libarkfix.so" | cut -c1-64) $(sha256sum "$d/liblivemods.so" | cut -c1-64)"
    exit 0
  fi
done
echo "NONE"`,
  );
  const found = probe.match(/^FOUND (\S+) ([0-9a-f]{64}) ([0-9a-f]{64})$/m);
  if (found) {
    const [, dir, h1, h2] = found;
    say(`using Stage-105 Side A libs already on ${host}: ${dir} (arkfix ${h1!.slice(0, 12)}, livemods ${h2!.slice(0, 12)}; zero build-box load)`);
    return { arkfix: `${dir}/libarkfix.so`, livemods: `${dir}/liblivemods.so`, hashes: { arkfix: h1!, livemods: h2! }, compiled: `host parity libs (${dir})` };
  }

  throw new Error(
    `no Stage-105 libarkfix.so + liblivemods.so found under /srv/ark/parity/runs/*/libs on ${host}; pass --libs <dir-on-${host}>`,
  );
}

// ---------- Box-side Rust engine launch, measurement, parsing & reporting ----------

export interface RustLaunchOpts {
  unitName: string;
  cpuPin: string;
  binary: string;
  workDir: string;
  map: string;
  saveFile: string;
  configDir: string;
  contentDir?: string;
  activeMods?: string;
  tickHz: number;
  emptySecs: number;
  routeSecs: number;
  seed: number;
  startWorld?: number;
  waypoints?: number[][];
  freezeWild?: boolean;
  /** Baseline-replay `--fast-rust`: pass `--no-sleep` so Rust runs as fast as it can tick. */
  fastRust?: boolean;
}

/** Builds the exact `ark-server` command line executed on Side B. */
export function rustServerArgs(o: RustLaunchOpts): string[] {
  const url = `${o.map}?listen?Port=0?QueryPort=0?RCONPort=0`;
  const startWorldArgs =
    o.startWorld !== undefined && Number.isFinite(o.startWorld)
      ? ["--parity-start-world", o.startWorld.toFixed(3)]
      : [];
  const waypointArgs =
    o.waypoints && o.waypoints.length > 0
      ? [
          "--parity-waypoints",
          o.waypoints.map((w) => `${Math.round(w[0]!)},${Math.round(w[1]!)},${Math.round(w[2]!)}`).join(";"),
        ]
      : [];
  const args = [
    url,
    ...(o.activeMods ? [`-ActiveMods=${o.activeMods}`] : []),
    "--content-dir",
    o.contentDir ?? "/srv/ark/server/ShooterGame/Content",
    "--save-file",
    o.saveFile,
    "--config-dir",
    o.configDir,
    "--tick-hz",
    String(o.tickHz),
    "--parity-out",
    `${o.workDir}/parity.jsonl`,
    "--parity-empty",
    String(o.emptySecs),
    "--parity-route",
    String(o.routeSecs),
    "--parity-seed",
    String(o.seed),
    ...startWorldArgs,
    ...waypointArgs,
    ...(o.freezeWild ? ["--freeze-wild"] : []),
    ...(o.fastRust ? ["--no-sleep"] : []),
    "--save-out",
    `${o.workDir}/out.ark`,
    "--diag-out",
    `${o.workDir}/diag.jsonl`,
  ];
  return args;
}

/**
 * Bash run on the parity host for Side B (`ark-server`):
 *   - Pins to `cpuPin` via BOTH `systemd-run --user -p AllowedCPUs=<cpu>` AND `taskset -c <cpu>`
 *     (so CPU affinity holds even when cgroup v2 `cpuset` isn't delegated to the user slice).
 *   - Samples `/proc/$PID` at 1 Hz (using `timeout 1 tail --pid=$PID -f /dev/null` for instant
 *     exit wakeup) to capture per-phase OS CPU-s, steady RSS, PSS, peak VmHWM, cgroup CPU PSI,
 *     and verified `Cpus_allowed_list`.
 *   - Captures kernel-accounted `CPUUsageNSec`, `MemoryPeak`, `ExecMainStatus`, output `.ark`
 *     save bytes, `stdout.log`, `parity.jsonl`, and `diag.jsonl`, then cleans up the transient unit.
 */
export function rustMeasureScript(o: RustLaunchOpts): string {
  const args = rustServerArgs(o).map(shQuote).join(" ");
  const unit = `ark-test-${o.unitName}.service`;
  // The probe advances in simulation ticks. A loaded Island measured 70 ms/tick
  // at a requested 30 Hz. Allow 3x real time plus boot, inside the unit hard stop.
  const timeoutS = Math.min(RUST_UNIT_RUNTIME_MAX_SEC - 15, 3 * (o.emptySecs + o.routeSecs) + 180);
  const runSh = `#!/bin/bash
set -euo pipefail
echo $$ > ${shQuote(`${o.workDir}/child.pid`)}
exec taskset -c ${shQuote(o.cpuPin)} ${shQuote(o.binary)} ${args} > ${shQuote(`${o.workDir}/stdout.log`)} 2>&1
`;
  return `set -u
HZ=$(getconf CLK_TCK); U=$(id -u)
mkdir -p ${shQuote(o.workDir)}
rm -f ${shQuote(`${o.workDir}/child.pid`)} ${shQuote(`${o.workDir}/parity.jsonl`)} ${shQuote(`${o.workDir}/diag.jsonl`)} ${shQuote(`${o.workDir}/out.ark`)} ${shQuote(`${o.workDir}/stdout.log`)}
printf '%s' ${shQuote(runSh)} > ${shQuote(`${o.workDir}/run.sh`)}
chmod 755 ${shQuote(`${o.workDir}/run.sh`)}
systemctl --user stop ${shQuote(unit)} 2>/dev/null || true
systemctl --user reset-failed ${shQuote(unit)} 2>/dev/null || true
T0=$(date +%s.%N)
echo "HZ $HZ"
echo "RUST_T0 $T0"
${rustSystemdRunPrefix(o.unitName, o.cpuPin, o.workDir)} /bin/bash ${shQuote(`${o.workDir}/run.sh`)}
echo "PINNED ${o.unitName} cpu=${o.cpuPin}"
PB=""
for _i in $(seq 1 60); do
  if [ -s ${shQuote(`${o.workDir}/child.pid`)} ]; then
    PB=$(cat ${shQuote(`${o.workDir}/child.pid`)})
    break
  fi
  sub=$(systemctl --user show -p SubState --value ${shQuote(unit)} 2>/dev/null || true)
  [ "$sub" = "exited" ] || [ "$sub" = "failed" ] || [ "$sub" = "dead" ] && break
  sleep 0.1
done
if [ -n "$PB" ]; then
  deadline=$(( $(date +%s) + ${timeoutS} ))
  while [ -d "/proc/$PB" ]; do
    now=$(date +%s.%N)
    ticks=$(awk '{print $14+$15}' /proc/$PB/stat 2>/dev/null || echo "")
    mem=$(awk '/^Rss:/{r=$2}/^Pss:/{p=$2}END{print (r==""?0:r)" "(p==""?0:p)}' /proc/$PB/smaps_rollup 2>/dev/null || echo "0 0")
    hwm=$(awk '/^VmHWM:/{print $2}' /proc/$PB/status 2>/dev/null || echo 0)
    pin=$(awk '/^Cpus_allowed_list:/{print $2}' /proc/$PB/status 2>/dev/null || echo "-")
    psi=$(awk '/^some /{for(i=1;i<=NF;i++) if($i~/^total=/){sub("total=","",$i); print $i}}' /sys/fs/cgroup/user.slice/user-$U.slice/user@$U.service/app.slice/${unit}/cpu.pressure 2>/dev/null || true)
    if [ -n "$ticks" ]; then
      echo "RSAMPLE $now $ticks $mem \${hwm:-0} \${psi:--} \${pin:--}"
    fi
    if [ "$(date +%s)" -ge "$deadline" ]; then
      echo "RUST_TIMEOUT"
      systemctl --user stop ${shQuote(unit)} 2>/dev/null || true
      break
    fi
    timeout 1 tail --pid="$PB" -f /dev/null 2>/dev/null || true
  done
fi
# Wait briefly for unit sub-state to leave running so systemd records final CPUUsageNSec / ExecMainStatus.
for _i in $(seq 1 30); do
  sub=$(systemctl --user show -p SubState --value ${shQuote(unit)} 2>/dev/null || true)
  [ "$sub" != "running" ] && [ "$sub" != "start" ] && [ "$sub" != "start-pre" ] && break
  sleep 0.1
done
TEND=$(date +%s.%N)
echo "RUST_TEND $TEND"
rc=$(systemctl --user show -p ExecMainStatus --value ${shQuote(unit)} 2>/dev/null || echo 1)
cns=$(systemctl --user show -p CPUUsageNSec --value ${shQuote(unit)} 2>/dev/null || echo "-")
mpk=$(systemctl --user show -p MemoryPeak --value ${shQuote(unit)} 2>/dev/null || echo "-")
echo "RUST_EXIT \${rc:-1}"
echo "RUST_CGROUP_CPU_NS \${cns:--}"
echo "RUST_CGROUP_MEM_PEAK \${mpk:--}"
if [ -f ${shQuote(`${o.workDir}/out.ark`)} ]; then
  echo "RUST_SAVE_BYTES $(stat -c%s ${shQuote(`${o.workDir}/out.ark`)})"
fi
systemctl --user stop ${shQuote(unit)} 2>/dev/null || true
systemctl --user reset-failed ${shQuote(unit)} 2>/dev/null || true
echo "@@STDOUT"
cat ${shQuote(`${o.workDir}/stdout.log`)} 2>/dev/null || true
echo
echo "@@PARITY"
cat ${shQuote(`${o.workDir}/parity.jsonl`)} 2>/dev/null || true
echo
echo "@@DIAG"
cat ${shQuote(`${o.workDir}/diag.jsonl`)} 2>/dev/null || true
echo
echo "@@END"
`;
}

/** Bash to tear down the Side B Rust systemd unit cleanly. */
export function rustTeardownScript(unitName: string): string {
  const unit = `ark-test-${unitName}.service`;
  return `systemctl --user stop ${shQuote(unit)} 2>/dev/null || true; systemctl --user reset-failed ${shQuote(unit)} 2>/dev/null || true`;
}

/** Parses `ark-server`'s summary line from `stdout.log`. */
export function parseRustStdout(stdout: string): RustStdoutSummary {
  const m =
    /ark-server \[([^\]]+)\] map=(\S+) boot=([\d.]+)ms steady_rss=([\d.]+)MiB ticks=(\d+)@([\d.]+)Hz mean=([\d.]+)ms p95=([\d.]+)ms p99=([\d.]+)ms max=([\d.]+)ms/.exec(
      stdout,
    );
  const saveM = /save_export:\s*([\d.]+)\s*MB\s*\(reparse_byte_identical=(true|false)\)/.exec(stdout);
  return {
    verdict: m?.[1] ?? null,
    map: m?.[2] ?? null,
    cold_boot_ms: m ? Number(m[3]) : null,
    steady_rss_mib: m ? Number(m[4]) : null,
    ticks: m ? Number(m[5]) : null,
    target_hz: m ? Number(m[6]) : null,
    tick_mean_ms: m ? Number(m[7]) : null,
    tick_p95_ms: m ? Number(m[8]) : null,
    tick_p99_ms: m ? Number(m[9]) : null,
    tick_max_ms: m ? Number(m[10]) : null,
    save_export_mb: saveM ? Number(saveM[1]) : null,
    save_reparse_identical: saveM ? saveM[2] === "true" : null,
  };
}

/** Parses `rustMeasureScript` output into structured OS samples, cgroup totals, stdout summary, and JSONL files. */
export function parseRustMeasure(out: string): RustMeasureParsed {
  const hz = Number(/^HZ (\d+)/m.exec(out)?.[1] ?? 100);
  const t0Match = /^RUST_T0 ([\d.]+)/m.exec(out);
  const tEndMatch = /^RUST_TEND ([\d.]+)/m.exec(out);
  const exitMatch = /^RUST_EXIT (\d+)/m.exec(out);
  const cnsMatch = /^RUST_CGROUP_CPU_NS (\d+)/m.exec(out);
  const mpkMatch = /^RUST_CGROUP_MEM_PEAK (\d+)/m.exec(out);
  const saveMatch = /^RUST_SAVE_BYTES (\d+)/m.exec(out);

  const samples: RustProcSample[] = [];
  for (const m of out.matchAll(/^RSAMPLE ([\d.]+) (\d+) (\d+) (\d+) (\d+)(?: (\d+|-))?(?: (\S+))?$/gm)) {
    samples.push({
      t: Number(m[1]),
      ticks: Number(m[2]),
      rss_kb: Number(m[3]),
      pss_kb: Number(m[4]),
      hwm_kb: Number(m[5]),
      psi_us: m[6] && m[6] !== "-" ? Number(m[6]) : null,
      pin: m[7] && m[7] !== "-" ? m[7] : null,
    });
  }

  const sections: Record<string, string> = {};
  const parts = out.split(/^@@(STDOUT|PARITY|DIAG|END)\n?/m);
  for (let i = 1; i + 1 < parts.length; i += 2) {
    if (parts[i] !== "END") sections[parts[i]!] = parts[i + 1]!;
  }
  const stdout = sections.STDOUT ?? "";
  return {
    hz,
    t0: t0Match ? Number(t0Match[1]) : null,
    tEnd: tEndMatch ? Number(tEndMatch[1]) : null,
    timedOut: /^RUST_TIMEOUT\r?$/m.test(out.split("@@STDOUT", 1)[0]!),
    exitCode: exitMatch ? Number(exitMatch[1]) : 1,
    cgroupCpuNs: cnsMatch ? Number(cnsMatch[1]) : null,
    cgroupMemPeakBytes: mpkMatch ? Number(mpkMatch[1]) : null,
    saveBytes: saveMatch ? Number(saveMatch[1]) : null,
    samples,
    stdout,
    summary: parseRustStdout(stdout),
    parityJsonl: sections.PARITY ?? "",
    diagJsonl: sections.DIAG ?? "",
  };
}

const r1 = (n: number) => Math.round(n * 10) / 10;

function nearestSample(samples: RustProcSample[], targetT: number): RustProcSample | undefined {
  if (!samples.length) return undefined;
  let best = samples[0]!;
  let bestDist = Math.abs(best.t - targetT);
  for (const s of samples) {
    const d = Math.abs(s.t - targetT);
    if (d < bestDist) {
      best = s;
      bestDist = d;
    }
  }
  return best;
}

/** systemd can report a clean exit after the watchdog stops a partial run. */
export function checkRustCompletion(v: ParityVerdict, measurement: RustMeasureParsed, expectedTicks?: number): ParityVerdict {
  const problem = measurement.timedOut ? "Rust world measurement timed out"
    : measurement.exitCode !== 0 ? "Rust world measurement exited " + measurement.exitCode
    : expectedTicks !== undefined && measurement.summary.ticks !== expectedTicks
      ? "Rust completed " + (measurement.summary.ticks ?? "unknown") + " of " + expectedTicks + " ticks" : null;
  return problem ? { ...v, pass: false, problems: [...v.problems, problem] } : v;
}

/** Derives `Resources` + `Boot` + peak RSS for Side B (`ark-server`) from `parseRustMeasure`. */
export function rustResources(
  m: RustMeasureParsed,
  o: { empty: number; route: number },
): { resources: Resources; boot: Boot; peakRssMb: number | null; totalCpuS: number | null } {
  const bootMs = m.summary.cold_boot_ms;
  const tStart = m.t0 ?? m.samples[0]?.t ?? null;
  const bootEndT = tStart !== null && bootMs !== null ? tStart + bootMs / 1000 : m.samples[0]?.t ?? null;
  const routeStartT = bootEndT !== null ? bootEndT + o.empty : null;
  const routeEndT = routeStartT !== null ? routeStartT + o.route : null;

  const sStart = bootEndT !== null ? nearestSample(m.samples, bootEndT) : m.samples[0];
  const sRoute = routeStartT !== null ? nearestSample(m.samples, routeStartT) : undefined;
  const sEnd = routeEndT !== null ? nearestSample(m.samples, routeEndT) : m.samples.at(-1);

  const cpuPct = (x?: RustProcSample, y?: RustProcSample) =>
    x && y && y.t > x.t ? r1(((y.ticks - x.ticks) / m.hz / (y.t - x.t)) * 100) : null;
  const cpuSecs = (x?: RustProcSample, y?: RustProcSample) =>
    x && y && y.ticks >= x.ticks ? r1((y.ticks - x.ticks) / m.hz) : null;
  const psiPct = (x?: RustProcSample, y?: RustProcSample) =>
    x && y && x.psi_us !== null && y.psi_us !== null && y.t > x.t && y.psi_us >= x.psi_us
      ? r1((((y.psi_us - x.psi_us) / 1e6) / (y.t - x.t)) * 100)
      : null;

  const maxHwmKb = m.samples.reduce((mx, s) => Math.max(mx, s.hwm_kb), 0);
  const cgroupPeakMb = m.cgroupMemPeakBytes !== null ? Math.round(m.cgroupMemPeakBytes / 1_048_576) : null;
  const hwmPeakMb = maxHwmKb > 0 ? Math.round(maxHwmKb / 1024) : null;
  const peakRssMb =
    hwmPeakMb !== null && cgroupPeakMb !== null ? Math.max(hwmPeakMb, cgroupPeakMb) : (hwmPeakMb ?? cgroupPeakMb);

  const steadyRssMb =
    sEnd && sEnd.rss_kb > 0
      ? Math.round(sEnd.rss_kb / 1024)
      : m.summary.steady_rss_mib !== null
        ? Math.round(m.summary.steady_rss_mib)
        : null;
  const pssMb = sEnd && sEnd.pss_kb > 0 ? Math.round(sEnd.pss_kb / 1024) : null;
  const totalCpuS =
    m.cgroupCpuNs !== null
      ? r1(m.cgroupCpuNs / 1e9)
      : m.samples.length
        ? r1(m.samples.at(-1)!.ticks / m.hz)
        : null;

  const boot: Boot = {
    secs: bootMs !== null ? r1(bootMs / 1000) : null,
    cpu_s: sStart ? r1(sStart.ticks / m.hz) : 0,
    rss_mb: sStart ? Math.round(sStart.rss_kb / 1024) : (steadyRssMb ?? 0),
    reclaim: null,
    settled: true,
  };

  const res: Resources = {
    cpu_pct_empty: cpuPct(sStart, sRoute),
    cpu_pct_route: cpuPct(sRoute, sEnd),
    cpu_s_empty: cpuSecs(sStart, sRoute),
    cpu_s_route: cpuSecs(sRoute, sEnd),
    cpu_psi_some_pct_empty: psiPct(sStart, sRoute),
    cpu_psi_some_pct_route: psiPct(sRoute, sEnd),
    cpu_pin: sEnd?.pin ?? sRoute?.pin ?? sStart?.pin ?? null,
    rss_mb: steadyRssMb,
    pss_mb: pssMb,
    save_mb: m.saveBytes !== null ? Math.round(m.saveBytes / 1_048_576) : null,
    boot,
  };

  return { resources: res, boot, peakRssMb, totalCpuS };
}

/** Formats a clean side-by-side human-readable Stock C++ vs Native Rust comparison table. */
export function formatStockVsRustReport(rep: Omit<StockVsRustReport, "table">): string {
  const fmt = (v: number | null | undefined, digits = 1, unit = "") =>
    v === null || v === undefined || !Number.isFinite(v) ? "-" : `${Math.abs(v) >= 1000 ? Math.round(v) : Number(v.toFixed(digits))}${unit}`;
  const fmtDelta = (a: number | null | undefined, b: number | null | undefined, digits = 1, unit = "") => {
    if (a === null || a === undefined || b === null || b === undefined || !Number.isFinite(a) || !Number.isFinite(b)) return "-";
    const d = b - a;
    const sign = d > 0 ? "+" : "";
    const ratio = a !== 0 ? ` (${(b / a).toFixed(2)}x)` : "";
    return `${sign}${Number(d.toFixed(digits))}${unit}${ratio}`;
  };

  const row = (label: string, a: string, b: string, note: string) =>
    `${label.padEnd(26)} ${a.padStart(14)}  ${b.padStart(14)}  ${note}`;

  const a = rep.side_a;
  const b = rep.side_b;
  const lines: string[] = [
    ...(rep.mode === "baseline-replay" ? [BASELINE_REPLAY_HEADER] : []),
    `=== Stock C++ ShooterGameServer (A) vs Native Rust ark-server (B) ===`,
    `run=${rep.run_id}  host=${rep.host}  map=${rep.map}  mods=${rep.active_mods || "none"}${rep.freeze_wild ? "  freeze_wild=true" : ""}  window=${rep.seconds.empty}s empty + ${rep.seconds.route}s route  seed=${rep.seed}`,
    `commit=${rep.commit}  save_sha256=${rep.save_sha256.slice(0, 16)}  rust_bin=${rep.rust_binary_sha256.slice(0, 16)} (${(rep.rust_binary_bytes / 1_048_576).toFixed(2)} MiB, ${rep.rust_build_place})`,
    `verdict=${rep.verdict.status}  (failed=${rep.verdict.failed_count}/${rep.verdict.total_metrics}, problems=${rep.verdict.problems.length})`,
    "",
    row("Resource / Performance", "Side A (C++)", "Side B (Rust)", "Delta / Ratio"),
    "-".repeat(78),
    row("CPU pin", a.cpu_pin ?? "-", b.cpu_pin ?? "-", "disjoint cores"),
    row("Boot time", fmt(a.boot_ms !== null ? a.boot_ms / 1000 : null, 2, " s"), fmt(b.boot_ms !== null ? b.boot_ms / 1000 : null, 2, " s"), fmtDelta(a.boot_ms !== null ? a.boot_ms / 1000 : null, b.boot_ms !== null ? b.boot_ms / 1000 : null, 2, " s")),
    row("Boot CPU", fmt(a.boot_cpu_s, 1, " s"), fmt(b.boot_cpu_s, 1, " s"), fmtDelta(a.boot_cpu_s, b.boot_cpu_s, 1, " s")),
    row("CPU % (empty)", fmt(a.cpu_pct_empty, 1, "%"), fmt(b.cpu_pct_empty, 1, "%"), fmtDelta(a.cpu_pct_empty, b.cpu_pct_empty, 1, "%")),
    row("CPU % (route)", fmt(a.cpu_pct_route, 1, "%"), fmt(b.cpu_pct_route, 1, "%"), fmtDelta(a.cpu_pct_route, b.cpu_pct_route, 1, "%")),
    row("CPU-s (empty)", fmt(a.cpu_s_empty, 1, " s"), fmt(b.cpu_s_empty, 1, " s"), fmtDelta(a.cpu_s_empty, b.cpu_s_empty, 1, " s")),
    row("CPU-s (route)", fmt(a.cpu_s_route, 1, " s"), fmt(b.cpu_s_route, 1, " s"), fmtDelta(a.cpu_s_route, b.cpu_s_route, 1, " s")),
    row("RSS steady", fmt(a.rss_mb, 0, " MB"), fmt(b.rss_mb, 0, " MB"), fmtDelta(a.rss_mb, b.rss_mb, 0, " MB")),
    row("RSS peak (VmHWM)", fmt(a.rss_peak_mb, 0, " MB"), fmt(b.rss_peak_mb, 0, " MB"), fmtDelta(a.rss_peak_mb, b.rss_peak_mb, 0, " MB")),
    row("PSS", fmt(a.pss_mb, 0, " MB"), fmt(b.pss_mb, 0, " MB"), fmtDelta(a.pss_mb, b.pss_mb, 0, " MB")),
    row("Tick FPS (empty)", fmt(a.fps_empty, 1), fmt(b.fps_empty, 1), fmtDelta(a.fps_empty, b.fps_empty, 1)),
    row("Tick FPS (route)", fmt(a.fps_route, 1), fmt(b.fps_route, 1), fmtDelta(a.fps_route, b.fps_route, 1)),
    row("Tick mean / p95 (ms)", fmt(a.tick_mean_ms, 2, " ms"), `${fmt(b.tick_mean_ms, 3)} / ${fmt(b.tick_p95_ms, 3)} ms`, b.tick_p99_ms !== null ? `p99=${b.tick_p99_ms.toFixed(3)}ms` : ""),
    row("Save bytes (.ark)", fmt(a.save_bytes, 0, " B"), fmt(b.save_bytes, 0, " B"), fmtDelta(a.save_bytes, b.save_bytes, 0, " B")),
    "",
    row("World Parity (diff.ts)", "Side A (C++)", "Side B (Rust)", "Status / Delta"),
    "-".repeat(78),
  ];

  for (const p of rep.verdict.problems) {
    lines.push(`INVALID  ${p}`);
  }
  for (const w of rep.world) {
    const tag = w.ok === null ? "info" : w.ok ? "ok  " : "FAIL";
    const label = `${tag} ${w.phase.padEnd(5)} ${w.metric}`;
    const dStr = w.delta !== null ? `${w.delta >= 0 ? "+" : ""}${Math.abs(w.delta) >= 100 ? Math.round(w.delta) : w.delta.toFixed(3)}` : "-";
    const note = w.ok === false && w.why ? `delta=${dStr}  ${w.why}` : `delta=${dStr}`;
    lines.push(row(label, fmt(w.a, 3), fmt(w.b, 3), note));
  }
  if (rep.rust_boot_diag && Object.keys(rep.rust_boot_diag).length > 0) {
    lines.push("");
    lines.push("Rust Boot Diagnostics (ark-server-diag/v1):");
    for (const [phase, detail] of Object.entries(rep.rust_boot_diag)) {
      lines.push(`  ${phase.padEnd(18)} ${detail}`);
    }
  }
  lines.push("");
  lines.push(rep.verdict.pass ? "PASS: native Rust ark-server matches stock C++ world parity" : `${rep.verdict.status}: ${rep.verdict.problems.length} problem(s), ${rep.verdict.failed_count} divergent metric(s)`);
  return lines.join("\n");
}

/** Extracts key boot phase detail strings from `ark-server-diag/v1` JSONL. */
export function parseRustBootDiag(diagJsonl: string): Record<string, string> {
  const want = new Set(["mount_vfs", "stack_pgd", "load_save_world", "hydrate_gameplay", "load_physics_nav", "bind_bpvm"]);
  const out: Record<string, string> = {};
  for (const line of diagJsonl.split(/\r?\n/)) {
    const t = line.trim();
    if (!t.startsWith("{")) continue;
    try {
      const obj = JSON.parse(t) as { event?: string; name?: string; detail?: string };
      if (obj.event === "phase" && obj.name && want.has(obj.name) && typeof obj.detail === "string") {
        out[obj.name] = obj.detail;
      }
    } catch {}
  }
  return out;
}

/** Builds a complete `StockVsRustReport` from Side A + Side B probe/resource captures and `diff.ts` verdict. */
export function buildStockVsRustReport(input: {
  plan: ParityRunPlan;
  saveSha256: string;
  activeMods?: string;
  probeA: ProbeRun;
  probeB: ProbeRun;
  verdict: ParityVerdict;
  resA: Resources;
  bootA?: Boot;
  peakRssA: number | null;
  saveBytesA: number | null;
  resB: Resources;
  bootB: Boot;
  peakRssB: number | null;
  totalCpuB: number | null;
  rustParsed: RustMeasureParsed;
}): StockVsRustReport {
  const { plan, verdict: v, resA, resB, bootA, bootB, rustParsed } = input;
  const rust = plan.rust!;
  const pEmpty = v.phases.empty;
  const pRoute = v.phases.route;

  const sideA: SideReportMetrics = {
    engine: "cpp-stock",
    cpu_pin: resA.cpu_pin ?? null,
    boot_ms: bootA?.secs != null ? Math.round(bootA.secs * 1000) : null,
    boot_cpu_s: bootA?.cpu_s ?? null,
    cpu_pct_empty: resA.cpu_pct_empty,
    cpu_pct_route: resA.cpu_pct_route,
    cpu_s_empty: resA.cpu_s_empty ?? null,
    cpu_s_route: resA.cpu_s_route ?? null,
    cpu_s_total:
      bootA && resA.cpu_s_empty != null && resA.cpu_s_route != null
        ? r1(bootA.cpu_s + resA.cpu_s_empty + resA.cpu_s_route)
        : null,
    cpu_psi_some_pct_empty: resA.cpu_psi_some_pct_empty ?? null,
    cpu_psi_some_pct_route: resA.cpu_psi_some_pct_route ?? null,
    rss_mb: resA.rss_mb,
    rss_peak_mb: input.peakRssA ?? resA.rss_mb,
    pss_mb: resA.pss_mb,
    fps_empty: pEmpty ? r1(pEmpty.a.fps) : null,
    fps_route: pRoute ? r1(pRoute.a.fps) : null,
    tick_mean_ms: pRoute && pRoute.a.fps > 0 ? Number((1000 / pRoute.a.fps).toFixed(2)) : null,
    tick_p95_ms: null,
    tick_p99_ms: null,
    tick_max_ms: null,
    save_bytes: input.saveBytesA,
    save_mb: input.saveBytesA !== null ? Number((input.saveBytesA / 1_048_576).toFixed(2)) : resA.save_mb,
  };

  const sideB: SideReportMetrics = {
    engine: "rust-ark-server",
    cpu_pin: resB.cpu_pin ?? null,
    boot_ms: rustParsed.summary.cold_boot_ms ?? (bootB.secs != null ? Math.round(bootB.secs * 1000) : null),
    boot_cpu_s: bootB.cpu_s,
    cpu_pct_empty: resB.cpu_pct_empty,
    cpu_pct_route: resB.cpu_pct_route,
    cpu_s_empty: resB.cpu_s_empty ?? null,
    cpu_s_route: resB.cpu_s_route ?? null,
    cpu_s_total: input.totalCpuB,
    cpu_psi_some_pct_empty: resB.cpu_psi_some_pct_empty ?? null,
    cpu_psi_some_pct_route: resB.cpu_psi_some_pct_route ?? null,
    rss_mb: resB.rss_mb,
    rss_peak_mb: input.peakRssB ?? resB.rss_mb,
    pss_mb: resB.pss_mb,
    fps_empty: pEmpty ? r1(pEmpty.b.fps) : null,
    fps_route: pRoute ? r1(pRoute.b.fps) : null,
    tick_mean_ms: rustParsed.summary.tick_mean_ms,
    tick_p95_ms: rustParsed.summary.tick_p95_ms,
    tick_p99_ms: rustParsed.summary.tick_p99_ms,
    tick_max_ms: rustParsed.summary.tick_max_ms,
    save_bytes: rustParsed.saveBytes,
    save_mb: rustParsed.saveBytes !== null ? Number((rustParsed.saveBytes / 1_048_576).toFixed(2)) : resB.save_mb,
  };

  const world: WorldComparisonRow[] = v.metrics.map((m) => ({
    metric: m.metric,
    phase: m.phase as "empty" | "route",
    a: m.a,
    b: m.b,
    delta: m.b - m.a,
    ok: m.ok,
    why: m.why,
  }));
  const addInfo = (metric: string, pa: PhaseSummary | undefined, pb: PhaseSummary | undefined, get: (s: PhaseSummary) => number) => {
    if (!pa || !pb) return;
    const va = get(pa);
    const vb = get(pb);
    world.push({ metric, phase: "info", a: va, b: vb, delta: vb - va, ok: null });
  };
  addInfo("moved_dino_s", pRoute?.a, pRoute?.b, (s) => s.moving_total);
  addInfo("near_moved_dino_s", pRoute?.a, pRoute?.b, (s) => s.near_moving_total);

  const failed = v.metrics.filter((m) => !m.ok);
  const status: "PASS" | "FAIL" | "INVALID" = v.problems.length ? "INVALID" : v.pass ? "PASS" : "FAIL";
  const bootDiag = parseRustBootDiag(rustParsed.diagJsonl);
  const base: Omit<StockVsRustReport, "table"> = {
    schema: 1,
    run_id: plan.id,
    at: new Date().toISOString(),
    commit: plan.commit,
    host: rust.host ?? DEFAULT_RUST_PARITY_HOST,
    map: plan.map,
    ...(input.activeMods !== undefined ? { active_mods: input.activeMods } : {}),
    ...(plan.cases[0]?.b.freeze_wild ? { freeze_wild: true } : {}),
    save_sha256: input.saveSha256,
    seconds: { empty: plan.empty, route: plan.route },
    seed: plan.seed,
    rust_binary_sha256: rust.sha256,
    rust_binary_bytes: rust.size_bytes,
    rust_build_place: rust.place,
    arkfix_sha256: plan.build.hashes.arkfix,
    livemods_sha256: plan.build.hashes.livemods,
    side_a: sideA,
    side_b: sideB,
    ...(Object.keys(bootDiag).length > 0 ? { rust_boot_diag: bootDiag } : {}),
    world,
    verdict: {
      status,
      pass: v.pass,
      problems: v.problems,
      failed_count: failed.length,
      total_metrics: v.metrics.length,
      failed,
      metrics: v.metrics,
    },
  };
  return { ...base, table: formatStockVsRustReport(base) };
}

/**
 * Baseline-replay debug run: boots ONLY Rust `ark-server` (never Stock Side A) from the exact save,
 * start world, and waypoints of a saved Stock baseline, grades it against the saved trace with
 * `diff.ts`, and returns NO record — the result can never land in `tools/parity/records/` or the
 * parity gate; a live A/B run is still required for final proof.
 */
export async function runBaselineReplayPlan(plan: ParityRunPlan, dir: string, exec: Exec, h: WaveHooks): Promise<RustPlanResult> {
  if (h.stopping()) throw new Error("stopped");
  const rust = plan.rust;
  if (!rust) throw new Error("runBaselineReplayPlan called without plan.rust");
  const baseline = validateStockBaseline(rust.baseline, plan.map);
  const c = plan.cases[0]!;
  const map = plan.map;
  const o = { empty: baseline.seconds.empty, route: baseline.seconds.route, seed: baseline.seed };
  h.say(BASELINE_REPLAY_HEADER);

  const host = parseHost(await exec(hostScript(1)));
  const busy = hostBusy(host, testmapPrefix(plan.id));
  if (busy.length) throw new Error(`host busy: ${busy.join("; ")} (${hostText(host)})`);
  if (ramSlots(host.mem_available_mb) < 1) throw new Error(`host has ${host.mem_available_mb} MB available (need room for Rust Side B)`);

  const nameB = `${testmapPrefix(plan.id)}1b`;
  const topology = host.cpu_topology ?? Array.from({ length: host.cores }, (_, i) => [i]);
  const pins = parseClaimCpus(await exec(claimCpusScript(plan.id, [nameB], topology)));
  if (!pins) throw new Error(`could not claim 1 disjoint CPU on host (${hostText(host)})`);
  const cpuB = pins[nameB]!;
  h.onTestmaps?.([nameB], []);

  const rustWorkDir = `${dir}/rust-side`;
  const rustSaveFile = baseline.save_file_remote ?? `${rustWorkDir}/save/${map}.ark`;
  const rustConfigDir = baseline.config_dir_remote ?? `${rustWorkDir}/config`;
  try {
    h.status({ state: "measuring", wave: 1, step: `baseline-replay ${map}: Rust only on cpu${cpuB} against saved Stock trace (start_world ${baseline.start_world.toFixed(3)})` });
    const saveCheck = await exec(`test -s ${shQuote(rustSaveFile)} && sha256sum ${shQuote(rustSaveFile)} | cut -c1-64`);
    const saveSha = saveCheck.trim().split(/\s+/).at(-1) ?? "";
    if (baseline.save_sha256 && saveSha !== baseline.save_sha256) {
      throw new Error(`baseline save on this host does not match the saved Stock run: ${rustSaveFile} sha256 ${saveSha.slice(0, 12) || "missing"}, expected ${baseline.save_sha256.slice(0, 12)} (re-run the live save on this host)`);
    }
    const activeMods = baseline.active_mods ?? rust.mods;
    const rawB = await exec(
      rustMeasureScript({
        unitName: nameB,
        cpuPin: cpuB,
        binary: rust.binary,
        workDir: rustWorkDir,
        map,
        saveFile: rustSaveFile,
        configDir: rustConfigDir,
        activeMods: activeMods || undefined,
        tickHz: baseline.tick_hz || rust.tick_hz || c.b.tick || STOCK_TICK,
        emptySecs: o.empty,
        routeSecs: o.route,
        seed: o.seed,
        startWorld: baseline.start_world,
        waypoints: baseline.waypoints,
        freezeWild: Boolean(c.b.freeze_wild),
        fastRust: Boolean(rust.fastRust),
      }),
      /^(PINNED |RUST_T|RUST_EXIT|RUST_SAVE_BYTES|RUST_TIMEOUT)/,
    );
    const mB = parseRustMeasure(rawB);
    if (mB.exitCode !== 0 && !mB.parityJsonl.trim()) {
      throw new Error(`Rust ark-server exited ${mB.exitCode} without writing parity.jsonl:\n${mB.stdout.trim().split("\n").slice(-20).join("\n")}`);
    }
    const pa = parseProbe(baseline.stock_trace_jsonl);
    const pb = parseProbe(mB.parityJsonl);
    const v = checkRustCompletion(compare(pa, pb), mB, (o.empty + o.route) * (baseline.tick_hz || rust.tick_hz || c.b.tick || STOCK_TICK));
    const sa = baseline.side_a ?? {};
    const resA: Resources = {
      cpu_pct_empty: sa.cpu_pct_empty ?? null,
      cpu_pct_route: sa.cpu_pct_route ?? null,
      cpu_s_empty: sa.cpu_s_empty ?? null,
      cpu_s_route: sa.cpu_s_route ?? null,
      cpu_pin: sa.cpu_pin ?? null,
      rss_mb: sa.rss_mb ?? null,
      pss_mb: null,
      save_mb: sa.save_bytes != null ? Math.round(sa.save_bytes / 1_048_576) : null,
    };
    const rbBundle = rustResources(mB, o);
    const report = buildStockVsRustReport({
      plan: { ...plan, empty: o.empty, route: o.route, seed: o.seed },
      saveSha256: baseline.save_sha256 ?? saveSha,
      activeMods,
      probeA: pa,
      probeB: pb,
      verdict: v,
      resA,
      bootA: { secs: sa.boot_ms != null ? sa.boot_ms / 1000 : null, cpu_s: sa.boot_cpu_s ?? 0, rss_mb: sa.rss_mb ?? 0, reclaim: null, settled: true },
      peakRssA: sa.rss_peak_mb ?? sa.rss_mb ?? null,
      saveBytesA: sa.save_bytes ?? baseline.save_bytes ?? null,
      resB: rbBundle.resources,
      bootB: rbBundle.boot,
      peakRssB: rbBundle.peakRssMb,
      totalCpuB: rbBundle.totalCpuS,
      rustParsed: mB,
    });
    report.mode = "baseline-replay";
    report.table = `${BASELINE_REPLAY_HEADER}\n${formatStockVsRustReport(report)}`;
    h.say(`== ${c.id} (${BASELINE_REPLAY_HEADER})\n${verdictTable(v)}`);
    h.say(`\n${report.table}`);
    const slug = `baseline-replay-${map.toLowerCase()}`;
    const summaryLine = `baseline-replay ${map} ${report.verdict.status} (debug only) | boot B ${report.side_b.boot_ms ?? "?"}ms | CPU route B ${rbBundle.resources.cpu_pct_route ?? "?"}% (${rbBundle.resources.cpu_s_route ?? "?"}s) | RSS B ${rbBundle.resources.rss_mb ?? "?"}MB (peak ${rbBundle.peakRssMb ?? "?"}MB)`;
    return {
      // No record: baseline replay never writes an official parity record.
      records: [],
      summary: [summaryLine],
      unexpected: v.pass ? [] : [`baseline-replay ${map}: Rust diverges from the saved Stock trace`],
      files: { "w1-b": mB.parityJsonl },
      reports: {
        [`${slug}.json`]: `${JSON.stringify(report, null, 2)}\n`,
        [`${slug}.txt`]: `${report.table}\n`,
        "rust-stdout.log": mB.stdout,
        ...(mB.diagJsonl.trim() ? { "rust-diag.jsonl": mB.diagJsonl } : {}),
      },
    };
  } finally {
    await exec(rustTeardownScript(nameB)).catch((e) => h.say(`rust teardown ${nameB}: ${e}`));
    await exec(releaseCpusScript(plan.id, [nameB])).catch((e) => h.say(`release cpus: ${e}`));
    h.onTestmaps?.([], [nameB]);
  }
}

/**
 * Executes a Stock C++ (Side A) vs Native Rust `ark-server` (Side B) parity plan on the host
 * (`box.ts` dispatches here when `plan.rust?.engine_b === "rust"`).
 */
export async function runRustParityPlan(
  plan: ParityRunPlan,
  dir: string,
  exec: Exec,
  h: WaveHooks,
): Promise<RustPlanResult> {
  if (h.stopping()) throw new Error("stopped");
  const rust = plan.rust;
  if (!rust) throw new Error("runRustParityPlan called without plan.rust");
  if (rust.mode === "baseline-replay" || rust.baseline) return runBaselineReplayPlan(plan, dir, exec, h);
  const c = plan.cases[0]!;
  const map = plan.map;
  const o = { empty: plan.empty, route: plan.route, seed: plan.seed };

  const host = parseHost(await exec(hostScript(1)));
  const busy = hostBusy(host, testmapPrefix(plan.id));
  if (busy.length) throw new Error(`host busy: ${busy.join("; ")} (${hostText(host)})`);
  if (ramSlots(host.mem_available_mb) < 1) {
    throw new Error(`host has ${host.mem_available_mb} MB available (need room for stock C++ Side A + Rust Side B)`);
  }

  const nameA = `${testmapPrefix(plan.id)}1a`;
  const nameB = `${testmapPrefix(plan.id)}1b`;
  const topology = host.cpu_topology ?? Array.from({ length: host.cores }, (_, i) => [i]);
  const pins = parseClaimCpus(await exec(claimCpusScript(plan.id, [nameA, nameB], topology)));
  if (!pins) throw new Error(`could not claim 2 disjoint CPUs on host (${hostText(host)})`);
  const cpuA = pins[nameA]!;
  const cpuB = pins[nameB]!;

  h.say(`rust-parity ${c.id}: A=${nameA} (C++ stock, cpu${cpuA}) vs B=${nameB} (Rust ark-server ${rust.sha256.slice(0, 12)}, cpu${cpuB}) (${hostText(host)})`);
  h.onTestmaps?.([nameA, nameB], []);
  h.status({ state: "booting", wave: 1, step: `booting Side A ${nameA} (C++ stock) and preparing Side B save copy` });

  const rustWorkDir = `${dir}/rust-side`;
  const rustSaveDir = `${rustWorkDir}/save`;
  const rustConfigDir = `${rustWorkDir}/config`;
  const rustSaveFile = `${rustSaveDir}/${map}.ark`;

  try {
    // 1. Boot Side A (stock C++ ShooterGameServer) with ARKFIX_MASK=0 and stock tick rate, pinned to cpuA.
    const modsFlag = rust.mods !== undefined ? ` --mods ${shQuote(rust.mods)}` : "";
    const maskedA = upWithMask(
      nameA,
      `--owner parity --map ${map} --from-save ${map}${modsFlag} --arkfix ${shQuote(plan.build.arkfix)} --livemods ${shQuote(plan.build.livemods)}`,
      c.a.mask,
    );
    const pinA = `${pinCpuScript(nameA, cpuA)} && { p=$(cat /srv/ark/testmaps/${nameA}/state/child.pid 2>/dev/null || cat /srv/ark/testmaps/${nameA}/child.pid 2>/dev/null || systemctl --user show -p MainPID --value ark-test-${nameA}.service); [ -n "$p" ] && taskset -apc ${cpuA} "$p" >/dev/null 2>&1 || true; }`;
    const upA = c.a.tick ? `${maskedA} && ${tickAtBoot(nameA, c.a.tick)} && ${pinA}` : `${maskedA} && ${pinA}`;
    await exec(upA, PROGRESS_LINE);

    // 2. Immediately snapshot Side A's freshly copied save, profiles, tribes, config, and ActiveMods for Side B
    //    so both engines start from the exact byte-identical `.ark` file.
    const cloneOut = await exec(`set -eu
src=/srv/ark/server/ShooterGame/Saved/TestMap_${nameA}
mkdir -p ${shQuote(rustSaveDir)} ${shQuote(rustConfigDir)}
cp -f "$src/${map}.ark" ${shQuote(rustSaveFile)}
cp -f "$src"/*.arkprofile ${shQuote(rustSaveDir)}/ 2>/dev/null || true
cp -f "$src"/*.arktribe ${shQuote(rustSaveDir)}/ 2>/dev/null || true
cp -rf "$src/Config/LinuxServer/." ${shQuote(rustConfigDir)}/ 2>/dev/null || true
hA=$(sha256sum "$src/${map}.ark" | cut -c1-64)
hB=$(sha256sum ${shQuote(rustSaveFile)} | cut -c1-64)
mods=$(sed -n 's/.*ActiveMods=\\([0-9,]*\\).*/\\1/p' /srv/ark/testmaps/${nameA}/url.txt 2>/dev/null | head -1 || true)
echo "SAVE_HASH_A $hA"
echo "SAVE_HASH_B $hB"
echo "ACTIVE_MODS $mods"
`);
    const saveShaA = cloneOut.match(/^SAVE_HASH_A ([0-9a-f]{64})$/m)?.[1] ?? "";
    const saveShaB = cloneOut.match(/^SAVE_HASH_B ([0-9a-f]{64})$/m)?.[1] ?? "";
    if (!saveShaA || saveShaA !== saveShaB) {
      throw new Error(`Side A and Side B save copies differ: A=${saveShaA.slice(0, 12)} B=${saveShaB.slice(0, 12)}`);
    }
    const activeMods = cloneOut.match(/^ACTIVE_MODS ([0-9,]+)$/m)?.[1] ?? "";
    h.say(`cloned exact save (${saveShaA.slice(0, 12)})${activeMods ? ` and ActiveMods=${activeMods}` : " (vanilla, no ActiveMods)"} for Side B`);

    // 3. Wait for Side A to finish booting, verify libs + ARKFIX_MASK=0, and record Side A's boot cost.
    await exec(`ark wait ${nameA} ready`, PROGRESS_LINE);
    // Re-apply taskset to the real game PID after `ark wait ready` (child.pid is now guaranteed present).
    await exec(`p=$(cat /srv/ark/testmaps/${nameA}/state/child.pid 2>/dev/null || cat /srv/ark/testmaps/${nameA}/child.pid 2>/dev/null || systemctl --user show -p MainPID --value ark-test-${nameA}.service); [ -n "$p" ] && taskset -apc ${cpuA} "$p" >/dev/null 2>&1 || true`);
    const boot = bootVerdict(await exec(bootScript([nameA])), [{ name: nameA, label: "A", mask: c.a.mask }], plan.build.hashes);
    for (const l of boot.lines) h.say(l);
    if (boot.errors.length) throw new Error(`Side A did not boot what this run asked for:\n  ${boot.errors.join("\n  ")}`);

    h.status({ state: "settling", wave: 1, step: `settling Side A ${nameA}` });
    const boots = parseSettle(await exec(settleScript([nameA], [c.a.reclaims], plan.waitS), PROGRESS_LINE));
    h.say(`boot A ${nameA}: ${bootText(boots.A)}`);

    // 4. Peek Side A to compute the start world time and deterministic route waypoints.
    const peekFiles = parseMeasure(await exec(peekScript([nameA], o.seed), PROGRESS_LINE)).files;
    const at = planStart([JSON.parse(peekFiles.A?.trim() || "{}")]);
    h.say(`START_WORLD ${at.startWorld.toFixed(3)}; route of ${at.route.length} dinos`);
    const reqA = requestText(`${c.id}-a`, sideOfPlan(c.a), o, at);

    // 5. Measure Side A (stock C++) and Side B (native Rust ark-server) concurrently on disjoint pinned CPUs.
    h.status({ state: "measuring", wave: 1, step: `measuring A (C++, cpu${cpuA}) || B (Rust, cpu${cpuB}) for ${o.empty}+${o.route} s` });
    h.say(`running Side A (C++ stock, cpu${cpuA}) and Side B (Rust ark-server, cpu${cpuB}) concurrently (${o.empty} s empty + ${o.route} s route)`);

    const rustScript = rustMeasureScript({
      unitName: nameB,
      cpuPin: cpuB,
      binary: rust.binary,
      workDir: rustWorkDir,
      map,
      saveFile: rustSaveFile,
      configDir: rustConfigDir,
      activeMods: activeMods || undefined,
      tickHz: rust.tick_hz || c.b.tick || STOCK_TICK,
      emptySecs: o.empty,
      routeSecs: o.route,
      seed: o.seed,
      startWorld: at.startWorld,
      waypoints: at.route,
      freezeWild: Boolean(c.b.freeze_wild),
    });

    const [rawA, rawB] = await Promise.all([
      exec(measureScript([nameA], [reqA], o), PROGRESS_LINE),
      exec(rustScript, /^(PINNED |RUST_T|RUST_EXIT|RUST_SAVE_BYTES|RUST_TIMEOUT)/),
    ]);

    // Capture Side A's VmHWM (peak RSS) and exact `.ark` file bytes before teardown.
    const extraA = await exec(
      `p=$(cat /srv/ark/testmaps/${nameA}/state/child.pid 2>/dev/null || cat /srv/ark/testmaps/${nameA}/child.pid 2>/dev/null || systemctl --user show -p MainPID --value ark-test-${nameA}.service); hwm=$(awk '/^VmHWM:/{print $2}' /proc/$p/status 2>/dev/null || echo 0); sz=$(stat -c%s /srv/ark/server/ShooterGame/Saved/TestMap_${nameA}/${map}.ark 2>/dev/null || echo 0); echo "EXTRA_A $hwm $sz"`,
    );
    const extraAMatch = /^EXTRA_A (\d+) (\d+)$/m.exec(extraA);
    const peakRssA = extraAMatch && Number(extraAMatch[1]) > 0 ? Math.round(Number(extraAMatch[1]) / 1024) : null;
    const saveBytesA = extraAMatch && Number(extraAMatch[2]) > 0 ? Number(extraAMatch[2]) : null;

    const endHost = parseHost(await exec(hostScript(1)));
    const mA = parseMeasure(rawA);
    const mB = parseRustMeasure(rawB);
    if (mB.exitCode !== 0 && !mB.parityJsonl.trim()) {
      throw new Error(`Rust ark-server exited ${mB.exitCode} without writing parity.jsonl:\n${mB.stdout.trim().split("\n").slice(-20).join("\n")}`);
    }

    const pa = parseProbe(mA.files.A ?? "");
    const pb = parseProbe(mB.parityJsonl);
    const v = checkRustCompletion(compare(pa, pb), mB, (o.empty + o.route) * (rust.tick_hz || c.b.tick || STOCK_TICK));
    if (mA.notes.length) {
      v.problems.push(`Side A probe rows missing: ${mA.notes.join(", ")}`);
      v.pass = false;
    }

    const ra = resources(mA, "A");
    const rbBundle = rustResources(mB, o);
    const rb = rbBundle.resources;
    const exercised = movementFloor(pa);
    if (exercised && !exercised.ok) h.say(`UNEXERCISED: ${floorText(exercised)}`);

    const report = buildStockVsRustReport({
      plan,
      saveSha256: saveShaA,
      activeMods,
      probeA: pa,
      probeB: pb,
      verdict: v,
      resA: ra,
      bootA: boots.A,
      peakRssA,
      saveBytesA,
      resB: rb,
      bootB: rbBundle.boot,
      peakRssB: rbBundle.peakRssMb,
      totalCpuB: rbBundle.totalCpuS,
      rustParsed: mB,
    });

    h.say(`== ${c.id} (Stock C++ vs Native Rust)\n${verdictTable(v)}`);
    h.say(`\n${report.table}`);
    if ((ra.cpu_psi_some_pct_route ?? 0) > PSI_WARN_PCT || (rb.cpu_psi_some_pct_route ?? 0) > PSI_WARN_PCT) {
      h.say(`WARNING: high CPU PSI during route (A ${ra.cpu_psi_some_pct_route ?? "?"}%, B ${rb.cpu_psi_some_pct_route ?? "?"}% > ${PSI_WARN_PCT}%)`);
    }

    const rec: ParityRecord = {
      case: c.id,
      at: report.at,
      commit: plan.commit,
      code_hash: c.code_hash,
      hash_v: plan.hash_v,
      pass: v.pass,
      expect: c.expect,
      a: recordSide(c.a),
      b: { ...recordSide(c.b), engine: "rust", rust_binary_sha256: rust.sha256 } as ParityRecord["b"],
      ...(c.bits ? { bits: c.bits } : {}),
      map,
      save_sha256: saveShaA,
      seconds: { empty: o.empty, route: o.route },
      resources: { a: { ...ra, boot: boots.A }, b: rb },
      host: { start: host, end: endHost },
      exercised,
      problems: v.problems,
      failed: v.metrics.filter((x) => !x.ok),
      metrics: v.metrics,
    };

    const unexpected: string[] = [...v.problems];
    if (c.expect !== "measure" && (c.expect === "pass") !== v.pass) {
      unexpected.push(`${c.id} should ${c.expect}`);
    }
    const slug = `stock-vs-rust-${map.toLowerCase()}`;
    const summaryLine = `${report.verdict.status} ${c.id} | boot A ${report.side_a.boot_ms ?? "?"}ms B ${report.side_b.boot_ms ?? "?"}ms | CPU route A ${ra.cpu_pct_route ?? "?"}% (${ra.cpu_s_route ?? "?"}s) B ${rb.cpu_pct_route ?? "?"}% (${rb.cpu_s_route ?? "?"}s) | RSS A ${ra.rss_mb ?? "?"}MB B ${rb.rss_mb ?? "?"}MB (peak ${rbBundle.peakRssMb ?? "?"}MB)`;

    return {
      records: [rec],
      summary: [summaryLine],
      unexpected,
      files: { "w1-a": mA.files.A ?? "", "w1-b": mB.parityJsonl },
      reports: {
        [`${slug}.json`]: `${JSON.stringify(report, null, 2)}\n`,
        [`${slug}.txt`]: `${report.table}\n`,
        "rust-stdout.log": mB.stdout,
        ...(mB.diagJsonl.trim() ? { "rust-diag.jsonl": mB.diagJsonl } : {}),
        ...(rust.saveStockBaseline
          ? {
              [stockBaselineReportName(map)]: `${JSON.stringify(
                buildStockBaseline({
                  map,
                  seed: o.seed,
                  seconds: { empty: o.empty, route: o.route },
                  tickHz: c.a.tick ?? STOCK_TICK,
                  startWorld: at.startWorld,
                  waypoints: at.route,
                  stockTraceJsonl: mA.files.A ?? "",
                  saveSha256: saveShaA,
                  saveBytes: saveBytesA,
                  saveFileRemote: rustSaveFile,
                  configDirRemote: rustConfigDir,
                  activeMods,
                  commit: plan.commit,
                  sideA: {
                    boot_ms: report.side_a.boot_ms,
                    boot_cpu_s: report.side_a.boot_cpu_s,
                    cpu_pct_empty: report.side_a.cpu_pct_empty,
                    cpu_pct_route: report.side_a.cpu_pct_route,
                    cpu_s_empty: report.side_a.cpu_s_empty,
                    cpu_s_route: report.side_a.cpu_s_route,
                    cpu_pin: report.side_a.cpu_pin,
                    rss_mb: report.side_a.rss_mb,
                    rss_peak_mb: report.side_a.rss_peak_mb,
                    save_bytes: saveBytesA,
                  },
                }),
                null,
                2,
              )}\n`,
            }
          : {}),
      },
    };
  } finally {
    if (!plan.keep) {
      await exec(`ark testmap down ${nameA} --purge`).catch((e) => h.say(`testmap down ${nameA}: ${e}`));
    }
    await exec(rustTeardownScript(nameB)).catch((e) => h.say(`rust teardown ${nameB}: ${e}`));
    await exec(releaseCpusScript(plan.id, [nameA, nameB])).catch((e) => h.say(`release cpus: ${e}`));
    h.onTestmaps?.([], [nameA, nameB]);
  }
}

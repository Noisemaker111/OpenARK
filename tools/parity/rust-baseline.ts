import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, isAbsolute, join, resolve, sep } from "node:path";
import { ROOT } from "./cases.ts";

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

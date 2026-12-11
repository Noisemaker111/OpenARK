// bench-real-shader.ts — Phase 3 · Track 4 paired before/after bench harness (prep).
//
// Builds an ABBA-alternating Native -> OpenARK step plan, arms every Phase 3
// optimization on the OpenARK half only (native stays completely stock), and
// aggregates paired medians/deltas behind the hard parity gate:
//   overall_pass = all(E010 passed) && no crashes && no TDRs
// Speed gains NEVER count when E010 fails.
//
// Live execution is an injected seam (`runPairedBench(plan, executor)`).
// `--dry-run` is 100% offline (plan only, no spawn, no GPU). The live CLI
// executor (`proveRendererExecutor`) spawns prove-renderer.ts per step with
// the step's exact env + `--out` receipt file and reads FPS / frametime /
// VRAM / RAM / telemetry / E010 strictly from that receipt JSON — never
// from raw stdout. A non-zero prove-renderer exit, a missing receipt, or a
// receipt with any missing/non-finite metric fails closed (crashed run),
// so speed gains can never count without a parsed, passing E010 receipt.
import { spawn } from "node:child_process";
import { mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { randomUUID } from "node:crypto";
import path from "node:path";
import { fileURLToPath } from "node:url";

export type BenchSide = "native" | "openark";

export interface E010Metrics {
  passed: boolean;
  delta_e_mean: number;
  ssim: number;
  failed_tiles: number;
}

export interface BenchRunMetrics {
  fps_avg: number;
  fps_1pct_low: number;
  frame_ms_p50: number;
  frame_ms_p95: number;
  frame_ms_p99: number;
  hitch_count_gt25ms: number;
  peak_vram_mb: number;
  peak_ram_mb: number;
  vk_pipeline_cache_hit_pct: number;
  vis_culled_passes: number;
  vis_culled_draws: number;
}

export interface BenchRunResult {
  side: BenchSide;
  round: number;
  order_index: number;
  metrics?: BenchRunMetrics;
  e010?: E010Metrics;
  crashed?: boolean;
  tdr?: boolean;
  error?: string;
}

export type BenchMetricKey = keyof BenchRunMetrics;

export const BENCH_METRIC_KEYS: BenchMetricKey[] = [
  "fps_avg",
  "fps_1pct_low",
  "frame_ms_p50",
  "frame_ms_p95",
  "frame_ms_p99",
  "hitch_count_gt25ms",
  "peak_vram_mb",
  "peak_ram_mb",
  "vk_pipeline_cache_hit_pct",
  "vis_culled_passes",
  "vis_culled_draws",
];

const METRIC_DIRECTION: Record<BenchMetricKey, "higher" | "lower"> = {
  fps_avg: "higher",
  fps_1pct_low: "higher",
  frame_ms_p50: "lower",
  frame_ms_p95: "lower",
  frame_ms_p99: "lower",
  hitch_count_gt25ms: "lower",
  peak_vram_mb: "lower",
  peak_ram_mb: "lower",
  vk_pipeline_cache_hit_pct: "higher",
  vis_culled_passes: "higher",
  vis_culled_draws: "higher",
};

export interface PairedMetricDelta {
  key: string;
  direction: "higher" | "lower";
  native_median: number | null;
  openark_median: number | null;
  delta: number | null;
  pct_change: number | null;
  improved: boolean | null;
}

export interface PairedE010Summary {
  delta_e_mean: PairedMetricDelta;
  ssim: PairedMetricDelta;
  failed_tiles: PairedMetricDelta;
  /** Every run that reported E010 passed, and every OpenARK run reported one. */
  all_passed: boolean;
  openark_all_passed: boolean;
  native_passed: number;
  native_total: number;
  openark_passed: number;
  openark_total: number;
}

export interface PairedBenchSummary {
  native_runs: number;
  openark_runs: number;
  metrics: Record<BenchMetricKey, PairedMetricDelta>;
  e010: PairedE010Summary;
  crashes: number;
  tdrs: number;
  overall_pass: boolean;
  gate_reasons: string[];
}

export interface BenchPlanStep {
  step_index: number;
  round: number;
  order_in_round: number;
  side: BenchSide;
  map: string;
  fps_cap: "uncapped";
  env: Record<string, string>;
  optimizations: string[];
  game_args: string[];
}

export interface BenchPlan {
  schema_version: 1;
  kind: "asa-paired-real-shader-bench";
  phase: "Phase 3 · Track 4";
  map: string;
  repeats: number;
  pass_allowlist: string | null;
  vk_pipeline_cache_dir: string;
  gate: string;
  steps: BenchPlanStep[];
}

export interface BenchCliOptions {
  dryRun: boolean;
  out?: string;
  repeats: number;
  map: string;
  passAllowlist?: string;
}

export class BenchFailure extends Error {}

const DEFAULT_MAP = "TheIsland_WP";
const DEFAULT_REPEATS = 2;
/** Upper bound so a hostile/huge --repeats can never force an unbounded plan build. */
export const MAX_BENCH_REPEATS = 100;
export const DEFAULT_BENCH_CACHE_DIR = path.join(
  process.env.TEMP ?? ".",
  "opencode",
  "asa-vk-pipeline-cache",
);

export const OPENARK_OPTIMIZATIONS: string[] = [
  "real_shader_cutover",
  "vis_cull",
  "vk_pipeline_cache:persistent",
  "spirv_opt:--optimize",
  "async_compute:on",
  "fps:uncapped",
];

function round2(v: number): number {
  const r = Math.round(v * 100) / 100;
  return Number.isFinite(r) ? r : v;
}

function round4(v: number): number {
  const r = Math.round(v * 10000) / 10000;
  return Number.isFinite(r) ? r : v;
}

/** Median of the finite values; `null` for an empty set. 4-dp keeps E010 SSIM/ΔE fidelity. */
export function medianOf(values: number[]): number | null {
  const s = values.filter((v) => Number.isFinite(v)).sort((a, b) => a - b);
  if (s.length === 0) return null;
  const mid = Math.floor(s.length / 2);
  // a/2 + b/2 (not (a+b)/2) so ±1e308-scale pairs cannot overflow to Infinity.
  return s.length % 2 === 0 ? round4(s[mid - 1]! / 2 + s[mid]! / 2) : round4(s[mid]!);
}

function metricDelta(
  key: string,
  direction: "higher" | "lower",
  nativeValues: number[],
  openarkValues: number[],
): PairedMetricDelta {
  const nativeMedian = medianOf(nativeValues);
  const openarkMedian = medianOf(openarkValues);
  const rawDelta =
    nativeMedian !== null && openarkMedian !== null ? openarkMedian - nativeMedian : null;
  // A difference of two finite extremes can still overflow (±1e308 ∓ ∓1e308);
  // never leak NaN/Infinity — report the delta as unknown (null) instead.
  const delta = rawDelta !== null && Number.isFinite(rawDelta) ? round4(rawDelta) : null;
  const rawPct =
    delta !== null && nativeMedian !== null && nativeMedian !== 0
      ? (delta / Math.abs(nativeMedian)) * 100
      : null;
  const pctChange = rawPct !== null && Number.isFinite(rawPct) ? round2(rawPct) : null;
  const improved =
    delta === null || delta === 0 ? null : direction === "higher" ? delta > 0 : delta < 0;
  return { key, direction, native_median: nativeMedian, openark_median: openarkMedian, delta, pct_change: pctChange, improved };
}

/** Metrics that must be strictly positive for a run to prove anything (FPS, frame times, VRAM/RAM). */
const CORE_POSITIVE_METRICS: BenchMetricKey[] = [
  "fps_avg", "fps_1pct_low", "frame_ms_p50", "frame_ms_p95", "frame_ms_p99", "peak_vram_mb", "peak_ram_mb",
];

function runMetricsValid(r: BenchRunResult): boolean {
  if (!r.metrics) return false;
  for (const key of BENCH_METRIC_KEYS) {
    const v = r.metrics[key];
    if (typeof v !== "number" || !Number.isFinite(v) || v < 0) return false;
  }
  return CORE_POSITIVE_METRICS.every((key) => r.metrics![key] > 0);
}

function runE010DataValid(r: BenchRunResult): boolean {
  if (!r.e010) return false;
  const e = r.e010;
  return (
    Number.isFinite(e.failed_tiles) && e.failed_tiles === 0 &&
    Number.isFinite(e.delta_e_mean) && e.delta_e_mean >= 0 &&
    Number.isFinite(e.ssim)
  );
}

/**
 * Pure paired-metrics aggregator. Medians exclude runs without metrics
 * (crashed/TDR runs). The hard parity gate requires every OpenARK run to
 * carry a passing E010 with valid metrics and zero failed tiles, every
 * reported E010 on either side to pass, and zero crashes/TDRs/errors.
 */
export function computePairedBenchSummary(
  nativeRuns: BenchRunResult[],
  openarkRuns: BenchRunResult[],
): PairedBenchSummary {
  // Crashed/TDR runs never contribute to medians, even if they carry metrics.
  const effective = (runs: BenchRunResult[]) => runs.filter((r) => r.crashed !== true && r.tdr !== true);
  const nativeEff = effective(nativeRuns);
  const openarkEff = effective(openarkRuns);
  const metrics = {} as Record<BenchMetricKey, PairedMetricDelta>;
  for (const key of BENCH_METRIC_KEYS) {
    metrics[key] = metricDelta(
      key,
      METRIC_DIRECTION[key],
      nativeEff.map((r) => r.metrics?.[key] ?? Number.NaN),
      openarkEff.map((r) => r.metrics?.[key] ?? Number.NaN),
    );
  }

  const e010Of = (runs: BenchRunResult[], field: keyof Omit<E010Metrics, "passed">) =>
    runs.map((r) => r.e010?.[field] ?? Number.NaN);
  const countPassed = (runs: BenchRunResult[], reportedOnly: boolean) =>
    runs.filter((r) => (reportedOnly ? r.e010 !== undefined && r.e010.passed : r.e010?.passed === true)).length;
  const nativeReported = nativeRuns.filter((r) => r.e010 !== undefined);
  const openarkReported = openarkRuns.filter((r) => r.e010 !== undefined);
  const openarkAllPassed =
    openarkRuns.length > 0 &&
    openarkReported.length === openarkRuns.length &&
    openarkReported.every((r) => r.e010?.passed === true);
  const everyReportedPassed =
    nativeReported.every((r) => r.e010?.passed === true) &&
    openarkReported.every((r) => r.e010?.passed === true);
  const e010: PairedE010Summary = {
    delta_e_mean: metricDelta("delta_e_mean", "lower", e010Of(nativeEff, "delta_e_mean"), e010Of(openarkEff, "delta_e_mean")),
    ssim: metricDelta("ssim", "higher", e010Of(nativeEff, "ssim"), e010Of(openarkEff, "ssim")),
    failed_tiles: metricDelta("failed_tiles", "lower", e010Of(nativeEff, "failed_tiles"), e010Of(openarkEff, "failed_tiles")),
    all_passed: openarkAllPassed && everyReportedPassed && nativeRuns.length > 0 && nativeReported.length === nativeRuns.length,
    openark_all_passed: openarkAllPassed,
    native_passed: countPassed(nativeReported, true),
    native_total: nativeReported.length,
    openark_passed: countPassed(openarkReported, true),
    openark_total: openarkRuns.length,
  };

  const crashes = [...nativeRuns, ...openarkRuns].filter((r) => r.crashed === true).length;
  const tdrs = [...nativeRuns, ...openarkRuns].filter((r) => r.tdr === true).length;

  const gateReasons: string[] = [];
  if (nativeRuns.length === 0) gateReasons.push("no native runs");
  if (openarkRuns.length === 0) gateReasons.push("no openark runs");
  if (!openarkAllPassed) {
    gateReasons.push(
      openarkReported.length < openarkRuns.length
        ? "openark run(s) missing E010 verdict (unproven parity)"
        : "E010 failed on at least one openark run",
    );
  }
  if (!everyReportedPassed) gateReasons.push("a reported E010 verdict failed");
  if (nativeReported.length < nativeRuns.length) {
    gateReasons.push("native run(s) missing E010 verdict (unproven parity)");
  }
  const allRuns = [...nativeRuns, ...openarkRuns];
  const badFailedTiles = allRuns.filter((r) => r.e010 !== undefined && r.e010.failed_tiles !== 0).length;
  if (badFailedTiles > 0) gateReasons.push("E010 failed_tiles is non-zero or invalid on at least one run");
  const invalidE010Data = allRuns.filter((r) => r.e010 !== undefined && !runE010DataValid(r)).length;
  if (invalidE010Data > 0) gateReasons.push("run(s) with invalid E010 metrics (delta_e/ssim/failed_tiles)");
  const invalidMetricRuns = allRuns.filter((r) => !runMetricsValid(r)).length;
  if (invalidMetricRuns > 0) {
    gateReasons.push("run(s) with missing/non-finite/negative metrics or non-positive FPS/VRAM");
  }
  const errorRuns = allRuns.filter((r) => typeof r.error === "string" && r.error.length > 0).length;
  if (errorRuns > 0) gateReasons.push("run(s) reported an error");
  if (crashes > 0) gateReasons.push(`${crashes} crashed run(s)`);
  if (tdrs > 0) gateReasons.push(`${tdrs} TDR run(s)`);

  return {
    native_runs: nativeRuns.length,
    openark_runs: openarkRuns.length,
    metrics,
    e010,
    crashes,
    tdrs,
    overall_pass: gateReasons.length === 0,
    gate_reasons: gateReasons,
  };
}

/**
 * ABBA paired plan: round 0 Native->OpenARK, round 1 OpenARK->Native, ...
 * Alternating the lead side cancels thermal/order bias across repeats.
 */
export function buildPairedBenchPlan(opts: {
  repeats?: number;
  map?: string;
  passAllowlist?: string;
  vkPipelineCacheDir?: string;
} = {}): BenchPlan {
  const repeats = opts.repeats ?? DEFAULT_REPEATS;
  if (!Number.isInteger(repeats) || repeats < 1 || repeats > MAX_BENCH_REPEATS) {
    throw new BenchFailure(`--repeats must be a positive integer <= ${MAX_BENCH_REPEATS} (got ${repeats})`);
  }
  const map = opts.map?.trim() || DEFAULT_MAP;
  const cacheDir = opts.vkPipelineCacheDir ?? DEFAULT_BENCH_CACHE_DIR;
  const passAllowlist = opts.passAllowlist?.trim() || null;

  const steps: BenchPlanStep[] = [];
  let stepIndex = 0;
  for (let round = 0; round < repeats; round++) {
    const order: BenchSide[] = round % 2 === 0 ? ["native", "openark"] : ["openark", "native"];
    order.forEach((side, orderInRound) => {
      const isOpenark = side === "openark";
      steps.push({
        step_index: stepIndex++,
        round,
        order_in_round: orderInRound,
        side,
        map,
        fps_cap: "uncapped",
        env: isOpenark
          ? {
              ASA_REAL_SHADER_CUTOVER: "1",
              ASA_REAL_SHADER_VIS_CULL: "1",
              ASA_VK_PIPELINE_CACHE_DIR: cacheDir,
              ASA_REAL_SHADER_VALIDATE_SPIRV: "1",
              ...(passAllowlist ? { ASA_REAL_SHADER_PASS_ALLOWLIST: passAllowlist } : {}),
            }
          : {
              // Stock native half: explicitly disarm even if the parent env is armed.
              ASA_REAL_SHADER_CUTOVER: "0",
              ASA_REAL_SHADER_VIS_CULL: "0",
            },
        optimizations: isOpenark ? [...OPENARK_OPTIMIZATIONS] : [],
        game_args: [`${map}?AltSaveDirectoryName=AsaBench`, "-unattended", "-NoBattlEye"],
      });
    });
  }

  return {
    schema_version: 1,
    kind: "asa-paired-real-shader-bench",
    phase: "Phase 3 · Track 4",
    map,
    repeats,
    pass_allowlist: passAllowlist,
    vk_pipeline_cache_dir: cacheDir,
    gate: "overall_pass = all(e010_passed) && no_crashes && no_tdrs",
    steps,
  };
}

export function parseCliArgs(argv: string[]): BenchCliOptions {
  const opts: BenchCliOptions = { dryRun: false, repeats: DEFAULT_REPEATS, map: DEFAULT_MAP };
  const takeValue = (flag: string, idx: number): string => {
    const val = argv[idx + 1];
    if (!val || val.startsWith("--")) throw new BenchFailure(`${flag} requires a value`);
    return val;
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!;
    if (arg === "--dry-run") opts.dryRun = true;
    else if (arg === "--out") opts.out = takeValue("--out", i), i++;
    else if (arg.startsWith("--out=")) opts.out = arg.slice("--out=".length) || undefined;
    else if (arg === "--repeats") {
      const raw = takeValue("--repeats", i); i++;
      const n = Number(raw);
      if (!Number.isInteger(n) || n < 1 || n > MAX_BENCH_REPEATS) throw new BenchFailure(`--repeats must be a positive integer <= ${MAX_BENCH_REPEATS} (got ${raw})`);
      opts.repeats = n;
    } else if (arg.startsWith("--repeats=")) {
      const raw = arg.slice("--repeats=".length);
      const n = Number(raw);
      if (!Number.isInteger(n) || n < 1 || n > MAX_BENCH_REPEATS) throw new BenchFailure(`--repeats must be a positive integer <= ${MAX_BENCH_REPEATS} (got ${raw})`);
      opts.repeats = n;
    } else if (arg === "--map") opts.map = takeValue("--map", i), i++;
    else if (arg.startsWith("--map=")) opts.map = arg.slice("--map=".length) || DEFAULT_MAP;
    else if (arg === "--pass-allowlist") opts.passAllowlist = takeValue("--pass-allowlist", i), i++;
    else if (arg.startsWith("--pass-allowlist=")) opts.passAllowlist = arg.slice("--pass-allowlist=".length) || undefined;
    else if (arg === "--help" || arg === "-h") {
      console.log(
        "Usage: bun asa-render/tools/bench-real-shader.ts [--dry-run] [--out <path>] [--repeats <N>] [--map <map>] [--pass-allowlist <spec>]",
      );
      process.exit(0);
    } else throw new BenchFailure(`unknown argument: ${arg}`);
  }
  return opts;
}

/** Atomic JSON write: temp file in the same directory, then rename over the target. */
export function writeJsonAtomic(outPath: string, value: unknown): void {
  const dir = path.dirname(path.resolve(outPath));
  mkdirSync(dir, { recursive: true });
  const tmpPath = path.join(dir, `.${path.basename(outPath)}.tmp-${process.pid}-${randomUUID()}`);
  try {
    writeFileSync(tmpPath, `${JSON.stringify(value, null, 2)}\n`, "utf8");
    renameSync(tmpPath, outPath);
  } catch (err) {
    try { rmSync(tmpPath, { force: true }); } catch { /* best effort */ }
    throw err;
  }
}

export type BenchStepExecutor = (step: BenchPlanStep) => Promise<Omit<BenchRunResult, "side" | "round" | "order_index">>;

/** Fail-closed executor (kept for injection/tests). Never launches the game or touches a GPU. */
export const failClosedStepExecutor: BenchStepExecutor = () => {
  throw new BenchFailure(
    "live Phase 3 · Track 4 execution is not wired in this harness build; " +
      "inject a BenchStepExecutor via runPairedBench() (use --dry-run to emit the plan)",
  );
};

// ---------------------------------------------------------------------------
// Live prove-renderer executor
// ---------------------------------------------------------------------------
//
// Canonical prove-renderer bench receipt (`--out` JSON), the ONLY source of
// run metrics for the live path. `metrics` requires every BenchRunMetrics
// field as a finite number; `e010` requires a boolean verdict plus finite
// delta_e_mean / ssim / failed_tiles. Real telemetry aliases (mean_fps,
// low_1pct_fps, p50_ms, hitches_25ms, vram_local_mb, peak_ws_mb, ...) and a
// prove-renderer `parityLint.pixelDiff` E010 block are also accepted, but a
// field present with a non-number/non-finite value always fails closed.

export interface ProveRendererReceipt {
  metrics: BenchRunMetrics;
  e010: E010Metrics;
  crashed?: boolean;
  tdr?: boolean;
}

export type ProveRendererStepResult = Omit<BenchRunResult, "side" | "round" | "order_index">;

/** Env keys the bench plan owns outright; stripped from the parent env before the step env is applied. */
export const BENCH_MANAGED_ENV_KEYS: readonly string[] = [
  "ASA_REAL_SHADER_CUTOVER",
  "ASA_REAL_SHADER_VIS_CULL",
  "ASA_VK_PIPELINE_CACHE_DIR",
  "ASA_REAL_SHADER_VALIDATE_SPIRV",
  "ASA_REAL_SHADER_PASS_ALLOWLIST",
];

const TOOLS_DIR = path.dirname(fileURLToPath(import.meta.url));
/** `asa-render/client/crates/asa-client-prof/prove-renderer.ts`, resolved from this file. */
export const DEFAULT_PROVE_RENDERER_SCRIPT = path.join(
  TOOLS_DIR, "..", "client", "crates", "asa-client-prof", "prove-renderer.ts",
);
/** Repo root (`asa-render/tools` -> `asa-render` -> root), used as the child cwd. */
export const DEFAULT_BENCH_REPO_ROOT = path.resolve(TOOLS_DIR, "..", "..");
export const DEFAULT_BENCH_RECEIPTS_DIR = path.join(
  process.env.TEMP ?? ".",
  "opencode",
  "asa-bench-receipts",
);

const METRIC_ALIASES: Partial<Record<BenchMetricKey, string[]>> = {
  fps_avg: ["mean_fps"],
  fps_1pct_low: ["low_1pct_fps"],
  frame_ms_p50: ["p50_ms"],
  frame_ms_p95: ["p95_ms"],
  frame_ms_p99: ["p99_ms"],
  hitch_count_gt25ms: ["hitches_gt25ms", "hitches_25ms"],
  peak_vram_mb: ["vram_local_mb"],
  peak_ram_mb: ["peak_ws_mb", "ws_mb"],
  vk_pipeline_cache_hit_pct: ["pipeline_cache_hit_pct"],
};

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function pickFiniteNumber(
  sources: Record<string, unknown>[],
  keys: string[],
  label: string,
): number {
  for (const source of sources) {
    for (const key of keys) {
      if (!(key in source)) continue;
      const v = source[key];
      if (typeof v === "number" && Number.isFinite(v)) return v;
      throw new BenchFailure(`prove-renderer receipt: ${label} field "${key}" is not a finite number (got ${JSON.stringify(v)})`);
    }
  }
  throw new BenchFailure(`prove-renderer receipt: missing ${label} field (expected one of: ${keys.join(", ")})`);
}

/**
 * Strictly parse a prove-renderer `--out` receipt into a step result.
 * Throws BenchFailure on invalid JSON, any missing/non-finite metric, or a
 * missing/invalid E010 verdict — never guesses or falls back to stdout.
 */
export function parseProveRendererReceipt(rawJson: string): ProveRendererReceipt {
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawJson);
  } catch (err) {
    throw new BenchFailure(`prove-renderer receipt is not valid JSON: ${err instanceof Error ? err.message : String(err)}`);
  }
  if (!isRecord(parsed)) throw new BenchFailure("prove-renderer receipt must be a JSON object");

  const sources: Record<string, unknown>[] = [];
  if (isRecord(parsed.metrics)) sources.push(parsed.metrics);
  if (isRecord(parsed.telemetry)) sources.push(parsed.telemetry);
  sources.push(parsed);

  const metrics = {} as BenchRunMetrics;
  for (const key of BENCH_METRIC_KEYS) {
    metrics[key] = pickFiniteNumber(sources, [key, ...(METRIC_ALIASES[key] ?? [])], "metric");
  }

  let e010: E010Metrics;
  if (isRecord(parsed.e010)) {
    const passed = parsed.e010.passed;
    if (typeof passed !== "boolean") {
      throw new BenchFailure("prove-renderer receipt: e010.passed must be a boolean");
    }
    e010 = {
      passed,
      delta_e_mean: pickFiniteNumber([parsed.e010], ["delta_e_mean"], "e010"),
      ssim: pickFiniteNumber([parsed.e010], ["ssim"], "e010"),
      failed_tiles: pickFiniteNumber([parsed.e010], ["failed_tiles", "failing_tile_count"], "e010"),
    };
  } else if (isRecord(parsed.parityLint) && isRecord(parsed.parityLint.pixelDiff) && isRecord(parsed.parityLint.pixelDiff.whole_frame)) {
    const whole = parsed.parityLint.pixelDiff.whole_frame;
    const failedTiles = pickFiniteNumber([parsed.parityLint.pixelDiff], ["failing_tile_count"], "e010");
    const errorCodes = Array.isArray(parsed.parityLint.errorCodes) ? parsed.parityLint.errorCodes : [];
    e010 = {
      passed: parsed.parityLint.strictFailed !== true && failedTiles === 0 && !errorCodes.includes("E010"),
      delta_e_mean: pickFiniteNumber([whole], ["delta_e_mean"], "e010"),
      ssim: pickFiniteNumber([whole], ["ssim"], "e010"),
      failed_tiles: failedTiles,
    };
  } else {
    throw new BenchFailure("prove-renderer receipt: missing e010 verdict");
  }

  const receipt: ProveRendererReceipt = { metrics, e010 };
  for (const flag of ["crashed", "tdr"] as const) {
    const v = parsed[flag];
    if (v === undefined) continue;
    if (typeof v !== "boolean") throw new BenchFailure(`prove-renderer receipt: ${flag} must be a boolean`);
    receipt[flag] = v;
  }
  return receipt;
}

/** Alias kept discoverable for callers that think in run-result terms. */
export function proveRendererReceiptToResult(receipt: ProveRendererReceipt): ProveRendererStepResult {
  return {
    metrics: receipt.metrics,
    e010: receipt.e010,
    ...(receipt.crashed !== undefined ? { crashed: receipt.crashed } : {}),
    ...(receipt.tdr !== undefined ? { tdr: receipt.tdr } : {}),
  };
}

/**
 * Child env for one step: parent env minus every bench-managed key, then the
 * step's exact env. The native half therefore stays stock (`CUTOVER=0`) and
 * OpenARK-only vars (pipeline cache dir, pass allowlist, SPIR-V validation)
 * can never leak in from an armed parent shell.
 */
export function buildProveRendererEnv(
  step: BenchPlanStep,
  parentEnv: Record<string, string | undefined> = process.env,
): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(parentEnv)) {
    if (v !== undefined) env[k] = v;
  }
  for (const key of BENCH_MANAGED_ENV_KEYS) delete env[key];
  return { ...env, ...step.env };
}

/**
 * prove-renderer argv for one step (script path excluded; the spawner
 * prepends `bun <script>`). Both sides run `--uncapped` (the stock
 * `-FPS=60` clarity cap would mask real speed deltas): native is the
 * stock baseline (`--native-baseline`, cutover explicitly OFF), OpenARK
 * is the real-shader cutover with shadow-verify so the receipt carries
 * a same-frame E010 verdict, plus `--pass-allowlist <spec>` when the
 * plan configured one (step env `ASA_REAL_SHADER_PASS_ALLOWLIST`).
 * `--out` is always last.
 */
export function buildProveRendererArgs(step: BenchPlanStep, receiptPath: string): string[] {
  const args: string[] = [];
  if (step.side === "openark") {
    args.push("--real-shader-cutover", "--shadow-verify", "--uncapped");
    const spec = step.env.ASA_REAL_SHADER_PASS_ALLOWLIST?.trim();
    if (spec) args.push("--pass-allowlist", spec);
  } else {
    args.push("--native-baseline", "--uncapped");
  }
  args.push("--out", receiptPath);
  return args;
}

export interface ProveSpawnResult {
  exitCode: number | null;
  signal?: string;
  stderr: string;
}

export type ProveSpawnFn = (
  command: string,
  args: string[],
  opts: { cwd: string; env: Record<string, string>; timeoutMs?: number },
) => Promise<ProveSpawnResult>;

const defaultProveSpawn: ProveSpawnFn = (command, args, opts) =>
  new Promise<ProveSpawnResult>((resolve, reject) => {
    const child = spawn(command, args, { cwd: opts.cwd, env: opts.env, windowsHide: true });
    let stderr = "";
    let timer: ReturnType<typeof setTimeout> | undefined;
    // Stdout is drained and deliberately discarded: metrics come only from the receipt file.
    child.stdout?.on("data", () => { /* never parsed for metrics */ });
    child.stderr?.on("data", (d: Buffer) => {
      if (stderr.length < 8192) stderr += d.toString();
    });
    if (opts.timeoutMs && opts.timeoutMs > 0) {
      timer = setTimeout(() => child.kill("SIGKILL"), opts.timeoutMs);
    }
    child.on("error", (err) => {
      if (timer) clearTimeout(timer);
      reject(err);
    });
    child.on("close", (code, signal) => {
      if (timer) clearTimeout(timer);
      resolve({ exitCode: code, ...(signal ? { signal } : {}), stderr: stderr.slice(-4096) });
    });
  });

export interface ProveRendererExecutorOptions {
  /** prove-renderer.ts path (default: the real in-repo script; tests point this at a fake). */
  scriptPath?: string;
  /** Interpreter binary (default: process.execPath — `bun` when run under bun). */
  executable?: string;
  /** Child cwd (default: repo root). */
  cwd?: string;
  /** Parent env baseline (default: process.env); bench-managed keys are stripped per step. */
  env?: Record<string, string | undefined>;
  /** Directory for per-step `--out` receipt files (default: %TEMP%/opencode/asa-bench-receipts). */
  receiptsDir?: string;
  /** Optional hard timeout in ms; prove-renderer self-terminates at 240 s. */
  timeoutMs?: number;
  /** Spawn injection seam for unit tests (default: node:child_process spawn). */
  spawnFn?: ProveSpawnFn;
}

/**
 * Real live executor: spawns `bun prove-renderer.ts` once per step with the
 * step's exact env and a fresh `--out` receipt path, then parses metrics /
 * telemetry / E010 strictly from that receipt. Non-zero exit or signal =
 * BenchFailure (receipt untrusted); exit 0 without a receipt = BenchFailure
 * (a stale receipt from an earlier step can never be mistaken for this run).
 */
export function createProveRendererExecutor(
  opts: ProveRendererExecutorOptions = {},
): BenchStepExecutor {
  const scriptPath = opts.scriptPath ?? DEFAULT_PROVE_RENDERER_SCRIPT;
  const executable = opts.executable ?? process.execPath;
  const cwd = opts.cwd ?? DEFAULT_BENCH_REPO_ROOT;
  const receiptsDir = opts.receiptsDir ?? DEFAULT_BENCH_RECEIPTS_DIR;
  const parentEnv = opts.env ?? process.env;
  const spawnFn = opts.spawnFn ?? defaultProveSpawn;

  return async (step: BenchPlanStep): Promise<ProveRendererStepResult> => {
    mkdirSync(receiptsDir, { recursive: true });
    const receiptPath = path.join(receiptsDir, `step-${step.step_index}-${step.side}.json`);
    rmSync(receiptPath, { force: true });
    const childEnv = buildProveRendererEnv(step, parentEnv);
    const args = buildProveRendererArgs(step, receiptPath);
    const res = await spawnFn(executable, [scriptPath, ...args], {
      cwd,
      env: childEnv,
      ...(opts.timeoutMs ? { timeoutMs: opts.timeoutMs } : {}),
    });
    if (res.signal) {
      throw new BenchFailure(
        `prove-renderer terminated by signal ${res.signal} for ${step.side} step ${step.step_index}: ${res.stderr.trim()}`,
      );
    }
    if (res.exitCode !== 0) {
      throw new BenchFailure(
        `prove-renderer exited ${res.exitCode} for ${step.side} step ${step.step_index} (receipt untrusted on failure): ${res.stderr.trim()}`,
      );
    }
    let raw: string;
    try {
      raw = readFileSync(receiptPath, "utf8");
    } catch {
      throw new BenchFailure(
        `prove-renderer exited 0 but wrote no receipt at ${receiptPath} for ${step.side} step ${step.step_index}`,
      );
    }
    return proveRendererReceiptToResult(parseProveRendererReceipt(raw));
  };
}

/** Shared default live executor (real prove-renderer.ts, no arguments). */
export const proveRendererExecutor: BenchStepExecutor = createProveRendererExecutor();

export interface PairedBenchReport {
  schema_version: 1;
  kind: "asa-paired-real-shader-bench";
  generated_at: string;
  dry_run: boolean;
  plan: BenchPlan;
  runs: BenchRunResult[];
  summary: PairedBenchSummary | null;
  overall_pass: boolean;
}

export function buildDryRunReport(plan: BenchPlan): PairedBenchReport {
  return {
    schema_version: 1,
    kind: "asa-paired-real-shader-bench",
    generated_at: new Date().toISOString(),
    dry_run: true,
    plan,
    runs: [],
    summary: null,
    overall_pass: false,
  };
}

/** Execute every plan step through the injected executor; a thrown step is recorded as a crashed run. */
export async function runPairedBench(
  plan: BenchPlan,
  executor: BenchStepExecutor,
): Promise<PairedBenchReport> {
  const runs: BenchRunResult[] = [];
  for (const step of plan.steps) {
    try {
      const result = await executor(step);
      runs.push({ ...result, side: step.side, round: step.round, order_index: step.step_index });
    } catch (err) {
      runs.push({
        side: step.side,
        round: step.round,
        order_index: step.step_index,
        crashed: true,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }
  const summary = computePairedBenchSummary(
    runs.filter((r) => r.side === "native"),
    runs.filter((r) => r.side === "openark"),
  );
  return {
    schema_version: 1,
    kind: "asa-paired-real-shader-bench",
    generated_at: new Date().toISOString(),
    dry_run: false,
    plan,
    runs,
    summary,
    overall_pass: summary.overall_pass,
  };
}

if (import.meta.main) {
  try {
    const opts = parseCliArgs(process.argv.slice(2));
    const plan = buildPairedBenchPlan({
      repeats: opts.repeats,
      map: opts.map,
      passAllowlist: opts.passAllowlist,
    });
    const report = opts.dryRun
      ? buildDryRunReport(plan)
      : await runPairedBench(plan, proveRendererExecutor);
    if (opts.out) {
      writeJsonAtomic(opts.out, report);
      console.log(`bench-real-shader: wrote ${opts.out} (dry_run=${report.dry_run}, overall_pass=${report.overall_pass})`);
    } else if (opts.dryRun) {
      console.log(JSON.stringify(report, null, 2));
    } else {
      throw new BenchFailure("live mode requires --out <path> (the JSON report is never stdout-only)");
    }
    process.exit(opts.dryRun ? 0 : report.overall_pass ? 0 : 1);
  } catch (err) {
    console.error(`bench-real-shader: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}

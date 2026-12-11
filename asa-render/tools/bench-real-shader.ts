// bench-real-shader.ts — Phase 3 · Track 4 paired before/after bench harness (prep).
//
// Builds an ABBA-alternating Native -> OpenARK step plan, arms every Phase 3
// optimization on the OpenARK half only (native stays completely stock), and
// aggregates paired medians/deltas behind the hard parity gate:
//   overall_pass = all(E010 passed) && no crashes && no TDRs
// Speed gains NEVER count when E010 fails.
//
// Live execution is an injected seam (`runPairedBench(plan, executor)`): the
// default CLI executor fails closed without launching the game, so this file
// can be dry-run/planned anywhere. Phase 3 · Track 4 wires the real RTX 3070
// executor (intentionally uncapped FPS, distinct from `-FPS=60` clarity mode).
import { mkdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { randomUUID } from "node:crypto";
import path from "node:path";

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
  return Math.round(v * 100) / 100;
}

function round4(v: number): number {
  return Math.round(v * 10000) / 10000;
}

/** Median of the finite values; `null` for an empty set. 4-dp keeps E010 SSIM/ΔE fidelity. */
export function medianOf(values: number[]): number | null {
  const s = values.filter((v) => Number.isFinite(v)).sort((a, b) => a - b);
  if (s.length === 0) return null;
  const mid = Math.floor(s.length / 2);
  return s.length % 2 === 0 ? round4((s[mid - 1] + s[mid]) / 2) : round4(s[mid]);
}

function metricDelta(
  key: string,
  direction: "higher" | "lower",
  nativeValues: number[],
  openarkValues: number[],
): PairedMetricDelta {
  const nativeMedian = medianOf(nativeValues);
  const openarkMedian = medianOf(openarkValues);
  const delta =
    nativeMedian !== null && openarkMedian !== null ? round4(openarkMedian - nativeMedian) : null;
  const pctChange =
    delta !== null && nativeMedian !== null && nativeMedian !== 0
      ? round2((delta / Math.abs(nativeMedian)) * 100)
      : null;
  const improved =
    delta === null || delta === 0 ? null : direction === "higher" ? delta > 0 : delta < 0;
  return { key, direction, native_median: nativeMedian, openark_median: openarkMedian, delta, pct_change: pctChange, improved };
}

/**
 * Pure paired-metrics aggregator. Medians exclude runs without metrics
 * (crashed/TDR runs). The hard parity gate requires every OpenARK run to
 * carry a passing E010, every reported E010 to pass, and zero crashes/TDRs.
 */
export function computePairedBenchSummary(
  nativeRuns: BenchRunResult[],
  openarkRuns: BenchRunResult[],
): PairedBenchSummary {
  const metrics = {} as Record<BenchMetricKey, PairedMetricDelta>;
  for (const key of BENCH_METRIC_KEYS) {
    metrics[key] = metricDelta(
      key,
      METRIC_DIRECTION[key],
      nativeRuns.map((r) => r.metrics?.[key] ?? Number.NaN),
      openarkRuns.map((r) => r.metrics?.[key] ?? Number.NaN),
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
    delta_e_mean: metricDelta("delta_e_mean", "lower", e010Of(nativeRuns, "delta_e_mean"), e010Of(openarkRuns, "delta_e_mean")),
    ssim: metricDelta("ssim", "higher", e010Of(nativeRuns, "ssim"), e010Of(openarkRuns, "ssim")),
    failed_tiles: metricDelta("failed_tiles", "lower", e010Of(nativeRuns, "failed_tiles"), e010Of(openarkRuns, "failed_tiles")),
    all_passed: openarkAllPassed && everyReportedPassed,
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
  if (!Number.isInteger(repeats) || repeats < 1) {
    throw new BenchFailure(`--repeats must be a positive integer (got ${repeats})`);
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
      if (!Number.isInteger(n) || n < 1) throw new BenchFailure(`--repeats must be a positive integer (got ${raw})`);
      opts.repeats = n;
    } else if (arg.startsWith("--repeats=")) {
      const raw = arg.slice("--repeats=".length);
      const n = Number(raw);
      if (!Number.isInteger(n) || n < 1) throw new BenchFailure(`--repeats must be a positive integer (got ${raw})`);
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

/** Default live executor: fail closed. Never launches the game or touches a GPU. */
export const failClosedStepExecutor: BenchStepExecutor = () => {
  throw new BenchFailure(
    "live Phase 3 · Track 4 execution is not wired in this harness build; " +
      "inject a BenchStepExecutor via runPairedBench() (use --dry-run to emit the plan)",
  );
};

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
      : await runPairedBench(plan, failClosedStepExecutor);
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

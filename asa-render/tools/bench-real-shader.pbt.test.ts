// bench-real-shader.pbt.test.ts — Stage 3F · Agent 3F.1: deep @anomaly/tear
// property bug-hunt on bench-real-shader.ts (ZERO GPU / ZERO cargo). Every
// property here was run against the pre-fix code first; the shrunk `tpbt1_...`
// counterexamples it caught are pinned as deterministic examples/tests below,
// and the properties stay as permanent regression coverage.

import { describe, expect, test } from "bun:test";
import { gen, property } from "@anomaly/tear/pbt";
import { propTest } from "@anomaly/tear/pbt/bun";
import {
  BENCH_METRIC_KEYS,
  buildPairedBenchPlan,
  computePairedBenchSummary,
  medianOf,
  type BenchRunMetrics,
  type BenchRunResult,
  type BenchSide,
} from "./bench-real-shader";

const isFiniteNum = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);

/** Numbers a hostile/broken producer could emit: dead, negative, NaN, ±Inf, huge. */
const weirdNumber = gen.oneOf(
  gen.constantFrom(0, -0, -1, -100, 1, 5e-324, 1e308, -1e308, Number.MAX_VALUE, -Number.MAX_VALUE, NaN, Infinity, -Infinity),
  gen.float64({ min: -1000, max: 1000, allowNan: true, allowInfinity: true }),
  gen.int({ min: -5, max: 10000 }),
);
const nonNegWeird = gen.oneOf(
  gen.constantFrom(0, 1, NaN, Infinity, -1, 1e308),
  gen.float64({ min: -10, max: 100, allowNan: true, allowInfinity: true }),
  gen.int({ min: 0, max: 100 }),
);

interface RunSpec {
  hasMetrics: boolean;
  fpsAvg: number;
  fpsLow: number;
  frameMs: number;
  vram: number;
  ram: number;
  cacheHit: number;
  hitch: number;
  crashed: boolean;
  tdr: boolean;
  hasError: boolean;
  e010Mode: number; // 0 missing, 1 passed, 2 failed
  failedTiles: number;
  deltaE: number;
  ssim: number;
}

const runSpecGen = gen.record({
  hasMetrics: gen.bool(),
  fpsAvg: weirdNumber,
  fpsLow: weirdNumber,
  frameMs: weirdNumber,
  vram: weirdNumber,
  ram: weirdNumber,
  cacheHit: nonNegWeird,
  hitch: nonNegWeird,
  crashed: gen.bool(),
  tdr: gen.bool(),
  hasError: gen.bool(),
  e010Mode: gen.int({ min: 0, max: 2 }),
  failedTiles: gen.oneOf(gen.constantFrom(-1, 0, 0, 1, 3, NaN, Infinity), gen.int({ min: 0, max: 3 })),
  deltaE: nonNegWeird,
  ssim: gen.oneOf(
    gen.constantFrom(0, 0.5, 1, NaN, Infinity, -Infinity, -1, 2),
    gen.float64({ min: 0, max: 1, allowNan: true, allowInfinity: true }),
  ),
});

function specToRun(side: BenchRunResult["side"], s: RunSpec): BenchRunResult {
  const metrics: BenchRunMetrics = {
    fps_avg: s.fpsAvg,
    fps_1pct_low: s.fpsLow,
    frame_ms_p50: s.frameMs,
    frame_ms_p95: s.frameMs,
    frame_ms_p99: s.frameMs,
    hitch_count_gt25ms: s.hitch,
    peak_vram_mb: s.vram,
    peak_ram_mb: s.ram,
    vk_pipeline_cache_hit_pct: s.cacheHit,
    vis_culled_passes: 1,
    vis_culled_draws: 10,
  };
  return {
    side,
    round: 0,
    order_index: 0,
    ...(s.hasMetrics ? { metrics } : {}),
    ...(s.e010Mode === 0
      ? {}
      : {
          e010: {
            passed: s.e010Mode === 1,
            delta_e_mean: s.deltaE,
            ssim: s.ssim,
            failed_tiles: s.failedTiles,
          },
        }),
    ...(s.crashed ? { crashed: true } : {}),
    ...(s.tdr ? { tdr: true } : {}),
    ...(s.hasError ? { error: "boom" } : {}),
  };
}

/** Intended gate semantics: a run proves parity only when it is fully healthy. */
function runIsValid(r: BenchRunResult): boolean {
  if (r.crashed === true || r.tdr === true) return false;
  if (typeof r.error === "string" && r.error.length > 0) return false;
  if (!r.metrics || !r.e010) return false;
  if (r.e010.passed !== true) return false;
  if (!isFiniteNum(r.e010.failed_tiles) || r.e010.failed_tiles !== 0) return false;
  if (!isFiniteNum(r.e010.delta_e_mean) || r.e010.delta_e_mean < 0) return false;
  if (!isFiniteNum(r.e010.ssim)) return false;
  for (const key of BENCH_METRIC_KEYS) {
    const v = r.metrics[key];
    if (!isFiniteNum(v) || v < 0) return false;
  }
  const corePositive: BenchRunMetrics[keyof BenchRunMetrics][] = [
    r.metrics.fps_avg,
    r.metrics.fps_1pct_low,
    r.metrics.frame_ms_p50,
    r.metrics.frame_ms_p95,
    r.metrics.frame_ms_p99,
    r.metrics.peak_vram_mb,
    r.metrics.peak_ram_mb,
  ];
  return corePositive.every((v) => v > 0);
}

function expectNoLeaks(summary: ReturnType<typeof computePairedBenchSummary>): void {
  const deltas = [
    ...Object.values(summary.metrics),
    summary.e010.delta_e_mean,
    summary.e010.ssim,
    summary.e010.failed_tiles,
  ];
  for (const d of deltas) {
    for (const v of [d.native_median, d.openark_median, d.delta, d.pct_change]) {
      expect(v === null || Number.isFinite(v), `${d.key}-never-NaN-or-Infinity`).toBe(true);
    }
  }
}

// ============================================================================
// 1. computePairedBenchSummary — overall_pass impossible on any bad run
// ============================================================================

describe("computePairedBenchSummary properties (Stage 3F.1)", () => {
  propTest(
    "summary: overall_pass iff every run on both sides is fully valid; never NaN/Inf leaks",
    { maxRuns: 250 },
    property(
      gen.array(runSpecGen, { minLength: 0, maxLength: 4 }),
      gen.array(runSpecGen, { minLength: 0, maxLength: 4 }),
      (nativeSpecs, openarkSpecs) => {
        const native = nativeSpecs.map((s) => specToRun("native", s));
        const openark = openarkSpecs.map((s) => specToRun("openark", s));
        const summary = computePairedBenchSummary(native, openark);
        expectNoLeaks(summary);
        const expectPass =
          native.length > 0 &&
          openark.length > 0 &&
          [...native, ...openark].every(runIsValid);
        expect(summary.overall_pass, "overall_pass-iff-all-runs-valid").toBe(expectPass);
        if (!summary.overall_pass) {
          expect(summary.gate_reasons.length, "fail-always-explained").toBeGreaterThan(0);
        }
        expect(summary.crashes, "crash-count").toBe([...native, ...openark].filter((r) => r.crashed === true).length);
        expect(summary.tdrs, "tdr-count").toBe([...native, ...openark].filter((r) => r.tdr === true).length);
      },
    ),
  );

  propTest(
    "medianOf: arbitrary floats (incl. ±1e308 extremes) yield null or a finite median",
    { maxRuns: 200 },
    property(gen.array(weirdNumber, { minLength: 0, maxLength: 8 }), (values) => {
      const m = medianOf(values);
      expect(m === null || Number.isFinite(m), "median-never-NaN-or-Infinity").toBe(true);
      const finite = values.filter((v) => Number.isFinite(v)).sort((a, b) => a - b);
      if (finite.length === 0) {
        expect(m).toBeNull();
      } else {
        // The median must sit between the two middle order statistics.
        const lo = finite[Math.floor((finite.length - 1) / 2)]!;
        const hi = finite[Math.floor(finite.length / 2)]!;
        // medianOf rounds to 4dp (documented), so allow that rounding slack.
        const tol = 5e-5 + 1e-12 * Math.max(1, Math.abs(lo), Math.abs(hi));
        expect(m as number, "median-in-middle-band").toBeLessThanOrEqual(hi + tol);
        expect(m as number).toBeGreaterThanOrEqual(lo - tol);
      }
    }),
  );
});

// ============================================================================
// 2. buildPairedBenchPlan — strict ABBA, native disarmed, never -FPS=60
// ============================================================================

const repeatsGen = gen.oneOf(
  gen.constantFrom(0, -1, -100, 1, 2, 8, 9, 100, 101, 1.5, 2.5, NaN, Infinity, -Infinity),
  gen.int({ min: -2, max: 10 }),
);

function expectPlanInvariants(repeats: number): void {
  const plan = buildPairedBenchPlan({ repeats });
  expect(plan.repeats).toBe(repeats);
  expect(plan.steps, "two-steps-per-round").toHaveLength(2 * repeats);
  for (let round = 0; round < repeats; round++) {
    const pair = plan.steps.slice(2 * round, 2 * round + 2);
    const wantOrder: BenchSide[] = round % 2 === 0 ? ["native", "openark"] : ["openark", "native"];
    expect(pair.map((s) => s.side), `round-${round}-ABBA-order`).toEqual(wantOrder);
    expect(pair.map((s) => s.round)).toEqual([round, round]);
    expect(pair.map((s) => s.order_in_round)).toEqual([0, 1]);
  }
  for (const [i, step] of plan.steps.entries()) {
    expect(step.step_index, "sequential-step-index").toBe(i);
    expect(step.fps_cap).toBe("uncapped");
    expect(JSON.stringify(step.game_args), "never-FPS60").not.toContain("-FPS=60");
    expect(JSON.stringify(step.env), "env-never-FPS60").not.toContain("-FPS=60");
    if (step.side === "native") {
      expect(step.env.ASA_REAL_SHADER_CUTOVER, "native-cutover-disarmed").toBe("0");
      expect(step.env.ASA_REAL_SHADER_VIS_CULL, "native-viscull-disarmed").toBe("0");
      expect(step.optimizations).toEqual([]);
    } else {
      expect(step.env.ASA_REAL_SHADER_CUTOVER).toBe("1");
      expect(step.env.ASA_REAL_SHADER_VIS_CULL).toBe("1");
    }
  }
}

describe("buildPairedBenchPlan properties (Stage 3F.1)", () => {
  propTest(
    "plan: repeats 1..8 always build a strict ABBA plan with native disarmed",
    { maxRuns: 150 },
    property(
      gen.oneOf(gen.constantFrom(1, 2, 3, 4, 5, 6, 7, 8), gen.int({ min: 1, max: 8 })),
      (repeats) => expectPlanInvariants(repeats),
    ),
  );

  propTest(
    "plan: invalid repeats (0/negative/fraction/NaN/Inf) throw cleanly; huge repeats never build a wrong plan",
    { maxRuns: 150 },
    property(repeatsGen, (repeats) => {
      const validSmall = Number.isInteger(repeats) && repeats >= 1 && repeats <= 8;
      const invalid = !Number.isInteger(repeats) || repeats < 1;
      let threw = false;
      try {
        expectPlanInvariants(repeats);
      } catch (err) {
        threw = true;
        expect(err instanceof Error && /repeats/.test(err.message), "clean-repeats-throw").toBe(true);
      }
      if (validSmall || invalid) {
        expect(threw, validSmall ? "1..8-must-build" : "invalid-must-throw").toBe(validSmall ? false : true);
      }
      // repeats > 8: either a clean throw or a fully correct plan — never a wrong one.
    }),
  );
});

// ============================================================================
// Pinned counterexamples (shrunk tpbt1_ tokens from the pre-fix hunt)
// ============================================================================

function healthyRun(side: BenchRunResult["side"], overrides: Partial<BenchRunResult> = {}): BenchRunResult {
  return {
    side,
    round: 0,
    order_index: 0,
    metrics: {
      fps_avg: 100, fps_1pct_low: 80, frame_ms_p50: 10, frame_ms_p95: 14, frame_ms_p99: 20,
      hitch_count_gt25ms: 4, peak_vram_mb: 6000, peak_ram_mb: 8000,
      vk_pipeline_cache_hit_pct: 50, vis_culled_passes: 0, vis_culled_draws: 0,
    },
    e010: { passed: true, delta_e_mean: 0.001, ssim: 0.9999, failed_tiles: 0 },
    ...overrides,
  };
}

describe("pinned bench counterexamples (Stage 3F.1)", () => {
  test("pinned: native run missing its E010 verdict can never pass the gate", () => {
    const s = computePairedBenchSummary([healthyRun("native", { e010: undefined })], [healthyRun("openark")]);
    expect(s.overall_pass).toBe(false);
  });

  test("pinned: passed=true with failed_tiles>0 can never pass the gate", () => {
    const s = computePairedBenchSummary(
      [healthyRun("native")],
      [healthyRun("openark", { e010: { passed: true, delta_e_mean: 0.001, ssim: 0.9999, failed_tiles: 3 } })],
    );
    expect(s.overall_pass).toBe(false);
  });

  test("pinned: zero/negative/NaN/Infinity FPS or VRAM can never pass the gate", () => {
    for (const bad of [0, -5, NaN, Infinity, -Infinity]) {
      const s = computePairedBenchSummary(
        [healthyRun("native")],
        [healthyRun("openark", { metrics: { ...healthyRun("openark").metrics!, fps_avg: bad } })],
      );
      expect(s.overall_pass, `fps=${bad}`).toBe(false);
      const v = computePairedBenchSummary(
        [healthyRun("native")],
        [healthyRun("openark", { metrics: { ...healthyRun("openark").metrics!, peak_vram_mb: bad } })],
      );
      expect(v.overall_pass, `vram=${bad}`).toBe(false);
    }
    // One bad run among good ones still poisons the gate.
    const mixed = computePairedBenchSummary(
      [healthyRun("native"), healthyRun("native", { metrics: { ...healthyRun("native").metrics!, fps_1pct_low: 0 } })],
      [healthyRun("openark")],
    );
    expect(mixed.overall_pass).toBe(false);
  });

  test("pinned: missing metrics / error-bearing runs can never pass the gate", () => {
    expect(computePairedBenchSummary([healthyRun("native")], [healthyRun("openark", { metrics: undefined })]).overall_pass).toBe(false);
    expect(computePairedBenchSummary([healthyRun("native")], [healthyRun("openark", { error: "boom" })]).overall_pass).toBe(false);
    expect(computePairedBenchSummary([healthyRun("native")], [healthyRun("openark", { tdr: true })]).overall_pass).toBe(false);
  });

  test("pinned: extreme finite values never leak NaN/Infinity medians or deltas", () => {
    expect(medianOf([1e308, 1e308])).toBe(1e308);
    expect(medianOf([-1e308, 1e308])).toBe(0);
    const s = computePairedBenchSummary(
      [healthyRun("native", { metrics: { ...healthyRun("native").metrics!, fps_avg: -1e308 } })],
      [healthyRun("openark", { metrics: { ...healthyRun("openark").metrics!, fps_avg: 1e308 } })],
    );
    expectNoLeaks(s);
    expect(s.overall_pass).toBe(false); // negative native FPS is invalid regardless
  });
});

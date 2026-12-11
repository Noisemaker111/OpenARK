// parity-gate.pbt.test.ts — Stage 3D · Agent 3D.1: deep @anomaly/tear property
// bug-hunt on parity-gate.ts (ZERO GPU / ZERO cargo). Every property here was
// run against the pre-fix code first; the shrunk `tpbt1_...` counterexamples it
// caught are pinned as deterministic examples/tests below, and the properties
// stay as permanent regression coverage.

import { describe, expect, test } from "bun:test";
import { gen, property } from "@anomaly/tear/pbt";
import { propTest } from "@anomaly/tear/pbt/bun";
import {
  buildScorecard,
  evaluateGpuBudget,
  parseLintReport,
  parseMetricNumber,
  parseRegionalParity,
  rankWorstRegions,
  REGIONAL_NAMES,
  TRACK9_REGIONS_TEXT,
  type LintStatus,
  type RegionalParityRegion,
} from "./parity-gate";

const isFiniteNum = (v: number | null | undefined): v is number =>
  typeof v === "number" && Number.isFinite(v);

/** Numbers a hostile/broken producer could emit: dead, negative, NaN, ±Inf, over-budget. */
const weirdNumber = gen.oneOf(
  gen.constantFrom(0, -0, -1, -5, 1, 3.2, 3.6, 3.7, 5, 5.1, 200, NaN, Infinity, -Infinity),
  gen.float64({ min: -10, max: 25, allowNan: true, allowInfinity: true }),
  gen.int({ min: -5, max: 25 }),
);
const optWeird = gen.option(weirdNumber);

const metricGen = gen.oneOf(
  gen.constantFrom(NaN, Infinity, -Infinity, -1, 0, 0.5, 1, 22.8),
  gen.float64({ min: -5, max: 30, allowNan: true, allowInfinity: true }),
  gen.option(gen.float64({ min: 0, max: 1 })),
);

const regionGen = gen
  .record({
    region: gen.constantFrom(...REGIONAL_NAMES),
    score: gen.oneOf(
      gen.constantFrom(NaN, Infinity, -Infinity, -0.5, 0, 0.25, 0.5, 1, 1.5),
      gen.float64({ min: -1, max: 2, allowNan: true, allowInfinity: true }),
      gen.option(gen.float64({ min: 0, max: 1 })),
    ),
    ssim: metricGen,
    delta_e: metricGen,
    hf_ratio: metricGen,
    edge_corr: metricGen,
    contrast: metricGen,
    d_luma: metricGen,
    diagnosis: gen.constantFrom("", "X", "STRUCTURAL_DRIFT"),
  })
  .map((r) => r as RegionalParityRegion);

const topNGen = gen.oneOf(
  gen.constantFrom(0, -1, -5, 1, 2, 3, 20, NaN, Infinity, -Infinity),
  gen.int({ min: -2, max: 21 }),
);

function expectedRankLimit(topN: number, eligible: number): number {
  if (Number.isNaN(topN) || topN <= 0) return 0;
  if (!Number.isFinite(topN)) return eligible;
  return Math.min(eligible, Math.floor(topN));
}

// ============================================================================
// 1. evaluateGpuBudget — fail closed on dead/invalid/over-budget readings
// ============================================================================

describe("evaluateGpuBudget properties (Stage 3D.1)", () => {
  propTest(
    "gpu budget: non-positive/NaN/Inf/missing/over-budget readings always fail closed",
    { maxRuns: 200 },
    property(optWeird, optWeird, optWeird, (gpu, vram, fps) => {
      const v = evaluateGpuBudget({ gpu_ms: gpu, vram_gb: vram, fps });
      const gpuValid = isFiniteNum(gpu) && gpu > 0;
      const vramValid = isFiniteNum(vram) && vram > 0;
      if (!gpuValid || !vramValid || gpu > 5.0 || vram > 3.7) {
        expect(v.ok, "budget-invalid-must-fail").toBe(false);
      }
      if (isFiniteNum(fps) && fps <= 0) {
        expect(v.ok, "non-positive-reported-fps-must-fail").toBe(false);
      }
      // fps is always null or finite — never a NaN/Infinity leak (e.g. a
      // subnormal gpu_ms whose derived 1000/gpu_ms overflows to Infinity).
      if (v.fps !== null) expect(Number.isFinite(v.fps), "fps-never-NaN-or-Infinity").toBe(true);
      const wantTrajectory = !gpuValid ? "unknown" : gpu <= 5.0 ? "on_track" : "off_track";
      expect(v.trajectory, "honest-trajectory").toBe(wantTrajectory);
      if (v.ok) {
        expect(gpuValid && gpu <= 5.0 && vramValid && vram <= 3.7, "ok-implies-in-budget").toBe(true);
      }
    }).example([0, 0, null]),
  );

  test("pinned: dead zeroed GPU timer (gpu_ms=0, vram_gb=0) fails closed", () => {
    const v = evaluateGpuBudget({ gpu_ms: 0, vram_gb: 0 });
    expect(v.ok).toBe(false);
    expect(v.trajectory).toBe("unknown");
    expect(v.fps).toBeNull();
  });

  test("pinned: negative gpu_ms/vram_gb and non-positive reported fps fail closed", () => {
    expect(evaluateGpuBudget({ gpu_ms: -1, vram_gb: 2 }).ok).toBe(false);
    expect(evaluateGpuBudget({ gpu_ms: 3.2, vram_gb: -0.5 }).ok).toBe(false);
    expect(evaluateGpuBudget({ gpu_ms: 3.2, vram_gb: 2, fps: 0 }).ok).toBe(false);
    expect(evaluateGpuBudget({ gpu_ms: 3.2, vram_gb: 2, fps: -50 }).ok).toBe(false);
  });

  test("pinned: subnormal gpu_ms never leaks an Infinity derived fps", () => {
    const v = evaluateGpuBudget({ gpu_ms: 5e-324, vram_gb: 2 });
    expect(v.fps === null || Number.isFinite(v.fps)).toBe(true);
  });
});

// ============================================================================
// 2. rankWorstRegions — no "all", no NaN scramble, sane topN/duplicates
// ============================================================================

describe("rankWorstRegions properties (Stage 3D.1)", () => {
  propTest(
    "ranking: excludes all, finite-score ascending, deduped, honest topN",
    { maxRuns: 200 },
    property(gen.array(regionGen, { minLength: 0, maxLength: 10 }), topNGen, (regions, topN) => {
      const ranked = rankWorstRegions(regions, topN);
      expect(ranked.map((r) => r.region), "never-rank-all").not.toContain("all");
      expect(new Set(ranked.map((r) => r.region)).size, "no-duplicate-regions").toBe(ranked.length);
      for (const r of ranked) {
        expect(r.score === null || Number.isFinite(r.score), "ranked-score-finite").toBe(true);
        expect(isFiniteNum(r.score), "only-finite-scores-ranked").toBe(true);
      }
      const finiteScores = ranked.map((r) => r.score as number);
      for (let i = 1; i < finiteScores.length; i++) {
        expect(finiteScores[i], "scores-ascending").toBeGreaterThanOrEqual(finiteScores[i - 1]);
      }
      expect(ranked.map((r) => r.rank), "ranks-1-to-k").toEqual(ranked.map((_, i) => i + 1));
      const eligibleRegions = new Set<string>();
      for (const r of regions) {
        if (r.region !== "all" && isFiniteNum(r.score)) eligibleRegions.add(r.region);
      }
      expect(ranked.length, "topN-honored").toBe(expectedRankLimit(topN, eligibleRegions.size));
    }),
  );

  test("pinned: topN=0 and negative topN return no rows (not clamped to 1)", () => {
    const regions = parseRegionalParity(TRACK9_REGIONS_TEXT);
    expect(rankWorstRegions(regions, 0)).toEqual([]);
    expect(rankWorstRegions(regions, -1)).toEqual([]);
    expect(rankWorstRegions(regions, NaN)).toEqual([]);
  });

  test("pinned: NaN/Infinity scores never scramble or appear in the ranking", () => {
    const mk = (region: RegionalParityRegion["region"], score: number | null): RegionalParityRegion => ({
      region, score, ssim: null, delta_e: NaN, hf_ratio: null, edge_corr: null, contrast: null, d_luma: null, diagnosis: "",
    });
    const ranked = rankWorstRegions([mk("water", 0.9), mk("trees_R", 0.4), mk("obelisk", Infinity), mk("water", 0.1), mk("hands_1p", NaN)], 10);
    expect(ranked.map((r) => [r.region, r.score])).toEqual([
      ["trees_R", 0.4],
      ["water", 0.9],
    ]);
  });
});

// ============================================================================
// 3. parseRegionalParity / parseMetricNumber — no NaN/Inf/out-of-range leaks
// ============================================================================

const rawScoreGen = gen.oneOf(
  gen.constantFrom(
    "NaN", "Infinity", "-Infinity", "1e999", "NaN123", "abc", "", "-20%", "150%", "101%",
    "42.9%", "0.44", "-1", "0", "100%",
  ),
  gen.oneOf(
    gen.constantFrom(NaN, Infinity, -Infinity, -50, -0.5, 0, 0.44, 1, 44, 100, 150, 1e308),
    gen.float64({ min: -200, max: 200, allowNan: true, allowInfinity: true }),
    gen.constant<null>(null),
  ),
);

function expectCleanRegions(regions: RegionalParityRegion[]): void {
  expect(new Set(regions.map((r) => r.region)).size, "regions-unique").toBe(regions.length);
  for (const r of regions) {
    expect(REGIONAL_NAMES as readonly string[], "canonical-region").toContain(r.region);
    const metrics = [r.score, r.ssim, r.delta_e, r.hf_ratio, r.edge_corr, r.contrast, r.d_luma];
    for (const m of metrics) {
      expect(m === null || Number.isFinite(m), "metric-never-NaN-or-Infinity").toBe(true);
    }
    if (r.score !== null) {
      expect(r.score >= 0 && r.score <= 1, "score-in-[0,1]").toBe(true);
    }
  }
}

describe("parseRegionalParity properties (Stage 3D.1)", () => {
  propTest(
    "parsing objects/JSON: scores normalize to [0,1] or null, never NaN/Inf",
    { maxRuns: 200 },
    property(gen.array(regionGen, { minLength: 0, maxLength: 6 }), (regions) => {
      const asObjects = regions.map((r) => ({ name: r.region, score_100: r.score, ssim: r.ssim, delta_e: r.delta_e }));
      let parsed: RegionalParityRegion[] | null = null;
      try {
        parsed = parseRegionalParity(asObjects);
      } catch (err) {
        expect(err instanceof Error && /no regional parity rows/.test(err.message), "only-clean-throw").toBe(true);
        return;
      }
      expectCleanRegions(parsed);
    }),
  );

  propTest(
    "parsing adversarial score tokens: never NaN/Inf/out-of-range, never unexpected crash",
    { maxRuns: 200 },
    property(rawScoreGen, gen.constantFrom(...REGIONAL_NAMES), gen.bool(), gen.bool(), (token, region, useAnsi, addGarbage) => {
      const ansi = (s: string) => (useAnsi ? `\x1b[31m${s}\x1b[0m` : s);
      const row = `| ${ansi("`" + region + "`")} | ${ansi("`" + String(token) + "`")} | \`0.5\` | \`10\` | \`1.0x\` | \`0.5\` | \`1.0x\` | \`+1.0\` | \`X\` |`;
      const text = `${addGarbage ? "driver warmup junk 12345\n[GPU] not a table |||\n" : ""}${row}\n${addGarbage ? "trailing garbage E010 FAIL nonsense\n" : ""}`;
      let parsed: RegionalParityRegion[] | null = null;
      try {
        parsed = parseRegionalParity(text);
      } catch (err) {
        expect(err instanceof Error && /no regional parity rows/.test(err.message), "only-clean-throw").toBe(true);
        return;
      }
      expectCleanRegions(parsed);
    }),
  );

  test("pinned: score_100 > 100 and negative scores become null, not out-of-range leaks", () => {
    const regions = parseRegionalParity(
      JSON.stringify([
        { name: "water", score_100: 150 },
        { name: "trees_R", score_100: -20 },
        { name: "obelisk", score_100: 60.8 },
      ]),
    );
    expect(regions.find((r) => r.region === "water")?.score).toBeNull();
    expect(regions.find((r) => r.region === "trees_R")?.score).toBeNull();
    expect(regions.find((r) => r.region === "obelisk")?.score).toBe(0.608);
  });

  test("pinned: ANSI-wrapped markdown rows and garbage driver lines still parse", () => {
    const text = [
      "\x1b[2mGPU driver banner junk\x1b[0m",
      "| Region | Score | SSIM | ΔE | HFx | Edge Corr | ContrastX | dLuma | Diagnosis |",
      "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |",
      "\x1b[31m| `trees_R` | `42.9%` | `0.258` | `22.8` | `1.77x` | `0.323` | `1.05x` | `+2.7` | `COLOR_OR_LIGHTING_MISMATCH` |\x1b[0m",
      "trailing driver line 999",
    ].join("\n");
    const regions = parseRegionalParity(text);
    expect(regions).toHaveLength(1);
    expect(regions[0]).toMatchObject({ region: "trees_R", score: 0.429, diagnosis: "COLOR_OR_LIGHTING_MISMATCH" });
  });

  test("pinned: parseMetricNumber rejects NaN-words and non-numeric junk strings", () => {
    expect(parseMetricNumber("NaN")).toBeNull();
    expect(parseMetricNumber("Infinity")).toBeNull();
    expect(parseMetricNumber("NaN123")).toBeNull();
    expect(parseMetricNumber("abc123")).toBeNull();
    expect(parseMetricNumber("42.9%")).toBe(42.9);
    expect(parseMetricNumber("1.77x")).toBe(1.77);
    expect(parseMetricNumber("+2.7")).toBe(2.7);
    expect(parseMetricNumber(42.9)).toBe(42.9);
    expect(parseMetricNumber(NaN)).toBeNull();
    expect(parseMetricNumber(Infinity)).toBeNull();
  });
});

// ============================================================================
// 4. parseLintReport — fail closed on any error diagnostic / malformed report
// ============================================================================

const diagGen = gen.record({
  code: gen.constantFrom("E001", "E002", "E010", "W003", "X999", "E999", "", "e010"),
  severity: gen.constantFrom("error", "Error", "ERROR", "fatal", "warning", "WARN", "bogus", ""),
  title: gen.constant("t"),
});

function isErrorDiag(d: { code: string; severity: string }): boolean {
  return /error|fatal|critical|fail/i.test(d.severity) || /^E\d{3}$/i.test(d.code.trim());
}

describe("parseLintReport properties (Stage 3D.1)", () => {
  propTest(
    "lint: any error diagnostic or malformed report fails closed with sane counts",
    { maxRuns: 200 },
    property(gen.array(diagGen, { minLength: 0, maxLength: 4 }), optWeird, gen.bool(), (diags, errorCount, includeCount) => {
      const report: Record<string, unknown> = { diagnostics: diags };
      if (includeCount) report.error_count = errorCount;
      const lint = parseLintReport(report, "pbt-lint");
      expect(Number.isFinite(lint.error_count) && lint.error_count >= 0, "error-count-sane").toBe(true);
      expect(Number.isFinite(lint.warning_count) && lint.warning_count >= 0, "warning-count-sane").toBe(true);
      const errorDiags = diags.filter(isErrorDiag).length;
      if (errorDiags > 0) {
        expect(lint.ok, "error-diagnostic-must-fail").toBe(false);
        expect(lint.error_count >= Math.min(errorDiags, Math.max(errorDiags, 0)), "error-count-covers-diags").toBe(true);
        expect(lint.error_count, "error-count-at-least-diag-errors").toBeGreaterThanOrEqual(errorDiags);
      }
      const countMalformed = includeCount && (!isFiniteNum(errorCount) || (errorCount as number) < 0);
      if (countMalformed) {
        expect(lint.ok, "malformed-error-count-fails-closed").toBe(false);
      }
      if (lint.ok) {
        expect(errorDiags, "ok-implies-no-error-diags").toBe(0);
        expect(lint.error_count, "ok-implies-zero-errors").toBe(0);
        expect(includeCount ? isFiniteNum(errorCount) && (errorCount as number) >= 0 : true, "ok-implies-valid-count").toBe(true);
      }
      for (const code of lint.failing_codes) {
        expect(lint.by_code[code]?.status, "failing-code-is-FAIL").toBe("FAIL");
      }
      for (const d of diags) {
        const code = d.code.toUpperCase();
        if (isErrorDiag(d) && (code in lint.by_code) && code.startsWith("E") && code.length === 4) {
          expect(lint.failing_codes as readonly string[], "known-error-code-failing").toContain(code);
        }
      }
    }),
  );

  test("pinned: error_count=0 with an Error diagnostic fails closed", () => {
    const lint = parseLintReport({ error_count: 0, diagnostics: [{ code: "E001", severity: "Error" }] });
    expect(lint.ok).toBe(false);
    expect(lint.error_count).toBeGreaterThanOrEqual(1);
    expect(lint.failing_codes).toEqual(["E001"]);
  });

  test("pinned: error-severity on unknown/W codes and malformed reports fail closed", () => {
    expect(parseLintReport({ error_count: 0, diagnostics: [{ code: "W003", severity: "Error" }] }).ok).toBe(false);
    expect(parseLintReport({ error_count: 0, diagnostics: [{ code: "X999", severity: "error" }] }).ok).toBe(false);
    expect(parseLintReport({}).ok).toBe(false);
    expect(parseLintReport({ error_count: -2 }).ok).toBe(false);
    expect(parseLintReport({ error_count: NaN }).ok).toBe(false);
    expect(parseLintReport("total garbage with no codes").ok).toBe(false);
    expect(parseLintReport(null).ok).toBe(false);
    // Corrupt diagnostic entries must not crash the parser.
    const corrupt = parseLintReport({ diagnostics: [null, "junk", 42, { code: "E010", severity: "error" }] });
    expect(corrupt.ok).toBe(false);
    expect(corrupt.failing_codes).toContain("E010");
  });

  test("pinned: a well-formed clean report (error_count=0, warning diag) still passes", () => {
    const lint: LintStatus = parseLintReport({
      error_count: 0,
      warning_count: 1,
      diagnostics: [{ code: "W003", severity: "warning" }],
      pillar_summary: [{ pillar: "VisualPixelDiff", errors: 0, warnings: 0, status: "PASS" }],
    });
    expect(lint.ok).toBe(true);
    expect(lint.error_count).toBe(0);
  });
});

// ============================================================================
// 5. buildScorecard — ok:true is impossible on any failed pillar
// ============================================================================

describe("buildScorecard properties (Stage 3D.1)", () => {
  propTest(
    "scorecard: ok requires valid budget, passing lint, all regions scored finite in [0,1]",
    { maxRuns: 200 },
    property(
      gen.array(regionGen, { minLength: 0, maxLength: 10 }),
      optWeird,
      optWeird,
      gen.bool(),
      gen.array(diagGen, { minLength: 0, maxLength: 3 }),
      (regions, gpu, vram, lintIsNull, diags) => {
        const lint: LintStatus | null = lintIsNull
          ? null
          : parseLintReport({ error_count: 0, diagnostics: diags }, "pbt-scorecard-lint");
        const card = buildScorecard({ regions, budget: { gpu_ms: gpu, vram_gb: vram }, lint });

        // Summary numbers are always finite or null — never NaN/Infinity leaks.
        for (const v of [card.parity_summary.mean_score_excl_all, card.parity_summary.all_score, card.parity_summary.worst_score]) {
          expect(v === null || Number.isFinite(v), "summary-never-NaN-or-Infinity").toBe(true);
        }
        expect(card.budget_ok, "budget_ok-mirrors-budget").toBe(card.budget.ok);
        expect(card.ok ? card.failures.length === 0 : card.failures.length > 0, "ok-iff-no-failures").toBe(true);

        const gpuValid = isFiniteNum(gpu) && gpu > 0 && gpu <= 5.0;
        const vramValid = isFiniteNum(vram) && vram > 0 && vram <= 3.7;
        if (!gpuValid || !vramValid) expect(card.ok, "bad-budget-never-ok").toBe(false);
        if (lint === null || !lint.ok || lint.error_count > 0) {
          expect(card.ok, "bad-lint-never-ok").toBe(false);
        }
        const nonAll = regions.filter((r) => r.region !== "all");
        if (nonAll.length === 0) expect(card.ok, "no-regions-never-ok").toBe(false);
        const anyNaN = regions.some((r) =>
          [r.score, r.ssim, r.delta_e, r.hf_ratio, r.edge_corr, r.contrast, r.d_luma].some(
            (m) => typeof m === "number" && Number.isNaN(m),
          ),
        );
        if (anyNaN) expect(card.ok, "NaN-region-never-ok").toBe(false);

        if (card.ok) {
          expect(gpuValid && vramValid, "ok-implies-budget-valid").toBe(true);
          expect(lint !== null && lint.ok && lint.error_count === 0, "ok-implies-lint-pass").toBe(true);
          expect(card.parity_summary.missing_regions, "ok-implies-no-missing").toEqual([]);
          expect(new Set(regions.map((r) => r.region)).size, "ok-implies-no-duplicates").toBe(regions.length);
          for (const r of regions) {
            expect(isFiniteNum(r.score) && (r.score as number) >= 0 && (r.score as number) <= 1, "ok-implies-scores-in-[0,1]").toBe(true);
          }
        }
      },
    ),
  );

  test("pinned: a single NaN region score (all 8 names present) fails the card and poisons nothing", () => {
    const regions = parseRegionalParity(TRACK9_REGIONS_TEXT).map((r) =>
      r.region === "water" ? { ...r, score: NaN } : r,
    );
    const lint = parseLintReport({ error_count: 0, diagnostics: [] });
    const card = buildScorecard({ regions, budget: { gpu_ms: 3.2, vram_gb: 3.6 }, lint });
    expect(card.ok).toBe(false);
    expect(Number.isNaN(card.parity_summary.mean_score_excl_all)).toBe(false);
    expect(card.failures.join(" ")).toMatch(/score|NaN|invalid/i);
  });

  test("pinned: only the `all` region (or no regions) can never pass", () => {
    const lint = parseLintReport({ error_count: 0, diagnostics: [] });
    const onlyAll = parseRegionalParity(TRACK9_REGIONS_TEXT).filter((r) => r.region === "all");
    expect(buildScorecard({ regions: onlyAll, budget: { gpu_ms: 3.2, vram_gb: 3.6 }, lint }).ok).toBe(false);
    expect(buildScorecard({ regions: [], budget: { gpu_ms: 3.2, vram_gb: 3.6 }, lint }).ok).toBe(false);
  });
});

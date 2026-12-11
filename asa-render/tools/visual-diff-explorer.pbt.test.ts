// visual-diff-explorer.pbt.test.ts — Stage 3D · Agent 3D.4 tear property hunt.
// CRITICAL invariant: no file path may EVER appear in two different
// parallel_slots[], every diagnostic must appear in the action plan (zero
// silently dropped, even duplicates/unknown codes), slot ordering is
// deterministic & impact-ranked, and malformed/NaN inputs never crash nor
// leak NaN priorities.

import { describe, expect, test } from "bun:test";
import { propTest } from "@anomaly/tear/pbt/bun";
import { gen, property, type Gen } from "@anomaly/tear/pbt";
import {
  buildActionMap,
  formatActionMap,
  parseLintReport,
  parseRegionsJson,
  parseRegionsTxt,
  type LintDiagnostic,
  type LintReport,
  type ReplayRegion,
} from "./visual-diff-explorer";

const messyScore: Gen<number> = gen.oneOf(
  gen.constantFrom(0, -1, 1, 50, 100, 150, Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY),
  gen.int(-10, 200),
  gen.float64({ min: -10, max: 200, allowNan: true, allowInfinity: true }),
);
const messyWeight: Gen<number> = gen.oneOf(
  gen.constantFrom(0, -5, 1, 100, 1000, 1e9, Number.NaN, Number.POSITIVE_INFINITY),
  gen.int(-5, 5000),
  gen.float64({ min: -5, max: 1e5, allowNan: true, allowInfinity: true }),
);
const codeGen: Gen<string> = gen.constantFrom(
  "E001", "E002", "E003", "E004", "E005", "E006", "E007", "E008", "E009", "E010",
  "W001", "W002", "W003", "W004", "W005", "W006",
  "E099", "X999", "", "e001",
);
const offenderGen = gen.record({
  name: gen.string({ maxLength: 10 }),
  detail: gen.string({ maxLength: 10 }),
  impact_weight: messyWeight,
});
const diagnosticGen: Gen<LintDiagnostic> = gen.record({
  code: codeGen,
  slug: gen.constantFrom("", "slug"),
  severity: gen.constantFrom("Error", "Warning", ""),
  pillar: gen.constantFrom("NaniteGeometry", "Materials", ""),
  impact_score: messyScore,
  title: gen.constantFrom("", "t"),
  // option() yields null ~1/5 of the time: runtime-missing offenders.
  offenders: gen.option(gen.array(offenderGen, { maxLength: 4 })).map((v) => (v ?? undefined) as unknown as LintDiagnostic["offenders"]),
});
const regionGen: Gen<ReplayRegion> = gen.record({
  name: gen.constantFrom("all", "rocks_L", "water", "trees_R", "sky_clouds", "obelisk", "hands_1p", "beach_shadow", "mystery"),
  score_100: gen.option(messyScore),
  ssim: gen.option(messyScore),
  delta_e: gen.option(messyWeight),
  hf_ratio: gen.option(messyScore),
  edge_corr: gen.option(messyScore),
  contrast_ratio: gen.option(messyScore),
  luma_delta: gen.option(messyScore),
  diagnosis: gen.constantFrom("MISALIGNED_OR_MISSING_GEO", "COLOR_OR_LIGHTING_MISMATCH", "NO_DIAGNOSIS", "WHATEVER_NEW"),
});

function lintFrom(diagnostics: LintDiagnostic[]): LintReport {
  return {
    capture_id: "pbt", map_name: "M", engine_version: "UE", frame_index: 1,
    error_count: Number.NaN, warning_count: Number.POSITIVE_INFINITY,
    diagnostics,
  } as LintReport;
}

function sortedCopy(values: string[]): string[] {
  return [...values].sort();
}

describe("visual-diff-explorer property invariants", () => {
  propTest(
    "parallel slots disjoint, complete (incl. duplicates/unknowns), deterministic, impact-ranked",
    { maxRuns: 250 },
    property(gen.array(diagnosticGen, { maxLength: 8 }), (diagnostics) => {
      const inputCodes = diagnostics.map((d) => d.code);
      const map = buildActionMap({ lint: lintFrom(diagnostics) });

      // Zero silently dropped errors: multiset of codes preserved exactly.
      expect(map.diagnostics.length).toBe(diagnostics.length);
      expect(sortedCopy(map.diagnostics.map((d) => d.code))).toEqual(sortedCopy(inputCodes));
      expect(sortedCopy(map.summary.failing_codes)).toEqual(sortedCopy(inputCodes));

      // CRITICAL: no file in two slots; slot labels N.1.. sequential.
      const seenFiles = new Set<string>();
      map.parallel_slots.forEach((slot, i) => {
        expect(slot.slot).toBe(`N.${i + 1}`);
        for (const f of slot.owned_files) {
          expect(seenFiles.has(f), `file ${f} claimed by two slots`).toBe(false);
          seenFiles.add(f);
        }
        expect(new Set(slot.owned_files).size).toBe(slot.owned_files.length);
      });
      expect(sortedCopy(map.parallel_slots.flatMap((s) => s.codes))).toEqual(sortedCopy(inputCodes));

      // Every action's label must name the slot actually containing it
      // (verified per-slot by membership count + code multiset — catches
      // duplicate-code relabeling where two slots share one code).
      for (const slot of map.parallel_slots) {
        const labelled = map.diagnostics.filter((d) => d.parallel_slot === slot.slot);
        expect(labelled.length, `slot ${slot.slot} labelled count`).toBe(slot.codes.length);
        expect(sortedCopy(labelled.map((d) => d.code))).toEqual(sortedCopy(slot.codes));
      }
      for (const d of map.diagnostics) expect(d.parallel_slot).not.toBeNull();

      // Finite, non-negative priorities everywhere — NaN weight/score must not leak.
      for (const d of map.diagnostics) {
        expect(Number.isFinite(d.impact_score) && d.impact_score >= 0, `impact_score ${d.impact_score}`).toBe(true);
        expect(Number.isFinite(d.total_impact_weight) && d.total_impact_weight >= 0, `weight ${d.total_impact_weight}`).toBe(true);
        d.top_offenders.forEach((o, i, arr) => {
          expect(Number.isFinite(o.impact_weight) && o.impact_weight >= 0, `offender weight ${o.impact_weight}`).toBe(true);
          if (i > 0) expect(arr[i - 1]!.impact_weight).toBeGreaterThanOrEqual(o.impact_weight);
        });
      }
      expect(Number.isFinite(map.summary.total_impact_weight)).toBe(true);
      expect(Number.isFinite(map.summary.error_count)).toBe(true);
      expect(Number.isFinite(map.summary.warning_count)).toBe(true);

      // Priority order: impact_score desc, weight desc, code asc. Adjacent
      // non-increasing in (impact, weight) lexicographic order — the
      // difference form mis-signs when impact ties but weight differs.
      for (let i = 1; i < map.diagnostics.length; i++) {
        const a = map.diagnostics[i - 1]!;
        const b = map.diagnostics[i]!;
        // Sorted desc by (impact, weight): a >= b lexicographically, i.e.
        // (a.impact - b.impact) || (a.weight - b.weight) >= 0.
        const cmp = (a.impact_score - b.impact_score) || (a.total_impact_weight - b.total_impact_weight);
        // Codes only break total ties; equal codes/scores/weights keep input order.
        if (cmp !== 0) expect(cmp, `priority order at ${i}: ${a.code}(${a.impact_score}) before ${b.code}(${b.impact_score})`).toBeGreaterThan(0);
        else expect(a.code.localeCompare(b.code), `code tie-break at ${i}`).toBeLessThanOrEqual(0);
      }
      // Slot order ranked by its best (max) diagnostic impact_score, non-increasing.
      const slotMax: number[] = map.parallel_slots.map((s) => {
        const members = map.diagnostics.filter((d) => d.parallel_slot === s.slot);
        return members.length ? Math.max(...members.map((d) => d.impact_score)) : -1;
      });
      for (let i = 1; i < slotMax.length; i++) expect(slotMax[i - 1]!).toBeGreaterThanOrEqual(slotMax[i]!);

      // Deterministic: rebuilding from the same input yields identical plan.
      const again = buildActionMap({ lint: lintFrom(diagnostics) });
      expect(again.diagnostics.map((d) => [d.code, d.rank, d.parallel_slot])).toEqual(map.diagnostics.map((d) => [d.code, d.rank, d.parallel_slot]));
      expect(again.parallel_slots).toEqual(map.parallel_slots);
      expect(formatActionMap(map)).not.toContain("NaN");
      expect(formatActionMap(map)).not.toContain("Infinity");
    }),
  );

  propTest(
    "regions: complete, finite impact, worst-first deterministic ranking",
    { maxRuns: 200 },
    property(gen.array(regionGen, { maxLength: 8 }), (regions) => {
      const map = buildActionMap({ lint: lintFrom([]), regions });
      expect(map.regions.length).toBe(regions.length);
      map.regions.forEach((r, i) => {
        expect(r.rank).toBe(i + 1);
        expect(Number.isFinite(r.impact_weight) && r.impact_weight >= 0, `region impact ${r.impact_weight} (${r.name})`).toBe(true);
        for (const v of [r.score_100, r.ssim, r.delta_e, r.hf_ratio, r.edge_corr, r.contrast_ratio, r.luma_delta]) {
          expect(v === null || Number.isFinite(v), `region field ${v}`).toBe(true);
        }
        if (i > 0) {
          const prev = map.regions[i - 1]!;
          const cmp = ((prev.score_100 ?? Number.POSITIVE_INFINITY) - (r.score_100 ?? Number.POSITIVE_INFINITY)) || prev.name.localeCompare(r.name);
          expect(cmp, `region order ${prev.name} before ${r.name}`).toBeLessThanOrEqual(0);
        }
      });
      if (map.regions.length > 0) {
        const expectedWorst = (map.regions.find((r) => r.name !== "all") ?? map.regions[0])!;
        expect(map.summary.worst_region).toBe(expectedWorst.name);
      } else {
        expect(map.summary.worst_region).toBeNull();
      }
      expect(formatActionMap(map)).not.toContain("NaN");
    }),
  );

  propTest(
    "malformed diagnostics (null entries, missing/null offenders) never crash or drop",
    { maxRuns: 200 },
    property(
      gen.array(
        gen.oneOf(
          gen.constant(null),
          gen.constant(42),
          diagnosticGen.map((d) => d as unknown),
          gen.record({ code: codeGen, impact_score: messyScore }).map((d) => d as unknown),
        ),
        { maxLength: 6 },
      ),
      (rawDiagnostics) => {
        const lint = { diagnostics: rawDiagnostics } as unknown as LintReport;
        const map = buildActionMap({ lint }); // must not throw
        expect(map.diagnostics.length).toBe(rawDiagnostics.length);
        for (const d of map.diagnostics) {
          expect(Number.isFinite(d.impact_score)).toBe(true);
          expect(Number.isFinite(d.total_impact_weight)).toBe(true);
          expect(d.parallel_slot).not.toBeNull();
        }
        const formatted = formatActionMap(map);
        expect(formatted).not.toContain("NaN");
      },
    ),
  );
});

test("deterministic regressions: 1e999 JSON numbers and null entries never leak Inf/crash", () => {
  const lint = parseLintReport('{"frame_index":1e999,"error_count":1e999,"diagnostics":[null,{"code":"E001","impact_score":1e999,"offenders":[null,{"name":"a","impact_weight":1e999}]}]}');
  expect(Number.isFinite(lint.frame_index ?? 0)).toBe(true);
  expect(Number.isFinite(lint.error_count)).toBe(true);
  const map = buildActionMap({ lint });
  expect(map.diagnostics.length).toBe(2);
  expect(map.diagnostics.every((d) => Number.isFinite(d.impact_score) && Number.isFinite(d.total_impact_weight))).toBe(true);

  const regions = parseRegionsJson('[null,{"name":"water","score":1e307,"delta_e":1e999}]');
  expect(regions.length).toBe(1);
  expect(regions[0]!.score_100 === null || Number.isFinite(regions[0]!.score_100)).toBe(true);
  expect(regions[0]!.delta_e).toBeNull();

  const txt = parseRegionsTxt("water 1.2.3% 0.5 1.2.3 1.0x 0.5 1.0x +1.0 SOME_DIAGNOSIS");
  for (const r of txt) {
    for (const v of [r.score_100, r.ssim, r.delta_e]) expect(v === null || Number.isFinite(v)).toBe(true);
  }
});

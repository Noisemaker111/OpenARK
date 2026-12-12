// visual-diff-explorer.test.ts — Stage 3 · Agent 3.7 offline proof (ZERO GPU / ZERO cargo):
//   - Real-schema parsing: parity-lint.json (E001–E010/W001–W004 offenders),
//     replay-regions.json + replay-regions.txt (exact Stage 2.1 values),
//     parity-audit.json counts.
//   - Deterministic ownership map for every E001–E010 + W001–W004 code.
//   - Priority ordering, worst-region ranking, related-code linking.
//   - Non-overlapping parallel_slots[] (disjoint owned files across slots).
//   - Atomic --out write + CLI run-dir discovery end-to-end (tmp fixtures).

import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import * as os from "node:os";
import path from "node:path";
import {
  buildActionMap,
  DIAGNOSTIC_OWNERSHIP,
  formatActionMap,
  parseAuditSummary,
  parseCliArgs,
  parseLintReport,
  parseRegionsJson,
  parseRegionsTxt,
  runVisualDiffExplorer,
  writeActionMapAtomic,
  type LintReport,
} from "./visual-diff-explorer";

const tmpDirs: string[] = [];
function tmpDir(): string {
  const d = mkdtempSync(path.join(os.tmpdir(), "visual-diff-test-"));
  tmpDirs.push(d);
  return d;
}
afterEach(() => {
  for (const d of tmpDirs.splice(0)) {
    try { rmSync(d, { recursive: true, force: true }); } catch { /* best effort */ }
  }
});

// Exact real shapes from the Stage 2.1 live run (truncated offender lists).
const LINT_FIXTURE = JSON.stringify({
  capture_id: "renderer_phase2e_cutover",
  map_name: "TheIsland_WP",
  engine_version: "UE 5.8.3 (ARK 98.15)",
  frame_index: 1079,
  error_count: 9,
  warning_count: 3,
  diagnostics: [
    {
      code: "E001", slug: "nanite-fallback", severity: "Error", pillar: "NaniteGeometry", impact_score: 100,
      title: "266 Nanite mesh asset(s) degraded",
      offenders: [
        { name: "UltimateRock_06", detail: "tris=15374/500000", impact_weight: 69164.85 },
        { name: "UltimateRock_04", detail: "tris=15238/500000", impact_weight: 59991.24 },
      ],
    },
    {
      code: "E010", slug: "visual-pixel-diff", severity: "Error", pillar: "VisualPixelDiff", impact_score: 100,
      title: "Visual pixel diff failed",
      offenders: [{ name: "tile(3, 1) [720..960, 135..270]", detail: "deltaE(mean=30.99)", impact_weight: 270.82 }],
    },
    {
      code: "E002", slug: "material-fallback", severity: "Error", pillar: "Materials", impact_score: 96,
      title: "431 material(s) fell back",
      offenders: [{ name: "MI_Shared_Rocks", detail: "instances=273090", impact_weight: 682725 }],
    },
    {
      code: "W001", slug: "nanite-triangle-budget", severity: "Warning", pillar: "NaniteGeometry", impact_score: 35,
      title: "8 Nanite leaf-page mesh(es) decoded 10%-50%",
      offenders: [{ name: "SM_Barnacles01", detail: "decoded only 34.9%", impact_weight: 2164.63 }],
    },
  ],
});

const REGIONS_JSON_FIXTURE = JSON.stringify({
  width: 1920, height: 1080, gpu_ms: 0, replay_ms: 126.5,
  diff_png: "diff-contact-sheet.png",
  regions: [
    { name: "all", score_100: 46.45, ssim: 0.3688, delta_e: 24.54, hf_ratio: 1.673, edge_corr: 0.3232, contrast_ratio: 0.931, luma_delta: -3.61, chroma_ratio: 0.902, mae_rgb: 46.7, diagnosis: "COLOR_OR_LIGHTING_MISMATCH" },
    { name: "sky_clouds", score_100: 56.72, ssim: 0.6668, delta_e: 18.65, hf_ratio: 1.793, edge_corr: 0.4258, contrast_ratio: 1.652, luma_delta: -15.67, chroma_ratio: 1.093, mae_rgb: 45.24, diagnosis: "CONTRAST_RANGE_MISMATCH" },
    { name: "rocks_L", score_100: 31.09, ssim: 0.2039, delta_e: 32.75, hf_ratio: 2.081, edge_corr: 0.2057, contrast_ratio: 1.086, luma_delta: -23.05, chroma_ratio: 0.552, mae_rgb: 56.8, diagnosis: "MISALIGNED_OR_MISSING_GEO" },
    { name: "water", score_100: 36.51, ssim: 0.1915, delta_e: 25.9, hf_ratio: 1.686, edge_corr: 0.1034, contrast_ratio: 0.955, luma_delta: -31.0, chroma_ratio: 0.835, mae_rgb: 49.73, diagnosis: "MISALIGNED_OR_MISSING_GEO" },
  ],
  worst_tiles: [{ x: 256, y: 448, region: "rocks_L", ssim: 0.0531, delta_e: 57.8, hf_ratio: 5.0, edge_corr: 0.0257, luma_delta: -119.29, diagnosis: "MISALIGNED_OR_MISSING_GEO" }],
});

const REGIONS_TXT_FIXTURE = `byte_parity (93.4ms, direct PNG pair 1920x1080):
region         score   SSIM     dE    HFx   edge   conX  dLuma  diagnosis
all            46.4%  0.369   24.5  1.67x  0.323  0.93x   -3.6  COLOR_OR_LIGHTING_MISMATCH
rocks_L        31.1%  0.204   32.8  2.08x  0.206  1.09x  -23.0  MISALIGNED_OR_MISSING_GEO
worst_64x64_tiles:
  ( 256, 448) [rocks_L     ] SSIM=0.053 dE=57.8 HF=5.00x edge=0.026 dLuma=-119.3 -> MISALIGNED_OR_MISSING_GEO
`;

const AUDIT_FIXTURE = JSON.stringify({
  schema_version: 1, capture_id: "renderer_phase2e_cutover", map_name: "TheIsland_WP",
  engine_version: "UE 5.8.3 (ARK 98.15)", frame_index: 1079, resolution: [1920, 1080],
  meshes: [{ asset_name: "UltimateRock_06" }, { asset_name: "SeaWeed07" }],
  materials: [{ material_name: "MI_Shared_Rocks" }],
  textures: [{ texture_name: "T_Rock_01_Albedo" }, { texture_name: "T_Rock_01_Material" }],
  landscape: [{ tile_key: "LandscapeTile_X1020_Y4590" }],
  scene_lighting: {}, cutover: {}, shader_invariants: {},
});

const lint = (): LintReport => parseLintReport(LINT_FIXTURE);

describe("real-schema parsing (Stage 2.1 live shapes)", () => {
  test("parity-lint.json: capture metadata, counts, offenders with impact weights", () => {
    const r = lint();
    expect(r.capture_id).toBe("renderer_phase2e_cutover");
    expect(r.error_count).toBe(9);
    expect(r.warning_count).toBe(3);
    expect(r.diagnostics).toHaveLength(4);
    const e001 = r.diagnostics[0]!;
    expect(e001.code).toBe("E001");
    expect(e001.offenders[0]).toMatchObject({ name: "UltimateRock_06", impact_weight: 69164.85 });
  });

  test("replay-regions.json: exact region values incl. worst rocks_L", () => {
    const regions = parseRegionsJson(REGIONS_JSON_FIXTURE);
    expect(regions).toHaveLength(4);
    const rocks = regions.find((r) => r.name === "rocks_L")!;
    expect(rocks.score_100).toBe(31.09);
    expect(rocks.diagnosis).toBe("MISALIGNED_OR_MISSING_GEO");
    expect(rocks.ssim).toBeCloseTo(0.2039);
  });

  test("replay-regions.txt fallback parses the markdown table, ignores worst tiles", () => {
    const regions = parseRegionsTxt(REGIONS_TXT_FIXTURE);
    expect(regions.map((r) => r.name)).toEqual(["all", "rocks_L"]);
    expect(regions[1]).toMatchObject({ score_100: 31.1, delta_e: 32.8, diagnosis: "MISALIGNED_OR_MISSING_GEO" });
  });

  test("parity-audit.json: section counts + capture metadata", () => {
    const a = parseAuditSummary(AUDIT_FIXTURE);
    expect(a.counts).toEqual({ meshes: 2, materials: 1, textures: 2, landscape: 1 });
    expect(a.capture_id).toBe("renderer_phase2e_cutover");
  });
});

describe("diagnostic ownership map (spec-exact, every code)", () => {
  test("E001 Nanite -> nanite/mod.rs + cache_mesh/mod.rs", () => {
    expect(DIAGNOSTIC_OWNERSHIP.E001!.owned_files).toEqual([
      "client/renderer/crates/ark-ue-bridge/src/live_mesh/nanite/mod.rs",
      "client/renderer/crates/ark-renderer-host/src/live/cache_mesh/mod.rs",
    ]);
  });
  test("E002/E003 Materials/Textures -> cache_tex/mod.rs + ark-material-bridge", () => {
    for (const c of ["E002", "E003"] as const) {
      expect(DIAGNOSTIC_OWNERSHIP[c]!.owned_files).toContain("client/renderer/crates/ark-renderer-host/src/live/cache_tex/mod.rs");
      expect(DIAGNOSTIC_OWNERSHIP[c]!.owned_files.some((f) => f.includes("ark-material-bridge"))).toBe(true);
    }
  });
  test("E004/E005 Landscape/Clutter -> landscape/mod.rs + host mod.rs (+ cull_ism/mod.rs for E005)", () => {
    expect(DIAGNOSTIC_OWNERSHIP.E004!.owned_files).toContain("client/renderer/crates/ark-ue-bridge/src/live_mesh/landscape/mod.rs");
    expect(DIAGNOSTIC_OWNERSHIP.E005!.owned_files).toContain("client/renderer/crates/ark-renderer-host/src/live/cull_ism/mod.rs");
  });
  test("E006/E008/E010 Lighting/Shaders/Pixels -> vk live.wgsl + volumetric clouds + clouds/mod.rs", () => {
    for (const c of ["E006", "E008", "E010"] as const) {
      expect(DIAGNOSTIC_OWNERSHIP[c]!.owned_files).toContain("client/renderer/crates/ark-vk-renderer/src/live.wgsl");
      expect(DIAGNOSTIC_OWNERSHIP[c]!.owned_files).toContain("client/renderer/crates/ark-vk-renderer/src/live/clouds/mod.rs");
    }
  });
  test("E007 Slate -> asa-client-prof cutover.rs", () => {
    expect(DIAGNOSTIC_OWNERSHIP.E007!.owned_files).toEqual([
      "client/crates/asa-client-prof/src/cutover.rs",
    ]);
  });
  test("every E001–E010 + W001–W004 code has files AND an exact fast test command", () => {
    for (const c of ["E001", "E002", "E003", "E004", "E005", "E006", "E007", "E008", "E009", "E010", "W001", "W002", "W003", "W004"]) {
      const own = DIAGNOSTIC_OWNERSHIP[c];
      expect(own, c).toBeDefined();
      expect(own!.owned_files.length, c).toBeGreaterThan(0);
      expect(own!.test_commands.length, c).toBeGreaterThan(0);
      expect(own!.test_commands[0]!, c).toMatch(/^(cargo test|bun )/);
    }
  });
});

describe("action map construction", () => {
  test("priority: impact_score desc, then offender weight, then code (E001 > E010 > E002 > W001)", () => {
    const map = buildActionMap({ lint: lint(), regions: parseRegionsJson(REGIONS_JSON_FIXTURE) });
    expect(map.diagnostics.map((d) => d.code)).toEqual(["E001", "E010", "E002", "W001"]);
    expect(map.diagnostics.map((d) => d.rank)).toEqual([1, 2, 3, 4]);
  });

  test("top offenders sorted by impact_weight; totals are exact sums", () => {
    const map = buildActionMap({ lint: lint() });
    const e002 = map.diagnostics.find((d) => d.code === "E002")!;
    expect(e002.total_impact_weight).toBeCloseTo(682725);
    expect(e002.top_offenders[0]!.name).toBe("MI_Shared_Rocks");
    expect(map.summary.offender_count).toBe(5);
  });

  test("regions ranked worst-first; worst excludes the aggregate 'all' region", () => {
    const map = buildActionMap({ lint: lint(), regions: parseRegionsJson(REGIONS_JSON_FIXTURE) });
    expect(map.regions[0]).toMatchObject({ name: "rocks_L", rank: 1 });
    expect(map.summary.worst_region).toBe("rocks_L");
    expect(map.summary.worst_score_100).toBe(31.09);
  });

  test("region related_codes link regions to their likely root-cause diagnostics", () => {
    const map = buildActionMap({ lint: lint(), regions: parseRegionsJson(REGIONS_JSON_FIXTURE) });
    const rocks = map.regions.find((r) => r.name === "rocks_L")!;
    expect(rocks.related_codes).toContain("E001");
    expect(rocks.owned_files).toContain("client/renderer/crates/ark-ue-bridge/src/live_mesh/nanite/mod.rs");
    const water = map.regions.find((r) => r.name === "water")!;
    expect(water.related_codes).toContain("E001"); // MISALIGNED_OR_MISSING_GEO -> nanite/cache_mesh
  });

  test("parallel_slots: disjoint owned files ACROSS slots, labels N.1/N.2/…, every code placed once", () => {
    const map = buildActionMap({ lint: lint(), regions: [] });
    const seen = new Set<string>();
    for (const slot of map.parallel_slots) {
      for (const f of slot.owned_files) {
        expect(seen.has(f), `file ${f} in two slots`).toBe(false);
        seen.add(f);
      }
    }
    expect(map.parallel_slots.map((s) => s.slot)).toEqual(map.parallel_slots.map((_, i) => `N.${i + 1}`));
    expect(map.parallel_slots.flatMap((s) => s.codes).sort()).toEqual(["E001", "E002", "E010", "W001"]);
    // E001 and W001 share nanite files -> same slot; E002 (cache_tex/material-bridge) must be disjoint from it.
    const e001 = map.diagnostics.find((d) => d.code === "E001")!;
    const w001 = map.diagnostics.find((d) => d.code === "W001")!;
    expect(w001.parallel_slot).toBe(e001.parallel_slot);
    const e002 = map.diagnostics.find((d) => d.code === "E002")!;
    expect(e002.parallel_slot).not.toBe(e001.parallel_slot);
  });

  test("empty diagnostics -> empty slots, zeroed summary, no throw", () => {
    const map = buildActionMap({
      lint: { capture_id: null, map_name: null, engine_version: null, frame_index: null, error_count: 0, warning_count: 0, diagnostics: [] },
    });
    expect(map.diagnostics).toEqual([]);
    expect(map.parallel_slots).toEqual([]);
    expect(map.summary.diagnostic_count).toBe(0);
    expect(formatActionMap(map)).toContain("diagnostics=0");
  });

  test("unknown code degrades to unmapped (no files, no test commands) instead of crashing", () => {
    const map = buildActionMap({
      lint: parseLintReport(JSON.stringify({ diagnostics: [{ code: "X999", severity: "Error", pillar: "Mystery", impact_score: 1, title: "?", offenders: [] }] })),
    });
    expect(map.diagnostics[0]!.owned_files).toEqual([]);
    expect(map.diagnostics[0]!.parallel_slot).toBe("N.1");
  });
});

describe("atomic write + run-dir CLI (end-to-end, tmp fixtures)", () => {
  test("writeActionMapAtomic round-trips and leaves no tmp files", () => {
    const dir = tmpDir();
    const out = path.join(dir, "action-map.json");
    writeActionMapAtomic(out, { schema_version: 1, probe: true });
    expect(JSON.parse(readFileSync(out, "utf8"))).toEqual({ schema_version: 1, probe: true });
    expect(readdirSync(dir).filter((f) => f.includes(".tmp-"))).toEqual([]);
  });

  test("runVisualDiffExplorer discovers parity-lint + regions.json in --run-dir and writes --out", () => {
    const dir = tmpDir();
    writeFileSync(path.join(dir, "parity-lint.json"), LINT_FIXTURE, "utf8");
    writeFileSync(path.join(dir, "replay-regions.json"), REGIONS_JSON_FIXTURE, "utf8");
    writeFileSync(path.join(dir, "parity-audit.json"), AUDIT_FIXTURE, "utf8");
    const out = path.join(dir, "action-map.json");
    const map = runVisualDiffExplorer({ runDir: dir, outPath: out });
    expect(existsSync(out)).toBe(true);
    const onDisk = JSON.parse(readFileSync(out, "utf8")) as typeof map;
    expect(onDisk.summary.failing_codes).toEqual(["E001", "E010", "E002", "W001"]);
    expect(onDisk.summary.worst_region).toBe("rocks_L");
    expect(onDisk.summary.audit_counts).toEqual({ meshes: 2, materials: 1, textures: 2, landscape: 1 });
    expect(onDisk.generated_from.sources.parity_lint).toContain("parity-lint.json");
    expect(onDisk.parallel_slots.length).toBeGreaterThanOrEqual(2);
  });

  test("runVisualDiffExplorer falls back to replay-regions.txt when JSON is absent", () => {
    const dir = tmpDir();
    writeFileSync(path.join(dir, "parity-lint.json"), LINT_FIXTURE, "utf8");
    writeFileSync(path.join(dir, "replay-regions.txt"), REGIONS_TXT_FIXTURE, "utf8");
    const map = runVisualDiffExplorer({ runDir: dir });
    expect(map.summary.region_count).toBe(2);
    expect(map.generated_from.sources.replay_regions_txt).toContain("replay-regions.txt");
  });

  test("missing parity-lint.json fails closed with usage", () => {
    const dir = tmpDir();
    expect(() => runVisualDiffExplorer({ runDir: dir })).toThrow(/parity-lint\.json not found/);
    expect(() => runVisualDiffExplorer({})).toThrow(/--run-dir|--lint-file/);
  });

  test("parseCliArgs: flags map exactly; unknown flags rejected", () => {
    expect(parseCliArgs(["--run-dir", "D", "--out", "O", "--top", "3"])).toEqual({
      runDir: "D", outPath: "O", topOffenders: 3,
    });
    expect(() => parseCliArgs(["--bogus"])).toThrow(/unknown argument/);
    expect(() => parseCliArgs(["--run-dir"])).toThrow(/requires a value/);
  });
});

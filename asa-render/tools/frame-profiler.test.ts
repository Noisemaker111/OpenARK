// frame-profiler.test.ts — Stage 3 · Agent 3.6 offline proof (ZERO GPU / ZERO cargo):
//   - Real stage2-1-proof schema parsing (rust_renderer / cutover / gpu_ms / vram_*).
//   - Per-pass pass_gpu_ms accounting + unaccounted_gpu_ms > 0.3 warning; absent -> uninstrumented.
//   - Top-10 triangle/VRAM offender ranking (real parity-audit mesh/texture fields).
//   - 200 FPS (5.0 ms) + 3.7 GB budget gap math.
//   - Atomic --out write + CLI end-to-end on a synthetic run dir.

import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import * as os from "node:os";
import path from "node:path";
import {
  buildFrameProfile, computeBudget, computeGpuBreakdown, formatFrameProfile,
  parseCliArgs, rankMeshOffenders, rankTextureOffenders, runFrameProfiler, writeProfileAtomic,
} from "./frame-profiler";

const tmpDirs: string[] = [];
function tmpDir(): string {
  const d = mkdtempSync(path.join(os.tmpdir(), "frame-profiler-test-"));
  tmpDirs.push(d);
  return d;
}
afterEach(() => {
  for (const d of tmpDirs.splice(0)) { try { rmSync(d, { recursive: true, force: true }); } catch { /* best effort */ } }
});

/** Real-shape fixture: mirrors stage2-1-proof result.json window 21 + parity meshes/textures. */
const realResult = () => ({
  matched: [
    { win: 12, mean_ms: 25.139, gpu_ms: 20.794, vram_local_mb: 6452.8, vram_spill_mb: 366.3,
      rust_renderer: { stage: "hot_toggle_off", enabled: false, extract_ms: 0, cull_ms: 0, upload_ms: 0, submit_ms: 0, steady_mean_ms: 0, steady_max_ms: 0, render_ms: null, cutover: { gpu_ms: 0, cull_ms: 0, submit_ms: 0 } },
      real_shader_cutover: { total_vulkan_gpu_ms: 0 } },
    { win: 21, mean_ms: 19.09, gpu_ms: 1.625, vram_local_mb: 6422.3, vram_spill_mb: 494.2,
      rust_renderer: { stage: "cutover_active", enabled: true, extract_ms: 0.657, cull_ms: 0.953, upload_ms: 0.407, submit_ms: 0.227, steady_mean_ms: 0.699, steady_max_ms: 1.26, render_ms: 15.642, cutover: { gpu_ms: 15.642, cull_ms: 0.953, submit_ms: 1.404 } },
      real_shader_cutover: { total_vulkan_gpu_ms: 0 } },
  ],
});
const realAudit = () => ({
  meshes: [
    { asset_name: "UltimateRock_06", decoded_tris: 15374, instance_count: 71359 },
    { asset_name: "SM_MediumRock_01", decoded_tris: 15495, instance_count: 52161 },
    { asset_name: "SeaWeed07", decoded_tris: 1203, instance_count: 43731 },
  ],
  textures: [
    { texture_name: "T_Rock_01_Albedo", pixel_format: "BC7", decoded_dim: [1024, 1024], source_dim: [1024, 1024], usage_count: 288735 },
    { texture_name: "T_Rock_01_Material", pixel_format: "RGBA8", decoded_dim: [1024, 1024], source_dim: [1024, 1024], usage_count: 288735 },
    { texture_name: "T_StumpCap_BC", pixel_format: "BC1", decoded_dim: [1024, 1024], source_dim: [4096, 4096], usage_count: 65318 },
  ],
});

describe("real stage2-1-proof schema parsing", () => {
  test("picks the last render_ms window and parses CPU/GPU fields exactly", () => {
    const p = buildFrameProfile({ runDir: "fixture", result: realResult(), parityAudit: realAudit() });
    expect(p.representative_window).toBe(21);
    expect(p.cpu).toMatchObject({ extract_ms: 0.66, cull_ms: 0.95, upload_ms: 0.41, submit_ms: 0.23, steady_mean_ms: 0.7, steady_max_ms: 1.26, engine_gpu_ms: 1.63, total_cpu_ms: 2.24 });
    expect(p.gpu.total_gpu_ms).toBe(15.64);
    expect(p.mean_ms).toBe(19.09);
  });

  test("falls back to cutover.gpu_ms when render_ms is null (window 22 shape)", () => {
    const result = realResult();
    result.matched[1].rust_renderer.render_ms = null;
    result.matched[1].rust_renderer.cutover.gpu_ms = 15.664;
    const p = buildFrameProfile({ runDir: "fixture", result });
    expect(p.gpu.total_gpu_ms).toBe(15.66);
  });

  test("absent pass_gpu_ms flags uninstrumented and the whole GPU time is unaccounted", () => {
    expect(computeGpuBreakdown(3.2, null)).toMatchObject({ total_gpu_ms: 3.2, uninstrumented: true, unaccounted_gpu_ms: 3.2, unaccounted_warning: true });
    const p = buildFrameProfile({ runDir: "fixture", result: realResult() });
    expect(p.gpu.uninstrumented).toBe(true);
    expect(p.warnings.join(" ")).toContain("uninstrumented");
  });
});

describe("per-pass pass_gpu_ms accounting", () => {
  test("sums passes, attributes the rest, and warns only when unaccounted > 0.3 ms", () => {
    // Stage 3F.3: lighting 0.8 <= opaque 1.2 is Pass 2A (subset), so it is NOT
    // added on top of opaque: pass_sum = 0.4+1.2+0.2+0.3+0.1+0.1 = 2.3.
    const ok = computeGpuBreakdown(3.2, { raw: { shadow_ms: 0.4, opaque_ms: 1.2, sky_ms: 0.2, clouds_ms: 0.3, water_ms: 0.1, lighting_ms: 0.8, post_slate_ms: 0.1 }, source: "window" });
    expect(ok.uninstrumented).toBe(false);
    expect(ok.z_prepass_ms).toBe(0.8);
    expect(ok.opaque_shade_ms).toBe(0.4);
    expect(ok.pass_sum_ms).toBe(2.3);
    expect(ok.unaccounted_gpu_ms).toBe(0.9);
    expect(ok.unaccounted_warning).toBe(true);
    expect(ok.top_pass).toBe("z_prepass");

    const bad = computeGpuBreakdown(3.2, { raw: { shadow_ms: 0.4, opaque_ms: 1.0 }, source: "window" });
    expect(bad.unaccounted_gpu_ms).toBe(1.8);
    expect(bad.unaccounted_warning).toBe(true);
    expect(bad.passes_ms.sky).toBeNull();
    expect(bad.z_prepass_ms).toBeNull();
    expect(bad.opaque_shade_ms).toBe(1.0);
  });

  test("legacy lighting_ms=0: no split, pass_sum identical to pre-3F.3 accounting", () => {
    const g = computeGpuBreakdown(3.1, { raw: { shadow_ms: 0.4, opaque_ms: 1.2, sky_ms: 0.2, clouds_ms: 0.3, water_ms: 0.1, lighting_ms: 0, post_slate_ms: 0.1 }, source: "window" });
    expect(g.z_prepass_ms).toBeNull();
    expect(g.opaque_shade_ms).toBe(1.2);
    expect(g.pass_sum_ms).toBe(2.3);
    expect(g.unaccounted_gpu_ms).toBe(0.8);
  });

  test("lighting > opaque is not a subset: no split, still counted (over-accounting alarms)", () => {
    const g = computeGpuBreakdown(3.0, { raw: { shadow_ms: 0.4, opaque_ms: 1.0, lighting_ms: 2.0 }, source: "window" });
    expect(g.z_prepass_ms).toBeNull();
    expect(g.opaque_shade_ms).toBe(1.0);
    expect(g.pass_sum_ms).toBe(3.4);
    expect(g.unaccounted_gpu_ms).toBe(-0.4);
    expect(g.unaccounted_warning).toBe(true);
    expect(g.top_pass).toBe("lighting");
  });

  test("explicit z_prepass_ms wins and a duplicate lighting slot is not double-counted", () => {
    const g = computeGpuBreakdown(12.0, { raw: { shadow_ms: 1.0, opaque_ms: 10.0, z_prepass_ms: 2.5, lighting_ms: 2.5, post_slate_ms: 1.0 }, source: "window" });
    expect(g.z_prepass_ms).toBe(2.5);
    expect(g.opaque_shade_ms).toBe(7.5);
    expect(g.pass_sum_ms).toBe(12.0);
    expect(g.unaccounted_gpu_ms).toBe(0);
    expect(g.top_pass).toBe("opaque_shade");
  });

  test("island-1k9O8L window 22 (real 3F.3 numbers): Pass 2A/2B split, no double-count", () => {
    // sky_clouds=0.403 arrives as sky_ms here (clouds absent in the fixture).
    const g = computeGpuBreakdown(26.242, { raw: { shadow_ms: 3.088, opaque_ms: 22.302, sky_ms: 0.403, water_ms: 0.008, lighting_ms: 2.435, post_slate_ms: 0.331 }, source: "window" });
    expect(g.z_prepass_ms).toBeCloseTo(2.435, 1); // rounds to 2.44 at 2dp
    expect(g.opaque_shade_ms).toBeCloseTo(19.867, 1); // 22.30 - 2.44 = 19.86 at 2dp
    expect((g.z_prepass_ms as number) + (g.opaque_shade_ms as number)).toBeCloseTo(g.passes_ms.opaque as number, 2);
    expect(g.pass_sum_ms).toBeCloseTo(26.13, 2); // NOT 28.57 (old double-counted sum)
    expect(g.unaccounted_gpu_ms).not.toBeNull();
    expect(g.unaccounted_gpu_ms as number).toBeGreaterThanOrEqual(0);
    expect(g.top_pass).toBe("opaque_shade");
    expect(g.top_pass_ms).toBeCloseTo(19.867, 1);
  });

  test("pass_gpu_ms in result.json flows through buildFrameProfile", () => {
    const result = realResult();
    (result.matched[1] as Record<string, unknown>).pass_gpu_ms = { shadow_ms: 15.0, opaque_ms: 0.4, sky_ms: 0.1, clouds_ms: 0.05, water_ms: 0.02, lighting_ms: 0.05, post_slate_ms: 0.02 };
    const p = buildFrameProfile({ runDir: "fixture", result });
    expect(p.gpu.uninstrumented).toBe(false);
    expect(p.gpu.passes_ms.shadow).toBe(15);
    // lighting 0.05 <= opaque 0.4 is Pass 2A (subset): pass_sum excludes it.
    expect(p.gpu.z_prepass_ms).toBe(0.05);
    expect(p.gpu.opaque_shade_ms).toBe(0.35);
    expect(p.gpu.pass_sum_ms).toBe(15.59);
    expect(p.gpu.unaccounted_gpu_ms).toBe(0.05);
    expect(p.gpu.unaccounted_warning).toBe(false);
    expect(p.sources.pass_gpu_source).toBe("window");
  });

  test("island window 22 flows through buildFrameProfile + formatted summary", () => {
    const result = realResult();
    result.matched[1].rust_renderer.render_ms = 26.242;
    (result.matched[1] as Record<string, unknown>).pass_gpu_ms = { shadow_ms: 3.088, opaque_ms: 22.302, sky_ms: 0.403, water_ms: 0.008, lighting_ms: 2.435, post_slate_ms: 0.331 };
    const p = buildFrameProfile({ runDir: "fixture", result });
    expect(p.gpu.z_prepass_ms).toBeCloseTo(2.435, 1);
    expect(p.gpu.opaque_shade_ms).toBeCloseTo(19.867, 1);
    expect(p.gpu.unaccounted_gpu_ms as number).toBeGreaterThanOrEqual(0);
    expect(p.gpu.top_pass).toBe("opaque_shade");
    const text = formatFrameProfile(p);
    expect(text).toContain("z_prepass=");
    expect(text).toContain("opaque_shade=");
    expect(text).toContain("top_pass=opaque_shade");
  });
});

describe("top-10 triangle & VRAM offenders", () => {
  test("ranks meshes by instance_count * decoded_tris with % of scene", () => {
    const { offenders, totalTris } = rankMeshOffenders(realAudit().meshes);
    expect(offenders[0]).toMatchObject({ rank: 1, asset_name: "UltimateRock_06", drawn_instances: 71359, decoded_tris: 15374, total_tris: 71359 * 15374 });
    expect(offenders[0].pct_of_scene_tris).toBeGreaterThan(50);
    expect(offenders.map((o) => o.asset_name)).toEqual(["UltimateRock_06", "SM_MediumRock_01", "SeaWeed07"]);
    expect(totalTris).toBe(offenders.reduce((s, o) => s + o.total_tris, 0));
  });

  test("ranks textures by decoded w*h*bpp (RGBA8 1024^2 beats BC7/BC1), usage breaks ties", () => {
    const { offenders } = rankTextureOffenders(realAudit().textures);
    expect(offenders.map((o) => o.texture_name)).toEqual(["T_Rock_01_Material", "T_Rock_01_Albedo", "T_StumpCap_BC"]);
    expect(offenders[0]).toMatchObject({ pixel_format: "RGBA8", width: 1024, height: 1024, bpp: 4, estimated_vram_bytes: 4194304, estimated_vram_mb: 4 });
    expect(offenders[2].estimated_vram_bytes).toBe(524288); // BC1 0.5 bpp on decoded 1024, not source 4096
  });

  test("caps at 10 and handles drawn_instances alias", () => {
    const many = Array.from({ length: 15 }, (_, i) => ({ asset_name: `M${i}`, decoded_tris: 100 - i, drawn_instances: 10 }));
    const { offenders } = rankMeshOffenders(many);
    expect(offenders).toHaveLength(10);
    expect(offenders[0].asset_name).toBe("M0");
  });
});

describe("200 FPS (5.0 ms) & 3.7 GB budget math", () => {
  test("GPU bottleneck: ceiling, ms-over-floor, VRAM gaps (stage2-1 numbers)", () => {
    const p = buildFrameProfile({ runDir: "fixture", result: realResult(), parityAudit: realAudit() });
    expect(p.budget.bottleneck).toBe("gpu");
    expect(p.budget.bottleneck_ms).toBe(15.64);
    expect(p.budget.theoretical_fps_ceiling).toBe(63.94);
    expect(p.budget.ms_over_200fps_floor).toBe(10.64);
    expect(p.budget.effective_fps).toBe(52.38); // 1000 / mean_ms 19.09
    expect(p.budget.vram_gb).toBe(6.27);
    expect(p.budget.vram_over_ceiling_gb).toBe(2.57);
    expect(p.budget.vram_spill_mb).toBe(494.2);
  });

  test("under-budget GPU (3.2 ms / 3.6 GB) is on-track: negative gaps", () => {
    const b = computeBudget(
      { extract_ms: 0.2, cull_ms: 0.3, upload_ms: 0.1, submit_ms: 0.1, steady_mean_ms: 0.7, steady_max_ms: 1, engine_gpu_ms: 1.5, total_cpu_ms: 0.7 },
      { total_gpu_ms: 3.2, passes_ms: {} as never, z_prepass_ms: null, opaque_shade_ms: null, pass_sum_ms: null, top_pass: null, top_pass_ms: null, uninstrumented: true, unaccounted_gpu_ms: 3.2, unaccounted_warning: true },
      4.0, 3686.4, 0,
    );
    expect(b.bottleneck).toBe("gpu");
    expect(b.ms_over_200fps_floor).toBe(-1.8);
    expect(b.theoretical_fps_ceiling).toBe(312.5);
    expect(b.vram_over_ceiling_gb).toBe(-0.1);
  });

  test("summary is a ~20-line table naming the top offenders", () => {
    const p = buildFrameProfile({ runDir: "fixture", result: realResult(), parityAudit: realAudit() });
    const lines = formatFrameProfile(p).split("\n");
    expect(lines.length).toBeGreaterThanOrEqual(14);
    expect(lines.length).toBeLessThanOrEqual(24);
    expect(lines.join("\n")).toContain("UltimateRock_06");
    expect(lines.join("\n")).toContain("T_Rock_01_Material");
  });
});

describe("atomic --out write & CLI", () => {
  test("writeProfileAtomic leaves no tmp behind and writes valid JSON", () => {
    const dir = tmpDir();
    const out = path.join(dir, "nested", "profile.json");
    writeProfileAtomic(out, { schema_version: 1, probe: true });
    expect(JSON.parse(readFileSync(out, "utf8"))).toEqual({ schema_version: 1, probe: true });
    expect(readdirSync(path.dirname(out)).filter((f) => f.includes(".tmp-"))).toEqual([]);
  });

  test("runFrameProfiler end-to-end on a synthetic run dir (no parity docs -> empty offenders)", () => {
    const dir = tmpDir();
    writeFileSync(path.join(dir, "result.json"), JSON.stringify(realResult()));
    const out = path.join(dir, "out.json");
    const profile = runFrameProfiler({ runDir: dir, outPath: out });
    expect(existsSync(out)).toBe(true);
    expect(JSON.parse(readFileSync(out, "utf8")).gpu.total_gpu_ms).toBe(15.64);
    expect(profile.top_triangle_offenders).toEqual([]);
    expect(profile.sources.has_parity_audit).toBe(false);
  });

  test("parseCliArgs accepts --run-dir/--out space and = forms, rejects unknowns", () => {
    expect(parseCliArgs(["--run-dir", "some/dir", "--out", "p.json"])).toEqual({ runDir: "some/dir", outPath: "p.json" });
    expect(parseCliArgs(["--run-dir=some/dir", "--out=p.json"])).toEqual({ runDir: "some/dir", outPath: "p.json" });
    expect(() => parseCliArgs(["--bogus"])).toThrow("unknown flag");
    expect(() => parseCliArgs([])).toThrow("--run-dir");
  });
});

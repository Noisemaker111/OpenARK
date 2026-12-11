// frame-profiler.pbt.test.ts — Stage 3D · Agent 3D.4 tear property hunt.
// Adversarial invariants: no NaN/Infinity/negative leaks, over-accounting
// (passes summing MORE than total) must alarm just like a positive gap,
// percentages stay in [0,100], top-N sorted & capped, and a 0/missing GPU or
// VRAM reading must never silently pass the 200 FPS / 3.7 GB budgets.
// Stage 3J.3: Pass 2A/2B split invariants (z+shade==opaque, no double-count).

import { describe, expect, test } from "bun:test";
import { propTest } from "@anomaly/tear/pbt/bun";
import { gen, property, type Gen } from "@anomaly/tear/pbt";
import {
  buildFrameProfile,
  computeBudget,
  computeGpuBreakdown,
  formatFrameProfile,
  rankMeshOffenders,
  rankTextureOffenders,
  UNACCOUNTED_WARN_MS,
  type CpuBreakdown,
  type GpuBreakdown,
  PASS_NAMES,
} from "./frame-profiler";

const messyNum: Gen<number> = gen.oneOf(
  gen.constantFrom(0, -1, -5, 0.5, 1, 3.2, 5, 100, 1000, Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY),
  gen.int(-10, 200),
  gen.float64({ min: -10, max: 200, allowNan: true, allowInfinity: true }),
);
const messyCount: Gen<number> = gen.oneOf(
  gen.constantFrom(0, -1, -100, 1, 10, 1000, 1e9, 1e308, Number.NaN, Number.POSITIVE_INFINITY),
  gen.int(-5, 100000),
  gen.float64({ min: -5, max: 1e6, allowNan: true, allowInfinity: true }),
);

const finiteOrNull = (v: number | null): boolean => v === null || Number.isFinite(v);
const nonNegOrNull = (v: number | null): boolean => v === null || (Number.isFinite(v) && v >= 0);
const posOrNull = (v: number | null): boolean => v === null || (Number.isFinite(v) && v > 0);
/** Sanitized pass value the implementation is expected to keep: finite & >= 0. */
const sanePass = (v: number): number | null => (Number.isFinite(v) && v >= 0 ? v : null);
const saneTotal = (v: number): number | null => (Number.isFinite(v) && v >= 0 ? v : null);

function expectAllFiniteNumbers(value: unknown, path = "$"): void {
  if (typeof value === "number") {
    expect(Number.isFinite(value), `${path} must be finite, got ${value}`).toBe(true);
  } else if (Array.isArray(value)) {
    value.forEach((v, i) => expectAllFiniteNumbers(v, `${path}[${i}]`));
  } else if (value && typeof value === "object") {
    for (const [k, v] of Object.entries(value)) expectAllFiniteNumbers(v, `${path}.${k}`);
  }
}

describe("frame-profiler property invariants", () => {
  propTest(
    "gpu passes: totals/passes finite & >= 0, unaccounted accurate, over-accounting alarms",
    { maxRuns: 250 },
    property(messyNum, messyNum, messyNum, messyNum, messyNum, messyNum, messyNum, messyNum,
      (total, p0, p1, p2, p3, p4, p5, p6) => {
        const raw: Record<string, number> = {
          shadow_ms: p0, opaque_ms: p1, sky_ms: p2, clouds_ms: p3,
          water_ms: p4, lighting_ms: p5, post_slate_ms: p6,
        };
        const gpu = computeGpuBreakdown(total, { raw, source: "window" });

        expect(nonNegOrNull(gpu.total_gpu_ms), `total=${total}`).toBe(true);
        expect(gpu.total_gpu_ms).toBe(saneTotal(total) === null ? null : Math.round((saneTotal(total) as number) * 100) / 100);
        for (const name of PASS_NAMES) {
          expect(nonNegOrNull(gpu.passes_ms[name]), `pass ${name}=${raw[`${name}_ms`]}`).toBe(true);
        }
        expect(finiteOrNull(gpu.unaccounted_gpu_ms)).toBe(true);

        // Stage 3F.3 split (mirror of implementation, on the rounded passes it emits):
        // lighting is Pass 2A iff 0 < lighting <= opaque; then it is excluded from the sum.
        const r2 = (v: number): number => Math.round(v * 100) / 100;
        const saneR = (name: string): number | null => { const s = sanePass(raw[`${name}_ms`] as number); return s === null ? null : r2(s); };
        const opaqueR = saneR("opaque");
        const lightingR = saneR("lighting");
        const isSubset = lightingR !== null && lightingR > 0 && opaqueR !== null && lightingR <= opaqueR;
        const sum = PASS_NAMES.reduce((s, n) => (n === "lighting" && isSubset ? s : s + (saneR(n) ?? 0)), 0);

        expect(nonNegOrNull(gpu.z_prepass_ms), `z opaque=${opaqueR} lighting=${lightingR}`).toBe(true);
        expect(nonNegOrNull(gpu.opaque_shade_ms), `shade opaque=${opaqueR}`).toBe(true);
        expect(nonNegOrNull(gpu.pass_sum_ms), `pass_sum sum=${sum}`).toBe(true);
        expect(nonNegOrNull(gpu.top_pass_ms), "top_pass_ms").toBe(true);
        if (opaqueR === null) {
          expect(gpu.z_prepass_ms).toBeNull();
          expect(gpu.opaque_shade_ms).toBeNull();
        } else if (isSubset) {
          expect(gpu.z_prepass_ms).toBe(lightingR);
          expect(gpu.opaque_shade_ms).not.toBeNull();
          // z_prepass + opaque_shade == opaque (never double-counted, never lost).
          expect(Math.abs(((gpu.z_prepass_ms as number) + (gpu.opaque_shade_ms as number)) - opaqueR)).toBeLessThanOrEqual(0.01);
        } else {
          expect(gpu.z_prepass_ms).toBeNull();
          expect(gpu.opaque_shade_ms).toBe(opaqueR);
        }
        if (gpu.pass_sum_ms !== null) {
          expect(Math.abs(gpu.pass_sum_ms - sum), `pass_sum=${gpu.pass_sum_ms} sum=${sum}`).toBeLessThanOrEqual(0.05);
        }
        const splitCandidates = [saneR("shadow"), gpu.opaque_shade_ms, isSubset ? gpu.z_prepass_ms : null, saneR("sky"), saneR("clouds"), saneR("water"), isSubset ? null : lightingR, saneR("post_slate")].filter((v): v is number => v !== null && v > 0);
        if (splitCandidates.length === 0) {
          expect(gpu.top_pass).toBeNull();
          expect(gpu.top_pass_ms).toBeNull();
        } else {
          expect(gpu.top_pass).not.toBeNull();
          expect(gpu.top_pass_ms).toBe(Math.max(...splitCandidates));
        }

        const t = saneTotal(total);
        if (t !== null) {
          const expectedUnaccounted = t - sum;
          expect(gpu.unaccounted_gpu_ms, `unaccounted total=${t} sum=${sum}`).not.toBeNull();
          expect(Math.abs((gpu.unaccounted_gpu_ms as number) - expectedUnaccounted)).toBeLessThanOrEqual(0.05);
          // BOTH directions must alarm: positive gap AND over-accounting.
          if (Math.abs(expectedUnaccounted) > UNACCOUNTED_WARN_MS + 0.05) {
            expect(gpu.unaccounted_warning, `unacc=${expectedUnaccounted} must warn`).toBe(true);
          }
          if (Math.abs(expectedUnaccounted) < UNACCOUNTED_WARN_MS - 0.05) {
            expect(gpu.unaccounted_warning, `unacc=${expectedUnaccounted} must not warn`).toBe(false);
          }
        } else {
          expect(gpu.unaccounted_gpu_ms).toBeNull();
          expect(gpu.unaccounted_warning).toBe(false);
        }
      }),
  );

  propTest(
    "pass2 split: explicit z_prepass_ms never double-counted, z+shade==opaque",
    { maxRuns: 250 },
    property(messyNum, messyNum, messyNum, messyNum,
      (total, opaque, zRaw, lighting) => {
        const gpu = computeGpuBreakdown(total, { raw: { opaque_ms: opaque, z_prepass_ms: zRaw, lighting_ms: lighting }, source: "window" });
        const r2 = (v: number): number => Math.round(v * 100) / 100;
        const saneR = (v: number): number | null => { const s = sanePass(v); return s === null ? null : r2(s); };
        const opaqueR = saneR(opaque);
        const zR = saneR(zRaw);
        const lightingR = saneR(lighting);
        const fallbackSubset = zR === null && lightingR !== null && lightingR > 0 && opaqueR !== null && lightingR <= opaqueR;
        const zEff = zR !== null ? (opaqueR === null ? zR : Math.min(zR, opaqueR)) : fallbackSubset ? lightingR : null;
        const lightingIsZ = zR !== null ? lightingR !== null && Math.abs(lightingR - zR) <= 0.01 : fallbackSubset;
        const shade = opaqueR === null ? null : zEff === null ? opaqueR : r2(Math.max(0, opaqueR - zEff));
        const sum = (opaqueR ?? 0) + (lightingR !== null && !lightingIsZ ? lightingR : 0);

        expect(gpu.z_prepass_ms).toBe(zEff);
        expect(gpu.opaque_shade_ms).toBe(shade);
        if (opaqueR !== null && zEff !== null) {
          expect(Math.abs(((gpu.z_prepass_ms as number) + (gpu.opaque_shade_ms as number)) - opaqueR)).toBeLessThanOrEqual(0.01);
        }
        if (gpu.pass_sum_ms !== null) {
          expect(Math.abs(gpu.pass_sum_ms - sum), `pass_sum=${gpu.pass_sum_ms} sum=${sum}`).toBeLessThanOrEqual(0.05);
        } else {
          expect(opaqueR).toBeNull();
          expect(lightingR).toBeNull();
        }
        const t = saneTotal(total);
        if (t !== null && gpu.unaccounted_gpu_ms !== null) {
          expect(Math.abs(gpu.unaccounted_gpu_ms - (t - sum))).toBeLessThanOrEqual(0.05);
        }
      }),
  );

  propTest(
    "budget: ceiling/ms-over-floor/vram never NaN, never silently pass on 0 or missing",
    { maxRuns: 250 },
    property(messyNum, messyNum, messyNum, messyNum, messyNum, messyNum,
      (gpuMs, cpuMs, engineMs, meanMs, vramMb, spillMb) => {
        const cpu: CpuBreakdown = {
          extract_ms: 0.1, cull_ms: 0.1, upload_ms: 0.1, submit_ms: 0.1,
          steady_mean_ms: 0.4, steady_max_ms: 0.5, engine_gpu_ms: engineMs, total_cpu_ms: cpuMs,
        };
        const gpu = { total_gpu_ms: gpuMs, passes_ms: {}, uninstrumented: true, unaccounted_gpu_ms: null, unaccounted_warning: false } as unknown as GpuBreakdown;
        const b = computeBudget(cpu, gpu, meanMs, vramMb, spillMb);

        expect(posOrNull(b.bottleneck_ms), `bottleneck_ms gpu=${gpuMs} cpu=${cpuMs} eng=${engineMs}`).toBe(true);
        expect(posOrNull(b.theoretical_fps_ceiling), "ceiling").toBe(true);
        expect(posOrNull(b.effective_fps), "effective_fps").toBe(true);
        expect(finiteOrNull(b.ms_over_200fps_floor), "ms_over").toBe(true);
        expect(nonNegOrNull(b.vram_gb), `vram_gb mb=${vramMb}`).toBe(true);
        expect(finiteOrNull(b.vram_over_ceiling_gb), "vram_over").toBe(true);
        expect(nonNegOrNull(b.vram_spill_mb), `spill=${spillMb}`).toBe(true);

        const saneMs = [gpuMs, cpuMs, engineMs].filter((v) => Number.isFinite(v) && v > 0);
        if (saneMs.length === 0) {
          // 0 / negative / NaN / missing everywhere: unknown budget, NOT a silent pass.
          expect(b.bottleneck_ms).toBeNull();
          expect(b.theoretical_fps_ceiling).toBeNull();
          expect(b.ms_over_200fps_floor).toBeNull();
        } else {
          expect(b.bottleneck_ms).toBe(Math.max(...saneMs));
          expect(b.ms_over_200fps_floor).not.toBeNull();
          expect(Math.abs((b.ms_over_200fps_floor as number) - ((b.bottleneck_ms as number) - 5.0))).toBeLessThanOrEqual(0.01);
          // Ceiling is null only when 1000/bottleneck overflows double range
          // (subnormal bottleneck); then it must still be finite-or-null.
          if (b.theoretical_fps_ceiling !== null) {
            expect(Math.abs((b.theoretical_fps_ceiling as number) - 1000 / (b.bottleneck_ms as number))).toBeLessThanOrEqual(0.02 * (b.theoretical_fps_ceiling as number) + 0.01);
          } else {
            expect(1000 / (b.bottleneck_ms as number)).toBe(Number.POSITIVE_INFINITY);
          }
        }
        if (!(Number.isFinite(vramMb) && vramMb > 0)) {
          expect(b.vram_gb).toBeNull();
          expect(b.vram_over_ceiling_gb).toBeNull();
        } else {
          expect(b.vram_over_ceiling_gb).not.toBeNull();
        }
      }),
  );

  propTest(
    "mesh offenders: pct in [0,100], sorted, <=10, no negative/NaN/Inf counts leak",
    { maxRuns: 200 },
    property(
      gen.array(
        gen.record({
          asset_name: gen.string({ maxLength: 8 }),
          drawn_instances: messyCount,
          decoded_tris: messyCount,
        }),
        { maxLength: 12 },
      ),
      (meshes) => {
        const { offenders, totalTris } = rankMeshOffenders(meshes);
        expect(offenders.length).toBeLessThanOrEqual(10);
        expect(Number.isFinite(totalTris) && totalTris >= 0).toBe(true);
        offenders.forEach((o, i) => {
          expect(o.rank).toBe(i + 1);
          expect(o.drawn_instances >= 0 && Number.isFinite(o.drawn_instances), `drawn ${o.drawn_instances}`).toBe(true);
          expect(o.decoded_tris >= 0 && Number.isFinite(o.decoded_tris), `tris ${o.decoded_tris}`).toBe(true);
          expect(Number.isFinite(o.total_tris) && o.total_tris > 0, `total_tris ${o.total_tris}`).toBe(true);
          expect(Number.isFinite(o.pct_of_scene_tris) && o.pct_of_scene_tris >= 0 && o.pct_of_scene_tris <= 100, `pct ${o.pct_of_scene_tris}`).toBe(true);
          if (i > 0) expect(offenders[i - 1]!.total_tris).toBeGreaterThanOrEqual(o.total_tris);
        });
        expectAllFiniteNumbers(offenders);
      },
    ),
  );

  propTest(
    "texture offenders: pct in [0,100], sorted, <=10, no negative/NaN/Inf dims leak",
    { maxRuns: 200 },
    property(
      gen.array(
        gen.record({
          texture_name: gen.string({ maxLength: 8 }),
          pixel_format: gen.constantFrom("BC1", "BC7", "RGBA8", "G8", "UNKNOWN_FMT"),
          w: messyCount,
          h: messyCount,
          usage_count: messyCount,
        }).map((t) => ({ texture_name: t.texture_name, pixel_format: t.pixel_format, decoded_dim: [t.w, t.h], usage_count: t.usage_count })),
        { maxLength: 12 },
      ),
      (textures) => {
        const { offenders, totalBytes } = rankTextureOffenders(textures);
        expect(offenders.length).toBeLessThanOrEqual(10);
        expect(Number.isFinite(totalBytes) && totalBytes >= 0).toBe(true);
        offenders.forEach((o, i) => {
          expect(o.rank).toBe(i + 1);
          expect(o.width >= 0 && Number.isFinite(o.width), `w ${o.width}`).toBe(true);
          expect(o.height >= 0 && Number.isFinite(o.height), `h ${o.height}`).toBe(true);
          expect(Number.isFinite(o.estimated_vram_bytes) && o.estimated_vram_bytes > 0, `bytes ${o.estimated_vram_bytes}`).toBe(true);
          expect(Number.isFinite(o.estimated_vram_mb) && o.estimated_vram_mb >= 0).toBe(true);
          expect(Number.isFinite(o.pct_of_parsed_vram) && o.pct_of_parsed_vram >= 0 && o.pct_of_parsed_vram <= 100, `pct ${o.pct_of_parsed_vram}`).toBe(true);
          if (i > 0) expect(offenders[i - 1]!.estimated_vram_bytes).toBeGreaterThanOrEqual(o.estimated_vram_bytes);
        });
        expectAllFiniteNumbers(offenders);
      },
    ),
  );

  propTest(
    "buildFrameProfile: arbitrary windows never leak NaN/Inf, missing GPU/VRAM always warns",
    { maxRuns: 200 },
    property(messyNum, messyNum, messyNum, messyNum, messyNum, messyNum, messyNum, messyNum, messyNum, messyNum, messyNum, messyNum,
      (meanMs, gpuWin, vramLocal, vramSpill, renderMs, cutoverMs, extractMs, cullMs, uploadMs, submitMs, vulkanMs, passMs) => {
        const profile = buildFrameProfile({
          runDir: "pbt",
          result: {
            matched: [{
              win: 1, mean_ms: meanMs, gpu_ms: gpuWin, vram_local_mb: vramLocal, vram_spill_mb: vramSpill,
              pass_gpu_ms: { shadow_ms: passMs, opaque_ms: passMs },
              rust_renderer: {
                extract_ms: extractMs, cull_ms: cullMs, upload_ms: uploadMs, submit_ms: submitMs,
                render_ms: renderMs, cutover: { gpu_ms: cutoverMs, cull_ms: cullMs },
              },
              real_shader_cutover: { total_vulkan_gpu_ms: vulkanMs },
            }],
          },
          parityAudit: {
            meshes: [{ asset_name: "M", decoded_tris: passMs, instance_count: renderMs }],
            textures: [{ texture_name: "T", pixel_format: "BC7", decoded_dim: [passMs, renderMs], usage_count: 1 }],
          },
        });
        expectAllFiniteNumbers(profile);
        expect(posOrNull(profile.budget.bottleneck_ms)).toBe(true);
        expect(posOrNull(profile.budget.theoretical_fps_ceiling)).toBe(true);
        expect(nonNegOrNull(profile.budget.vram_gb)).toBe(true);
        expect(nonNegOrNull(profile.gpu.total_gpu_ms)).toBe(true);
        for (const name of PASS_NAMES) expect(nonNegOrNull(profile.gpu.passes_ms[name])).toBe(true);
        expect(nonNegOrNull(profile.gpu.z_prepass_ms)).toBe(true);
        expect(nonNegOrNull(profile.gpu.opaque_shade_ms)).toBe(true);
        expect(nonNegOrNull(profile.gpu.pass_sum_ms)).toBe(true);
        expect(nonNegOrNull(profile.gpu.top_pass_ms)).toBe(true);
        if (profile.gpu.passes_ms.opaque !== null && profile.gpu.z_prepass_ms !== null) {
          expect(Math.abs((profile.gpu.z_prepass_ms + (profile.gpu.opaque_shade_ms ?? 0)) - profile.gpu.passes_ms.opaque)).toBeLessThanOrEqual(0.01);
        }
        const formatted = formatFrameProfile(profile);
        expect(formatted).not.toContain("NaN");
        expect(formatted).not.toContain("Infinity");
        // Never silently pass: unknown bottleneck or VRAM must be flagged.
        if (profile.budget.bottleneck_ms === null) expect(profile.warnings.length).toBeGreaterThan(0);
        if (profile.budget.vram_gb === null) expect(profile.warnings.length).toBeGreaterThan(0);
        // Over-accounting must be flagged in warnings too.
        if (profile.gpu.unaccounted_gpu_ms !== null && profile.gpu.unaccounted_gpu_ms < -UNACCOUNTED_WARN_MS) {
          expect(profile.gpu.unaccounted_warning).toBe(true);
          expect(profile.warnings.join(" ")).toContain("unaccounted");
        }
      }),
  );
});

test("deterministic regressions: over-accounting and negative passes", () => {
  const over = computeGpuBreakdown(1.0, { raw: { shadow_ms: 2.0, opaque_ms: 1.0 }, source: "window" });
  expect(over.unaccounted_gpu_ms).toBeLessThanOrEqual(-2.0);
  expect(over.unaccounted_warning).toBe(true);
  const neg = computeGpuBreakdown(3.2, { raw: { shadow_ms: -5, opaque_ms: Number.NaN }, source: "window" });
  expect(neg.passes_ms.shadow).toBeNull();
  expect(neg.passes_ms.opaque).toBeNull();
});

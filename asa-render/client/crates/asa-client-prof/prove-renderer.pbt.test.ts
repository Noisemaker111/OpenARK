// prove-renderer.pbt.test.ts — Stage 3G · Agent 3G.2: @anomaly/tear property
// bug-hunt on prove-renderer.ts (ZERO GPU / ZERO cargo). Every property here
// was run against the pre-fix code first; the shrunk `tpbt1_...`
// counterexamples it caught are pinned as deterministic tests below, and the
// properties stay as permanent regression coverage.

import { describe, expect, test } from "bun:test";
import { gen, property } from "@anomaly/tear/pbt";
import { propTest } from "@anomaly/tear/pbt/bun";
import {
  buildBenchReceipt,
  buildClientEnv,
  parsePassLadderSpec,
  resolveFpsCapArgs,
  type BenchTelemetryWindow,
  type ParityLintSummary,
} from "./prove-renderer";

const MAX_SEQ = 1_000_000;
const MAX_RUNGS = 64;

// ============================================================================
// 1. parsePassLadderSpec — invalid/non-increasing/huge specs fail closed
// ============================================================================

const ladderToken = gen.constantFrom(
  "0", "1", "2", "5", "20", "007", "00", "999999", "1000000", "1000001",
  "9007199254740991", "999999999999999999999", "4294967296",
  "all", "ALL", "All", "-1", "-0", "1.5", "1e3", "0x10", "+3", "abc",
  "seq=0..5", "", " ", "5 ", " 5",
);

function ladderSpecValid(spec: string): boolean {
  const trimmed = spec.trim();
  if (trimmed === "") return true; // bare flag -> default ladder
  const rawTokens = trimmed.split(",");
  if (rawTokens.some((t) => t.trim() === "")) return false;
  const tokens = rawTokens.map((t) => t.trim());
  if (tokens.length > MAX_RUNGS) return false;
  let prev = -1;
  for (let i = 0; i < tokens.length; i++) {
    const tok = tokens[i]!;
    if (tok.toLowerCase() === "all") {
      if (i !== tokens.length - 1) return false;
      continue;
    }
    if (!/^\d+$/.test(tok)) return false;
    const v = Number(tok);
    if (!Number.isSafeInteger(v) || v > MAX_SEQ || v <= prev) return false;
    prev = v;
  }
  return true;
}

describe("parsePassLadderSpec properties (Stage 3G.2)", () => {
  propTest(
    "ladder: spec parses iff oracle-valid; parsed rungs strictly increase within caps",
    { maxRuns: 250 },
    property(
      gen.record({
        tokens: gen.array(ladderToken, { minLength: 0, maxLength: 8 }),
        sep: gen.constantFrom(",", ", ", " , "),
      }),
      ({ tokens, sep }) => {
        const spec = tokens.join(sep);
        if (ladderSpecValid(spec)) {
          const rungs = parsePassLadderSpec(spec);
          expect(rungs.length, "rungs-within-cap").toBeGreaterThan(0);
          expect(rungs.length, "rungs-within-cap").toBeLessThanOrEqual(MAX_RUNGS);
          let prev = -1;
          rungs.forEach((r, i) => {
            expect(r.fps, "ladder-fps-60").toBe(60);
            if (r.maxSeq === null) {
              expect(i, "all-only-last").toBe(rungs.length - 1);
              expect(r.label, "all-label").toBe("all");
            } else {
              expect(Number.isSafeInteger(r.maxSeq), "seq-safe-int").toBe(true);
              expect(r.maxSeq, "seq-within-cap").toBeLessThanOrEqual(MAX_SEQ);
              expect(r.maxSeq, "seq-strictly-increasing").toBeGreaterThan(prev);
              expect(r.label, "seq-label").toBe(`seq=0..${r.maxSeq}`);
              expect(r.allowlist, "seq-allowlist").toBe(`seq=0..${r.maxSeq}`);
              prev = r.maxSeq;
            }
          });
        } else {
          expect(() => parsePassLadderSpec(spec), "invalid-spec-must-throw").toThrow(/--pass-ladder/);
        }
      },
    ),
  );

  propTest(
    "ladder: long increasing lists fail closed past the rung cap, never silently truncate",
    { maxRuns: 60 },
    property(gen.int({ min: 1, max: 300 }), (n) => {
      const spec = Array.from({ length: n }, (_v, i) => String(i)).join(",");
      if (n > MAX_RUNGS) {
        expect(() => parsePassLadderSpec(spec), `${n}-rungs-must-throw`).toThrow(/--pass-ladder/);
      } else {
        expect(parsePassLadderSpec(spec).length, `${n}-rungs-parse`).toBe(n);
      }
    }),
  );
});

// ============================================================================
// 2. buildBenchReceipt — bad telemetry/E010 fails closed, never fake-passes
// ============================================================================

const weirdField = gen.oneOf(
  gen.constantFrom(0, -1, -60, 2.5, 1e308, -1e308, NaN, Infinity, -Infinity, 60, 16, 4000, 0.5),
  gen.float64({ min: -100, max: 5000, allowNan: true, allowInfinity: true }),
  gen.int({ min: -2, max: 5000 }),
);
const optWeirdField = gen.option(weirdField);

interface WindowSpec {
  frames?: number;
  mean_fps?: number;
  low_1pct_fps?: number;
  p50_ms?: number;
  p95_ms?: number;
  p99_ms?: number;
  hitches_25ms?: number;
  vram_local_mb?: number;
  peak_ws_mb?: number;
  visPasses?: number;
  visDraws?: number;
  hasTel: boolean;
}

const windowSpecGen = gen.record({
  frames: optWeirdField,
  mean_fps: optWeirdField,
  low_1pct_fps: optWeirdField,
  p50_ms: optWeirdField,
  p95_ms: optWeirdField,
  p99_ms: optWeirdField,
  hitches_25ms: optWeirdField,
  vram_local_mb: optWeirdField,
  peak_ws_mb: optWeirdField,
  visPasses: optWeirdField,
  visDraws: optWeirdField,
  hasTel: gen.bool(),
});

function specToWindow(s: WindowSpec): BenchTelemetryWindow {
  const w: BenchTelemetryWindow = {};
  for (const k of ["frames", "mean_fps", "low_1pct_fps", "p50_ms", "p95_ms", "p99_ms", "hitches_25ms", "vram_local_mb", "peak_ws_mb"] as const) {
    if (s[k] !== undefined) w[k] = s[k];
  }
  if (s.hasTel) {
    w.real_shader_cutover = {};
    if (s.visPasses !== undefined) w.real_shader_cutover.vis_culled_passes = s.visPasses;
    if (s.visDraws !== undefined) w.real_shader_cutover.vis_culled_draws = s.visDraws;
  }
  return w;
}

const lintGen = gen.record({
  mode: gen.int({ min: 0, max: 2 }), // 0 none, 1 weird fields, 2 clean
  failedTiles: gen.oneOf(gen.constantFrom(0, 1, -1, 0.5, NaN, Infinity), gen.int({ min: -1, max: 3 })),
  deltaE: weirdField,
  ssim: gen.oneOf(
    gen.constantFrom(0, 0.5, 1, -1, 2, NaN, Infinity),
    gen.float64({ min: -1, max: 2, allowNan: true, allowInfinity: true }),
  ),
  errorCount: gen.option(gen.oneOf(gen.constantFrom(0, 1, -1, NaN, Infinity), gen.int({ min: -1, max: 3 }))),
});

function goodLint(): ParityLintSummary {
  return {
    auditPath: "C:/run/parity-audit.json",
    strictFailed: false,
    errorCount: 0,
    errorCodes: [],
    pixelDiff: {
      width: 1920, height: 1080, failing_tile_count: 0,
      whole_frame: {
        delta_e_mean: 0.5, delta_e_p95: 1, delta_e_max: 2, ssim: 0.99,
        luma_hist_jsd: 0, chroma_hist_jsd: 0, hf_ratio: 1, luma_mean_delta: 0, highlight_clip_delta_pct: 0,
      },
    },
  } as ParityLintSummary;
}

const isBadPositive = (v: number | undefined) => v !== undefined && !(Number.isFinite(v) && v > 0);
const isBadCount = (v: number | undefined) => v !== undefined && !(Number.isSafeInteger(v) && v >= 0);

function badPresent(windows: unknown[], cachePct: number | undefined, lintSpec: { mode: number; failedTiles: number; deltaE: number; ssim: number; errorCount?: number }): boolean {
  if (cachePct !== undefined && !(Number.isFinite(cachePct) && cachePct >= 0 && cachePct <= 100)) return true;
  for (const w of windows) {
    if (w === null || typeof w !== "object") return true;
    const win = w as WindowSpec;
    if (isBadPositive(win.frames)) return true;
    for (const k of ["mean_fps", "low_1pct_fps", "p50_ms", "p95_ms", "p99_ms", "vram_local_mb", "peak_ws_mb"] as const) {
      if (isBadPositive(win[k])) return true;
    }
    if (isBadCount(win.hitches_25ms)) return true;
    if (win.hasTel) {
      if (isBadCount(win.visPasses) || isBadCount(win.visDraws)) return true;
    }
  }
  if (lintSpec.mode === 1) {
    if (isBadCount(lintSpec.failedTiles)) return true;
    if (!(Number.isFinite(lintSpec.deltaE) && lintSpec.deltaE >= 0)) return true;
    if (!(Number.isFinite(lintSpec.ssim) && lintSpec.ssim >= 0 && lintSpec.ssim <= 1)) return true;
    if (lintSpec.errorCount !== undefined && !(Number.isFinite(lintSpec.errorCount) && lintSpec.errorCount >= 0)) return true;
  }
  return false;
}

describe("buildBenchReceipt properties (Stage 3G.2)", () => {
  propTest(
    "bench: any present-but-invalid telemetry/E010/cache value fails closed; successes never leak NaN/Inf/zero/negative",
    { maxRuns: 250 },
    property(
      gen.array(gen.oneOf(gen.constantFrom(null), windowSpecGen), { minLength: 1, maxLength: 3 }),
      gen.constantFrom<"native-baseline" | "real-shader-cutover">("native-baseline", "real-shader-cutover"),
      optWeirdField,
      lintGen,
      (specs, mode, cachePct, lintSpec) => {
        const windows = specs.map((s) => (s === null ? null : specToWindow(s))) as unknown as BenchTelemetryWindow[];
        const parityLint = lintSpec.mode === 0
          ? undefined
          : lintSpec.mode === 2
            ? goodLint()
            : ({
                ...goodLint(),
                errorCount: lintSpec.errorCount ?? 0,
                pixelDiff: {
                  width: 1920, height: 1080, failing_tile_count: lintSpec.failedTiles,
                  whole_frame: { ...goodLint().pixelDiff!.whole_frame, delta_e_mean: lintSpec.deltaE, ssim: lintSpec.ssim },
                },
              } as ParityLintSummary);
        const bad = badPresent(specs as unknown[], cachePct, lintSpec);
        let receipt: ReturnType<typeof buildBenchReceipt> | undefined;
        let threw = false;
        try {
          receipt = buildBenchReceipt({
            mode,
            windows,
            parityLint,
            ...(cachePct !== undefined ? { vkPipelineCacheHitPct: cachePct } : {}),
          });
        } catch (err) {
          threw = true;
          expect(err instanceof Error && /bench receipt/.test(err.message), "clean-bench-throw").toBe(true);
        }
        if (bad) {
          expect(threw, "bad-present-must-throw").toBe(true);
          return;
        }
        if (threw) return; // missing-field / missing-lint fail-closed is allowed
        const r = receipt!;
        for (const [k, v] of Object.entries(r.metrics)) {
          expect(Number.isFinite(v), `metric-${k}-finite`).toBe(true);
        }
        for (const k of ["fps_avg", "fps_1pct_low", "frame_ms_p50", "frame_ms_p95", "frame_ms_p99", "peak_vram_mb", "peak_ram_mb"] as const) {
          expect(r.metrics[k], `metric-${k}-positive`).toBeGreaterThan(0);
        }
        expect(Number.isSafeInteger(r.metrics.hitch_count_gt25ms) && r.metrics.hitch_count_gt25ms >= 0, "hitch-count-sane").toBe(true);
        expect(Number.isSafeInteger(r.metrics.vis_culled_passes) && r.metrics.vis_culled_passes >= 0, "vis-passes-sane").toBe(true);
        expect(Number.isSafeInteger(r.metrics.vis_culled_draws) && r.metrics.vis_culled_draws >= 0, "vis-draws-sane").toBe(true);
        expect(r.metrics.vk_pipeline_cache_hit_pct >= 0 && r.metrics.vk_pipeline_cache_hit_pct <= 100, "cache-pct-range").toBe(true);
        expect(r.e010.delta_e_mean >= 0 && Number.isFinite(r.e010.delta_e_mean), "e010-delta-sane").toBe(true);
        expect(r.e010.ssim >= 0 && r.e010.ssim <= 1, "e010-ssim-range").toBe(true);
        expect(Number.isSafeInteger(r.e010.failed_tiles) && r.e010.failed_tiles >= 0, "e010-tiles-sane").toBe(true);
        // JSON round-trip must not turn Inf/NaN into null leaks.
        const roundTripped = JSON.parse(JSON.stringify(r)) as typeof r;
        for (const v of [...Object.values(roundTripped.metrics), roundTripped.e010.delta_e_mean, roundTripped.e010.ssim, roundTripped.e010.failed_tiles]) {
          expect(v !== null && Number.isFinite(v as number), "json-no-null-leak").toBe(true);
        }
      },
    ),
  );
});

// ============================================================================
// 3. resolveFpsCapArgs + buildClientEnv — clarity cap and dirty-parent disarm
// ============================================================================

const flagsGen = gen.record({
  captureD3d12: gen.bool(),
  realShaderCutover: gen.bool(),
  nativeBaseline: gen.bool(),
  cutoverMode: gen.bool(),
  uncapped: gen.bool(),
  shadowVerify: gen.bool(),
});

describe("resolveFpsCapArgs / buildClientEnv properties (Stage 3G.2)", () => {
  propTest(
    "fps-cap: clarity modes always capped unless uncapped, any flag combo",
    { maxRuns: 200 },
    property(flagsGen, (f) => {
      const args = resolveFpsCapArgs(f);
      const clarity = f.realShaderCutover || f.nativeBaseline || f.cutoverMode;
      const want = !f.uncapped && clarity ? ["-FPS=60"] : [];
      expect(args, "fps-cap-oracle").toEqual(want);
    }),
  );

  propTest(
    "client-env: effective env (parent merged under result) never arms a foreign mode",
    { maxRuns: 200 },
    property(
      flagsGen,
      gen.record({
        cutover: gen.bool(), visCull: gen.bool(), rustRenderer: gen.bool(), rustCutover: gen.bool(),
        vkDll: gen.bool(), shadowMode: gen.bool(), captureFrame: gen.bool(), receipts: gen.bool(),
        hostPath: gen.bool(), promote: gen.bool(), allowlist: gen.bool(), shadowOut: gen.bool(),
      }),
      (f, armed) => {
        const parentEnv: Record<string, string> = {};
        if (armed.cutover) parentEnv.ASA_REAL_SHADER_CUTOVER = "1";
        if (armed.visCull) parentEnv.ASA_REAL_SHADER_VIS_CULL = "1";
        if (armed.rustRenderer) parentEnv.ASA_RUST_RENDERER = "1";
        if (armed.rustCutover) parentEnv.ASA_RUST_RENDERER_CUTOVER = "1";
        if (armed.vkDll) parentEnv.ASA_VK_PIPELINE_DLL = "C:/armed/ark_vk_pipeline.dll";
        if (armed.shadowMode) parentEnv.ASA_REAL_SHADER_SHADOW_MODE = "1";
        if (armed.captureFrame) parentEnv.ASA_CAPTURE_D3D12_FRAME = "1";
        if (armed.receipts) parentEnv.ASA_REAL_SHADER_RECEIPTS_OUT = "C:/armed/pass_receipts.json";
        if (armed.hostPath) parentEnv.ASA_RENDERER_HOST_PATH = "C:/armed/ark_renderer_host.dll";
        if (armed.promote) parentEnv.ASA_REAL_SHADER_PROMOTE_SHARED_HEAPS = "1";
        if (armed.allowlist) parentEnv.ASA_REAL_SHADER_PASS_ALLOWLIST = "seq=0..5";
        if (armed.shadowOut) parentEnv.ASA_REAL_SHADER_SHADOW_OUT = "C:/armed/passes";
        const env = buildClientEnv({
          outputDir: "C:/runs/out",
          hostDll: "C:/host/ark_renderer_host.dll",
          sidecarPath: "C:/runs/out/override.env",
          telemetryPath: "C:/runs/out/telemetry.jsonl",
          parityAuditPath: "C:/runs/out/parity.json",
          cli: {
            cutoverMode: f.cutoverMode,
            captureD3d12: f.captureD3d12,
            realShaderCutover: f.realShaderCutover,
            nativeBaseline: f.nativeBaseline,
            shadowVerify: f.shadowVerify,
            passFilter: undefined,
            rtReadback: false,
            captureFrameIndex: undefined,
          },
          parentEnv,
        });
        // spawnHidden merges {...process.env, ...env}: model the same merge.
        const eff: Record<string, string | undefined> = { ...parentEnv, ...env };
        const is1 = (k: string) => eff[k] === "1";
        const pathArmed = (k: string) => typeof eff[k] === "string" && eff[k]!.length > 0;
        if (f.nativeBaseline) {
          expect(eff.ASA_REAL_SHADER_CUTOVER, "native-cutover-off").toBe("0");
          expect(eff.ASA_REAL_SHADER_VIS_CULL, "native-vis-off").toBe("0");
          expect(is1("ASA_RUST_RENDERER"), "native-rust-off").toBe(false);
          expect(is1("ASA_RUST_RENDERER_CUTOVER"), "native-rust-cutover-off").toBe(false);
          expect(is1("ASA_REAL_SHADER_SHADOW_MODE"), "native-shadow-off").toBe(false);
          expect(is1("ASA_CAPTURE_D3D12_FRAME"), "native-capture-off").toBe(false);
          expect(is1("ASA_REAL_SHADER_PROMOTE_SHARED_HEAPS"), "native-promote-off").toBe(false);
          expect(pathArmed("ASA_VK_PIPELINE_DLL"), "native-vk-dll-clear").toBe(false);
          expect(pathArmed("ASA_REAL_SHADER_RECEIPTS_OUT"), "native-receipts-clear").toBe(false);
          expect(pathArmed("ASA_RENDERER_HOST_PATH"), "native-host-clear").toBe(false);
          expect(pathArmed("ASA_REAL_SHADER_PASS_ALLOWLIST"), "native-allowlist-clear").toBe(false);
          expect(pathArmed("ASA_REAL_SHADER_SHADOW_OUT"), "native-shadow-out-clear").toBe(false);
        } else if (f.realShaderCutover) {
          expect(eff.ASA_REAL_SHADER_CUTOVER, "real-cutover-on").toBe("1");
          expect(is1("ASA_RUST_RENDERER_CUTOVER"), "real-rust-cutover-off").toBe(false);
          expect(is1("ASA_CAPTURE_D3D12_FRAME"), "real-capture-off").toBe(false);
        } else if (f.captureD3d12) {
          expect(is1("ASA_REAL_SHADER_CUTOVER"), "capture-cutover-off").toBe(false);
          expect(is1("ASA_REAL_SHADER_VIS_CULL"), "capture-vis-off").toBe(false);
          expect(is1("ASA_RUST_RENDERER_CUTOVER"), "capture-rust-cutover-off").toBe(false);
          expect(is1("ASA_REAL_SHADER_SHADOW_MODE"), "capture-shadow-off").toBe(false);
        } else {
          expect(is1("ASA_REAL_SHADER_CUTOVER"), "legacy-real-cutover-off").toBe(false);
          expect(is1("ASA_REAL_SHADER_VIS_CULL"), "legacy-vis-off").toBe(false);
          expect(is1("ASA_CAPTURE_D3D12_FRAME"), "legacy-capture-off").toBe(false);
        }
      },
    ),
  );
});

// ============================================================================
// Pinned counterexamples (shrunk tpbt1_ tokens from the pre-fix hunt)
//   ladder seq-cap:   tpbt1_VFBCVAEAyzjyG9eJdtEEAQIACRwAAAIAAAMABgAABAQABAEAAwIAAgMBAQMDAZRo9sw
//   ladder rung-cap:  tpbt1_VFBCVAEAFBH8LK7MESEBQKwCAAEAAAGclTXP
//   bench validity:   tpbt1_VFBCVAEAEe9s0GGq6k8QAAEAAAIAAAEAAAIAAAIAAQIAAAMAAA0AAAMAAAIAAAYAAAMAAA0AAAIAAAcAAAIAFAAABAEABAIAAwMBAgMCAQAEAQMEAQAFAwMFAwMGAgMHAQAICAQICAMJAgMKAQMLAgMMAQMNAgMOAQMPAbo_YLY
//   fps-cap combo:    tpbt1_VFBCVAEAsTITH0V4YcIGAQIAAAIAAAIAAQIAAAIAAAIAAgAABgQABvrRwGs
//   client-env merge: tpbt1_VFBCVAEApYSmZECfSo8SAAIAAAIAAAIAAAIAAAIAAAIAAAIAAQIAAAIAAAIAAAIAAAIAAAIAAAIAAAIAAAIAAAIABAAABgQABgAGDAQGDJoimBI
// ============================================================================

const goodWindow: BenchTelemetryWindow = {
  frames: 100, mean_fps: 60, low_1pct_fps: 50, p50_ms: 16, p95_ms: 20, p99_ms: 25,
  hitches_25ms: 2, vram_local_mb: 4000, peak_ws_mb: 6000,
};

describe("pinned prove-renderer counterexamples (Stage 3G.2)", () => {
  test("pinned: absurd ladder seq (2^53-1) fails closed instead of minting a fake rung", () => {
    expect(() => parsePassLadderSpec("9007199254740991")).toThrow(/--pass-ladder/);
    expect(() => parsePassLadderSpec("1000001")).toThrow(/--pass-ladder/);
  });

  test("pinned: 65-rung ladder fails closed instead of minting unbounded rungs", () => {
    const spec = Array.from({ length: 65 }, (_v, i) => String(i)).join(",");
    expect(() => parsePassLadderSpec(spec)).toThrow(/--pass-ladder/);
  });

  test("pinned: one NaN/Inf telemetry window poisons the receipt instead of being silently skipped", () => {
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [goodWindow, { ...goodWindow, mean_fps: NaN }] })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [goodWindow, { ...goodWindow, hitches_25ms: Infinity }] })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({
      mode: "native-baseline",
      windows: [
        { ...goodWindow, real_shader_cutover: { vis_culled_passes: NaN, vis_culled_draws: 1 } },
        { ...goodWindow, real_shader_cutover: { vis_culled_passes: 1, vis_culled_draws: 1 } },
      ],
    })).toThrow(/bench receipt/);
  });

  test("pinned: zero/negative FPS, frametime, VRAM, RAM, hitches fail closed", () => {
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [{ ...goodWindow, mean_fps: 0 }] })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [{ ...goodWindow, mean_fps: -60 }] })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [{ ...goodWindow, vram_local_mb: 0 }] })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [{ ...goodWindow, peak_ws_mb: -1 }] })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [{ ...goodWindow, hitches_25ms: -3 }] })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [{ ...goodWindow, p99_ms: 0 }] })).toThrow(/bench receipt/);
  });

  test("pinned: invalid frames weighting (NaN/0/negative) and overflow-weighted means fail closed", () => {
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [{ ...goodWindow, frames: NaN }] })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [{ ...goodWindow, frames: 0 }] })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [{ ...goodWindow, frames: -5 }] })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [{ ...goodWindow, frames: 1e308, mean_fps: 1e308 }] })).toThrow(/bench receipt/);
  });

  test("pinned: out-of-range cache pct and negative vis-cull counters fail closed", () => {
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [goodWindow], vkPipelineCacheHitPct: 150 })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [goodWindow], vkPipelineCacheHitPct: -5 })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({
      mode: "native-baseline",
      windows: [{ ...goodWindow, real_shader_cutover: { vis_culled_passes: -2, vis_culled_draws: 0 } }],
    })).toThrow(/bench receipt/);
  });

  test("pinned: E010 failed_tiles NaN/negative/fractional and delta<0/ssim>1 fail closed (no NaN receipt)", () => {
    const lintWith = (patch: Partial<NonNullable<ParityLintSummary["pixelDiff"]>>, wholePatch: Record<string, number>): ParityLintSummary => ({
      ...goodLint(),
      pixelDiff: {
        width: 1920, height: 1080, failing_tile_count: 0,
        ...patch,
        whole_frame: { ...goodLint().pixelDiff!.whole_frame, ...wholePatch },
      } as ParityLintSummary["pixelDiff"],
    });
    expect(() => buildBenchReceipt({ mode: "real-shader-cutover", windows: [goodWindow], parityLint: lintWith({ failing_tile_count: NaN }, {}) })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "real-shader-cutover", windows: [goodWindow], parityLint: lintWith({ failing_tile_count: -3 }, {}) })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "real-shader-cutover", windows: [goodWindow], parityLint: lintWith({ failing_tile_count: 0.5 }, {}) })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "real-shader-cutover", windows: [goodWindow], parityLint: lintWith({}, { delta_e_mean: -1, ssim: 5 }) })).toThrow(/bench receipt/);
    expect(() => buildBenchReceipt({ mode: "real-shader-cutover", windows: [goodWindow], parityLint: { ...goodLint(), errorCount: NaN } })).toThrow(/bench receipt/);
  });

  test("pinned: null telemetry window fails closed with a bench-receipt Failure, not a TypeError", () => {
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [null] as unknown as BenchTelemetryWindow[] })).toThrow(/bench receipt/);
  });

  test("pinned: capture+clarity flag combo still gets the -FPS=60 clarity cap", () => {
    expect(resolveFpsCapArgs({ captureD3d12: true, realShaderCutover: true, nativeBaseline: false, cutoverMode: false, uncapped: false })).toEqual(["-FPS=60"]);
    expect(resolveFpsCapArgs({ captureD3d12: true, realShaderCutover: false, nativeBaseline: true, cutoverMode: false, uncapped: false })).toEqual(["-FPS=60"]);
  });

  test("pinned: dirty parent env cannot arm the legacy renderer/pipeline inside a native baseline", () => {
    const parentEnv = {
      ASA_RUST_RENDERER: "1", ASA_RUST_RENDERER_CUTOVER: "1", ASA_VK_PIPELINE_DLL: "C:/armed.dll",
      ASA_REAL_SHADER_SHADOW_MODE: "1", ASA_CAPTURE_D3D12_FRAME: "1",
    };
    const env = buildClientEnv({
      outputDir: "C:/out", hostDll: "C:/h.dll", sidecarPath: "C:/s", telemetryPath: "C:/t", parityAuditPath: "C:/p",
      cli: { cutoverMode: false, captureD3d12: false, nativeBaseline: true, rtReadback: false },
      parentEnv,
    });
    const eff = { ...parentEnv, ...env };
    expect(eff.ASA_RUST_RENDERER).not.toBe("1");
    expect(eff.ASA_RUST_RENDERER_CUTOVER).not.toBe("1");
    expect(eff.ASA_VK_PIPELINE_DLL).toBeFalsy();
    expect(eff.ASA_REAL_SHADER_SHADOW_MODE).not.toBe("1");
    expect(eff.ASA_CAPTURE_D3D12_FRAME).not.toBe("1");
    expect(eff.ASA_REAL_SHADER_CUTOVER).toBe("0");
    expect(eff.ASA_REAL_SHADER_VIS_CULL).toBe("0");
  });

  test("pinned: dirty parent env cannot arm real-shader cutover inside a D3D12 capture", () => {
    const parentEnv = { ASA_REAL_SHADER_CUTOVER: "1", ASA_REAL_SHADER_VIS_CULL: "1", ASA_RUST_RENDERER_CUTOVER: "1" };
    const env = buildClientEnv({
      outputDir: "C:/out", hostDll: "C:/h.dll", sidecarPath: "C:/s", telemetryPath: "C:/t", parityAuditPath: "C:/p",
      cli: { cutoverMode: false, captureD3d12: true, rtReadback: false },
      parentEnv,
    });
    const eff = { ...parentEnv, ...env };
    expect(eff.ASA_REAL_SHADER_CUTOVER).not.toBe("1");
    expect(eff.ASA_REAL_SHADER_VIS_CULL).not.toBe("1");
    expect(eff.ASA_RUST_RENDERER_CUTOVER).not.toBe("1");
  });
});

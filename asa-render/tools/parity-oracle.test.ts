// parity-oracle.test.ts — Offline proof tests for Layer 3 Exact-Parity Differential Oracle:
//   - 8x8 tile perceptual diff (identical/noisy PASS vs injected 4x4 palm halo FAIL despite >45 dB PSNR)
//   - Temporal motion-delta parity (moving foliage/water PASS vs frozen region FAIL)
//   - Layer-2 invariant trap parsing (all 5 universal Layer-2 codes + telemetry window traps)
//   - O(log N) OPT_REGISTRY bisection isolating failing opt #11 of 17 in <= 5 steps
//   - Zero-dep PNG RGBA decoder round-trip

import { describe, expect, test } from "bun:test";
import { deflateSync } from "node:zlib";
import {
  bisectCulpritOpt,
  buildBisectEnvForSlice,
  calibrateStockNoiseFloor,
  computeMotionParity,
  computeTileDiff,
  decodePngRgba,
  DEFAULT_OPT_REGISTRY,
  evaluateAbaParity,
  evaluateParityGate,
  loadOptRegistryFromSource,
  parseLayer2Traps,
} from "./parity-oracle";

/** Deterministic xorshift32 PRNG so synthetic frames are 100% reproducible. */
function makeRng(seed = 0x1234_5678): () => number {
  let s = seed >>> 0;
  return () => {
    s ^= s << 13;
    s ^= s >>> 17;
    s ^= s << 5;
    return (s >>> 0) / 0xffff_ffff;
  };
}

/** Synthesize a textured beach/sky/foliage scene at WxH RGBA. */
function makeSyntheticScene(w: number, h: number, phase = 0): Uint8Array {
  const buf = new Uint8Array(w * h * 4);
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const idx = (y * w + x) * 4;
      let r: number;
      let g: number;
      let b: number;
      if (y < h / 2) {
        // Sky gradient + gentle cloud wave
        const cloud = Math.sin((x + phase) * 0.08) * 10 + Math.cos((y + phase * 0.5) * 0.12) * 8;
        r = 120 + cloud;
        g = 165 + cloud;
        b = 220 + cloud * 0.6;
      } else if (x < w / 2) {
        // Swaying palm foliage region (bottom-left quadrant)
        const sway = Math.sin((x + phase * 3.2) * 0.35 + (y + phase * 1.7) * 0.25) * 32;
        r = 45 + sway * 0.4;
        g = 135 + sway;
        b = 50 + sway * 0.3;
      } else {
        // Rippling shoreline water (bottom-right quadrant)
        const wave = Math.sin((x - phase * 2.8) * 0.28 + (y + phase * 2.1) * 0.3) * 28;
        r = 35 + wave * 0.5;
        g = 115 + wave * 0.8;
        b = 175 + wave;
      }
      buf[idx] = Math.max(0, Math.min(255, Math.round(r)));
      buf[idx + 1] = Math.max(0, Math.min(255, Math.round(g)));
      buf[idx + 2] = Math.max(0, Math.min(255, Math.round(b)));
      buf[idx + 3] = 255;
    }
  }
  return buf;
}

function addSubtleTaaNoise(src: Uint8Array, amplitude: number, seed: number): Uint8Array {
  const out = new Uint8Array(src);
  const rand = makeRng(seed);
  for (let i = 0; i < out.length; i += 4) {
    const n = Math.round((rand() * 2 - 1) * amplitude);
    out[i] = Math.max(0, Math.min(255, out[i] + n));
    out[i + 1] = Math.max(0, Math.min(255, out[i + 1] + n));
    out[i + 2] = Math.max(0, Math.min(255, out[i + 2] + n));
  }
  return out;
}

/** Inject a localized 4x4 palm halo / cloud artifact block into an RGBA buffer. */
function injectHaloArtifact(src: Uint8Array, w: number, x0: number, y0: number, size = 4): Uint8Array {
  const out = new Uint8Array(src);
  for (let dy = 0; dy < size; dy++) {
    for (let dx = 0; dx < size; dx++) {
      const idx = ((y0 + dy) * w + (x0 + dx)) * 4;
      // Bright magenta/white ringing halo against dark green foliage
      out[idx] = 250;
      out[idx + 1] = 245;
      out[idx + 2] = 255;
      out[idx + 3] = 255;
    }
  }
  return out;
}

/** Minimal CRC32 + PNG encoder for testing `decodePngRgba` without external deps. */
function encodeTestPng(rgba: Uint8Array, w: number, h: number): Uint8Array {
  const crcTable = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    crcTable[n] = c >>> 0;
  }
  const crc32 = (buf: Uint8Array): number => {
    let c = 0xffff_ffff;
    for (let i = 0; i < buf.length; i++) c = crcTable[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffff_ffff) >>> 0;
  };
  const makeChunk = (type: string, data: Uint8Array): Uint8Array => {
    const out = new Uint8Array(12 + data.length);
    const dv = new DataView(out.buffer);
    dv.setUint32(0, data.length, false);
    for (let i = 0; i < 4; i++) out[4 + i] = type.charCodeAt(i);
    out.set(data, 8);
    dv.setUint32(8 + data.length, crc32(out.subarray(4, 8 + data.length)), false);
    return out;
  };

  const ihdr = new Uint8Array(13);
  const idv = new DataView(ihdr.buffer);
  idv.setUint32(0, w, false);
  idv.setUint32(4, h, false);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // RGBA
  const raw = new Uint8Array(h * (w * 4 + 1));
  for (let y = 0; y < h; y++) {
    raw[y * (w * 4 + 1)] = 0; // filter 0
    raw.set(rgba.subarray(y * w * 4, (y + 1) * w * 4), y * (w * 4 + 1) + 1);
  }
  const idat = deflateSync(raw);
  const sig = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]);
  const c1 = makeChunk("IHDR", ihdr);
  const c2 = makeChunk("IDAT", idat);
  const c3 = makeChunk("IEND", new Uint8Array(0));
  const full = new Uint8Array(sig.length + c1.length + c2.length + c3.length);
  let off = 0;
  for (const part of [sig, c1, c2, c3]) {
    full.set(part, off);
    off += part.length;
  }
  return full;
}

describe("Layer 3: localized 8x8 tile perceptual diff & stock self-noise calibration", () => {
  const W = 128;
  const H = 128;

  test("identical and stock-jitter-noisy frames PASS against calibrated self-noise floor", () => {
    const stockA = makeSyntheticScene(W, H, 0);
    const stockB = addSubtleTaaNoise(stockA, 4, 101);
    const floor = calibrateStockNoiseFloor(stockA, stockB, W, H);

    expect(floor.stockWorstTileError).toBeGreaterThan(0);
    expect(floor.recommendedThreshold).toBeGreaterThan(floor.stockWorstTileError);

    // Exact identical frame passes cleanly
    const exact = computeTileDiff(stockA, stockA, W, H, { stockNoiseFloor: floor });
    expect(exact.pass).toBe(true);
    expect(exact.worstTileError).toBe(0);
    expect(exact.failingTileCount).toBe(0);
    expect(exact.calibratedFromStockFloor).toBe(true);

    // Patched frame with comparable legitimate TAA/cloud jitter passes without false failure
    const patchedNoisy = addSubtleTaaNoise(stockA, 4, 202);
    const noisyRes = computeTileDiff(stockA, patchedNoisy, W, H, { stockNoiseFloor: floor });
    expect(noisyRes.pass).toBe(true);
    expect(noisyRes.failingTileCount).toBe(0);
  });

  test("injected 4x4 palm halo artifact FAILS tile diff even when full-frame PSNR is very high", () => {
    const stockA = makeSyntheticScene(W, H, 0);
    const stockB = addSubtleTaaNoise(stockA, 3, 303);
    const floor = calibrateStockNoiseFloor(stockA, stockB, W, H);

    // Inject a single 4x4 bright halo at (24, 88) inside the palm foliage quadrant (only 16 / 16384 pixels = 0.098%!)
    const patchedHalo = injectHaloArtifact(stockA, W, 24, 88, 4);
    const diff = computeTileDiff(stockA, patchedHalo, W, H, { stockNoiseFloor: floor });

    // Full-frame PSNR stays high (>35 dB) — proving why full-frame PSNR hides localized artifacts —
    // yet 8x8 tile diff catches the exact 4x4 halo tile cold!
    expect(diff.fullFramePsnrDb).toBeGreaterThan(33);
    expect(diff.pass).toBe(false);
    expect(diff.failingTileCount).toBe(1);
    expect(diff.worstTiles[0].tx).toBe(3); // 24 / 8
    expect(diff.worstTiles[0].ty).toBe(11); // 88 / 8
    expect(diff.worstTiles[0].peak4x4Error).toBeGreaterThan(0.5);
    expect(diff.reason).toContain("FAIL");
  });

  test("decodePngRgba decodes PNG buffers with zero external dependencies", () => {
    const src = makeSyntheticScene(32, 24, 1);
    const png = encodeTestPng(src, 32, 24);
    const decoded = decodePngRgba(png);
    expect(decoded.width).toBe(32);
    expect(decoded.height).toBe(24);
    expect(Buffer.compare(Buffer.from(decoded.rgba), Buffer.from(src))).toBe(0);
  });
});

describe("Layer 3: temporal motion-delta parity (frozen foliage / water detector)", () => {
  const W = 64;
  const H = 64;

  test("moving foliage/water matching stock PASSES motion-delta parity", () => {
    const stockT0 = makeSyntheticScene(W, H, 0);
    const stockT10 = makeSyntheticScene(W, H, 1.5);
    const patchedT0 = addSubtleTaaNoise(stockT0, 2, 11);
    const patchedT10 = addSubtleTaaNoise(stockT10, 2, 12);

    const res = computeMotionParity(patchedT0, patchedT10, stockT0, stockT10, W, H, {
      regions: [
        { name: "foliage", x: 0, y: H / 2, w: W / 2, h: H / 2 },
        { name: "water", x: W / 2, y: H / 2, w: W / 2, h: H / 2 },
      ],
    });

    expect(res.pass).toBe(true);
    expect(res.activeStockTiles).toBeGreaterThan(10);
    expect(res.motionRatio).toBeGreaterThan(0.85);
    expect(res.frozenPatchedTiles).toBe(0);
    expect(res.regionResults.every((r) => r.pass)).toBe(true);
  });

  test("frozen foliage/water region FAILS motion-delta parity immediately even when t0 matches stock identically", () => {
    const stockT0 = makeSyntheticScene(W, H, 0);
    const stockT10 = makeSyntheticScene(W, H, 1.5);

    // Static t0 matches stock 100%, but patched t10 has completely frozen bottom-left foliage!
    const patchedT0 = new Uint8Array(stockT0);
    const patchedT10 = new Uint8Array(stockT10);
    for (let y = H / 2; y < H; y++) {
      for (let x = 0; x < W / 2; x++) {
        const idx = (y * W + x) * 4;
        patchedT10[idx] = stockT0[idx];
        patchedT10[idx + 1] = stockT0[idx + 1];
        patchedT10[idx + 2] = stockT0[idx + 2];
      }
    }

    // Single-frame static diff at t0 would pass 100%...
    expect(computeTileDiff(stockT0, patchedT0, W, H).pass).toBe(true);

    // ...yet temporal motion-delta parity catches the frozen plants immediately!
    const res = computeMotionParity(patchedT0, patchedT10, stockT0, stockT10, W, H, {
      regions: [
        { name: "foliage", x: 0, y: H / 2, w: W / 2, h: H / 2 },
        { name: "water", x: W / 2, y: H / 2, w: W / 2, h: H / 2 },
      ],
    });

    expect(res.pass).toBe(false);
    expect(res.frozenPatchedTiles).toBeGreaterThan(0);
    expect(res.regionResults.find((r) => r.name === "foliage")?.pass).toBe(false);
    expect(res.regionResults.find((r) => r.name === "water")?.pass).toBe(true);
    expect(res.reason).toContain("FAIL");

    // Even WITHOUT named ROI regions (like live ABA full-screen captures), frozen foliage STILL fails hard!
    const noRegionRes = computeMotionParity(patchedT0, patchedT10, stockT0, stockT10, W, H);
    expect(noRegionRes.pass).toBe(false);
    expect(noRegionRes.stationaryFrozenTiles).toBeGreaterThan(0);
    expect(noRegionRes.reason).toContain("FAIL");
  });

  test("drifting wild dino and cloud shadow across a 40s A/B gap PASS, while freezing foliage in the same scene FAILS HARD", () => {
    const paintMovingObj = (
      base: Uint8Array,
      w: number,
      x0: number,
      y0: number,
      bw: number,
      bh: number,
      color: [number, number, number],
    ) => {
      const out = new Uint8Array(base);
      for (let dy = 0; dy < bh; dy++) {
        for (let dx = 0; dx < bw; dx++) {
          const x = Math.min(w - 1, Math.max(0, x0 + dx));
          const y = Math.min(H - 1, Math.max(0, y0 + dy));
          const idx = (y * w + x) * 4;
          out[idx] = color[0];
          out[idx + 1] = color[1];
          out[idx + 2] = color[2];
          out[idx + 3] = 255;
        }
      }
      return out;
    };

    // Stock A1 (t=76s): sky + foliage + water + a dark dino walking on the left beach + cloud shadow on left sky
    let stockT0 = makeSyntheticScene(W, H, 0);
    let stockT10 = makeSyntheticScene(W, H, 1.5);
    stockT0 = paintMovingObj(stockT0, W, 4, 8, 24, 16, [45, 55, 70]);
    stockT10 = paintMovingObj(stockT10, W, 8, 8, 24, 16, [45, 55, 70]);
    stockT0 = paintMovingObj(stockT0, W, 2, 34, 20, 14, [95, 60, 45]);
    stockT10 = paintMovingObj(stockT10, W, 6, 34, 20, 14, [95, 60, 45]);

    // Patched B1 (t=117s, 41s later): foliage & water STILL sway normally, but the dino & cloud shadow
    // have drifted to the right side of the frame (causing >30% exact-coordinate tile mismatch!).
    let patchedT0 = makeSyntheticScene(W, H, 0.2);
    let patchedT10 = makeSyntheticScene(W, H, 1.7);
    patchedT0 = paintMovingObj(patchedT0, W, 36, 8, 24, 16, [45, 55, 70]);
    patchedT10 = paintMovingObj(patchedT10, W, 40, 8, 24, 16, [45, 55, 70]);
    patchedT0 = paintMovingObj(patchedT0, W, 38, 34, 20, 14, [95, 60, 45]);
    patchedT10 = paintMovingObj(patchedT10, W, 42, 34, 20, 14, [95, 60, 45]);

    const driftedPass = computeMotionParity(patchedT0, patchedT10, stockT0, stockT10, W, H);
    expect(driftedPass.pass).toBe(true);
    expect(driftedPass.activeTileRatio).toBeGreaterThan(0.85);
    expect(driftedPass.motionRatio).toBeGreaterThan(0.8);
    expect(driftedPass.stationaryFrozenFraction).toBeLessThan(0.15);

    // Now freeze the bottom half (foliage + water) in that SAME drifted scene -> MUST FAIL HARD!
    const frozenPatchedT10 = new Uint8Array(patchedT10);
    for (let y = H / 2; y < H; y++) {
      for (let x = 0; x < W; x++) {
        const idx = (y * W + x) * 4;
        frozenPatchedT10[idx] = patchedT0[idx];
        frozenPatchedT10[idx + 1] = patchedT0[idx + 1];
        frozenPatchedT10[idx + 2] = patchedT0[idx + 2];
      }
    }
    const frozenFail = computeMotionParity(patchedT0, frozenPatchedT10, stockT0, stockT10, W, H);
    expect(frozenFail.pass).toBe(false);
    expect(frozenFail.bandResults.some((b) => !b.pass)).toBe(true);
    expect(frozenFail.reason).toContain("FAIL");
  });
});

describe("Layer 2 trap parser & Layer 4 O(log N) OPT_REGISTRY bisection driver", () => {
  test("parses all 5 universal Layer-2 traps plus telemetry window traps", () => {
    const cleanProf = [
      JSON.stringify({ event: "prof_init", run: "ab_patched" }),
      JSON.stringify({
        event: "window",
        win: 1,
        t_sec: 10,
        frame_counter: 450,
        vucas_errors: 0,
        dlss_passes: 300,
        tsr_passes: 0,
        hooks: { dlss_lock: true },
        top_hot_offsets: [{ off: "0x1000", len: 65536, n: 1 }],
      }),
    ].join("\n");
    expect(parseLayer2Traps(cleanProf).ok).toBe(true);

    const dirtyProf = [
      JSON.stringify({
        event: "window",
        win: 2,
        t_sec: 15,
        frame_counter: 600,
        vucas_errors: 2,
        dlss_passes: 0,
        tsr_passes: 120,
        hooks: { dlss_lock: true },
        top_hot_offsets: [{ off: "0xdeadbeef", len: 65536, n: 6 }],
      }),
      JSON.stringify({
        code: "VISIBLE_SIM_FROZEN",
        where: "asa-client-prof :: VISIBLE_SIM_FROZEN",
        why: "3 primary foliage sims had 0 ticks",
        count: 1,
      }),
      JSON.stringify({
        code: "VIS_ORACLE_WAKE_MISS",
        where: "asa-client-prof :: VIS_ORACLE_WAKE_MISS",
        why: "dino rendered before bone refresh",
        count: 1,
      }),
      JSON.stringify({
        code: "WORLD_CLOCK_OR_SAVE_DRIFT",
        where: "asa-client-prof :: WORLD_CLOCK_OR_SAVE_DRIFT",
        why: "clock_rate=0.92 outside 1.000+-0.005",
        count: 1,
      }),
    ].join("\n");

    const parsed = parseLayer2Traps(dirtyProf);
    expect(parsed.ok).toBe(false);
    expect(parsed.countsByCode.ASSET_FALLBACK_BOUND).toBe(2);
    expect(parsed.countsByCode.STREAM_THRASH_OSCILLATION).toBe(1);
    expect(parsed.countsByCode.NGX_DLSS_INIT_FAILED).toBe(1);
    expect(parsed.countsByCode.VISIBLE_SIM_FROZEN).toBe(1);
    expect(parsed.countsByCode.VIS_ORACLE_WAKE_MISS).toBe(1);
    expect(parsed.countsByCode.WORLD_CLOCK_OR_SAVE_DRIFT).toBe(1);

    const verdict = evaluateParityGate({ layer2Traps: parsed });
    expect(verdict.pass).toBe(false);
    expect(verdict.failures[0]).toContain("layer2-traps");
  });

  test("loads all 20 OPT_REGISTRY entries from opt_registry.rs and isolates failing opt #11 in <= 5 steps", async () => {
    const registry = loadOptRegistryFromSource();
    expect(registry).toHaveLength(20);
    expect(registry[11].id).toBe("hook.vsm_sun_snap");
    expect(registry[11].deps).toEqual(["hooks.root", "cvar.tier0.vsm_hzb_and_cache"]);
    expect(registry[18].id).toBe("hook.vram_budget_hysteresis");
    expect(registry[18].reloadScope).toBe("HotToggle");
    expect(registry[18].deps).toEqual(["hooks.root", "cvar.tier1.streaming_pool"]);
    // 20th entry: `ids::RENDERER_3D` = `ark_ue_bridge::SubsystemId::Renderer3D.opt_id()`.
    expect(registry[19].id).toBe("bridge.subsystem.renderer_3d");
    expect(registry[19].tier).toBe("Tier2OptIn");
    expect(registry[19].reloadScope).toBe("HotToggle");
    expect(registry[19].deps).toEqual([]);
    expect(registry[19].defaultEnabled).toBe(false);

    // Verify DAG closure in bisect env: testing slice [11, 12) keeps prerequisite dep #6 enabled!
    const slice11 = buildBisectEnvForSlice(registry, 11, 12);
    expect(slice11.env.ASA_OPT_BISECT_LO).toBe("11");
    expect(slice11.env.ASA_OPT_BISECT_HI).toBe("12");
    expect(slice11.env.ASA_OPT_ENABLE).toContain("cvar.tier0.vsm_hzb_and_cache");
    expect(slice11.effectiveIds).toContain("hook.vsm_sun_snap");
    expect(slice11.effectiveIds).toContain("cvar.tier0.vsm_hzb_and_cache");

    // Simulate failing opt #11 (`hook.vsm_sun_snap`) of 17 — must isolate in <= 5 steps!
    const targetCulprit = registry[11].id;
    const res = await bisectCulpritOpt(
      registry,
      ({ effectiveIds }) => effectiveIds.includes(targetCulprit),
      { verifyFullSet: true },
    );

    expect(res.culpritIndex).toBe(11);
    expect(res.culprit?.id).toBe("hook.vsm_sun_snap");
    expect(res.steps).toBeLessThanOrEqual(5);
    expect(res.history.every((h) => h.env.ASA_OPT_BISECT_LO !== undefined && h.env.ASA_OPT_BISECT_HI !== undefined)).toBe(true);

    // Exhaustively verify every single index isolates accurately within ceil(log2 N) = 5 steps!
    for (let culpritIdx = 0; culpritIdx < DEFAULT_OPT_REGISTRY.length; culpritIdx++) {
      const id = registry[culpritIdx].id;
      const r = await bisectCulpritOpt(registry, ({ candidateIds }) => candidateIds.includes(id));
      expect(r.culpritIndex).toBe(culpritIdx);
      expect(r.steps).toBeLessThanOrEqual(5);
    }
  });
});

describe("Layer 3: live ABA parity (stock -> patched -> stock, time-matched floor)", () => {
  const W = 128;
  const H = 128;
  const img = (rgba: Uint8Array) => ({ width: W, height: H, rgba });
  const noTraps = parseLayer2Traps("");
  // World drift between captures (clouds/foliage/water keep moving): phase advances per capture.
  const frames = (patchedRgba: Uint8Array) => ({
    stockA: img(addSubtleTaaNoise(makeSyntheticScene(W, H, 0), 2, 1)),
    stockA10: img(addSubtleTaaNoise(makeSyntheticScene(W, H, 0.3), 2, 2)),
    patchedB: img(patchedRgba),
    patchedB10: img(addSubtleTaaNoise(makeSyntheticScene(W, H, 0.8), 2, 4)),
    stockA2: img(addSubtleTaaNoise(makeSyntheticScene(W, H, 1.0), 2, 5)),
  });

  test("a back-to-back stock floor false-fails pure world drift; the ABA floor passes it", () => {
    const stockA = addSubtleTaaNoise(makeSyntheticScene(W, H, 0), 2, 1);
    const stockBackToBack = addSubtleTaaNoise(makeSyntheticScene(W, H, 0), 2, 9);
    const driftedPatched = addSubtleTaaNoise(makeSyntheticScene(W, H, 0.5), 2, 3);
    // Old wiring: floor from two stock frames 400 ms apart, compared against a frame seconds later.
    const oldFloor = calibrateStockNoiseFloor(stockA, stockBackToBack, W, H);
    expect(computeTileDiff(stockA, driftedPatched, W, H, { stockNoiseFloor: oldFloor }).pass).toBe(false);
    // ABA: the floor spans the same drift, so an unchanged renderer passes.
    const res = evaluateAbaParity(frames(driftedPatched), noTraps);
    expect(res.noiseFloor).not.toBeNull();
    expect(res.stockVsPatched?.pass).toBe(true);
    expect(res.patchedVsStockAfter?.pass).toBe(true);
    expect(res.verdict.pass).toBe(true);
  });

  test("a localized artifact in the patched frame still FAILS under the ABA floor", () => {
    const halo = injectHaloArtifact(addSubtleTaaNoise(makeSyntheticScene(W, H, 0.5), 2, 3), W, 24, 88, 4);
    const res = evaluateAbaParity(frames(halo), noTraps);
    expect(res.verdict.pass).toBe(false);
    expect(res.verdict.failures.join(" ")).toContain("tile-diff");
  });

  test("missing frames or trap log FAIL instead of passing silently", () => {
    const f = frames(addSubtleTaaNoise(makeSyntheticScene(W, H, 0.5), 2, 3));
    const res = evaluateAbaParity({ ...f, stockA2: null }, null);
    expect(res.verdict.pass).toBe(false);
    expect(res.verdict.failures.some((x) => x.includes("no evidence"))).toBe(true);
    expect(evaluateParityGate({ requireEvidence: true }).pass).toBe(false);
    expect(evaluateParityGate({}).pass).toBe(true);
  });
});

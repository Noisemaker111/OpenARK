// parity-oracle.test.ts — Offline proofs for the ASE Layer-3 oracle: 8x8/4x4 halo detection under stock self-noise, frozen-motion detection, BMP/PNG decoding, Layer-2 trap parsing, and DAG-aware O(log N) bisection over the real OPT_REGISTRY.

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { deflateSync } from "node:zlib";
import {
  DEFAULT_OPT_REGISTRY_RS,
  assertTopologicalOrder,
  bisectCulpritOpt,
  buildBisectEnvForSlice,
  calibrateStockNoiseFloor,
  computeMotionParity,
  computeTileDiff,
  decodeBmpRgba,
  decodeImageRgba,
  decodePngRgba,
  evaluateAbaParity,
  evaluateParityGate,
  formatOverrideFile,
  hotToggleCandidates,
  loadOptRegistryFromSource,
  parseLayer2Traps,
  parseOptRegistrySource,
  perceptualColorError,
  type DecodedRgbaImage,
  type OptRegistryEntry,
} from "./parity-oracle";

const W = 128;
const H = 96;

/** Deterministic xorshift PRNG so every run sees the same pixels. */
function rng(seed: number): () => number {
  let s = seed >>> 0 || 1;
  return () => {
    s ^= s << 13;
    s ^= s >>> 17;
    s ^= s << 5;
    return (s >>> 0) / 0x1_0000_0000;
  };
}

/** A textured "scene": smooth gradients plus fine detail, like terrain and foliage. */
function scene(seed = 7, w = W, h = H): Uint8Array {
  const r = rng(seed);
  const buf = new Uint8Array(w * h * 4);
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const i = (y * w + x) * 4;
      const detail = r() * 24;
      buf[i] = Math.min(255, 40 + (x % 128) + detail);
      buf[i + 1] = Math.min(255, 60 + (y % 96) + detail);
      buf[i + 2] = Math.min(255, 90 + ((x * y) % 50) + detail * 0.5);
      buf[i + 3] = 255;
    }
  }
  return buf;
}

/** Stock self-noise: TAA/cloud shimmer of up to +-`amp` per channel everywhere. */
function withNoise(src: Uint8Array, seed: number, amp: number): Uint8Array {
  const r = rng(seed);
  const out = new Uint8Array(src);
  for (let i = 0; i < out.length; i += 4) {
    for (let c = 0; c < 3; c++) out[i + c] = Math.max(0, Math.min(255, out[i + c] + Math.round((r() * 2 - 1) * amp)));
  }
  return out;
}

function paintRect(
  src: Uint8Array,
  x0: number,
  y0: number,
  w: number,
  h: number,
  rgb: [number, number, number],
  frameW = W,
): Uint8Array {
  const out = new Uint8Array(src);
  for (let y = y0; y < y0 + h; y++) {
    for (let x = x0; x < x0 + w; x++) {
      const i = (y * frameW + x) * 4;
      out[i] = rgb[0];
      out[i + 1] = rgb[1];
      out[i + 2] = rgb[2];
    }
  }
  return out;
}

/** Region whose content shifts between frames like wind-blown foliage or water. */
function animateRegion(src: Uint8Array, x0: number, y0: number, w: number, h: number, phase: number): Uint8Array {
  const out = new Uint8Array(src);
  for (let y = y0; y < y0 + h; y++) {
    for (let x = x0; x < x0 + w; x++) {
      const i = (y * W + x) * 4;
      const v = 128 + Math.round(100 * Math.sin((x + y) * 0.7 + phase));
      out[i] = 20;
      out[i + 1] = v;
      out[i + 2] = 40;
    }
  }
  return out;
}

function img(rgba: Uint8Array): DecodedRgbaImage {
  return { width: W, height: H, rgba };
}

/** Encode RGBA as a 24-bit BMP exactly like UE4's `FFileHelper::CreateBitmap` (BI_RGB, bottom-up, BGR, 4-byte rows). */
export function encodeBmp24(rgba: Uint8Array, w: number, h: number, topDown = false): Uint8Array {
  const stride = Math.ceil((w * 3) / 4) * 4;
  const out = new Uint8Array(54 + stride * h);
  const v = new DataView(out.buffer);
  out[0] = 0x42;
  out[1] = 0x4d;
  v.setUint32(2, out.length, true);
  v.setUint32(10, 54, true);
  v.setUint32(14, 40, true);
  v.setInt32(18, w, true);
  v.setInt32(22, topDown ? -h : h, true);
  v.setUint16(26, 1, true);
  v.setUint16(28, 24, true);
  for (let y = 0; y < h; y++) {
    const row = 54 + (topDown ? y : h - 1 - y) * stride;
    for (let x = 0; x < w; x++) {
      const s = (y * w + x) * 4;
      out[row + x * 3] = rgba[s + 2];
      out[row + x * 3 + 1] = rgba[s + 1];
      out[row + x * 3 + 2] = rgba[s];
    }
  }
  return out;
}

function encodePng(rgba: Uint8Array, w: number, h: number, filters: number[]): Uint8Array {
  // Filters applied per row (0 none, 1 sub, 2 up); CRCs are not checked by the decoder.
  const raw = new Uint8Array(h * (w * 4 + 1));
  for (let y = 0; y < h; y++) {
    const f = filters[y % filters.length];
    raw[y * (w * 4 + 1)] = f;
    for (let x = 0; x < w * 4; x++) {
      const cur = rgba[y * w * 4 + x];
      const left = x >= 4 ? rgba[y * w * 4 + x - 4] : 0;
      const up = y > 0 ? rgba[(y - 1) * w * 4 + x] : 0;
      raw[y * (w * 4 + 1) + 1 + x] = (f === 1 ? cur - left : f === 2 ? cur - up : cur) & 0xff;
    }
  }
  const idat = deflateSync(raw);
  const chunk = (type: string, data: Uint8Array) => {
    const c = new Uint8Array(12 + data.length);
    const v = new DataView(c.buffer);
    v.setUint32(0, data.length, false);
    for (let i = 0; i < 4; i++) c[4 + i] = type.charCodeAt(i);
    c.set(data, 8);
    return c;
  };
  const ihdr = new Uint8Array(13);
  const iv = new DataView(ihdr.buffer);
  iv.setUint32(0, w, false);
  iv.setUint32(4, h, false);
  ihdr[8] = 8;
  ihdr[9] = 6;
  const parts = [new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk("IHDR", ihdr), chunk("IDAT", idat), chunk("IEND", new Uint8Array())];
  const out = new Uint8Array(parts.reduce((a, p) => a + p.length, 0));
  let o = 0;
  for (const p of parts) {
    out.set(p, o);
    o += p.length;
  }
  return out;
}

describe("image decoding (ASE HighResShot BMP + PNG)", () => {
  const src = scene(3);

  test("24-bit BMP bottom-up and top-down round-trip byte-exact, odd widths padded", () => {
    for (const topDown of [false, true]) {
      const d = decodeBmpRgba(encodeBmp24(src, W, H, topDown));
      expect(d.width).toBe(W);
      expect(d.height).toBe(H);
      expect(Buffer.from(d.rgba).equals(Buffer.from(src))).toBe(true);
    }
    const odd = scene(5).subarray(0, 5 * 3 * 4);
    const d = decodeImageRgba(encodeBmp24(odd, 5, 3));
    expect(Buffer.from(d.rgba).equals(Buffer.from(odd))).toBe(true);
  });

  test("PNG with none/sub/up filters decodes byte-exact; bad input throws", () => {
    const d = decodePngRgba(encodePng(src, W, H, [0, 1, 2]));
    expect(Buffer.from(d.rgba).equals(Buffer.from(src))).toBe(true);
    expect(decodeImageRgba(encodePng(src, W, H, [2])).width).toBe(W);
    expect(() => decodeBmpRgba(new Uint8Array(60))).toThrow("signature");
    expect(() => decodePngRgba(new Uint8Array(60))).toThrow("signature");
  });
});

describe("8x8 tile + 4x4 sub-quadrant perceptual diff", () => {
  const stockA = scene();
  const stockB = withNoise(stockA, 11, 3);

  test("perceptual error is 0 for identical colours and 1 for black vs white", () => {
    expect(perceptualColorError(10, 20, 30, 10, 20, 30)).toBe(0);
    expect(perceptualColorError(0, 0, 0, 255, 255, 255)).toBeCloseTo(1, 2);
  });

  test("stock-vs-stock self-noise passes its own calibrated threshold", () => {
    const floor = calibrateStockNoiseFloor(stockA, stockB, W, H);
    expect(floor.recommendedThreshold).toBeGreaterThan(floor.stockWorstTileError);
    const patchedHealthy = withNoise(stockA, 23, 3);
    const res = computeTileDiff(stockA, patchedHealthy, W, H, { stockNoiseFloor: floor });
    expect(res.pass).toBe(true);
    expect(res.calibratedFromStockFloor).toBe(true);
    expect(res.totalTiles).toBe((W / 8) * (H / 8));
  });

  test("a 4x4 halo fails hard even though full-frame PSNR stays above 40 dB", () => {
    const [w, h] = [640, 360];
    const a = scene(7, w, h);
    const floor = calibrateStockNoiseFloor(a, withNoise(a, 11, 2), w, h);
    // Halo sits in the bottom-right 4x4 quadrant of tile (6,5) -> pixels (52..55, 44..47).
    const halo = paintRect(withNoise(a, 23, 2), 52, 44, 4, 4, [255, 255, 240], w);
    const res = computeTileDiff(a, halo, w, h, { stockNoiseFloor: floor });
    expect(res.fullFramePsnrDb).toBeGreaterThan(40);
    expect(res.pass).toBe(false);
    expect(res.failingTileCount).toBe(1);
    expect(res.worstTiles[0].tx).toBe(6);
    expect(res.worstTiles[0].ty).toBe(5);
    // The sub-quadrant score is what catches it: the 8x8 RMS alone is diluted.
    expect(res.worstTiles[0].peak4x4Error).toBeGreaterThan(res.worstTiles[0].rmsError);
    expect(res.reason).toContain("FAIL");
  });

  test("dimension mismatches throw instead of silently passing", () => {
    expect(() => computeTileDiff(stockA, stockA.subarray(0, 100), W, H)).toThrow("length mismatch");
  });
});

describe("temporal motion-delta parity (frozen plants/water)", () => {
  const base = scene(9);
  const region = { x: 16, y: 16, w: 48, h: 32 };
  const stockT0 = animateRegion(base, region.x, region.y, region.w, region.h, 0);
  const stockT10 = animateRegion(base, region.x, region.y, region.w, region.h, 1.3);

  test("patched foliage that keeps moving passes", () => {
    const pT0 = animateRegion(base, region.x, region.y, region.w, region.h, 0.1);
    const pT10 = animateRegion(base, region.x, region.y, region.w, region.h, 1.4);
    const res = computeMotionParity(pT0, pT10, stockT0, stockT10, W, H, { regions: [{ name: "canopy", ...region }] });
    expect(res.pass).toBe(true);
    expect(res.activeStockTiles).toBeGreaterThan(0);
    expect(res.frozenPatchedTiles).toBe(0);
  });

  test("frozen patched foliage fails even though each frame matches stock T0", () => {
    const frozen = stockT0;
    const res = computeMotionParity(frozen, frozen, stockT0, stockT10, W, H, { regions: [{ name: "canopy", ...region }] });
    // Each patched still is pixel-identical to stock T0, so the static diff alone would pass.
    expect(computeTileDiff(stockT0, frozen, W, H).pass).toBe(true);
    expect(res.pass).toBe(false);
    expect(res.frozenPatchedTiles).toBe(res.activeStockTiles);
    expect(res.regionResults[0].pass).toBe(false);
    expect(res.reason).toContain("frozen");
  });

  test("runaway flicker in a gently moving region fails; a static scene passes", () => {
    // Stock water ripples slightly; patched strobes. (Flicker where stock is still is the tile diff's job.)
    const gentle10 = animateRegion(base, region.x, region.y, region.w, region.h, 0.15);
    const strobe10 = animateRegion(base, region.x, region.y, region.w, region.h, 3.1);
    const res = computeMotionParity(stockT0, strobe10, stockT0, gentle10, W, H);
    expect(res.pass).toBe(false);
    expect(res.reason).toContain("flicker");
    expect(computeMotionParity(base, base, base, base, W, H).reason).toContain("static probe");
  });
});

describe("Layer-2 trap parser (ark-render-diag.jsonl)", () => {
  // Exactly the line shape `diag::event("invariant", why, issue.json_fields())` writes.
  const invariantLine =
    '{"t_ms":61234,"tid":4321,"kind":"invariant","msg":"2 of 48 visible sims ticked 0 times","id":"RT-001","fingerprint":"0123456789abcdef","code":"VISIBLE_SIM_FROZEN","where":"ark-render :: VISIBLE_SIM_FROZEN","how":"bisect","why":"2 of 48 visible sims ticked 0 times","repro":"x","status":"open","count":1,"first_ms":61234,"last_ms":61234}';

  test("healthy diag log with unrelated events and junk lines is ok", () => {
    const res = parseLayer2Traps(['{"t_ms":1,"tid":2,"kind":"hitch","msg":"34 ms"}', "not json", "", '{"kind":"snapshot"}'].join("\r\n"));
    expect(res.ok).toBe(true);
    expect(res.linesParsed).toBe(2);
  });

  test("invariant lines and nested trap arrays are counted per code", () => {
    const nested = JSON.stringify({ t_ms: 9, traps: [{ code: "SPAWNER_STARVED", count: 3 }, { code: "NOT_A_TRAP" }] });
    const res = parseLayer2Traps(invariantLine, nested);
    expect(res.ok).toBe(false);
    expect(res.countsByCode).toEqual({ VISIBLE_SIM_FROZEN: 1, SPAWNER_STARVED: 3 });
    expect(res.traps[0].tMs).toBe(61234);
    expect(res.traps[0].why).toContain("ticked 0 times");
    const gate = evaluateParityGate({ layer2Traps: res });
    expect(gate.pass).toBe(false);
    expect(gate.failures[0]).toContain("VISIBLE_SIM_FROZENx1");
  });
});

describe("OPT_REGISTRY parsed from opt_registry.rs (single owner)", () => {
  const registry = loadOptRegistryFromSource();

  test("parses every declared descriptor with tiers, scopes and resolved deps; test-local descriptors excluded", () => {
    const declared = Number(readFileSync(DEFAULT_OPT_REGISTRY_RS, "utf8").match(/OPT_REGISTRY:\s*\[OptDescriptor;\s*(\d+)\]/)![1]);
    expect(registry.length).toBe(declared);
    expect(registry.some((e) => e.id.startsWith("vis_oracle."))).toBe(false);
    expect(registry[0].id).toBe("hooks.root");
    const byId = new Map(registry.map((e) => [e.id, e]));
    expect(byId.get("vis_oracle")?.deps).toEqual(["hooks.root", "visfix"]);
    expect(byId.get("dino_collision")?.tier).toBe("Tier2OptIn");
    expect(byId.get("loadfix.stream_file")?.reloadScope).toBe("BootOnly");
    expect(byId.get("cpufix.gc_incremental_purge")?.tier).toBe("Tier1");
    expect(registry.some((e) => ["a", "b", "c"].includes(e.id))).toBe(false);
    expect(() => assertTopologicalOrder(registry)).not.toThrow();
    expect(DEFAULT_OPT_REGISTRY_RS.replaceAll("\\", "/")).toContain("crates/ark-render/src/opt_registry.rs");
  });

  test("missing source or out-of-order deps fail loudly", () => {
    expect(() => loadOptRegistryFromSource("does/not/exist.rs")).toThrow("not found");
    expect(() => parseOptRegistrySource("fn main() {}")).toThrow("OPT_REGISTRY");
    const one = `pub static OPT_REGISTRY: [OptDescriptor; 2] = [
    OptDescriptor::new("a", OptTier::Tier0, ReloadScope::HotToggle, &["x"], &[], true),
];`;
    expect(() => parseOptRegistrySource(one)).toThrow("parsed 1 entries, opt_registry.rs declares 2");
    const bad: OptRegistryEntry[] = [
      { index: 0, id: "a", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["x"], deps: ["b"], defaultEnabled: true },
      { index: 1, id: "b", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["x"], deps: [], defaultEnabled: true },
    ];
    expect(() => assertTopologicalOrder(bad)).toThrow("later");
  });

  test("slice env closes over dependencies into the authoritative mask", () => {
    const purge = registry.findIndex((e) => e.id === "cpufix.gc_incremental_purge");
    const { env, effectiveIds } = buildBisectEnvForSlice(registry, purge, purge + 1);
    expect(effectiveIds).toEqual(["hooks.root", "cpufix", "cpufix.gc_incremental_purge"]);
    expect(env.ARK_OPT_BISECT_MASK).toBe("0x19");
    expect(env.ARK_ALL_OPTS).toBe("1");
    expect(formatOverrideFile(env)).toContain("ARK_OPT_BISECT_MASK=0x19\n");
  });
});

describe("DAG-aware O(log N) bisection", () => {
  const registry = loadOptRegistryFromSource();

  test("every HotToggle opt is isolated as the culprit within ceil(log2 N) probes", async () => {
    const candidates = hotToggleCandidates(registry);
    const candidateIndices = candidates.map((c) => c.index);
    const budget = Math.ceil(Math.log2(candidates.length));
    for (const culprit of candidates) {
      const res = await bisectCulpritOpt(registry, ({ effectiveIds }) => effectiveIds.includes(culprit.id), { candidateIndices });
      expect(res.culprit?.id).toBe(culprit.id);
      expect(res.steps).toBeLessThanOrEqual(budget);
      expect(res.maxBudget).toBe(budget);
    }
  });

  test("a culprit whose dependency sits in the other half is not misattributed to the dependency", async () => {
    // cpufix.gc_incremental_purge (#4) depends on cpufix (#3): probes that enable the dep alone must not reproduce.
    const res = await bisectCulpritOpt(registry, ({ effectiveIds }) => effectiveIds.includes("cpufix.gc_incremental_purge"));
    expect(res.culprit?.id).toBe("cpufix.gc_incremental_purge");
    for (const h of res.history) expect(h.reproduced).toBe(h.effectiveIds.includes("cpufix.gc_incremental_purge"));
  });

  test("verifyFullSet spends one extra probe and reports no culprit when nothing reproduces", async () => {
    const res = await bisectCulpritOpt(registry, () => false, { verifyFullSet: true });
    expect(res.culprit).toBeNull();
    expect(res.steps).toBe(1);
    expect(res.maxBudget).toBe(Math.ceil(Math.log2(registry.length)) + 1);
    expect((await bisectCulpritOpt([], () => true)).reason).toContain("No candidate");
  });
});

describe("time-matched ABA gate", () => {
  const a = scene(21);
  const a10 = animateRegion(a, 8, 8, 40, 24, 1.1);
  const a0 = animateRegion(a, 8, 8, 40, 24, 0);
  const a2 = withNoise(a0, 31, 2);

  test("a persistent regression cannot set its own acceptable noise level", () => {
    const b = paintRect(a0, 100, 60, 4, 4, [255, 0, 255]);
    const b10 = paintRect(a10, 100, 60, 4, 4, [255, 0, 255]);
    const res = evaluateAbaParity(
      { stockBaseline: img(a2), stockA: img(a0), stockA10: img(a10), patchedB: img(b), patchedB10: img(b10), stockA2: img(b) },
      parseLayer2Traps(""),
    );
    expect(res.patchedVsStockAfter?.pass).toBe(true);
    expect(res.stockVsPatched?.pass).toBe(false);
    expect(res.verdict.pass).toBe(false);
  });

  test("healthy patched arm between two stock arms passes", () => {
    const b = withNoise(a0, 41, 2);
    const b10 = animateRegion(withNoise(a, 41, 2), 8, 8, 40, 24, 1.2);
    const res = evaluateAbaParity(
      { stockBaseline: img(a0), stockA: img(a0), stockA10: img(a10), patchedB: img(b), patchedB10: img(b10), stockA2: img(a2) },
      parseLayer2Traps(""),
    );
    expect(res.verdict.failures).toEqual([]);
    expect(res.verdict.pass).toBe(true);
  });

  test("halo in the patched arm fails; missing frames or trap log fail instead of passing", () => {
    const b = paintRect(withNoise(a0, 41, 2), 100, 60, 4, 4, [255, 0, 255]);
    const res = evaluateAbaParity(
      { stockBaseline: img(a0), stockA: img(a0), stockA10: img(a10), patchedB: img(b), patchedB10: img(b), stockA2: img(a2) },
      parseLayer2Traps(""),
    );
    expect(res.verdict.pass).toBe(false);
    expect(res.verdict.failures.some((f) => f.startsWith("tile-diff"))).toBe(true);

    const empty = evaluateAbaParity({ stockBaseline: null, stockA: null, stockA10: null, patchedB: null, patchedB10: null, stockA2: null }, null);
    expect(empty.verdict.pass).toBe(false);
    expect(empty.verdict.failures).toContain("Missing independent stockBaseline before the patched arm");
  });
});

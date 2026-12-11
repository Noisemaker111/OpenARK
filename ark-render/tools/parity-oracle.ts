// parity-oracle.ts — ASE Layer-3 exact-parity differential oracle (zero deps): 8x8 tile + 4x4 sub-quadrant perceptual diff calibrated on stock self-noise, temporal motion-delta parity, Layer-2 trap parser, DAG-aware O(log N) OPT_REGISTRY bisector.
// Same contract as ../asa-render/tools/parity-oracle.ts, adapted to ASE: BMP screenshots (`HighResShot` -> `FFileHelper::GenerateNextBitmapFilename` `%s%05i.bmp`),
// `ark-render-diag.jsonl` `kind:"invariant"` traps from crates/ark-render/src/invariants.rs, and `ARK_*` overrides read by crates/ark-render/src/opt_registry.rs.

import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { inflateSync } from "node:zlib";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_OPT_REGISTRY_RS = path.join(REPO_ROOT, "crates", "ark-render", "src", "opt_registry.rs");
/** Sidecar file the payload re-reads on every activation (`opt_registry::OVERRIDE_FILE_NAME`). */
export const OPT_OVERRIDE_FILE_NAME = "ark_opt_override.env";

export type RgbaBuffer = Uint8Array | Uint8ClampedArray;

export interface DecodedRgbaImage {
  width: number;
  height: number;
  rgba: Uint8Array;
}

export interface TileDiffCell {
  tx: number;
  ty: number;
  x: number;
  y: number;
  w: number;
  h: number;
  error: number;
  rmsError: number;
  peak4x4Error: number;
  maxPixelError: number;
  lumaDelta: number;
  chromaDelta: number;
}

export interface StockNoiseFloor {
  width: number;
  height: number;
  tileSize: number;
  stockWorstTileError: number;
  stockP99TileError: number;
  stockP95TileError: number;
  stockMeanTileError: number;
  marginMultiplier: number;
  safetyEpsilon: number;
  minFloor: number;
  recommendedThreshold: number;
}

export interface TileDiffOptions {
  tileSize?: number;
  /** Explicit pass threshold in [0, 1]; overrides `stockNoiseFloor`. */
  threshold?: number;
  /** Stock-vs-stock calibration or a raw worst-tile noise value in [0, 1]. */
  stockNoiseFloor?: StockNoiseFloor | number;
  /** Tiles allowed above threshold (default 0). */
  maxFailingTiles?: number;
  /** Worst tiles kept for diagnostics (default 8). */
  topWorst?: number;
}

export interface TileDiffResult {
  pass: boolean;
  width: number;
  height: number;
  tileSize: number;
  tileCols: number;
  tileRows: number;
  totalTiles: number;
  worstTileError: number;
  p99TileError: number;
  p95TileError: number;
  meanTileError: number;
  fullFramePsnrDb: number;
  threshold: number;
  calibratedFromStockFloor: boolean;
  failingTileCount: number;
  worstTiles: TileDiffCell[];
  reason: string;
}

export interface MotionRegionSpec {
  name: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface MotionTileCell {
  tx: number;
  ty: number;
  x: number;
  y: number;
  stockMotion: number;
  patchedMotion: number;
  ratio: number;
}

export interface MotionRegionResult {
  name: string;
  activeStockTiles: number;
  frozenPatchedTiles: number;
  stockMeanMotion: number;
  patchedMeanMotion: number;
  ratio: number;
  pass: boolean;
}

export interface MotionParityOptions {
  tileSize?: number;
  /** Stock per-tile inter-frame motion [0, 1] above which a tile counts as moving (default 0.012). */
  activeMotionThreshold?: number;
  /** Minimum patched/stock motion ratio over moving tiles (default 0.40). */
  minGlobalMotionRatio?: number;
  /** Maximum patched/stock motion ratio, catches flicker (default 3.0). */
  maxGlobalMotionRatio?: number;
  /** Per-tile ratio below which a moving stock tile is frozen in patched (default 0.35). */
  minTileMotionRatio?: number;
  /** Maximum fraction of moving stock tiles allowed frozen (default 0.15). */
  maxFrozenTileFraction?: number;
  /** Named regions (canopy, shoreline) judged on their own. */
  regions?: MotionRegionSpec[];
  topWorst?: number;
}

export interface MotionParityResult {
  pass: boolean;
  width: number;
  height: number;
  tileSize: number;
  stockMeanMotion: number;
  patchedMeanMotion: number;
  motionRatio: number;
  activeStockTiles: number;
  frozenPatchedTiles: number;
  frozenFraction: number;
  regionResults: MotionRegionResult[];
  worstFrozenTiles: MotionTileCell[];
  reason: string;
}

/** Client traps from `invariants.rs::InvariantCode` plus the server's `SPAWNER_STARVED` (arkfix). */
export const LAYER2_TRAP_CODES = [
  "ASSET_FALLBACK_BOUND",
  "VISIBLE_SIM_FROZEN",
  "STREAM_THRASH_OSCILLATION",
  "VIS_ORACLE_WAKE_MISS",
  "WORLD_CLOCK_OR_SAVE_DRIFT",
  "SPAWNER_STARVED",
] as const;

export type Layer2TrapCode = (typeof LAYER2_TRAP_CODES)[number];

export interface Layer2TrapRecord {
  code: Layer2TrapCode;
  where: string;
  why: string;
  count: number;
  tMs?: number;
  lineNumber: number;
}

export interface Layer2TrapParseResult {
  ok: boolean;
  traps: Layer2TrapRecord[];
  countsByCode: Record<string, number>;
  linesParsed: number;
  invariantLinesParsed: number;
}

export type OptTier = "Tier0" | "Tier1" | "Tier2OptIn";
export type ReloadScope = "HotToggle" | "BootOnly";

export interface OptRegistryEntry {
  index: number;
  id: string;
  tier: OptTier;
  reloadScope: ReloadScope;
  subsystems: string[];
  deps: string[];
  defaultEnabled: boolean;
}

export interface BisectEnvOverride {
  ARK_ALL_OPTS: string;
  ARK_OPT_BISECT_LO: string;
  ARK_OPT_BISECT_HI: string;
  ARK_OPT_BISECT_MASK: string;
}

export interface BisectStepTrace {
  step: number;
  lo: number;
  hi: number;
  candidateIds: string[];
  effectiveIds: string[];
  env: BisectEnvOverride;
  reproduced: boolean;
}

export interface BisectResult {
  culprit: OptRegistryEntry | null;
  culpritIndex: number | null;
  steps: number;
  maxBudget: number;
  history: BisectStepTrace[];
  reason: string;
}

export interface ParityGateVerdict {
  pass: boolean;
  tileDiff: TileDiffResult | null;
  motionParity: MotionParityResult | null;
  layer2Traps: Layer2TrapParseResult | null;
  failures: string[];
}

// ============================================================================
// 0. Zero-dep image decoding (ASE BMP screenshots, PNG for anything else)
// ============================================================================

function paethPredictor(a: number, b: number, c: number): number {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  if (pa <= pb && pa <= pc) return a;
  if (pb <= pc) return b;
  return c;
}

/** Decode an 8-bit non-interlaced RGB/RGBA PNG into RGBA. */
export function decodePngRgba(png: Uint8Array): DecodedRgbaImage {
  const sig = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
  if (png.length < 33 || sig.some((b, i) => png[i] !== b)) throw new Error("Invalid PNG signature");
  const view = new DataView(png.buffer, png.byteOffset, png.byteLength);
  let width = 0;
  let height = 0;
  let bitDepth = 0;
  let colorType = 0;
  let interlace = 0;
  const idat: Uint8Array[] = [];
  let off = 8;
  while (off + 12 <= png.length) {
    const len = view.getUint32(off, false);
    const type = String.fromCharCode(png[off + 4], png[off + 5], png[off + 6], png[off + 7]);
    const start = off + 8;
    const end = start + len;
    if (end + 4 > png.length) throw new Error(`Truncated PNG chunk '${type}'`);
    if (type === "IHDR") {
      width = view.getUint32(start, false);
      height = view.getUint32(start + 4, false);
      bitDepth = png[start + 8];
      colorType = png[start + 9];
      interlace = png[start + 12];
    } else if (type === "IDAT") idat.push(png.subarray(start, end));
    else if (type === "IEND") break;
    off = end + 4;
  }
  if (width <= 0 || height <= 0) throw new Error("PNG missing valid IHDR");
  if (bitDepth !== 8) throw new Error(`Unsupported PNG bitDepth=${bitDepth} (expected 8)`);
  if (interlace !== 0) throw new Error("Unsupported interlaced PNG");
  if (colorType !== 2 && colorType !== 6) throw new Error(`Unsupported PNG colorType=${colorType} (expected 2 or 6)`);

  const compressed = new Uint8Array(idat.reduce((a, c) => a + c.length, 0));
  let pos = 0;
  for (const c of idat) {
    compressed.set(c, pos);
    pos += c.length;
  }
  const raw = inflateSync(compressed);
  const bpp = colorType === 6 ? 4 : 3;
  const stride = width * bpp;
  if (raw.length < height * (stride + 1)) throw new Error("PNG decompressed buffer too small");
  const recon = new Uint8Array(height * stride);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)];
    const src = y * (stride + 1) + 1;
    const dst = y * stride;
    const prev = (y - 1) * stride;
    for (let x = 0; x < stride; x++) {
      const v = raw[src + x];
      const a = x >= bpp ? recon[dst + x - bpp] : 0;
      const b = y > 0 ? recon[prev + x] : 0;
      const c = x >= bpp && y > 0 ? recon[prev + x - bpp] : 0;
      switch (filter) {
        case 0:
          recon[dst + x] = v;
          break;
        case 1:
          recon[dst + x] = (v + a) & 0xff;
          break;
        case 2:
          recon[dst + x] = (v + b) & 0xff;
          break;
        case 3:
          recon[dst + x] = (v + ((a + b) >> 1)) & 0xff;
          break;
        case 4:
          recon[dst + x] = (v + paethPredictor(a, b, c)) & 0xff;
          break;
        default:
          throw new Error(`Invalid PNG filter ${filter} at row ${y}`);
      }
    }
  }
  if (bpp === 4) return { width, height, rgba: recon };
  const rgba = new Uint8Array(width * height * 4);
  for (let i = 0, j = 0; i < recon.length; i += 3, j += 4) {
    rgba[j] = recon[i];
    rgba[j + 1] = recon[i + 1];
    rgba[j + 2] = recon[i + 2];
    rgba[j + 3] = 255;
  }
  return { width, height, rgba };
}

/** Decode an uncompressed 24/32-bit BMP (`BI_RGB`/`BI_BITFIELDS`, bottom-up or top-down) into RGBA. */
export function decodeBmpRgba(bmp: Uint8Array): DecodedRgbaImage {
  if (bmp.length < 54 || bmp[0] !== 0x42 || bmp[1] !== 0x4d) throw new Error("Invalid BMP signature");
  const view = new DataView(bmp.buffer, bmp.byteOffset, bmp.byteLength);
  const dataOffset = view.getUint32(10, true);
  const width = view.getInt32(18, true);
  const rawHeight = view.getInt32(22, true);
  const bitCount = view.getUint16(28, true);
  const compression = view.getUint32(30, true);
  if (width <= 0 || rawHeight === 0) throw new Error(`Invalid BMP dimensions ${width}x${rawHeight}`);
  if (bitCount !== 24 && bitCount !== 32) throw new Error(`Unsupported BMP bitCount=${bitCount} (expected 24 or 32)`);
  if (compression !== 0 && !(compression === 3 && bitCount === 32)) {
    throw new Error(`Unsupported BMP compression=${compression}`);
  }
  const height = Math.abs(rawHeight);
  const topDown = rawHeight < 0;
  const bpp = bitCount / 8;
  const stride = Math.ceil((width * bpp) / 4) * 4;
  if (dataOffset + stride * height > bmp.length) throw new Error("Truncated BMP pixel data");
  const rgba = new Uint8Array(width * height * 4);
  for (let y = 0; y < height; y++) {
    const srcRow = dataOffset + (topDown ? y : height - 1 - y) * stride;
    for (let x = 0; x < width; x++) {
      const s = srcRow + x * bpp;
      const d = (y * width + x) * 4;
      rgba[d] = bmp[s + 2];
      rgba[d + 1] = bmp[s + 1];
      rgba[d + 2] = bmp[s];
      rgba[d + 3] = 255;
    }
  }
  return { width, height, rgba };
}

/** Decode a BMP or PNG by its signature. */
export function decodeImageRgba(bytes: Uint8Array): DecodedRgbaImage {
  if (bytes[0] === 0x42 && bytes[1] === 0x4d) return decodeBmpRgba(bytes);
  return decodePngRgba(bytes);
}

export function loadImageRgba(filePath: string): DecodedRgbaImage {
  return decodeImageRgba(readFileSync(filePath));
}

// ============================================================================
// 1. Localized 8x8 tile perceptual diff & stock-vs-stock noise floor
// ============================================================================

const REDMEAN_MAX_DIST = Math.sqrt(9 * 255 * 255);

function validateRgbaDimensions(buf: RgbaBuffer, w: number, h: number, label: string): void {
  if (!Number.isInteger(w) || !Number.isInteger(h) || w <= 0 || h <= 0) {
    throw new Error(`Invalid image dimensions ${w}x${h} for ${label}`);
  }
  if (buf.length !== w * h * 4) {
    throw new Error(`${label} RGBA length mismatch: got ${buf.length}, expected ${w * h * 4} (${w}x${h}x4)`);
  }
}

/** Normalized redmean perceptual colour distance in [0, 1]. */
export function perceptualColorError(r1: number, g1: number, b1: number, r2: number, g2: number, b2: number): number {
  const dr = r1 - r2;
  const dg = g1 - g2;
  const db = b1 - b2;
  if (dr === 0 && dg === 0 && db === 0) return 0;
  const rmean = (r1 + r2) * 0.5;
  return Math.sqrt((2 + rmean / 256) * dr * dr + 4 * dg * dg + (2 + (255 - rmean) / 256) * db * db) / REDMEAN_MAX_DIST;
}

function sortedPercentile(sorted: number[], pct: number): number {
  if (sorted.length === 0) return 0;
  return sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil((pct / 100) * sorted.length) - 1))];
}

function roundNum(v: number, digits = 5): number {
  const f = 10 ** digits;
  return Math.round(v * f) / f;
}

/** Natural stock-vs-stock self-noise (clouds, TAA, wind shimmer) from two unmodified stock frames. */
export function calibrateStockNoiseFloor(
  stockA: RgbaBuffer,
  stockB: RgbaBuffer,
  w: number,
  h: number,
  opts: { tileSize?: number; marginMultiplier?: number; safetyEpsilon?: number; minFloor?: number } = {},
): StockNoiseFloor {
  const tileSize = opts.tileSize ?? 8;
  const marginMultiplier = opts.marginMultiplier ?? 1.35;
  const safetyEpsilon = opts.safetyEpsilon ?? 0.015;
  const minFloor = opts.minFloor ?? 0.03;
  const self = computeTileDiff(stockA, stockB, w, h, { tileSize, threshold: 1.0, topWorst: 1 });
  return {
    width: w,
    height: h,
    tileSize,
    stockWorstTileError: self.worstTileError,
    stockP99TileError: self.p99TileError,
    stockP95TileError: self.p95TileError,
    stockMeanTileError: self.meanTileError,
    marginMultiplier,
    safetyEpsilon,
    minFloor,
    recommendedThreshold: roundNum(Math.min(0.95, Math.max(minFloor, self.worstTileError * marginMultiplier + safetyEpsilon))),
  };
}

/**
 * 8x8 tile perceptual diff, stock vs patched. Each tile scores max(RMS, worst 4x4 sub-quadrant mean),
 * so a 4x4 halo or seam fails even when full-frame PSNR is > 45 dB.
 */
export function computeTileDiff(
  stockRgba: RgbaBuffer,
  patchedRgba: RgbaBuffer,
  w: number,
  h: number,
  opts: TileDiffOptions = {},
): TileDiffResult {
  validateRgbaDimensions(stockRgba, w, h, "stockRgba");
  validateRgbaDimensions(patchedRgba, w, h, "patchedRgba");
  const tileSize = Math.max(2, Math.floor(opts.tileSize ?? 8));
  const maxFailingTiles = Math.max(0, Math.floor(opts.maxFailingTiles ?? 0));
  const topWorst = Math.max(1, Math.floor(opts.topWorst ?? 8));

  let threshold = 0.05;
  let calibratedFromStockFloor = false;
  if (opts.threshold !== undefined) threshold = opts.threshold;
  else if (opts.stockNoiseFloor !== undefined) {
    calibratedFromStockFloor = true;
    threshold =
      typeof opts.stockNoiseFloor === "number"
        ? Math.min(0.95, Math.max(0.03, opts.stockNoiseFloor * 1.35 + 0.015))
        : opts.stockNoiseFloor.recommendedThreshold;
  }

  const tileCols = Math.ceil(w / tileSize);
  const tileRows = Math.ceil(h / tileSize);
  const subSize = Math.max(1, Math.floor(tileSize / 2));
  const cells: TileDiffCell[] = [];
  const errors: number[] = [];
  let sumSqRgb = 0;
  let totalPixels = 0;
  let sumTileErrors = 0;

  for (let ty = 0; ty < tileRows; ty++) {
    const y0 = ty * tileSize;
    const th = Math.min(tileSize, h - y0);
    for (let tx = 0; tx < tileCols; tx++) {
      const x0 = tx * tileSize;
      const tw = Math.min(tileSize, w - x0);
      let sumSqErr = 0;
      let maxPix = 0;
      let sumLuma = 0;
      let sumChroma = 0;
      let count = 0;
      const subSum = [0, 0, 0, 0];
      const subCnt = [0, 0, 0, 0];
      for (let dy = 0; dy < th; dy++) {
        const rowOff = (y0 + dy) * w * 4;
        const qy = dy < subSize ? 0 : 1;
        for (let dx = 0; dx < tw; dx++) {
          const i = rowOff + (x0 + dx) * 4;
          const r1 = stockRgba[i];
          const g1 = stockRgba[i + 1];
          const b1 = stockRgba[i + 2];
          const r2 = patchedRgba[i];
          const g2 = patchedRgba[i + 1];
          const b2 = patchedRgba[i + 2];
          sumSqRgb += (r1 - r2) ** 2 + (g1 - g2) ** 2 + (b1 - b2) ** 2;
          totalPixels++;
          const err = perceptualColorError(r1, g1, b1, r2, g2, b2);
          sumSqErr += err * err;
          if (err > maxPix) maxPix = err;
          sumLuma += Math.abs(0.2126 * (r1 - r2) + 0.7152 * (g1 - g2) + 0.0722 * (b1 - b2)) / 255;
          const dcb = -0.1146 * (r1 - r2) - 0.3854 * (g1 - g2) + 0.5 * (b1 - b2);
          const dcr = 0.5 * (r1 - r2) - 0.4542 * (g1 - g2) - 0.0458 * (b1 - b2);
          sumChroma += Math.hypot(dcb, dcr) / 255;
          const q = qy * 2 + (dx < subSize ? 0 : 1);
          subSum[q] += err;
          subCnt[q]++;
          count++;
        }
      }
      const rmsError = count > 0 ? Math.sqrt(sumSqErr / count) : 0;
      let peak4x4Error = 0;
      for (let q = 0; q < 4; q++) {
        if (subCnt[q] > 0) peak4x4Error = Math.max(peak4x4Error, subSum[q] / subCnt[q]);
      }
      const error = Math.max(rmsError, peak4x4Error);
      errors.push(error);
      sumTileErrors += error;
      cells.push({
        tx,
        ty,
        x: x0,
        y: y0,
        w: tw,
        h: th,
        error: roundNum(error),
        rmsError: roundNum(rmsError),
        peak4x4Error: roundNum(peak4x4Error),
        maxPixelError: roundNum(maxPix),
        lumaDelta: roundNum(count > 0 ? sumLuma / count : 0),
        chromaDelta: roundNum(count > 0 ? sumChroma / count : 0),
      });
    }
  }

  const sorted = [...errors].sort((a, b) => a - b);
  const worstTileError = sorted.length > 0 ? sorted[sorted.length - 1] : 0;
  const mse = totalPixels > 0 ? sumSqRgb / (totalPixels * 3) : 0;
  const fullFramePsnrDb = mse <= 1e-12 ? 99.99 : roundNum(10 * Math.log10((255 * 255) / mse), 2);
  const failingTileCount = errors.filter((e) => e > threshold).length;
  const worstTiles = [...cells].sort((a, b) => b.error - a.error).slice(0, topWorst);
  const pass = failingTileCount <= maxFailingTiles;
  const top = worstTiles[0];
  const reason = pass
    ? `PASS: worst 8x8 tile=${roundNum(worstTileError, 4)} <= threshold=${roundNum(threshold, 4)} (${failingTileCount}/${errors.length} over, PSNR=${fullFramePsnrDb} dB)`
    : `FAIL: ${failingTileCount}/${errors.length} 8x8 tiles exceeded threshold=${roundNum(threshold, 4)} (worst=${roundNum(worstTileError, 4)} at tile [${top?.tx},${top?.ty}] px(${top?.x},${top?.y}), peak4x4=${top?.peak4x4Error}, full-frame PSNR=${fullFramePsnrDb} dB)`;

  return {
    pass,
    width: w,
    height: h,
    tileSize,
    tileCols,
    tileRows,
    totalTiles: errors.length,
    worstTileError: roundNum(worstTileError),
    p99TileError: roundNum(sortedPercentile(sorted, 99)),
    p95TileError: roundNum(sortedPercentile(sorted, 95)),
    meanTileError: roundNum(errors.length > 0 ? sumTileErrors / errors.length : 0),
    fullFramePsnrDb,
    threshold: roundNum(threshold),
    calibratedFromStockFloor,
    failingTileCount,
    worstTiles,
    reason,
  };
}

// ============================================================================
// 2. Temporal motion-delta parity (frozen foliage / water / particles)
// ============================================================================

/**
 * Compares inter-frame motion `|t10 - t0|` per 8x8 tile between patched and stock pairs. Fails when
 * tiles that move in stock (wind-blown plants, water, particles) go still in patched, even when each
 * single frame passes the static tile diff.
 */
export function computeMotionParity(
  t0Rgba: RgbaBuffer,
  t10Rgba: RgbaBuffer,
  stockT0: RgbaBuffer,
  stockT10: RgbaBuffer,
  w: number,
  h: number,
  opts: MotionParityOptions = {},
): MotionParityResult {
  validateRgbaDimensions(t0Rgba, w, h, "t0Rgba");
  validateRgbaDimensions(t10Rgba, w, h, "t10Rgba");
  validateRgbaDimensions(stockT0, w, h, "stockT0");
  validateRgbaDimensions(stockT10, w, h, "stockT10");
  const tileSize = Math.max(2, Math.floor(opts.tileSize ?? 8));
  const activeMotionThreshold = opts.activeMotionThreshold ?? 0.012;
  const minGlobalMotionRatio = opts.minGlobalMotionRatio ?? 0.4;
  const maxGlobalMotionRatio = opts.maxGlobalMotionRatio ?? 3.0;
  const minTileMotionRatio = opts.minTileMotionRatio ?? 0.35;
  const maxFrozenTileFraction = opts.maxFrozenTileFraction ?? 0.15;
  const topWorst = Math.max(1, Math.floor(opts.topWorst ?? 8));

  const tiles: MotionTileCell[] = [];
  let activeStockTiles = 0;
  let frozenPatchedTiles = 0;
  let stockActiveSum = 0;
  let patchedActiveSum = 0;
  let stockAllSum = 0;
  let patchedAllSum = 0;

  for (let ty = 0; ty < Math.ceil(h / tileSize); ty++) {
    const y0 = ty * tileSize;
    const th = Math.min(tileSize, h - y0);
    for (let tx = 0; tx < Math.ceil(w / tileSize); tx++) {
      const x0 = tx * tileSize;
      const tw = Math.min(tileSize, w - x0);
      let sSum = 0;
      let pSum = 0;
      let count = 0;
      for (let dy = 0; dy < th; dy++) {
        const rowOff = (y0 + dy) * w * 4;
        for (let dx = 0; dx < tw; dx++) {
          const i = rowOff + (x0 + dx) * 4;
          sSum += perceptualColorError(stockT0[i], stockT0[i + 1], stockT0[i + 2], stockT10[i], stockT10[i + 1], stockT10[i + 2]);
          pSum += perceptualColorError(t0Rgba[i], t0Rgba[i + 1], t0Rgba[i + 2], t10Rgba[i], t10Rgba[i + 1], t10Rgba[i + 2]);
          count++;
        }
      }
      const stockMotion = count > 0 ? sSum / count : 0;
      const patchedMotion = count > 0 ? pSum / count : 0;
      stockAllSum += stockMotion;
      patchedAllSum += patchedMotion;
      tiles.push({
        tx,
        ty,
        x: x0,
        y: y0,
        stockMotion: roundNum(stockMotion),
        patchedMotion: roundNum(patchedMotion),
        ratio: roundNum(stockMotion > 1e-6 ? patchedMotion / stockMotion : 1.0, 4),
      });
      if (stockMotion >= activeMotionThreshold) {
        activeStockTiles++;
        stockActiveSum += stockMotion;
        patchedActiveSum += patchedMotion;
        if (patchedMotion < stockMotion * minTileMotionRatio) frozenPatchedTiles++;
      }
    }
  }

  const total = Math.max(1, tiles.length);
  const stockMeanMotion = activeStockTiles > 0 ? stockActiveSum / activeStockTiles : stockAllSum / total;
  const patchedMeanMotion = activeStockTiles > 0 ? patchedActiveSum / activeStockTiles : patchedAllSum / total;
  const motionRatio = activeStockTiles > 0 && stockMeanMotion > 1e-6 ? patchedMeanMotion / stockMeanMotion : 1.0;
  const frozenFraction = activeStockTiles > 0 ? frozenPatchedTiles / activeStockTiles : 0;

  const regionResults: MotionRegionResult[] = (opts.regions ?? []).map((reg) => {
    const inReg = tiles.filter(
      (t) => t.x + tileSize > reg.x && t.x < reg.x + reg.w && t.y + tileSize > reg.y && t.y < reg.y + reg.h,
    );
    const active = inReg.filter((t) => t.stockMotion >= activeMotionThreshold);
    const frozen = active.filter((t) => t.patchedMotion < t.stockMotion * minTileMotionRatio);
    const sMean = active.length > 0 ? active.reduce((a, t) => a + t.stockMotion, 0) / active.length : 0;
    const pMean = active.length > 0 ? active.reduce((a, t) => a + t.patchedMotion, 0) / active.length : 0;
    const ratio = active.length > 0 && sMean > 1e-6 ? pMean / sMean : 1.0;
    return {
      name: reg.name,
      activeStockTiles: active.length,
      frozenPatchedTiles: frozen.length,
      stockMeanMotion: roundNum(sMean),
      patchedMeanMotion: roundNum(pMean),
      ratio: roundNum(ratio, 4),
      pass:
        active.length === 0 ||
        (ratio >= minGlobalMotionRatio && ratio <= maxGlobalMotionRatio && frozen.length / active.length <= maxFrozenTileFraction),
    };
  });

  const worstFrozenTiles = tiles
    .filter((t) => t.stockMotion >= activeMotionThreshold)
    .sort((a, b) => a.ratio - b.ratio || b.stockMotion - a.stockMotion)
    .slice(0, topWorst);

  const failures: string[] = [];
  if (activeStockTiles > 0) {
    if (motionRatio < minGlobalMotionRatio) {
      failures.push(
        `motion ratio ${motionRatio.toFixed(3)} < ${minGlobalMotionRatio.toFixed(2)} (patched=${patchedMeanMotion.toFixed(4)} vs stock=${stockMeanMotion.toFixed(4)})`,
      );
    }
    if (motionRatio > maxGlobalMotionRatio) {
      failures.push(`motion ratio ${motionRatio.toFixed(3)} > ${maxGlobalMotionRatio.toFixed(2)} (temporal flicker)`);
    }
    if (frozenFraction > maxFrozenTileFraction) {
      failures.push(
        `${frozenPatchedTiles}/${activeStockTiles} active motion tiles frozen (${(frozenFraction * 100).toFixed(1)}% > ${(maxFrozenTileFraction * 100).toFixed(0)}%)`,
      );
    }
  }
  for (const r of regionResults) {
    if (!r.pass) failures.push(`region '${r.name}' frozen (${r.frozenPatchedTiles}/${r.activeStockTiles} active tiles, ratio=${r.ratio.toFixed(3)})`);
  }

  const pass = failures.length === 0;
  return {
    pass,
    width: w,
    height: h,
    tileSize,
    stockMeanMotion: roundNum(stockMeanMotion),
    patchedMeanMotion: roundNum(patchedMeanMotion),
    motionRatio: roundNum(motionRatio, 4),
    activeStockTiles,
    frozenPatchedTiles,
    frozenFraction: roundNum(frozenFraction, 4),
    regionResults,
    worstFrozenTiles,
    reason: pass
      ? activeStockTiles === 0
        ? "PASS: static probe (0 active stock motion tiles)"
        : `PASS: motion ratio=${motionRatio.toFixed(3)}, frozen=${frozenPatchedTiles}/${activeStockTiles} (${(frozenFraction * 100).toFixed(1)}%)`
      : `FAIL: ${failures.join("; ")}`,
  };
}

// ============================================================================
// 3. Layer-2 trap parser (`ark-render-diag.jsonl` kind:"invariant" lines)
// ============================================================================

const TRAP_CODE_SET = new Set<string>(LAYER2_TRAP_CODES);

function isTrapCode(v: unknown): v is Layer2TrapCode {
  return typeof v === "string" && TRAP_CODE_SET.has(v);
}

/**
 * Parse Layer-2 traps from one or more JSONL texts: `ark-render-diag.jsonl` (`invariants.rs` emits
 * `{"kind":"invariant","code":...,"where":...,"why":...,"count":N}`) or any line carrying a nested
 * `traps`/`invariants` array. Non-JSON and unrelated lines are skipped.
 */
export function parseLayer2Traps(...texts: string[]): Layer2TrapParseResult {
  const traps: Layer2TrapRecord[] = [];
  const countsByCode: Record<string, number> = {};
  let linesParsed = 0;
  let invariantLinesParsed = 0;

  const push = (it: Record<string, unknown>, tMs: unknown, lineNumber: number) => {
    const code = it.code as Layer2TrapCode;
    const count = typeof it.count === "number" && it.count > 0 ? it.count : 1;
    invariantLinesParsed++;
    traps.push({
      code,
      where: typeof it.where === "string" ? it.where : `ark-render :: ${code}`,
      why: typeof it.why === "string" ? it.why : typeof it.msg === "string" ? it.msg : code,
      count,
      tMs: typeof tMs === "number" ? tMs : undefined,
      lineNumber,
    });
    countsByCode[code] = (countsByCode[code] ?? 0) + count;
  };

  for (const text of texts) {
    const lines = text.split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i].trim();
      if (!line) continue;
      let obj: Record<string, unknown>;
      try {
        obj = JSON.parse(line) as Record<string, unknown>;
      } catch {
        continue;
      }
      linesParsed++;
      if (isTrapCode(obj.code)) {
        push(obj, obj.t_ms, i + 1);
        continue;
      }
      const nested = Array.isArray(obj.traps) ? obj.traps : Array.isArray(obj.invariants) ? obj.invariants : null;
      for (const item of nested ?? []) {
        if (item && typeof item === "object" && isTrapCode((item as Record<string, unknown>).code)) {
          push(item as Record<string, unknown>, obj.t_ms, i + 1);
        }
      }
    }
  }
  return { ok: traps.length === 0, traps, countsByCode, linesParsed, invariantLinesParsed };
}

// ============================================================================
// 4. OPT_REGISTRY loader & DAG-aware O(log N) culprit bisector
// ============================================================================

/**
 * Parse `OPT_REGISTRY` straight from `crates/ark-render/src/opt_registry.rs` (the one owner of the
 * registry; there is no TS copy). Throws if the file is missing or yields no entries.
 */
export function loadOptRegistryFromSource(rustPath: string = DEFAULT_OPT_REGISTRY_RS): OptRegistryEntry[] {
  if (!existsSync(rustPath)) throw new Error(`OPT_REGISTRY source not found at ${rustPath}`);
  return parseOptRegistrySource(readFileSync(rustPath, "utf8"));
}

export function parseOptRegistrySource(src: string): OptRegistryEntry[] {
  const idMap = new Map<string, string>();
  for (const m of src.matchAll(/pub\s+const\s+([A-Z0-9_]+)\s*:\s*&str\s*=\s*"([^"]+)"\s*;/g)) idMap.set(m[1], m[2]);
  const resolveId = (raw: string): string => {
    const t = raw.trim();
    return t.startsWith("ids::") ? (idMap.get(t.slice(5)) ?? t.slice(5)) : t.replace(/^"|"$/g, "");
  };
  const entries: OptRegistryEntry[] = [];
  const descRe =
    /OptDescriptor::new\(\s*([^,]+),\s*OptTier::(Tier0|Tier1|Tier2OptIn),\s*ReloadScope::(HotToggle|BootOnly),\s*&\[([^\]]*)\],\s*&\[([^\]]*)\],\s*(true|false),?\s*\)/g;
  // Only the static registry, not test-local descriptors.
  const start = src.indexOf("pub static OPT_REGISTRY");
  const end = start >= 0 ? src.indexOf("];", start) : -1;
  if (start < 0 || end < 0) throw new Error("pub static OPT_REGISTRY not found in opt_registry.rs");
  for (const m of src.slice(start, end).matchAll(descRe)) {
    entries.push({
      index: entries.length,
      id: resolveId(m[1]),
      tier: m[2] as OptTier,
      reloadScope: m[3] as ReloadScope,
      subsystems: m[4].split(",").map((s) => s.trim().replace(/^"|"$/g, "")).filter(Boolean),
      deps: m[5].split(",").map(resolveId).filter(Boolean),
      defaultEnabled: m[6] === "true",
    });
  }
  if (entries.length === 0) throw new Error("OPT_REGISTRY parsed 0 entries");
  return entries;
}

/** HotToggle opts other than `hooks.root`: what a live same-session bisection can flip. */
export function hotToggleCandidates(registry: readonly OptRegistryEntry[]): OptRegistryEntry[] {
  return registry.filter((e) => e.reloadScope === "HotToggle" && e.id !== "hooks.root");
}

/** Throws unless every dependency sits at a lower index (topological order), which bisection relies on. */
export function assertTopologicalOrder(registry: readonly OptRegistryEntry[]): void {
  const byId = new Map(registry.map((e) => [e.id, e]));
  for (const e of registry) {
    for (const d of e.deps) {
      const dep = byId.get(d);
      if (!dep) throw new Error(`opt '${e.id}' depends on unknown '${d}'`);
      if (dep.index >= e.index) throw new Error(`opt '${e.id}' (#${e.index}) depends on later '${d}' (#${dep.index})`);
    }
  }
}

/**
 * `ARK_*` overrides enabling exactly slice `[lo, hi)` plus `hooks.root` and its transitive deps.
 * The mask is authoritative in `opt_registry.rs`; LO/HI are written for readable logs.
 */
export function buildBisectEnvForSlice(
  registry: readonly OptRegistryEntry[],
  lo: number,
  hi: number,
): { env: BisectEnvOverride; effectiveIds: string[] } {
  const byId = new Map(registry.map((e) => [e.id, e]));
  const selected = new Set<number>();
  const add = (e: OptRegistryEntry) => {
    if (selected.has(e.index)) return;
    selected.add(e.index);
    for (const d of e.deps) {
      const dep = byId.get(d);
      if (dep) add(dep);
    }
  };
  for (let i = Math.max(0, lo); i < Math.min(registry.length, hi); i++) add(registry[i]);
  const root = byId.get("hooks.root");
  if (root) add(root);
  let mask = 0n;
  const effectiveIds: string[] = [];
  for (const e of registry) {
    if (!selected.has(e.index)) continue;
    if (e.index < 64) mask |= 1n << BigInt(e.index);
    effectiveIds.push(e.id);
  }
  return {
    env: {
      ARK_ALL_OPTS: "1",
      ARK_OPT_BISECT_LO: String(lo),
      ARK_OPT_BISECT_HI: String(hi),
      ARK_OPT_BISECT_MASK: `0x${mask.toString(16)}`,
    },
    effectiveIds,
  };
}

/**
 * Binary search over candidate opts for the single culprit in `ceil(log2 N)` evaluations
 * (`+1` with `verifyFullSet`). Each probe enables the left half plus its dependency closure; since
 * dependencies always sit at lower indices (checked), the closure never pulls in a right-half
 * candidate, so a reproduction means the culprit is in the left half.
 */
export async function bisectCulpritOpt(
  registry: readonly OptRegistryEntry[],
  evaluateSlice: (ctx: {
    step: number;
    lo: number;
    hi: number;
    candidateIds: string[];
    effectiveIds: string[];
    env: BisectEnvOverride;
  }) => boolean | Promise<boolean>,
  opts: { candidateIndices?: number[]; verifyFullSet?: boolean } = {},
): Promise<BisectResult> {
  assertTopologicalOrder(registry);
  const indices =
    opts.candidateIndices && opts.candidateIndices.length > 0
      ? [...opts.candidateIndices].sort((a, b) => a - b)
      : registry.map((e) => e.index);
  if (indices.length === 0) {
    return { culprit: null, culpritIndex: null, steps: 0, maxBudget: 0, history: [], reason: "No candidate optimizations provided" };
  }
  const verifyFullSet = Boolean(opts.verifyFullSet);
  const maxBudget = Math.ceil(Math.log2(Math.max(1, indices.length))) + (verifyFullSet ? 1 : 0);
  const history: BisectStepTrace[] = [];

  // Only candidate indices in [posLo, posHi) are enabled (plus deps), never non-candidates between them.
  const evalSubRange = async (posLo: number, posHi: number): Promise<boolean> => {
    const slice = indices.slice(posLo, posHi);
    const lo = slice[0];
    const hi = slice[slice.length - 1] + 1;
    const candidateIds = slice.map((i) => registry[i].id);
    const merged = new Map<string, OptRegistryEntry>();
    for (const i of slice) {
      for (const id of buildBisectEnvForSlice(registry, i, i + 1).effectiveIds) merged.set(id, registry.find((e) => e.id === id)!);
    }
    const effective = [...merged.values()].sort((a, b) => a.index - b.index);
    let mask = 0n;
    for (const e of effective) if (e.index < 64) mask |= 1n << BigInt(e.index);
    const env: BisectEnvOverride = {
      ARK_ALL_OPTS: "1",
      ARK_OPT_BISECT_LO: String(lo),
      ARK_OPT_BISECT_HI: String(hi),
      ARK_OPT_BISECT_MASK: `0x${mask.toString(16)}`,
    };
    const effectiveIds = effective.map((e) => e.id);
    const step = history.length + 1;
    const reproduced = await evaluateSlice({ step, lo, hi, candidateIds, effectiveIds, env });
    history.push({ step, lo, hi, candidateIds, effectiveIds, env, reproduced });
    return reproduced;
  };

  if (verifyFullSet && !(await evalSubRange(0, indices.length))) {
    return {
      culprit: null,
      culpritIndex: null,
      steps: history.length,
      maxBudget,
      history,
      reason: "Regression did not reproduce with the full candidate set enabled",
    };
  }
  let lo = 0;
  let hi = indices.length;
  while (hi - lo > 1) {
    const mid = lo + Math.floor((hi - lo) / 2);
    if (await evalSubRange(lo, mid)) hi = mid;
    else lo = mid;
  }
  const culpritIndex = indices[lo];
  const culprit = registry[culpritIndex];
  return {
    culprit,
    culpritIndex,
    steps: history.length,
    maxBudget,
    history,
    reason: `Isolated culprit #${culpritIndex} (${culprit.id}, ${culprit.tier}/${culprit.reloadScope}) in ${history.length} steps (budget <= ${maxBudget})`,
  };
}

/** Render overrides as the `ark_opt_override.env` sidecar text. */
export function formatOverrideFile(env: Readonly<Record<string, string>> | BisectEnvOverride, header = "Managed by tools/grind.ts --ab"): string {
  const lines = [`# ${header} (read by crates/ark-render/src/opt_registry.rs on payload activation)`];
  for (const [k, v] of Object.entries(env)) lines.push(`${k}=${v}`);
  return `${lines.join("\n")}\n`;
}

// ============================================================================
// 5. Gate verdicts (single pair and time-matched ABA)
// ============================================================================

/** Combine tile diff, motion parity and Layer-2 traps into one verdict. */
export function evaluateParityGate(input: {
  tileDiff?: TileDiffResult | null;
  motionParity?: MotionParityResult | null;
  layer2Traps?: Layer2TrapParseResult | null;
  /** Live runs: missing evidence FAILS, never silently passes. */
  requireEvidence?: boolean;
}): ParityGateVerdict {
  const failures: string[] = [];
  const tileDiff = input.tileDiff ?? null;
  const motionParity = input.motionParity ?? null;
  const layer2Traps = input.layer2Traps ?? null;
  if (input.requireEvidence) {
    if (!tileDiff) failures.push("tile-diff: no evidence (stock/patched screenshots missing or size mismatch)");
    if (!motionParity) failures.push("motion-parity: no evidence (T0/T10 screenshot pairs missing or size mismatch)");
    if (!layer2Traps) failures.push("layer2-traps: no evidence (ark-render-diag.jsonl missing)");
  }
  if (tileDiff && !tileDiff.pass) failures.push(`tile-diff: ${tileDiff.reason}`);
  if (motionParity && !motionParity.pass) failures.push(`motion-parity: ${motionParity.reason}`);
  if (layer2Traps && !layer2Traps.ok) {
    const summary = Object.entries(layer2Traps.countsByCode)
      .map(([k, v]) => `${k}x${v}`)
      .join(", ");
    failures.push(`layer2-traps (${layer2Traps.traps.length}): ${summary}`);
  }
  return { pass: failures.length === 0, tileDiff, motionParity, layer2Traps, failures };
}

export interface AbaParityFrames {
  stockA: DecodedRgbaImage | null;
  stockA10: DecodedRgbaImage | null;
  patchedB: DecodedRgbaImage | null;
  patchedB10: DecodedRgbaImage | null;
  stockA2: DecodedRgbaImage | null;
}

export interface AbaParityResult {
  noiseFloor: StockNoiseFloor | null;
  stockVsPatched: TileDiffResult | null;
  patchedVsStockAfter: TileDiffResult | null;
  verdict: ParityGateVerdict;
}

function sameSize(...imgs: Array<DecodedRgbaImage | null>): boolean {
  const first = imgs[0];
  return !!first && imgs.every((i) => i !== null && i.width === first.width && i.height === first.height);
}

/**
 * Time-matched gate for captures A (stock) -> B (patched) -> A2 (stock) at equal gaps: the noise floor
 * comes from A vs A2 (twice the gap) and B must sit inside it against both neighbours.
 */
export function evaluateAbaParity(frames: AbaParityFrames, layer2Traps: Layer2TrapParseResult | null): AbaParityResult {
  const { stockA, stockA10, patchedB, patchedB10, stockA2 } = frames;
  let noiseFloor: StockNoiseFloor | null = null;
  let stockVsPatched: TileDiffResult | null = null;
  let patchedVsStockAfter: TileDiffResult | null = null;
  let motionParity: MotionParityResult | null = null;
  if (sameSize(stockA, patchedB, stockA2)) {
    const { width: w, height: h } = stockA!;
    noiseFloor = calibrateStockNoiseFloor(stockA!.rgba, stockA2!.rgba, w, h);
    stockVsPatched = computeTileDiff(stockA!.rgba, patchedB!.rgba, w, h, { stockNoiseFloor: noiseFloor });
    patchedVsStockAfter = computeTileDiff(patchedB!.rgba, stockA2!.rgba, w, h, { stockNoiseFloor: noiseFloor });
  }
  if (sameSize(stockA, stockA10, patchedB, patchedB10)) {
    motionParity = computeMotionParity(patchedB!.rgba, patchedB10!.rgba, stockA!.rgba, stockA10!.rgba, stockA!.width, stockA!.height);
  }
  let tileDiff: TileDiffResult | null = null;
  if (stockVsPatched && patchedVsStockAfter) {
    if (!stockVsPatched.pass) tileDiff = stockVsPatched;
    else if (!patchedVsStockAfter.pass) tileDiff = patchedVsStockAfter;
    else tileDiff = stockVsPatched.worstTileError >= patchedVsStockAfter.worstTileError ? stockVsPatched : patchedVsStockAfter;
  }
  const verdict = evaluateParityGate({ tileDiff, motionParity, layer2Traps, requireEvidence: true });
  return { noiseFloor, stockVsPatched, patchedVsStockAfter, verdict };
}

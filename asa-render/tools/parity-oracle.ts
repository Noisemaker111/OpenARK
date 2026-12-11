// parity-oracle.ts — Layer 3 Exact-Parity Differential Oracle (zero external deps, zero LLM calls):
//   1. Localized 8x8 tile perceptual diff calibrated against stock-vs-stock self-noise floor (catches 4x4 halos/cloud artifacts).
//   2. Temporal motion-delta parity comparing inter-frame motion energy (catches frozen foliage/fluid even when static frames match).
//   3. Layer-2 invariant trap parser (`asa_client_prof.jsonl` + runtime invariants JSONL) & O(log N) OPT_REGISTRY bisection driver.

import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { inflateSync } from "node:zlib";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_OPT_REGISTRY_RS = path.join(
  REPO_ROOT,
  "client",
  "crates",
  "asa-client-prof",
  "src",
  "opt_registry.rs",
);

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
  /** Explicit pass threshold for tile perceptual error in [0, 1]. Overrides stockNoiseFloor if set. */
  threshold?: number;
  /** Stock-vs-stock self-noise calibration object or raw worst-tile noise floor in [0, 1]. */
  stockNoiseFloor?: StockNoiseFloor | number;
  /** Maximum number of tiles allowed above threshold (default: 0 — zero bad tiles). */
  maxFailingTiles?: number;
  /** Number of worst tiles to include in `worstTiles` diagnostics (default: 8). */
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

export interface MotionBandResult {
  band: number;
  name: string;
  activeStockTiles: number;
  activePatchedTiles: number;
  activeTileRatio: number;
  stockMeanMotion: number;
  patchedMeanMotion: number;
  motionRatio: number;
  pass: boolean;
}

export interface MotionParityOptions {
  tileSize?: number;
  /** Minimum per-tile stock inter-frame motion energy [0, 1] to consider a tile active (default: 0.012). */
  activeMotionThreshold?: number;
  /** Minimum global patched/stock motion energy ratio across all tiles (default: 0.40). */
  minGlobalMotionRatio?: number;
  /** Maximum global patched/stock motion energy ratio to catch runaway flicker (default: 3.0). */
  maxGlobalMotionRatio?: number;
  /** Per-tile patched/stock ratio below which an active tile is considered slowed/frozen (default: 0.35). */
  minTileMotionRatio?: number;
  /** Maximum fraction of stationary-geometry active tiles allowed to go dead/frozen (default: 0.25). */
  maxStationaryFrozenFraction?: number;
  /** Static |patchedT0 - stockT0| perceptual diff ceiling below which a tile is stationary geometry (default: 0.06). */
  maxStaticDriftForStationary?: number;
  /** Per-tile inter-frame motion below which a stationary tile is truly dead/frozen (default: 0.005). */
  deadTileMotionThreshold?: number;
  /** Minimum global activePatchedTiles / activeStockTiles ratio (default: 0.55). */
  minActiveTileRatio?: number;
  /** Minimum per-band active-tile ratio before flagging a horizontal foliage/water band collapse (default: 0.35). */
  minBandActiveTileRatio?: number;
  /** Minimum per-band motion-energy ratio before flagging a horizontal foliage/water band collapse (default: 0.35). */
  minBandMotionRatio?: number;
  /** Deprecated legacy alias kept for callers overriding stationary frozen fraction. */
  maxFrozenTileFraction?: number;
  /** Optional named ROI regions (e.g., foliage canopy, shoreline water). */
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
  activePatchedTiles: number;
  activeTileRatio: number;
  frozenPatchedTiles: number;
  frozenFraction: number;
  stationaryActiveTiles: number;
  stationaryFrozenTiles: number;
  stationaryFrozenFraction: number;
  bandResults: MotionBandResult[];
  regionResults: MotionRegionResult[];
  worstFrozenTiles: MotionTileCell[];
  reason: string;
}

export const LAYER2_TRAP_CODES = [
  "ASSET_FALLBACK_BOUND",
  "VISIBLE_SIM_FROZEN",
  "STREAM_THRASH_OSCILLATION",
  "VIS_ORACLE_WAKE_MISS",
  "WORLD_CLOCK_OR_SAVE_DRIFT",
  "NGX_DLSS_INIT_FAILED",
  "VIRTUAL_UCAS_READ_ERROR",
  "CVAR_DRIFT",
] as const;

export type Layer2TrapCode = (typeof LAYER2_TRAP_CODES)[number];

export interface Layer2TrapRecord {
  code: Layer2TrapCode;
  source: "invariant_jsonl" | "telemetry_window";
  where: string;
  why: string;
  count: number;
  win?: number;
  tSec?: number;
  lineNumber: number;
}

export interface Layer2TrapParseResult {
  ok: boolean;
  traps: Layer2TrapRecord[];
  countsByCode: Record<string, number>;
  windowsParsed: number;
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
  ASA_ALL_OPTS: string;
  ASA_OPT_BISECT_LO: string;
  ASA_OPT_BISECT_HI: string;
  ASA_OPT_BISECT_MASK: string;
  ASA_OPT_ENABLE?: string;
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
// Pure Zero-Dep PNG -> RGBA Decoder (8-bit RGB/RGBA, filters 0..4 via node:zlib)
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

/** Decode an 8-bit non-interlaced RGB or RGBA PNG buffer into raw RGBA pixels with zero external deps. */
export function decodePngRgba(pngBytes: Uint8Array): DecodedRgbaImage {
  if (
    pngBytes.length < 33 ||
    pngBytes[0] !== 0x89 ||
    pngBytes[1] !== 0x50 ||
    pngBytes[2] !== 0x4e ||
    pngBytes[3] !== 0x47 ||
    pngBytes[4] !== 0x0d ||
    pngBytes[5] !== 0x0a ||
    pngBytes[6] !== 0x1a ||
    pngBytes[7] !== 0x0a
  ) {
    throw new Error("Invalid PNG signature");
  }

  const view = new DataView(pngBytes.buffer, pngBytes.byteOffset, pngBytes.byteLength);
  let width = 0;
  let height = 0;
  let bitDepth = 0;
  let colorType = 0;
  let interlace = 0;
  const idatChunks: Uint8Array[] = [];

  let offset = 8;
  while (offset + 12 <= pngBytes.length) {
    const length = view.getUint32(offset, false);
    const type = String.fromCharCode(
      pngBytes[offset + 4],
      pngBytes[offset + 5],
      pngBytes[offset + 6],
      pngBytes[offset + 7],
    );
    const dataStart = offset + 8;
    const dataEnd = dataStart + length;
    if (dataEnd + 4 > pngBytes.length) {
      throw new Error(`Truncated PNG chunk '${type}'`);
    }

    if (type === "IHDR") {
      width = view.getUint32(dataStart, false);
      height = view.getUint32(dataStart + 4, false);
      bitDepth = pngBytes[dataStart + 8];
      colorType = pngBytes[dataStart + 9];
      interlace = pngBytes[dataStart + 12];
    } else if (type === "IDAT") {
      idatChunks.push(pngBytes.subarray(dataStart, dataEnd));
    } else if (type === "IEND") {
      break;
    }
    offset = dataEnd + 4;
  }

  if (width <= 0 || height <= 0) throw new Error("PNG missing valid IHDR");
  if (bitDepth !== 8) throw new Error(`Unsupported PNG bitDepth=${bitDepth} (expected 8)`);
  if (interlace !== 0) throw new Error(`Unsupported interlaced PNG (interlace=${interlace})`);
  if (colorType !== 2 && colorType !== 6) {
    throw new Error(`Unsupported PNG colorType=${colorType} (expected 2=RGB or 6=RGBA)`);
  }

  const totalIdatLen = idatChunks.reduce((acc, c) => acc + c.length, 0);
  const compressed = new Uint8Array(totalIdatLen);
  let pos = 0;
  for (const chunk of idatChunks) {
    compressed.set(chunk, pos);
    pos += chunk.length;
  }

  const raw = inflateSync(compressed);
  const bpp = colorType === 6 ? 4 : 3;
  const stride = width * bpp;
  if (raw.length < height * (stride + 1)) {
    throw new Error(`PNG decompressed buffer too small (${raw.length} < ${height * (stride + 1)})`);
  }

  const recon = new Uint8Array(height * stride);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)];
    const srcRow = y * (stride + 1) + 1;
    const dstRow = y * stride;
    const prevRow = (y - 1) * stride;

    for (let x = 0; x < stride; x++) {
      const xVal = raw[srcRow + x];
      const a = x >= bpp ? recon[dstRow + x - bpp] : 0;
      const b = y > 0 ? recon[prevRow + x] : 0;
      const c = x >= bpp && y > 0 ? recon[prevRow + x - bpp] : 0;
      let val = xVal;
      switch (filter) {
        case 0:
          val = xVal;
          break;
        case 1:
          val = (xVal + a) & 0xff;
          break;
        case 2:
          val = (xVal + b) & 0xff;
          break;
        case 3:
          val = (xVal + ((a + b) >> 1)) & 0xff;
          break;
        case 4:
          val = (xVal + paethPredictor(a, b, c)) & 0xff;
          break;
        default:
          throw new Error(`Invalid PNG scanline filter ${filter} at row ${y}`);
      }
      recon[dstRow + x] = val;
    }
  }

  if (bpp === 4) {
    return { width, height, rgba: recon };
  }
  const rgba = new Uint8Array(width * height * 4);
  for (let i = 0, j = 0; i < recon.length; i += 3, j += 4) {
    rgba[j] = recon[i];
    rgba[j + 1] = recon[i + 1];
    rgba[j + 2] = recon[i + 2];
    rgba[j + 3] = 255;
  }
  return { width, height, rgba };
}

export function loadPngRgba(filePath: string): DecodedRgbaImage {
  return decodePngRgba(readFileSync(filePath));
}

// ============================================================================
// 1. Localized 8x8 Tile Perceptual Diff & Stock-vs-Stock Noise Floor Calibration
// ============================================================================

const REDMEAN_MAX_DIST = Math.sqrt(9 * 255 * 255); // ~765.0

function validateRgbaDimensions(buf: RgbaBuffer, w: number, h: number, label: string): void {
  if (!Number.isInteger(w) || !Number.isInteger(h) || w <= 0 || h <= 0) {
    throw new Error(`Invalid image dimensions ${w}x${h} for ${label}`);
  }
  const expected = w * h * 4;
  if (buf.length !== expected) {
    throw new Error(`${label} RGBA length mismatch: got ${buf.length}, expected ${expected} (${w}x${h}x4)`);
  }
}

/** Normalized Redmean perceptual color distance in [0, 1]. */
export function perceptualColorError(
  r1: number,
  g1: number,
  b1: number,
  r2: number,
  g2: number,
  b2: number,
): number {
  const dr = r1 - r2;
  const dg = g1 - g2;
  const db = b1 - b2;
  if (dr === 0 && dg === 0 && db === 0) return 0;
  const rmean = (r1 + r2) * 0.5;
  const wr = 2 + rmean / 256;
  const wb = 2 + (255 - rmean) / 256;
  return Math.sqrt(wr * dr * dr + 4 * dg * dg + wb * db * db) / REDMEAN_MAX_DIST;
}

function sortedPercentile(sorted: number[], pct: number): number {
  if (sorted.length === 0) return 0;
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((pct / 100) * sorted.length) - 1));
  return sorted[idx];
}

function roundNum(v: number, digits = 5): number {
  const factor = 10 ** digits;
  return Math.round(v * factor) / factor;
}

/**
 * Calibrate the natural stock-vs-stock temporal self-noise floor (clouds, TAA, wind shimmer)
 * from two consecutive/paired unmodified stock frames (`stockA` vs `stockB`).
 */
export function calibrateStockNoiseFloor(
  stockARgba: RgbaBuffer,
  stockBRgba: RgbaBuffer,
  w: number,
  h: number,
  opts: {
    tileSize?: number;
    marginMultiplier?: number;
    safetyEpsilon?: number;
    minFloor?: number;
  } = {},
): StockNoiseFloor {
  const tileSize = opts.tileSize ?? 8;
  const marginMultiplier = opts.marginMultiplier ?? 1.35;
  const safetyEpsilon = opts.safetyEpsilon ?? 0.015;
  const minFloor = opts.minFloor ?? 0.03;

  const selfDiff = computeTileDiff(stockARgba, stockBRgba, w, h, {
    tileSize,
    threshold: 1.0,
    topWorst: 1,
  });

  const recommendedThreshold = roundNum(
    Math.min(0.95, Math.max(minFloor, selfDiff.worstTileError * marginMultiplier + safetyEpsilon)),
    5,
  );

  return {
    width: w,
    height: h,
    tileSize,
    stockWorstTileError: selfDiff.worstTileError,
    stockP99TileError: selfDiff.p99TileError,
    stockP95TileError: selfDiff.p95TileError,
    stockMeanTileError: selfDiff.meanTileError,
    marginMultiplier,
    safetyEpsilon,
    minFloor,
    recommendedThreshold,
  };
}

/**
 * Localized 8x8 tile perceptual diff comparing `stockRgba` vs `patchedRgba`.
 * Tracks BOTH full 8x8 tile RMS error AND worst 4x4 sub-quadrant error so sharp localized
 * artifacts (4x4 palm halos, cloud seams, shadow clipping) fail hard even when full-frame PSNR is >45 dB.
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
  if (opts.threshold !== undefined) {
    threshold = opts.threshold;
  } else if (opts.stockNoiseFloor !== undefined) {
    calibratedFromStockFloor = true;
    threshold =
      typeof opts.stockNoiseFloor === "number"
        ? Math.min(0.95, Math.max(0.03, opts.stockNoiseFloor * 1.35 + 0.015))
        : opts.stockNoiseFloor.recommendedThreshold;
  }

  const tileCols = Math.ceil(w / tileSize);
  const tileRows = Math.ceil(h / tileSize);
  const cells: TileDiffCell[] = [];
  const allErrors: number[] = [];

  let sumSqRgbGlobal = 0;
  let totalPixels = 0;
  let sumTileErrors = 0;

  const subSize = Math.max(1, Math.floor(tileSize / 2));

  for (let ty = 0; ty < tileRows; ty++) {
    const y0 = ty * tileSize;
    const th = Math.min(tileSize, h - y0);
    for (let tx = 0; tx < tileCols; tx++) {
      const x0 = tx * tileSize;
      const tw = Math.min(tileSize, w - x0);

      let sumSqErr = 0;
      let maxPixErr = 0;
      let sumLumaDelta = 0;
      let sumChromaDelta = 0;
      let count = 0;

      // Track 4x4 sub-quadrant sums inside the 8x8 tile so a localized 4x4 halo is never diluted 4x.
      const subSum = [0, 0, 0, 0];
      const subCnt = [0, 0, 0, 0];

      for (let dy = 0; dy < th; dy++) {
        const py = y0 + dy;
        const qy = dy < subSize ? 0 : 1;
        const rowOff = py * w * 4;
        for (let dx = 0; dx < tw; dx++) {
          const px = x0 + dx;
          const idx = rowOff + px * 4;
          const r1 = stockRgba[idx];
          const g1 = stockRgba[idx + 1];
          const b1 = stockRgba[idx + 2];
          const r2 = patchedRgba[idx];
          const g2 = patchedRgba[idx + 1];
          const b2 = patchedRgba[idx + 2];

          const dr = r1 - r2;
          const dg = g1 - g2;
          const db = b1 - b2;
          sumSqRgbGlobal += dr * dr + dg * dg + db * db;
          totalPixels++;

          const err = perceptualColorError(r1, g1, b1, r2, g2, b2);
          sumSqErr += err * err;
          if (err > maxPixErr) maxPixErr = err;

          const y1 = 0.2126 * r1 + 0.7152 * g1 + 0.0722 * b1;
          const y2 = 0.2126 * r2 + 0.7152 * g2 + 0.0722 * b2;
          sumLumaDelta += Math.abs(y1 - y2) / 255;

          const cb1 = -0.1146 * r1 - 0.3854 * g1 + 0.5 * b1;
          const cr1 = 0.5 * r1 - 0.4542 * g1 - 0.0458 * b1;
          const cb2 = -0.1146 * r2 - 0.3854 * g2 + 0.5 * b2;
          const cr2 = 0.5 * r2 - 0.4542 * g2 - 0.0458 * b2;
          sumChromaDelta += Math.hypot(cb1 - cb2, cr1 - cr2) / 255;

          const qx = dx < subSize ? 0 : 1;
          const qi = qy * 2 + qx;
          subSum[qi] += err;
          subCnt[qi] += 1;
          count++;
        }
      }

      const rmsError = count > 0 ? Math.sqrt(sumSqErr / count) : 0;
      let peak4x4Error = 0;
      for (let q = 0; q < 4; q++) {
        if (subCnt[q] > 0) {
          const qMean = subSum[q] / subCnt[q];
          if (qMean > peak4x4Error) peak4x4Error = qMean;
        }
      }
      const error = Math.max(rmsError, peak4x4Error);
      allErrors.push(error);
      sumTileErrors += error;

      cells.push({
        tx,
        ty,
        x: x0,
        y: y0,
        w: tw,
        h: th,
        error: roundNum(error, 5),
        rmsError: roundNum(rmsError, 5),
        peak4x4Error: roundNum(peak4x4Error, 5),
        maxPixelError: roundNum(maxPixErr, 5),
        lumaDelta: roundNum(count > 0 ? sumLumaDelta / count : 0, 5),
        chromaDelta: roundNum(count > 0 ? sumChromaDelta / count : 0, 5),
      });
    }
  }

  const sortedErrors = [...allErrors].sort((a, b) => a - b);
  const worstTileError = sortedErrors.length > 0 ? sortedErrors[sortedErrors.length - 1] : 0;
  const p99TileError = sortedPercentile(sortedErrors, 99);
  const p95TileError = sortedPercentile(sortedErrors, 95);
  const meanTileError = allErrors.length > 0 ? sumTileErrors / allErrors.length : 0;

  const mse = totalPixels > 0 ? sumSqRgbGlobal / (totalPixels * 3) : 0;
  const fullFramePsnrDb = mse <= 1e-12 ? 99.99 : roundNum(10 * Math.log10((255 * 255) / mse), 2);

  const failingTileCount = allErrors.filter((e) => e > threshold).length;
  const worstTiles = [...cells].sort((a, b) => b.error - a.error).slice(0, topWorst);
  const pass = failingTileCount <= maxFailingTiles;

  const reason = pass
    ? `PASS: worst 8x8 tile=${roundNum(worstTileError, 4)} <= threshold=${roundNum(threshold, 4)} (${failingTileCount}/${allErrors.length} over, PSNR=${fullFramePsnrDb} dB)`
    : `FAIL: ${failingTileCount}/${allErrors.length} 8x8 tiles exceeded threshold=${roundNum(threshold, 4)} (worst=${roundNum(worstTileError, 4)} at tile [${worstTiles[0]?.tx},${worstTiles[0]?.ty}] px(${worstTiles[0]?.x},${worstTiles[0]?.y}), peak4x4=${worstTiles[0]?.peak4x4Error}, full-frame PSNR=${fullFramePsnrDb} dB)`;

  return {
    pass,
    width: w,
    height: h,
    tileSize,
    tileCols,
    tileRows,
    totalTiles: allErrors.length,
    worstTileError: roundNum(worstTileError, 5),
    p99TileError: roundNum(p99TileError, 5),
    p95TileError: roundNum(p95TileError, 5),
    meanTileError: roundNum(meanTileError, 5),
    fullFramePsnrDb,
    threshold: roundNum(threshold, 5),
    calibratedFromStockFloor,
    failingTileCount,
    worstTiles,
    reason,
  };
}

// ============================================================================
// 2. Temporal Motion-Delta Parity (Catches Frozen Foliage / Water / Fluid Sim)
// ============================================================================

/**
 * Compare inter-frame motion energy `|t10 - t0|` between patched frames and stock frames across 8x8 tiles.
 * Distinguishes real frozen-foliage / frozen-water regressions from wild dinos or cloud shadows drifting
 * across tiles during a ~40 s live A/B gap by combining:
 *   1. Unbiased global motion-energy ratio across all tiles (`patchedAllSum / stockAllSum`),
 *   2. Global active-tile conservation (`activePatchedTiles / activeStockTiles`),
 *   3. Stationary-geometry dead-tile check (only flags tiles whose static `|patchedT0 - stockT0|` stayed
 *      anchored in place yet whose temporal motion collapsed to dead `< deadTileMotionThreshold`),
 *   4. 4-band horizontal motion conservation (catches stationary canopy/water band freezes even without explicit ROIs),
 *   5. Explicit named ROI region checks (`opts.regions`).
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
  const maxStationaryFrozenFraction = opts.maxStationaryFrozenFraction ?? opts.maxFrozenTileFraction ?? 0.25;
  const maxStaticDriftForStationary = opts.maxStaticDriftForStationary ?? 0.06;
  const deadTileMotionThreshold = opts.deadTileMotionThreshold ?? 0.005;
  const minActiveTileRatio = opts.minActiveTileRatio ?? 0.55;
  const minBandActiveTileRatio = opts.minBandActiveTileRatio ?? 0.35;
  const minBandMotionRatio = opts.minBandMotionRatio ?? 0.35;
  const topWorst = Math.max(1, Math.floor(opts.topWorst ?? 8));

  const tileCols = Math.ceil(w / tileSize);
  const tileRows = Math.ceil(h / tileSize);

  type InternalMotionCell = MotionTileCell & { staticDiff: number; band: number };
  const tiles: InternalMotionCell[] = [];
  let activeStockTiles = 0;
  let activePatchedTiles = 0;
  let frozenPatchedTiles = 0;
  let stationaryActiveTiles = 0;
  let stationaryFrozenTiles = 0;
  let stockAllSum = 0;
  let patchedAllSum = 0;

  const BAND_NAMES = ["top_sky", "upper_horizon", "lower_midground", "foreground"] as const;
  const bandStockSum = [0, 0, 0, 0];
  const bandPatchedSum = [0, 0, 0, 0];
  const bandActiveStock = [0, 0, 0, 0];
  const bandActivePatched = [0, 0, 0, 0];
  const bandTileCounts = [0, 0, 0, 0];

  for (let ty = 0; ty < tileRows; ty++) {
    const band = Math.min(3, Math.floor((ty * 4) / Math.max(1, tileRows)));
    const y0 = ty * tileSize;
    const th = Math.min(tileSize, h - y0);
    for (let tx = 0; tx < tileCols; tx++) {
      const x0 = tx * tileSize;
      const tw = Math.min(tileSize, w - x0);

      let sSum = 0;
      let pSum = 0;
      let dSum = 0;
      let count = 0;

      for (let dy = 0; dy < th; dy++) {
        const rowOff = (y0 + dy) * w * 4;
        for (let dx = 0; dx < tw; dx++) {
          const idx = rowOff + (x0 + dx) * 4;
          const sr0 = stockT0[idx];
          const sg0 = stockT0[idx + 1];
          const sb0 = stockT0[idx + 2];
          const pr0 = t0Rgba[idx];
          const pg0 = t0Rgba[idx + 1];
          const pb0 = t0Rgba[idx + 2];
          sSum += perceptualColorError(
            sr0,
            sg0,
            sb0,
            stockT10[idx],
            stockT10[idx + 1],
            stockT10[idx + 2],
          );
          pSum += perceptualColorError(
            pr0,
            pg0,
            pb0,
            t10Rgba[idx],
            t10Rgba[idx + 1],
            t10Rgba[idx + 2],
          );
          dSum += perceptualColorError(sr0, sg0, sb0, pr0, pg0, pb0);
          count++;
        }
      }

      const stockMotion = count > 0 ? sSum / count : 0;
      const patchedMotion = count > 0 ? pSum / count : 0;
      const staticDiff = count > 0 ? dSum / count : 0;
      stockAllSum += stockMotion;
      patchedAllSum += patchedMotion;
      bandStockSum[band] += stockMotion;
      bandPatchedSum[band] += patchedMotion;
      bandTileCounts[band] += 1;

      const ratio = stockMotion > 1e-6 ? patchedMotion / stockMotion : 1.0;
      const cell: InternalMotionCell = {
        tx,
        ty,
        x: x0,
        y: y0,
        stockMotion: roundNum(stockMotion, 5),
        patchedMotion: roundNum(patchedMotion, 5),
        ratio: roundNum(ratio, 4),
        staticDiff,
        band,
      };
      tiles.push(cell);

      if (patchedMotion >= activeMotionThreshold) {
        activePatchedTiles++;
        bandActivePatched[band]++;
      }
      if (stockMotion >= activeMotionThreshold) {
        activeStockTiles++;
        bandActiveStock[band]++;
        const isSlowOrFrozen = patchedMotion < stockMotion * minTileMotionRatio;
        if (isSlowOrFrozen) {
          frozenPatchedTiles++;
        }
        if (staticDiff < maxStaticDriftForStationary) {
          stationaryActiveTiles++;
          if (isSlowOrFrozen && patchedMotion < deadTileMotionThreshold) {
            stationaryFrozenTiles++;
          }
        }
      }
    }
  }

  const totalTiles = Math.max(1, tiles.length);
  const stockMeanMotion = stockAllSum / totalTiles;
  const patchedMeanMotion = patchedAllSum / totalTiles;
  const motionRatio = activeStockTiles > 0 && stockAllSum > 1e-6 ? patchedAllSum / stockAllSum : 1.0;
  const activeTileRatio = activeStockTiles > 0 ? activePatchedTiles / activeStockTiles : 1.0;
  const frozenFraction = activeStockTiles > 0 ? frozenPatchedTiles / activeStockTiles : 0;
  const stationaryFrozenFraction =
    stationaryActiveTiles > 0 ? stationaryFrozenTiles / stationaryActiveTiles : 0;

  const bandResults: MotionBandResult[] = BAND_NAMES.map((name, b) => {
    const actS = bandActiveStock[b];
    const actP = bandActivePatched[b];
    const cnt = Math.max(1, bandTileCounts[b]);
    const sMean = bandStockSum[b] / cnt;
    const pMean = bandPatchedSum[b] / cnt;
    const actRatio = actS > 0 ? actP / actS : 1.0;
    const motRatio = actS > 0 && bandStockSum[b] > 1e-6 ? bandPatchedSum[b] / bandStockSum[b] : 1.0;
    const significant = activeStockTiles >= 16 && actS >= Math.max(4, Math.floor(activeStockTiles * 0.1));
    const bandPass = !significant || !(actRatio < minBandActiveTileRatio && motRatio < minBandMotionRatio);
    return {
      band: b,
      name,
      activeStockTiles: actS,
      activePatchedTiles: actP,
      activeTileRatio: roundNum(actRatio, 4),
      stockMeanMotion: roundNum(sMean, 5),
      patchedMeanMotion: roundNum(pMean, 5),
      motionRatio: roundNum(motRatio, 4),
      pass: bandPass,
    };
  });

  const regionResults: MotionRegionResult[] = [];
  for (const reg of opts.regions ?? []) {
    const inReg = tiles.filter(
      (t) =>
        t.x + tileSize > reg.x &&
        t.x < reg.x + reg.w &&
        t.y + tileSize > reg.y &&
        t.y < reg.y + reg.h,
    );
    const active = inReg.filter((t) => t.stockMotion >= activeMotionThreshold);
    const activeP = inReg.filter((t) => t.patchedMotion >= activeMotionThreshold);
    const frozen = active.filter((t) => t.patchedMotion < t.stockMotion * minTileMotionRatio);
    const statAct = active.filter((t) => t.staticDiff < maxStaticDriftForStationary);
    const statDead = statAct.filter(
      (t) => t.patchedMotion < t.stockMotion * minTileMotionRatio && t.patchedMotion < deadTileMotionThreshold,
    );
    const sSumReg = inReg.reduce((a, t) => a + t.stockMotion, 0);
    const pSumReg = inReg.reduce((a, t) => a + t.patchedMotion, 0);
    const sMean = inReg.length > 0 ? sSumReg / inReg.length : 0;
    const pMean = inReg.length > 0 ? pSumReg / inReg.length : 0;
    const rRatio = active.length > 0 && sSumReg > 1e-6 ? pSumReg / sSumReg : 1.0;
    const rActRatio = active.length > 0 ? activeP.length / active.length : 1.0;
    const rStatFrozen = statAct.length >= Math.max(2, Math.floor(active.length * 0.25))
      ? statDead.length / statAct.length > maxStationaryFrozenFraction
      : false;
    const rPass =
      active.length === 0 ||
      (rRatio >= minGlobalMotionRatio &&
        rRatio <= maxGlobalMotionRatio &&
        rActRatio >= minActiveTileRatio &&
        !rStatFrozen);
    regionResults.push({
      name: reg.name,
      activeStockTiles: active.length,
      frozenPatchedTiles: frozen.length,
      stockMeanMotion: roundNum(sMean, 5),
      patchedMeanMotion: roundNum(pMean, 5),
      ratio: roundNum(rRatio, 4),
      pass: rPass,
    });
  }

  const activeTiles = tiles.filter((t) => t.stockMotion >= activeMotionThreshold);
  const worstFrozenTiles: MotionTileCell[] = [...activeTiles]
    .sort((a, b) => a.ratio - b.ratio || b.stockMotion - a.stockMotion)
    .slice(0, topWorst)
    .map(({ tx, ty, x, y, stockMotion, patchedMotion, ratio }) => ({
      tx,
      ty,
      x,
      y,
      stockMotion,
      patchedMotion,
      ratio,
    }));

  const failures: string[] = [];
  if (activeStockTiles > 0) {
    if (motionRatio < minGlobalMotionRatio) {
      failures.push(
        `global motion ratio ${motionRatio.toFixed(3)} < ${minGlobalMotionRatio.toFixed(2)} (patched=${patchedMeanMotion.toFixed(4)} vs stock=${stockMeanMotion.toFixed(4)})`,
      );
    }
    if (motionRatio > maxGlobalMotionRatio) {
      failures.push(`global motion ratio ${motionRatio.toFixed(3)} > ${maxGlobalMotionRatio.toFixed(2)} (temporal flicker)`);
    }
    if (activeTileRatio < minActiveTileRatio) {
      failures.push(
        `active motion tiles collapsed (${activePatchedTiles}/${activeStockTiles} = ${(activeTileRatio * 100).toFixed(1)}% < ${(minActiveTileRatio * 100).toFixed(0)}%)`,
      );
    }
    const minStatCount = Math.max(4, Math.floor(activeStockTiles * 0.1));
    if (stationaryActiveTiles >= minStatCount && stationaryFrozenFraction > maxStationaryFrozenFraction) {
      failures.push(
        `${stationaryFrozenTiles}/${stationaryActiveTiles} stationary-geometry active tiles frozen (${(stationaryFrozenFraction * 100).toFixed(1)}% > ${(maxStationaryFrozenFraction * 100).toFixed(0)}%)`,
      );
    }
    for (const b of bandResults) {
      if (!b.pass) {
        failures.push(
          `band '${b.name}' frozen (active=${b.activePatchedTiles}/${b.activeStockTiles} [${(b.activeTileRatio * 100).toFixed(1)}%], motionRatio=${b.motionRatio.toFixed(3)})`,
        );
      }
    }
  }
  for (const r of regionResults) {
    if (!r.pass) {
      failures.push(
        `region '${r.name}' frozen (${r.frozenPatchedTiles}/${r.activeStockTiles} active tiles, ratio=${r.ratio.toFixed(3)})`,
      );
    }
  }

  const pass = failures.length === 0;
  const reason = pass
    ? activeStockTiles === 0
      ? "PASS: static probe (0 active stock motion tiles)"
      : `PASS: globalRatio=${motionRatio.toFixed(3)}, activeTiles=${activePatchedTiles}/${activeStockTiles} (${(activeTileRatio * 100).toFixed(1)}%), stationaryFrozen=${stationaryFrozenTiles}/${stationaryActiveTiles} (${(stationaryFrozenFraction * 100).toFixed(1)}%)`
    : `FAIL: ${failures.join("; ")}`;

  return {
    pass,
    width: w,
    height: h,
    tileSize,
    stockMeanMotion: roundNum(stockMeanMotion, 5),
    patchedMeanMotion: roundNum(patchedMeanMotion, 5),
    motionRatio: roundNum(motionRatio, 4),
    activeStockTiles,
    activePatchedTiles,
    activeTileRatio: roundNum(activeTileRatio, 4),
    frozenPatchedTiles,
    frozenFraction: roundNum(frozenFraction, 4),
    stationaryActiveTiles,
    stationaryFrozenTiles,
    stationaryFrozenFraction: roundNum(stationaryFrozenFraction, 4),
    bandResults,
    regionResults,
    worstFrozenTiles,
    reason,
  };
}

// ============================================================================
// 3. Layer-2 Trap Parser (`asa_client_prof.jsonl` & Invariant JSONL)
// ============================================================================

const TRAP_CODE_SET = new Set<string>(LAYER2_TRAP_CODES);

function isTrapCode(v: unknown): v is Layer2TrapCode {
  return typeof v === "string" && TRAP_CODE_SET.has(v);
}

/**
 * Parse Layer-2 runtime conservation & liveness traps from `asa_client_prof.jsonl`
 * (and optional runtime invariant JSONL file such as `.runs/runtime-invariants.jsonl` or `~/.4thwall-issues.jsonl`).
 */
export function parseLayer2Traps(
  profJsonlText: string,
  extraInvariantJsonlText = "",
): Layer2TrapParseResult {
  const traps: Layer2TrapRecord[] = [];
  const countsByCode: Record<string, number> = {};
  let windowsParsed = 0;
  let invariantLinesParsed = 0;

  const pushTrap = (rec: Layer2TrapRecord) => {
    traps.push(rec);
    countsByCode[rec.code] = (countsByCode[rec.code] ?? 0) + rec.count;
  };

  const scanText = (text: string, defaultSource: "invariant_jsonl" | "telemetry_window") => {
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

      // Case A: Direct Layer-2 invariant record emitted by invariants.rs or inline trap event.
      if (isTrapCode(obj.code)) {
        invariantLinesParsed++;
        pushTrap({
          code: obj.code,
          source: "invariant_jsonl",
          where: typeof obj.where === "string" ? obj.where : `asa-client-prof :: ${obj.code}`,
          why: typeof obj.why === "string" ? obj.why : String(obj.reason ?? obj.code),
          count: typeof obj.count === "number" && obj.count > 0 ? obj.count : 1,
          win: typeof obj.win === "number" ? obj.win : undefined,
          tSec: typeof obj.t_sec === "number" ? obj.t_sec : undefined,
          lineNumber: i + 1,
        });
        continue;
      }

      // Case B: Inline `traps` or `invariants` array embedded on a telemetry event.
      const nested = Array.isArray(obj.traps)
        ? obj.traps
        : Array.isArray(obj.invariants)
          ? obj.invariants
          : null;
      if (nested) {
        for (const item of nested) {
          if (item && typeof item === "object" && isTrapCode((item as Record<string, unknown>).code)) {
            const it = item as Record<string, unknown>;
            invariantLinesParsed++;
            pushTrap({
              code: it.code as Layer2TrapCode,
              source: "invariant_jsonl",
              where: typeof it.where === "string" ? it.where : `asa-client-prof :: ${it.code}`,
              why: typeof it.why === "string" ? it.why : String(it.reason ?? it.code),
              count: typeof it.count === "number" && it.count > 0 ? it.count : 1,
              win: typeof obj.win === "number" ? obj.win : undefined,
              tSec: typeof obj.t_sec === "number" ? obj.t_sec : undefined,
              lineNumber: i + 1,
            });
          }
        }
      }

      // Case C: Live telemetry `window` event from `asa_client_prof.jsonl` — derive conservation traps.
      if (obj.event === "window" && defaultSource === "telemetry_window") {
        windowsParsed++;
        const win = typeof obj.win === "number" ? obj.win : undefined;
        const tSec = typeof obj.t_sec === "number" ? obj.t_sec : undefined;
        const frameCounter = typeof obj.frame_counter === "number" ? obj.frame_counter : 0;

        // 1. ASSET_FALLBACK_BOUND via failed virtual .ucas indexed reads
        const vucasErrors = typeof obj.vucas_errors === "number" ? obj.vucas_errors : 0;
        if (vucasErrors > 0) {
          pushTrap({
            code: "ASSET_FALLBACK_BOUND",
            source: "telemetry_window",
            where: "asa-client-prof :: ASSET_FALLBACK_BOUND",
            why: `vucas_errors=${vucasErrors} in window ${win ?? "?"} (t=${tSec ?? "?"}s)`,
            count: vucasErrors,
            win,
            tSec,
            lineNumber: i + 1,
          });
        }

        // 2. STREAM_THRASH_OSCILLATION via top_hot_offsets refetch count > 2 inside one 5s window
        if (Array.isArray(obj.top_hot_offsets)) {
          for (const hot of obj.top_hot_offsets) {
            if (hot && typeof hot === "object") {
              const n = Number((hot as Record<string, unknown>).n ?? 0);
              if (Number.isFinite(n) && n > 2) {
                const off = String((hot as Record<string, unknown>).off ?? "0x0");
                const len = Number((hot as Record<string, unknown>).len ?? 0);
                pushTrap({
                  code: "STREAM_THRASH_OSCILLATION",
                  source: "telemetry_window",
                  where: "asa-client-prof :: STREAM_THRASH_OSCILLATION",
                  why: `chunk off=${off} len=${len} refetched ${n}x inside 5s window ${win ?? "?"}`,
                  count: 1,
                  win,
                  tSec,
                  lineNumber: i + 1,
                });
                break;
              }
            }
          }
        }

        // 3. NGX_DLSS_INIT_FAILED when dlss_lock is active past 100 frames and TSR ran instead of DLSS
        const hooksObj = obj.hooks && typeof obj.hooks === "object" ? (obj.hooks as Record<string, unknown>) : null;
        const dlssLock = hooksObj?.dlss_lock === true;
        const tsrPasses = typeof obj.tsr_passes === "number" ? obj.tsr_passes : 0;
        const dlssPasses = typeof obj.dlss_passes === "number" ? obj.dlss_passes : 0;
        if (dlssLock && frameCounter >= 100 && tsrPasses > 0 && dlssPasses === 0) {
          pushTrap({
            code: "NGX_DLSS_INIT_FAILED",
            source: "telemetry_window",
            where: "asa-client-prof :: NGX_DLSS_INIT_FAILED",
            why: `DLSS lock active but tsr_passes=${tsrPasses}, dlss_passes=0 at frame ${frameCounter}`,
            count: 1,
            win,
            tSec,
            lineNumber: i + 1,
          });
        }
      }
    }
  };

  scanText(profJsonlText, "telemetry_window");
  if (extraInvariantJsonlText.trim().length > 0) {
    scanText(extraInvariantJsonlText, "invariant_jsonl");
  }

  return {
    ok: traps.length === 0,
    traps,
    countsByCode,
    windowsParsed,
    invariantLinesParsed,
  };
}

// ============================================================================
// 4. OPT_REGISTRY Loader & O(log N) Automatic Culprit Bisection Driver
// ============================================================================

/** Canonical fallback mirror of `OPT_REGISTRY` (20 entries) synced with `opt_registry.rs`. */
export const DEFAULT_OPT_REGISTRY: readonly OptRegistryEntry[] = [
  { index: 0, id: "hooks.root", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["hooks"], deps: [], defaultEnabled: true },
  { index: 1, id: "cvar.tier0.io_cache", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["data", "iostore"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 2, id: "cvar.tier0.hzb", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["graphics", "visibility"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 3, id: "cvar.tier0.clouds_async", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["graphics", "clouds"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 4, id: "cvar.tier0.lumen_async", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["graphics", "lumen"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 5, id: "cvar.tier0.lumen_surface_cull", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["computations", "lumen"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 6, id: "cvar.tier0.vsm_hzb_and_cache", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["computations", "graphics", "vsm"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 7, id: "cvar.tier1.streaming_pool", tier: "Tier1", reloadScope: "HotToggle", subsystems: ["data", "vram"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 8, id: "cvar.tier1.bloom_async", tier: "Tier1", reloadScope: "HotToggle", subsystems: ["graphics", "postprocess"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 9, id: "cvar.tier1.lumen_feedback", tier: "Tier1", reloadScope: "HotToggle", subsystems: ["computations", "lumen"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 10, id: "cvar.tier1.anim_budget", tier: "Tier1", reloadScope: "HotToggle", subsystems: ["animations"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 11, id: "hook.vsm_sun_snap", tier: "Tier1", reloadScope: "HotToggle", subsystems: ["graphics", "vsm"], deps: ["hooks.root", "cvar.tier0.vsm_hzb_and_cache"], defaultEnabled: true },
  { index: 12, id: "hook.dlss_quality_lock", tier: "Tier2OptIn", reloadScope: "HotToggle", subsystems: ["graphics", "upscaler"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 13, id: "hook.fsr_frame_gen", tier: "Tier2OptIn", reloadScope: "HotToggle", subsystems: ["graphics", "upscaler"], deps: ["hooks.root"], defaultEnabled: false },
  { index: 14, id: "boot.mem_fixes", tier: "Tier0", reloadScope: "BootOnly", subsystems: ["memory", "boot"], deps: [], defaultEnabled: true },
  { index: 15, id: "boot.d3d12_tier0", tier: "Tier0", reloadScope: "BootOnly", subsystems: ["graphics", "d3d12", "vram"], deps: [], defaultEnabled: true },
  { index: 16, id: "boot.virtual_ucas", tier: "Tier0", reloadScope: "BootOnly", subsystems: ["data", "iostore"], deps: [], defaultEnabled: true },
  { index: 17, id: "hook.local_mp_compat", tier: "Tier2OptIn", reloadScope: "BootOnly", subsystems: ["net"], deps: [], defaultEnabled: false },
  { index: 18, id: "hook.vram_budget_hysteresis", tier: "Tier1", reloadScope: "HotToggle", subsystems: ["data", "vram"], deps: ["hooks.root", "cvar.tier1.streaming_pool"], defaultEnabled: true },
  { index: 19, id: "bridge.subsystem.renderer_3d", tier: "Tier2OptIn", reloadScope: "HotToggle", subsystems: ["renderer"], deps: [], defaultEnabled: false },
];

/**
 * Parse `OPT_REGISTRY` directly from `client/crates/asa-client-prof/src/opt_registry.rs`
 * so the TS bisector stays 100% synced with the Rust registry (single owner per fact).
 */
export function loadOptRegistryFromSource(rustPath: string = DEFAULT_OPT_REGISTRY_RS): OptRegistryEntry[] {
  if (!existsSync(rustPath)) {
    return DEFAULT_OPT_REGISTRY.map((e) => ({ ...e, subsystems: [...e.subsystems], deps: [...e.deps] }));
  }
  const src = readFileSync(rustPath, "utf8");

  // Map `ids::CONST_NAME` -> `"id.string"`
  const idMap = new Map<string, string>();
  const constRe = /pub\s+const\s+([A-Z0-9_]+)\s*:\s*&str\s*=\s*"([^"]+)"\s*;/g;
  let cm: RegExpExecArray | null;
  while ((cm = constRe.exec(src)) !== null) {
    idMap.set(cm[1], cm[2]);
  }

  // Non-literal ids: `pub const RENDERER_3D: &str = ark_ue_bridge::SubsystemId::Renderer3D.opt_id();`
  // Resolve via the `SubsystemId::opt_id()` match arms in ark-ue-bridge (`Self::Variant => "bridge.subsystem.…"`).
  const bridgeLibRs = path.resolve(
    path.dirname(rustPath),
    "..",
    "..",
    "..",
    "..",
    "crates",
    "ark-ue-bridge",
    "src",
    "lib.rs",
  );
  if (existsSync(bridgeLibRs)) {
    const bridgeOptIds = new Map<string, string>();
    const armRe = /Self::(\w+)\s*=>\s*"(bridge\.subsystem\.[^"]+)"/g;
    let am: RegExpExecArray | null;
    const bridgeSrc = readFileSync(bridgeLibRs, "utf8");
    while ((am = armRe.exec(bridgeSrc)) !== null) {
      bridgeOptIds.set(am[1], am[2]);
    }
    const exprConstRe =
      /pub\s+const\s+([A-Z0-9_]+)\s*:\s*&str\s*=\s*ark_ue_bridge::SubsystemId::(\w+)\.opt_id\(\)\s*;/g;
    let em: RegExpExecArray | null;
    while ((em = exprConstRe.exec(src)) !== null) {
      const resolved = bridgeOptIds.get(em[2]);
      if (resolved) idMap.set(em[1], resolved);
    }
  }

  const resolveId = (raw: string): string => {
    const trimmed = raw.trim();
    if (trimmed.startsWith("ids::")) {
      const key = trimmed.slice(5);
      return idMap.get(key) ?? key;
    }
    return trimmed.replace(/^"|"$/g, "");
  };

  const entries: OptRegistryEntry[] = [];
  const descRe =
    /OptDescriptor::new\(\s*([^,]+),\s*OptTier::(Tier0|Tier1|Tier2OptIn),\s*ReloadScope::(HotToggle|BootOnly),\s*&\[([^\]]*)\],\s*&\[([^\]]*)\],\s*(true|false),?\s*\)/g;
  let dm: RegExpExecArray | null;
  while ((dm = descRe.exec(src)) !== null) {
    const id = resolveId(dm[1]);
    const tier = dm[2] as OptTier;
    const reloadScope = dm[3] as ReloadScope;
    const subsystems = dm[4]
      .split(",")
      .map((s) => s.trim().replace(/^"|"$/g, ""))
      .filter(Boolean);
    const deps = dm[5]
      .split(",")
      .map((s) => resolveId(s))
      .filter(Boolean);
    const defaultEnabled = dm[6] === "true";
    entries.push({
      index: entries.length,
      id,
      tier,
      reloadScope,
      subsystems,
      deps,
      defaultEnabled,
    });
  }

  return entries.length > 0
    ? entries
    : DEFAULT_OPT_REGISTRY.map((e) => ({ ...e, subsystems: [...e.subsystems], deps: [...e.deps] }));
}

/**
 * Build the exact `ASA_OPT_BISECT_LO` / `ASA_OPT_BISECT_HI` / `ASA_OPT_BISECT_MASK` env overrides
 * for testing slice `[lo, hi)` over `registry`, automatically closing DAG prerequisite deps.
 */
export function buildBisectEnvForSlice(
  registry: readonly OptRegistryEntry[],
  lo: number,
  hi: number,
): { env: BisectEnvOverride; effectiveIds: string[] } {
  const byId = new Map<string, OptRegistryEntry>(registry.map((e) => [e.id, e]));
  const selected = new Set<number>();

  // Include indices in [lo, hi) plus `hooks.root` (index 0) and transitive deps so leaves can fire cleanly.
  const addWithDeps = (entry: OptRegistryEntry) => {
    if (selected.has(entry.index)) return;
    selected.add(entry.index);
    for (const depId of entry.deps) {
      const dep = byId.get(depId);
      if (dep) addWithDeps(dep);
    }
  };

  for (let i = Math.max(0, lo); i < Math.min(registry.length, hi); i++) {
    addWithDeps(registry[i]);
  }
  const root = byId.get("hooks.root");
  if (root) selected.add(root.index);

  let mask = 0n;
  const externalDeps: string[] = [];
  const effectiveIds: string[] = [];
  for (const entry of registry) {
    if (selected.has(entry.index)) {
      if (entry.index < 64) {
        mask |= 1n << BigInt(entry.index);
      }
      effectiveIds.push(entry.id);
      if ((entry.index < lo || entry.index >= hi) && entry.id !== "hooks.root") {
        externalDeps.push(entry.id);
      }
    }
  }

  const env: BisectEnvOverride = {
    ASA_ALL_OPTS: "1",
    ASA_OPT_BISECT_LO: String(lo),
    ASA_OPT_BISECT_HI: String(hi),
    ASA_OPT_BISECT_MASK: `0x${mask.toString(16)}`,
  };
  if (externalDeps.length > 0) {
    env.ASA_OPT_ENABLE = externalDeps.join(",");
  }

  return { env, effectiveIds };
}

/**
 * Pure `O(log N)` binary-search bisector driving `ASA_OPT_BISECT_LO`/`HI` slices over `OPT_REGISTRY`
 * to pinpoint any single culprit optimization in at most `ceil(log2 N)` steps (or `+1` if `verifyFullSet`).
 *
 * `evaluateSlice(trace)` returns `true` if the regression reproduces under that slice's env overrides.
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
  opts: {
    /** Optional subset of candidate indices to bisect (defaults to all entries in `registry`). */
    candidateIndices?: number[];
    /** If true, verifies the full candidate range fails before splitting (adds 1 evaluation). Default: false. */
    verifyFullSet?: boolean;
  } = {},
): Promise<BisectResult> {
  const indices =
    opts.candidateIndices && opts.candidateIndices.length > 0
      ? [...opts.candidateIndices].sort((a, b) => a - b)
      : registry.map((e) => e.index);

  if (indices.length === 0) {
    return {
      culprit: null,
      culpritIndex: null,
      steps: 0,
      maxBudget: 0,
      history: [],
      reason: "No candidate optimizations provided",
    };
  }

  const verifyFullSet = Boolean(opts.verifyFullSet);
  const maxBudget = Math.ceil(Math.log2(Math.max(1, indices.length))) + (verifyFullSet ? 1 : 0);
  const history: BisectStepTrace[] = [];

  const evalSubRange = async (posLo: number, posHi: number): Promise<boolean> => {
    const sliceIndices = indices.slice(posLo, posHi);
    const lo = sliceIndices[0];
    const hi = sliceIndices[sliceIndices.length - 1] + 1;
    const candidateIds = sliceIndices.map((idx) => registry[idx].id);
    const { env, effectiveIds } = buildBisectEnvForSlice(registry, lo, hi);
    const stepNum = history.length + 1;
    const reproduced = await evaluateSlice({
      step: stepNum,
      lo,
      hi,
      candidateIds,
      effectiveIds,
      env,
    });
    history.push({
      step: stepNum,
      lo,
      hi,
      candidateIds,
      effectiveIds,
      env,
      reproduced,
    });
    return reproduced;
  };

  if (verifyFullSet) {
    const fullRepro = await evalSubRange(0, indices.length);
    if (!fullRepro) {
      return {
        culprit: null,
        culpritIndex: null,
        steps: history.length,
        maxBudget,
        history,
        reason: "Regression did not reproduce with full candidate set enabled",
      };
    }
  }

  let lo = 0;
  let hi = indices.length;
  while (hi - lo > 1) {
    const mid = lo + Math.floor((hi - lo) / 2);
    const leftRepro = await evalSubRange(lo, mid);
    if (leftRepro) {
      hi = mid;
    } else {
      lo = mid;
    }
  }

  const culpritIdx = indices[lo];
  const culprit = registry[culpritIdx];
  return {
    culprit,
    culpritIndex: culpritIdx,
    steps: history.length,
    maxBudget,
    history,
    reason: `Isolated culprit #${culpritIdx} (${culprit.id}, ${culprit.tier}/${culprit.reloadScope}) in ${history.length} steps (budget <= ${maxBudget})`,
  };
}

/** Combine Layer-3 tile diff, motion-delta parity, and Layer-2 invariant traps into one gate verdict. */
export function evaluateParityGate(input: {
  tileDiff?: TileDiffResult | null;
  motionParity?: MotionParityResult | null;
  layer2Traps?: Layer2TrapParseResult | null;
  /** Live runs set this: a missing screenshot or trap log is a FAIL, never a silent pass. */
  requireEvidence?: boolean;
}): ParityGateVerdict {
  const failures: string[] = [];
  const tileDiff = input.tileDiff ?? null;
  const motionParity = input.motionParity ?? null;
  const layer2Traps = input.layer2Traps ?? null;

  if (input.requireEvidence) {
    if (!tileDiff) failures.push("tile-diff: no evidence (stock/patched screenshots missing or size mismatch)");
    if (!motionParity) failures.push("motion-parity: no evidence (T0/T10 screenshot pairs missing or size mismatch)");
    if (!layer2Traps) failures.push("layer2-traps: no evidence (profiler log missing)");
  }

  if (tileDiff && !tileDiff.pass) {
    failures.push(`tile-diff: ${tileDiff.reason}`);
  }
  if (motionParity && !motionParity.pass) {
    failures.push(`motion-parity: ${motionParity.reason}`);
  }
  if (layer2Traps && !layer2Traps.ok) {
    const summary = Object.entries(layer2Traps.countsByCode)
      .map(([k, v]) => `${k}x${v}`)
      .join(", ");
    failures.push(`layer2-traps (${layer2Traps.traps.length}): ${summary}`);
  }

  return {
    pass: failures.length === 0,
    tileDiff,
    motionParity,
    layer2Traps,
    failures,
  };
}

// ============================================================================
// 5. ABA Live Parity (Stock -> Patched -> Stock inside one session)
// ============================================================================

export interface AbaParityFrames {
  /** Stock frame before the switch to patched, and its +~0.6 s follow-up for motion. */
  stockA: DecodedRgbaImage | null;
  stockA10: DecodedRgbaImage | null;
  /** Patched frame (and +~0.6 s follow-up) captured right after the hot-reload settled. */
  patchedB: DecodedRgbaImage | null;
  patchedB10: DecodedRgbaImage | null;
  /** Stock frame again after switching back: same time gap on both sides of `patchedB`. */
  stockA2: DecodedRgbaImage | null;
}

export interface AbaParityResult {
  /** Stock-vs-stock self-noise floor measured across the full A -> A2 gap (2x the A -> B gap). */
  noiseFloor: StockNoiseFloor | null;
  stockVsPatched: TileDiffResult | null;
  patchedVsStockAfter: TileDiffResult | null;
  verdict: ParityGateVerdict;
}

function sameSize(...imgs: Array<DecodedRgbaImage | null>): boolean {
  const first = imgs[0];
  if (!first) return false;
  return imgs.every((i) => i !== null && i.width === first.width && i.height === first.height);
}

/**
 * Time-matched Layer-3 gate. The world keeps moving (sun, clouds, wind), so the stock-vs-stock floor must
 * span at least as much time as the stock-vs-patched comparison. With frames captured A -> B -> A2 at
 * equal gaps, the floor comes from A vs A2 (twice the gap) and the patched frame must sit inside it
 * against BOTH neighbours. Missing or mismatched frames FAIL (no silent pass).
 */
export function evaluateAbaParity(
  frames: AbaParityFrames,
  layer2Traps: Layer2TrapParseResult | null,
): AbaParityResult {
  const { stockA, stockA10, patchedB, patchedB10, stockA2 } = frames;
  let noiseFloor: StockNoiseFloor | null = null;
  let stockVsPatched: TileDiffResult | null = null;
  let patchedVsStockAfter: TileDiffResult | null = null;
  let motionParity: MotionParityResult | null = null;

  if (sameSize(stockA, patchedB, stockA2)) {
    const w = stockA!.width;
    const h = stockA!.height;
    noiseFloor = calibrateStockNoiseFloor(stockA!.rgba, stockA2!.rgba, w, h);
    stockVsPatched = computeTileDiff(stockA!.rgba, patchedB!.rgba, w, h, { stockNoiseFloor: noiseFloor });
    patchedVsStockAfter = computeTileDiff(patchedB!.rgba, stockA2!.rgba, w, h, { stockNoiseFloor: noiseFloor });
  }
  if (sameSize(stockA, stockA10, patchedB, patchedB10)) {
    motionParity = computeMotionParity(
      patchedB!.rgba,
      patchedB10!.rgba,
      stockA!.rgba,
      stockA10!.rgba,
      stockA!.width,
      stockA!.height,
    );
  }

  // Report the worse of the two neighbour comparisons as the gate's tile diff.
  let tileDiff: TileDiffResult | null = null;
  if (stockVsPatched && patchedVsStockAfter) {
    if (!stockVsPatched.pass) tileDiff = stockVsPatched;
    else if (!patchedVsStockAfter.pass) tileDiff = patchedVsStockAfter;
    else tileDiff = stockVsPatched.worstTileError >= patchedVsStockAfter.worstTileError ? stockVsPatched : patchedVsStockAfter;
  }

  const verdict = evaluateParityGate({ tileDiff, motionParity, layer2Traps, requireEvidence: true });
  return { noiseFloor, stockVsPatched, patchedVsStockAfter, verdict };
}

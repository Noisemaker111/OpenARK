// parity.ts — Shared tile-diff / noise-floor / motion-parity core for the ASA/ASE parity oracles
// (extracted from asa-render/tools/parity-oracle.ts; ASE twin shared these algorithms).
// computeMotionParityCore takes an explicit `variant`: "asa" keeps the stationary-geometry + band
// conservation gates and messages; "ase" keeps the frozen-fraction gate, defaults and messages.
import {
  perceptualColorError, roundNum, sortedPercentile, validateRgbaDimensions,
  type DecodedRgbaImage, type RgbaBuffer,
} from "./parity-png.ts";
export type { DecodedRgbaImage, RgbaBuffer };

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

export function computeMotionParityCore(
  t0Rgba: RgbaBuffer,
  t10Rgba: RgbaBuffer,
  stockT0: RgbaBuffer,
  stockT10: RgbaBuffer,
  w: number,
  h: number,
  opts: MotionParityOptions & { variant?: "asa" | "ase" } = {},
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
  let stockActiveSum = 0;
  let patchedActiveSum = 0;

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
        stockActiveSum += stockMotion;
        patchedActiveSum += patchedMotion;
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

  if (opts.variant === "ase") {
    const maxFrozenTileFraction = opts.maxFrozenTileFraction ?? 0.15;
    const total = Math.max(1, tiles.length);
    const aseStockMeanMotion = activeStockTiles > 0 ? stockActiveSum / activeStockTiles : stockAllSum / total;
    const asePatchedMeanMotion = activeStockTiles > 0 ? patchedActiveSum / activeStockTiles : patchedAllSum / total;
    const aseMotionRatio = activeStockTiles > 0 && aseStockMeanMotion > 1e-6 ? asePatchedMeanMotion / aseStockMeanMotion : 1.0;
    const aseFrozenFraction = activeStockTiles > 0 ? frozenPatchedTiles / activeStockTiles : 0;
    const aseRegionResults: MotionRegionResult[] = (opts.regions ?? []).map((reg) => {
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
    const aseWorstFrozenTiles: MotionTileCell[] = tiles
      .filter((t) => t.stockMotion >= activeMotionThreshold)
      .sort((a, b) => a.ratio - b.ratio || b.stockMotion - a.stockMotion)
      .slice(0, topWorst)
      .map(({ tx, ty, x, y, stockMotion, patchedMotion, ratio }) => ({ tx, ty, x, y, stockMotion, patchedMotion, ratio }));
    const failures: string[] = [];
    if (activeStockTiles > 0) {
      if (aseMotionRatio < minGlobalMotionRatio) {
        failures.push(
          `motion ratio ${aseMotionRatio.toFixed(3)} < ${minGlobalMotionRatio.toFixed(2)} (patched=${asePatchedMeanMotion.toFixed(4)} vs stock=${aseStockMeanMotion.toFixed(4)})`,
        );
      }
      if (aseMotionRatio > maxGlobalMotionRatio) {
        failures.push(`motion ratio ${aseMotionRatio.toFixed(3)} > ${maxGlobalMotionRatio.toFixed(2)} (temporal flicker)`);
      }
      if (aseFrozenFraction > maxFrozenTileFraction) {
        failures.push(
          `${frozenPatchedTiles}/${activeStockTiles} active motion tiles frozen (${(aseFrozenFraction * 100).toFixed(1)}% > ${(maxFrozenTileFraction * 100).toFixed(0)}%)`,
        );
      }
    }
    for (const r of aseRegionResults) {
      if (!r.pass) failures.push(`region '${r.name}' frozen (${r.frozenPatchedTiles}/${r.activeStockTiles} active tiles, ratio=${r.ratio.toFixed(3)})`);
    }
    const pass = failures.length === 0;
    return {
      pass,
      width: w,
      height: h,
      tileSize,
      stockMeanMotion: roundNum(aseStockMeanMotion),
      patchedMeanMotion: roundNum(asePatchedMeanMotion),
      motionRatio: roundNum(aseMotionRatio, 4),
      activeStockTiles,
      frozenPatchedTiles,
      frozenFraction: roundNum(aseFrozenFraction, 4),
      regionResults: aseRegionResults,
      worstFrozenTiles: aseWorstFrozenTiles,
      reason: pass
        ? activeStockTiles === 0
          ? "PASS: static probe (0 active stock motion tiles)"
          : `PASS: motion ratio=${aseMotionRatio.toFixed(3)}, frozen=${frozenPatchedTiles}/${activeStockTiles} (${(aseFrozenFraction * 100).toFixed(1)}%)`
        : `FAIL: ${failures.join("; ")}`,
    } as unknown as MotionParityResult;
  }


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

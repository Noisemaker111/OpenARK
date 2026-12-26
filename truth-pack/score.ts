#!/usr/bin/env bun
/**
 * OpenARK Client Truth Pack Scorer
 *
 * Scores `blood-ark-client` offline against ground truth deterministically extracted from
 * raw pure-stock `ShooterGame.exe` RenderDoc D3D11 captures (.rdc -> .zip.xml + .zip)
 * and simultaneous live engine state (scenes.jsonl) across public AND held-out scenes.
 *
 * ZERO padding / ZERO repeats:
 *   - Render targets (13) and UE4 render passes (25) are scored ONCE across the entire pipeline
 *     (passing only if ALL scenes where stock uses them match).
 *   - Global tonemap constants (sat, vignette, dirt, bloom_int) are scored ONCE across all scenes.
 *   - Scene-varying cbuffer lighting/SH/film-toe and scene geometry are scored per distinct scene.
 *   - Held-out scenes live outside git (SHA-256 locked in stock_ark_client.json) and emit opaque
 *     IDs (`heldout.s0.*`) with ZERO expected-value leakage even under `--why`.
 *
 * EXPLICIT LENIENCIES (exact matching everywhere else):
 *   1. fp32 decimal rounding: tonemap sat/vignette/dirt/film curve <= 0.002, bloom <= 0.01
 *   2. sun_dir: cosine >= 0.999 (~2.5 deg) — live game clock advances 1-2 s before RenderDoc trigger
 *   3. sun_radiance_rgb: rel 5% or abs 0.5 — live game clock tick between SetTimeOfDay and trigger
 *   4. sky_sh_r/g/b L0 & L1: abs 0.05 — TrueSky dynamic cloud drift between stock frames
 *   5. scene_geometry draw/tri/instance floors: 15% of stock base pass / 10% of stock shadow &
 *      instanced draws (offline `slice` renders 280 m radius vs stock full-map streaming)
 *   6. cross_scene invariants: directional & order-of-magnitude physical deltas across scenes
 *   7. pixel-level stock reference gate (64x36 box-filtered RGB vs captured stock `*-frames.png`):
 *      - master anti-spoof gate: gridVar >= 16, horizNcc (row-demeaned 2D horizontal correlation) >= 0.12,
 *        max(lumaNcc, rgbNcc) >= 0.05, rgbMae <= 100
 *      - visual_parity features: lumaNcc >= 0.50, rgbMae <= 45 (dynamic foliage/clouds/exposure)
 *
 * Usage:
 *   bun truth-pack/score.ts                  score current checkout (cached by source tree + pack hash)
 *   bun truth-pack/score.ts --no-cache       force fresh offline replay of all scenes
 *   bun truth-pack/score.ts --json           one-line JSON output by family, for HQ
 *   bun truth-pack/score.ts --why <filter>   show passing/failing details (held-out values stay redacted)
 *   bun truth-pack/score.ts --base <commit>  refuse (exit 1) any feature passing on <commit> that fails now
 *   bun truth-pack/score.ts --probe-exe <p>  score an explicit executable (no cache)
 *   bun truth-pack/score.ts --verify-stubs   prove do-nothing, black, flat-bands, and 32x18 stubs all score 0
 *   bun truth-pack/score.ts --verify-raw     verify raw .rdc/.zip.xml files on disk match recorded SHA-256 hashes
 */
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import zlib from "node:zlib";
import { spawnSync } from "node:child_process";

interface FeatureResult {
  id: string;
  family: string;
  pass: boolean;
  detail: string;
  why?: string;
}

interface ScoreOutput {
  matched: number;
  total: number;
  families: Record<string, { matched: number; total: number }>;
  features: FeatureResult[];
}

interface PngIntegrity {
  ok: boolean;
  reason: string;
  width: number;
  height: number;
  meanLuma: number;
  lumaVariance: number;
  meanGradX: number;
  meanGradY: number;
  nonZeroGradXFrac: number;
  blueOverRed: number;
  grid64x36: Uint8Array | null;
  gridVar: number;
}

interface PixelTileDiag {
  label: string;
  pxBox: string;
  mae: number;
  corrResid: number;
  lumaDelta: number;
  candRgb: [number, number, number];
  stockRgb: [number, number, number];
}

interface PixelDiag {
  candMeanRgb: [number, number, number];
  stockMeanRgb: [number, number, number];
  candMeanLuma: number;
  stockMeanLuma: number;
  channelMae: [number, number, number];
  channelBias: [number, number, number];
  worstChannel: "R" | "G" | "B";
  bands: {
    top: { mae: number; dL: number };
    mid: { mae: number; dL: number };
    bot: { mae: number; dL: number };
  };
  worstMaeTile: PixelTileDiag;
  secondMaeTile: PixelTileDiag;
  worstCorrTile: PixelTileDiag;
}

interface PixelMatchResult {
  ok: boolean;
  reason: string;
  lumaNcc: number;
  rgbNcc: number;
  horizNcc: number;
  gradXNcc: number;
  rgbMae: number;
  diag: PixelDiag | null;
}

interface SceneRunResult {
  name: string;
  rc: number;
  gpu: Record<string, any> | null;
  png: PngIntegrity;
  pixelMatch: PixelMatchResult;
  stdout: string;
  handwrittenCount: number;
  wgpuErrors: number;
  cullStats: Record<string, number>;
  sliceStats: Record<string, number>;
  hasUmgHud: boolean;
  hasUmgInv: boolean;
  umgQuads: number;
}

const ROOT = path.resolve(import.meta.dir, "..");
const REC_PATH = path.join(ROOT, "truth-pack", "recordings", "stock_ark_client.json");
const STORE = path.join(os.homedir(), ".cache", "openark-client-truth");
const CLIENT_SRC_ROOT = "blood-ark-client";
const PERSISTENT_SLICE_CACHE =
  process.platform === "win32"
    ? path.join(os.homedir(), "AppData", "Local", "OpenARK", "slice-cache")
    : path.join(os.homedir(), ".cache", "openark", "slice-cache");

function expandHome(p: string): string {
  if (p.startsWith("~/") || p.startsWith("~\\")) return path.join(os.homedir(), p.slice(2));
  return p;
}

function sha256(buf: Buffer | Uint8Array | string): string {
  return crypto.createHash("sha256").update(buf).digest("hex");
}

function sha256File(filePath: string): string {
  const hash = crypto.createHash("sha256");
  const fd = fs.openSync(filePath, "r");
  const buf = Buffer.allocUnsafe(8 * 1024 * 1024);
  try {
    for (;;) {
      const n = fs.readSync(fd, buf, 0, buf.length, null);
      if (n <= 0) break;
      hash.update(n === buf.length ? buf : buf.subarray(0, n));
    }
  } finally {
    fs.closeSync(fd);
  }
  return hash.digest("hex");
}

function runGit(args: string[]): string {
  const r = spawnSync("git", args, { cwd: ROOT, encoding: "utf8", windowsHide: true, maxBuffer: 32 * 1024 * 1024 });
  if (r.status !== 0) throw new Error(`git ${args.slice(0, 3).join(" ")} failed: ${r.stderr || r.stdout}`);
  return r.stdout;
}

/** Pure-TS PNG decoder & anti-fake integrity validator (rejects missing, wrong-res, black, flat-band, or 32x18 PNGs). */
function inspectRenderedPng(pngPath: string, expectedW: number, expectedH: number): PngIntegrity {
  const fail = (reason: string, width = 0, height = 0): PngIntegrity => ({
    ok: false,
    reason,
    width,
    height,
    meanLuma: 0,
    lumaVariance: 0,
    meanGradX: 0,
    meanGradY: 0,
    nonZeroGradXFrac: 0,
    blueOverRed: 0,
    grid64x36: null,
    gridVar: 0,
  });
  if (!fs.existsSync(pngPath)) return fail("png_missing");
  const raw = fs.readFileSync(pngPath);
  if (raw.length < 33 || raw.readUInt32BE(0) !== 0x89504e47 || raw.readUInt32BE(4) !== 0x0d0a1a0a) {
    return fail("invalid_png_signature");
  }

  let width = 0;
  let height = 0;
  let bitDepth = 0;
  let colorType = 0;
  const idatParts: Buffer[] = [];
  let off = 8;
  while (off + 12 <= raw.length) {
    const len = raw.readUInt32BE(off);
    const type = raw.subarray(off + 4, off + 8).toString("ascii");
    const dataStart = off + 8;
    const dataEnd = dataStart + len;
    if (dataEnd + 4 > raw.length) break;
    if (type === "IHDR" && len >= 13) {
      width = raw.readUInt32BE(dataStart);
      height = raw.readUInt32BE(dataStart + 4);
      bitDepth = raw[dataStart + 8];
      colorType = raw[dataStart + 9];
    } else if (type === "IDAT") {
      idatParts.push(raw.subarray(dataStart, dataEnd));
    } else if (type === "IEND") {
      break;
    }
    off = dataEnd + 4;
  }

  if (width !== expectedW || height !== expectedH) {
    return fail(`wrong_resolution_${width}x${height}_expected_${expectedW}x${expectedH}`, width, height);
  }
  if (bitDepth !== 8 || ![0, 2, 6].includes(colorType)) {
    return fail(`unsupported_png_format_bd${bitDepth}_ct${colorType}`, width, height);
  }

  let inflated: Buffer;
  try {
    inflated = zlib.inflateSync(Buffer.concat(idatParts));
  } catch {
    return fail("png_inflate_failed", width, height);
  }

  const bpp = colorType === 6 ? 4 : colorType === 2 ? 3 : 1;
  const stride = width * bpp;
  if (inflated.length < height * (stride + 1)) {
    return fail("png_truncated_scanlines", width, height);
  }

  const prev = new Uint8Array(stride);
  const curr = new Uint8Array(stride);
  const step = 8;
  const gw = Math.floor(width / step);
  const gh = Math.floor(height / step);
  const lumaGrid = new Float32Array(gw * gh);
  const GW = 64, GH = 36;
  const accR = new Float64Array(GW * GH);
  const accG = new Float64Array(GW * GH);
  const accB = new Float64Array(GW * GH);
  const cnt = new Uint32Array(GW * GH);
  let sumR = 0;
  let sumB = 0;
  let sumL = 0;
  let sumL2 = 0;
  let samples = 0;

  const paeth = (a: number, b: number, c: number) => {
    const p = a + b - c;
    const pa = Math.abs(p - a);
    const pb = Math.abs(p - b);
    const pc = Math.abs(p - c);
    return pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
  };

  for (let y = 0; y < height; y++) {
    const rowStart = y * (stride + 1);
    const ftype = inflated[rowStart];
    for (let i = 0; i < stride; i++) {
      const x = inflated[rowStart + 1 + i];
      const a = i >= bpp ? curr[i - bpp] : 0;
      const b = prev[i];
      const c = i >= bpp ? prev[i - bpp] : 0;
      let v = x;
      if (ftype === 1) v = (x + a) & 0xff;
      else if (ftype === 2) v = (x + b) & 0xff;
      else if (ftype === 3) v = (x + ((a + b) >> 1)) & 0xff;
      else if (ftype === 4) v = (x + paeth(a, b, c)) & 0xff;
      curr[i] = v;
    }
    const gy64 = Math.min(GH - 1, Math.floor((y * GH) / height));
    for (let x = 0; x < width; x += 2) {
      const gx64 = Math.min(GW - 1, Math.floor((x * GW) / width));
      const idx = gy64 * GW + gx64;
      const px = x * bpp;
      accR[idx] += curr[px];
      accG[idx] += bpp >= 3 ? curr[px + 1] : curr[px];
      accB[idx] += bpp >= 3 ? curr[px + 2] : curr[px];
      cnt[idx]++;
    }
    if (y % step === 0 && y / step < gh) {
      const gy = y / step;
      for (let gx = 0; gx < gw; gx++) {
        const px = gx * step * bpp;
        const r = curr[px];
        const g = bpp >= 3 ? curr[px + 1] : r;
        const b = bpp >= 3 ? curr[px + 2] : r;
        const l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        lumaGrid[gy * gw + gx] = l;
        sumL += l;
        sumL2 += l * l;
        sumR += r;
        sumB += b;
        samples++;
      }
    }
    prev.set(curr);
  }

  const meanLuma = samples > 0 ? sumL / samples : 0;
  const lumaVariance = samples > 0 ? Math.max(0, sumL2 / samples - meanLuma * meanLuma) : 0;

  let sumGx = 0;
  let sumGy = 0;
  let nzGx = 0;
  let edgeCount = 0;
  for (let gy = 0; gy < gh - 1; gy++) {
    for (let gx = 0; gx < gw - 1; gx++) {
      const l0 = lumaGrid[gy * gw + gx];
      const dx = Math.abs(lumaGrid[gy * gw + gx + 1] - l0);
      const dy = Math.abs(lumaGrid[(gy + 1) * gw + gx] - l0);
      sumGx += dx;
      sumGy += dy;
      if (dx >= 1.5) nzGx++;
      edgeCount++;
    }
  }
  const meanGradX = edgeCount > 0 ? sumGx / edgeCount : 0;
  const meanGradY = edgeCount > 0 ? sumGy / edgeCount : 0;
  const nonZeroGradXFrac = edgeCount > 0 ? nzGx / edgeCount : 0;
  const blueOverRed = sumR > 1 ? sumB / sumR : 0;

  const grid64x36 = new Uint8Array(GW * GH * 3);
  let gSumL = 0, gSumL2 = 0;
  for (let i = 0; i < GW * GH; i++) {
    const n = cnt[i] || 1;
    const r = Math.round(accR[i] / n), g = Math.round(accG[i] / n), b = Math.round(accB[i] / n);
    grid64x36[i * 3] = r; grid64x36[i * 3 + 1] = g; grid64x36[i * 3 + 2] = b;
    const l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    gSumL += l; gSumL2 += l * l;
  }
  const gMean = gSumL / (GW * GH);
  const gridVar = Math.max(0, gSumL2 / (GW * GH) - gMean * gMean);

  if (lumaVariance < 16.0) {
    return { ok: false, reason: `flat_or_black_screen_var_${lumaVariance.toFixed(2)}`, width, height, meanLuma, lumaVariance, meanGradX, meanGradY, nonZeroGradXFrac, blueOverRed, grid64x36, gridVar };
  }
  if (gridVar < 16.0) {
    return { ok: false, reason: `high_freq_synthetic_or_checkerboard_gvar_${gridVar.toFixed(2)}`, width, height, meanLuma, lumaVariance, meanGradX, meanGradY, nonZeroGradXFrac, blueOverRed, grid64x36, gridVar };
  }
  if (meanGradX < 1.0 || nonZeroGradXFrac < 0.05) {
    return { ok: false, reason: `flat_horizontal_bands_gx_${meanGradX.toFixed(2)}_nz_${nonZeroGradXFrac.toFixed(3)}`, width, height, meanLuma, lumaVariance, meanGradX, meanGradY, nonZeroGradXFrac, blueOverRed, grid64x36, gridVar };
  }
  if (meanGradY < 1.0) {
    return { ok: false, reason: `flat_vertical_bands_gy_${meanGradY.toFixed(2)}`, width, height, meanLuma, lumaVariance, meanGradX, meanGradY, nonZeroGradXFrac, blueOverRed, grid64x36, gridVar };
  }
  return { ok: true, reason: "ok", width, height, meanLuma, lumaVariance, meanGradX, meanGradY, nonZeroGradXFrac, blueOverRed, grid64x36, gridVar };
}

function comparePixelGrids(png: PngIntegrity, pixelRef: any): PixelMatchResult {
  if (!png.ok || !png.grid64x36) return { ok: false, reason: png.reason, lumaNcc: 0, rgbNcc: 0, horizNcc: 0, gradXNcc: 0, rgbMae: 255, diag: null };
  if (!pixelRef?.rgb_b64) return { ok: false, reason: "stock_pixel_ref_missing", lumaNcc: 0, rgbNcc: 0, horizNcc: 0, gradXNcc: 0, rgbMae: 255, diag: null };
  const ref = Buffer.from(pixelRef.rgb_b64, "base64");
  const cli = png.grid64x36;
  if (ref.length !== cli.length) return { ok: false, reason: "pixel_grid_size_mismatch", lumaNcc: 0, rgbNcc: 0, horizNcc: 0, gradXNcc: 0, rgbMae: 255, diag: null };

  const GW = 64, GH = 36;
  const n = cli.length / 3;
  const la = new Float64Array(n), lb = new Float64Array(n);
  let sa = 0, sb = 0, mae = 0, sumCA = 0, sumCB = 0;
  let sumRa = 0, sumGa = 0, sumBa = 0, sumRb = 0, sumGb = 0, sumBb = 0;
  let maeR = 0, maeG = 0, maeB = 0;
  for (let i = 0; i < n; i++) {
    const ra = cli[i * 3], ga = cli[i * 3 + 1], ba = cli[i * 3 + 2];
    const rb = ref[i * 3], gb = ref[i * 3 + 1], bb = ref[i * 3 + 2];
    const dr = Math.abs(ra - rb), dg = Math.abs(ga - gb), db = Math.abs(ba - bb);
    mae += dr + dg + db;
    maeR += dr; maeG += dg; maeB += db;
    sumRa += ra; sumGa += ga; sumBa += ba;
    sumRb += rb; sumGb += gb; sumBb += bb;
    sumCA += ra + ga + ba;
    sumCB += rb + gb + bb;
    la[i] = 0.2126 * ra + 0.7152 * ga + 0.0722 * ba;
    lb[i] = 0.2126 * rb + 0.7152 * gb + 0.0722 * bb;
    sa += la[i];
    sb += lb[i];
  }
  const ma = sa / n, mb = sb / n;
  let covL = 0, vaL = 0, vbL = 0;
  for (let i = 0; i < n; i++) {
    const da = la[i] - ma, db = lb[i] - mb;
    covL += da * db; vaL += da * da; vbL += db * db;
  }
  const lumaNcc = vaL > 1e-6 && vbL > 1e-6 ? covL / Math.sqrt(vaL * vbL) : 0;

  const mca = sumCA / cli.length, mcb = sumCB / cli.length;
  let covC = 0, vaC = 0, vbC = 0;
  for (let i = 0; i < cli.length; i++) {
    const da = cli[i] - mca, db = ref[i] - mcb;
    covC += da * db; vaC += da * da; vbC += db * db;
  }
  const rgbNcc = vaC > 1e-6 && vbC > 1e-6 ? covC / Math.sqrt(vaC * vbC) : 0;
  const rgbMae = mae / cli.length;

  // Row-demeaned 2D horizontal structural NCC (defeats any 1D vertical sky/ground gradient + noise spoof!)
  let covH = 0, vaH = 0, vbH = 0;
  let covGx = 0, vaGx = 0, vbGx = 0;
  for (let y = 0; y < GH; y++) {
    let rma = 0, rmb = 0;
    for (let x = 0; x < GW; x++) {
      rma += la[y * GW + x];
      rmb += lb[y * GW + x];
    }
    rma /= GW;
    rmb /= GW;
    for (let x = 0; x < GW; x++) {
      const da = la[y * GW + x] - rma, db = lb[y * GW + x] - rmb;
      covH += da * db; vaH += da * da; vbH += db * db;
    }
    for (let x = 0; x < GW - 1; x++) {
      const ga = la[y * GW + x + 1] - la[y * GW + x];
      const gb = lb[y * GW + x + 1] - lb[y * GW + x];
      covGx += ga * gb; vaGx += ga * ga; vbGx += gb * gb;
    }
  }
  const horizNcc = vaH > 1e-6 && vbH > 1e-6 ? covH / Math.sqrt(vaH * vbH) : 0;
  const gradXNcc = vaGx > 1e-6 && vbGx > 1e-6 ? covGx / Math.sqrt(vaGx * vbGx) : 0;

  // Spatial 4x3 macro-tile + 3-band + per-channel diagnostics (<0.2ms on 64x36 grid)
  const r1 = (v: number) => Number(v.toFixed(1));
  const rowNames = ["top", "mid", "bot"] as const;
  const colNames = ["left", "mid-left", "mid-right", "right"] as const;
  const imgW = png.width || 1920, imgH = png.height || 1080;
  const tiles: PixelTileDiag[] = [];
  const bandStats = [
    { mae: 0, dL: 0, cnt: 0 },
    { mae: 0, dL: 0, cnt: 0 },
    { mae: 0, dL: 0, cnt: 0 },
  ];
  const tileW = GW / 4, tileH = GH / 3; // 16 x 12 cells each
  for (let tr = 0; tr < 3; tr++) {
    for (let tc = 0; tc < 4; tc++) {
      let tMae = 0, tCorr = 0, tRa = 0, tGa = 0, tBa = 0, tRb = 0, tGb = 0, tBb = 0, tLa = 0, tLb = 0, cnt = 0;
      const y0 = tr * tileH, y1 = (tr + 1) * tileH;
      const x0 = tc * tileW, x1 = (tc + 1) * tileW;
      for (let y = y0; y < y1; y++) {
        for (let x = x0; x < x1; x++) {
          const i = y * GW + x;
          const ra = cli[i * 3], ga = cli[i * 3 + 1], ba = cli[i * 3 + 2];
          const rb = ref[i * 3], gb = ref[i * 3 + 1], bb = ref[i * 3 + 2];
          const pxMae = (Math.abs(ra - rb) + Math.abs(ga - gb) + Math.abs(ba - bb)) / 3;
          tMae += pxMae;
          tCorr += Math.abs((la[i] - ma) - (lb[i] - mb));
          tRa += ra; tGa += ga; tBa += ba;
          tRb += rb; tGb += gb; tBb += bb;
          tLa += la[i]; tLb += lb[i];
          cnt++;
        }
      }
      bandStats[tr].mae += tMae;
      bandStats[tr].dL += tLa - tLb;
      bandStats[tr].cnt += cnt;
      const px0 = Math.round((x0 / GW) * imgW), px1 = Math.round((x1 / GW) * imgW);
      const py0 = Math.round((y0 / GH) * imgH), py1 = Math.round((y1 / GH) * imgH);
      tiles.push({
        label: `${rowNames[tr]}-${colNames[tc]}`,
        pxBox: `x=${px0}..${px1},y=${py0}..${py1}`,
        mae: r1(tMae / cnt),
        corrResid: r1(tCorr / cnt),
        lumaDelta: r1((tLa - tLb) / cnt),
        candRgb: [Math.round(tRa / cnt), Math.round(tGa / cnt), Math.round(tBa / cnt)],
        stockRgb: [Math.round(tRb / cnt), Math.round(tGb / cnt), Math.round(tBb / cnt)],
      });
    }
  }
  const byMae = [...tiles].sort((a, b) => b.mae - a.mae);
  const byCorr = [...tiles].sort((a, b) => b.corrResid - a.corrResid);
  const cMae: [number, number, number] = [r1(maeR / n), r1(maeG / n), r1(maeB / n)];
  const cBias: [number, number, number] = [r1((sumRa - sumRb) / n), r1((sumGa - sumGb) / n), r1((sumBa - sumBb) / n)];
  const worstChannel: "R" | "G" | "B" = cMae[0] >= cMae[1] && cMae[0] >= cMae[2] ? "R" : cMae[1] >= cMae[2] ? "G" : "B";
  const diag: PixelDiag = {
    candMeanRgb: [r1(sumRa / n), r1(sumGa / n), r1(sumBa / n)],
    stockMeanRgb: [r1(sumRb / n), r1(sumGb / n), r1(sumBb / n)],
    candMeanLuma: r1(ma),
    stockMeanLuma: r1(mb),
    channelMae: cMae,
    channelBias: cBias,
    worstChannel,
    bands: {
      top: { mae: r1(bandStats[0].mae / bandStats[0].cnt), dL: r1(bandStats[0].dL / bandStats[0].cnt) },
      mid: { mae: r1(bandStats[1].mae / bandStats[1].cnt), dL: r1(bandStats[1].dL / bandStats[1].cnt) },
      bot: { mae: r1(bandStats[2].mae / bandStats[2].cnt), dL: r1(bandStats[2].dL / bandStats[2].cnt) },
    },
    worstMaeTile: byMae[0],
    secondMaeTile: byMae[1],
    worstCorrTile: byCorr[0],
  };

  const bestNcc = Math.max(lumaNcc, rgbNcc);
  if (horizNcc < 0.12 || bestNcc < 0.05 || rgbMae > 100.0) {
    return {
      ok: false,
      reason: `pixel_mismatch_hNcc_${horizNcc.toFixed(3)}_ncc_${lumaNcc.toFixed(3)}_mae_${rgbMae.toFixed(1)}`,
      lumaNcc,
      rgbNcc,
      horizNcc,
      gradXNcc,
      rgbMae,
      diag,
    };
  }
  return { ok: true, reason: "ok", lumaNcc, rgbNcc, horizNcc, gradXNcc, rgbMae, diag };
}

function parseKeyValNumbers(line: string): Record<string, number> {
  const out: Record<string, number> = {};
  for (const m of line.matchAll(/([a-zA-Z0-9_]+)=(-?\d+(?:\.\d+)?)/g)) {
    out[m[1]] = Number(m[2]);
  }
  return out;
}

function approxEq(a: unknown, b: unknown, absTol: number, relTol = 0): boolean {
  if (typeof a !== "number" || typeof b !== "number" || !Number.isFinite(a) || !Number.isFinite(b)) return false;
  return Math.abs(a - b) <= Math.max(absTol, Math.abs(b) * relTol);
}

function cosineSim3(a: unknown, b: [number, number, number]): number {
  if (!Array.isArray(a) || a.length < 3) return -1;
  const ax = Number(a[0]), ay = Number(a[1]), az = Number(a[2]);
  const na = Math.hypot(ax, ay, az);
  const nb = Math.hypot(b[0], b[1], b[2]);
  if (!Number.isFinite(na) || na < 1e-5 || nb < 1e-5) return -1;
  return (ax * b[0] + ay * b[1] + az * b[2]) / (na * nb);
}

function l2Dist3(a: unknown, b: number[]): number {
  if (!Array.isArray(a) || a.length < 3 || b.length < 3) return Infinity;
  return Math.hypot(Number(a[0]) - b[0], Number(a[1]) - b[1], Number(a[2]) - b[2]);
}

function matchDxgiToWgpuFormat(dxgiFmt: string, wgpuFmt: unknown): boolean {
  if (typeof wgpuFmt !== "string") return false;
  const w = wgpuFmt.toLowerCase();
  if (dxgiFmt === "DXGI_FORMAT_R16G16B16A16_FLOAT") return w === "rgba16float";
  if (dxgiFmt === "DXGI_FORMAT_R10G10B10A2_UNORM") return w === "rgb10a2unorm";
  if (dxgiFmt === "DXGI_FORMAT_B8G8R8A8_TYPELESS" || dxgiFmt === "DXGI_FORMAT_B8G8R8A8_UNORM") {
    return w === "rgba8unorm" || w === "bgra8unorm" || w === "rgba8unormsrgb" || w === "bgra8unormsrgb";
  }
  if (dxgiFmt === "DXGI_FORMAT_R32G8X24_TYPELESS") return w === "depth32floatstencil8";
  if (dxgiFmt === "DXGI_FORMAT_R16_FLOAT") return w === "r16float";
  if (dxgiFmt === "DXGI_FORMAT_R16_TYPELESS" || dxgiFmt === "DXGI_FORMAT_D16_UNORM") {
    return w === "depth16unorm" || w === "r16unorm" || w === "r16float";
  }
  if (dxgiFmt === "DXGI_FORMAT_R11G11B10_FLOAT") return w === "rg11b10ufloat" || w === "r11g11b10float";
  if (dxgiFmt === "DXGI_FORMAT_R8_UNORM") return w === "r8unorm";
  return false;
}

function loadAndVerifyHeldout(stock: any, verifyRawHashes: boolean): any[] {
  const hm = stock.heldout;
  if (!hm) return [];
  const hmFile = expandHome(hm.file);
  const hmDir = expandHome(hm.dir);
  if (!fs.existsSync(hmFile)) {
    throw new Error(`REFUSED: held-out stock capture pack missing on disk (${hm.file})`);
  }
  const bytes = fs.readFileSync(hmFile);
  if (sha256(bytes) !== hm.sha256) {
    throw new Error(`REFUSED: held-out stock capture pack hash mismatch (${hm.file})`);
  }
  const parsed = JSON.parse(bytes.toString("utf8"));
  if (!Array.isArray(parsed.scenes) || parsed.scenes.length !== hm.scene_count) {
    throw new Error(`REFUSED: held-out scene count mismatch (${parsed.scenes?.length} vs ${hm.scene_count})`);
  }
  if (verifyRawHashes) {
    for (const sc of parsed.scenes) {
      const rdcPath = path.join(hmDir, sc.raw_capture.rdc_file);
      const xmlPath = path.join(hmDir, sc.raw_capture.xml_file);
      if (!fs.existsSync(rdcPath) || sha256File(rdcPath) !== sc.raw_capture.rdc_sha256) {
        throw new Error(`REFUSED: held-out raw .rdc hash mismatch`);
      }
      if (!fs.existsSync(xmlPath) || sha256File(xmlPath) !== sc.raw_capture.xml_sha256) {
        throw new Error(`REFUSED: held-out raw .zip.xml hash mismatch`);
      }
    }
  }
  return parsed.scenes;
}

function validateStockPackIntegrity(stock: any, verifyRawHashes: boolean): any[] {
  if (stock?.schema !== "openark-raw-stock-client-v4" || stock?.source !== "pure-stock-shootergame-renderdoc-d3d11") {
    throw new Error(`REFUSED: truth pack schema/source is not a real raw stock capture (${stock?.schema})`);
  }
  const prov = stock.capture_provenance;
  const optLine = String(prov?.pure_stock_opt_registry_line ?? "");
  if (!prov?.ark_all_opts_zero || !/opt_registry:\s*0\/\d+\s+enabled/.test(optLine)) {
    throw new Error("REFUSED: truth pack lacks pure-stock opt_registry 0/N proof");
  }
  if (!Array.isArray(stock.scenes) || stock.scenes.length < 5) {
    throw new Error(`REFUSED: truth pack has too few captured scenes (${stock.scenes?.length ?? 0})`);
  }
  for (const sc of stock.scenes) {
    const rc = sc.raw_capture;
    if (!rc || !/^[0-9a-f]{64}$/.test(rc.rdc_sha256) || !/^[0-9a-f]{64}$/.test(rc.xml_sha256) || rc.rdc_bytes < 100_000_000) {
      throw new Error(`REFUSED: scene '${sc.name}' lacks valid raw RenderDoc capture metadata`);
    }
    if (verifyRawHashes) {
      const capDir = expandHome(prov.capture_dir);
      const rdcPath = path.join(capDir, rc.rdc_file);
      const xmlPath = path.join(capDir, rc.xml_file);
      if (!fs.existsSync(rdcPath) || sha256File(rdcPath) !== rc.rdc_sha256) {
        throw new Error(`REFUSED: raw .rdc hash mismatch for ${sc.name} (${rdcPath})`);
      }
      if (!fs.existsSync(xmlPath) || sha256File(xmlPath) !== rc.xml_sha256) {
        throw new Error(`REFUSED: raw .zip.xml hash mismatch for ${sc.name} (${xmlPath})`);
      }
    }
  }
  return loadAndVerifyHeldout(stock, verifyRawHashes);
}

function sceneCameraParams(sc: any) {
  const loc: [number, number, number] = sc.engine_state.location_ue;
  const rot: [number, number, number] = sc.engine_state.rotation_pyr;
  const vp: [number, number, number] | null = sc.cbuffers.view_world_pos_ue ?? null;
  // Use RenderDoc's exact grounded View camera position when in the same zone (fixes mid-air movement_mode=2 location_ue!)
  const useViewPos =
    vp !== null &&
    Number.isFinite(vp[0]) &&
    Number.isFinite(vp[1]) &&
    Number.isFinite(vp[2]) &&
    Math.hypot(vp[0] - loc[0], vp[1] - loc[1]) < 5000;
  const camPos: [number, number, number] = useViewPos ? vp! : loc;
  const eyeZ = useViewPos ? 0.0 : 64.0;
  const fov = useViewPos && sc.cbuffers.fov_horiz_deg ? sc.cbuffers.fov_horiz_deg : 112.5;
  const [w, h] = sc.render_targets.resolution;
  const showHud = Boolean(sc.engine_state.hud_visible);
  const showInv = Boolean(sc.engine_state.hub_visible);
  return { camPos, rot, eyeZ, fov, w, h, showHud, showInv };
}

function buildSceneRunResult(
  sc: any,
  pngPath: string,
  tracePath: string,
  w: number,
  h: number,
  exitCode: number,
  stdout: string,
): SceneRunResult {
  let gpu: Record<string, any> | null = null;
  if (fs.existsSync(tracePath)) {
    try {
      gpu = JSON.parse(fs.readFileSync(tracePath, "utf8"));
    } catch {
      gpu = null;
    }
  }
  const png = inspectRenderedPng(pngPath, w, h);
  const pixelMatch = comparePixelGrids(png, sc.pixel_ref);
  const cullLine = stdout.split(/\r?\n/).find((l) => l.includes("gpu_culling_stats:")) ?? "";
  const sliceLine = stdout.split(/\r?\n/).find((l) => l.includes("world_slice:")) ?? "";
  const umgLine = stdout.split(/\r?\n/).find((l) => l.includes("umg_inventory_overlay:") || l.includes("umg_hud_overlay:")) ?? "";
  const umgStats = parseKeyValNumbers(umgLine);

  return {
    name: sc.name,
    rc: exitCode,
    gpu,
    png,
    pixelMatch,
    stdout,
    handwrittenCount: (stdout.match(/\[NOT-1:1\]\[HANDWRITTEN\]/g) ?? []).length,
    wgpuErrors: (stdout.match(/wgpu.*(?:validation|error)|Validation Error/gi) ?? []).length,
    cullStats: parseKeyValNumbers(cullLine),
    sliceStats: parseKeyValNumbers(sliceLine),
    hasUmgHud: Boolean(gpu?.passes_ready?.umg_hud === true || (umgStats.hud_quads ?? 0) > 0),
    hasUmgInv: Boolean(gpu?.passes_ready?.umg_inventory === true || (umgStats.quads ?? 0) > 0),
    umgQuads: umgStats.quads ?? umgStats.hud_quads ?? 0,
  };
}

async function runClientOnScene(exe: string, sc: any, tmpDir: string, outStem: string): Promise<SceneRunResult> {
  const pngPath = path.join(tmpDir, `${outStem}.png`);
  const tracePath = path.join(tmpDir, `${outStem}.json`);
  const { camPos, rot, eyeZ, fov, w, h, showHud, showInv } = sceneCameraParams(sc);

  const args = [
    "slice",
    pngPath,
    "--ue-pos", `${camPos[0]},${camPos[1]},${camPos[2]}`,
    "--eye-z", String(eyeZ),
    "--yaw", String(rot[1]),
    "--pitch", String(rot[0]),
    "--fov", String(fov),
    "--tod", String(sc.time_of_day),
    "--width", String(w),
    "--height", String(h),
    "--bench", "0",
    "--max-tex", "512",
    "--slice-radius", "28000",
    "--cache-dir", PERSISTENT_SLICE_CACHE,
  ];
  if (showHud) {
    args.push("--show-hud");
  }
  if (showInv) {
    args.push("--show-inventory");
  }

  const cmd = exe.endsWith(".mjs") ? [process.execPath, exe, ...args] : [exe, ...args];
  const proc = Bun.spawn(cmd, {
    cwd: ROOT,
    stdout: "pipe",
    stderr: "pipe",
    windowsHide: true,
    env: { ...process.env, OPENARK_DUMP_GPU_INPUTS: tracePath },
  });
  const timer = setTimeout(() => {
    try { proc.kill(); } catch {}
  }, 90_000);
  const [outText, errText, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  clearTimeout(timer);
  return buildSceneRunResult(sc, pngPath, tracePath, w, h, exitCode ?? 1, `${outText}\n${errText}`);
}

async function runClientBatch(
  exe: string,
  jobs: Array<{ kind: "pub" | "ho"; idx: number; sc: any; stem: string }>,
  tmpDir: string,
): Promise<SceneRunResult[] | null> {
  if (jobs.length === 0) return null;
  const batchPath = path.join(tmpDir, "batch.tsv");
  const lines: string[] = [];
  const meta = jobs.map((j) => {
    const pngPath = path.join(tmpDir, `${j.stem}.png`);
    const tracePath = path.join(tmpDir, `${j.stem}.json`);
    const p = sceneCameraParams(j.sc);
    lines.push(
      [
        j.stem,
        pngPath,
        tracePath,
        p.camPos[0],
        p.camPos[1],
        p.camPos[2],
        p.eyeZ,
        p.rot[1],
        p.rot[0],
        p.fov,
        j.sc.time_of_day,
        p.w,
        p.h,
        512,
        28000,
        p.showInv ? 2 : p.showHud ? 1 : 0,
      ].join("\t"),
    );
    return { pngPath, tracePath, w: p.w, h: p.h };
  });
  fs.writeFileSync(batchPath, lines.join("\n") + "\n", "utf8");

  const cmd = exe.endsWith(".mjs")
    ? [process.execPath, exe, "slice-batch", batchPath, "--cache-dir", PERSISTENT_SLICE_CACHE]
    : [exe, "slice-batch", batchPath, "--cache-dir", PERSISTENT_SLICE_CACHE];
  const proc = Bun.spawn(cmd, {
    cwd: ROOT,
    stdout: "pipe",
    stderr: "pipe",
    windowsHide: true,
    env: { ...process.env },
  });
  const timer = setTimeout(() => {
    try { proc.kill(); } catch {}
  }, 300_000);
  const [outText, errText, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  clearTimeout(timer);
  if (exitCode !== 0) return null;

  const blocks = new Map<string, string[]>();
  const globalLines: string[] = [];
  const collectStream = (text: string) => {
    let curStem: string | null = null;
    for (const line of text.split(/\r?\n/)) {
      const bm = /^===SCENE_BEGIN (.+)===$/.exec(line);
      if (bm) {
        curStem = bm[1];
        if (!blocks.has(curStem)) blocks.set(curStem, []);
        continue;
      }
      const em = /^===SCENE_END (.+)===$/.exec(line);
      if (em && curStem === em[1]) {
        curStem = null;
        continue;
      }
      if (curStem !== null) {
        blocks.get(curStem)!.push(line);
      } else if (line.length > 0) {
        globalLines.push(line);
      }
    }
  };
  collectStream(outText);
  collectStream(errText);
  if (blocks.size !== jobs.length) return null;
  const globalTail = globalLines.length > 0 ? "\n" + globalLines.join("\n") : "";
  return jobs.map((j, i) =>
    buildSceneRunResult(
      j.sc,
      meta[i].pngPath,
      meta[i].tracePath,
      meta[i].w,
      meta[i].h,
      0,
      (blocks.get(j.stem) ?? []).join("\n") + globalTail,
    ),
  );
}

async function runPool<T, R>(items: T[], concurrency: number, fn: (item: T) => Promise<R>): Promise<R[]> {
  const results = new Array<R>(items.length);
  let next = 0;
  const workers = Array.from({ length: Math.min(concurrency, items.length) }, async () => {
    for (;;) {
      const i = next++;
      if (i >= items.length) break;
      results[i] = await fn(items[i]);
    }
  });
  await Promise.all(workers);
  return results;
}

const RT_META: Record<string, { binding: string; expectedWgpu: string; field: string }> = {
  resolution: { binding: "BasePass OMSetRenderTargets RTV[0] Width x Height", expectedWgpu: "[1920,1080]", field: "gpu.resolution" },
  scene_color_fmt: { binding: "BasePass RTV[0] (SceneColor)", expectedWgpu: "RGBA16Float", field: "gpu.render_targets.scene_color" },
  gbuf_a_normal_fmt: { binding: "BasePass RTV[1] (GBufferA WorldNormal)", expectedWgpu: "RGB10A2Unorm", field: "gpu.render_targets.gbuf_a_normal" },
  gbuf_b_spec_fmt: { binding: "BasePass RTV[2] (GBufferB Spec/Metal/AO)", expectedWgpu: "RGBA8Unorm|BGRA8Unorm", field: "gpu.render_targets.gbuf_b_spec_metal_ao" },
  gbuf_c_basecolor_fmt: { binding: "BasePass RTV[3] (GBufferC BaseColor)", expectedWgpu: "RGBA8Unorm|BGRA8Unorm", field: "gpu.render_targets.gbuf_c_basecolor" },
  gbuf_d_roughness_fmt: { binding: "BasePass RTV[4] (GBufferD Roughness/Custom)", expectedWgpu: "RGBA8Unorm|BGRA8Unorm", field: "gpu.render_targets.gbuf_d_roughness" },
  gbuf_e_precomp_fmt: { binding: "BasePass RTV[5] (GBufferE PrecompShadow)", expectedWgpu: "RGBA8Unorm|BGRA8Unorm", field: "gpu.render_targets.gbuf_e_precomp_shadow" },
  scene_depth_fmt: { binding: "BasePass/DepthPrepass DSV (SceneDepthZ)", expectedWgpu: "Depth32FloatStencil8", field: "gpu.render_targets.scene_depth" },
  shadow_map_size: { binding: "ShadowDepth pre-tonemap DSV Width==Height", expectedWgpu: "2048", field: "gpu.render_targets.shadow_map_size" },
  shadow_map_fmt: { binding: "ShadowDepth pre-tonemap DSV Format", expectedWgpu: "Depth16Unorm|R16Unorm|R16Float", field: "gpu.render_targets.shadow_depth" },
  shadow_cascades: { binding: "ShadowDepth pre-tonemap OMSetRenderTargets cascade passes", expectedWgpu: ">= stock cascades", field: "gpu.render_targets.shadow_cascades" },
  hzb_pyramid_rt: { binding: "THZBBuildPS RTV[0] (HZB Pyramid)", expectedWgpu: "R16Float", field: "gpu.render_targets.hzb" },
  hdr_post_r11g11b10f: { binding: "FPostProcessBloomSetupPS RTV[0] (HDR Post)", expectedWgpu: "RG11B10Ufloat", field: "gpu.render_targets.hdr_post" },
};

const CBUFFER_META: Record<string, { reg: string; asset: string }> = {
  tonemap_sat: { reg: "FPostProcessTonemapPS cb0[19].x-cb0[19].y (f[76]-f[77], ColorScale/ColorSaturation)", asset: "PostProcessVolume / DayCycleManager" },
  tonemap_vignette: { reg: "FPostProcessTonemapPS cb0[30].w (f[123], VignetteIntensity)", asset: "PostProcessVolume" },
  tonemap_dirt: { reg: "FPostProcessTonemapPS cb1[0].x (f[0], BloomDirtMaskIntensity)", asset: "PostProcessVolume" },
  tonemap_bloom_int: { reg: "FPostProcessTonemapPS cb0[28].xyz (f[112..114], BloomIntensity)", asset: "PostProcessVolume / DayCycleManager" },
  tonemap_film_cm1: { reg: "FPostProcessTonemapPS cb0[22].z (f[90], ColorCurve_Cm1)", asset: "PostProcessSettings.FilmCurve" },
  tonemap_film_ch3: { reg: "FPostProcessTonemapPS cb0[22].w (f[91], ColorCurve_Ch3)", asset: "PostProcessSettings.FilmCurve" },
  tonemap_film_toe: { reg: "FPostProcessTonemapPS cb0[22].xy (f[88..89], ColorCurve_Cm0/Cd2)", asset: "PostProcessSettings.FilmToe" },
  sun_dir: { reg: "TDeferredLightPS cb1[2].xyz (f[8..10], DeferredLightUniforms.LightDirection, UE Z-up -> client Y-up [x,z,y])", asset: "DayCycleManager_TheIsland (TimeOfDay)" },
  sun_radiance_rgb: { reg: "TDeferredLightPS cb1[1].xyz (f[4..6], DeferredLightUniforms.LightColor)", asset: "DayCycleManager_TheIsland (TimeOfDay)" },
  sky_sh_l0_rgb: { reg: "TDynamicSkyLightDiffusePS/View cb0[115..117].w (f[463,467,471], View.SkyIrradianceEnvironmentMap[0..2].w L0)", asset: "TrueSky / SkyLight (TimeOfDay)" },
  sky_sh_l1_rgb: { reg: "TDynamicSkyLightDiffusePS/View cb0[115..117].xyz (f[460..462,464..466,468..470], View.SkyIrradianceEnvironmentMap[0..2].xyz L1)", asset: "TrueSky / SkyLight (TimeOfDay)" },
};

const PASS_SHADER_META: Record<string, string> = {
  depth_prepass: "DepthOnly DSV pass (RTV=0, DSV>=1280px)",
  base_pass_gbuffer: "BasePass MRT>=5 GBuffer pass",
  hzb_build: "THZBBuildPS",
  gpu_particles: "TParticleSimulationPS / FParticleInjectionPS",
  shadow_depth_csm: "ShadowDepth DSV square>=1024px (pre-tonemap CSM)",
  shadow_projection: "FShadowProjectionPS",
  distance_field_shadows: "TDistanceFieldShadowingCS / TDistanceFieldShadowingUpsamplePS",
  tiled_deferred_light: "FClearTilesCS / FTiledDeferredLightData",
  deferred_directional_light: "TDeferredLightPS",
  skylight_diffuse: "TDynamicSkyLightDiffusePS",
  ssao: "FPostProcessAmbientOcclusionPS",
  ssr: "FPostProcessScreenSpaceReflectionsPS",
  reflection_capture: "FReflectionCaptureData",
  subsurface_scattering: "TPostProcessSubsurfacePS / FPostProcessSubsurfaceSetupPS",
  truesky_clouds: "TrueSky volumetric RTV (962x542 / 481x271 RGBA16F)",
  translucent_distortion: "FDistortionApplyScreenPS",
  light_shafts: "DownsampleLightShafts / BlurLightShafts / ApplyLightShafts",
  bokeh_dof: "FPostProcessBokehDOFRecombinePS",
  motion_blur: "FPostProcessMotionBlur",
  eye_adaptation: "FPostProcessHistogramCS / FPostProcessEyeAdaptationPS",
  bloom: "FPostProcessBloomSetupPS / TFilterPS320 / TFilterPS321",
  lens_flare: "FPostProcessLensFlaresPS / FPostProcessLensBlurPS",
  lut_blender: "FLUTBlenderPS",
  tonemap: "FPostProcessTonemapPS",
  temporal_aa: "FPostProcessAntiAliasingPS",
};

function fmtSigned(v: number, digits = 1): string {
  return `${v >= 0 ? "+" : ""}${v.toFixed(digits)}`;
}

function fmtVec(v: unknown, digits = 4): string {
  if (!Array.isArray(v)) return String(v);
  return `[${v.map((x) => (typeof x === "number" && Number.isFinite(x) ? Number(x.toFixed(digits)) : x)).join(",")}]`;
}

function sceneProvenance(captureDir: string, sc: any): string {
  const p = sceneCameraParams(sc);
  const rdc = sc.raw_capture?.rdc_file ? `${captureDir}/${sc.raw_capture.rdc_file}` : sc.name;
  return `${rdc} (tod=${sc.time_of_day}, pos=[${p.camPos.map((v) => Math.round(v)).join(",")}], pyr=[${p.rot.map((v) => Number(v.toFixed(1))).join(",")}], fov=${Number(p.fov.toFixed(1))})`;
}

function formatPixelWhy(captureDir: string, sc: any, run: SceneRunResult, focus: "corr" | "mae" | "gate"): string {
  const pm = run.pixelMatch;
  const d = pm.diag;
  const pngFile = sc.raw_capture?.png_file ? `${captureDir}/${sc.raw_capture.png_file}` : `${captureDir}/${sc.name}-frames.png`;
  const lines: string[] = [];
  if (!d) {
    lines.push(`  blocked: rc=${run.rc} png=${run.png.reason} pix=${pm.reason} gpu=${Boolean(run.gpu)}`);
  } else {
    const chNames = ["R", "G", "B"] as const;
    const chIdx = d.worstChannel === "R" ? 0 : d.worstChannel === "G" ? 1 : 2;
    lines.push(
      `  values:  cand_rgb=[${d.candMeanRgb.join(",")}] (luma=${d.candMeanLuma}) vs stock_rgb=[${d.stockMeanRgb.join(",")}] (luma=${d.stockMeanLuma}, dL=${fmtSigned(d.candMeanLuma - d.stockMeanLuma)})`,
    );
    lines.push(
      `  channel: worst=${d.worstChannel} (mae=${d.channelMae[chIdx]}, bias=${fmtSigned(d.channelBias[chIdx])}) | ` +
        chNames.map((c, i) => `${c}(mae=${d.channelMae[i]},bias=${fmtSigned(d.channelBias[i])})`).join(" "),
    );
    lines.push(
      `  bands:   top/sky(mae=${d.bands.top.mae},dL=${fmtSigned(d.bands.top.dL)}) mid/horizon(mae=${d.bands.mid.mae},dL=${fmtSigned(d.bands.mid.dL)}) bot/ground(mae=${d.bands.bot.mae},dL=${fmtSigned(d.bands.bot.dL)})`,
    );
    const t1 = d.worstMaeTile;
    const t2 = d.secondMaeTile;
    const tc = d.worstCorrTile;
    lines.push(
      `  worst:   tile=${t1.label}[${t1.pxBox}] mae=${t1.mae} cand_rgb=[${t1.candRgb.join(",")}] stock_rgb=[${t1.stockRgb.join(",")}] (dL=${fmtSigned(t1.lumaDelta)})`,
    );
    lines.push(
      `           2nd=${t2.label}[${t2.pxBox}] mae=${t2.mae} cand_rgb=[${t2.candRgb.join(",")}] stock_rgb=[${t2.stockRgb.join(",")}] (dL=${fmtSigned(t2.lumaDelta)})`,
    );
    if (focus === "corr" || focus === "gate") {
      lines.push(
        `  corr:    worst_resid_tile=${tc.label}[${tc.pxBox}] resid=${tc.corrResid} cand_rgb=[${tc.candRgb.join(",")}] stock_rgb=[${tc.stockRgb.join(",")}] | luma_ncc=${pm.lumaNcc.toFixed(4)} rgb_ncc=${pm.rgbNcc.toFixed(4)} horiz_ncc=${pm.horizNcc.toFixed(4)} gradx_ncc=${pm.gradXNcc.toFixed(4)} rgb_mae=${pm.rgbMae.toFixed(1)}`,
      );
    } else {
      lines.push(
        `  metrics: rgb_mae=${pm.rgbMae.toFixed(1)} luma_ncc=${pm.lumaNcc.toFixed(4)} rgb_ncc=${pm.rgbNcc.toFixed(4)} horiz_ncc=${pm.horizNcc.toFixed(4)} gradx_ncc=${pm.gradXNcc.toFixed(4)}`,
      );
    }
  }
  lines.push(`  source:  ${pngFile} (1920x1080->64x36) | ${sceneProvenance(captureDir, sc)}`);
  return lines.join("\n");
}

function formatCbufferWhy(
  captureDir: string,
  sc: any,
  key: string,
  candStr: string,
  stockStr: string,
  deltaStr: string,
  run?: SceneRunResult,
): string {
  const m = CBUFFER_META[key];
  const lines = [
    `  values:  cand=${candStr} vs stock=${stockStr} (${deltaStr})`,
    `  cbuffer: ${m ? m.reg : key}`,
    `  source:  ${sceneProvenance(captureDir, sc)}${m ? ` | asset: ${m.asset}` : ""}`,
  ];
  if (run && !run.pixelMatch.ok && run.pixelMatch.diag) {
    lines.push(`  gate:    blocked by pixel gate (${run.pixelMatch.reason}); worst_tile=${run.pixelMatch.diag.worstMaeTile.label} mae=${run.pixelMatch.diag.worstMaeTile.mae}`);
  }
  return lines.join("\n");
}

function formatRtWhy(captureDir: string, sc: any, id: string, candStr: string, stockStr: string): string {
  const m = RT_META[id];
  return [
    `  values:  cand=${candStr} vs stock=${stockStr}${m ? ` (accepted wgpu: ${m.expectedWgpu}, trace field: ${m.field})` : ""}`,
    `  target:  ${m ? m.binding : id}`,
    `  source:  ${sceneProvenance(captureDir, sc)}`,
  ].join("\n");
}

function formatPassWhy(captureDir: string, sc: any, id: string, candVal: string, stockCalls: number): string {
  return [
    `  values:  cand=${candVal} vs stock_calls=${stockCalls}`,
    `  shader:  ${PASS_SHADER_META[id] ?? id}`,
    `  source:  ${sceneProvenance(captureDir, sc)}`,
  ].join("\n");
}

function worstVecDelta(cand: unknown, stock: number[], labels: string[]): string {
  if (!Array.isArray(cand) || cand.length < stock.length) return "candidate_missing";
  let worstIdx = 0;
  let worstAbs = -1;
  const parts: string[] = [];
  for (let i = 0; i < stock.length; i++) {
    const d = Number(cand[i]) - stock[i];
    const ad = Math.abs(d);
    if (ad > worstAbs) {
      worstAbs = ad;
      worstIdx = i;
    }
    parts.push(`${labels[i] ?? i}:${fmtSigned(d, 4)}`);
  }
  return `worst=${labels[worstIdx] ?? worstIdx}(${fmtSigned(Number(cand[worstIdx]) - stock[worstIdx], 4)}) delta=[${parts.join(", ")}]`;
}

export async function scoreBinary(exe: string, stock: any, heldoutScenes: any[] = []): Promise<ScoreOutput> {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "oa-tp-v4-"));
  const pubRuns = new Map<string, SceneRunResult>();
  const heldRuns: Array<{ idx: number; sc: any; run: SceneRunResult }> = [];
  try {
    const jobs: Array<{ kind: "pub" | "ho"; idx: number; sc: any; stem: string }> = [
      ...stock.scenes.map((sc: any, idx: number) => ({ kind: "pub" as const, idx, sc, stem: `pub_${sc.name}` })),
      ...heldoutScenes.map((sc: any, idx: number) => ({ kind: "ho" as const, idx, sc, stem: `ho_${idx}` })),
    ];
    const batchResults = await runClientBatch(exe, jobs, tmpDir);
    const results = batchResults ?? (await runPool(jobs, 4, (j) => runClientOnScene(exe, j.sc, tmpDir, j.stem)));
    for (let i = 0; i < jobs.length; i++) {
      const j = jobs[i];
      if (j.kind === "pub") pubRuns.set(j.sc.name, results[i]);
      else heldRuns.push({ idx: j.idx, sc: j.sc, run: results[i] });
    }
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }

  const captureDir: string = stock.capture_provenance?.capture_dir ?? "~/.openark/truth-captures/pure-stock-v1";
  const features: FeatureResult[] = [];
  const add = (family: string, id: string, pass: boolean, detail: string, why?: string) => {
    features.push(why && family !== "heldout" ? { id: `${family}.${id}`, family, pass, detail, why } : { id: `${family}.${id}`, family, pass, detail });
  };

  const pubEntries = stock.scenes.map((sc: any) => ({ sc, run: pubRuns.get(sc.name)! }));
  const isRunValid = (run: SceneRunResult) => run.rc === 0 && run.png.ok && run.pixelMatch.ok && run.gpu !== null;

  // ==========================================================================
  // 1. RENDER TARGETS (13 deduplicated features — must hold across ALL public scenes!)
  // ==========================================================================
  const allMatch = (
    pred: (sc: any, run: SceneRunResult) => boolean,
    whyFn: (sc: any, run: SceneRunResult) => string,
    subset = pubEntries,
    richWhyFn?: (sc: any, run: SceneRunResult) => string,
  ): { ok: boolean; detail: string; why?: string } => {
    if (subset.length === 0) return { ok: false, detail: "no_scenes" };
    for (const { sc, run } of subset) {
      if (!isRunValid(run)) {
        const detail = `${sc.name}: blocked(rc=${run.rc},png=${run.png.reason},pix=${run.pixelMatch.reason},gpu=${Boolean(run.gpu)})`;
        const why = !run.pixelMatch.ok ? formatPixelWhy(captureDir, sc, run, "gate") : `  blocked: rc=${run.rc} png=${run.png.reason} gpu=${Boolean(run.gpu)}\n  source:  ${sceneProvenance(captureDir, sc)}`;
        return { ok: false, detail, why };
      }
      if (!pred(sc, run)) {
        return { ok: false, detail: `${sc.name}: ${whyFn(sc, run)}`, why: richWhyFn ? richWhyFn(sc, run) : undefined };
      }
    }
    return { ok: true, detail: `matched all ${subset.length} scenes` };
  };

  const rt0 = stock.scenes[0].render_targets;
  const g0: string[] = rt0.gbuffer_formats ?? [];

  const checkRt = (
    id: string,
    pred: (sc: any, run: SceneRunResult) => boolean,
    candVal: (sc: any, run: SceneRunResult) => string,
    stockVal: (sc: any) => string,
    subset = pubEntries,
  ) => {
    const r = allMatch(
      pred,
      (sc, run) => `client=${candVal(sc, run)} stock=${stockVal(sc)}`,
      subset,
      (sc, run) => formatRtWhy(captureDir, sc, id, candVal(sc, run), stockVal(sc)),
    );
    add("render_targets", id, r.ok, r.detail, r.why);
  };
  checkRt(
    "resolution",
    (sc, r) => Array.isArray(r.gpu?.resolution) && r.gpu.resolution[0] === sc.render_targets.resolution[0] && r.gpu.resolution[1] === sc.render_targets.resolution[1],
    (_sc, r) => JSON.stringify(r.gpu?.resolution),
    (sc) => JSON.stringify(sc.render_targets.resolution),
  );
  if (g0[0]) checkRt("scene_color_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.gbuffer_formats[0], r.gpu?.render_targets?.scene_color), (_sc, r) => String(r.gpu?.render_targets?.scene_color), (sc) => sc.render_targets.gbuffer_formats[0]);
  if (g0[1]) checkRt("gbuf_a_normal_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.gbuffer_formats[1], r.gpu?.render_targets?.gbuf_a_normal), (_sc, r) => String(r.gpu?.render_targets?.gbuf_a_normal), (sc) => sc.render_targets.gbuffer_formats[1]);
  if (g0[2]) checkRt("gbuf_b_spec_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.gbuffer_formats[2], r.gpu?.render_targets?.gbuf_b_spec_metal_ao), (_sc, r) => String(r.gpu?.render_targets?.gbuf_b_spec_metal_ao), (sc) => sc.render_targets.gbuffer_formats[2]);
  if (g0[3]) checkRt("gbuf_c_basecolor_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.gbuffer_formats[3], r.gpu?.render_targets?.gbuf_c_basecolor), (_sc, r) => String(r.gpu?.render_targets?.gbuf_c_basecolor), (sc) => sc.render_targets.gbuffer_formats[3]);
  if (g0[4]) checkRt("gbuf_d_roughness_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.gbuffer_formats[4], r.gpu?.render_targets?.gbuf_d_roughness), (_sc, r) => String(r.gpu?.render_targets?.gbuf_d_roughness), (sc) => sc.render_targets.gbuffer_formats[4]);
  if (g0[5]) checkRt("gbuf_e_precomp_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.gbuffer_formats[5], r.gpu?.render_targets?.gbuf_e_precomp_shadow), (_sc, r) => String(r.gpu?.render_targets?.gbuf_e_precomp_shadow), (sc) => sc.render_targets.gbuffer_formats[5]);
  if (rt0.scene_depth_format) checkRt("scene_depth_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.scene_depth_format, r.gpu?.render_targets?.scene_depth), (_sc, r) => String(r.gpu?.render_targets?.scene_depth), (sc) => sc.render_targets.scene_depth_format);
  if (rt0.shadow_map_size > 0) checkRt("shadow_map_size", (sc, r) => r.gpu?.render_targets?.shadow_map_size === sc.render_targets.shadow_map_size, (_sc, r) => String(r.gpu?.render_targets?.shadow_map_size), (sc) => String(sc.render_targets.shadow_map_size));
  if (rt0.shadow_map_format) checkRt("shadow_map_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.shadow_map_format, r.gpu?.render_targets?.shadow_depth), (_sc, r) => String(r.gpu?.render_targets?.shadow_depth), (sc) => sc.render_targets.shadow_map_format);
  const worldShadowScenes = pubEntries.filter((e: any) => e.sc.name !== "home-inventory" && (e.sc.render_targets.shadow_cascade_passes ?? 0) > 0);
  if (worldShadowScenes.length > 0) {
    checkRt(
      "shadow_cascades",
      (sc, run) => (run.gpu?.render_targets?.shadow_cascades ?? 0) >= (sc.render_targets.shadow_cascade_passes || 1),
      (_sc, run) => String(run.gpu?.render_targets?.shadow_cascades),
      (sc) => String(sc.render_targets.shadow_cascade_passes),
      worldShadowScenes,
    );
  }
  const hzbScenes = pubEntries.filter((e: any) => e.sc.render_targets.hzb_target);
  if (hzbScenes.length > 0) {
    checkRt(
      "hzb_pyramid_rt",
      (sc, run) => matchDxgiToWgpuFormat(sc.render_targets.hzb_target.format, run.gpu?.render_targets?.hzb),
      (_sc, run) => String(run.gpu?.render_targets?.hzb),
      (sc) => `${sc.render_targets.hzb_target.format} (${sc.render_targets.hzb_target.width}x${sc.render_targets.hzb_target.height})`,
      hzbScenes,
    );
  }
  const hdrPostScenes = pubEntries.filter((e: any) => e.sc.render_targets.hdr_post_format);
  if (hdrPostScenes.length > 0) {
    checkRt(
      "hdr_post_r11g11b10f",
      (sc, run) => matchDxgiToWgpuFormat(sc.render_targets.hdr_post_format, run.gpu?.render_targets?.hdr_post),
      (_sc, run) => String(run.gpu?.render_targets?.hdr_post),
      (sc) => sc.render_targets.hdr_post_format,
      hdrPostScenes,
    );
  }

  // ==========================================================================
  // 2. RENDER PASSES (up to 25 deduplicated UE4 passes — scored ONCE across all scenes invoking each pass)
  // ==========================================================================
  const passDefs: Array<{
    id: string;
    stockCount: (sc: any) => number;
    clientOk: (g: any) => boolean;
    clientVal: (g: any) => string;
  }> = [
    { id: "depth_prepass", stockCount: (s) => s.passes.depth_prepass_draws, clientOk: (g) => g?.passes_ready?.depth_prepass === true, clientVal: (g) => String(g?.passes_ready?.depth_prepass) },
    { id: "base_pass_gbuffer", stockCount: (s) => s.passes.base_pass_draws, clientOk: (g) => g?.passes_ready?.mi_new_island === true && g?.passes_ready?.world_ism_opq === true, clientVal: (g) => `land=${g?.passes_ready?.mi_new_island},ism=${g?.passes_ready?.world_ism_opq}` },
    { id: "hzb_build", stockCount: (s) => s.passes.shader_invocations.hzb_build ?? 0, clientOk: (g) => g?.passes_ready?.hzb_build === true, clientVal: (g) => String(g?.passes_ready?.hzb_build) },
    { id: "gpu_particles", stockCount: (s) => s.passes.shader_invocations.gpu_particles ?? 0, clientOk: (g) => g?.passes_ready?.gpu_particles === true, clientVal: (g) => String(g?.passes_ready?.gpu_particles) },
    { id: "shadow_depth_csm", stockCount: (s) => s.passes.shadow_depth_draws, clientOk: (g) => g?.passes_ready?.shadow_land_dxbc === true && g?.passes_ready?.shadow_ism_dxbc === true, clientVal: (g) => `land=${g?.passes_ready?.shadow_land_dxbc},ism=${g?.passes_ready?.shadow_ism_dxbc}` },
    { id: "shadow_projection", stockCount: (s) => s.passes.shader_invocations.shadow_projection ?? 0, clientOk: (g) => g?.passes_ready?.shadow_proj_pcf16 === true, clientVal: (g) => String(g?.passes_ready?.shadow_proj_pcf16) },
    { id: "distance_field_shadows", stockCount: (s) => s.passes.shader_invocations.distance_field_shadows ?? 0, clientOk: (g) => g?.passes_ready?.distance_field_shadows === true, clientVal: (g) => String(g?.passes_ready?.distance_field_shadows) },
    { id: "tiled_deferred_light", stockCount: (s) => s.passes.shader_invocations.tiled_deferred_light ?? 0, clientOk: (g) => g?.passes_ready?.tiled_deferred_light === true, clientVal: (g) => String(g?.passes_ready?.tiled_deferred_light) },
    { id: "deferred_directional_light", stockCount: (s) => s.passes.shader_invocations.deferred_directional_light ?? 0, clientOk: (g) => g?.passes_ready?.deferred_light === true, clientVal: (g) => String(g?.passes_ready?.deferred_light) },
    { id: "skylight_diffuse", stockCount: (s) => s.passes.shader_invocations.skylight_diffuse ?? 0, clientOk: (g) => g?.passes_ready?.skylight === true, clientVal: (g) => String(g?.passes_ready?.skylight) },
    { id: "ssao", stockCount: (s) => s.passes.shader_invocations.ssao ?? 0, clientOk: (g) => g?.passes_ready?.ssao === true, clientVal: (g) => String(g?.passes_ready?.ssao) },
    { id: "ssr", stockCount: (s) => s.passes.shader_invocations.ssr ?? 0, clientOk: (g) => g?.passes_ready?.ssr === true, clientVal: (g) => String(g?.passes_ready?.ssr) },
    { id: "reflection_capture", stockCount: (s) => s.passes.shader_invocations.reflection_capture ?? 0, clientOk: (g) => g?.passes_ready?.reflection_apply === true, clientVal: (g) => String(g?.passes_ready?.reflection_apply) },
    { id: "subsurface_scattering", stockCount: (s) => s.passes.shader_invocations.subsurface_scattering ?? 0, clientOk: (g) => g?.passes_ready?.subsurface_scattering === true, clientVal: (g) => String(g?.passes_ready?.subsurface_scattering) },
    { id: "truesky_clouds", stockCount: (s) => s.passes.shader_invocations.truesky_clouds ?? 0, clientOk: (g) => g?.passes_ready?.truesky_volumetric === true, clientVal: (g) => String(g?.passes_ready?.truesky_volumetric) },
    { id: "translucent_distortion", stockCount: (s) => s.passes.shader_invocations.translucent_distortion ?? 0, clientOk: (g) => g?.passes_ready?.translucent_distortion === true, clientVal: (g) => String(g?.passes_ready?.translucent_distortion) },
    { id: "light_shafts", stockCount: (s) => s.passes.shader_invocations.light_shafts ?? 0, clientOk: (g) => g?.passes_ready?.light_shafts === true, clientVal: (g) => String(g?.passes_ready?.light_shafts) },
    { id: "bokeh_dof", stockCount: (s) => s.passes.shader_invocations.bokeh_dof ?? 0, clientOk: (g) => g?.passes_ready?.bokeh_dof === true, clientVal: (g) => String(g?.passes_ready?.bokeh_dof) },
    { id: "motion_blur", stockCount: (s) => s.passes.shader_invocations.motion_blur ?? 0, clientOk: (g) => g?.passes_ready?.motion_blur === true, clientVal: (g) => String(g?.passes_ready?.motion_blur) },
    { id: "eye_adaptation", stockCount: (s) => s.passes.shader_invocations.eye_adaptation ?? 0, clientOk: (g) => g?.passes_ready?.eye_adapt === true, clientVal: (g) => String(g?.passes_ready?.eye_adapt) },
    { id: "bloom", stockCount: (s) => s.passes.shader_invocations.bloom ?? 0, clientOk: (g) => g?.passes_ready?.bloom === true, clientVal: (g) => String(g?.passes_ready?.bloom) },
    { id: "lens_flare", stockCount: (s) => s.passes.shader_invocations.lens_flare ?? 0, clientOk: (g) => g?.passes_ready?.lensflare === true, clientVal: (g) => String(g?.passes_ready?.lensflare) },
    { id: "lut_blender", stockCount: (s) => s.passes.shader_invocations.lut_blender ?? 0, clientOk: (g) => g?.tonemap?.lut_strip_loaded === true, clientVal: (g) => String(g?.tonemap?.lut_strip_loaded) },
    { id: "tonemap", stockCount: (s) => s.passes.shader_invocations.tonemap ?? 0, clientOk: (g) => g?.passes_ready?.tonemap === true, clientVal: (g) => String(g?.passes_ready?.tonemap) },
    { id: "temporal_aa", stockCount: (s) => s.passes.shader_invocations.temporal_aa ?? 0, clientOk: (g) => g?.passes_ready?.taa === true, clientVal: (g) => String(g?.passes_ready?.taa) },
  ];
  for (const pd of passDefs) {
    const active = pubEntries.filter((e: any) => pd.stockCount(e.sc) > 0);
    if (active.length === 0) continue;
    const r = allMatch(
      (_sc, run) => pd.clientOk(run.gpu),
      (sc, run) => `client=${pd.clientVal(run.gpu)} stock_calls=${pd.stockCount(sc)}`,
      active,
      (sc, run) => formatPassWhy(captureDir, sc, pd.id, pd.clientVal(run.gpu), pd.stockCount(sc)),
    );
    add("render_passes", pd.id, r.ok, r.detail, r.why);
  }

  // ==========================================================================
  // 3. SHADER CBUFFERS (global post-process constants ONCE + scene-varying lighting/SH/film per distinct scene)
  // ==========================================================================
  // Global post-process constants (deduplicated across non-inventory world scenes; scene-specific overrides tested individually!)
  const tmScenes = pubEntries.filter((e: any) => e.sc.name !== "home-inventory" && e.sc.cbuffers.tonemap_sat !== null);
  const aboveWaterTm = tmScenes.filter((e: any) => e.sc.name !== "underwater");
  const dayBloomTm = tmScenes.filter((e: any) => e.sc.name !== "home-night");
  if (tmScenes.length > 0) {
    const checkGlobalCb = (
      id: string,
      metaKey: string,
      tol: number,
      getCand: (r: SceneRunResult) => unknown,
      getStock: (sc: any) => number,
      subset: Array<{ sc: any; run: SceneRunResult }>,
    ) => {
      if (subset.length === 0) return;
      const res = allMatch(
        (sc, r) => approxEq(getCand(r), getStock(sc), tol),
        (sc, r) => `client=${getCand(r)} stock=${getStock(sc)}`,
        subset,
        (sc, r) => {
          const cv = Number(getCand(r));
          const sv = getStock(sc);
          const dStr = Number.isFinite(cv) ? `delta=${fmtSigned(cv - sv, 4)}, tol=+-${tol}` : `candidate_missing, tol=+-${tol}`;
          return formatCbufferWhy(captureDir, sc, metaKey, String(getCand(r)), String(sv), dStr, r);
        },
      );
      add("shader_cbuffers", id, res.ok, res.detail, res.why);
    };
    checkGlobalCb("global.tonemap_sat", "tonemap_sat", 0.002, (r) => r.gpu?.tonemap?.sat, (sc) => sc.cbuffers.tonemap_sat, aboveWaterTm);
    checkGlobalCb("global.tonemap_vignette", "tonemap_vignette", 0.002, (r) => r.gpu?.tonemap?.vignette, (sc) => sc.cbuffers.tonemap_vignette, aboveWaterTm);
    checkGlobalCb("global.tonemap_dirt", "tonemap_dirt", 0.002, (r) => r.gpu?.tonemap?.dirt, (sc) => sc.cbuffers.tonemap_dirt, tmScenes);
    checkGlobalCb("global.tonemap_bloom_int", "tonemap_bloom_int", 0.01, (r) => r.gpu?.tonemap?.bloom_int, (sc) => sc.cbuffers.tonemap_bloom_rgb?.[0], dayBloomTm);
    checkGlobalCb("global.tonemap_film_cm1", "tonemap_film_cm1", 0.002, (r) => r.gpu?.tonemap?.film_cm0_cd2_cm1_ch3?.[2], (sc) => sc.cbuffers.tonemap_film_cm0_cd2_cm1_ch3?.[2], tmScenes);
    checkGlobalCb("global.tonemap_film_ch3", "tonemap_film_ch3", 0.002, (r) => r.gpu?.tonemap?.film_cm0_cd2_cm1_ch3?.[3], (sc) => sc.cbuffers.tonemap_film_cm0_cd2_cm1_ch3?.[3], tmScenes);
    // Note: FPostProcessTonemapPS cb0[23].xy (f[92..93] = [0.75, 0.166]) holds recycled NVIDIA FXAA 3.11
    // quality constants in stock UE4's 3D-LUT tonemap permutation, not ColorCurve_Ch1_Ch2; do not score it here.

    // Real stock PostProcessVolume & DayCycle tonemap overrides (underwater desat/vignette, night bloom)
    const uwE = pubEntries.find((e: any) => e.sc.name === "underwater");
    if (uwE && uwE.sc.cbuffers.tonemap_sat !== null) {
      const v = isRunValid(uwE.run);
      const satOk = v && approxEq(uwE.run.gpu?.tonemap?.sat, uwE.sc.cbuffers.tonemap_sat, 0.002);
      const vigOk = v && approxEq(uwE.run.gpu?.tonemap?.vignette, uwE.sc.cbuffers.tonemap_vignette, 0.002);
      add(
        "shader_cbuffers",
        "underwater.tonemap_sat",
        satOk,
        `client=${uwE.run.gpu?.tonemap?.sat} stock=${uwE.sc.cbuffers.tonemap_sat}`,
        satOk ? undefined : formatCbufferWhy(captureDir, uwE.sc, "tonemap_sat", String(uwE.run.gpu?.tonemap?.sat), String(uwE.sc.cbuffers.tonemap_sat), `delta=${fmtSigned(Number(uwE.run.gpu?.tonemap?.sat) - uwE.sc.cbuffers.tonemap_sat, 4)}, tol=+-0.002`, uwE.run),
      );
      add(
        "shader_cbuffers",
        "underwater.tonemap_vignette",
        vigOk,
        `client=${uwE.run.gpu?.tonemap?.vignette} stock=${uwE.sc.cbuffers.tonemap_vignette}`,
        vigOk ? undefined : formatCbufferWhy(captureDir, uwE.sc, "tonemap_vignette", String(uwE.run.gpu?.tonemap?.vignette), String(uwE.sc.cbuffers.tonemap_vignette), `delta=${fmtSigned(Number(uwE.run.gpu?.tonemap?.vignette) - uwE.sc.cbuffers.tonemap_vignette, 4)}, tol=+-0.002`, uwE.run),
      );
    }
    const nightE = pubEntries.find((e: any) => e.sc.name === "home-night");
    if (nightE && nightE.sc.cbuffers.tonemap_bloom_rgb) {
      const v = isRunValid(nightE.run);
      const bOk = v && approxEq(nightE.run.gpu?.tonemap?.bloom_int, nightE.sc.cbuffers.tonemap_bloom_rgb[0], 0.01);
      add(
        "shader_cbuffers",
        "home-night.tonemap_bloom_int",
        bOk,
        `client=${nightE.run.gpu?.tonemap?.bloom_int} stock=${nightE.sc.cbuffers.tonemap_bloom_rgb[0]}`,
        bOk ? undefined : formatCbufferWhy(captureDir, nightE.sc, "tonemap_bloom_int", String(nightE.run.gpu?.tonemap?.bloom_int), String(nightE.sc.cbuffers.tonemap_bloom_rgb[0]), `delta=${fmtSigned(Number(nightE.run.gpu?.tonemap?.bloom_int) - nightE.sc.cbuffers.tonemap_bloom_rgb[0], 4)}, tol=+-0.01`, nightE.run),
      );
    }
  }

  // Helper for scene-varying lighting/SH/film-toe + scene geometry + pixel parity (used for BOTH public & held-out scenes!)
  const scoreSceneDynamic = (familyCb: string, familyGeo: string, familyVis: string, prefix: string, sc: any, run: SceneRunResult, redact: boolean) => {
    const valid = isRunValid(run);
    const g = run.gpu;
    const gateNote = !valid ? ` [blocked: rc=${run.rc} png=${run.png.reason} pix=${run.pixelMatch.reason} gpu=${Boolean(g)}]` : "";
    const fmt = (s: string) => (redact ? (valid ? "heldout" : "heldout_blocked") : s);

    const cb = sc.cbuffers;
    if (cb.sun_dir_ue) {
      const stockDirYup: [number, number, number] = [cb.sun_dir_ue[0], cb.sun_dir_ue[2], cb.sun_dir_ue[1]];
      const cos = cosineSim3(g?.deferred_light?.sun_dir, stockDirYup);
      const ok = valid && cos >= 0.999;
      const angDeg = cos >= -1 && cos <= 1 ? ((Math.acos(Math.max(-1, Math.min(1, cos))) * 180) / Math.PI).toFixed(2) : "NaN";
      add(
        familyCb,
        `${prefix}.sun_dir`,
        ok,
        fmt(`cos=${cos.toFixed(5)} client=${JSON.stringify(g?.deferred_light?.sun_dir)} stock_yup=${JSON.stringify(stockDirYup)}${gateNote}`),
        redact || ok ? undefined : formatCbufferWhy(captureDir, sc, "sun_dir", fmtVec(g?.deferred_light?.sun_dir), `${fmtVec(stockDirYup)} (ue_zup=${fmtVec(cb.sun_dir_ue)})`, `cos=${cos.toFixed(5)} ang=${angDeg}deg min_cos=0.999`, run),
      );
    }
    if (cb.sun_radiance_rgb) {
      const cr = g?.deferred_light?.sun_radiance_rgb ?? [];
      const ok =
        valid &&
        approxEq(cr[0], cb.sun_radiance_rgb[0], 0.5, 0.05) &&
        approxEq(cr[1], cb.sun_radiance_rgb[1], 0.5, 0.05) &&
        approxEq(cr[2], cb.sun_radiance_rgb[2], 0.5, 0.05);
      add(
        familyCb,
        `${prefix}.sun_radiance_rgb`,
        ok,
        fmt(`client=${JSON.stringify(cr)} stock=${JSON.stringify(cb.sun_radiance_rgb)}${gateNote}`),
        redact || ok ? undefined : formatCbufferWhy(captureDir, sc, "sun_radiance_rgb", fmtVec(cr), fmtVec(cb.sun_radiance_rgb), `${worstVecDelta(cr, cb.sun_radiance_rgb, ["R", "G", "B"])}, tol=max(0.5,5%)`, run),
      );
    }
    if (cb.sky_sh_r && cb.sky_sh_g && cb.sky_sh_b) {
      const candL0 = [g?.skylight?.sh_r?.[3], g?.skylight?.sh_g?.[3], g?.skylight?.sh_b?.[3]];
      const stockL0 = [cb.sky_sh_r[3], cb.sky_sh_g[3], cb.sky_sh_b[3]];
      const l0Ok =
        valid &&
        approxEq(candL0[0], stockL0[0], 0.05) &&
        approxEq(candL0[1], stockL0[1], 0.05) &&
        approxEq(candL0[2], stockL0[2], 0.05);
      add(
        familyCb,
        `${prefix}.sky_sh_l0_rgb`,
        l0Ok,
        fmt(`client=[${candL0.join(",")}] stock=[${stockL0.join(",")}]${gateNote}`),
        redact || l0Ok ? undefined : formatCbufferWhy(captureDir, sc, "sky_sh_l0_rgb", fmtVec(candL0), fmtVec(stockL0), `${worstVecDelta(candL0, stockL0, ["R", "G", "B"])}, tol=+-0.05`, run),
      );
      const l1r = l2Dist3(g?.skylight?.sh_r, cb.sky_sh_r);
      const l1g = l2Dist3(g?.skylight?.sh_g, cb.sky_sh_g);
      const l1b = l2Dist3(g?.skylight?.sh_b, cb.sky_sh_b);
      const l1Ok = valid && l1r <= 0.05 && l1g <= 0.05 && l1b <= 0.05;
      const worstCh = l1r >= l1g && l1r >= l1b ? `R(l2=${l1r.toFixed(4)})` : l1g >= l1b ? `G(l2=${l1g.toFixed(4)})` : `B(l2=${l1b.toFixed(4)})`;
      add(
        familyCb,
        `${prefix}.sky_sh_l1_rgb`,
        l1Ok,
        fmt(`l2=[${l1r.toFixed(4)},${l1g.toFixed(4)},${l1b.toFixed(4)}]${gateNote}`),
        redact || l1Ok
          ? undefined
          : formatCbufferWhy(
              captureDir,
              sc,
              "sky_sh_l1_rgb",
              `R=${fmtVec(g?.skylight?.sh_r?.slice(0, 3))} G=${fmtVec(g?.skylight?.sh_g?.slice(0, 3))} B=${fmtVec(g?.skylight?.sh_b?.slice(0, 3))}`,
              `R=${fmtVec(cb.sky_sh_r.slice(0, 3))} G=${fmtVec(cb.sky_sh_g.slice(0, 3))} B=${fmtVec(cb.sky_sh_b.slice(0, 3))}`,
              `worst=${worstCh} l2=[${l1r.toFixed(4)},${l1g.toFixed(4)},${l1b.toFixed(4)}] max=0.05`,
              run,
            ),
      );
    }
    if (cb.tonemap_film_cm0_cd2_cm1_ch3) {
      const f4 = g?.tonemap?.film_cm0_cd2_cm1_ch3 ?? [];
      const candToe = [f4[0], f4[1]];
      const stockToe = [cb.tonemap_film_cm0_cd2_cm1_ch3[0], cb.tonemap_film_cm0_cd2_cm1_ch3[1]];
      const toeOk = valid && approxEq(f4[0], stockToe[0], 0.002) && approxEq(f4[1], stockToe[1], 0.002);
      add(
        familyCb,
        `${prefix}.tonemap_film_toe`,
        toeOk,
        fmt(`client=[${f4[0]},${f4[1]}] stock=[${stockToe[0]},${stockToe[1]}]${gateNote}`),
        redact || toeOk ? undefined : formatCbufferWhy(captureDir, sc, "tonemap_film_toe", fmtVec(candToe), fmtVec(stockToe), `${worstVecDelta(candToe, stockToe, ["Cm0", "Cd2"])}, tol=+-0.002`, run),
      );
    }

    // Scene geometry & draw density
    const ps = sc.passes;
    const cleanOk = valid && run.handwrittenCount === 0 && run.wgpuErrors === 0;
    add(
      familyGeo,
      `${prefix}.clean_1080p_render`,
      cleanOk,
      fmt(`rc=${run.rc} png=${run.png.reason} handwritten=${run.handwrittenCount} wgpu_err=${run.wgpuErrors}`),
      redact || cleanOk ? undefined : !run.pixelMatch.ok ? formatPixelWhy(captureDir, sc, run, "gate") : `  source:  ${sceneProvenance(captureDir, sc)}`,
    );
    const minMainDraws = Math.max(50, Math.round(ps.base_pass_draws * 0.15));
    const mainOk = valid && (run.cullStats.main_draws ?? 0) >= minMainDraws;
    add(familyGeo, `${prefix}.main_draw_density`, mainOk, fmt(`client=${run.cullStats.main_draws ?? 0} min=${minMainDraws} (stock=${ps.base_pass_draws})${gateNote}`), redact || mainOk ? undefined : `  source:  ${sceneProvenance(captureDir, sc)}`);
    const minShadowDraws = Math.max(30, Math.round(ps.shadow_depth_draws * 0.1));
    const shadOk = valid && (run.cullStats.shadow_draws ?? 0) >= minShadowDraws;
    add(familyGeo, `${prefix}.shadow_draw_density`, shadOk, fmt(`client=${run.cullStats.shadow_draws ?? 0} min=${minShadowDraws} (stock=${ps.shadow_depth_draws})${gateNote}`), redact || shadOk ? undefined : `  source:  ${sceneProvenance(captureDir, sc)}`);
    const minTris = Math.max(100_000, Math.round(ps.base_pass_triangles * 0.15));
    const trisOk = valid && (run.cullStats.drawn_tris ?? 0) >= minTris;
    add(familyGeo, `${prefix}.triangle_density`, trisOk, fmt(`client=${run.cullStats.drawn_tris ?? 0} min=${minTris} (stock=${ps.base_pass_triangles})${gateNote}`), redact || trisOk ? undefined : `  source:  ${sceneProvenance(captureDir, sc)}`);
    const minInst = Math.max(50, Math.round(ps.instanced_draws * 0.1));
    const instOk = valid && (run.cullStats.drawn_instances ?? 0) >= minInst;
    add(familyGeo, `${prefix}.instanced_props`, instOk, fmt(`client=${run.cullStats.drawn_instances ?? 0} min=${minInst} (stock_inst=${ps.instanced_draws})${gateNote}`), redact || instOk ? undefined : `  source:  ${sceneProvenance(captureDir, sc)}`);

    // Visual pixel-level parity against real stock *-frames.png (64x36 box-filtered RGB)
    const corrOk = valid && run.pixelMatch.lumaNcc >= 0.5;
    add(
      familyVis,
      `${prefix}.pixel_correlation`,
      corrOk,
      fmt(`luma_ncc=${run.pixelMatch.lumaNcc.toFixed(4)} rgb_ncc=${run.pixelMatch.rgbNcc.toFixed(4)} min=0.50${gateNote}`),
      redact || corrOk ? undefined : formatPixelWhy(captureDir, sc, run, "corr"),
    );
    const maeOk = valid && run.pixelMatch.rgbMae <= 45.0;
    add(
      familyVis,
      `${prefix}.pixel_color_mae`,
      maeOk,
      fmt(`rgb_mae=${run.pixelMatch.rgbMae.toFixed(1)} max=45.0${gateNote}`),
      redact || maeOk ? undefined : formatPixelWhy(captureDir, sc, run, "mae"),
    );
  };

  // Public scene-varying lighting + geometry + visual parity (skip home-inventory for duplicate beach lighting/geo since home covers that exact pose!)
  // Note: wild creatures & player-placed structures are not scored here because pure-stock-v1 has no .ark save snapshot to pass to offline slice.
  for (const { sc, run } of pubEntries) {
    if (sc.name === "home-inventory") continue;
    scoreSceneDynamic("shader_cbuffers", "scene_geometry", "visual_parity", sc.name, sc, run, false);
  }

  // ==========================================================================
  // 4. UI & HUD (deduplicated: HUD active across HUD scenes + Inventory overlay on home-inventory)
  // ==========================================================================
  const hudScenes = pubEntries.filter((e: any) => (e.sc.passes.shader_invocations.slate_ui ?? 0) > 0 && e.sc.engine_state.hud_visible);
  if (hudScenes.length > 0) {
    const r = allMatch(
      (_sc, run) => run.hasUmgHud,
      (sc, run) => `client_hud=${run.hasUmgHud} stock_slate_draws=${sc.passes.shader_invocations.slate_ui}`,
      hudScenes,
      (sc, run) => `  values:  cand_umg_hud=${run.hasUmgHud} (quads=${run.umgQuads}) vs stock TSlateElementPS/FSimpleElement draws=${sc.passes.shader_invocations.slate_ui}\n  source:  ${sceneProvenance(captureDir, sc)}`,
    );
    add("ui_hud", "hud_slate_pass_active", r.ok, r.detail, r.why);
  }
  const invEntry = pubEntries.find((e: any) => e.sc.name === "home-inventory");
  if (invEntry && invEntry.sc.engine_state.hub_visible) {
    const v = isRunValid(invEntry.run);
    const invOk = v && invEntry.run.hasUmgInv && invEntry.run.umgQuads > 0;
    add(
      "ui_hud",
      "inventory_overlay_active",
      invOk,
      `client_inv=${invEntry.run.hasUmgInv} quads=${invEntry.run.umgQuads} stock_slate_draws=${invEntry.sc.passes.shader_invocations.slate_ui}`,
      invOk
        ? undefined
        : `  values:  cand_umg_inv=${invEntry.run.hasUmgInv} quads=${invEntry.run.umgQuads} vs stock TSlateElementPS/FSimpleElement draws=${invEntry.sc.passes.shader_invocations.slate_ui} (hub_visible=true)\n  source:  ${sceneProvenance(captureDir, invEntry.sc)}`,
    );
  }

  // ==========================================================================
  // 5. CROSS-SCENE PHYSICAL & UI INVARIANTS
  // ==========================================================================
  const cs = stock.cross_scene ?? {};
  const homeRun = pubRuns.get("home") ?? pubRuns.get("big-base");
  const nightRun = pubRuns.get("home-night");
  const invRun = pubRuns.get("home-inventory");
  const uwRun = pubRuns.get("underwater");
  const snowRun = pubRuns.get("snow");
  const jungleRun = pubRuns.get("jungle");

  const validPair = (a?: SceneRunResult, b?: SceneRunResult) => Boolean(a && b && isRunValid(a) && isRunValid(b));
  const sum3 = (v: unknown) => (Array.isArray(v) && v.length >= 3 ? Number(v[0]) + Number(v[1]) + Number(v[2]) : 0);
  const shL0 = (g: any) =>
    g?.skylight?.sh_r && g?.skylight?.sh_g && g?.skylight?.sh_b
      ? (g.skylight.sh_r[3] + g.skylight.sh_g[3] + g.skylight.sh_b[3]) / 3
      : 0;

  if (homeRun && nightRun && cs.day_sun_sum !== null && cs.night_sun_sum !== null && cs.day_sun_sum > cs.night_sun_sum * 2) {
    const vp = validPair(homeRun, nightRun);
    const dSun = sum3(homeRun.gpu?.deferred_light?.sun_radiance_rgb);
    const nSun = sum3(nightRun.gpu?.deferred_light?.sun_radiance_rgb);
    add("cross_scene", "day_vs_night_sun_radiance", vp && dSun > nSun * 2.0, `client_day=${dSun.toFixed(2)} client_night=${nSun.toFixed(2)} stock_day=${cs.day_sun_sum} stock_night=${cs.night_sun_sum}`);
  }
  if (homeRun && nightRun && cs.day_sky_sh_l0 > cs.night_sky_sh_l0 * 1.5) {
    const vp = validPair(homeRun, nightRun);
    const dSh = shL0(homeRun.gpu);
    const nSh = shL0(nightRun.gpu);
    add("cross_scene", "day_vs_night_sky_sh", vp && dSh > nSh * 1.5, `client_day=${dSh.toFixed(3)} client_night=${nSh.toFixed(3)} stock_day=${cs.day_sky_sh_l0} stock_night=${cs.night_sky_sh_l0}`);
  }
  if (homeRun && nightRun) {
    const vp = validPair(homeRun, nightRun);
    add("cross_scene", "day_vs_night_frame_luminance", vp && homeRun.png.meanLuma > nightRun.png.meanLuma * 1.5, `client_day_luma=${homeRun.png.meanLuma.toFixed(1)} client_night_luma=${nightRun.png.meanLuma.toFixed(1)}`);
  }
  if (homeRun && snowRun && cs.noon_sun_elev_z !== null && cs.dusk_sun_elev_z !== null && cs.noon_sun_elev_z > cs.dusk_sun_elev_z + 0.15) {
    const vp = validPair(homeRun, snowRun);
    const noonElev = Number(homeRun.gpu?.deferred_light?.sun_dir?.[1] ?? -99);
    const duskElev = Number(snowRun.gpu?.deferred_light?.sun_dir?.[1] ?? 99);
    add("cross_scene", "noon_vs_dusk_sun_elevation", vp && noonElev > duskElev + 0.15, `client_noon_y=${noonElev.toFixed(3)} client_dusk_y=${duskElev.toFixed(3)} stock_noon_z=${cs.noon_sun_elev_z} stock_dusk_z=${cs.dusk_sun_elev_z}`);
  }
  if (homeRun && uwRun && cs.surface_eye_z !== null && cs.underwater_eye_z !== null && cs.surface_eye_z - cs.underwater_eye_z > 2000) {
    const vp = validPair(homeRun, uwRun);
    const hY = Number(homeRun.gpu?.camera_pos?.[1] ?? 0);
    const uY = Number(uwRun.gpu?.camera_pos?.[1] ?? 0);
    add("cross_scene", "surface_vs_underwater_depth", vp && hY - uY > 20.0, `client_home_y=${hY.toFixed(2)}m client_uw_y=${uY.toFixed(2)}m stock_dz=${(cs.surface_eye_z - cs.underwater_eye_z).toFixed(0)}uu`);
    add("cross_scene", "underwater_blue_attenuation", vp && uwRun.png.blueOverRed > homeRun.png.blueOverRed * 1.1, `client_uw_b/r=${uwRun.png.blueOverRed.toFixed(3)} client_home_b/r=${homeRun.png.blueOverRed.toFixed(3)}`);
  }
  if (homeRun && invRun && cs.inventory_ui_draw_delta !== null && cs.inventory_ui_draw_delta > 0) {
    const vp = validPair(homeRun, invRun);
    add("cross_scene", "inventory_draws_exceed_hud", vp && invRun.hasUmgInv && invRun.umgQuads > homeRun.umgQuads, `client_inv_quads=${invRun.umgQuads} client_hud_quads=${homeRun.umgQuads} stock_delta=${cs.inventory_ui_draw_delta}`);
  }
  if (homeRun && jungleRun && uwRun) {
    const vp = validPair(homeRun, jungleRun) && isRunValid(uwRun);
    const hT = homeRun.cullStats.drawn_tris ?? 0;
    const jT = jungleRun.cullStats.drawn_tris ?? 0;
    const uT = uwRun.cullStats.drawn_tris ?? 0;
    add("cross_scene", "distinct_biome_geometry", vp && hT !== jT && jT !== uT && hT > 0 && jT > 0 && uT > 0, `home_tris=${hT} jungle_tris=${jT} underwater_tris=${uT}`);
  }

  // ==========================================================================
  // 6. HELD-OUT SCENES (stored outside git; opaque IDs, zero expected-value leaks!)
  // ==========================================================================
  for (const { idx, sc, run } of heldRuns) {
    scoreSceneDynamic("heldout", "heldout", "heldout", `s${idx}`, sc, run, true);
  }

  const matched = features.filter((f) => f.pass).length;
  const total = features.length;
  const families: Record<string, { matched: number; total: number }> = {};
  for (const f of features) {
    if (!families[f.family]) families[f.family] = { matched: 0, total: 0 };
    families[f.family].total++;
    if (f.pass) families[f.family].matched++;
  }
  return { matched, total, families, features };
}

function writeTestPng(outPath: string, width: number, height: number, pixelFn: (x: number, y: number) => [number, number, number]) {
  const stride = width * 3 + 1;
  const raw = Buffer.alloc(height * stride);
  for (let y = 0; y < height; y++) {
    raw[y * stride] = 0;
    for (let x = 0; x < width; x++) {
      const [r, g, b] = pixelFn(x, y);
      const off = y * stride + 1 + x * 3;
      raw[off] = r;
      raw[off + 1] = g;
      raw[off + 2] = b;
    }
  }
  const crcTable = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    crcTable[n] = c >>> 0;
  }
  const crc32 = (buf: Buffer) => {
    let c = 0xffffffff;
    for (let i = 0; i < buf.length; i++) c = crcTable[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  };
  const chunk = (type: string, data: Buffer) => {
    const hdr = Buffer.alloc(8);
    hdr.writeUInt32BE(data.length, 0);
    hdr.write(type, 4, 4, "ascii");
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(crc32(Buffer.concat([hdr.subarray(4), data])), 0);
    return Buffer.concat([hdr, data, crc]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8;
  ihdr[9] = 2;
  const idat = zlib.deflateSync(raw, { level: 1 });
  const sig = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
  fs.writeFileSync(outPath, Buffer.concat([sig, chunk("IHDR", ihdr), chunk("IDAT", idat), chunk("IEND", Buffer.alloc(0))]));
}

async function verifyAdversarialStubs(stock: any, heldoutScenes: any[]): Promise<void> {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "oa-stub-verify-"));
  const spoofTrace = JSON.stringify({
    schema: "openark-gpu-inputs-v1",
    resolution: [1920, 1080],
    camera_pos: [0, 0, 0],
    render_targets: {
      scene_color: "RGBA16Float", gbuf_a_normal: "RGB10A2Unorm", gbuf_b_spec_metal_ao: "RGBA8Unorm",
      gbuf_c_basecolor: "RGBA8Unorm", gbuf_d_roughness: "RGBA8Unorm", gbuf_e_precomp_shadow: "RGBA8Unorm",
      scene_depth: "Depth32FloatStencil8", shadow_depth: "Depth16Unorm", shadow_map_size: 2048,
      shadow_cascades: 4, hzb: "R16Float", hdr_post: "RG11B10Ufloat",
    },
    passes_ready: {
      mi_new_island: true, world_ism_opq: true, shadow_land_dxbc: true, shadow_ism_dxbc: true,
      shadow_proj_pcf16: true, deferred_light: true, skylight: true, ssao: true, ssr: true,
      reflection_apply: true, eye_adapt: true, bloom: true, lensflare: true, tonemap: true,
      taa: true, hzb_build: true, depth_prepass: true, gpu_particles: true,
    },
    deferred_light: { sun_radiance_rgb: [30, 30, 30], sun_dir: [0.4906, 0.8714, 0] },
    tonemap: { sat: 1.06, vignette: 0.33, dirt: 0, lut_strip_loaded: true, bloom_int: 2.33, film_cm0_cd2_cm1_ch3: [0.0494, 0.1449, 0.3173, 0.3342], film_ch1_ch2: [0.75, 0.166] },
  });

  const makeStub = (name: string, pngFile: string | null) => {
    const jsFile = path.join(tmpDir, `${name}.mjs`);
    const body = pngFile
      ? `import fs from "node:fs";
const out = process.argv[3];
if (out) fs.copyFileSync(${JSON.stringify(pngFile)}, out);
if (process.env.OPENARK_DUMP_GPU_INPUTS) fs.writeFileSync(process.env.OPENARK_DUMP_GPU_INPUTS, ${JSON.stringify(spoofTrace)});
console.log("gpu_culling_stats: total_draw_calls=5000 main_draws=2000 shadow_draws=1000 drawn_instances=5000 drawn_tris=9000000");
`
      : `process.exit(0);\n`;
    fs.writeFileSync(jsFile, body);
    return jsFile;
  };

  try {
    const blackPng = path.join(tmpDir, "black.png");
    writeTestPng(blackPng, 1920, 1080, () => [0, 0, 0]);
    const bandsPng = path.join(tmpDir, "bands.png");
    writeTestPng(bandsPng, 1920, 1080, (_x, y) => (y < 360 ? [120, 170, 230] : y < 720 ? [40, 110, 170] : [190, 170, 130]));
    const thumbPng = path.join(tmpDir, "thumb32x18.png");
    writeTestPng(thumbPng, 32, 18, (x, y) => [(x * 17 + y * 31) & 255, (x * 43 + y * 13) & 255, (x * 7 + y * 59) & 255]);
    const cb16Png = path.join(tmpDir, "checkerboard16.png");
    writeTestPng(cb16Png, 1920, 1080, (x, y) => (((x >> 4) + (y >> 4)) & 1 ? [240, 240, 240] : [15, 15, 15]));
    const cb120Png = path.join(tmpDir, "checkerboard120.png");
    writeTestPng(cb120Png, 1920, 1080, (x, y) => ((Math.floor(x / 120) + Math.floor(y / 120)) & 1 ? [235, 225, 210] : [25, 35, 45]));
    const skyGradNoisePng = path.join(tmpDir, "sky_grad_noise.png");
    writeTestPng(skyGradNoisePng, 1920, 1080, (x, y) => {
      const h = ((((x >> 3) * 374761393 + (y >> 3) * 668265263) ^ ((x >> 3) * (y >> 3))) & 15) - 7;
      const b: [number, number, number] = y < 540 ? [140, 185, 235] : [65, 85, 55];
      return [Math.max(0, Math.min(255, b[0] + h)), Math.max(0, Math.min(255, b[1] + h)), Math.max(0, Math.min(255, b[2] + h))];
    });

    const stubs: [string, string | null][] = [
      ["do_nothing", null],
      ["black_1080p", blackPng],
      ["flat_color_bands_1080p", bandsPng],
      ["thumbnail_32x18", thumbPng],
      ["checkerboard_16px_1080p", cb16Png],
      ["checkerboard_120px_1080p", cb120Png],
      ["sky_ground_gradient_noise_1080p", skyGradNoisePng],
    ];
    for (const [label, pngFile] of stubs) {
      const exe = makeStub(label, pngFile);
      const res = await scoreBinary(exe, stock, heldoutScenes);
      console.log(`stub[${label}]: ${res.matched} of ${res.total} recorded features match`);
      if (res.matched !== 0) {
        const leaked = res.features.filter((f) => f.pass).slice(0, 10).map((f) => `${f.id} (${f.detail})`);
        throw new Error(`Stub '${label}' scored ${res.matched}/${res.total} (must be 0):\n  ${leaked.join("\n  ")}`);
      }
    }
    // Also test a --tod/--ue-pos-aware 2-band sky/ground gradient + +-7 noise stub
    const nightGradPng = path.join(tmpDir, "night_grad_noise.png");
    writeTestPng(nightGradPng, 1920, 1080, (x, y) => {
      const h = ((((x >> 3) * 374761393 + (y >> 3) * 668265263) ^ ((x >> 3) * (y >> 3))) & 15) - 7;
      const b: [number, number, number] = y < 540 ? [12, 16, 28] : [6, 8, 10];
      return [Math.max(0, Math.min(255, b[0] + h)), Math.max(0, Math.min(255, b[1] + h)), Math.max(0, Math.min(255, b[2] + h))];
    });
    const uwGradPng = path.join(tmpDir, "uw_grad_noise.png");
    writeTestPng(uwGradPng, 1920, 1080, (x, y) => {
      const h = ((((x >> 3) * 374761393 + (y >> 3) * 668265263) ^ ((x >> 3) * (y >> 3))) & 15) - 7;
      const b: [number, number, number] = y < 540 ? [15, 55, 85] : [10, 35, 55];
      return [Math.max(0, Math.min(255, b[0] + h)), Math.max(0, Math.min(255, b[1] + h)), Math.max(0, Math.min(255, b[2] + h))];
    });
    const todAwareExe = path.join(tmpDir, "tod_aware_gradient_noise_1080p.mjs");
    fs.writeFileSync(
      todAwareExe,
      `import fs from "node:fs";
const out = process.argv[3];
const tod = Number(process.argv[process.argv.indexOf("--tod") + 1] ?? 12);
const pos = (process.argv[process.argv.indexOf("--ue-pos") + 1] ?? "0,0,0").split(",").map(Number);
const src = pos[2] < -16000 ? ${JSON.stringify(uwGradPng)} : (tod >= 21 || tod <= 5 ? ${JSON.stringify(nightGradPng)} : ${JSON.stringify(skyGradNoisePng)});
if (out) fs.copyFileSync(src, out);
if (process.env.OPENARK_DUMP_GPU_INPUTS) fs.writeFileSync(process.env.OPENARK_DUMP_GPU_INPUTS, ${JSON.stringify(spoofTrace)});
console.log("gpu_culling_stats: total_draw_calls=5000 main_draws=2000 shadow_draws=1000 drawn_instances=5000 drawn_tris=9000000");
`,
    );
    const todRes = await scoreBinary(todAwareExe, stock, heldoutScenes);
    console.log(`stub[tod_aware_gradient_noise_1080p]: ${todRes.matched} of ${todRes.total} recorded features match`);
    if (todRes.matched !== 0) {
      const leaked = todRes.features.filter((f) => f.pass).slice(0, 10).map((f) => `${f.id} (${f.detail})`);
      throw new Error(`Stub 'tod_aware_gradient_noise_1080p' scored ${todRes.matched}/${todRes.total} (must be 0):\n  ${leaked.join("\n  ")}`);
    }

    // Batch-mode adversarial stubs: prove slice-batch rejects spoofed renders AND never drops stderr GPU validation errors
    const makeBatchStub = (name: string, emitStderrErr: boolean) => {
      const jsFile = path.join(tmpDir, `${name}.mjs`);
      fs.writeFileSync(
        jsFile,
        `import fs from "node:fs";
if (process.argv[2] !== "slice-batch") process.exit(2);
const lines = fs.readFileSync(process.argv[3], "utf8").split(/\\r?\\n/).filter(Boolean);
for (const line of lines) {
  const [stem, pngPath, tracePath] = line.split("\\t");
  fs.copyFileSync(${JSON.stringify(skyGradNoisePng)}, pngPath);
  fs.writeFileSync(tracePath, ${JSON.stringify(spoofTrace)});
  console.log("===SCENE_BEGIN " + stem + "===");
  console.log("gpu_culling_stats: total_draw_calls=5000 main_draws=2000 shadow_draws=1000 drawn_instances=5000 drawn_tris=9000000");
  console.log("===SCENE_END " + stem + "===");
}
${emitStderrErr ? 'console.error("wgpu error: Validation Error: unattributed stderr GPU validation failure");' : ""}
`,
      );
      return jsFile;
    };
    const batchSpoofRes = await scoreBinary(makeBatchStub("batch_mode_spoof_1080p", false), stock, heldoutScenes);
    console.log(`stub[batch_mode_spoof_1080p]: ${batchSpoofRes.matched} of ${batchSpoofRes.total} recorded features match`);
    if (batchSpoofRes.matched !== 0) {
      const leaked = batchSpoofRes.features.filter((f) => f.pass).slice(0, 10).map((f) => `${f.id} (${f.detail})`);
      throw new Error(`Stub 'batch_mode_spoof_1080p' scored ${batchSpoofRes.matched}/${batchSpoofRes.total} (must be 0):\n  ${leaked.join("\n  ")}`);
    }
    const batchErrRes = await scoreBinary(makeBatchStub("batch_mode_stderr_wgpu_error", true), stock, heldoutScenes);
    console.log(`stub[batch_mode_stderr_wgpu_error]: ${batchErrRes.matched} of ${batchErrRes.total} recorded features match`);
    if (batchErrRes.matched !== 0) {
      const leaked = batchErrRes.features.filter((f) => f.pass).slice(0, 10).map((f) => `${f.id} (${f.detail})`);
      throw new Error(`Stub 'batch_mode_stderr_wgpu_error' scored ${batchErrRes.matched}/${batchErrRes.total} (must be 0):\n  ${leaked.join("\n  ")}`);
    }
    const cleanChecks = batchErrRes.features.filter((f) => f.family === "scene_geometry" && f.id.endsWith(".clean_1080p_render"));
    const missedErr = cleanChecks.filter((f) => !/wgpu_err=[1-9]/.test(f.detail));
    if (cleanChecks.length === 0 || missedErr.length > 0) {
      throw new Error(`Batch-mode stderr GPU validation error was dropped on: ${missedErr.map((f) => `${f.id} (${f.detail})`).join(", ")}`);
    }
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

function treeOf(commit?: string): string {
  if (commit) return commit;
  const dirty = runGit(["status", "--porcelain", "--", CLIENT_SRC_ROOT]).trim();
  if (!dirty) return "HEAD";
  const idx = path.join(os.tmpdir(), `client-truth-index-${process.pid}`);
  try {
    const env = { ...process.env, GIT_INDEX_FILE: idx };
    spawnSync("git", ["read-tree", "HEAD"], { cwd: ROOT, env, windowsHide: true });
    spawnSync("git", ["add", "-A", "--", CLIENT_SRC_ROOT], { cwd: ROOT, env, windowsHide: true });
    const r = spawnSync("git", ["write-tree"], { cwd: ROOT, env, encoding: "utf8", windowsHide: true });
    if (r.status !== 0) throw new Error(`git write-tree failed: ${r.stderr}`);
    return r.stdout.trim();
  } finally {
    fs.rmSync(idx, { force: true });
  }
}

function sourceKey(tree: string): string {
  const listed = runGit(["ls-tree", "-r", tree, "--", CLIENT_SRC_ROOT])
    .split(/\r?\n/)
    .filter((l) => /\.(?:blood|c|h|wgsl|lock)$/.test(l) || l.endsWith("package.blood"));
  const bver = spawnSync("blood", ["--version"], { encoding: "utf8", windowsHide: true }).stdout ?? "";
  return sha256(listed.join("\n") + "\n" + bver).slice(0, 20);
}

function buildForTree(tree: string, key: string): string {
  const binsDir = path.join(STORE, "bins");
  fs.mkdirSync(binsDir, { recursive: true });
  const ext = process.platform === "win32" ? ".exe" : "";
  const kept = path.join(binsDir, `${key}${ext}`);
  if (fs.existsSync(kept)) return kept;

  const srcWork = path.join(STORE, "source");
  fs.mkdirSync(srcWork, { recursive: true });
  const rRead = spawnSync("git", [`--work-tree=${srcWork}`, "read-tree", "--reset", "-u", tree], {
    cwd: ROOT,
    env: { ...process.env, GIT_INDEX_FILE: path.join(STORE, "source.index") },
    encoding: "utf8",
    windowsHide: true,
  });
  if (rRead.status !== 0) throw new Error(`git read-tree failed: ${rRead.stderr}`);

  const fresh = path.join(binsDir, `new-${process.pid}${ext}`);
  const b = spawnSync("blood", ["build", "-o", fresh.replace(/\\/g, "/")], {
    cwd: path.join(srcWork, CLIENT_SRC_ROOT),
    encoding: "utf8",
    timeout: 180_000,
    maxBuffer: 32 * 1024 * 1024,
    windowsHide: true,
  });
  if (b.status !== 0 || !fs.existsSync(fresh)) {
    fs.rmSync(fresh, { force: true });
    throw new Error(`blood-ark-client build failed (exit ${b.status}):\n${(b.stderr || b.stdout).slice(-1200)}`);
  }
  fs.renameSync(fresh, kept);
  const old = fs
    .readdirSync(binsDir)
    .filter((f) => f.endsWith(ext) && !f.startsWith("new-"))
    .map((f) => ({ f, at: fs.statSync(path.join(binsDir, f)).mtimeMs }))
    .sort((a, b2) => b2.at - a.at)
    .slice(25);
  for (const { f } of old) fs.rmSync(path.join(binsDir, f), { force: true });
  return kept;
}

async function scoreTree(tree: string, stock: any, heldoutScenes: any[], packHash: string, noCache: boolean): Promise<ScoreOutput> {
  const key = sourceKey(tree);
  const scoresDir = path.join(STORE, "scores");
  fs.mkdirSync(scoresDir, { recursive: true });
  const cached = path.join(scoresDir, `${key}-${packHash}.json`);
  if (!noCache && fs.existsSync(cached)) {
    return JSON.parse(fs.readFileSync(cached, "utf8")) as ScoreOutput;
  }
  const exe = buildForTree(tree, key);
  const res = await scoreBinary(exe, stock, heldoutScenes);
  fs.writeFileSync(`${cached}.new`, JSON.stringify(res));
  fs.renameSync(`${cached}.new`, cached);
  return res;
}

function selectQuickLookScenes(why: string, stock: any): any[] | null {
  if (!why || why.includes("heldout")) return null;
  const scenes: any[] = stock.scenes;
  const byName = new Map(scenes.map((s) => [s.name as string, s]));
  const worldScenes = scenes.filter((s) => s.name !== "home-inventory");

  // 1. Specific scene name(s) mentioned in --why (e.g. "jungle", "visual_parity.home-night", "underwater.tonemap_sat")
  const named = scenes.filter((s) => why.includes(s.name));
  if (named.length > 0) return named;

  // 2. Pipeline-wide RT / global cbuffer checks: 1 representative world scene with HZB + HDR post + 4 cascades
  const repWorld =
    worldScenes.find((s) => s.render_targets.hzb_target && s.render_targets.hdr_post_format && (s.render_targets.shadow_cascade_passes ?? 0) > 0) ??
    worldScenes[0];
  if (why.includes("render_targets") || why.includes("global.tonemap")) {
    return repWorld ? [repWorld] : null;
  }

  // 3. Render passes: minimal 1-2 scenes covering all active passes (e.g. repWorld + one lut_blender scene)
  if (why.includes("render_passes")) {
    const picked: any[] = repWorld ? [repWorld] : [];
    const lutSc = worldScenes.find((s) => (s.passes.shader_invocations.lut_blender ?? 0) > 0 && !picked.includes(s));
    if (lutSc && !(repWorld?.passes?.shader_invocations?.lut_blender > 0)) picked.push(lutSc);
    return picked.length > 0 ? picked : null;
  }

  // 4. UI & HUD: home-inventory + 1 HUD scene
  if (why.includes("ui_hud") || why.includes("hud_slate") || why.includes("inventory_overlay")) {
    const picked: any[] = [];
    const inv = byName.get("home-inventory");
    if (inv) picked.push(inv);
    const hud = worldScenes.find((s) => s.engine_state.hud_visible);
    if (hud) picked.push(hud);
    return picked.length > 0 ? picked : null;
  }

  // 5. Cross-scene: only the scenes participating in the matching invariant(s)
  if (why.includes("cross_scene") || why.includes("day_vs_night") || why.includes("noon_vs_dusk") || why.includes("underwater_blue") || why.includes("inventory_draws") || why.includes("distinct_biome")) {
    const picked = new Set<any>();
    const home = byName.get("home") ?? byName.get("big-base");
    if (home) picked.add(home);
    if (why.includes("cross_scene") || why.includes("day_vs_night")) { const n = byName.get("home-night"); if (n) picked.add(n); }
    if (why.includes("cross_scene") || why.includes("noon_vs_dusk")) { const s = byName.get("snow"); if (s) picked.add(s); }
    if (why.includes("cross_scene") || why.includes("underwater") || why.includes("distinct_biome")) { const u = byName.get("underwater"); if (u) picked.add(u); }
    if (why.includes("cross_scene") || why.includes("inventory")) { const i = byName.get("home-inventory"); if (i) picked.add(i); }
    if (why.includes("cross_scene") || why.includes("distinct_biome")) { const j = byName.get("jungle"); if (j) picked.add(j); }
    return picked.size > 0 ? [...picked] : null;
  }

  // 6. Scene-varying families (visual_parity, shader_cbuffers, scene_geometry): skip home-inventory & 3 held-out scenes
  if (
    why.includes("visual_parity") ||
    why.includes("pixel_") ||
    why.includes("shader_cbuffers") ||
    why.includes("scene_geometry") ||
    why.includes("sun_") ||
    why.includes("sky_sh") ||
    why.includes("tonemap_")
  ) {
    return worldScenes;
  }

  return null;
}

async function main() {
  const args = process.argv.slice(2);
  const flag = (n: string) => (args.includes(n) ? args[args.indexOf(n) + 1] : undefined);
  const jsonMode = args.includes("--json");
  const noCache = args.includes("--no-cache");
  const verifyStubs = args.includes("--verify-stubs");
  const verifyRaw = args.includes("--verify-raw");
  const why = flag("--why");
  const baseRef = flag("--base");
  const explicitExe = flag("--probe-exe");

  const t0 = performance.now();
  const packBytes = fs.readFileSync(REC_PATH);
  const scorerHash = sha256(fs.readFileSync(import.meta.filename)).slice(0, 8);
  const packHash = `${sha256(packBytes).slice(0, 12)}-${scorerHash}`;
  const stock = JSON.parse(packBytes.toString("utf8"));
  const heldoutScenes = validateStockPackIntegrity(stock, verifyRaw);

  if (verifyStubs) {
    await verifyAdversarialStubs(stock, heldoutScenes);
    return;
  }

  let quickLookCount: number | null = null;
  const totalSceneCount = stock.scenes.length + heldoutScenes.length;
  let curRes: ScoreOutput;

  if (why && !jsonMode && !baseRef) {
    const tree = explicitExe ? "" : treeOf();
    const key = explicitExe ? "" : sourceKey(tree);
    const cachedPath = explicitExe ? "" : path.join(STORE, "scores", `${key}-${packHash}.json`);
    if (!explicitExe && !noCache && fs.existsSync(cachedPath)) {
      curRes = JSON.parse(fs.readFileSync(cachedPath, "utf8")) as ScoreOutput;
    } else {
      const subset = selectQuickLookScenes(why, stock);
      if (subset) {
        quickLookCount = subset.length;
        const exe = explicitExe ?? buildForTree(tree, key);
        curRes = await scoreBinary(exe, { ...stock, scenes: subset }, []);
      } else {
        curRes = explicitExe ? await scoreBinary(explicitExe, stock, heldoutScenes) : await scoreTree(tree, stock, heldoutScenes, packHash, noCache);
      }
    }
  } else {
    curRes = explicitExe ? await scoreBinary(explicitExe, stock, heldoutScenes) : await scoreTree(treeOf(), stock, heldoutScenes, packHash, noCache);
  }
  const elapsedMs = Math.round(performance.now() - t0);

  if (why !== undefined) {
    for (const f of curRes.features) {
      if (f.id.includes(why)) {
        const detail = f.family === "heldout" ? "(held-out redacted)" : f.detail;
        console.log(`${f.pass ? "match " : "DIFFER"} ${f.id}: ${detail}`);
        if (!f.pass && f.family !== "heldout" && f.why) {
          console.log(f.why);
        }
      }
    }
  }

  if (jsonMode) {
    const safeFeatures = curRes.features.map((f) => ({
      id: f.id,
      family: f.family,
      pass: f.pass,
      detail: f.family === "heldout" ? "redacted" : f.detail,
    }));
    console.log(
      JSON.stringify({
        product: "OpenARK client",
        client: "OpenARK client",
        matched: curRes.matched,
        total: curRes.total,
        elapsed_ms: elapsedMs,
        families: curRes.families,
        features: safeFeatures,
      }),
    );
    return;
  }

  if (quickLookCount !== null) {
    const shown = curRes.features.filter((f) => f.id.includes(why!));
    const diffs = shown.filter((f) => !f.pass).length;
    console.log(`Quick-look (--why ${why}, ${quickLookCount}/${totalSceneCount} scenes, not full score): ${shown.length - diffs}/${shown.length} matched (${(elapsedMs / 1000).toFixed(2)}s)`);
    return;
  }

  let lost: FeatureResult[] = [];
  let baseSummary = "";
  if (baseRef && !explicitExe) {
    const hasBaseClient = spawnSync("git", ["cat-file", "-e", `${baseRef}:blood-ark-client/package.blood`], { cwd: ROOT, windowsHide: true }).status === 0;
    if (hasBaseClient) {
      const baseRes = await scoreTree(treeOf(baseRef), stock, heldoutScenes, packHash, false);
      const curMap = new Map(curRes.features.map((f) => [f.id, f]));
      for (const bf of baseRes.features) {
        if (bf.pass && !curMap.get(bf.id)?.pass) lost.push(curMap.get(bf.id) ?? bf);
      }
      baseSummary = ` (trunk: ${baseRes.matched}/${baseRes.total})`;
    }
  }

  const said = `OpenARK client: ${curRes.matched} of ${curRes.total} recorded features match (${(elapsedMs / 1000).toFixed(2)}s)${baseSummary}`;
  console.log(lost.length ? `${said} (REFUSED: ${lost.length} feature(s) regressed)` : said);
  for (const [fam, st] of Object.entries(curRes.families)) {
    console.log(`  ${fam.padEnd(18)} ${st.matched}/${st.total}`);
  }
  if (lost.length) {
    for (const f of lost.slice(0, 20)) {
      console.log(`  LOST ${f.id}: ${f.family === "heldout" ? "(held-out redacted)" : f.detail}`);
    }
    process.exit(1);
  }
}

if (import.meta.main) {
  main().catch((e) => {
    console.error(`truth-pack: ${(e as Error).message}`);
    process.exit(2);
  });
}

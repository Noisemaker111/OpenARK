/**
 * Minimal pure-TS 8-bit RGB/RGBA PNG decoder and regional/structural frame metrics.
 * Used identically by truth-pack/record.ts (on real Stock ARK captures) and
 * truth-pack/score.ts (on Blood client renders) with zero external dependencies.
 */
import fs from "node:fs";
import zlib from "node:zlib";

export interface FrameMetrics {
  width: number;
  height: number;
  mean_rgb: [number, number, number];
  std_rgb: [number, number, number];
  lum_mean: number;
  lum_p10: number;
  lum_p50: number;
  lum_p90: number;
  sky_rgb: [number, number, number];
  mid_rgb: [number, number, number];
  bot_rgb: [number, number, number];
  grid_w: number;
  grid_h: number;
  /** Downsampled 32x18 RGB grid (values 0..255, length = 32*18*3). */
  grid_rgb: number[];
}

function paeth(a: number, b: number, c: number): number {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  if (pa <= pb && pa <= pc) return a;
  if (pb <= pc) return b;
  return c;
}

export function decodePngRgb(pngPath: string): { width: number; height: number; rgb: Uint8Array } {
  const buf = fs.readFileSync(pngPath);
  if (buf.length < 33 || buf.readUInt32BE(0) !== 0x89504e47 || buf.readUInt32BE(4) !== 0x0d0a1a0a) {
    throw new Error(`Not a valid PNG: ${pngPath}`);
  }
  let pos = 8;
  let width = 0;
  let height = 0;
  let bitDepth = 0;
  let colorType = 0;
  const idatChunks: Buffer[] = [];
  while (pos + 12 <= buf.length) {
    const len = buf.readUInt32BE(pos);
    const type = buf.subarray(pos + 4, pos + 8).toString("ascii");
    const data = buf.subarray(pos + 8, pos + 8 + len);
    pos += 12 + len;
    if (type === "IHDR") {
      width = data.readUInt32BE(0);
      height = data.readUInt32BE(4);
      bitDepth = data[8];
      colorType = data[9];
    } else if (type === "IDAT") {
      idatChunks.push(data);
    } else if (type === "IEND") {
      break;
    }
  }
  if (bitDepth !== 8 || (colorType !== 2 && colorType !== 6)) {
    throw new Error(`Unsupported PNG format (depth=${bitDepth}, colorType=${colorType}) in ${pngPath}`);
  }
  const bpp = colorType === 6 ? 4 : 3;
  const stride = width * bpp;
  const raw = zlib.inflateSync(Buffer.concat(idatChunks));
  const recon = new Uint8Array(height * stride);
  let srcOff = 0;
  for (let y = 0; y < height; y++) {
    const filter = raw[srcOff++];
    const rowOff = y * stride;
    const prevOff = (y - 1) * stride;
    for (let x = 0; x < stride; x++) {
      const byte = raw[srcOff++];
      const a = x >= bpp ? recon[rowOff + x - bpp] : 0;
      const b = y > 0 ? recon[prevOff + x] : 0;
      const c = x >= bpp && y > 0 ? recon[prevOff + x - bpp] : 0;
      let val = byte;
      if (filter === 1) val = (byte + a) & 0xff;
      else if (filter === 2) val = (byte + b) & 0xff;
      else if (filter === 3) val = (byte + ((a + b) >> 1)) & 0xff;
      else if (filter === 4) val = (byte + paeth(a, b, c)) & 0xff;
      recon[rowOff + x] = val;
    }
  }
  if (bpp === 3) return { width, height, rgb: recon };
  const rgb = new Uint8Array(width * height * 3);
  for (let i = 0, j = 0; i < recon.length; i += 4, j += 3) {
    rgb[j] = recon[i];
    rgb[j + 1] = recon[i + 1];
    rgb[j + 2] = recon[i + 2];
  }
  return { width, height, rgb };
}

function round4(n: number): number {
  return Math.round(n * 10000) / 10000;
}

export function computeFrameMetrics(pngPath: string): FrameMetrics {
  const { width, height, rgb } = decodePngRgb(pngPath);
  const totalPx = width * height;
  const skyEndY = Math.floor(height * 0.35);
  const midEndY = Math.floor(height * 0.65);

  let sumR = 0, sumG = 0, sumB = 0;
  let sumR2 = 0, sumG2 = 0, sumB2 = 0;
  let sumLum = 0;
  let skyR = 0, skyG = 0, skyB = 0, skyN = 0;
  let midR = 0, midG = 0, midB = 0, midN = 0;
  let botR = 0, botG = 0, botB = 0, botN = 0;
  const lumHist = new Uint32Array(256);

  const gw = 32;
  const gh = 18;
  const gridSum = new Float64Array(gw * gh * 3);
  const gridCnt = new Uint32Array(gw * gh);

  for (let y = 0; y < height; y++) {
    const gy = Math.min(gh - 1, Math.floor((y * gh) / height));
    const isSky = y < skyEndY;
    const isMid = !isSky && y < midEndY;
    for (let x = 0; x < width; x++) {
      const idx = (y * width + x) * 3;
      const r = rgb[idx] / 255;
      const g = rgb[idx + 1] / 255;
      const b = rgb[idx + 2] / 255;
      sumR += r; sumG += g; sumB += b;
      sumR2 += r * r; sumG2 += g * g; sumB2 += b * b;
      const lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
      sumLum += lum;
      lumHist[Math.min(255, Math.max(0, Math.round(lum * 255)))]++;

      if (isSky) { skyR += r; skyG += g; skyB += b; skyN++; }
      else if (isMid) { midR += r; midG += g; midB += b; midN++; }
      else { botR += r; botG += g; botB += b; botN++; }

      const gx = Math.min(gw - 1, Math.floor((x * gw) / width));
      const gIdx = gy * gw + gx;
      gridSum[gIdx * 3] += rgb[idx];
      gridSum[gIdx * 3 + 1] += rgb[idx + 1];
      gridSum[gIdx * 3 + 2] += rgb[idx + 2];
      gridCnt[gIdx]++;
    }
  }

  const mR = sumR / totalPx, mG = sumG / totalPx, mB = sumB / totalPx;
  const sR = Math.sqrt(Math.max(0, sumR2 / totalPx - mR * mR));
  const sG = Math.sqrt(Math.max(0, sumG2 / totalPx - mG * mG));
  const sB = Math.sqrt(Math.max(0, sumB2 / totalPx - mB * mB));

  const pct = (p: number) => {
    const target = totalPx * p;
    let acc = 0;
    for (let i = 0; i < 256; i++) {
      acc += lumHist[i];
      if (acc >= target) return round4(i / 255);
    }
    return 1.0;
  };

  const gridRgb: number[] = [];
  for (let i = 0; i < gw * gh; i++) {
    const c = gridCnt[i] || 1;
    gridRgb.push(
      Math.round(gridSum[i * 3] / c),
      Math.round(gridSum[i * 3 + 1] / c),
      Math.round(gridSum[i * 3 + 2] / c),
    );
  }

  return {
    width,
    height,
    mean_rgb: [round4(mR), round4(mG), round4(mB)],
    std_rgb: [round4(sR), round4(sG), round4(sB)],
    lum_mean: round4(sumLum / totalPx),
    lum_p10: pct(0.10),
    lum_p50: pct(0.50),
    lum_p90: pct(0.90),
    sky_rgb: [round4(skyR / skyN), round4(skyG / skyN), round4(skyB / skyN)],
    mid_rgb: [round4(midR / midN), round4(midG / midN), round4(midB / midN)],
    bot_rgb: [round4(botR / botN), round4(botG / botN), round4(botB / botN)],
    grid_w: gw,
    grid_h: gh,
    grid_rgb: gridRgb,
  };
}

export function compareGrids(a: number[], b: number[]): { mae: number; corr: number } {
  const n = Math.min(a.length, b.length);
  if (n === 0) return { mae: 1, corr: 0 };
  let sumAbs = 0;
  let meanA = 0;
  let meanB = 0;
  for (let i = 0; i < n; i++) {
    const va = a[i] / 255;
    const vb = b[i] / 255;
    sumAbs += Math.abs(va - vb);
    meanA += va;
    meanB += vb;
  }
  meanA /= n;
  meanB /= n;
  let num = 0, denA = 0, denB = 0;
  for (let i = 0; i < n; i++) {
    const da = a[i] / 255 - meanA;
    const db = b[i] / 255 - meanB;
    num += da * db;
    denA += da * da;
    denB += db * db;
  }
  const denom = Math.sqrt(denA * denB);
  return {
    mae: round4(sumAbs / n),
    corr: denom > 1e-9 ? round4(num / denom) : 0,
  };
}

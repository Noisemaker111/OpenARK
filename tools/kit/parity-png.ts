// parity-png.ts — Shared zero-dep PNG->RGBA decoder + pixel helpers for the ASA/ASE parity oracles
// (extracted from asa-render/tools/parity-oracle.ts; ASE twin shared these bodies).
// `verboseErrors` preserves each engine's original PNG error-message text exactly.
import { inflateSync } from "node:zlib";

export type RgbaBuffer = Uint8Array | Uint8ClampedArray;

export interface DecodedRgbaImage {
  width: number;
  height: number;
  rgba: Uint8Array;
}

function paethPredictor(a: number, b: number, c: number): number {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  if (pa <= pb && pa <= pc) return a;
  if (pb <= pc) return b;
  return c;
}

export function decodePngRgbaCore(pngBytes: Uint8Array, opts: { verboseErrors?: boolean } = {}): DecodedRgbaImage {
  const verboseErrors = opts.verboseErrors ?? true;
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
  if (interlace !== 0) throw new Error(verboseErrors ? `Unsupported interlaced PNG (interlace=${interlace})` : "Unsupported interlaced PNG");
  if (colorType !== 2 && colorType !== 6) {
    throw new Error(verboseErrors ? `Unsupported PNG colorType=${colorType} (expected 2=RGB or 6=RGBA)` : `Unsupported PNG colorType=${colorType} (expected 2 or 6)`);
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
    throw new Error(verboseErrors ? `PNG decompressed buffer too small (${raw.length} < ${height * (stride + 1)})` : "PNG decompressed buffer too small");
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
          throw new Error(verboseErrors ? `Invalid PNG scanline filter ${filter} at row ${y}` : `Invalid PNG filter ${filter} at row ${y}`);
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

const REDMEAN_MAX_DIST = Math.sqrt(9 * 255 * 255); // ~765.0

export function validateRgbaDimensions(buf: RgbaBuffer, w: number, h: number, label: string): void {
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

export function sortedPercentile(sorted: number[], pct: number): number {
  if (sorted.length === 0) return 0;
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((pct / 100) * sorted.length) - 1));
  return sorted[idx];
}

export function roundNum(v: number, digits = 5): number {
  const factor = 10 ** digits;
  return Math.round(v * factor) / factor;
}

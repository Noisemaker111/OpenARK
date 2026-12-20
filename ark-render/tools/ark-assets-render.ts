// Pure TypeScript contact sheet renderer, 5x7 bitmap font, and color sampler for ark-assets.
import { deflateSync } from "node:zlib";
import type { ExtractedTexture } from "./gen-map-art.ts";

// ============================================================================
// Pure TypeScript 32-bit RGBA PNG Encoder (preserves UI transparency)
// ============================================================================

const PNG_SIG = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);

const CRC_TABLE = new Uint32Array(256);
for (let n = 0; n < 256; n++) {
  let c = n;
  for (let k = 0; k < 8; k++) c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  CRC_TABLE[n] = c >>> 0;
}

function crc32(buf: Uint8Array): number {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type: string, data: Uint8Array): Buffer {
  const b = Buffer.allocUnsafe(12 + data.length);
  b.writeUInt32BE(data.length, 0);
  b.write(type, 4, 4, "ascii");
  b.set(data, 8);
  b.writeUInt32BE(crc32(b.subarray(4, 8 + data.length)), 8 + data.length);
  return b;
}

/** Encodes RGBA8 pixels into a true 32-bit RGBA PNG (colorType=6) using Sub scanline filtering. */
export function encodePngRgba(rgba: Uint8Array, width: number, height: number, level = 6): Buffer {
  const stride = width * 4 + 1;
  const raw = Buffer.allocUnsafe(stride * height);
  for (let y = 0; y < height; y++) {
    const rowOff = y * stride;
    raw[rowOff] = 1; // PNG filter type 1: Sub (bpp = 4)
    let pr = 0;
    let pg = 0;
    let pb = 0;
    let pa = 0;
    const srcRow = y * width * 4;
    for (let x = 0; x < width; x++) {
      const si = srcRow + x * 4;
      const r = rgba[si];
      const g = rgba[si + 1];
      const b = rgba[si + 2];
      const a = rgba[si + 3];
      const di = rowOff + 1 + x * 4;
      raw[di] = (r - pr) & 0xff;
      raw[di + 1] = (g - pg) & 0xff;
      raw[di + 2] = (b - pb) & 0xff;
      raw[di + 3] = (a - pa) & 0xff;
      pr = r;
      pg = g;
      pb = b;
      pa = a;
    }
  }

  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // color type: Truecolor + Alpha (RGBA)
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;

  return Buffer.concat([
    PNG_SIG,
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", deflateSync(raw, { level })),
    pngChunk("IEND", new Uint8Array(0)),
  ]);
}

// ============================================================================
// Pure TypeScript Contact Sheet Renderer (with built-in 5x7 bitmap font)
// ============================================================================

/** Compact 5x7 pixel font for ASCII 32..126 (5 bytes/char, each byte = 7-bit vertical column, LSB = top). */
const FONT_5X7: Record<string, readonly number[]> = {
  " ": [0x00, 0x00, 0x00, 0x00, 0x00],
  "!": [0x00, 0x00, 0x5f, 0x00, 0x00],
  "#": [0x14, 0x7f, 0x14, 0x7f, 0x14],
  "%": [0x23, 0x13, 0x08, 0x64, 0x62],
  "&": [0x36, 0x49, 0x55, 0x22, 0x50],
  "(": [0x00, 0x1c, 0x22, 0x41, 0x00],
  ")": [0x00, 0x41, 0x22, 0x1c, 0x00],
  "*": [0x14, 0x08, 0x3e, 0x08, 0x14],
  "+": [0x08, 0x08, 0x3e, 0x08, 0x08],
  ",": [0x00, 0x50, 0x30, 0x00, 0x00],
  "-": [0x08, 0x08, 0x08, 0x08, 0x08],
  ".": [0x00, 0x60, 0x60, 0x00, 0x00],
  "/": [0x20, 0x10, 0x08, 0x04, 0x02],
  "0": [0x3e, 0x51, 0x49, 0x45, 0x3e],
  "1": [0x00, 0x42, 0x7f, 0x40, 0x00],
  "2": [0x42, 0x61, 0x51, 0x49, 0x46],
  "3": [0x21, 0x41, 0x45, 0x4b, 0x31],
  "4": [0x18, 0x14, 0x12, 0x7f, 0x10],
  "5": [0x27, 0x45, 0x45, 0x45, 0x39],
  "6": [0x3c, 0x4a, 0x49, 0x49, 0x30],
  "7": [0x01, 0x71, 0x09, 0x05, 0x03],
  "8": [0x36, 0x49, 0x49, 0x49, 0x36],
  "9": [0x06, 0x49, 0x49, 0x29, 0x1e],
  ":": [0x00, 0x36, 0x36, 0x00, 0x00],
  ";": [0x00, 0x56, 0x36, 0x00, 0x00],
  "=": [0x14, 0x14, 0x14, 0x14, 0x14],
  "?": [0x02, 0x01, 0x51, 0x09, 0x06],
  "@": [0x32, 0x49, 0x79, 0x41, 0x3e],
  A: [0x7e, 0x11, 0x11, 0x11, 0x7e],
  B: [0x7f, 0x49, 0x49, 0x49, 0x36],
  C: [0x3e, 0x41, 0x41, 0x41, 0x22],
  D: [0x7f, 0x41, 0x41, 0x22, 0x1c],
  E: [0x7f, 0x49, 0x49, 0x49, 0x41],
  F: [0x7f, 0x09, 0x09, 0x09, 0x01],
  G: [0x3e, 0x41, 0x49, 0x49, 0x7a],
  H: [0x7f, 0x08, 0x08, 0x08, 0x7f],
  I: [0x00, 0x41, 0x7f, 0x41, 0x00],
  J: [0x20, 0x40, 0x41, 0x3f, 0x01],
  K: [0x7f, 0x08, 0x14, 0x22, 0x41],
  L: [0x7f, 0x40, 0x40, 0x40, 0x40],
  M: [0x7f, 0x02, 0x0c, 0x02, 0x7f],
  N: [0x7f, 0x04, 0x08, 0x10, 0x7f],
  O: [0x3e, 0x41, 0x41, 0x41, 0x3e],
  P: [0x7f, 0x09, 0x09, 0x09, 0x06],
  Q: [0x3e, 0x41, 0x51, 0x21, 0x5e],
  R: [0x7f, 0x09, 0x19, 0x29, 0x46],
  S: [0x46, 0x49, 0x49, 0x49, 0x31],
  T: [0x01, 0x01, 0x7f, 0x01, 0x01],
  U: [0x3f, 0x40, 0x40, 0x40, 0x3f],
  V: [0x1f, 0x20, 0x40, 0x20, 0x1f],
  W: [0x3f, 0x40, 0x38, 0x40, 0x3f],
  X: [0x63, 0x14, 0x08, 0x14, 0x63],
  Y: [0x07, 0x08, 0x70, 0x08, 0x07],
  Z: [0x61, 0x51, 0x49, 0x45, 0x43],
  "[": [0x00, 0x7f, 0x41, 0x41, 0x00],
  "]": [0x00, 0x41, 0x41, 0x7f, 0x00],
  _: [0x40, 0x40, 0x40, 0x40, 0x40],
  a: [0x20, 0x54, 0x54, 0x54, 0x78],
  b: [0x7f, 0x48, 0x44, 0x44, 0x38],
  c: [0x38, 0x44, 0x44, 0x44, 0x20],
  d: [0x38, 0x44, 0x44, 0x48, 0x7f],
  e: [0x38, 0x54, 0x54, 0x54, 0x18],
  f: [0x08, 0x7e, 0x09, 0x01, 0x02],
  g: [0x0c, 0x52, 0x52, 0x52, 0x3e],
  h: [0x7f, 0x08, 0x04, 0x04, 0x78],
  i: [0x00, 0x44, 0x7d, 0x40, 0x00],
  j: [0x20, 0x40, 0x44, 0x3d, 0x00],
  k: [0x7f, 0x10, 0x28, 0x44, 0x00],
  l: [0x00, 0x41, 0x7f, 0x40, 0x00],
  m: [0x7c, 0x04, 0x18, 0x04, 0x78],
  n: [0x7c, 0x08, 0x04, 0x04, 0x78],
  o: [0x38, 0x44, 0x44, 0x44, 0x38],
  p: [0x7c, 0x14, 0x14, 0x14, 0x08],
  q: [0x08, 0x14, 0x14, 0x18, 0x7c],
  r: [0x7c, 0x08, 0x04, 0x04, 0x08],
  s: [0x48, 0x54, 0x54, 0x54, 0x20],
  t: [0x04, 0x3f, 0x44, 0x40, 0x20],
  u: [0x3c, 0x40, 0x40, 0x20, 0x7c],
  v: [0x1c, 0x20, 0x40, 0x20, 0x1c],
  w: [0x3c, 0x40, 0x30, 0x40, 0x3c],
  x: [0x44, 0x28, 0x10, 0x28, 0x44],
  y: [0x0c, 0x50, 0x50, 0x50, 0x3c],
  z: [0x44, 0x64, 0x54, 0x4c, 0x44],
  "|": [0x00, 0x00, 0x7f, 0x00, 0x00],
  "~": [0x08, 0x04, 0x08, 0x10, 0x08],
};

function drawRect(
  dst: Uint8Array,
  W: number,
  H: number,
  x0: number,
  y0: number,
  w: number,
  h: number,
  r: number,
  g: number,
  b: number,
  a = 255,
): void {
  const xa = Math.max(0, x0);
  const ya = Math.max(0, y0);
  const xb = Math.min(W, x0 + w);
  const yb = Math.min(H, y0 + h);
  for (let y = ya; y < yb; y++) {
    for (let x = xa; x < xb; x++) {
      const i = (y * W + x) * 4;
      dst[i] = r;
      dst[i + 1] = g;
      dst[i + 2] = b;
      dst[i + 3] = a;
    }
  }
}

function drawText(
  dst: Uint8Array,
  W: number,
  H: number,
  x: number,
  y: number,
  text: string,
  r: number,
  g: number,
  b: number,
  maxWidth: number,
): void {
  const maxChars = Math.max(1, Math.floor(maxWidth / 6));
  const clipped =
    text.length > maxChars
      ? maxChars >= 3
        ? `${text.slice(0, maxChars - 2)}..`
        : text.slice(0, maxChars)
      : text;
  let cx = x;
  for (let i = 0; i < clipped.length; i++) {
    const ch = clipped[i];
    const glyph = FONT_5X7[ch] ?? FONT_5X7[ch.toUpperCase()] ?? FONT_5X7["?"];
    for (let col = 0; col < 5; col++) {
      const px = cx + col;
      if (px < 0 || px >= W) continue;
      const bits = glyph[col];
      for (let row = 0; row < 7; row++) {
        if ((bits & (1 << row)) === 0) continue;
        const py = y + row;
        if (py < 0 || py >= H) continue;
        const di = (py * W + px) * 4;
        dst[di] = r;
        dst[di + 1] = g;
        dst[di + 2] = b;
        dst[di + 3] = 255;
      }
    }
    cx += 6;
  }
}

/** Alpha-blends a source RGBA texture scaled (aspect-preserving) onto a destination RGBA canvas. */
function blitTextureFitted(
  dst: Uint8Array,
  dstW: number,
  dstH: number,
  boxX: number,
  boxY: number,
  boxW: number,
  boxH: number,
  src: Uint8Array,
  srcW: number,
  srcH: number,
): void {
  const scale = Math.min(boxW / srcW, boxH / srcH);
  const outW = Math.max(1, Math.round(srcW * scale));
  const outH = Math.max(1, Math.round(srcH * scale));
  const offX = boxX + Math.floor((boxW - outW) / 2);
  const offY = boxY + Math.floor((boxH - outH) / 2);
  // Nearest-neighbor when upscaling tiny 9-slice borders so crisp edges stay sharp; bilinear when downscaling
  const nearest = scale >= 1.5;

  for (let dy = 0; dy < outH; dy++) {
    const py = offY + dy;
    if (py < 0 || py >= dstH) continue;
    const sy = ((dy + 0.5) / outH) * srcH - 0.5;
    for (let dx = 0; dx < outW; dx++) {
      const px = offX + dx;
      if (px < 0 || px >= dstW) continue;
      const sx = ((dx + 0.5) / outW) * srcW - 0.5;

      let sr: number;
      let sg: number;
      let sb: number;
      let sa: number;
      if (nearest) {
        const ix = Math.max(0, Math.min(srcW - 1, Math.round(sx)));
        const iy = Math.max(0, Math.min(srcH - 1, Math.round(sy)));
        const si = (iy * srcW + ix) * 4;
        sr = src[si];
        sg = src[si + 1];
        sb = src[si + 2];
        sa = src[si + 3];
      } else {
        const cx = Math.max(0, Math.min(srcW - 1.0001, sx));
        const cy = Math.max(0, Math.min(srcH - 1.0001, sy));
        const x0 = cx | 0;
        const y0 = cy | 0;
        const x1 = Math.min(srcW - 1, x0 + 1);
        const y1 = Math.min(srcH - 1, y0 + 1);
        const tx = cx - x0;
        const ty = cy - y0;
        const w00 = (1 - tx) * (1 - ty);
        const w10 = tx * (1 - ty);
        const w01 = (1 - tx) * ty;
        const w11 = tx * ty;
        const i00 = (y0 * srcW + x0) * 4;
        const i10 = (y0 * srcW + x1) * 4;
        const i01 = (y1 * srcW + x0) * 4;
        const i11 = (y1 * srcW + x1) * 4;
        sr = src[i00] * w00 + src[i10] * w10 + src[i01] * w01 + src[i11] * w11;
        sg = src[i00 + 1] * w00 + src[i10 + 1] * w10 + src[i01 + 1] * w01 + src[i11 + 1] * w11;
        sb = src[i00 + 2] * w00 + src[i10 + 2] * w10 + src[i01 + 2] * w01 + src[i11 + 2] * w11;
        sa = src[i00 + 3] * w00 + src[i10 + 3] * w10 + src[i01 + 3] * w01 + src[i11 + 3] * w11;
      }

      const alpha = sa / 255;
      const inv = 1 - alpha;
      const di = (py * dstW + px) * 4;
      dst[di] = Math.round(sr * alpha + dst[di] * inv);
      dst[di + 1] = Math.round(sg * alpha + dst[di + 1] * inv);
      dst[di + 2] = Math.round(sb * alpha + dst[di + 2] * inv);
      dst[di + 3] = 255;
    }
  }
}

export interface SheetTileInput {
  label: string;
  sublabel: string;
  texture: ExtractedTexture;
}

export interface RenderedSheet {
  width: number;
  height: number;
  cols: number;
  rows: number;
  png: Buffer;
}

/** Renders a labeled dark-mode contact sheet PNG from decoded textures with alpha checkerboard tiles. */
export function renderContactSheet(
  tiles: readonly SheetTileInput[],
  opts: { tileSize?: number; title?: string; maxCols?: number } = {},
): RenderedSheet {
  if (tiles.length === 0) {
    throw new Error("cannot render contact sheet with 0 tiles");
  }
  const tile = Math.max(32, Math.min(256, opts.tileSize ?? 96));
  const maxCols = Math.max(1, opts.maxCols ?? 6);
  const cols = Math.min(tiles.length, Math.min(maxCols, Math.ceil(Math.sqrt(tiles.length))));
  const rows = Math.ceil(tiles.length / cols);

  const pad = 10;
  const cellPad = 6;
  const labelH = 26;
  const headerH = opts.title ? 24 : 0;
  const cellW = Math.max(tile + cellPad * 2, 112);
  const cellH = tile + cellPad * 2 + labelH;
  const width = pad + cols * (cellW + pad);
  const height = headerH + pad + rows * (cellH + pad);

  const canvas = new Uint8Array(width * height * 4);
  drawRect(canvas, width, height, 0, 0, width, height, 18, 22, 31, 255);

  if (opts.title) {
    drawRect(canvas, width, height, 0, 0, width, headerH, 24, 30, 42, 255);
    drawRect(canvas, width, height, 0, headerH - 1, width, 1, 45, 56, 78, 255);
    drawText(canvas, width, height, pad, 9, opts.title, 224, 234, 246, width - pad * 2);
  }

  for (let idx = 0; idx < tiles.length; idx++) {
    const col = idx % cols;
    const row = Math.floor(idx / cols);
    const cx = pad + col * (cellW + pad);
    const cy = headerH + pad + row * (cellH + pad);

    // Cell border + body
    drawRect(canvas, width, height, cx, cy, cellW, cellH, 46, 56, 74, 255);
    drawRect(canvas, width, height, cx + 1, cy + 1, cellW - 2, cellH - 2, 25, 31, 43, 255);

    // Alpha checkerboard inside preview box
    const bx = cx + Math.floor((cellW - tile) / 2);
    const by = cy + cellPad;
    const chk = 8;
    for (let py = 0; py < tile; py++) {
      for (let px = 0; px < tile; px++) {
        const even = (((px >> 3) + (py >> 3)) & 1) === 0;
        const di = ((by + py) * width + (bx + px)) * 4;
        if (even) {
          canvas[di] = 31; canvas[di + 1] = 38; canvas[di + 2] = 52; canvas[di + 3] = 255;
        } else {
          canvas[di] = 40; canvas[di + 1] = 48; canvas[di + 2] = 65; canvas[di + 3] = 255;
        }
      }
    }

    const item = tiles[idx];
    blitTextureFitted(
      canvas,
      width,
      height,
      bx,
      by,
      tile,
      tile,
      item.texture.rgba,
      item.texture.width,
      item.texture.height,
    );

    const ly = by + tile + 5;
    drawText(canvas, width, height, cx + 5, ly, item.label, 230, 238, 248, cellW - 10);
    drawText(canvas, width, height, cx + 5, ly + 11, item.sublabel, 140, 158, 184, cellW - 10);
  }

  return {
    width,
    height,
    cols,
    rows,
    png: encodePngRgba(canvas, width, height, 6),
  };
}

// ============================================================================
// Dominant & Border RGBA Color Sampling (for UI Kit Manifest)
// ============================================================================

export interface SampledTextureColors {
  dominant_rgba: [number, number, number, number];
  dominant_hex: string;
  border_rgba: [number, number, number, number];
  border_hex: string;
}

export function rgbaToHex([r, g, b, a]: readonly [number, number, number, number]): string {
  const h = (v: number) => Math.max(0, Math.min(255, Math.round(v))).toString(16).padStart(2, "0");
  return `#${h(r)}${h(g)}${h(b)}${h(a)}`;
}

/** Samples dominant visible RGBA (5-bit RGB histogram mode) and perimeter border RGBA of a decoded texture. */
export function sampleTextureColors(rgba: Uint8Array, width: number, height: number): SampledTextureColors {
  // 1. Dominant visible color via quantized RGB555 bucket voting (weighted by alpha)
  const buckets = new Map<number, { w: number; r: number; g: number; b: number; a: number; cnt: number }>();
  let totalR = 0;
  let totalG = 0;
  let totalB = 0;
  let totalA = 0;
  const totalPx = width * height;

  for (let i = 0; i < totalPx; i++) {
    const p = i * 4;
    const r = rgba[p];
    const g = rgba[p + 1];
    const b = rgba[p + 2];
    const a = rgba[p + 3];
    totalR += r;
    totalG += g;
    totalB += b;
    totalA += a;
    if (a < 16) continue;
    const key = ((r >> 3) << 10) | ((g >> 3) << 5) | (b >> 3);
    const weight = a / 255;
    let slot = buckets.get(key);
    if (!slot) {
      slot = { w: 0, r: 0, g: 0, b: 0, a: 0, cnt: 0 };
      buckets.set(key, slot);
    }
    slot.w += weight;
    slot.r += r * weight;
    slot.g += g * weight;
    slot.b += b * weight;
    slot.a += a;
    slot.cnt++;
  }

  let dominant: [number, number, number, number];
  if (buckets.size > 0) {
    let best = buckets.values().next().value!;
    for (const slot of buckets.values()) {
      if (slot.w > best.w) best = slot;
    }
    dominant = [
      Math.round(best.r / best.w),
      Math.round(best.g / best.w),
      Math.round(best.b / best.w),
      Math.round(best.a / best.cnt),
    ];
  } else if (totalPx > 0) {
    dominant = [
      Math.round(totalR / totalPx),
      Math.round(totalG / totalPx),
      Math.round(totalB / totalPx),
      Math.round(totalA / totalPx),
    ];
  } else {
    dominant = [0, 0, 0, 0];
  }

  // 2. Border RGBA sampled around the 1px outer perimeter (prefer visible edge pixels)
  let br = 0;
  let bg = 0;
  let bb = 0;
  let ba = 0;
  let bVis = 0;
  let ar = 0;
  let ag = 0;
  let ab = 0;
  let aa = 0;
  let aCnt = 0;

  const visit = (x: number, y: number) => {
    const p = (y * width + x) * 4;
    const r = rgba[p];
    const g = rgba[p + 1];
    const b = rgba[p + 2];
    const a = rgba[p + 3];
    ar += r; ag += g; ab += b; aa += a; aCnt++;
    if (a >= 16) {
      br += r; bg += g; bb += b; ba += a; bVis++;
    }
  };
  for (let x = 0; x < width; x++) {
    visit(x, 0);
    if (height > 1) visit(x, height - 1);
  }
  for (let y = 1; y < height - 1; y++) {
    visit(0, y);
    if (width > 1) visit(width - 1, y);
  }

  const border: [number, number, number, number] =
    bVis > 0
      ? [Math.round(br / bVis), Math.round(bg / bVis), Math.round(bb / bVis), Math.round(ba / bVis)]
      : aCnt > 0
        ? [Math.round(ar / aCnt), Math.round(ag / aCnt), Math.round(ab / aCnt), Math.round(aa / aCnt)]
        : [0, 0, 0, 0];

  return {
    dominant_rgba: dominant,
    dominant_hex: rgbaToHex(dominant),
    border_rgba: border,
    border_hex: rgbaToHex(border),
  };
}

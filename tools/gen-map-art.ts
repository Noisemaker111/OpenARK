#!/usr/bin/env bun
// Generates rectified stylized + topographic terrain map PNGs from ARK .uasset textures and uploads to VPS /srv/ark/maps-art/.
/**
 * Pure Bun + TypeScript map-tile pipeline for `crates/ark-render/src/map/tiles.rs` and
 * `GET /maps-art/{file}` (`crates/panel/src/routes/mod.rs`).
 *
 * Extracts official cooked UE4.5-ARK `UTexture2D` map assets (`PF_DXT1` / `PF_DXT5` / `PF_B8G8R8A8`)
 * directly from the read-only Steam ARK install, rectifies Wildcard's `pagesTop` 10..90 grid
 * to exact `[0..100]` GPS -> `[0..1]` UV alignment, removes margin UI clutter (`LAT`/`LON`/tabs/brackets),
 * and writes both:
 *   - `<Map>_stylized.png` (crisp rectified warm hand-drawn ARK map)
 *   - `<Map>_terrain.png`  (vibrant full-color topographic relief map with bathymetric ocean)
 *
 * Falls back cleanly to deterministic procedural map art when `ARK_DIR` or a texture is absent.
 */
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { deflateSync } from "node:zlib";
import { resolveArkDir } from "./lib/env.ts";
import { packDeltaFiles, shQuote, sshRun } from "./lib/ssh.ts";

export const CLUSTER_MAPS = [
  "TheIsland",
  "Ragnarok",
  "Aberration_P",
  "Extinction",
  "Genesis",
  "Gen2",
] as const;

export type ClusterMapSlug = (typeof CLUSTER_MAPS)[number];
export type MapArtMode = "stylized" | "terrain";

export interface GpsUvRect {
  u0: number;
  u1: number;
  v0: number;
  v1: number;
}

/**
 * Exact UV bounds of GPS `(Lon 0..100, Lat 0..100)` measured across Wildcard's shared
 * `pagesTop_Clean_MAP_BC` / `Ragnarok_Map_Blank_Darker` template used by all 6 official maps:
 *   Lon 10..90 = 0.1143..0.9048 (step 0.09881/10 deg) => Lon 0 = 0.0155, Lon 100 = 1.0036
 *   Lat 10..90 = 0.1162..0.8926 (step 0.09705/10 deg) => Lat 0 = 0.0191, Lat 100 = 0.9897
 */
export const PARCHMENT_GPS_RECT: GpsUvRect = {
  u0: 0.0155,
  u1: 1.0036,
  v0: 0.0191,
  v1: 0.9897,
};

export interface MapArtSpec {
  slug: ClusterMapSlug;
  title: string;
  /** Relative path under `<ARK_DIR>/ShooterGame/Content/` to the official hand-drawn map `.uasset`. */
  uassetRel: string;
  /** Relative path under `<ARK_DIR>/ShooterGame/Content/` to the matching blank parchment template. */
  cleanTemplateRel: string;
  /** Visual environment theme used for ocean/void separation & topographic shading. */
  bgKind: "ocean" | "cavern" | "wasteland" | "simulation" | "ship";
  /**
   * How terrain vs ocean/void is segmented for `<Map>_terrain.png`:
   * - `painted-ocean`: map paints its own teal ocean + pale land/snow (TheIsland)
   * - `parchment-ocean`: unpainted blank parchment IS the ocean (Ragnarok)
   * - `parchment-void`: unpainted blank parchment IS cavern void (Aberration_P)
   * - `frame-void`: entire interior `playableRect` is solid terrain; only margin outside is void (Extinction/Genesis/Gen2)
   */
  terrainMaskMode: "painted-ocean" | "parchment-ocean" | "parchment-void" | "frame-void";
  /** Playable bounding box in rectified `[0..1]` UV coordinates (used by `frame-void` / `painted-ocean`). */
  playableRect: GpsUvRect;
  /** GPS rect inside the source texture corresponding to `(0..100, 0..100)`. */
  gpsRect: GpsUvRect;
}

const DEFAULT_CLEAN_TEMPLATE = "PrimalEarth/WeaponGPS/Textures/pagesTop_Clean_MAP_BC.uasset";

export const MAP_ART_SPECS: Record<ClusterMapSlug, MapArtSpec> = {
  TheIsland: {
    slug: "TheIsland",
    title: "The Island",
    uassetRel: "PrimalEarth/WeaponGPS/Textures/pagesTopSnow_Drawn_MAP_BC.uasset",
    cleanTemplateRel: DEFAULT_CLEAN_TEMPLATE,
    bgKind: "ocean",
    terrainMaskMode: "painted-ocean",
    // Tightened inside Wildcard's painted teal watercolor perimeter so zero outer parchment or L-bracket leaks.
    playableRect: { u0: 0.096, u1: 0.872, v0: 0.095, v1: 0.903 },
    gpsRect: PARCHMENT_GPS_RECT,
  },
  Ragnarok: {
    slug: "Ragnarok",
    title: "Ragnarok",
    uassetRel: "Mods/Ragnarok/Custom_Assets/Map/RagMap_SE_REV.uasset",
    cleanTemplateRel: "Mods/Ragnarok/Custom_Assets/Map/Ragnarok_Map_Blank_Darker.uasset",
    bgKind: "ocean",
    terrainMaskMode: "parchment-ocean",
    playableRect: { u0: 0.095, u1: 0.915, v0: 0.075, v1: 0.905 },
    gpsRect: PARCHMENT_GPS_RECT,
  },
  Aberration_P: {
    slug: "Aberration_P",
    title: "Aberration",
    uassetRel: "Aberration/WeaponMap/Textures/MapAberrationTwitchCon.uasset",
    cleanTemplateRel: DEFAULT_CLEAN_TEMPLATE,
    bgKind: "cavern",
    terrainMaskMode: "parchment-void",
    playableRect: { u0: 0.085, u1: 0.915, v0: 0.065, v1: 0.915 },
    gpsRect: PARCHMENT_GPS_RECT,
  },
  Extinction: {
    slug: "Extinction",
    title: "Extinction",
    uassetRel: "Extinction/WeaponMap/Textures/T_PagesTop_GPSExtinction_D_1024x1024.uasset",
    cleanTemplateRel: DEFAULT_CLEAN_TEMPLATE,
    bgKind: "wasteland",
    terrainMaskMode: "frame-void",
    playableRect: { u0: 0.096, u1: 0.912, v0: 0.082, v1: 0.902 },
    gpsRect: PARCHMENT_GPS_RECT,
  },
  Genesis: {
    slug: "Genesis",
    title: "Genesis Part 1",
    uassetRel: "Genesis/UI/Map/GenesisHandmadeMapV1.uasset",
    cleanTemplateRel: DEFAULT_CLEAN_TEMPLATE,
    bgKind: "simulation",
    terrainMaskMode: "frame-void",
    playableRect: { u0: 0.096, u1: 0.912, v0: 0.076, v1: 0.902 },
    gpsRect: PARCHMENT_GPS_RECT,
  },
  Gen2: {
    slug: "Gen2",
    title: "Genesis Part 2",
    uassetRel: "Genesis2/UI/Gen2_Map.uasset",
    cleanTemplateRel: DEFAULT_CLEAN_TEMPLATE,
    bgKind: "ship",
    terrainMaskMode: "frame-void",
    playableRect: { u0: 0.024, u1: 0.962, v0: 0.082, v1: 0.892 },
    gpsRect: PARCHMENT_GPS_RECT,
  },
};

/** Mirrors `crates/ark-render/src/map/tiles.rs` (`sanitize_map_slug` + `{slug}_{mode}.png`). */
export function sanitizeMapSlug(mapName: string): string {
  const clean = mapName.replace(/[^A-Za-z0-9_-]/g, "");
  return clean.length === 0 ? "TheIsland" : clean;
}

export function mapArtFilename(mapSlug: string, mode: MapArtMode): string {
  return `${sanitizeMapSlug(mapSlug)}_${mode}.png`;
}

export function expectedMapArtFiles(maps: readonly string[] = CLUSTER_MAPS): string[] {
  const out: string[] = [];
  for (const m of maps) {
    out.push(mapArtFilename(m, "stylized"));
    out.push(mapArtFilename(m, "terrain"));
  }
  return out;
}

// ============================================================================
// Pure TypeScript UE4.5-ARK UTexture2D (.uasset) Extractor + BC1/BC3 Decoder
// ============================================================================

const PACKAGE_FILE_TAG = 0x9e2a83c1;
const BULKDATA_FORCE_INLINE = 0x40;

export interface ExtractedTexture {
  width: number;
  height: number;
  pixelFormat: string;
  rgba: Uint8Array;
}

function decodeRgb565(c: number): [number, number, number] {
  const r5 = (c >> 11) & 31;
  const g6 = (c >> 5) & 63;
  const b5 = c & 31;
  return [(r5 << 3) | (r5 >> 2), (g6 << 2) | (g6 >> 4), (b5 << 3) | (b5 >> 2)];
}

/** Decodes BC1 / DXT1 compressed blocks into tightly packed RGBA8. */
export function decodeDxt1(src: Uint8Array, width: number, height: number): Uint8Array {
  const out = new Uint8Array(width * height * 4);
  const bx = (width + 3) >> 2;
  const by = (height + 3) >> 2;
  let off = 0;
  for (let ty = 0; ty < by; ty++) {
    for (let tx = 0; tx < bx; tx++) {
      if (off + 8 > src.length) return out;
      const c0 = src[off] | (src[off + 1] << 8);
      const c1 = src[off + 2] | (src[off + 3] << 8);
      const bits = (src[off + 4] | (src[off + 5] << 8) | (src[off + 6] << 16) | (src[off + 7] << 24)) >>> 0;
      off += 8;
      const [r0, g0, b0] = decodeRgb565(c0);
      const [r1, g1, b1] = decodeRgb565(c1);
      const r2 = c0 > c1 ? ((2 * r0 + r1 + 1) / 3) | 0 : (r0 + r1) >> 1;
      const g2 = c0 > c1 ? ((2 * g0 + g1 + 1) / 3) | 0 : (g0 + g1) >> 1;
      const b2 = c0 > c1 ? ((2 * b0 + b1 + 1) / 3) | 0 : (b0 + b1) >> 1;
      const r3 = c0 > c1 ? ((r0 + 2 * r1 + 1) / 3) | 0 : 0;
      const g3 = c0 > c1 ? ((g0 + 2 * g1 + 1) / 3) | 0 : 0;
      const b3 = c0 > c1 ? ((b0 + 2 * b1 + 1) / 3) | 0 : 0;
      const a3 = c0 > c1 ? 255 : 0;

      for (let py = 0; py < 4; py++) {
        const y = ty * 4 + py;
        if (y >= height) continue;
        for (let px = 0; px < 4; px++) {
          const x = tx * 4 + px;
          if (x >= width) continue;
          const idx = (bits >>> ((py * 4 + px) * 2)) & 3;
          const di = (y * width + x) * 4;
          if (idx === 0) {
            out[di] = r0; out[di + 1] = g0; out[di + 2] = b0; out[di + 3] = 255;
          } else if (idx === 1) {
            out[di] = r1; out[di + 1] = g1; out[di + 2] = b1; out[di + 3] = 255;
          } else if (idx === 2) {
            out[di] = r2; out[di + 1] = g2; out[di + 2] = b2; out[di + 3] = 255;
          } else {
            out[di] = r3; out[di + 1] = g3; out[di + 2] = b3; out[di + 3] = a3;
          }
        }
      }
    }
  }
  return out;
}

/** Decodes BC3 / DXT5 compressed blocks into tightly packed RGBA8. */
export function decodeDxt5(src: Uint8Array, width: number, height: number): Uint8Array {
  const out = new Uint8Array(width * height * 4);
  const bx = (width + 3) >> 2;
  const by = (height + 3) >> 2;
  const apal = new Uint8Array(8);
  let off = 0;
  for (let ty = 0; ty < by; ty++) {
    for (let tx = 0; tx < bx; tx++) {
      if (off + 16 > src.length) return out;
      const a0 = src[off];
      const a1 = src[off + 1];
      const abitsLo = (src[off + 2] | (src[off + 3] << 8) | (src[off + 4] << 16)) >>> 0;
      const abitsHi = (src[off + 5] | (src[off + 6] << 8) | (src[off + 7] << 16)) >>> 0;
      apal[0] = a0;
      apal[1] = a1;
      if (a0 > a1) {
        for (let i = 1; i <= 6; i++) apal[i + 1] = (((7 - i) * a0 + i * a1 + 3) / 7) | 0;
      } else {
        for (let i = 1; i <= 4; i++) apal[i + 1] = (((5 - i) * a0 + i * a1 + 2) / 5) | 0;
        apal[6] = 0;
        apal[7] = 255;
      }

      const c0 = src[off + 8] | (src[off + 9] << 8);
      const c1 = src[off + 10] | (src[off + 11] << 8);
      const bits = (src[off + 12] | (src[off + 13] << 8) | (src[off + 14] << 16) | (src[off + 15] << 24)) >>> 0;
      off += 16;
      const [r0, g0, b0] = decodeRgb565(c0);
      const [r1, g1, b1] = decodeRgb565(c1);
      const r2 = ((2 * r0 + r1 + 1) / 3) | 0;
      const g2 = ((2 * g0 + g1 + 1) / 3) | 0;
      const b2 = ((2 * b0 + b1 + 1) / 3) | 0;
      const r3 = ((r0 + 2 * r1 + 1) / 3) | 0;
      const g3 = ((g0 + 2 * g1 + 1) / 3) | 0;
      const b3 = ((b0 + 2 * b1 + 1) / 3) | 0;

      for (let py = 0; py < 4; py++) {
        const y = ty * 4 + py;
        if (y >= height) continue;
        for (let px = 0; px < 4; px++) {
          const x = tx * 4 + px;
          if (x >= width) continue;
          const k = py * 4 + px;
          const aIdx = k < 8 ? (abitsLo >>> (k * 3)) & 7 : (abitsHi >>> ((k - 8) * 3)) & 7;
          const cIdx = (bits >>> (k * 2)) & 3;
          const di = (y * width + x) * 4;
          if (cIdx === 0) {
            out[di] = r0; out[di + 1] = g0; out[di + 2] = b0;
          } else if (cIdx === 1) {
            out[di] = r1; out[di + 1] = g1; out[di + 2] = b1;
          } else if (cIdx === 2) {
            out[di] = r2; out[di + 1] = g2; out[di + 2] = b2;
          } else {
            out[di] = r3; out[di + 1] = g3; out[di + 2] = b3;
          }
          out[di + 3] = apal[aIdx];
        }
      }
    }
  }
  return out;
}

/** Decodes uncompressed BGRA8 (`PF_B8G8R8A8`) into tightly packed RGBA8. */
export function decodeBgra8(src: Uint8Array, width: number, height: number): Uint8Array {
  const n = width * height * 4;
  const out = new Uint8Array(n);
  const lim = Math.min(n, src.length - (src.length % 4));
  for (let i = 0; i < lim; i += 4) {
    out[i] = src[i + 2];
    out[i + 1] = src[i + 1];
    out[i + 2] = src[i];
    out[i + 3] = src[i + 3];
  }
  return out;
}

/**
 * Extracts and decodes the highest-resolution mip from a cooked UE4.5-ARK `UTexture2D` `.uasset`.
 * Supports both `BULKDATA_ForceInlinePayload` (`0x40`) and end-of-file bulk payloads (`0x01`)
 * with `PF_DXT1`, `PF_DXT5`, and `PF_B8G8R8A8`.
 */
export function extractTexture2DFromUasset(buf: Buffer): ExtractedTexture {
  if (buf.length < 180) throw new Error("uasset too small");
  let pos = 0;
  const u32 = () => { const v = buf.readUInt32LE(pos); pos += 4; return v; };
  const i32 = () => { const v = buf.readInt32LE(pos); pos += 4; return v; };
  const fstr = () => {
    const n = i32();
    if (n === 0) return "";
    if (n > 0) {
      const s = buf.subarray(pos, pos + n - 1).toString("utf8");
      pos += n;
      return s;
    }
    const c = -n;
    const s = buf.subarray(pos, pos + (c - 1) * 2).toString("utf16le");
    pos += c * 2;
    return s;
  };

  const tag = u32();
  if (tag !== PACKAGE_FILE_TAG) {
    throw new Error(`invalid uasset magic 0x${tag.toString(16)}`);
  }
  i32(); // legacyFileVersion
  i32(); // legacyUe3Version
  i32(); // fileVersionUe4
  i32(); // fileVersionLicenseeUe4
  const customCount = i32();
  pos += customCount * 20;
  const totalHeaderSize = i32();
  fstr(); // folderName
  u32(); // packageFlags
  i32(); // nameCount
  const nameOffset = i32();
  const bulkDataStartOffset = Number(buf.readBigInt64LE(nameOffset - 16));

  const formats = ["PF_DXT1", "PF_DXT5", "PF_B8G8R8A8"];
  let fmtIdx = -1;
  let pixelFormat = "";
  for (const f of formats) {
    const idx = buf.indexOf(f, totalHeaderSize);
    if (idx >= totalHeaderSize && (fmtIdx < 0 || idx < fmtIdx)) {
      fmtIdx = idx;
      pixelFormat = f;
    }
  }
  if (fmtIdx < 0) {
    throw new Error("no supported pixel format (PF_DXT1/PF_DXT5/PF_B8G8R8A8) found in uasset");
  }

  const p = fmtIdx - 4;
  const fmtStrLen = buf.readInt32LE(p);
  const q = p + 4 + fmtStrLen;
  // FTexturePlatformData: FirstMipToSerialize (i32), Mips.Num() (i32)
  const numMips = buf.readInt32LE(q + 4);
  if (numMips <= 0 || numMips > 32) {
    throw new Error(`unexpected mip count ${numMips}`);
  }

  let mp = q + 8;
  for (let m = 0; m < numMips; m++) {
    mp += 4; // bCooked
    const bulkFlags = buf.readUInt32LE(mp); mp += 4;
    mp += 4; // elementCount
    const sizeOnDisk = buf.readInt32LE(mp); mp += 4;
    const offsetInFile = Number(buf.readBigInt64LE(mp)); mp += 8;

    let dataOffset: number;
    if ((bulkFlags & BULKDATA_FORCE_INLINE) !== 0) {
      dataOffset = mp;
      mp += sizeOnDisk;
    } else {
      dataOffset = bulkDataStartOffset + offsetInFile;
    }
    const mipW = buf.readInt32LE(mp); mp += 4;
    const mipH = buf.readInt32LE(mp); mp += 4;

    if (sizeOnDisk > 0 && mipW > 0 && mipH > 0 && dataOffset >= 0 && dataOffset + sizeOnDisk <= buf.length) {
      const raw = buf.subarray(dataOffset, dataOffset + sizeOnDisk);
      let rgba: Uint8Array;
      if (pixelFormat === "PF_DXT1") {
        rgba = decodeDxt1(raw, mipW, mipH);
      } else if (pixelFormat === "PF_DXT5") {
        rgba = decodeDxt5(raw, mipW, mipH);
      } else {
        rgba = decodeBgra8(raw, mipW, mipH);
      }
      return { width: mipW, height: mipH, pixelFormat, rgba };
    }
  }
  throw new Error("no valid mip payload found in uasset");
}

// ============================================================================
// Pure TypeScript PNG Encoder & Header Validator (zero native dependencies)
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

function paethPredictor(a: number, b: number, c: number): number {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  if (pa <= pb && pa <= pc) return a;
  if (pb <= pc) return b;
  return c;
}

/**
 * Encodes opaque RGBA8 pixels into a compact 24-bit RGB PNG using per-scanline adaptive
 * filtering (None / Sub / Up / Average / Paeth) and deflate compression.
 */
export function encodePngRgb(rgba: Uint8Array, width: number, height: number, level = 9): Buffer {
  const rowBytes = width * 3;
  const stride = rowBytes + 1;
  const raw = Buffer.allocUnsafe(stride * height);
  const prevRow = new Uint8Array(rowBytes);
  const currRow = new Uint8Array(rowBytes);
  const candidates = [
    new Uint8Array(rowBytes),
    new Uint8Array(rowBytes),
    new Uint8Array(rowBytes),
    new Uint8Array(rowBytes),
    new Uint8Array(rowBytes),
  ];

  for (let y = 0; y < height; y++) {
    const srcRow = y * width * 4;
    for (let x = 0; x < width; x++) {
      const si = srcRow + x * 4;
      const di = x * 3;
      currRow[di] = rgba[si];
      currRow[di + 1] = rgba[si + 1];
      currRow[di + 2] = rgba[si + 2];
    }

    let bestFilter = 0;
    let bestScore = Number.POSITIVE_INFINITY;
    for (let f = 0; f < 5; f++) {
      const cand = candidates[f];
      let score = 0;
      for (let i = 0; i < rowBytes; i++) {
        const cur = currRow[i];
        const a = i >= 3 ? currRow[i - 3] : 0;
        const b = prevRow[i];
        const c = i >= 3 ? prevRow[i - 3] : 0;
        let pred = 0;
        if (f === 1) pred = a;
        else if (f === 2) pred = b;
        else if (f === 3) pred = (a + b) >> 1;
        else if (f === 4) pred = paethPredictor(a, b, c);
        const diff = (cur - pred) & 0xff;
        cand[i] = diff;
        score += diff < 128 ? diff : 256 - diff;
      }
      if (score < bestScore) {
        bestScore = score;
        bestFilter = f;
      }
    }

    const rowOff = y * stride;
    raw[rowOff] = bestFilter;
    raw.set(candidates[bestFilter], rowOff + 1);
    prevRow.set(currRow);
  }

  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 2; // color type: Truecolor RGB
  ihdr[10] = 0; // compression: deflate
  ihdr[11] = 0; // filter: adaptive
  ihdr[12] = 0; // interlace: none

  return Buffer.concat([
    PNG_SIG,
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", deflateSync(raw, { level })),
    pngChunk("IEND", new Uint8Array(0)),
  ]);
}

export interface PngHeaderInfo {
  width: number;
  height: number;
  bitDepth: number;
  colorType: number;
}

/** Parses and validates a PNG buffer's signature, IHDR chunk, and CRC. */
export function parsePngHeader(buf: Uint8Array): PngHeaderInfo {
  const b = Buffer.from(buf.buffer, buf.byteOffset, buf.byteLength);
  if (b.length < 33) throw new Error("PNG buffer too small");
  if (!b.subarray(0, 8).equals(PNG_SIG)) throw new Error("invalid PNG signature");
  const ihdrLen = b.readUInt32BE(8);
  const ihdrType = b.subarray(12, 16).toString("ascii");
  if (ihdrType !== "IHDR" || ihdrLen !== 13) {
    throw new Error(`invalid IHDR chunk (${ihdrType}, len=${ihdrLen})`);
  }
  const expectedCrc = b.readUInt32BE(29);
  const actualCrc = crc32(b.subarray(12, 29));
  if (expectedCrc !== actualCrc) {
    throw new Error(`IHDR CRC mismatch (expected 0x${expectedCrc.toString(16)}, got 0x${actualCrc.toString(16)})`);
  }
  return {
    width: b.readUInt32BE(16),
    height: b.readUInt32BE(20),
    bitDepth: b[24],
    colorType: b[25],
  };
}

// ============================================================================
// GPS Rectification, Margin UI Cleanup, Stylized & Topographic Terrain Render
// ============================================================================

function clampByte(v: number): number {
  return v <= 0 ? 0 : v >= 255 ? 255 : Math.round(v);
}

function clamp01(v: number): number {
  return v <= 0 ? 0 : v >= 1 ? 1 : v;
}

function smoothstep(e0: number, e1: number, x: number): number {
  const t = clamp01((x - e0) / (e1 - e0));
  return t * t * (3 - 2 * t);
}

function lumOf(r: number, g: number, b: number): number {
  return r * 0.299 + g * 0.587 + b * 0.114;
}

function rgbToHsl(r: number, g: number, b: number): [number, number, number] {
  const rn = r / 255;
  const gn = g / 255;
  const bn = b / 255;
  const max = Math.max(rn, gn, bn);
  const min = Math.min(rn, gn, bn);
  const l = (max + min) * 0.5;
  if (max === min) return [0, 0, l];
  const d = max - min;
  const s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
  let h = 0;
  if (max === rn) h = (gn - bn) / d + (gn < bn ? 6 : 0);
  else if (max === gn) h = (bn - rn) / d + 2;
  else h = (rn - gn) / d + 4;
  return [h / 6, s, l];
}

function hslToRgb(h: number, s: number, l: number): [number, number, number] {
  if (s <= 0) {
    const v = clampByte(l * 255);
    return [v, v, v];
  }
  const q = l < 0.5 ? l * (1 + s) : l + s - l * s;
  const p = 2 * l - q;
  const hue2rgb = (t: number) => {
    let tt = t;
    if (tt < 0) tt += 1;
    if (tt > 1) tt -= 1;
    if (tt < 1 / 6) return p + (q - p) * 6 * tt;
    if (tt < 1 / 2) return q;
    if (tt < 2 / 3) return p + (q - p) * (2 / 3 - tt) * 6;
    return p;
  };
  return [
    clampByte(hue2rgb(h + 1 / 3) * 255),
    clampByte(hue2rgb(h) * 255),
    clampByte(hue2rgb(h - 1 / 3) * 255),
  ];
}

/**
 * Rectifies a source texture so GPS `(Lon 0..100, Lat 0..100)` maps cleanly to `[0..dstW) x [0..dstH)`.
 * Uses 2x2 supersampled bilinear filtering when downsampling so DXT1 4x4 block artifacts vanish.
 */
export function rectifyGpsRect(
  src: Uint8Array,
  srcW: number,
  srcH: number,
  dstW: number,
  dstH: number,
  rect: GpsUvRect = PARCHMENT_GPS_RECT,
): Uint8Array {
  const out = new Uint8Array(dstW * dstH * 4);
  const du = rect.u1 - rect.u0;
  const dv = rect.v1 - rect.v0;
  const superSample = srcW >= dstW * 1.5;
  const offsets = superSample ? [-0.25, 0.25] : [0.0];
  const sampleCount = offsets.length * offsets.length;

  const sampleBilinear = (fx: number, fy: number, acc: [number, number, number]) => {
    const cx = Math.max(0, Math.min(srcW - 1.0001, fx));
    const cy = Math.max(0, Math.min(srcH - 1.0001, fy));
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
    acc[0] += src[i00] * w00 + src[i10] * w10 + src[i01] * w01 + src[i11] * w11;
    acc[1] += src[i00 + 1] * w00 + src[i10 + 1] * w10 + src[i01 + 1] * w01 + src[i11 + 1] * w11;
    acc[2] += src[i00 + 2] * w00 + src[i10 + 2] * w10 + src[i01 + 2] * w01 + src[i11 + 2] * w11;
  };

  const acc: [number, number, number] = [0, 0, 0];
  for (let y = 0; y < dstH; y++) {
    for (let x = 0; x < dstW; x++) {
      acc[0] = 0;
      acc[1] = 0;
      acc[2] = 0;
      for (const oy of offsets) {
        const v = (y + 0.5 + oy) / dstH;
        const sy = (rect.v0 + v * dv) * srcH - 0.5;
        for (const ox of offsets) {
          const u = (x + 0.5 + ox) / dstW;
          const sx = (rect.u0 + u * du) * srcW - 0.5;
          sampleBilinear(sx, sy, acc);
        }
      }
      const di = (y * dstW + x) * 4;
      out[di] = clampByte(acc[0] / sampleCount);
      out[di + 1] = clampByte(acc[1] / sampleCount);
      out[di + 2] = clampByte(acc[2] / sampleCount);
      out[di + 3] = 255;
    }
  }
  return out;
}

/** Fast separable box blur on a Float32Array scalar field (`w x h`). */
function boxBlurScalar(src: Float32Array, w: number, h: number, radius: number): Float32Array {
  const tmp = new Float32Array(w * h);
  const dst = new Float32Array(w * h);
  const inv = 1 / (radius * 2 + 1);

  for (let y = 0; y < h; y++) {
    const row = y * w;
    let sum = src[row] * (radius + 1);
    for (let k = 1; k <= radius; k++) sum += src[row + Math.min(w - 1, k)];
    for (let x = 0; x < w; x++) {
      tmp[row + x] = sum * inv;
      const add = src[row + Math.min(w - 1, x + radius + 1)];
      const rem = src[row + Math.max(0, x - radius)];
      sum += add - rem;
    }
  }

  for (let x = 0; x < w; x++) {
    let sum = tmp[x] * (radius + 1);
    for (let k = 1; k <= radius; k++) sum += tmp[Math.min(h - 1, k) * w + x];
    for (let y = 0; y < h; y++) {
      dst[y * w + x] = sum * inv;
      const add = tmp[Math.min(h - 1, y + radius + 1) * w + x];
      const rem = tmp[Math.max(0, y - radius) * w + x];
      sum += add - rem;
    }
  }
  return dst;
}

/**
 * Computes a binary mask of Wildcard's baked paper margin chrome (`LAT ↓`, `LON →`,
 * `10..90` white tabs, bottom ruler ticks, top-right black L-bracket) ONLY where the
 * drawn map has NOT painted distinct map art over the blank template.
 */
function buildTemplateChromeMask(
  drawn: Uint8Array,
  clean: Uint8Array | null,
  w: number,
  h: number,
): { mask: Uint8Array; baseRgb: [number, number, number] } {
  const mask = new Uint8Array(w * h);
  let baseR = 224;
  let baseG = 203;
  let baseB = 171;
  if (!clean) return { mask, baseRgb: [baseR, baseG, baseB] };

  // Estimate clean parchment base color from quiet top border (u in 0.25..0.65, v in 0.015..0.045)
  let sr = 0;
  let sg = 0;
  let sb = 0;
  let cnt = 0;
  for (let y = Math.floor(h * 0.015); y < Math.floor(h * 0.045); y++) {
    for (let x = Math.floor(w * 0.25); x < Math.floor(w * 0.65); x++) {
      const i = (y * w + x) * 4;
      sr += clean[i];
      sg += clean[i + 1];
      sb += clean[i + 2];
      cnt++;
    }
  }
  if (cnt > 0) {
    baseR = sr / cnt;
    baseG = sg / cnt;
    baseB = sb / cnt;
  }
  const baseLum = lumOf(baseR, baseG, baseB);

  const raw = new Uint8Array(w * h);
  for (let y = 0; y < h; y++) {
    const v = (y + 0.5) / h;
    for (let x = 0; x < w; x++) {
      const u = (x + 0.5) / w;
      // Exact margin zones where Wildcard's pagesTop template places UI chrome:
      // 1) Left margin (LAT arrow + 10..90 number tags + LON arrow)
      const inLeftMargin = u < 0.088;
      // 2) Bottom margin (ruler ticks + 10..90 number tags)
      const inBottomMargin = v > 0.906;
      // 3) Top-right decorative L-bracket
      const inTopRightBracket = u > 0.76 && u < 0.96 && v < 0.18;
      if (!inLeftMargin && !inBottomMargin && !inTopRightBracket) continue;

      const idx = y * w + x;
      const i = idx * 4;
      const dr = drawn[i];
      const dg = drawn[i + 1];
      const db = drawn[i + 2];
      const cr = clean[i];
      const cg = clean[i + 1];
      const cb = clean[i + 2];

      const diffFromClean = Math.abs(dr - cr) + Math.abs(dg - cg) + Math.abs(db - cb);
      const cleanLum = lumOf(cr, cg, cb);
      const drawnLum = lumOf(dr, dg, db);
      const cleanChromeSignal = Math.abs(cleanLum - baseLum) + Math.abs(cr - baseR) * 0.35;

      if (inTopRightBracket) {
        // Bracket is dark ink on the template; suppress wherever both template & drawn have dark bracket ink
        if (cleanLum < baseLum - 22 && drawnLum < baseLum - 15 && diffFromClean < 210) {
          raw[idx] = 1;
        }
      } else {
        // Left & bottom margin: suppress unmodified template labels/ruler ticks
        // (including white 10..90 tabs painted on top of Gen2's left ring wall!)
        const isBrightNumberTab = cleanLum > baseLum + 10 && drawnLum > baseLum + 5;
        if ((cleanChromeSignal > 14 && diffFromClean < 120) || (isBrightNumberTab && diffFromClean < 110)) {
          raw[idx] = 1;
        }
      }
    }
  }

  // Dilate by 3 px to cleanly cover anti-aliased edges of numbers, boxes, and bracket strokes
  const rad = 3;
  for (let y = 0; y < h; y++) {
    const y0 = Math.max(0, y - rad);
    const y1 = Math.min(h - 1, y + rad);
    for (let x = 0; x < w; x++) {
      if (!raw[y * w + x]) continue;
      const x0 = Math.max(0, x - rad);
      const x1 = Math.min(w - 1, x + rad);
      for (let yy = y0; yy <= y1; yy++) {
        for (let xx = x0; xx <= x1; xx++) {
          mask[yy * w + xx] = 1;
        }
      }
    }
  }
  return { mask, baseRgb: [baseR, baseG, baseB] };
}

/**
 * Smooth Laplace-diffusion inpainting of masked template chrome pixels.
 * Seeds masked pixels from local unmasked neighbors (so e.g. Gen2's dark left wall
 * fills seamlessly with wall color, not pale parchment), then runs 36 Gauss-Seidel passes.
 */
function cleanTemplateChrome(
  drawn: Uint8Array,
  clean: Uint8Array | null,
  w: number,
  h: number,
): { rgba: Uint8Array; chromeMask: Uint8Array } {
  const { mask, baseRgb } = buildTemplateChromeMask(drawn, clean, w, h);
  const out = new Uint8Array(drawn);
  if (!clean) return { rgba: out, chromeMask: mask };

  const maskedIdx: number[] = [];
  const rf = new Float32Array(w * h);
  const gf = new Float32Array(w * h);
  const bf = new Float32Array(w * h);

  for (let idx = 0; idx < w * h; idx++) {
    const p = idx * 4;
    if (mask[idx]) {
      maskedIdx.push(idx);
      rf[idx] = baseRgb[0];
      gf[idx] = baseRgb[1];
      bf[idx] = baseRgb[2];
    } else {
      rf[idx] = drawn[p];
      gf[idx] = drawn[p + 1];
      bf[idx] = drawn[p + 2];
    }
  }

  // Seed each masked pixel from its nearest unmasked axial neighbor so dark walls/ocean fill in-tone
  for (let k = 0; k < maskedIdx.length; k++) {
    const idx = maskedIdx[k];
    const x = idx % w;
    const y = (idx - x) / w;
    let sr = 0;
    let sg = 0;
    let sb = 0;
    let sw = 0;
    for (const [dx, dy] of [[0, -1], [0, 1], [-1, 0], [1, 0]] as const) {
      for (let step = 1; step <= 32; step++) {
        const nx = x + dx * step;
        const ny = y + dy * step;
        if (nx < 0 || nx >= w || ny < 0 || ny >= h) break;
        const j = ny * w + nx;
        if (!mask[j]) {
          const wgt = 1 / step;
          sr += rf[j] * wgt;
          sg += gf[j] * wgt;
          sb += bf[j] * wgt;
          sw += wgt;
          break;
        }
      }
    }
    if (sw > 0) {
      rf[idx] = sr / sw;
      gf[idx] = sg / sw;
      bf[idx] = sb / sw;
    }
  }

  // 36 Gauss-Seidel Laplace diffusion passes make every patched region completely seamless
  for (let iter = 0; iter < 36; iter++) {
    for (let k = 0; k < maskedIdx.length; k++) {
      const idx = maskedIdx[k];
      const x = idx % w;
      const y = (idx - x) / w;
      let sr = 0;
      let sg = 0;
      let sb = 0;
      let cnt = 0;
      if (x > 0) { const j = idx - 1; sr += rf[j]; sg += gf[j]; sb += bf[j]; cnt++; }
      if (x + 1 < w) { const j = idx + 1; sr += rf[j]; sg += gf[j]; sb += bf[j]; cnt++; }
      if (y > 0) { const j = idx - w; sr += rf[j]; sg += gf[j]; sb += bf[j]; cnt++; }
      if (y + 1 < h) { const j = idx + w; sr += rf[j]; sg += gf[j]; sb += bf[j]; cnt++; }
      if (cnt > 0) {
        rf[idx] = sr / cnt;
        gf[idx] = sg / cnt;
        bf[idx] = sb / cnt;
      }
    }
  }

  for (let k = 0; k < maskedIdx.length; k++) {
    const idx = maskedIdx[k];
    const p = idx * 4;
    out[p] = clampByte(rf[idx]);
    out[p + 1] = clampByte(gf[idx]);
    out[p + 2] = clampByte(bf[idx]);
  }
  return { rgba: out, chromeMask: mask };
}

/**
 * Renders the crisp `<Map>_stylized.png` variant:
 * - Rectified real ARK hand-drawn map with margin UI clutter smoothly diffused away
 * - Gentle unsharp mask for razor-sharp coastlines/contours
 * - Subtle glare reduction & midtone warmth so HUD waypoints and player arrows pop cleanly
 */
export function renderStylizedMap(
  rectified: Uint8Array,
  cleanRectified: Uint8Array | null,
  w: number,
  h: number,
): Uint8Array {
  const { rgba: cleaned } = cleanTemplateChrome(rectified, cleanRectified, w, h);
  const lum = new Float32Array(w * h);
  for (let i = 0; i < w * h; i++) {
    const p = i * 4;
    lum[i] = lumOf(cleaned[p], cleaned[p + 1], cleaned[p + 2]);
  }
  const blurred = boxBlurScalar(lum, w, h, 1);

  const out = new Uint8Array(w * h * 4);
  for (let i = 0; i < w * h; i++) {
    const p = i * 4;
    const detail = (lum[i] - blurred[i]) * 0.32;
    const r = cleaned[p] + detail;
    const g = cleaned[p + 1] + detail;
    const b = cleaned[p + 2] + detail;
    const mean = (r + g + b) / 3;
    const sat = 1.07;
    const contrast = 1.05;
    const scale = 0.93;
    out[p] = clampByte(((mean + (r - mean) * sat - 128) * contrast + 126) * scale);
    out[p + 1] = clampByte(((mean + (g - mean) * sat - 128) * contrast + 126) * scale);
    out[p + 2] = clampByte(((mean + (b - mean) * sat - 128) * contrast + 125) * scale);
    out[p + 3] = 255;
  }
  return out;
}

/** Soft elliptical Gaussian mask in normalized GPS UV space `(u = lon/100, v = lat/100)`. */
function biomeBlob(u: number, v: number, cu: number, cv: number, rx: number, ry: number): number {
  const dx = (u - cu) / rx;
  const dy = (v - cv) / ry;
  const d2 = dx * dx + dy * dy;
  return Math.exp(-d2 * 1.85);
}

/**
 * Renders the vibrant full-color topographic `<Map>_terrain.png` variant:
 * - Uses map-accurate `terrainMaskMode` + edge flood-fill & grid-line suppression so oceans have
 *   zero boxy parchment borders or speckled grid artifacts
 * - Deep bathymetric ocean blues with seafloor ridges & bright turquoise coastal shelves
 * - Bright golden sandy beaches along non-snow coastlines & riverbanks
 * - Lush full-color biome relief (jungles, plains, Redwoods, swamps, volcanic slate peaks, snowy summits)
 * - Smooth 2-pass Gaussian hillshade & contour relief without baked grid lines (grid is dynamic in `ui.rs`)
 */
export function renderTerrainMap(
  rectified: Uint8Array,
  cleanRectified: Uint8Array | null,
  w: number,
  h: number,
  spec: Pick<MapArtSpec, "bgKind" | "terrainMaskMode" | "playableRect"> & { slug?: ClusterMapSlug },
): Uint8Array {
  const { rgba: cleaned, chromeMask } = cleanTemplateChrome(rectified, cleanRectified, w, h);
  const n = w * h;
  const lum = new Float32Array(n);
  const rawPaint = new Float32Array(n);
  const rawWater = new Float32Array(n);

  const pr = spec.playableRect;
  const scalePx = w / 1024;
  const isIsland = spec.slug === "TheIsland";

  // Helper: detects pixels lying right on Wildcard's baked 10..90 red/black parchment grid lines
  // so baked grid ink never turns into fake ocean sandbars or hillshade stripes.
  const gridTol = Math.max(0.0045, 2.5 / Math.max(w, 1));
  const onBakedGrid = (u: number, v: number): boolean => {
    const gu = Math.abs(u * 10 - Math.round(u * 10));
    const gv = Math.abs(v * 10 - Math.round(v * 10));
    const inLon = u > 0.08 && u < 0.92;
    const inLat = v > 0.08 && v < 0.92;
    return (inLon && gu < gridTol * 10) || (inLat && gv < gridTol * 10);
  };

  for (let y = 0; y < h; y++) {
    const v = (y + 0.5) / h;
    for (let x = 0; x < w; x++) {
      const u = (x + 0.5) / w;
      const i = y * w + x;
      const p = i * 4;
      const r = cleaned[p];
      const g = cleaned[p + 1];
      const b = cleaned[p + 2];
      const l = lumOf(r, g, b);
      lum[i] = l;

      const insideBox =
        smoothstep(pr.u0 - 0.012, pr.u0 + 0.008, u) *
        smoothstep(pr.u1 + 0.012, pr.u1 - 0.008, u) *
        smoothstep(pr.v0 - 0.012, pr.v0 + 0.008, v) *
        smoothstep(pr.v1 + 0.012, pr.v1 - 0.008, v);

      const edgeFade = smoothstep(0.996, 0.986, u);

      let paintAmt = 1.0;
      let paintedWater = 0.0;

      if (spec.terrainMaskMode === "painted-ocean") {
        // TheIsland: inside playableRect, real land is bright warm tan (`r > 175`) or white snow;
        // muted gray-teal watercolor ocean (`r < 170`, `g >= r - 4`, `b >= r - 18`) is water.
        const tealExcess = Math.min(g - r, b - r + 12);
        const notBrightLand = smoothstep(178, 148, r);
        const isWatercolorOcean = smoothstep(-4, 9, tealExcess) * notBrightLand;
        const isDarkMottledSea = smoothstep(152, 132, l) * smoothstep(26, 8, r - b);
        const isTealWater = Math.max(isWatercolorOcean, isDarkMottledSea);
        paintAmt = insideBox * edgeFade;
        paintedWater = isTealWater;
      } else if (spec.terrainMaskMode === "frame-void") {
        paintAmt = insideBox * edgeFade;
        if (spec.bgKind === "ship" && u > 0.452 && u < 0.528 && cleanRectified) {
          const diff = Math.abs(rectified[p] - cleanRectified[p]) +
            Math.abs(rectified[p + 1] - cleanRectified[p + 1]) +
            Math.abs(rectified[p + 2] - cleanRectified[p + 2]);
          const gapFade = smoothstep(0.452, 0.464, u) * smoothstep(0.528, 0.516, u);
          const isGapParchment = (1.0 - smoothstep(38, 92, diff)) * gapFade;
          paintAmt *= 1.0 - isGapParchment;
        }
        const blueExcess = (g * 0.42 + b * 0.58) - r;
        const notIceOrSnow = smoothstep(138, 102, r) * smoothstep(168, 132, l);
        paintedWater = smoothstep(16, 36, blueExcess) * notIceOrSnow;
      } else {
        if (cleanRectified) {
          const inOuterChrome = chromeMask[i] && (u < 0.088 || v > 0.906);
          if (inOuterChrome) {
            paintAmt = 0.0;
          } else {
            const or = rectified[p];
            const og = rectified[p + 1];
            const ob = rectified[p + 2];
            const cr = cleanRectified[p];
            const cg = cleanRectified[p + 1];
            const cb = cleanRectified[p + 2];
            const diff = Math.abs(or - cr) + Math.abs(og - cg) + Math.abs(ob - cb);
            const inOuterFrame = u < 0.085 || u > 0.93 || v < 0.06 || v > 0.905;
            paintAmt = (inOuterFrame ? smoothstep(68, 125, diff) : smoothstep(42, 92, diff)) * edgeFade;
            if (spec.bgKind === "ocean" && u > 0.22 && u < 0.80 && v > 0.16 && v < 0.58) {
              const isGlacier = smoothstep(172, 200, l) * smoothstep(24, 10, Math.abs(r - b));
              paintAmt = Math.max(paintAmt, isGlacier);
            }
          }
        }
        const blueExcess = (g * 0.35 + b * 0.65) - r;
        const notSnow = smoothstep(125, 92, r) * smoothstep(155, 118, l);
        paintedWater = smoothstep(16, 36, blueExcess) * notSnow;
      }

      rawPaint[i] = paintAmt;
      rawWater[i] = paintedWater;
    }
  }

  // On `painted-ocean` (TheIsland), bridge 1-2px baked grid lines across water so red grid lines
  // never turn into yellow sandbars inside the ocean or rivers.
  if (spec.terrainMaskMode === "painted-ocean") {
    const bridged = new Float32Array(rawWater);
    const step = Math.max(2, Math.round(4 * scalePx));
    for (let y = 0; y < h; y++) {
      const v = (y + 0.5) / h;
      for (let x = 0; x < w; x++) {
        const u = (x + 0.5) / w;
        const i = y * w + x;
        if (onBakedGrid(u, v) && rawWater[i] < 0.75) {
          const wl = rawWater[y * w + Math.max(0, x - step)];
          const wr = rawWater[y * w + Math.min(w - 1, x + step)];
          const wt = rawWater[Math.max(0, y - step) * w + x];
          const wb = rawWater[Math.min(h - 1, y + step) * w + x];
          if ((wl > 0.45 && wr > 0.45) || (wt > 0.45 && wb > 0.45)) {
            bridged[i] = 1.0;
          }
        }
      }
    }
    rawWater.set(bridged);
  }

  const smoothPaint = boxBlurScalar(rawPaint, w, h, Math.max(1, Math.round(2 * scalePx)));
  const smoothWater = boxBlurScalar(rawWater, w, h, Math.max(1, Math.round(1.5 * scalePx)));

  const landMask = new Float32Array(n);
  const waterMask = new Float32Array(n);
  for (let i = 0; i < n; i++) {
    const paint =
      spec.terrainMaskMode === "frame-void" || spec.terrainMaskMode === "painted-ocean"
        ? rawPaint[i]
        : smoothstep(0.22, 0.65, rawPaint[i] * 0.45 + smoothPaint[i] * 0.55);
    const pw = smoothstep(0.25, 0.72, rawWater[i] * 0.5 + smoothWater[i] * 0.5);
    if (spec.bgKind === "ocean") {
      waterMask[i] = clamp01(Math.max(pw, 1.0 - paint));
      landMask[i] = clamp01(1.0 - waterMask[i]);
    } else {
      waterMask[i] = clamp01(pw * paint);
      landMask[i] = clamp01(paint * (1.0 - waterMask[i]));
    }
  }

  // Remove isolated 1-3px watercolor noise speckles in ocean while keeping real islands/peninsulas crisp
  if (spec.bgKind === "ocean") {
    const cleanLand = boxBlurScalar(landMask, w, h, Math.max(1, Math.round(2.5 * scalePx)));
    for (let i = 0; i < n; i++) {
      if (cleanLand[i] < 0.36) {
        landMask[i] = 0.0;
        waterMask[i] = 1.0;
      }
    }
  }

  // Multi-scale fields for 3D hillshade, mountain contour relief, coastal beaches, and bathymetric shelf
  // Suppress baked 10..90 parchment grid lines from `inkField` by bridging across non-grid neighbors
  // so baked lines vanish cleanly with zero dip/seam!
  const localMean = boxBlurScalar(lum, w, h, Math.max(1, Math.round(3 * scalePx)));
  const rawInk = new Float32Array(n);
  for (let i = 0; i < n; i++) {
    rawInk[i] = clamp01((localMean[i] - lum[i] - 5.0) / 44.0) * landMask[i];
  }
  const inkField = new Float32Array(rawInk);
  const inkStep = Math.max(2, Math.round(4 * scalePx));
  for (let y = 0; y < h; y++) {
    const v = (y + 0.5) / h;
    for (let x = 0; x < w; x++) {
      const u = (x + 0.5) / w;
      const i = y * w + x;
      if (onBakedGrid(u, v)) {
        const il = rawInk[y * w + Math.max(0, x - inkStep)];
        const ir = rawInk[y * w + Math.min(w - 1, x + inkStep)];
        const it = rawInk[Math.max(0, y - inkStep) * w + x];
        const ib = rawInk[Math.min(h - 1, y + inkStep) * w + x];
        inkField[i] = Math.min(Math.max(il, ir), Math.max(it, ib));
      }
    }
  }

  // 2-pass Gaussian-like blurs eliminate box-filter streaking completely
  const gaussBlur = (src: Float32Array, rad: number): Float32Array =>
    boxBlurScalar(boxBlurScalar(src, w, h, rad), w, h, rad);

  const mountainDome = gaussBlur(inkField, Math.max(2, Math.round(14 * scalePx)));
  const mountainFine = gaussBlur(inkField, Math.max(1, Math.round(4 * scalePx)));
  const landShelfNear = gaussBlur(landMask, Math.max(2, Math.round(8 * scalePx)));
  const landShelfWide = gaussBlur(landMask, Math.max(3, Math.round(22 * scalePx)));
  const waterNear = gaussBlur(waterMask, Math.max(2, Math.round(7 * scalePx)));
  const landEdge = boxBlurScalar(landMask, w, h, Math.max(1, Math.round(1.5 * scalePx)));

  // Build composite elevation heightfield so mountains & coastal slopes catch dramatic 3D NW sunlight
  const elevField = new Float32Array(n);
  const seed = spec.slug === "Ragnarok" ? 409 : spec.slug === "TheIsland" ? 101 : 733;
  for (let y = 0; y < h; y++) {
    const v = (y + 0.5) / h;
    for (let x = 0; x < w; x++) {
      const u = (x + 0.5) / w;
      const idx = y * w + x;
      const micro = fbm2d(u * 20, v * 20, seed + 37);
      const ridge = Math.abs(fbm2d(u * 10, v * 10, seed + 83) * 2.0 - 1.0);
      if (landMask[idx] > 0.35) {
        let e = landShelfWide[idx] * 0.25 + mountainDome[idx] * 2.1 + mountainFine[idx] * 0.45 + micro * 0.20 + (1.0 - ridge) * 0.14;
        if (isIsland) {
          // Reinforce iconic Island summits so Volcano crater, Frozen Tooth, Far's Peak, Whitesky & Winter's Mouth pop
          const volcanoDist = Math.hypot((u - 0.395) / 0.085, (v - 0.425) / 0.085);
          const volcanoCone = Math.exp(-volcanoDist * volcanoDist * 1.4) * 1.25 - Math.exp(-volcanoDist * volcanoDist * 16.0) * 0.48;
          e += Math.max(0, volcanoCone);
          e += biomeBlob(u, v, 0.23, 0.24, 0.11, 0.10) * 0.95; // Whitesky Peak
          e += biomeBlob(u, v, 0.52, 0.22, 0.10, 0.09) * 0.90; // Winter's Mouth
          e += biomeBlob(u, v, 0.58, 0.36, 0.07, 0.07) * 0.72; // Frozen Tooth
          e += biomeBlob(u, v, 0.79, 0.34, 0.07, 0.07) * 0.68; // Far's Peak
          e += biomeBlob(u, v, 0.49, 0.57, 0.06, 0.06) * 0.48; // Red Peak
        }
        elevField[idx] = e;
      } else {
        // Bathymetric ocean floor ridges & trenches
        const seaFloor = fbm2d(u * 14, v * 14, seed + 17) * 0.45 + fbm2d(u * 30, v * 30, seed + 61) * 0.25;
        elevField[idx] = landShelfWide[idx] * 0.32 + seaFloor * 0.42;
      }
    }
  }
  const elevSmooth = gaussBlur(elevField, Math.max(1, Math.round(2.5 * scalePx)));

  // Rich environment backdrops
  const voidBg: [number, number, number] =
    spec.bgKind === "cavern"
      ? [18, 24, 42]
      : spec.bgKind === "wasteland"
        ? [24, 27, 38]
        : spec.bgKind === "simulation"
          ? [14, 28, 46]
          : spec.bgKind === "ship"
            ? [14, 20, 34]
            : [16, 74, 188];

  // Deep bathymetric royal-cobalt ocean -> bright turquoise coastal shallows (matches Jon's reference)
  const abyssWater: [number, number, number] = [13, 66, 178];
  const midWater: [number, number, number] = [26, 114, 224];
  const shallowWater: [number, number, number] = [60, 178, 238];

  const out = new Uint8Array(n * 4);
  for (let y = 0; y < h; y++) {
    const ym = Math.max(0, y - 1);
    const yp = Math.min(h - 1, y + 1);
    const v = (y + 0.5) / h;
    for (let x = 0; x < w; x++) {
      const xm = Math.max(0, x - 1);
      const xp = Math.min(w - 1, x + 1);
      const u = (x + 0.5) / w;
      const idx = y * w + x;
      const p = idx * 4;

      // For pixels right on Wildcard's baked 10..90 grid lines, sample clean neighbor color
      // so red/black parchment grid lines disappear cleanly from the terrain tile!
      let r = cleaned[p];
      let g = cleaned[p + 1];
      let b = cleaned[p + 2];
      if (!isIsland && onBakedGrid(u, v)) {
        const sx = Math.min(w - 1, x + Math.max(2, Math.round(4 * scalePx)));
        const sy = Math.min(h - 1, y + Math.max(2, Math.round(4 * scalePx)));
        const sp = (sy * w + sx) * 4;
        r = cleaned[sp];
        g = cleaned[sp + 1];
        b = cleaned[sp + 2];
      }

      // Sharp NW directional hillshade
      const gx = (elevSmooth[y * w + xp] - elevSmooth[y * w + xm]) * 6.5;
      const gy = (elevSmooth[yp * w + x] - elevSmooth[ym * w + x]) * 6.5;
      const shade = Math.max(-0.42, Math.min(0.42, -gx * 0.707 - gy * 0.707));
      const ink = inkField[idx];

      const [hue, sat, light] = rgbToHsl(r, g, b);
      // Detect snow & glacial ice cleanly from cooked pixels
      const isSnowPixel =
        (light > 0.67 && sat < 0.24) ||
        (light > 0.61 && g >= r - 5 && b >= r - 8 && sat < 0.34);
      let snowAmt = isSnowPixel ? smoothstep(0.60, 0.74, light) : 0.0;
      if (isIsland) {
        // Keep snow strictly in northern/NW arctic biomes (Whitesky Peak + Winter's Mouth)
        const northSnowZone =
          biomeBlob(u, v, 0.24, 0.22, 0.19, 0.15) +
          biomeBlob(u, v, 0.52, 0.20, 0.14, 0.12);
        snowAmt = clamp01(Math.max(snowAmt, smoothstep(0.32, 0.68, northSnowZone)) * smoothstep(0.44, 0.30, v));
      }

      let tr: number;
      let tg: number;
      let tb: number;

      if (isIsland) {
        // Vibrant biome-accurate relief for The Island (matches Jon's reference palette)
        const foliageNoise = fbm2d(u * 26, v * 26, 202);
        const detailNoise = fbm2d(u * 52, v * 52, 509);

        // 1. Base lush green jungle & sunlit meadows
        const lushT = clamp01(foliageNoise * 0.75 + detailNoise * 0.25);
        tr = 68 + lushT * 52;
        tg = 122 + lushT * 52;
        tb = 42 + lushT * 20;

        // 2. The Writhing Swamps (mossy emerald-teal lowlands south/east of Redwoods)
        const swampZone = clamp01(
          biomeBlob(u, v, 0.48, 0.69, 0.24, 0.07) +
          biomeBlob(u, v, 0.68, 0.66, 0.12, 0.07) +
          biomeBlob(u, v, 0.28, 0.72, 0.09, 0.06),
        );
        const swampAmt = smoothstep(0.28, 0.72, swampZone) * smoothstep(0.45, 0.15, mountainDome[idx]);
        tr = tr * (1 - swampAmt) + (74 + foliageNoise * 22) * swampAmt;
        tg = tg * (1 - swampAmt) + (128 + foliageNoise * 24) * swampAmt;
        tb = tb * (1 - swampAmt) + (72 + foliageNoise * 16) * swampAmt;

        // 3. Redwood Forests (rich reddish-brown cedar canopy mottled with deep forest pine)
        const redwoodZone = clamp01(
          biomeBlob(u, v, 0.44, 0.58, 0.17, 0.09) +
          biomeBlob(u, v, 0.56, 0.56, 0.10, 0.07),
        );
        const rwAmt = smoothstep(0.28, 0.68, redwoodZone);
        const rwMottle = smoothstep(0.32, 0.68, detailNoise * 0.65 + foliageNoise * 0.35);
        const rwr = 98 + rwMottle * 56;
        const rwg = 84 + (1 - rwMottle) * 34;
        const rwb = 42 + rwMottle * 14;
        tr = tr * (1 - rwAmt) + rwr * rwAmt;
        tg = tg * (1 - rwAmt) + rwg * rwAmt;
        tb = tb * (1 - rwAmt) + rwb * rwAmt;

        // 4. The Dead Island (Carno Island, NE) — drier rocky ochre-olive
        const carnoAmt = smoothstep(0.35, 0.75, biomeBlob(u, v, 0.85, 0.16, 0.09, 0.08));
        tr = tr * (1 - carnoAmt) + 148 * carnoAmt;
        tg = tg * (1 - carnoAmt) + 132 * carnoAmt;
        tb = tb * (1 - carnoAmt) + 72 * carnoAmt;

        // 5. Volcanic & alpine rock slopes (Volcano crater, Frozen Tooth, Far's Peak, Red Peak)
        const volcanoRock = smoothstep(0.25, 0.72, biomeBlob(u, v, 0.395, 0.425, 0.085, 0.085));
        const peakRock = clamp01(
          volcanoRock +
          smoothstep(0.18, 0.48, mountainDome[idx]) * 0.82 +
          biomeBlob(u, v, 0.58, 0.36, 0.055, 0.055) * 0.65 +
          biomeBlob(u, v, 0.79, 0.34, 0.055, 0.055) * 0.62,
        );
        const rockGray = 114 + detailNoise * 28;
        tr = tr * (1 - peakRock) + (rockGray + 4) * peakRock;
        tg = tg * (1 - peakRock) + (rockGray + 6) * peakRock;
        tb = tb * (1 - peakRock) + (rockGray + 2) * peakRock;

        // 6. Bright golden sandy beaches along non-snow coastlines & riverbanks
        const beachAmt =
          smoothstep(0.12, 0.46, waterNear[idx]) *
          (1.0 - snowAmt) *
          (1.0 - peakRock * 0.85) *
          (1.0 - swampAmt * 0.45);
        tr = tr * (1 - beachAmt) + 234 * beachAmt;
        tg = tg * (1 - beachAmt) + 216 * beachAmt;
        tb = tb * (1 - beachAmt) + 94 * beachAmt;

        // 7. Crisp bright snowy northern summits with cool slate shadows
        if (snowAmt > 0.01) {
          const snowBaseR = 236 - ink * 42;
          const snowBaseG = 242 - ink * 36;
          const snowBaseB = 248 - ink * 24;
          tr = tr * (1 - snowAmt) + snowBaseR * snowAmt;
          tg = tg * (1 - snowAmt) + snowBaseG * snowAmt;
          tb = tb * (1 - snowAmt) + snowBaseB * snowAmt;
        }

        // Apply crisp 3D directional hillshade + warm sunlit / cool shadow tint
        const lightMul = 1.0 + shade * 0.62;
        tr = tr * lightMul + (shade > 0 ? shade * 24 : shade * 18);
        tg = tg * lightMul + (shade > 0 ? shade * 20 : shade * 10);
        tb = tb * lightMul + (shade > 0 ? shade * 8 : -shade * 14);
      } else {
        // Ragnarok, Aberration, Extinction, Genesis 1, Genesis 2:
        // Keep their rich authentic cooked biome hues and elevate into vibrant sunlit 3D topographic relief!
        let topoH = hue;
        let topoS: number;
        let topoL: number;
        if (snowAmt > 0.45) {
          topoH = 0.57;
          topoS = 0.14;
          topoL = 0.78 + clamp01((light - 0.62) / 0.34) * 0.16;
        } else {
          topoL = 0.30 + clamp01((light - 0.12) / 0.78) * 0.42;
          topoS = clamp01(sat * 1.32 + 0.08);
        }
        topoL = clamp01(topoL + shade * 0.36 - ink * 0.12);
        [tr, tg, tb] = hslToRgb(topoH, topoS, topoL);

        // Add golden coastal beaches on ocean maps (Ragnarok) outside snowy glaciers
        if (spec.bgKind === "ocean") {
          const beachAmt = smoothstep(0.14, 0.46, waterNear[idx]) * (1.0 - snowAmt) * smoothstep(0.45, 0.15, mountainDome[idx]);
          tr = tr * (1 - beachAmt) + 228 * beachAmt;
          tg = tg * (1 - beachAmt) + 208 * beachAmt;
          tb = tb * (1 - beachAmt) + 98 * beachAmt;
        }
      }

      // Deep bathymetric ocean blues with seafloor topography & glowing turquoise coastal shelf
      const shelfNear = clamp01(landShelfNear[idx] * 1.35);
      const shelfWide = clamp01(landShelfWide[idx] * 1.25);
      const wrBase = abyssWater[0] + (midWater[0] - abyssWater[0]) * shelfWide;
      const wgBase = abyssWater[1] + (midWater[1] - abyssWater[1]) * shelfWide;
      const wbBase = abyssWater[2] + (midWater[2] - abyssWater[2]) * shelfWide;
      const wr = wrBase + (shallowWater[0] - wrBase) * shelfNear * 0.78 + shade * 38;
      const wg = wgBase + (shallowWater[1] - wgBase) * shelfNear * 0.78 + shade * 52;
      const wb = wbBase + (shallowWater[2] - wbBase) * shelfNear * 0.78 + shade * 62;

      const lm = landMask[idx];
      const wm = waterMask[idx];
      const vm = clamp01(1.0 - lm - wm);

      let fr = tr * lm + wr * wm + voidBg[0] * vm;
      let fg = tg * lm + wg * wm + voidBg[1] * vm;
      let fb = tb * lm + wb * wm + voidBg[2] * vm;

      // Crisp coastline contrast edge where land meets water/void
      const edgeBand = 1.0 - Math.abs(landEdge[idx] * 2.0 - 1.0);
      const shoreLine = smoothstep(0.58, 0.96, edgeBand);
      if (spec.bgKind === "ocean") {
        fr += shoreLine * 16;
        fg += shoreLine * 22;
        fb += shoreLine * 18;
      } else {
        fr += shoreLine * 10;
        fg += shoreLine * 18;
        fb += shoreLine * 24;
      }

      // Gentle topographic contour etching on elevated land ridges
      if (ink > 0.18 && lm > 0.25) {
        const etch = (ink - 0.18) * 0.42 * lm;
        fr = fr * (1 - etch) + 26 * etch;
        fg = fg * (1 - etch) + 34 * etch;
        fb = fb * (1 - etch) + 36 * etch;
      }

      out[p] = clampByte(fr);
      out[p + 1] = clampByte(fg);
      out[p + 2] = clampByte(fb);
      out[p + 3] = 255;
    }
  }

  return out;
}

// ============================================================================
// Deterministic Procedural Fallback (when Steam ARK install isn't present)
// ============================================================================

function hash2d(ix: number, iy: number, seed: number): number {
  let n = (ix * 374761393 + iy * 668265263 + seed * 1442695041) | 0;
  n = (n ^ (n >>> 13)) * 1274126177;
  return ((n ^ (n >>> 16)) >>> 0) / 4294967295;
}

function fbm2d(x: number, y: number, seed: number): number {
  let val = 0;
  let amp = 0.5;
  let px = x;
  let py = y;
  for (let o = 0; o < 5; o++) {
    const ix = Math.floor(px);
    const iy = Math.floor(py);
    const tx = px - ix;
    const ty = py - iy;
    // Quintic Ken Perlin fade (zero 1st & 2nd derivative at cell edges)
    const sx = tx * tx * tx * (tx * (tx * 6 - 15) + 10);
    const sy = ty * ty * ty * (ty * (ty * 6 - 15) + 10);
    const n00 = hash2d(ix, iy, seed + o * 17);
    const n10 = hash2d(ix + 1, iy, seed + o * 17);
    const n01 = hash2d(ix, iy + 1, seed + o * 17);
    const n11 = hash2d(ix + 1, iy + 1, seed + o * 17);
    const nx0 = n00 + (n10 - n00) * sx;
    const nx1 = n01 + (n11 - n01) * sx;
    val += (nx0 + (nx1 - nx0) * sy) * amp;
    amp *= 0.5;
    // Rotate & scale between octaves (eliminates axis-aligned plaid bands under hillshade)
    const nx = (px * 0.8 - py * 0.6) * 2.02 + 13.7;
    const ny = (px * 0.6 + py * 0.8) * 2.02 + 7.3;
    px = nx;
    py = ny;
  }
  return val;
}

/** Deterministic procedural stylized or topographic map PNG fallback (no external assets needed). */
export function renderProceduralFallbackMap(mapSlug: string, mode: MapArtMode, size: number): Uint8Array {
  let seed = 1337;
  for (let i = 0; i < mapSlug.length; i++) seed = (seed * 31 + mapSlug.charCodeAt(i)) | 0;
  const out = new Uint8Array(size * size * 4);
  const elev = new Float32Array(size * size);

  for (let y = 0; y < size; y++) {
    const v = (y + 0.5) / size;
    for (let x = 0; x < size; x++) {
      const u = (x + 0.5) / size;
      const dx = (u - 0.5) * 2.15;
      const dy = (v - 0.5) * 2.15;
      const radial = Math.max(0, 1.0 - Math.sqrt(dx * dx + dy * dy));
      elev[y * size + x] = clamp01(radial * 0.72 + fbm2d(u * 6, v * 6, seed) * 0.55 - 0.22);
    }
  }

  for (let y = 0; y < size; y++) {
    const ym = Math.max(0, y - 1);
    const yp = Math.min(size - 1, y + 1);
    for (let x = 0; x < size; x++) {
      const xm = Math.max(0, x - 1);
      const xp = Math.min(size - 1, x + 1);
      const idx = y * size + x;
      const e = elev[idx];
      const gx = elev[y * size + xp] - elev[y * size + xm];
      const gy = elev[yp * size + x] - elev[ym * size + x];
      const shade = (-gx - gy) * 12;
      const contour = Math.abs((e * 14) - Math.round(e * 14)) < 0.045 && e > 0.28 ? 1 : 0;
      const p = idx * 4;

      if (mode === "stylized") {
        if (e < 0.28) {
          out[p] = clampByte(108 + e * 60);
          out[p + 1] = clampByte(132 + e * 55);
          out[p + 2] = clampByte(130 + e * 45);
        } else {
          const t = (e - 0.28) / 0.72;
          out[p] = clampByte(206 - t * 24 + shade * 40 - contour * 45);
          out[p + 1] = clampByte(192 - t * 22 + shade * 38 - contour * 45);
          out[p + 2] = clampByte(142 + t * 20 + shade * 30 - contour * 35);
        }
      } else {
        if (e < 0.28) {
          const s = e / 0.28;
          out[p] = clampByte(16 + s * 40 + shade * 18);
          out[p + 1] = clampByte(74 + s * 96 + shade * 26);
          out[p + 2] = clampByte(184 + s * 52 + shade * 32);
        } else if (e < 0.34) {
          // Golden sandy beach
          out[p] = clampByte(228 + shade * 24);
          out[p + 1] = clampByte(212 + shade * 22);
          out[p + 2] = clampByte(96 + shade * 14);
        } else if (e > 0.78) {
          // Crisp snowy peak
          out[p] = clampByte(232 + shade * 22 - contour * 24);
          out[p + 1] = clampByte(238 + shade * 20 - contour * 22);
          out[p + 2] = clampByte(246 + shade * 16 - contour * 18);
        } else {
          const t = (e - 0.34) / 0.44;
          out[p] = clampByte(76 + t * 56 + shade * 45 - contour * 24);
          out[p + 1] = clampByte(138 - t * 18 + shade * 42 - contour * 26);
          out[p + 2] = clampByte(48 + t * 38 + shade * 32 - contour * 20);
        }
      }
      out[p + 3] = 255;
    }
  }
  return out;
}

// ============================================================================
// Pipeline Orchestration, VPS Upload, and Live Verification
// ============================================================================

export interface GeneratedArtEntry {
  slug: ClusterMapSlug;
  mode: MapArtMode;
  filename: string;
  path: string;
  width: number;
  height: number;
  bytes: number;
  source: "uasset" | "procedural";
}

export function generateMapArt(opts: {
  outDir: string;
  size: number;
  maps: readonly ClusterMapSlug[];
  arkDir?: string;
  fallbackOnly?: boolean;
}): GeneratedArtEntry[] {
  mkdirSync(opts.outDir, { recursive: true });
  const arkDir = opts.arkDir ?? resolveArkDir();
  const contentDir = join(arkDir, "ShooterGame", "Content");

  const cleanCache = new Map<string, Uint8Array | null>();
  const loadCleanTemplate = (rel: string, rect: GpsUvRect): Uint8Array | null => {
    const key = `${rel}|${opts.size}`;
    if (cleanCache.has(key)) return cleanCache.get(key)!;
    const full = join(contentDir, rel);
    if (!existsSync(full)) {
      cleanCache.set(key, null);
      return null;
    }
    const tex = extractTexture2DFromUasset(readFileSync(full));
    const rectified = rectifyGpsRect(tex.rgba, tex.width, tex.height, opts.size, opts.size, rect);
    cleanCache.set(key, rectified);
    return rectified;
  };

  const results: GeneratedArtEntry[] = [];
  for (const slug of opts.maps) {
    const spec = MAP_ART_SPECS[slug];
    const srcPath = join(contentDir, spec.uassetRel);
    const useUasset = !opts.fallbackOnly && existsSync(srcPath);

    let stylizedRgba: Uint8Array;
    let terrainRgba: Uint8Array;
    let source: "uasset" | "procedural";

    if (useUasset) {
      const tex = extractTexture2DFromUasset(readFileSync(srcPath));
      const rectified = rectifyGpsRect(tex.rgba, tex.width, tex.height, opts.size, opts.size, spec.gpsRect);
      const clean = loadCleanTemplate(spec.cleanTemplateRel, spec.gpsRect);
      stylizedRgba = renderStylizedMap(rectified, clean, opts.size, opts.size);
      terrainRgba = renderTerrainMap(rectified, clean, opts.size, opts.size, spec);
      source = "uasset";
    } else {
      stylizedRgba = renderProceduralFallbackMap(slug, "stylized", opts.size);
      terrainRgba = renderProceduralFallbackMap(slug, "terrain", opts.size);
      source = "procedural";
    }

    for (const [mode, rgba] of [
      ["stylized", stylizedRgba],
      ["terrain", terrainRgba],
    ] as const) {
      const filename = mapArtFilename(slug, mode);
      const outPath = join(opts.outDir, filename);
      const png = encodePngRgb(rgba, opts.size, opts.size);
      writeFileSync(outPath, png);
      const hdr = parsePngHeader(png);
      results.push({
        slug,
        mode,
        filename,
        path: outPath,
        width: hdr.width,
        height: hdr.height,
        bytes: png.length,
        source,
      });
    }
  }
  return results;
}

const PY_UNPACK_MAPS_ART = `
import hashlib, os, struct, sys, zlib

dest = sys.argv[1]
os.makedirs(dest, exist_ok=True)
raw = zlib.decompress(sys.stdin.buffer.read())
pos = 0
written = 0
skipped = 0
while pos + 4 <= len(raw):
    plen = struct.unpack_from("<I", raw, pos)[0]
    pos += 4
    if plen == 0:
        break
    rel = raw[pos:pos + plen].decode("utf-8")
    pos += plen
    digest = raw[pos:pos + 32]
    pos += 32
    dlen = struct.unpack_from("<I", raw, pos)[0]
    pos += 4
    data = raw[pos:pos + dlen]
    pos += dlen
    # Strict filename check: flat filenames only under dest
    if "/" in rel or "\\\\" in rel or ".." in rel:
        raise SystemExit(f"unsafe filename: {rel}")
    target = os.path.join(dest, rel)
    if os.path.isfile(target):
        with open(target, "rb") as f:
            if hashlib.sha256(f.read()).digest() == digest:
                skipped += 1
                continue
    tmp = f"{target}.{os.getpid()}.tmp"
    with open(tmp, "wb") as f:
        f.write(data)
    os.chmod(tmp, 0o644)
    os.replace(tmp, target)
    written += 1
print(f"uploaded={written} unchanged={skipped}")
`.trim();

/** Atomically uploads generated PNG files to `/srv/ark/maps-art/` on the VPS (preserving existing `.jpg` files). */
export async function uploadMapArtToVps(outDir: string, filenames: string[], remoteDir = "/srv/ark/maps-art"): Promise<void> {
  const { buf, rawBytes, wireBytes } = packDeltaFiles(outDir, filenames);
  console.log(
    `[upload] sending ${filenames.length} files (${(rawBytes / 1024 / 1024).toFixed(2)} MiB raw, ${(wireBytes / 1024 / 1024).toFixed(2)} MiB compressed) -> ${remoteDir}`,
  );
  const res = await sshRun(`python3 -c ${shQuote(PY_UNPACK_MAPS_ART)} ${shQuote(remoteDir)}`, {
    input: buf,
    capture: true,
  });
  if (res.status !== 0) {
    throw new Error(`VPS upload failed (exit ${res.status}): ${String(res.stderr || res.stdout)}`);
  }
  console.log(`[upload] ${String(res.stdout).trim()}`);
}

const PY_VERIFY_MAPS_ART = `
import json, os, struct, sys, urllib.request

dest = sys.argv[1]
public_base = sys.argv[2]
files = sys.argv[3:]
PNG_SIG = b"\\x89PNG\\r\\n\\x1a\\n"
rows = []
ok = True
for fn in files:
    p = os.path.join(dest, fn)
    row = {"file": fn, "exists": False, "bytes": 0, "width": 0, "height": 0, "http_status": 0, "content_type": ""}
    if os.path.isfile(p):
        st = os.stat(p)
        row["exists"] = True
        row["bytes"] = st.st_size
        with open(p, "rb") as f:
            hdr = f.read(24)
        if len(hdr) >= 24 and hdr[:8] == PNG_SIG and hdr[12:16] == b"IHDR":
            row["width"], row["height"] = struct.unpack(">II", hdr[16:24])
    if public_base:
        try:
            req = urllib.request.Request(f"{public_base}/{fn}", method="HEAD")
            with urllib.request.urlopen(req, timeout=5) as resp:
                row["http_status"] = resp.status
                row["content_type"] = resp.headers.get("Content-Type", "")
        except Exception as e:
            row["http_error"] = str(e)
    if not (row["exists"] and row["bytes"] > 1000 and row["width"] > 0 and row["height"] > 0):
        ok = False
    if public_base and (row["http_status"] != 200 or "image/png" not in row["content_type"]):
        ok = False
    rows.append(row)
print(json.dumps({"ok": ok, "files": rows}))
sys.exit(0 if ok else 1)
`.trim();

export async function verifyMapArtOnVps(
  filenames: string[],
  remoteDir = "/srv/ark/maps-art",
  publicBase = "https://gameservers.noisemakerjon.com/maps-art",
): Promise<void> {
  const args = [remoteDir, publicBase, ...filenames].map(shQuote).join(" ");
  const res = await sshRun(`python3 -c ${shQuote(PY_VERIFY_MAPS_ART)} ${args}`, { capture: true });
  const text = String(res.stdout).trim();
  if (!text) {
    throw new Error(`VPS verification returned empty output (exit ${res.status}): ${String(res.stderr)}`);
  }
  const parsed = JSON.parse(text) as {
    ok: boolean;
    files: Array<{
      file: string;
      exists: boolean;
      bytes: number;
      width: number;
      height: number;
      http_status: number;
      content_type: string;
      http_error?: string;
    }>;
  };
  for (const f of parsed.files) {
    const status = f.http_status ? `HTTP ${f.http_status} ${f.content_type}` : f.http_error || "disk-only";
    console.log(
      `  ${f.file.padEnd(28)} ${String(f.width).padStart(4)}x${String(f.height).padEnd(4)} ${(f.bytes / 1024).toFixed(0).padStart(5)} KiB  ${status}`,
    );
  }
  if (!parsed.ok || res.status !== 0) {
    throw new Error("one or more map art files failed VPS verification");
  }
}

async function main() {
  const args = process.argv.slice(2);
  let outDir = join(tmpdir(), "ark-map-art");
  let size = 1024;
  let maps: ClusterMapSlug[] = [...CLUSTER_MAPS];
  let doUpload = false;
  let doVerify = false;
  let fallbackOnly = false;
  let arkDir: string | undefined;

  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--out" && args[i + 1]) outDir = resolve(args[++i]);
    else if (a === "--size" && args[i + 1]) size = Math.max(64, Math.min(2048, Number(args[++i]) | 0));
    else if (a === "--maps" && args[i + 1]) {
      const requested = args[++i].split(",").map((s) => s.trim()).filter(Boolean);
      maps = requested.map((m) => {
        if (!(m in MAP_ART_SPECS)) throw new Error(`unknown cluster map '${m}'`);
        return m as ClusterMapSlug;
      });
    } else if (a === "--ark-dir" && args[i + 1]) arkDir = resolve(args[++i]);
    else if (a === "--upload") doUpload = true;
    else if (a === "--verify") doVerify = true;
    else if (a === "--fallback-only") fallbackOnly = true;
    else if (a === "-h" || a === "--help") {
      console.log(
        "Usage: bun tools/gen-map-art.ts [--out <dir>] [--size 1024] [--maps TheIsland,...] [--upload] [--verify] [--fallback-only]",
      );
      process.exit(0);
    }
  }

  const t0 = performance.now();
  const entries = generateMapArt({ outDir, size, maps, arkDir, fallbackOnly });
  const elapsed = ((performance.now() - t0) / 1000).toFixed(2);
  console.log(`[gen-map-art] generated ${entries.length} PNGs (${size}x${size}) in ${elapsed}s -> ${outDir}`);
  for (const e of entries) {
    const kb = (e.bytes / 1024).toFixed(0).padStart(5);
    console.log(`  ${e.filename.padEnd(28)} ${e.width}x${e.height} ${kb} KiB  [${e.source}]`);
  }

  const filenames = entries.map((e) => e.filename);
  if (doUpload) {
    await uploadMapArtToVps(outDir, filenames);
  }
  if (doVerify) {
    console.log("[verify] checking VPS /srv/ark/maps-art/ and live HTTPS headers...");
    await verifyMapArtOnVps(filenames);
    console.log("[verify] all files verified OK");
  }
}

if (import.meta.main) {
  await main();
}

// ARK cooked asset & UI texture catalog, instant search, RGBA PNG exporter, contact sheet renderer, and ui-kit manifest extractor.
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { open, stat } from "node:fs/promises";
import { basename, dirname, extname, isAbsolute, join, resolve } from "node:path";
import {
  decodeBgra8,
  decodeDxt1,
  decodeDxt5,
  type ExtractedTexture,
  parsePngHeader,
} from "./gen-map-art.ts";
import { contentArkCandidates, firstContentArkDir, resolveArkDir, TARGET_DIR } from "./lib/env.ts";

export { decodeBgra8, decodeDxt1, decodeDxt5, parsePngHeader };
export type { ExtractedTexture };

export const REPO_ROOT = resolve(import.meta.dir, "..");
export const DEFAULT_INDEX_PATH = join(TARGET_DIR, "ark-assets-index.json");

export const ASSET_CATEGORIES = [
  "ui",
  "icon",
  "map",
  "item",
  "dino",
  "font",
  "blueprint",
  "other",
] as const;

export type AssetCategory = (typeof ASSET_CATEGORIES)[number];

export const SUPPORTED_PIXEL_FORMATS = [
  "PF_DXT1",
  "PF_DXT5",
  "PF_B8G8R8A8",
  "PF_G8",
  "PF_BC5",
] as const;

export type SupportedPixelFormat = (typeof SUPPORTED_PIXEL_FORMATS)[number];

export interface AssetRecord {
  unreal_path: string;
  rel_path: string;
  size: number;
  category: AssetCategory;
  asset_class?: string;
  width?: number;
  height?: number;
  pixel_format?: string;
}

/**
 * Compact tuple encoding stored in `target/ark-assets-index.json` so 135k+ assets
 * stay ~9 MB on disk and parse + query in <50 ms:
 *   [relNoExt, extCode (0=.uasset, 1=.umap), sizeBytes, catIdx]
 *   [relNoExt, extCode, sizeBytes, catIdx, classIdx, width, height, fmtIdx]
 */
export type CompactIndexRow =
  | [string, 0 | 1, number, number]
  | [string, 0 | 1, number, number, number, number, number, number];

export interface AssetIndexFile {
  version: 1;
  arkDir: string;
  contentDir: string;
  builtAt: string;
  totalFiles: number;
  headerScanned: number;
  texturesIndexed: number;
  categories: AssetCategory[];
  classes: string[];
  formats: string[];
  entries: CompactIndexRow[];
}

export interface UassetHeaderMeta {
  asset_class?: string;
  width?: number;
  height?: number;
  pixel_format?: string;
  totalHeaderSize: number;
}

// ============================================================================
// Path Conversion & Categorization
// ============================================================================

/** Normalizes slashes and converts a relative Content path into `/Game/Dir/Asset.Asset`. */
export function toUnrealObjectPath(relPath: string): string {
  const norm = relPath.replace(/\\/g, "/").replace(/^\/+/, "");
  const noExt = norm.replace(/\.(uasset|umap)$/i, "");
  const slash = noExt.lastIndexOf("/");
  const stem = slash >= 0 ? noExt.slice(slash + 1) : noExt;
  return `/Game/${noExt}.${stem}`;
}

/** Converts `/Game/Dir/Asset.Asset` or `/Game/Dir/Asset` or relative path into a normalized `Dir/Asset.uasset` rel path. */
export function unrealPathToRelPath(input: string, ext: ".uasset" | ".umap" = ".uasset"): string {
  let s = input.trim().replace(/\\/g, "/");
  if (s.startsWith("/Game/")) {
    s = s.slice("/Game/".length);
  } else if (s.startsWith("Game/")) {
    s = s.slice("Game/".length);
  }
  s = s.replace(/^\/+/, "");
  if (/\.(uasset|umap)$/i.test(s)) return s;
  // Strip `.ObjectName` suffix from `/Game/Path/Asset.Asset`
  const lastSlash = s.lastIndexOf("/");
  const dot = s.indexOf(".", lastSlash + 1);
  if (dot >= 0) s = s.slice(0, dot);
  return `${s}${ext}`;
}

/** Classifies a relative `ShooterGame/Content` path into one of the 8 catalog categories. */
export function classifyAsset(relPath: string): AssetCategory {
  const norm = relPath.replace(/\\/g, "/");
  const lower = norm.toLowerCase();
  if (lower.endsWith(".umap")) return "map";
  const slash = norm.lastIndexOf("/");
  const file = slash >= 0 ? norm.slice(slash + 1) : norm;

  if (
    /\/fonts?\//i.test(norm) ||
    /(?:font|roboto|opensans|gobold|sansation|handwriting)/i.test(file)
  ) {
    return "font";
  }
  if (
    /(?:weapon(?:gps|map)|\/maps?\/|handmademap|pagesTop|ragmap|gen2_map|mapaberration|spawnmap|iconmapmarker|mapmarker)/i.test(
      norm,
    )
  ) {
    return "map";
  }
  if (
    /\/(?:icons?|statusicons|statsicons|eventicons|sponsoredmodicons)\//i.test(norm) ||
    /(?:^|_)icon(?:$|_|\.)|hud_.*_icon|head_icon/i.test(file)
  ) {
    return "icon";
  }
  if (
    /(?:^|\/)(?:ui|hud)\//i.test(norm) ||
    /(?:widget|border|panel|tooltip|progressbar|crosshair|^hud_|_hud(?:\.|_)|_ui(?:\.|_))/i.test(file)
  ) {
    return "ui";
  }
  if (/(?:^|\/)(?:items?|weapon[^/]*)\//i.test(norm) || /primalitem/i.test(file)) {
    return "item";
  }
  if (/(?:^|\/)dinos?\//i.test(norm) || /dinocharacter|_character_bp/i.test(file)) {
    return "dino";
  }
  if (/(?:^|\/)(?:core)?blueprints?\//i.test(norm) || /(?:^bp_|_bp\.uasset$|blueprint)/i.test(file)) {
    return "blueprint";
  }
  return "other";
}

/** True when a `.uasset` should be fast-header-scanned during `index` (UI, Icons, Maps, HUD, Fonts). */
export function shouldHeaderScan(relPath: string): boolean {
  const norm = relPath.replace(/\\/g, "/");
  if (!norm.toLowerCase().endsWith(".uasset")) return false;
  if (/^PrimalEarth\/UI\//i.test(norm)) return true;
  if (/\/(?:UI|StatusIcons|StatsIcons|Icons|Fonts)\//i.test(norm)) return true;
  const slash = norm.lastIndexOf("/");
  const file = slash >= 0 ? norm.slice(slash + 1) : norm;
  return /(?:Icon|Map|HUD|Font)/i.test(file);
}

/** `arkDir`'s `ShooterGame/Content`, else the first ARK folder that has game content (see firstContentArkDir). */
export function resolveContentDir(arkDir?: string): string {
  return join(arkDir ?? firstContentArkDir(contentArkCandidates()) ?? resolveArkDir(), "ShooterGame", "Content");
}

// ============================================================================
// Pure TypeScript UE4.5-ARK Header Parser + Extended Texture Decoders
// ============================================================================

const PACKAGE_FILE_TAG = 0x9e2a83c1;
const BULKDATA_FORCE_INLINE = 0x40;

interface ParsedPackageHeader {
  totalHeaderSize: number;
  nameCount: number;
  nameOffset: number;
  exportCount: number;
  exportOffset: number;
  importCount: number;
  importOffset: number;
  dependsOffset: number;
  bulkDataStartOffset: number;
}

function parsePackageSummary(buf: Buffer): ParsedPackageHeader | null {
  if (buf.length < 64) return null;
  if (buf.readUInt32LE(0) !== PACKAGE_FILE_TAG) return null;
  let pos = 4;
  pos += 16; // legacyFileVersion, legacyUe3Version, fileVersionUe4, fileVersionLicenseeUe4
  if (pos + 4 > buf.length) return null;
  const customCount = buf.readInt32LE(pos);
  pos += 4;
  if (customCount < 0 || customCount > 1024) return null;
  pos += customCount * 20;
  if (pos + 8 > buf.length) return null;
  const totalHeaderSize = buf.readInt32LE(pos);
  pos += 4;
  // FolderName FString
  const folderLen = buf.readInt32LE(pos);
  pos += 4;
  if (folderLen > 0) {
    if (folderLen > 4096 || pos + folderLen > buf.length) return null;
    pos += folderLen;
  } else if (folderLen < 0) {
    const byteLen = -folderLen * 2;
    if (byteLen > 8192 || pos + byteLen > buf.length) return null;
    pos += byteLen;
  }
  if (pos + 32 > buf.length) return null;
  pos += 4; // packageFlags
  const nameCount = buf.readInt32LE(pos); pos += 4;
  const nameOffset = buf.readInt32LE(pos); pos += 4;
  const exportCount = buf.readInt32LE(pos); pos += 4;
  const exportOffset = buf.readInt32LE(pos); pos += 4;
  const importCount = buf.readInt32LE(pos); pos += 4;
  const importOffset = buf.readInt32LE(pos); pos += 4;
  const dependsOffset = buf.readInt32LE(pos); pos += 4;
  let bulkDataStartOffset = 0;
  if (nameOffset >= 16 && nameOffset <= buf.length) {
    bulkDataStartOffset = Number(buf.readBigInt64LE(nameOffset - 16));
  }
  return {
    totalHeaderSize,
    nameCount,
    nameOffset,
    exportCount,
    exportOffset,
    importCount,
    importOffset,
    dependsOffset,
    bulkDataStartOffset,
  };
}

interface PixelFormatHit {
  offset: number; // byte offset of `PF_` string
  fmtLen: number; // FString byte length (including trailing NUL)
  pixelFormat: string;
  width?: number;
  height?: number;
}

/** Locates the first valid UE4 `FTexturePlatformData` `PF_*` FString starting at `searchFrom`. */
function findPixelFormatFString(buf: Buffer, searchFrom: number): PixelFormatHit | null {
  let cursor = Math.max(4, searchFrom);
  while (cursor < buf.length - 6) {
    const idx = buf.indexOf("PF_", cursor);
    if (idx < 0) return null;
    cursor = idx + 3;
    if (idx < 4) continue;
    const slen = buf.readInt32LE(idx - 4);
    if (slen < 5 || slen > 40 || idx + slen > buf.length) continue;
    if (buf[idx + slen - 1] !== 0) continue;
    const fmt = buf.subarray(idx, idx + slen - 1).toString("ascii");
    if (!/^PF_[A-Za-z0-9_]+$/.test(fmt)) continue;

    let width: number | undefined;
    let height: number | undefined;
    const p = idx - 4;
    if (p >= 12) {
      const sx = buf.readInt32LE(p - 12);
      const sy = buf.readInt32LE(p - 8);
      if (sx > 0 && sx <= 16384 && sy > 0 && sy <= 16384) {
        width = sx;
        height = sy;
      }
    }
    return { offset: idx, fmtLen: slen, pixelFormat: fmt, width, height };
  }
  return null;
}

/**
 * Fast header-only UE4 `.uasset` metadata parser (works on a partial buffer, e.g. first 4-16 KB).
 * Extracts `asset_class`, plus `width`, `height`, `pixel_format` when `FTexturePlatformData` is present.
 */
export function parseUassetHeaderMetadata(buf: Buffer, assetStem?: string): UassetHeaderMeta | null {
  const hdr = parsePackageSummary(buf);
  if (!hdr) return null;

  let assetClass: string | undefined;

  // Resolve primary export's class from NameTable + ImportTable + ExportTable when present in buffer
  if (
    hdr.nameCount > 0 &&
    hdr.nameCount < 100_000 &&
    hdr.nameOffset > 0 &&
    hdr.nameOffset < buf.length &&
    hdr.exportCount > 0 &&
    hdr.exportOffset > 0 &&
    hdr.exportOffset < buf.length
  ) {
    const names: string[] = [];
    let pos = hdr.nameOffset;
    for (let i = 0; i < hdr.nameCount && pos + 4 <= buf.length; i++) {
      const len = buf.readInt32LE(pos);
      pos += 4;
      if (len === 0) {
        names.push("");
      } else if (len > 0 && len < 4096 && pos + len <= buf.length) {
        names.push(buf.subarray(pos, pos + len - 1).toString("utf8"));
        pos += len;
      } else if (len < 0 && -len < 4096 && pos + -len * 2 <= buf.length) {
        const c = -len;
        names.push(buf.subarray(pos, pos + (c - 1) * 2).toString("utf16le"));
        pos += c * 2;
      } else {
        break;
      }
    }

    const imports: string[] = [];
    if (hdr.importCount > 0 && hdr.importOffset > 0 && hdr.importOffset < buf.length) {
      let ip = hdr.importOffset;
      for (let i = 0; i < hdr.importCount && ip + 28 <= buf.length; i++) {
        const objIdx = buf.readInt32LE(ip + 20);
        imports.push(names[objIdx] ?? "");
        ip += 28;
      }
    }

    const span = hdr.dependsOffset - hdr.exportOffset;
    const stride =
      hdr.exportCount > 0 && span > 0 && span % hdr.exportCount === 0
        ? span / hdr.exportCount
        : 76;

    const stemLower = assetStem?.toLowerCase();
    let fallbackClass: string | undefined;
    for (let i = 0; i < hdr.exportCount; i++) {
      const ep = hdr.exportOffset + i * stride;
      if (ep + 20 > buf.length) break;
      const classIdx = buf.readInt32LE(ep);
      const outerIdx = buf.readInt32LE(ep + 8);
      const objIdx = buf.readInt32LE(ep + 12);
      const objName = names[objIdx] ?? "";
      const clsName =
        classIdx < 0 ? imports[-classIdx - 1] : classIdx === 0 ? "Class" : undefined;

      if (!fallbackClass && outerIdx === 0 && clsName) {
        fallbackClass = clsName;
      }
      if (hdr.exportCount === 1 || (stemLower && objName.toLowerCase() === stemLower)) {
        if (clsName) {
          assetClass = clsName;
          break;
        }
      }
    }
    if (!assetClass) assetClass = fallbackClass;
  }

  let width: number | undefined;
  let height: number | undefined;
  let pixelFormat: string | undefined;

  if (hdr.totalHeaderSize > 0 && hdr.totalHeaderSize < buf.length) {
    const pf = findPixelFormatFString(buf, hdr.totalHeaderSize);
    if (pf) {
      pixelFormat = pf.pixelFormat;
      width = pf.width;
      height = pf.height;
      if (!assetClass) assetClass = "Texture2D";
    }
  }

  return {
    asset_class: assetClass,
    width,
    height,
    pixel_format: pixelFormat,
    totalHeaderSize: hdr.totalHeaderSize,
  };
}

/** Decodes 8-bit single-channel grayscale (`PF_G8`) into tightly packed RGBA8. */
export function decodeG8(src: Uint8Array, width: number, height: number): Uint8Array {
  const n = width * height;
  const out = new Uint8Array(n * 4);
  const lim = Math.min(n, src.length);
  for (let i = 0; i < lim; i++) {
    const v = src[i];
    const di = i * 4;
    out[di] = v;
    out[di + 1] = v;
    out[di + 2] = v;
    out[di + 3] = 255;
  }
  return out;
}

/** Helper: decodes one 8-byte BC4 / DXT5-alpha 4x4 block into 16 single-channel values. */
function decodeBc4Block(src: Uint8Array, off: number, pal: Uint8Array, vals: Uint8Array): void {
  const a0 = src[off];
  const a1 = src[off + 1];
  pal[0] = a0;
  pal[1] = a1;
  if (a0 > a1) {
    for (let i = 1; i <= 6; i++) pal[i + 1] = (((7 - i) * a0 + i * a1 + 3) / 7) | 0;
  } else {
    for (let i = 1; i <= 4; i++) pal[i + 1] = (((5 - i) * a0 + i * a1 + 2) / 5) | 0;
    pal[6] = 0;
    pal[7] = 255;
  }
  const bitsLo = (src[off + 2] | (src[off + 3] << 8) | (src[off + 4] << 16)) >>> 0;
  const bitsHi = (src[off + 5] | (src[off + 6] << 8) | (src[off + 7] << 16)) >>> 0;
  for (let k = 0; k < 16; k++) {
    const idx = k < 8 ? (bitsLo >>> (k * 3)) & 7 : (bitsHi >>> ((k - 8) * 3)) & 7;
    vals[k] = pal[idx];
  }
}

/** Decodes BC5 / ATI2 2-channel normal maps (`PF_BC5`) into RGBA8 with reconstructed Z normal. */
export function decodeBc5(src: Uint8Array, width: number, height: number): Uint8Array {
  const out = new Uint8Array(width * height * 4);
  const bx = (width + 3) >> 2;
  const by = (height + 3) >> 2;
  const pal = new Uint8Array(8);
  const rx = new Uint8Array(16);
  const ry = new Uint8Array(16);
  let off = 0;
  for (let ty = 0; ty < by; ty++) {
    for (let tx = 0; tx < bx; tx++) {
      if (off + 16 > src.length) return out;
      decodeBc4Block(src, off, pal, rx);
      decodeBc4Block(src, off + 8, pal, ry);
      off += 16;
      for (let py = 0; py < 4; py++) {
        const y = ty * 4 + py;
        if (y >= height) continue;
        for (let px = 0; px < 4; px++) {
          const x = tx * 4 + px;
          if (x >= width) continue;
          const k = py * 4 + px;
          const r = rx[k];
          const g = ry[k];
          const nx = (r / 255) * 2 - 1;
          const ny = (g / 255) * 2 - 1;
          const nz = Math.sqrt(Math.max(0, 1 - nx * nx - ny * ny));
          const b = Math.max(0, Math.min(255, Math.round((nz * 0.5 + 0.5) * 255)));
          const di = (y * width + x) * 4;
          out[di] = r;
          out[di + 1] = g;
          out[di + 2] = b;
          out[di + 3] = 255;
        }
      }
    }
  }
  return out;
}

/**
 * Extracts and decodes the highest-resolution mip from a cooked UE4.5-ARK `UTexture2D` `.uasset`.
 * Supports `PF_DXT1`, `PF_DXT5`, `PF_B8G8R8A8`, `PF_G8`, and `PF_BC5` with clear errors for others.
 */
export function extractTextureFromUasset(buf: Buffer): ExtractedTexture {
  const hdr = parsePackageSummary(buf);
  if (!hdr) {
    throw new Error("invalid UE4 .uasset header or package magic");
  }
  if (hdr.totalHeaderSize <= 0 || hdr.totalHeaderSize >= buf.length) {
    throw new Error(`invalid totalHeaderSize (${hdr.totalHeaderSize}) for buffer length ${buf.length}`);
  }

  const pf = findPixelFormatFString(buf, hdr.totalHeaderSize);
  if (!pf) {
    throw new Error("no UTexture2D pixel format (PF_*) found in .uasset (likely not a Texture2D)");
  }
  const { pixelFormat } = pf;
  if (!(SUPPORTED_PIXEL_FORMATS as readonly string[]).includes(pixelFormat)) {
    throw new Error(
      `unsupported pixel format "${pixelFormat}" (supported: ${SUPPORTED_PIXEL_FORMATS.join(", ")})`,
    );
  }

  const p = pf.offset - 4;
  const q = p + 4 + pf.fmtLen;
  if (q + 8 > buf.length) {
    throw new Error("truncated FTexturePlatformData header");
  }
  const numMips = buf.readInt32LE(q + 4);
  if (numMips <= 0 || numMips > 32) {
    throw new Error(`unexpected mip count ${numMips}`);
  }

  let mp = q + 8;
  for (let m = 0; m < numMips && mp + 32 <= buf.length; m++) {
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
      dataOffset = hdr.bulkDataStartOffset + offsetInFile;
    }
    if (mp + 8 > buf.length) break;
    const mipW = buf.readInt32LE(mp); mp += 4;
    const mipH = buf.readInt32LE(mp); mp += 4;

    if (
      sizeOnDisk > 0 &&
      mipW > 0 &&
      mipH > 0 &&
      dataOffset >= 0 &&
      dataOffset + sizeOnDisk <= buf.length
    ) {
      const raw = buf.subarray(dataOffset, dataOffset + sizeOnDisk);
      let rgba: Uint8Array;
      switch (pixelFormat) {
        case "PF_DXT1":
          rgba = decodeDxt1(raw, mipW, mipH);
          break;
        case "PF_DXT5":
          rgba = decodeDxt5(raw, mipW, mipH);
          break;
        case "PF_B8G8R8A8":
          rgba = decodeBgra8(raw, mipW, mipH);
          break;
        case "PF_G8":
          rgba = decodeG8(raw, mipW, mipH);
          break;
        case "PF_BC5":
          rgba = decodeBc5(raw, mipW, mipH);
          break;
        default:
          throw new Error(`unsupported pixel format "${pixelFormat}"`);
      }
      return { width: mipW, height: mipH, pixelFormat, rgba };
    }
  }
  throw new Error(`no valid mip payload found in .uasset (${pixelFormat}, numMips=${numMips})`);
}

// ============================================================================
// Index Building, Saving, Loading & Instant Multi-Word Search
// ============================================================================

const CAT_INDEX = new Map<AssetCategory, number>(
  ASSET_CATEGORIES.map((c, i) => [c, i]),
);

/** Expands a compact index row back into a full `AssetRecord`. */
export function expandIndexRow(index: AssetIndexFile, row: CompactIndexRow): AssetRecord {
  const [relNoExt, extCode, size, catIdx] = row;
  const ext = extCode === 1 ? ".umap" : ".uasset";
  const rel_path = `${relNoExt}${ext}`;
  const slash = relNoExt.lastIndexOf("/");
  const stem = slash >= 0 ? relNoExt.slice(slash + 1) : relNoExt;
  const rec: AssetRecord = {
    unreal_path: `/Game/${relNoExt}.${stem}`,
    rel_path,
    size,
    category: index.categories[catIdx] ?? "other",
  };
  if (row.length === 8) {
    const cls = index.classes[row[4]];
    const w = row[5];
    const h = row[6];
    const fmt = index.formats[row[7]];
    if (cls) rec.asset_class = cls;
    if (w > 0) rec.width = w;
    if (h > 0) rec.height = h;
    if (fmt) rec.pixel_format = fmt;
  }
  return rec;
}

export interface BuildIndexOptions {
  arkDir?: string;
  contentDir?: string;
  indexPath?: string;
  concurrency?: number;
  writeDisk?: boolean;
}

export interface BuildIndexResult {
  index: AssetIndexFile;
  indexPath: string;
  elapsedMs: number;
  walkMs: number;
  scanMs: number;
}

/** Walks `ShooterGame/Content`, header-scans UI/Icon/Map/HUD/Font `.uasset`s, and caches compact JSON. */
export async function buildAssetIndex(opts: BuildIndexOptions = {}): Promise<BuildIndexResult> {
  const t0 = performance.now();
  const contentDir = opts.contentDir ?? resolveContentDir(opts.arkDir);
  const arkDir = opts.arkDir ?? resolve(contentDir, "..", "..");
  const indexPath = opts.indexPath ?? DEFAULT_INDEX_PATH;
  const concurrency = Math.max(4, opts.concurrency ?? 64);

  if (!existsSync(contentDir)) {
    throw new Error(`ARK Content directory not found: ${contentDir} (set ARK_DIR if installed elsewhere)`);
  }

  // Phase 1: fast iterative directory walk
  const discovered: Array<{ abs: string; relNoExt: string; extCode: 0 | 1; scan: boolean; catIdx: number }> = [];
  const stack: Array<{ abs: string; rel: string }> = [{ abs: contentDir, rel: "" }];
  while (stack.length > 0) {
    const { abs, rel } = stack.pop()!;
    let entries;
    try {
      entries = readdirSync(abs, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const e of entries) {
      const childRel = rel ? `${rel}/${e.name}` : e.name;
      if (e.isDirectory()) {
        stack.push({ abs: join(abs, e.name), rel: childRel });
      } else {
        const lower = e.name.toLowerCase();
        let extCode: 0 | 1 | -1 = -1;
        let relNoExt = "";
        if (lower.endsWith(".uasset")) {
          extCode = 0;
          relNoExt = childRel.slice(0, -7);
        } else if (lower.endsWith(".umap")) {
          extCode = 1;
          relNoExt = childRel.slice(0, -5);
        }
        if (extCode !== -1) {
          const cat = classifyAsset(childRel);
          discovered.push({
            abs: join(abs, e.name),
            relNoExt,
            extCode,
            scan: extCode === 0 && shouldHeaderScan(childRel),
            catIdx: CAT_INDEX.get(cat) ?? 7,
          });
        }
      }
    }
  }
  const walkMs = Math.round(performance.now() - t0);

  // Deterministic order by relative path
  discovered.sort((a, b) => (a.relNoExt < b.relNoExt ? -1 : a.relNoExt > b.relNoExt ? 1 : a.extCode - b.extCode));

  // Phase 2: concurrent stat + selective fast UE4 header scan
  const tScan0 = performance.now();
  const classTable: string[] = [""];
  const classIds = new Map<string, number>([["", 0]]);
  const fmtTable: string[] = [""];
  const fmtIds = new Map<string, number>([["", 0]]);
  const intern = (table: string[], map: Map<string, number>, val: string | undefined): number => {
    if (!val) return 0;
    let id = map.get(val);
    if (id === undefined) {
      id = table.length;
      table.push(val);
      map.set(val, id);
    }
    return id;
  };

  const rows: CompactIndexRow[] = new Array(discovered.length);
  let headerScanned = 0;
  let texturesIndexed = 0;
  let cursor = 0;

  const INITIAL_HEADER_BYTES = 4096;
  const MAX_HEADER_BYTES = 32768;

  const worker = async () => {
    const smallBuf = Buffer.allocUnsafe(INITIAL_HEADER_BYTES);
    while (true) {
      const i = cursor++;
      if (i >= discovered.length) break;
      const item = discovered[i];
      if (!item.scan) {
        let size = 0;
        try {
          const st = await stat(item.abs);
          size = st.size;
        } catch {
          size = 0;
        }
        rows[i] = [item.relNoExt, item.extCode, size, item.catIdx];
        continue;
      }

      headerScanned++;
      let size = 0;
      let meta: UassetHeaderMeta | null = null;
      try {
        const fh = await open(item.abs, "r");
        try {
          const st = await fh.stat();
          size = st.size;
          const firstLen = Math.min(size, INITIAL_HEADER_BYTES);
          const { bytesRead } = await fh.read(smallBuf, 0, firstLen, 0);
          const slash = item.relNoExt.lastIndexOf("/");
          const stem = slash >= 0 ? item.relNoExt.slice(slash + 1) : item.relNoExt;
          meta = parseUassetHeaderMetadata(smallBuf.subarray(0, bytesRead), stem);
          // Fonts and large-header assets put `PF_*` further past `totalHeaderSize`; do one bounded retry
          if (
            meta &&
            !meta.pixel_format &&
            size > INITIAL_HEADER_BYTES &&
            (meta.totalHeaderSize > INITIAL_HEADER_BYTES - 512 || meta.asset_class === "Font")
          ) {
            const want = Math.min(size, Math.min(MAX_HEADER_BYTES, Math.max(16384, meta.totalHeaderSize + 12288)));
            const bigBuf = Buffer.allocUnsafe(want);
            const r2 = await fh.read(bigBuf, 0, want, 0);
            meta = parseUassetHeaderMetadata(bigBuf.subarray(0, r2.bytesRead), stem);
          }
        } finally {
          await fh.close();
        }
      } catch {
        meta = null;
      }

      if (meta && (meta.asset_class || meta.pixel_format || meta.width || meta.height)) {
        const clsIdx = intern(classTable, classIds, meta.asset_class);
        const fmtIdx = intern(fmtTable, fmtIds, meta.pixel_format);
        if (meta.pixel_format) texturesIndexed++;
        rows[i] = [
          item.relNoExt,
          item.extCode,
          size,
          item.catIdx,
          clsIdx,
          meta.width ?? 0,
          meta.height ?? 0,
          fmtIdx,
        ];
      } else {
        rows[i] = [item.relNoExt, item.extCode, size, item.catIdx];
      }
    }
  };

  await Promise.all(Array.from({ length: concurrency }, () => worker()));
  const scanMs = Math.round(performance.now() - tScan0);

  const index: AssetIndexFile = {
    version: 1,
    arkDir,
    contentDir,
    builtAt: new Date().toISOString(),
    totalFiles: rows.length,
    headerScanned,
    texturesIndexed,
    categories: [...ASSET_CATEGORIES],
    classes: classTable,
    formats: fmtTable,
    entries: rows,
  };

  if (opts.writeDisk !== false) {
    mkdirSync(dirname(indexPath), { recursive: true });
    writeFileSync(indexPath, JSON.stringify(index));
  }

  return {
    index,
    indexPath,
    elapsedMs: Math.round(performance.now() - t0),
    walkMs,
    scanMs,
  };
}

/** Loads the cached index from disk (typically <30 ms). */
export function loadAssetIndex(indexPath = DEFAULT_INDEX_PATH): AssetIndexFile {
  if (!existsSync(indexPath)) {
    throw new Error(
      `Asset index not found at ${indexPath}. Build it once with: bun tools/ark-assets.ts index`,
    );
  }
  const parsed = JSON.parse(readFileSync(indexPath, "utf8")) as AssetIndexFile;
  if (!parsed || parsed.version !== 1 || !Array.isArray(parsed.entries)) {
    throw new Error(`Invalid or outdated asset index at ${indexPath}. Rebuild with: bun tools/ark-assets.ts index --rebuild`);
  }
  return parsed;
}

export interface SearchOptions {
  kind?: AssetCategory;
  limit?: number;
  texturesOnly?: boolean;
}

export interface SearchResult {
  totalMatches: number;
  elapsedMs: number;
  results: AssetRecord[];
}

/** Instant multi-word case-insensitive search over the compact in-memory index. */
export function searchAssetIndex(
  index: AssetIndexFile,
  words: readonly string[],
  opts: SearchOptions = {},
): SearchResult {
  const t0 = performance.now();
  const tokens = words
    .flatMap((w) => w.trim().toLowerCase().split(/\s+/))
    .filter((w) => w.length > 0);
  const kindIdx = opts.kind ? index.categories.indexOf(opts.kind) : -1;
  const limit = opts.limit ?? 50;
  const texturesOnly = opts.texturesOnly ?? false;
  const fullPhrase = tokens.join("_");

  const scored: Array<{ row: CompactIndexRow; score: number }> = [];
  const entries = index.entries;
  const classes = index.classes;
  const formats = index.formats;

  for (let i = 0; i < entries.length; i++) {
    const row = entries[i];
    if (kindIdx >= 0 && row[3] !== kindIdx) continue;
    const hasTexMeta = row.length === 8 && row[7] > 0;
    if (texturesOnly && !hasTexMeta) continue;

    const relNoExt = row[0];
    const relLower = relNoExt.toLowerCase();
    const clsLower = row.length === 8 && row[4] > 0 ? classes[row[4]].toLowerCase() : "";
    const fmtLower = row.length === 8 && row[7] > 0 ? formats[row[7]].toLowerCase() : "";

    let matched = true;
    for (let k = 0; k < tokens.length; k++) {
      const tok = tokens[k];
      if (!relLower.includes(tok) && !clsLower.includes(tok) && !fmtLower.includes(tok)) {
        matched = false;
        break;
      }
    }
    if (!matched) continue;

    const slash = relLower.lastIndexOf("/");
    const stemLower = slash >= 0 ? relLower.slice(slash + 1) : relLower;

    let score = 0;
    if (tokens.length > 0) {
      if (stemLower === fullPhrase || (tokens.length === 1 && stemLower === tokens[0])) {
        score += 220;
      }
      let stemHits = 0;
      for (const tok of tokens) {
        if (stemLower.includes(tok)) stemHits++;
      }
      if (stemHits === tokens.length) score += 100;
      else score += stemHits * 25;
    }
    if (hasTexMeta) score += 45;
    if (row.length === 8 && classes[row[4]] === "Texture2D") score += 20;
    if (relLower.startsWith("primalearth/ui/")) score += 30;
    else if (relLower.startsWith("primalearth/coreblueprints/statusicons/")) score += 25;
    else if (relLower.startsWith("primalearth/")) score += 10;
    // Slight preference for canonical shorter paths over deep mod duplicates
    score -= Math.min(25, Math.floor(relNoExt.length / 8));

    scored.push({ row, score });
  }

  scored.sort((a, b) => b.score - a.score || (a.row[0] < b.row[0] ? -1 : a.row[0] > b.row[0] ? 1 : 0));

  const slice = limit > 0 ? scored.slice(0, limit) : scored;
  const results = slice.map((s) => expandIndexRow(index, s.row));
  return {
    totalMatches: scored.length,
    elapsedMs: Math.round((performance.now() - t0) * 10) / 10,
    results,
  };
}

import { encodePngRgba, renderContactSheet, rgbaToHex, sampleTextureColors, type RenderedSheet, type SampledTextureColors, type SheetTileInput } from "./ark-assets-render.ts";
export { encodePngRgba, renderContactSheet, rgbaToHex, sampleTextureColors };
export type { RenderedSheet, SampledTextureColors, SheetTileInput };
// ============================================================================
// Core Native ARK UI Kit Definition & Exporter
// ============================================================================

export type UiKitGroup = "panel" | "border" | "button" | "stat" | "slot" | "map";

export interface UiKitRoleSpec {
  role: string;
  group: UiKitGroup;
  relPath: string;
}

/** Curated map of logical ARK UI roles to official cooked `.uasset` textures. */
export const UI_KIT_ROLES: readonly UiKitRoleSpec[] = [
  // Panel backgrounds & dividers
  { role: "panel_bg_main", group: "panel", relPath: "PrimalEarth/UI/Textures/MainMenuPanelBG.uasset" },
  { role: "panel_bg_tooltip", group: "panel", relPath: "PrimalEarth/UI/Textures/ToolTipBg.uasset" },
  { role: "panel_divider", group: "panel", relPath: "PrimalEarth/UI/Textures/SplittingLine.uasset" },
  { role: "panel_progress_bg", group: "panel", relPath: "PrimalEarth/UI/Textures/HUDElement_Progress_Background.uasset" },
  { role: "panel_progress_fg", group: "panel", relPath: "PrimalEarth/UI/Textures/HUDElement_Progress_Foreground.uasset" },

  // 9-slice Borders
  { role: "border_normal", group: "border", relPath: "PrimalEarth/UI/Textures/BaseBorderNormal.uasset" },
  { role: "border_highlight", group: "border", relPath: "PrimalEarth/UI/Textures/BaseBorderHighlight.uasset" },
  { role: "border_bold", group: "border", relPath: "PrimalEarth/UI/Textures/BaseBorderBold.uasset" },
  { role: "border_wide", group: "border", relPath: "PrimalEarth/UI/Textures/BaseBorderWideNormal.uasset" },
  { role: "border_panel_bg", group: "border", relPath: "PrimalEarth/UI/Inventory/Textures/BorderBg.uasset" },
  { role: "border_panel_highlight", group: "border", relPath: "PrimalEarth/UI/Inventory/Textures/PanelBorderHighlight.uasset" },
  { role: "border_progressbar", group: "border", relPath: "PrimalEarth/UI/Textures/BaseBoxProgressbar.uasset" },

  // Buttons & Controls
  { role: "button_normal", group: "button", relPath: "PrimalEarth/UI/Inventory/Textures/StatsButtonNormal.uasset" },
  { role: "button_hover", group: "button", relPath: "PrimalEarth/UI/Inventory/Textures/StatsButtonHover.uasset" },
  { role: "button_pressed", group: "button", relPath: "PrimalEarth/UI/Inventory/Textures/StatsButtonPressed.uasset" },
  { role: "button_wide_normal", group: "button", relPath: "PrimalEarth/UI/Textures/BaseListWideButtonNormal.uasset" },
  { role: "button_wide_highlight", group: "button", relPath: "PrimalEarth/UI/Textures/BaseListWideButtonHighlight.uasset" },
  { role: "button_simple", group: "button", relPath: "PrimalEarth/UI/Textures/T_ButtonSimple.uasset" },
  { role: "checkbox_off", group: "button", relPath: "PrimalEarth/UI/Textures/T_CheckBox.uasset" },
  { role: "checkbox_on", group: "button", relPath: "PrimalEarth/UI/Textures/T_CheckBox_Checked.uasset" },
  { role: "button_close", group: "button", relPath: "PrimalEarth/UI/Textures/ExitIcon.uasset" },

  // Core Survivor & Dino Stat Icons
  { role: "stat_health", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/Health_Icon.uasset" },
  { role: "stat_stamina", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/Stamina_Icon.uasset" },
  { role: "stat_oxygen", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/O2_Icon.uasset" },
  { role: "stat_food", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/Food_Icon.uasset" },
  { role: "stat_water", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/Water_Icon.uasset" },
  { role: "stat_weight", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/Weight_Icon.uasset" },
  { role: "stat_melee", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/Melee_Icon.uasset" },
  { role: "stat_speed", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/Speed_Icon.uasset" },
  { role: "stat_fortitude", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/Fortitude_Icon.uasset" },
  { role: "stat_crafting", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/CraftSpeed_Icon.uasset" },
  { role: "stat_torpor", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/Torpid_Icon.uasset" },
  { role: "stat_levelup_plus", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/Plus_Icon.uasset" },
  { role: "stat_xp", group: "stat", relPath: "PrimalEarth/CoreBlueprints/StatusIcons/XP_Icon.uasset" },

  // Inventory Item Slot Frames
  { role: "slot_normal", group: "slot", relPath: "PrimalEarth/UI/Inventory/Textures/ItemNormalBox.uasset" },
  { role: "slot_highlight", group: "slot", relPath: "PrimalEarth/UI/Inventory/Textures/ItemHighlightBox.uasset" },
  { role: "slot_equipped_overlay", group: "slot", relPath: "PrimalEarth/UI/Inventory/Textures/SlotEquippedBgOverlay.uasset" },
  { role: "slot_quality_overlay", group: "slot", relPath: "PrimalEarth/UI/Textures/Slot_Item_Quality_Overlay_BG.uasset" },
  { role: "slot_item_bg", group: "slot", relPath: "PrimalEarth/UI/Textures/T_InventoryItemBkg.uasset" },
  { role: "slot_item_bg_bright", group: "slot", relPath: "PrimalEarth/UI/Textures/T_InventoryItemBrightBkg.uasset" },
  { role: "slot_blueprint_bg", group: "slot", relPath: "PrimalEarth/UI/Textures/BluePrint_Background.uasset" },
  { role: "slot_engram_bg", group: "slot", relPath: "PrimalEarth/UI/Textures/Engram_Background.uasset" },

  // Map, Bed, Death, Obelisk & Hub Icons
  { role: "map_marker", group: "map", relPath: "PrimalEarth/UI/Textures/IconMapMarker.uasset" },
  { role: "map_bed_selected", group: "map", relPath: "PrimalEarth/UI/Textures/IconBedSelected.uasset" },
  { role: "map_bed_unselected", group: "map", relPath: "PrimalEarth/UI/Textures/IconBedUnselected.uasset" },
  { role: "map_bed_unavailable", group: "map", relPath: "PrimalEarth/UI/Textures/IconBedUnavailable.uasset" },
  { role: "map_death_corpse", group: "map", relPath: "PrimalEarth/UI/Textures/IconPlayerCorpse.uasset" },
  { role: "map_kill_skull", group: "map", relPath: "PrimalEarth/UI/Textures/T_UI_HUDPointOfInterest_Kill.uasset" },
  { role: "map_spawn_filled", group: "map", relPath: "PrimalEarth/UI/Textures/SpawnMapFilled.uasset" },
  { role: "map_spawn_empty", group: "map", relPath: "PrimalEarth/UI/Textures/SpawnMapEmpty.uasset" },
  { role: "obelisk_ark_data", group: "map", relPath: "PrimalEarth/UI/Textures/HubArkDataIcon.uasset" },
  { role: "obelisk_download_dino", group: "map", relPath: "PrimalEarth/UI/Textures/StatsIcons/Download_Creatures_Icon.uasset" },
  { role: "obelisk_upload_dino", group: "map", relPath: "PrimalEarth/UI/Textures/StatsIcons/Upload_Creatures_Icon.uasset" },
  { role: "hud_tribe", group: "map", relPath: "PrimalEarth/UI/Textures/HubTribeIcon.uasset" },
  { role: "hud_inventory", group: "map", relPath: "PrimalEarth/UI/Textures/HubInventoryIcon.uasset" },
  { role: "hud_tames", group: "map", relPath: "PrimalEarth/UI/Textures/HubTameIcon.uasset" },
  { role: "hud_crosshair", group: "map", relPath: "PrimalEarth/UI/Textures/IconCrosshair.uasset" },
];

export interface UiKitManifestEntry {
  role: string;
  group: UiKitGroup;
  unreal_path: string;
  rel_path: string;
  png_path: string;
  width: number;
  height: number;
  pixel_format: string;
  dominant_rgba: [number, number, number, number];
  dominant_hex: string;
  border_rgba: [number, number, number, number];
  border_hex: string;
}

export interface UiKitManifest {
  version: 1;
  generated_at: string;
  ark_dir: string;
  out_dir: string;
  sheet_png: string | null;
  total: number;
  roles: Record<string, UiKitManifestEntry>;
  missing: string[];
}

export function exportUiKit(opts: {
  outDir: string;
  arkDir?: string;
  contentDir?: string;
  specs?: readonly UiKitRoleSpec[];
}): UiKitManifest {
  const contentDir = opts.contentDir ?? resolveContentDir(opts.arkDir);
  const arkDir = opts.arkDir ?? resolve(contentDir, "..", "..");
  const outDir = resolve(opts.outDir);
  const specs = opts.specs ?? UI_KIT_ROLES;

  mkdirSync(outDir, { recursive: true });
  const roles: Record<string, UiKitManifestEntry> = {};
  const missing: string[] = [];
  const tiles: SheetTileInput[] = [];

  for (const spec of specs) {
    const absPath = join(contentDir, spec.relPath);
    if (!existsSync(absPath)) {
      missing.push(spec.role);
      continue;
    }
    const tex = extractTextureFromUasset(readFileSync(absPath));
    const pngName = `${spec.role}.png`;
    const pngAbs = join(outDir, pngName);
    writeFileSync(pngAbs, encodePngRgba(tex.rgba, tex.width, tex.height));
    const colors = sampleTextureColors(tex.rgba, tex.width, tex.height);

    roles[spec.role] = {
      role: spec.role,
      group: spec.group,
      unreal_path: toUnrealObjectPath(spec.relPath),
      rel_path: spec.relPath,
      png_path: pngName,
      width: tex.width,
      height: tex.height,
      pixel_format: tex.pixelFormat,
      dominant_rgba: colors.dominant_rgba,
      dominant_hex: colors.dominant_hex,
      border_rgba: colors.border_rgba,
      border_hex: colors.border_hex,
    };

    tiles.push({
      label: spec.role,
      sublabel: `${tex.width}x${tex.height} ${tex.pixelFormat.replace(/^PF_/, "")}`,
      texture: tex,
    });
  }

  let sheetPng: string | null = null;
  if (tiles.length > 0) {
    sheetPng = "ui-kit-sheet.png";
    const sheet = renderContactSheet(tiles, {
      tileSize: 80,
      maxCols: 8,
      title: `ARK Native UI Kit (${tiles.length} roles)`,
    });
    writeFileSync(join(outDir, sheetPng), sheet.png);
  }

  const manifest: UiKitManifest = {
    version: 1,
    generated_at: new Date().toISOString(),
    ark_dir: arkDir,
    out_dir: outDir,
    sheet_png: sheetPng,
    total: Object.keys(roles).length,
    roles,
    missing,
  };
  writeFileSync(join(outDir, "manifest.json"), JSON.stringify(manifest, null, 2));
  return manifest;
}

// ============================================================================
// High-Level Export & Contact Sheet Helpers
// ============================================================================

export interface ExportItemResult {
  unreal_path: string;
  rel_path: string;
  png_path: string;
  width: number;
  height: number;
  pixel_format: string;
}

export interface ExportBatchResult {
  exported: ExportItemResult[];
  errors: Array<{ rel_path: string; error: string }>;
  elapsedMs: number;
}

/** Resolves a query, `/Game/...` path, relative path, or absolute `.uasset` path into decoded PNG file(s). */
export function exportAssetsToPng(opts: {
  query: string;
  out: string;
  max?: number;
  indexPath?: string;
  arkDir?: string;
  contentDir?: string;
}): ExportBatchResult {
  const t0 = performance.now();
  const contentDir = opts.contentDir ?? resolveContentDir(opts.arkDir);
  const arkDir = opts.arkDir ?? resolve(contentDir, "..", "..");
  const indexPath = opts.indexPath ?? DEFAULT_INDEX_PATH;
  const outAbs = resolve(opts.out);
  const outIsFile = outAbs.toLowerCase().endsWith(".png");
  const max = opts.max ?? (outIsFile ? 1 : 20);

  const targets: Array<{ absPath: string; relPath: string; unrealPath: string }> = [];

  // 1. Direct absolute path
  if (isAbsolute(opts.query) && existsSync(opts.query)) {
    const normContent = resolve(contentDir).replace(/\\/g, "/");
    const normAbs = resolve(opts.query).replace(/\\/g, "/");
    const rel = normAbs.toLowerCase().startsWith(`${normContent.toLowerCase()}/`)
      ? normAbs.slice(normContent.length + 1)
      : basename(opts.query);
    targets.push({ absPath: opts.query, relPath: rel, unrealPath: toUnrealObjectPath(rel) });
  } else {
    // 2. Direct `/Game/...` or relative path under ShooterGame/Content
    const candidateRel = unrealPathToRelPath(opts.query);
    const candidateAbs = join(contentDir, candidateRel);
    if (existsSync(candidateAbs)) {
      targets.push({
        absPath: candidateAbs,
        relPath: candidateRel,
        unrealPath: toUnrealObjectPath(candidateRel),
      });
    } else {
      // 3. Search index for matching textures
      const index = loadAssetIndex(indexPath);
      const words = opts.query.split(/\s+/).filter(Boolean);
      const texHits = searchAssetIndex(index, words, { limit: max * 2, texturesOnly: true });
      const hits =
        texHits.results.length > 0
          ? texHits.results
          : searchAssetIndex(index, words, { limit: max * 2 }).results;
      for (const rec of hits) {
        if (!rec.rel_path.toLowerCase().endsWith(".uasset")) continue;
        targets.push({
          absPath: join(index.contentDir || contentDir, rec.rel_path),
          relPath: rec.rel_path,
          unrealPath: rec.unreal_path,
        });
      }
    }
  }

  if (targets.length === 0) {
    throw new Error(`no assets matched "${opts.query}"`);
  }

  if (outIsFile) {
    mkdirSync(dirname(outAbs), { recursive: true });
  } else {
    mkdirSync(outAbs, { recursive: true });
  }

  const exported: ExportItemResult[] = [];
  const errors: Array<{ rel_path: string; error: string }> = [];
  const usedNames = new Set<string>();

  for (const t of targets) {
    if (exported.length >= max) break;
    try {
      const tex = extractTextureFromUasset(readFileSync(t.absPath));
      let dstFile: string;
      if (outIsFile) {
        dstFile = outAbs;
      } else {
        const stem = basename(t.relPath, extname(t.relPath));
        let candidate = `${stem}.png`;
        if (usedNames.has(candidate.toLowerCase())) {
          const parent = basename(dirname(t.relPath)).replace(/[^A-Za-z0-9_-]/g, "_");
          candidate = `${parent}_${stem}.png`;
        }
        let n = 2;
        while (usedNames.has(candidate.toLowerCase())) {
          candidate = `${stem}_${n++}.png`;
        }
        usedNames.add(candidate.toLowerCase());
        dstFile = join(outAbs, candidate);
      }
      writeFileSync(dstFile, encodePngRgba(tex.rgba, tex.width, tex.height));
      exported.push({
        unreal_path: t.unrealPath,
        rel_path: t.relPath,
        png_path: dstFile,
        width: tex.width,
        height: tex.height,
        pixel_format: tex.pixelFormat,
      });
    } catch (err) {
      errors.push({ rel_path: t.relPath, error: err instanceof Error ? err.message : String(err) });
    }
  }

  return {
    exported,
    errors,
    elapsedMs: Math.round((performance.now() - t0) * 10) / 10,
  };
}

// ============================================================================
// CLI Entrypoint
// ============================================================================

function takeFlag(args: string[], flag: string): string | undefined {
  const i = args.indexOf(flag);
  if (i < 0) return undefined;
  const val = args[i + 1];
  if (val === undefined || val.startsWith("--")) {
    throw new Error(`flag ${flag} requires a value`);
  }
  args.splice(i, 2);
  return val;
}

function takeBoolFlag(args: string[], flag: string): boolean {
  const i = args.indexOf(flag);
  if (i < 0) return false;
  args.splice(i, 1);
  return true;
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n}B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)}K`;
  return `${(n / (1024 * 1024)).toFixed(1)}M`;
}

function printUsage(): void {
  console.log(`ARK Cooked Asset & UI Texture Catalog + PNG Exporter

Usage:
  bun tools/ark-assets.ts index [--rebuild] [--index <path>]
  bun tools/ark-assets.ts find <words...> [--kind ui|icon|map|font|item|dino|blueprint|other] [--json] [--limit N]
  bun tools/ark-assets.ts export <query-or-path> --out <dir|file.png> [--max N]
  bun tools/ark-assets.ts sheet <words...> --out <sheet.png> [--limit 36] [--tile 96]
  bun tools/ark-assets.ts ui-kit --out <dir>`);
}

async function main(): Promise<void> {
  const raw = process.argv.slice(2);
  const cmd = raw[0];
  if (!cmd || cmd === "-h" || cmd === "--help") {
    printUsage();
    return;
  }
  const args = raw.slice(1);
  const indexPath = takeFlag(args, "--index") ?? DEFAULT_INDEX_PATH;

  if (cmd === "index") {
    const rebuild = takeBoolFlag(args, "--rebuild");
    if (!rebuild && existsSync(indexPath)) {
      const t0 = performance.now();
      const idx = loadAssetIndex(indexPath);
      const ms = (performance.now() - t0).toFixed(1);
      console.log(
        `Index cached at ${indexPath}: ${idx.totalFiles.toLocaleString()} assets (${idx.headerScanned.toLocaleString()} scanned, ${idx.texturesIndexed.toLocaleString()} textures) loaded in ${ms} ms (use --rebuild to rescan).`,
      );
      return;
    }
    const res = await buildAssetIndex({ indexPath });
    console.log(
      `Indexed ${res.index.totalFiles.toLocaleString()} assets (${res.index.headerScanned.toLocaleString()} header-scanned, ${res.index.texturesIndexed.toLocaleString()} textures) in ${res.elapsedMs} ms (walk=${res.walkMs} ms, scan=${res.scanMs} ms) -> ${res.indexPath}`,
    );
    return;
  }

  if (cmd === "find") {
    const kindStr = takeFlag(args, "--kind");
    const limitStr = takeFlag(args, "--limit");
    const asJson = takeBoolFlag(args, "--json");
    const texturesOnly = takeBoolFlag(args, "--textures");

    let kind: AssetCategory | undefined;
    if (kindStr) {
      if (!(ASSET_CATEGORIES as readonly string[]).includes(kindStr)) {
        throw new Error(`invalid --kind "${kindStr}" (expected: ${ASSET_CATEGORIES.join("|")})`);
      }
      kind = kindStr as AssetCategory;
    }
    const limit = limitStr ? Number.parseInt(limitStr, 10) : 30;
    const tLoad0 = performance.now();
    const index = loadAssetIndex(indexPath);
    const loadMs = Math.round((performance.now() - tLoad0) * 10) / 10;
    const res = searchAssetIndex(index, args, { kind, limit, texturesOnly });

    if (asJson) {
      console.log(
        JSON.stringify(
          {
            query: args.join(" "),
            kind: kind ?? null,
            load_ms: loadMs,
            search_ms: res.elapsedMs,
            total_matches: res.totalMatches,
            results: res.results,
          },
          null,
          2,
        ),
      );
      return;
    }

    for (const r of res.results) {
      const dims = r.width && r.height ? `${r.width}x${r.height}` : "-";
      const fmt = r.pixel_format ? r.pixel_format.replace(/^PF_/, "") : "-";
      const cls = r.asset_class ?? r.category;
      console.log(
        `${r.unreal_path}\t[${cls}]\t${dims}\t${fmt}\t${formatBytes(r.size)}\t${r.rel_path}`,
      );
    }
    console.log(
      `-- ${res.results.length} shown of ${res.totalMatches} matches (load ${loadMs} ms, search ${res.elapsedMs} ms)`,
    );
    return;
  }

  if (cmd === "export") {
    const out = takeFlag(args, "--out");
    if (!out) throw new Error("export requires --out <dir|file.png>");
    const maxStr = takeFlag(args, "--max");
    const max = maxStr ? Number.parseInt(maxStr, 10) : undefined;
    const query = args.join(" ").trim();
    if (!query) throw new Error("export requires <query-or-path>");

    const res = exportAssetsToPng({ query, out, max, indexPath });
    for (const item of res.exported) {
      console.log(
        `OK  ${item.width}x${item.height} ${item.pixel_format.padEnd(11)} ${item.unreal_path} -> ${item.png_path}`,
      );
    }
    for (const err of res.errors) {
      console.error(`ERR ${err.rel_path}: ${err.error}`);
    }
    console.log(
      `-- Exported ${res.exported.length} PNG(s) (${res.errors.length} error(s)) in ${res.elapsedMs} ms`,
    );
    if (res.exported.length === 0) process.exit(1);
    return;
  }

  if (cmd === "sheet") {
    const out = takeFlag(args, "--out");
    if (!out) throw new Error("sheet requires --out <sheet.png>");
    const limitStr = takeFlag(args, "--limit");
    const tileStr = takeFlag(args, "--tile");
    const limit = limitStr ? Number.parseInt(limitStr, 10) : 36;
    const tileSize = tileStr ? Number.parseInt(tileStr, 10) : 96;

    const t0 = performance.now();
    const index = loadAssetIndex(indexPath);
    const search = searchAssetIndex(index, args, { limit: limit * 2, texturesOnly: true });
    const tiles: SheetTileInput[] = [];
    for (const rec of search.results) {
      if (tiles.length >= limit) break;
      const abs = join(index.contentDir || resolveContentDir(), rec.rel_path);
      if (!existsSync(abs)) continue;
      try {
        const tex = extractTextureFromUasset(readFileSync(abs));
        const stem = basename(rec.rel_path, extname(rec.rel_path));
        tiles.push({
          label: stem,
          sublabel: `${tex.width}x${tex.height} ${tex.pixelFormat.replace(/^PF_/, "")}`,
          texture: tex,
        });
      } catch {
        // skip non-decodable formats in contact sheets
      }
    }
    if (tiles.length === 0) {
      throw new Error(`no decodable textures matched "${args.join(" ")}"`);
    }
    const sheet = renderContactSheet(tiles, {
      tileSize,
      title: `ARK Sheet: ${args.join(" ") || "*"} (${tiles.length}/${search.totalMatches})`,
    });
    const outAbs = resolve(out);
    mkdirSync(dirname(outAbs), { recursive: true });
    writeFileSync(outAbs, sheet.png);
    const elapsedMs = Math.round((performance.now() - t0) * 10) / 10;
    console.log(
      `Wrote contact sheet ${outAbs} (${sheet.width}x${sheet.height}, ${tiles.length} tiles, ${sheet.cols}x${sheet.rows}) in ${elapsedMs} ms`,
    );
    return;
  }

  if (cmd === "ui-kit") {
    const out = takeFlag(args, "--out");
    if (!out) throw new Error("ui-kit requires --out <dir>");
    const t0 = performance.now();
    const manifest = exportUiKit({ outDir: out });
    const elapsedMs = Math.round((performance.now() - t0) * 10) / 10;
    console.log(
      `Exported ARK UI Kit: ${manifest.total} roles (${manifest.missing.length} missing) + manifest.json${manifest.sheet_png ? ` + ${manifest.sheet_png}` : ""} in ${elapsedMs} ms -> ${manifest.out_dir}`,
    );
    if (manifest.missing.length > 0) {
      console.warn(`Missing roles: ${manifest.missing.join(", ")}`);
    }
    return;
  }

  throw new Error(`unknown subcommand "${cmd}"`);
}

if (import.meta.main) {
  main().catch((err) => {
    console.error(`ark-assets error: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  });
}



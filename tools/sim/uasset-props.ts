// Cooked UE4.5-ARK (ver 404, lic 10) .uasset package & CDO tagged-property parser with SuperStruct inheritance.
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";

export const PACKAGE_FILE_TAG = 0x9e2a83c1;

export interface UassetImport {
  index: number; // negative: -1, -2, ...
  classPackage: string;
  className: string;
  outerIndex: number;
  objectName: string;
}

export interface UassetExport {
  index: number; // positive: 1, 2, ...
  classIndex: number;
  superIndex: number;
  outerIndex: number;
  objectName: string;
  objectFlags: number;
  serialSize: number;
  serialOffset: number;
}

export interface ParsedPackage {
  filePath?: string;
  ue4Version: number;
  licenseeVersion: number;
  totalHeaderSize: number;
  packageFlags: number;
  names: string[];
  imports: UassetImport[];
  exports: UassetExport[];
  buffer: Buffer;
}

export type UPropVal =
  | number
  | boolean
  | string
  | null
  | UPropObjRef
  | UPropStruct
  | UPropVal[];

export interface UPropObjRef {
  $ref: string;
  packagePath?: string;
  objectName: string;
  kind: "import" | "export";
}

export interface UPropStruct {
  $struct: string;
  [field: string]: UPropVal | undefined;
}

export type PropMap = Record<string, UPropVal>;

const RAW_STRUCT_PARSERS: Record<string, (buf: Buffer, off: number, size: number) => UPropStruct | null> = {
  Vector: (b, o, sz) => sz >= 12 ? { $struct: "Vector", X: b.readFloatLE(o), Y: b.readFloatLE(o + 4), Z: b.readFloatLE(o + 8) } : null,
  Vector2D: (b, o, sz) => sz >= 8 ? { $struct: "Vector2D", X: b.readFloatLE(o), Y: b.readFloatLE(o + 4) } : null,
  Vector4: (b, o, sz) => sz >= 16 ? { $struct: "Vector4", X: b.readFloatLE(o), Y: b.readFloatLE(o + 4), Z: b.readFloatLE(o + 8), W: b.readFloatLE(o + 12) } : null,
  Rotator: (b, o, sz) => sz >= 12 ? { $struct: "Rotator", Pitch: b.readFloatLE(o), Yaw: b.readFloatLE(o + 4), Roll: b.readFloatLE(o + 8) } : null,
  Quat: (b, o, sz) => sz >= 16 ? { $struct: "Quat", X: b.readFloatLE(o), Y: b.readFloatLE(o + 4), Z: b.readFloatLE(o + 8), W: b.readFloatLE(o + 12) } : null,
  LinearColor: (b, o, sz) => sz >= 16 ? { $struct: "LinearColor", R: b.readFloatLE(o), G: b.readFloatLE(o + 4), B: b.readFloatLE(o + 8), A: b.readFloatLE(o + 12) } : null,
  Color: (b, o, sz) => sz >= 4 ? { $struct: "Color", B: b[o]!, G: b[o + 1]!, R: b[o + 2]!, A: b[o + 3]! } : null,
  Guid: (b, o, sz) => sz >= 16 ? { $struct: "Guid", Hex: b.subarray(o, o + 16).toString("hex").toUpperCase() } : null,
  IntPoint: (b, o, sz) => sz >= 8 ? { $struct: "IntPoint", X: b.readInt32LE(o), Y: b.readInt32LE(o + 4) } : null,
  IntVector: (b, o, sz) => sz >= 12 ? { $struct: "IntVector", X: b.readInt32LE(o), Y: b.readInt32LE(o + 4), Z: b.readInt32LE(o + 8) } : null,
};

const KNOWN_PROP_TYPES = new Set([
  "FloatProperty",
  "DoubleProperty",
  "IntProperty",
  "UInt32Property",
  "Int16Property",
  "UInt16Property",
  "Int64Property",
  "UInt64Property",
  "ByteProperty",
  "BoolProperty",
  "StrProperty",
  "NameProperty",
  "TextProperty",
  "ObjectProperty",
  "AssetObjectProperty",
  "WeakObjectProperty",
  "LazyObjectProperty",
  "ArrayProperty",
  "StructProperty",
  "DelegateProperty",
  "MulticastDelegateProperty",
  "InterfaceProperty",
]);

class Reader {
  pos: number;
  constructor(readonly buf: Buffer, start = 0, readonly end = buf.length) {
    this.pos = start;
  }
  get remaining(): number {
    return this.end - this.pos;
  }
  u8(): number {
    const v = this.buf.readUInt8(this.pos);
    this.pos += 1;
    return v;
  }
  i16(): number {
    const v = this.buf.readInt16LE(this.pos);
    this.pos += 2;
    return v;
  }
  u16(): number {
    const v = this.buf.readUInt16LE(this.pos);
    this.pos += 2;
    return v;
  }
  i32(): number {
    const v = this.buf.readInt32LE(this.pos);
    this.pos += 4;
    return v;
  }
  u32(): number {
    const v = this.buf.readUInt32LE(this.pos);
    this.pos += 4;
    return v;
  }
  i64(): number {
    const v = Number(this.buf.readBigInt64LE(this.pos));
    this.pos += 8;
    return v;
  }
  f32(): number {
    const v = this.buf.readFloatLE(this.pos);
    this.pos += 4;
    return v;
  }
  f64(): number {
    const v = this.buf.readDoubleLE(this.pos);
    this.pos += 8;
    return v;
  }
  fstring(): string {
    if (this.remaining < 4) return "";
    const n = this.i32();
    if (n === 0) return "";
    if (n > 0) {
      if (n > this.remaining || n > 1_048_576) throw new Error(`invalid FString len ${n} at ${this.pos - 4}`);
      const s = this.buf.subarray(this.pos, this.pos + n - 1).toString("utf8");
      this.pos += n;
      return s;
    }
    const chars = -n;
    const bytes = chars * 2;
    if (bytes > this.remaining || chars > 1_048_576) throw new Error(`invalid UTF16 FString len ${n} at ${this.pos - 4}`);
    const s = this.buf.subarray(this.pos, this.pos + (chars - 1) * 2).toString("utf16le");
    this.pos += bytes;
    return s;
  }
  fname(names: readonly string[]): string | null {
    if (this.remaining < 8) return null;
    const idx = this.i32();
    const num = this.i32();
    if (idx < 0 || idx >= names.length) return null;
    const base = names[idx]!;
    return num > 0 ? `${base}_${num - 1}` : base;
  }
}

/** Parses a cooked UE4.5-ARK `.uasset` package header, NameTable, ImportTable, and ExportTable. */
export function parsePackage(buf: Buffer, filePath?: string): ParsedPackage {
  const r = new Reader(buf);
  const tag = r.u32();
  if (tag !== PACKAGE_FILE_TAG) {
    throw new Error(`invalid uasset magic 0x${tag.toString(16)}${filePath ? ` (${filePath})` : ""}`);
  }
  const legacyVersion = r.i32();
  r.i32(); // legacyUe3Version
  const ue4Version = r.i32();
  const licenseeVersion = r.i32();
  const customCount = r.i32();
  if (customCount < 0 || customCount > 2048) throw new Error(`invalid customCount ${customCount}`);
  for (let i = 0; i < customCount; i++) {
    r.pos += 20; // guid, version
    if (legacyVersion === -3) r.fstring(); // that format also names each entry (the server's cooked maps)
  }
  const totalHeaderSize = r.i32();
  r.fstring(); // folderName
  const packageFlags = r.u32();
  const nameCount = r.i32();
  const nameOffset = r.i32();
  const exportCount = r.i32();
  const exportOffset = r.i32();
  const importCount = r.i32();
  const importOffset = r.i32();
  const dependsOffset = r.i32();

  const nr = new Reader(buf, nameOffset);
  const names: string[] = [];
  for (let i = 0; i < nameCount; i++) names.push(nr.fstring());

  const ir = new Reader(buf, importOffset);
  const imports: UassetImport[] = [];
  for (let i = 0; i < importCount; i++) {
    const cp = ir.i32(); ir.i32();
    const cn = ir.i32(); ir.i32();
    const outerIndex = ir.i32();
    const on = ir.i32(); ir.i32();
    imports.push({
      index: -(i + 1),
      classPackage: names[cp] ?? "",
      className: names[cn] ?? "",
      outerIndex,
      objectName: names[on] ?? "",
    });
  }

  const span = dependsOffset - exportOffset;
  const stride = exportCount > 0 && span > 0 && span % exportCount === 0 ? span / exportCount : 68;
  const exports: UassetExport[] = [];
  for (let i = 0; i < exportCount; i++) {
    const ep = exportOffset + i * stride;
    const classIndex = buf.readInt32LE(ep);
    const superIndex = buf.readInt32LE(ep + 4);
    const outerIndex = buf.readInt32LE(ep + 8);
    const objNameIdx = buf.readInt32LE(ep + 12);
    const objNameNum = buf.readInt32LE(ep + 16);
    const objectFlags = buf.readUInt32LE(ep + 20);
    // UE4.5 ver >= 405 (stride 76) widened SerialSize and SerialOffset from i32 to i64; ver 404 (stride 68) uses i32.
    const wideSerial = stride >= 76 || ue4Version >= 405;
    const serialSize = wideSerial ? Number(buf.readBigInt64LE(ep + 24)) : buf.readInt32LE(ep + 24);
    const serialOffset = wideSerial ? Number(buf.readBigInt64LE(ep + 32)) : buf.readInt32LE(ep + 28);
    const baseName = names[objNameIdx] ?? "";
    const objectName = objNameNum > 0 ? `${baseName}_${objNameNum - 1}` : baseName;
    exports.push({
      index: i + 1,
      classIndex,
      superIndex,
      outerIndex,
      objectName,
      objectFlags,
      serialSize,
      serialOffset,
    });
  }

  return { filePath, ue4Version, licenseeVersion, totalHeaderSize, packageFlags, names, imports, exports, buffer: buf };
}

/** Resolves a UE4 package object index (<0 import, >0 export, 0 null) into a structured reference. */
export function resolveIndex(pkg: ParsedPackage, idx: number): UPropObjRef | null {
  if (idx === 0) return null;
  if (idx < 0) {
    const im = pkg.imports[-idx - 1];
    if (!im) return null;
    // Walk outer chain to find the root Package import.
    let cur: UassetImport | undefined = im;
    let packagePath: string | undefined;
    for (let d = 0; d < 16 && cur; d++) {
      if (cur.outerIndex === 0) {
        if (cur.className === "Package" || cur.objectName.startsWith("/")) {
          packagePath = cur.objectName;
        }
        break;
      }
      cur = cur.outerIndex < 0 ? pkg.imports[-cur.outerIndex - 1] : undefined;
    }
    const full = packagePath && packagePath !== im.objectName ? `${packagePath}.${im.objectName}` : im.objectName;
    return { $ref: full, packagePath, objectName: im.objectName, kind: "import" };
  }
  const ex = pkg.exports[idx - 1];
  if (!ex) return null;
  return { $ref: `export:${ex.index}:${ex.objectName}`, objectName: ex.objectName, kind: "export" };
}

function peekIsTaggedPropStream(pkg: ParsedPackage, buf: Buffer, pos: number, end: number): boolean {
  if (pos + 8 > end) return false;
  const nIdx = buf.readInt32LE(pos);
  const nNum = buf.readInt32LE(pos + 4);
  if (nIdx < 0 || nIdx >= pkg.names.length || nNum < 0 || nNum > 1_000_000) return false;
  if (pkg.names[nIdx] === "None") return true;
  if (pos + 24 > end) return false;
  const tIdx = buf.readInt32LE(pos + 8);
  const tNum = buf.readInt32LE(pos + 12);
  if (tIdx < 0 || tIdx >= pkg.names.length || tNum !== 0) return false;
  return KNOWN_PROP_TYPES.has(pkg.names[tIdx]!);
}

function readFText(r: Reader): string {
  // UE4.5 FText: flags (u32), historyType (i8); historyType 0 = Base (namespace, key, sourceString).
  if (r.remaining < 5) return "";
  r.u32();
  const historyType = r.buf.readInt8(r.pos);
  r.pos += 1;
  if (historyType === 0) {
    r.fstring(); // namespace
    r.fstring(); // key
    return r.fstring(); // sourceString
  }
  if (historyType === -1) {
    // None / empty FText in UE4.5 (optional source string if remaining > 4)
    return r.remaining >= 4 ? r.fstring() : "";
  }
  return "";
}

function parseValue(
  pkg: ParsedPackage,
  r: Reader,
  propType: string,
  size: number,
  extraName: string | null,
): UPropVal {
  const start = r.pos;
  const end = Math.min(r.end, start + size);
  const sub = new Reader(r.buf, start, end);
  let val: UPropVal;

  switch (propType) {
    case "FloatProperty":
      val = size >= 4 ? sub.f32() : 0;
      break;
    case "DoubleProperty":
      val = size >= 8 ? sub.f64() : 0;
      break;
    case "IntProperty":
      val = size >= 4 ? sub.i32() : 0;
      break;
    case "UInt32Property":
      val = size >= 4 ? sub.u32() : 0;
      break;
    case "Int16Property":
      val = size >= 2 ? sub.i16() : 0;
      break;
    case "UInt16Property":
      val = size >= 2 ? sub.u16() : 0;
      break;
    case "Int64Property":
    case "UInt64Property":
      val = size >= 8 ? sub.i64() : 0;
      break;
    case "ByteProperty":
      if (extraName && extraName !== "None" && size >= 8) {
        val = sub.fname(pkg.names) ?? "";
      } else {
        val = size >= 1 ? sub.u8() : 0;
      }
      break;
    case "StrProperty":
      val = size >= 4 ? sub.fstring() : "";
      break;
    case "NameProperty":
      val = size >= 8 ? (sub.fname(pkg.names) ?? "None") : "None";
      break;
    case "TextProperty":
      val = readFText(sub);
      break;
    case "ObjectProperty":
    case "WeakObjectProperty":
    case "LazyObjectProperty":
      val = size >= 4 ? resolveIndex(pkg, sub.i32()) : null;
      break;
    case "AssetObjectProperty":
      val = size >= 4 ? sub.fstring() : "";
      break;
    case "StructProperty": {
      const sName = extraName ?? "Struct";
      const rawParser = RAW_STRUCT_PARSERS[sName];
      if (rawParser) {
        const parsed = rawParser(r.buf, start, size);
        val = parsed ?? { $struct: sName };
      } else if (peekIsTaggedPropStream(pkg, r.buf, start, end)) {
        const fields = parseTaggedProperties(pkg, sub);
        val = { $struct: sName, ...fields };
      } else {
        val = { $struct: sName, $rawBytes: size };
      }
      break;
    }
    case "ArrayProperty": {
      const inner = extraName ?? "";
      if (sub.remaining < 4) {
        val = [];
        break;
      }
      const count = sub.i32();
      if (count <= 0 || count > 100_000) {
        val = [];
        break;
      }
      const arr: UPropVal[] = [];
      if (inner === "StructProperty") {
        // Tagged struct arrays serialize count consecutive None-terminated property streams.
        if (peekIsTaggedPropStream(pkg, r.buf, sub.pos, sub.end)) {
          for (let i = 0; i < count && sub.pos < sub.end; i++) {
            const fields = parseTaggedProperties(pkg, sub);
            arr.push({ $struct: "Struct", ...fields });
          }
        } else if (sub.remaining % count === 0) {
          const elemSz = sub.remaining / count;
          for (let i = 0; i < count; i++) {
            if (elemSz === 12) {
              arr.push({ $struct: "Vector", X: sub.f32(), Y: sub.f32(), Z: sub.f32() });
            } else if (elemSz === 16) {
              arr.push({ $struct: "LinearColor", R: sub.f32(), G: sub.f32(), B: sub.f32(), A: sub.f32() });
            } else {
              arr.push({ $struct: "RawStruct", $rawBytes: elemSz });
              sub.pos += elemSz;
            }
          }
        }
      } else {
        for (let i = 0; i < count && sub.pos < sub.end; i++) {
          switch (inner) {
            case "FloatProperty":
              arr.push(sub.f32());
              break;
            case "DoubleProperty":
              arr.push(sub.f64());
              break;
            case "IntProperty":
              arr.push(sub.i32());
              break;
            case "UInt32Property":
              arr.push(sub.u32());
              break;
            case "ByteProperty":
              arr.push(sub.u8());
              break;
            case "BoolProperty":
              arr.push(sub.u8() !== 0);
              break;
            case "StrProperty":
              arr.push(sub.fstring());
              break;
            case "NameProperty":
              arr.push(sub.fname(pkg.names) ?? "None");
              break;
            case "ObjectProperty":
            case "WeakObjectProperty":
              arr.push(resolveIndex(pkg, sub.i32()));
              break;
            case "TextProperty":
              arr.push(readFText(sub));
              break;
            default:
              i = count;
              break;
          }
        }
      }
      val = arr;
      break;
    }
    default:
      val = null;
      break;
  }

  r.pos = end;
  return val;
}

const SPARSE_ARRAYS = new WeakSet<UPropVal[]>();

/** Parses one `None`-terminated UE4.5 tagged property stream. Fixed-size array slots store into `name[idx]` AND array entries. */
export function parseTaggedProperties(pkg: ParsedPackage, r: Reader): PropMap {
  const out: PropMap = {};
  const indexed: Record<string, Record<number, UPropVal>> = {};

  for (let guard = 0; guard < 4096 && r.remaining >= 8; guard++) {
    const propName = r.fname(pkg.names);
    if (!propName || propName === "None") break;
    const propType = r.fname(pkg.names);
    if (!propType || !KNOWN_PROP_TYPES.has(propType)) break;
    if (r.remaining < 8) break;
    const size = r.i32();
    const arrayIndex = r.i32();
    if (size < 0 || size > r.remaining + 16) break;

    let extraName: string | null = null;
    let val: UPropVal;
    if (propType === "BoolProperty") {
      if (r.remaining < 1) break;
      val = r.u8() !== 0;
    } else {
      if (propType === "StructProperty" || propType === "ByteProperty" || propType === "ArrayProperty") {
        extraName = r.fname(pkg.names);
      }
      if (size > r.remaining) break;
      val = parseValue(pkg, r, propType, size, extraName);
    }

    if (arrayIndex > 0 || indexed[propName]) {
      const slots = (indexed[propName] ??= {});
      if (out[propName] !== undefined && slots[0] === undefined) {
        slots[0] = out[propName]!;
      }
      slots[arrayIndex] = val;
    } else {
      out[propName] = val;
    }
  }

  for (const [k, slots] of Object.entries(indexed)) {
    const maxIdx = Math.max(...Object.keys(slots).map(Number));
    const arr: UPropVal[] = new Array(maxIdx + 1).fill(null);
    for (const [idxStr, v] of Object.entries(slots)) {
      arr[Number(idxStr)] = v;
    }
    SPARSE_ARRAYS.add(arr);
    out[k] = arr;
  }
  return out;
}

/** Parses an export's leading tagged property list (works for CDOs and component subobjects). */
export function parseExportProperties(pkg: ParsedPackage, exp: UassetExport): PropMap {
  if (exp.serialOffset < 0 || exp.serialSize <= 0 || exp.serialOffset + exp.serialSize > pkg.buffer.length) {
    return {};
  }
  const r = new Reader(pkg.buffer, exp.serialOffset, exp.serialOffset + exp.serialSize);
  return parseTaggedProperties(pkg, r);
}

/** Finds the primary ClassDefaultObject export (`Default__*`) and its BlueprintGeneratedClass export. */
/**
 * Reads a cooked Texture2D export the way the game does (`UTexture::SerializeCookedPlatformData`,
 * `SerializePlatformData`, `FTexture2DMipMap::Serialize`) and throws where the game would misread it.
 * The game trusts every count here: a shifted field became 943,873,862 mips, 90 GB and a fatal error.
 */
export function checkCookedTexture(pkg: ParsedPackage, exp: UassetExport): void {
  const end = exp.serialOffset + exp.serialSize;
  const formats = new Map(pkg.names.flatMap((n, i) => (n.startsWith("PF_") ? [[i, n] as const] : [])));
  let why = "";
  for (let at = exp.serialOffset; at + 8 <= end; at++) {
    const format = formats.get(pkg.buffer.readInt32LE(at));
    if (!format || pkg.buffer.readInt32LE(at + 4) !== 0) continue;
    try {
      const r = new Reader(pkg.buffer, at + 8, end);
      const skip = pkg.ue4Version < 405 ? r.i32() : r.i64();
      const [width, height, slices] = [r.i32(), r.i32(), r.i32()];
      const named = r.fstring();
      if (named !== format) throw new Error(`platform data names pixel format ${JSON.stringify(named)}, expected ${format}`);
      r.i32(); // first mip
      const mips = r.i32();
      if (width <= 0 || height <= 0 || slices <= 0 || mips <= 0 || mips > 16) throw new Error(`${width}x${height}x${slices} with ${mips} mips`);
      for (let m = 0; m < mips; m++) {
        r.i32(); // cooked
        const flags = r.u32();
        const count = r.i32();
        r.i32(); // size on disk
        r.i64(); // offset in file
        // Only a payload at the end of the file (1) or an unused one (0x20) is not right here.
        if ((flags & 0x21) === 0) r.pos += count;
        if (count < 0 || r.pos + 8 > end) throw new Error(`mip ${m} of ${count} bytes runs past the export`);
        const [w, h] = [r.i32(), r.i32()];
        if (w < 1 || h < 1 || w > Math.max(4, width >> m) || h > Math.max(4, height >> m)) throw new Error(`mip ${m} is ${w}x${h} in a ${width}x${height} texture`);
      }
      if (r.pos !== skip) throw new Error(`platform data ends at ${r.pos}, its skip offset says ${skip}`);
      if (r.fname(pkg.names) !== "None") throw new Error("platform data has no end marker");
      return;
    } catch (e) {
      why ||= (e as Error).message;
    }
  }
  throw new Error(why || "no platform data");
}

export function findCdoAndClass(pkg: ParsedPackage): { cdo?: UassetExport; bpClass?: UassetExport } {
  const cdo = pkg.exports.find((e) => e.objectName.startsWith("Default__"));
  if (!cdo) return {};
  const bpClass = cdo.classIndex > 0 ? pkg.exports[cdo.classIndex - 1] : undefined;
  return { cdo, bpClass };
}

/** Converts a UE4 `/Game/...` package path to a filesystem `.uasset` path under `contentDir`. */
export function unrealToAssetFile(contentDir: string, unrealPath: string): string | null {
  let rel = unrealPath.trim().replace(/\\/g, "/");
  if (rel.startsWith("/Script/")) return null;
  if (rel.startsWith("/Game/")) rel = rel.slice("/Game/".length);
  else if (rel.startsWith("Game/")) rel = rel.slice("Game/".length);
  rel = rel.replace(/^\/+/, "");
  const lastSlash = rel.lastIndexOf("/");
  const dot = rel.indexOf(".", lastSlash + 1);
  if (dot >= 0 && !rel.toLowerCase().endsWith(".uasset")) rel = rel.slice(0, dot);
  if (!rel.toLowerCase().endsWith(".uasset")) rel = `${rel}.uasset`;
  return path.join(contentDir, rel);
}

export interface ResolvedCdo {
  chain: string[];
  pkgChain: ParsedPackage[];
  properties: PropMap;
  subobjects: Record<string, PropMap>;
  pkg: ParsedPackage;
}

export function mergeProps(base: PropMap, child: PropMap): PropMap {
  const out: PropMap = { ...base };
  for (const [k, v] of Object.entries(child)) {
    const prev = out[k];
    const prevSparse = Array.isArray(prev) && SPARSE_ARRAYS.has(prev);
    const childSparse = Array.isArray(v) && (SPARSE_ARRAYS.has(v) || v.some((x) => x === null));
    if (prevSparse && !Array.isArray(v)) {
      // Child only overrode fixed-size array slot 0 (serialized with arrayIndex=0 as a scalar).
      const merged = prev.slice();
      merged[0] = v;
      SPARSE_ARRAYS.add(merged);
      out[k] = merged;
    } else if (childSparse && prev !== undefined && !Array.isArray(prev)) {
      // Parent only overrode slot 0 (scalar); child set higher slots.
      const merged = v.slice();
      if (merged[0] === null || merged[0] === undefined) merged[0] = prev;
      SPARSE_ARRAYS.add(merged);
      out[k] = merged;
    } else if (Array.isArray(prev) && Array.isArray(v) && (prevSparse || childSparse)) {
      // Sparse fixed-size array override (e.g. MaxStatusValues[0..1] on child): overlay non-null slots.
      const len = Math.max(prev.length, v.length);
      const merged: UPropVal[] = new Array(len);
      for (let i = 0; i < len; i++) {
        merged[i] = i < v.length && v[i] !== null && v[i] !== undefined ? v[i]! : (i < prev.length ? prev[i]! : null);
      }
      SPARSE_ARRAYS.add(merged);
      out[k] = merged;
    } else {
      out[k] = v;
    }
  }
  return out;
}

/**
 * Loads a cooked Blueprint `.uasset` and walks its `SuperStruct` parent chain across `contentDir`,
 * merging CDO properties and named component subobjects (parent-first, child overrides parent).
 */
export function resolveCdoChain(
  assetFileOrUnreal: string,
  contentDir?: string,
  cache: Map<string, ParsedPackage> = new Map(),
  depth = 0,
): ResolvedCdo {
  if (depth > 24) throw new Error(`SuperStruct chain exceeded depth 24 at ${assetFileOrUnreal}`);
  const filePath = existsSync(assetFileOrUnreal)
    ? assetFileOrUnreal
    : contentDir
      ? unrealToAssetFile(contentDir, assetFileOrUnreal)
      : null;
  if (!filePath || !existsSync(filePath)) {
    throw new Error(`uasset not found: ${assetFileOrUnreal}`);
  }
  let pkg = cache.get(filePath);
  if (!pkg) {
    pkg = parsePackage(readFileSync(filePath), filePath);
    cache.set(filePath, pkg);
  }
  const { cdo, bpClass } = findCdoAndClass(pkg);
  let properties: PropMap = {};
  const subobjects: Record<string, PropMap> = {};
  const chain: string[] = [];
  const pkgChain: ParsedPackage[] = [];

  // Walk parent Blueprint chain if SuperStruct points to a /Game/... package.
  if (bpClass && bpClass.superIndex < 0 && contentDir) {
    const sup = resolveIndex(pkg, bpClass.superIndex);
    if (sup?.packagePath && sup.packagePath.startsWith("/Game/")) {
      const parentFile = unrealToAssetFile(contentDir, sup.packagePath);
      if (parentFile && existsSync(parentFile) && path.resolve(parentFile) !== path.resolve(filePath)) {
        const parent = resolveCdoChain(parentFile, contentDir, cache, depth + 1);
        chain.push(...parent.chain);
        pkgChain.push(...parent.pkgChain);
        properties = parent.properties;
        for (const [sn, sp] of Object.entries(parent.subobjects)) {
          subobjects[sn] = { ...sp };
        }
      }
    }
  }

  chain.push(bpClass?.objectName ?? path.basename(filePath, ".uasset"));
  pkgChain.push(pkg);
  if (cdo) {
    properties = mergeProps(properties, parseExportProperties(pkg, cdo));
    // Also parse direct subobjects owned by the CDO (e.g., DinoCharacterStatusComponent, InventoryComponent).
    for (const exp of pkg.exports) {
      if (exp.outerIndex === cdo.index) {
        const parsed = parseExportProperties(pkg, exp);
        if (Object.keys(parsed).length > 0) {
          subobjects[exp.objectName] = mergeProps(subobjects[exp.objectName] ?? {}, parsed);
        }
      }
    }
  }

  return { chain, pkgChain, properties, subobjects, pkg };
}

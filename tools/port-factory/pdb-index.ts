// Fast binary reader for pdbscan's cached Win64 binary index (`ARKWIN04` `.winidx`),
// SDK class layout index (`ARKSDK01` `.sdkidx`), and Linux symxfer map (`ShooterGameServer.map`).
// Automatically discovers `target/pdbscan-index/` or invokes `pdbscan.exe server index` if absent.
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";

const ROOT = resolve(import.meta.dir, "../..");

export const RW_READ = 1;
export const RW_WRITE = 2;
export const RW_ADDR = 4;

export interface WinFunc {
  id: number;
  rva: number;
  size: number;
  mangled: string;
  pretty: string;
  calleesStart: number;
  calleesLen: number;
  callersStart: number;
  callersLen: number;
  stringsStart: number;
  stringsLen: number;
  constsStart: number;
  constsLen: number;
}

export interface WinFieldBucket {
  disp: number;
  start: number;
  count: number;
}

export interface WinVtable {
  rva: number;
  slotsStart: number;
  slotsLen: number;
  name: string;
  className: string;
}

export interface WinIndexData {
  imageBase: bigint;
  funcs: WinFunc[];
  callees: Uint32Array;
  callers: Uint32Array;
  funcStrings: Uint32Array;
  fieldBuckets: WinFieldBucket[];
  fieldRefs: Uint32Array;
  vtables: WinVtable[];
  vtableSlots: Uint32Array;
  /** Per-function bitmask of field RW flags observed across all field displacement accesses. */
  funcFieldRw: Uint8Array;
  /** Per-function list of field displacements accessed (lazy/optional map). */
  path: string;
}

export interface SdkBase {
  offset: number;
  className: string;
}

export interface SdkField {
  owner: string;
  name: string;
  offset: number;
  size: number;
  tyName: string;
  bitfield?: [number, number];
}

export interface SdkClassRaw {
  name: string;
  size: number;
  basesStart: number;
  basesLen: number;
  fieldsStart: number;
  fieldsLen: number;
  virtualsStart: number;
  virtualsLen: number;
}

export interface SdkIndexData {
  strings: string[];
  classes: SdkClassRaw[];
  byName: Map<string, number>;
  bases: { offset: number; classNameIdx: number }[];
  fields: { offset: number; size: number; nameIdx: number; tyIdx: number; bitPos: number; bitLen: number }[];
  path: string;
}

export interface ResolvedStructLayout {
  name: string;
  size: number;
  bases: SdkBase[];
  fields: SdkField[];
}

export interface LinuxSymEntry {
  addr: number;
  size: number;
  name: string;
}

class BinCursor {
  private readonly view: DataView;
  private readonly bytes: Uint8Array;
  private readonly dec = new TextDecoder("utf-8");
  pos = 0;

  constructor(buf: Uint8Array) {
    this.bytes = buf;
    this.view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  }

  private ensure(n: number): void {
    if (this.pos + n > this.bytes.byteLength) {
      throw new Error(`truncated binary index at offset ${this.pos} (need ${n}, len ${this.bytes.byteLength})`);
    }
  }

  take(n: number): Uint8Array {
    this.ensure(n);
    const slice = this.bytes.subarray(this.pos, this.pos + n);
    this.pos += n;
    return slice;
  }

  u8(): number {
    this.ensure(1);
    return this.bytes[this.pos++]!;
  }

  u32(): number {
    this.ensure(4);
    const v = this.view.getUint32(this.pos, true);
    this.pos += 4;
    return v;
  }

  u64(): bigint {
    this.ensure(8);
    const v = this.view.getBigUint64(this.pos, true);
    this.pos += 8;
    return v;
  }

  u32Array(count: number): Uint32Array {
    const byteLen = count * 4;
    this.ensure(byteLen);
    const out = new Uint32Array(count);
    for (let i = 0; i < count; i++) {
      out[i] = this.view.getUint32(this.pos + i * 4, true);
    }
    this.pos += byteLen;
    return out;
  }

  str(): string {
    const len = this.u32();
    this.ensure(len);
    const s = this.dec.decode(this.bytes.subarray(this.pos, this.pos + len));
    this.pos += len;
    return s;
  }

  skipStr(): void {
    const len = this.u32();
    this.ensure(len);
    this.pos += len;
  }
}

/** Parse a `ARKWIN04` `.winidx` buffer into functions, call graph, field accesses, and vtables. */
export function parseWinIndex(buf: Uint8Array, sourcePath = "<memory>"): WinIndexData {
  const c = new BinCursor(buf);
  const magic = new TextDecoder().decode(c.take(8));
  if (magic !== "ARKWIN04") throw new Error(`bad winidx magic ${JSON.stringify(magic)} in ${sourcePath}`);
  const ver = c.u32();
  if (ver !== 4) throw new Error(`unsupported winidx version ${ver} in ${sourcePath}`);
  c.take(16); // exe_hash
  c.take(16); // pdb_fp
  const imageBase = c.u64();
  c.u64(); // funcs_end_off
  c.u64(); // vtables_off

  const nfuncs = c.u32();
  const funcs: WinFunc[] = new Array(nfuncs);
  for (let i = 0; i < nfuncs; i++) {
    const rva = c.u32();
    const size = c.u32();
    const calleesStart = c.u32();
    const calleesLen = c.u32();
    const callersStart = c.u32();
    const callersLen = c.u32();
    const stringsStart = c.u32();
    const stringsLen = c.u32();
    const constsStart = c.u32();
    const constsLen = c.u32();
    const mangled = c.str();
    const pretty = c.str();
    funcs[i] = {
      id: i,
      rva,
      size,
      mangled,
      pretty,
      calleesStart,
      calleesLen,
      callersStart,
      callersLen,
      stringsStart,
      stringsLen,
      constsStart,
      constsLen,
    };
  }

  const ncallees = c.u32();
  const callees = c.u32Array(ncallees);
  const ncallers = c.u32();
  const callers = c.u32Array(ncallers);
  const nfuncStrings = c.u32();
  const funcStrings = c.u32Array(nfuncStrings);

  // Skip literals (rva u32, is_wide u8, xrefs_start u32, xrefs_len u32, text str)
  const nliterals = c.u32();
  for (let i = 0; i < nliterals; i++) {
    c.pos += 13;
    c.skipStr();
  }
  // Skip lit_xrefs (fid u32, rva u32)
  const nlitXrefs = c.u32();
  c.pos += nlitXrefs * 8;
  // Skip consts (kind u8, bits u64)
  const nconsts = c.u32();
  c.pos += nconsts * 9;

  // Field buckets & refs
  const nFieldBuckets = c.u32();
  const fieldBuckets: WinFieldBucket[] = new Array(nFieldBuckets);
  for (let i = 0; i < nFieldBuckets; i++) {
    fieldBuckets[i] = { disp: c.u32(), start: c.u32(), count: c.u32() };
  }
  const nFieldRefs = c.u32();
  const fieldRefs = c.u32Array(nFieldRefs);

  // Compute per-function RW bitmask from field_refs
  const funcFieldRw = new Uint8Array(nfuncs);
  for (let i = 0; i < fieldRefs.length; i++) {
    const packed = fieldRefs[i]!;
    const fid = packed >>> 3;
    const rw = packed & 7;
    if (fid < nfuncs) funcFieldRw[fid] = (funcFieldRw[fid] ?? 0) | rw;
  }

  // Vtables
  const nvtables = c.u32();
  const vtables: WinVtable[] = new Array(nvtables);
  for (let i = 0; i < nvtables; i++) {
    const rva = c.u32();
    const slotsStart = c.u32();
    const slotsLen = c.u32();
    const name = c.str();
    const className = c.str();
    vtables[i] = { rva, slotsStart, slotsLen, name, className };
  }
  const nVtableSlots = c.u32();
  const vtableSlots = c.u32Array(nVtableSlots);

  return {
    imageBase,
    funcs,
    callees,
    callers,
    funcStrings,
    fieldBuckets,
    fieldRefs,
    vtables,
    vtableSlots,
    funcFieldRw,
    path: sourcePath,
  };
}

/** Parse an `ARKSDK01` `.sdkidx` buffer into class layouts, inheritance, and fields. */
export function parseSdkIndex(buf: Uint8Array, sourcePath = "<memory>"): SdkIndexData {
  const c = new BinCursor(buf);
  const magic = new TextDecoder().decode(c.take(8));
  if (magic !== "ARKSDK01") throw new Error(`bad sdkidx magic ${JSON.stringify(magic)} in ${sourcePath}`);
  const ver = c.u32();
  if (ver !== 1) throw new Error(`unsupported sdkidx version ${ver} in ${sourcePath}`);
  c.take(16); // pdb_fp

  const nstr = c.u32();
  const strings: string[] = new Array(nstr);
  for (let i = 0; i < nstr; i++) strings[i] = c.str();

  const ncls = c.u32();
  const classes: SdkClassRaw[] = new Array(ncls);
  const byName = new Map<string, number>();
  for (let i = 0; i < ncls; i++) {
    const nameIdx = c.u32();
    const size = Number(c.u64());
    const basesStart = c.u32();
    const basesLen = c.u32();
    const fieldsStart = c.u32();
    const fieldsLen = c.u32();
    const virtualsStart = c.u32();
    const virtualsLen = c.u32();
    const name = strings[nameIdx] ?? "";
    classes[i] = { name, size, basesStart, basesLen, fieldsStart, fieldsLen, virtualsStart, virtualsLen };
    byName.set(name, i);
  }

  const nbases = c.u32();
  const bases = new Array<{ offset: number; classNameIdx: number }>(nbases);
  for (let i = 0; i < nbases; i++) {
    bases[i] = { offset: c.u32(), classNameIdx: c.u32() };
  }

  const nfld = c.u32();
  const fields = new Array<{ offset: number; size: number; nameIdx: number; tyIdx: number; bitPos: number; bitLen: number }>(nfld);
  for (let i = 0; i < nfld; i++) {
    fields[i] = {
      offset: Number(c.u64()),
      size: Number(c.u64()),
      nameIdx: c.u32(),
      tyIdx: c.u32(),
      bitPos: c.u8(),
      bitLen: c.u8(),
    };
  }

  return { strings, classes, byName, bases, fields, path: sourcePath };
}

/** Resolve a class layout (including inherited fields at adjusted offsets) from `SdkIndexData`. */
export function resolveSdkClass(
  sdk: SdkIndexData,
  className: string,
  maxFields = 128,
): ResolvedStructLayout | undefined {
  const cid = sdk.byName.get(className);
  if (cid === undefined) return undefined;
  const root = sdk.classes[cid]!;
  const directBases: SdkBase[] = [];
  for (let i = 0; i < root.basesLen; i++) {
    const b = sdk.bases[root.basesStart + i]!;
    directBases.push({ offset: b.offset, className: sdk.strings[b.classNameIdx] ?? "" });
  }

  const resolvedFields: SdkField[] = [];
  const visited = new Set<string>();
  const walk = (name: string, baseOffset: number) => {
    if (visited.has(`${name}@${baseOffset}`)) return;
    visited.add(`${name}@${baseOffset}`);
    const idx = sdk.byName.get(name);
    if (idx === undefined) return;
    const cls = sdk.classes[idx]!;
    for (let i = 0; i < cls.basesLen; i++) {
      const b = sdk.bases[cls.basesStart + i]!;
      walk(sdk.strings[b.classNameIdx] ?? "", baseOffset + b.offset);
    }
    for (let i = 0; i < cls.fieldsLen; i++) {
      const f = sdk.fields[cls.fieldsStart + i]!;
      resolvedFields.push({
        owner: cls.name,
        name: sdk.strings[f.nameIdx] ?? "",
        offset: baseOffset + f.offset,
        size: f.size,
        tyName: sdk.strings[f.tyIdx] ?? "",
        ...(f.bitLen > 0 ? { bitfield: [f.bitPos, f.bitLen] as [number, number] } : {}),
      });
    }
  };
  walk(root.name, 0);
  resolvedFields.sort((a, b) => a.offset - b.offset || a.name.localeCompare(b.name));
  // Keep own-class fields prioritized if exceeding maxFields
  let outFields = resolvedFields;
  if (resolvedFields.length > maxFields) {
    const own = resolvedFields.filter((f) => f.owner === root.name);
    const inherited = resolvedFields.filter((f) => f.owner !== root.name).slice(0, Math.max(0, maxFields - own.length));
    outFields = [...inherited, ...own].sort((a, b) => a.offset - b.offset).slice(0, maxFields);
  }
  return { name: root.name, size: root.size, bases: directBases, fields: outFields };
}

/** Parse `ShooterGameServer.map` (`hex_addr hex_size symbol_name`) into name -> entry map. */
export function parseLinuxMap(text: string): Map<string, LinuxSymEntry> {
  const byName = new Map<string, LinuxSymEntry>();
  for (const line of text.split(/\r?\n/)) {
    const m = /^([0-9a-fA-F]+) ([0-9a-fA-F]+) (.+)$/.exec(line.trim());
    if (!m) continue;
    const addr = parseInt(m[1]!, 16);
    const size = parseInt(m[2]!, 16);
    const name = m[3]!.trim();
    if (!byName.has(name)) byName.set(name, { addr, size, name });
  }
  return byName;
}

/** Candidate directories where `pdbscan` caches `.winidx`, `.sdkidx`, and `ShooterGameServer.map`. */
export function indexDirCandidates(root = ROOT): string[] {
  const dirs = [
    resolve(root, "target/pdbscan-index"),
    resolve(root, "../target/pdbscan-index"),
    resolve(root, "../../target/pdbscan-index"),
  ];
  const envDir = process.env.OPENARK_PDBSCAN_INDEX;
  if (envDir) dirs.unshift(resolve(envDir));
  return [...new Set(dirs)];
}

function newestMatch(dirs: string[], prefix: string, suffix: string): string | undefined {
  let best: { path: string; mtime: number } | undefined;
  for (const d of dirs) {
    if (!existsSync(d)) continue;
    for (const name of readdirSync(d)) {
      if (!name.startsWith(prefix) || !name.endsWith(suffix)) continue;
      const full = join(d, name);
      const mtime = statSync(full).mtimeMs;
      if (!best || mtime > best.mtime) best = { path: full, mtime };
    }
  }
  return best?.path;
}

/** Ensure `ShooterGameServer` `.winidx` and `.sdkidx` exist (calling `pdbscan server index` if missing). */
export function locateServerIndexFiles(root = ROOT): {
  winidx: string;
  sdkidx: string;
  linuxMap?: string;
} {
  const dirs = indexDirCandidates(root);
  let winidx = newestMatch(dirs, "ShooterGameServer-", ".winidx");
  let sdkidx = newestMatch(dirs, "ShooterGameServer-", ".sdkidx");
  if (!winidx || !sdkidx) {
    const r = spawnSync(process.execPath, [resolve(root, "tools/openark.ts"), "pdb", "server", "index"], {
      cwd: root,
      encoding: "utf8",
    });
    if (r.status !== 0) {
      throw new Error(`failed to build ShooterGameServer pdbscan index:\n${r.stderr || r.stdout}`);
    }
    winidx = newestMatch(dirs, "ShooterGameServer-", ".winidx");
    sdkidx = newestMatch(dirs, "ShooterGameServer-", ".sdkidx");
  }
  if (!winidx || !sdkidx) {
    throw new Error(`ShooterGameServer .winidx/.sdkidx not found in ${dirs.join(", ")}`);
  }
  const linuxMap = dirs.map((d) => join(d, "ShooterGameServer.map")).find((p) => existsSync(p));
  return { winidx, sdkidx, linuxMap };
}

export function loadServerIndices(root = ROOT): {
  win: WinIndexData;
  sdk: SdkIndexData;
  linuxMap: Map<string, LinuxSymEntry>;
  paths: { winidx: string; sdkidx: string; linuxMap?: string };
} {
  const paths = locateServerIndexFiles(root);
  const win = parseWinIndex(readFileSync(paths.winidx), paths.winidx);
  const sdk = parseSdkIndex(readFileSync(paths.sdkidx), paths.sdkidx);
  const linuxMap = paths.linuxMap ? parseLinuxMap(readFileSync(paths.linuxMap, "utf8")) : new Map<string, LinuxSymEntry>();
  return { win, sdk, linuxMap, paths };
}

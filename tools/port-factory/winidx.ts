// Binary readers for pdbscan's cached `.winidx` (ARKWIN04), `.sdkidx` (ARKSDK01),
// `ShooterGameServer.map`, and optional `openark-engine/map/server/index` TSVs.
//
// Reads the exact binary formats written by `games/evolved/arkpdb/src/{win_index,sdk}.rs`.
// If an index is missing on disk, `ensureServerIndices` runs `openark pdb server index` once.
import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { mainCheckout } from "../../ark-render/tools/lib/env.ts";

const REPO = fileURLToPath(new URL("../../", import.meta.url));
const UTF8 = new TextDecoder("utf-8");

export interface WinFunc {
  id: number;
  rva: number;
  size: number;
  calleesStart: number;
  calleesLen: number;
  callersStart: number;
  callersLen: number;
  stringsStart: number;
  stringsLen: number;
  constsStart: number;
  constsLen: number;
  mangled: string;
  pretty: string;
}

export interface WinIndexData {
  path: string;
  imageBase: bigint;
  funcs: WinFunc[];
  callees: Uint32Array;
  callers: Uint32Array;
  vtableFuncIds: Set<number>;
  vtables?: { rva: number; name: string; className: string; slots: Uint32Array }[];
  /** Displacement offsets touched by each function id (lazy-built if requested). */
  fieldDispsByFunc?: Map<number, number[]>;
}

export interface SdkFieldInfo {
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
  bases: { offset: number; className: string }[];
  fields: { offset: number; size: number; name: string; tyName: string; bitPos: number; bitLen: number }[];
}

export interface SdkIndexData {
  path: string;
  byName: Map<string, SdkClassRaw>;
}

export interface LinuxMapEntry {
  addr: number;
  size: number;
  name: string;
}

export interface LinuxMapIndex {
  path: string;
  entries: LinuxMapEntry[];
  byCleanName: Map<string, LinuxMapEntry>;
  byAddr: Map<number, LinuxMapEntry>;
}

export interface LinuxLayoutClass {
  name: string;
  size: number;
  bases: string[];
  fields: { name: string; offset: number }[];
}

class BinCursor {
  readonly view: DataView;
  readonly bytes: Uint8Array;
  pos = 0;

  constructor(buf: Uint8Array) {
    this.bytes = buf;
    this.view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  }

  take(n: number): Uint8Array {
    if (this.pos + n > this.bytes.length) throw new Error(`truncated binary index at byte ${this.pos} (need ${n})`);
    const slice = this.bytes.subarray(this.pos, this.pos + n);
    this.pos += n;
    return slice;
  }

  u8(): number {
    const v = this.bytes[this.pos];
    if (v === undefined) throw new Error(`truncated u8 at ${this.pos}`);
    this.pos += 1;
    return v;
  }

  u32(): number {
    if (this.pos + 4 > this.bytes.length) throw new Error(`truncated u32 at ${this.pos}`);
    const v = this.view.getUint32(this.pos, true);
    this.pos += 4;
    return v;
  }

  u64(): bigint {
    if (this.pos + 8 > this.bytes.length) throw new Error(`truncated u64 at ${this.pos}`);
    const v = this.view.getBigUint64(this.pos, true);
    this.pos += 8;
    return v;
  }

  str(): string {
    const len = this.u32();
    return UTF8.decode(this.take(len));
  }

  u32Array(count: number): Uint32Array {
    const raw = this.take(count * 4);
    const out = new Uint32Array(count);
    const dv = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
    for (let i = 0; i < count; i++) out[i] = dv.getUint32(i * 4, true);
    return out;
  }
}

/** Locate the newest file matching `prefix` and `suffix` across worktree and main checkout index dirs. */
export function findIndexFile(prefix: string, suffix: string, repo = REPO): string | undefined {
  const dirs = [path.join(repo, "target", "pdbscan-index"), path.join(mainCheckout(repo), "target", "pdbscan-index")];
  const seen = new Set<string>();
  const candidates: { full: string; mtime: number }[] = [];
  for (const dir of dirs) {
    const norm = path.resolve(dir);
    if (seen.has(norm) || !existsSync(norm)) continue;
    seen.add(norm);
    for (const name of readdirSync(norm)) {
      if (name.startsWith(prefix) && name.endsWith(suffix)) {
        const full = path.join(norm, name);
        candidates.push({ full, mtime: statSync(full).mtimeMs });
      }
    }
  }
  candidates.sort((a, b) => b.mtime - a.mtime);
  return candidates[0]?.full;
}

/** Ensure ShooterGameServer `.winidx` and `.sdkidx` exist by calling `openark pdb server index` if needed. */
export function ensureServerIndices(repo = REPO): { winidx: string; sdkidx: string; linuxMap?: string } {
  let winidx = findIndexFile("ShooterGameServer-", ".winidx", repo);
  let sdkidx = findIndexFile("ShooterGameServer-", ".sdkidx", repo);
  if (!winidx || !sdkidx) {
    const r = spawnSync(process.execPath, [path.join(repo, "tools", "openark.ts"), "pdb", "server", "index"], {
      cwd: repo,
      encoding: "utf8",
    });
    if (r.status !== 0) {
      throw new Error(`openark pdb server index failed (exit ${r.status}): ${r.stderr || r.stdout}`);
    }
    winidx = findIndexFile("ShooterGameServer-", ".winidx", repo);
    sdkidx = findIndexFile("ShooterGameServer-", ".sdkidx", repo);
  }
  if (!winidx) throw new Error("ShooterGameServer-*.winidx not found after pdbscan index");
  if (!sdkidx) throw new Error("ShooterGameServer-*.sdkidx not found after pdbscan index");
  const linuxMap = findIndexFile("ShooterGameServer", ".map", repo);
  return { winidx, sdkidx, ...(linuxMap ? { linuxMap } : {}) };
}

/** Parse an `ARKWIN04` `.winidx` file in ~150 ms. */
export function loadWinIndex(filePath: string, opts: { loadFieldRefs?: boolean; loadVtables?: boolean } = {}): WinIndexData {
  const buf = readFileSync(filePath);
  const c = new BinCursor(buf);
  const magic = UTF8.decode(c.take(8));
  if (magic !== "ARKWIN04") throw new Error(`unexpected winidx magic "${magic}" in ${filePath}`);
  const ver = c.u32();
  if (ver !== 4) throw new Error(`unsupported winidx version ${ver} in ${filePath}`);
  c.take(16); // exe_hash
  c.take(16); // pdb_fp
  const imageBase = c.u64();
  const _funcsEndOff = Number(c.u64());
  const vtablesOff = Number(c.u64());

  const nFuncs = c.u32();
  const funcs: WinFunc[] = new Array(nFuncs);
  for (let i = 0; i < nFuncs; i++) {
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
      calleesStart,
      calleesLen,
      callersStart,
      callersLen,
      stringsStart,
      stringsLen,
      constsStart,
      constsLen,
      mangled,
      pretty,
    };
  }

  const nCallees = c.u32();
  const callees = c.u32Array(nCallees);
  const nCallers = c.u32();
  const callers = c.u32Array(nCallers);

  let fieldDispsByFunc: Map<number, number[]> | undefined;
  if (opts.loadFieldRefs) {
    const nFuncStrings = c.u32();
    c.take(nFuncStrings * 4);
    const nLiterals = c.u32();
    for (let i = 0; i < nLiterals; i++) {
      c.take(13); // rva(4) + is_wide(1) + xrefs_start(4) + xrefs_len(4)
      const slen = c.u32();
      c.take(slen);
    }
    const nLitXrefs = c.u32();
    c.take(nLitXrefs * 8);
    const nConsts = c.u32();
    c.take(nConsts * 9); // kind(1) + bits(8)
    const nBuckets = c.u32();
    const buckets: { disp: number; start: number; count: number }[] = new Array(nBuckets);
    for (let i = 0; i < nBuckets; i++) {
      buckets[i] = { disp: c.u32(), start: c.u32(), count: c.u32() };
    }
    const nRefs = c.u32();
    const refs = c.u32Array(nRefs);
    fieldDispsByFunc = new Map<number, number[]>();
    for (const b of buckets) {
      const end = b.start + b.count;
      for (let j = b.start; j < end; j++) {
        const fid = refs[j]! >>> 3;
        let arr = fieldDispsByFunc.get(fid);
        if (!arr) {
          arr = [];
          fieldDispsByFunc.set(fid, arr);
        }
        arr.push(b.disp);
      }
    }
  }

  // Jump straight to vtables section to collect every virtual-dispatch function ID.
  c.pos = vtablesOff;
  const nVt = c.u32();
  const tables=[];
  for (let i = 0; i < nVt; i++) {
    const rva=c.u32(),start=c.u32(),length=c.u32(),name=c.str(),className=c.str();
    if (opts.loadVtables) tables.push({rva,start,length,name,className});
  }
  const nSlots = c.u32();
  const slots = c.u32Array(nSlots);
  const vtableFuncIds = new Set<number>();
  for (let i = 0; i < slots.length; i++) vtableFuncIds.add(slots[i]!);

  const vtables=opts.loadVtables?tables.map(({rva,start,length,name,className})=>{
    if (start+length>slots.length) throw Error("Windows vtable slot range out of bounds");
    return {rva,name,className,slots:slots.subarray(start,start+length)};
  }):undefined;
  return { path: filePath, imageBase, funcs, callees, callers, vtableFuncIds, vtables,
    ...(fieldDispsByFunc ? { fieldDispsByFunc } : {}) };
}

/** Parse an `ARKSDK01` `.sdkidx` file for exact struct layouts and sizes. */
export function loadSdkIndex(filePath: string): SdkIndexData {
  const buf = readFileSync(filePath);
  const c = new BinCursor(buf);
  const magic = UTF8.decode(c.take(8));
  if (magic !== "ARKSDK01") throw new Error(`unexpected sdkidx magic "${magic}" in ${filePath}`);
  const ver = c.u32();
  if (ver !== 1) throw new Error(`unsupported sdkidx version ${ver} in ${filePath}`);
  c.take(16); // pdb_fp

  const nStr = c.u32();
  const strings: string[] = new Array(nStr);
  for (let i = 0; i < nStr; i++) strings[i] = c.str();

  const nCls = c.u32();
  const rawClasses: {
    name: number;
    size: number;
    basesStart: number;
    basesLen: number;
    fieldsStart: number;
    fieldsLen: number;
  }[] = new Array(nCls);
  for (let i = 0; i < nCls; i++) {
    const name = c.u32();
    const size = Number(c.u64());
    const basesStart = c.u32();
    const basesLen = c.u32();
    const fieldsStart = c.u32();
    const fieldsLen = c.u32();
    c.u32(); // virtuals_start
    c.u32(); // virtuals_len
    rawClasses[i] = { name, size, basesStart, basesLen, fieldsStart, fieldsLen };
  }

  const nBases = c.u32();
  const rawBases: { offset: number; className: number }[] = new Array(nBases);
  for (let i = 0; i < nBases; i++) rawBases[i] = { offset: c.u32(), className: c.u32() };

  const nFields = c.u32();
  const rawFields: { offset: number; size: number; name: number; tyName: number; bitPos: number; bitLen: number }[] = new Array(nFields);
  for (let i = 0; i < nFields; i++) {
    rawFields[i] = {
      offset: Number(c.u64()),
      size: Number(c.u64()),
      name: c.u32(),
      tyName: c.u32(),
      bitPos: c.u8(),
      bitLen: c.u8(),
    };
  }

  const byName = new Map<string, SdkClassRaw>();
  for (const rc of rawClasses) {
    const name = strings[rc.name] ?? "";
    if (!name) continue;
    const bases = [];
    for (let i = rc.basesStart; i < rc.basesStart + rc.basesLen; i++) {
      const b = rawBases[i]!;
      bases.push({ offset: b.offset, className: strings[b.className] ?? "" });
    }
    const fields = [];
    for (let i = rc.fieldsStart; i < rc.fieldsStart + rc.fieldsLen; i++) {
      const f = rawFields[i]!;
      fields.push({
        offset: f.offset,
        size: f.size,
        name: strings[f.name] ?? "",
        tyName: strings[f.tyName] ?? "",
        bitPos: f.bitPos,
        bitLen: f.bitLen,
      });
    }
    byName.set(name, { name, size: rc.size, bases, fields });
  }

  return { path: filePath, byName };
}

/** Resolve all inherited + direct fields of a class from `SdkIndexData`. */
export function resolveSdkClassFields(sdk: SdkIndexData, className: string, maxFields = 128): { size: number; bases: string[]; fields: SdkFieldInfo[] } | undefined {
  const root = sdk.byName.get(className);
  if (!root) return undefined;
  const visited = new Set<string>();
  const fields: SdkFieldInfo[] = [];
  const baseNames: string[] = [];

  const walk = (name: string, baseOff: number) => {
    const key = `${name}@${baseOff}`;
    if (visited.has(key)) return;
    visited.add(key);
    const cls = sdk.byName.get(name);
    if (!cls) return;
    for (const b of cls.bases) {
      if (name === className && b.className) baseNames.push(b.className);
      if (b.className) walk(b.className, baseOff + b.offset);
    }
    for (const f of cls.fields) {
      fields.push({
        owner: cls.name,
        name: f.name,
        offset: baseOff + f.offset,
        size: f.size,
        tyName: f.tyName,
        ...(f.bitLen > 0 ? { bitfield: [f.bitPos, f.bitLen] as [number, number] } : {}),
      });
    }
  };

  walk(className, 0);
  fields.sort((a, b) => a.offset - b.offset || a.name.localeCompare(b.name));
  return { size: root.size, bases: baseNames, fields: fields.slice(0, maxFields) };
}

/** Normalize a C++ function name down to `Class::Method` or `FreeFunc` for Win<->Linux matching. */
export function cleanSymbolName(raw: string): string {
  let s = raw.trim();
  // Strip MSVC access/linkage qualifiers like `public: virtual `
  s = s.replace(/^(?:(?:public|protected|private):\s*)+/, "");
  s = s.replace(/^(?:(?:virtual|static|extern\s+"C"|inline|__cdecl|__stdcall|__fastcall|__thiscall|__vectorcall)\s+)+/g, "");
  // Strip trailing cv/override qualifiers first so trailing `(...)` is exposed
  s = s.replace(/\s+(?:const|volatile|override|final|noexcept)\b.*$/, "").trim();
  // Strip trailing parameter list (keeping operator())
  if (s.endsWith(")") && !s.endsWith("operator()")) {
    let depth = 0;
    for (let i = s.length - 1; i >= 0; i--) {
      if (s[i] === ")") depth++;
      else if (s[i] === "(") {
        depth--;
        if (depth === 0) {
          s = s.slice(0, i).trimEnd();
          break;
        }
      }
    }
  }
  // If return type precedes `Class::Method`, extract the last whitespace-delimited token containing `::`
  // (being careful with `operator ...` and templates `<...>`).
  if (!s.includes("operator ")) {
    let depth = 0;
    let lastSpace = -1;
    for (let i = 0; i < s.length; i++) {
      const ch = s[i];
      if (ch === "<") depth++;
      else if (ch === ">") depth = Math.max(0, depth - 1);
      else if (ch === " " && depth === 0) lastSpace = i;
    }
    if (lastSpace >= 0) {
      const tail = s.slice(lastSpace + 1).replace(/^[&*]+/, "");
      if (tail.includes("::") || /^[A-Za-z_~]/.test(tail)) s = tail;
    }
  }
  return s.trim();
}

/** Extract the owning C++ class name from a clean/demangled symbol, or null for free functions. */
export function extractClassName(demangled: string): string | null {
  const clean = cleanSymbolName(demangled);
  // Find the last top-level `::` outside template angle brackets
  let depth = 0;
  let lastSep = -1;
  for (let i = 0; i < clean.length - 1; i++) {
    const ch = clean[i];
    if (ch === "<") depth++;
    else if (ch === ">") depth = Math.max(0, depth - 1);
    else if (depth === 0 && ch === ":" && clean[i + 1] === ":") {
      lastSep = i;
      i++;
    }
  }
  if (lastSep <= 0) return null;
  const cls = clean.slice(0, lastSep).trim();
  // Strip template args from class name for grouping (e.g. TArray<int> -> TArray)
  const lt = cls.indexOf("<");
  return (lt > 0 ? cls.slice(0, lt) : cls) || null;
}

/** Parse `ShooterGameServer.map` (`<hex_addr> <hex_size> <symbol>`). */
export function loadLinuxMap(filePath: string): LinuxMapIndex {
  const text = readFileSync(filePath, "utf8");
  const entries: LinuxMapEntry[] = [];
  const byCleanName = new Map<string, LinuxMapEntry>();
  const byAddr = new Map<number, LinuxMapEntry>();
  for (const line of text.split(/\r?\n/)) {
    const sp1 = line.indexOf(" ");
    if (sp1 < 0) continue;
    const sp2 = line.indexOf(" ", sp1 + 1);
    if (sp2 < 0) continue;
    const addr = parseInt(line.slice(0, sp1), 16);
    const size = parseInt(line.slice(sp1 + 1, sp2), 16);
    const rawName = line.slice(sp2 + 1).trim();
    if (!Number.isFinite(addr) || !Number.isFinite(size) || !rawName) continue;
    const name = cleanSymbolName(rawName);
    const entry: LinuxMapEntry = { addr, size, name };
    entries.push(entry);
    if (!byAddr.has(addr)) byAddr.set(addr, entry);
    if (!byCleanName.has(name)) byCleanName.set(name, entry);
  }
  return { path: filePath, entries, byCleanName, byAddr };
}

/** Optional Linux class sizes + field offsets from `openark-engine/map/server/index/types.tsv` (LS / LF rows). */
export function loadLinuxTypesTsv(filePath: string): Map<string, LinuxLayoutClass> {
  const out = new Map<string, LinuxLayoutClass>();
  if (!existsSync(filePath)) return out;
  const text = readFileSync(filePath, "utf8");
  for (const line of text.split(/\r?\n/)) {
    if (!line) continue;
    const c = line.split("\t");
    const tag = c[0];
    if (tag === "S" && c[1]) {
      const bases = c[3] && c[3] !== "-" ? c[3].split(",").map((b) => b.split("@")[0]!).filter(Boolean) : [];
      const cur = out.get(c[1]) ?? { name: c[1], size: 0, bases: [], fields: [] };
      cur.bases = bases;
      out.set(c[1], cur);
    } else if (tag === "LS" && c[1] && c[2]) {
      const cur = out.get(c[1]) ?? { name: c[1], size: 0, bases: [], fields: [] };
      cur.size = Number(c[2]);
      out.set(c[1], cur);
    } else if (tag === "LF" && c[1] && c[2] && c[3]) {
      const cur = out.get(c[1]) ?? { name: c[1], size: 0, bases: [], fields: [] };
      cur.fields.push({ name: c[2], offset: Number(c[3]) });
      out.set(c[1], cur);
    }
  }
  for (const cls of out.values()) cls.fields.sort((a, b) => a.offset - b.offset);
  return out;
}

/** Resolve default `openark-engine/map/server/index/types.tsv` if present beside this repo. */
export function defaultLinuxTypesTsv(): string | undefined {
  const home = process.env.USERPROFILE ?? process.env.HOME ?? "";
  const candidates = [
    process.env.OPENARK_ENGINE_DIR ? path.join(process.env.OPENARK_ENGINE_DIR, "map", "server", "index", "types.tsv") : "",
    home ? path.join(home, "Projects", "openark-engine", "map", "server", "index", "types.tsv") : "",
  ].filter(Boolean);
  return candidates.find((p) => existsSync(p));
}

#!/usr/bin/env bun
// Unified Windows Client + Windows Server + Linux Server ARK SDK & Binary Index CLI (`build`, `field`, `class`, `fn`, `dump-linux`).
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { resolvePdbscanPath } from "./lib/env.ts";
import { ARK_BIN, shQuote, sshRun, TARGET_DIR } from "./lib/ssh.ts";

export const REPO_ROOT = resolve(import.meta.dir, "..");
export const DEFAULT_SDK_DIR = join(TARGET_DIR, "ark-sdk");
export const VPS_SDK_DIR = "/srv/ark/sdk";
export const VPS_PDBSCAN = "/srv/ark/bin/pdbscan";

export const LAYER_FILES = {
  winClient: "win-client-sdk.json",
  winServer: "win-server-sdk.json",
  linuxBin: "linux-bin-index.json",
  linuxReflect: "linux-reflect-sdk.json",
} as const;

// ============================================================================
// Layer Schemas
// ============================================================================

export interface WinSdkField {
  name: string;
  owner: string;
  offset: number;
  offset_hex?: string;
  size: number;
  type: string;
  bit_pos?: number;
  bit_len?: number;
  bit_mask?: string;
}

export interface WinSdkVirtual {
  slot: number;
  owner: string;
  name: string;
  signature: string;
}

export interface WinSdkClass {
  name: string;
  size: number;
  size_hex?: string;
  inheritance: string[];
  bases: Array<{ offset: number; name: string }>;
  fields: WinSdkField[];
  virtuals: WinSdkVirtual[];
}

export interface WinSdkFile {
  pdb: string;
  class_count: number;
  classes: WinSdkClass[];
}

export interface LinuxReflectProperty {
  name: string;
  prop_class: string;
  offset: number;
  elem_size: number;
  array_dim: number;
  bool_byte_offset?: number;
  bool_byte_mask?: number;
  bool_field_mask?: number;
  inner_type?: string;
}

export interface LinuxReflectFunction {
  name: string;
  func_ptr: number;
  func_hex?: string;
  flags: number;
  num_parms: number;
  parms_size: number;
}

export interface LinuxReflectClass {
  name: string;
  cpp_name: string;
  kind: "class" | "struct" | string;
  super_name: string | null;
  size: number;
  properties: LinuxReflectProperty[];
  functions: LinuxReflectFunction[];
}

export interface LinuxReflectEnum {
  name: string;
  values: Array<[string, number]>;
}

export interface LinuxReflectSdkFile {
  version: number;
  generated_at?: number;
  dump_ms?: number;
  stats?: {
    classes: number;
    structs: number;
    properties: number;
    functions: number;
    enums: number;
  };
  classes: LinuxReflectClass[];
  enums?: LinuxReflectEnum[];
}

export interface LinuxBinFunc {
  name: string;
  addr: number;
  addr_hex?: string;
  size: number;
  prologue_hex: string;
  win_rva?: number;
  win_rva_hex?: string;
  win_sig?: string;
  strings?: string[];
}

export interface LinuxBinIndexFile {
  version: number;
  elf_hash?: string;
  map_entries?: number;
  indexed?: number;
  with_win_rva?: number;
  build_ms?: number;
  functions: LinuxBinFunc[];
}

export interface UnifiedSdkLayers {
  winClient: WinSdkFile | null;
  winServer: WinSdkFile | null;
  linuxReflect: LinuxReflectSdkFile | null;
  linuxBin: LinuxBinIndexFile | null;
}

// ============================================================================
// Unified Query Result Types
// ============================================================================

export interface UnifiedFieldRow {
  className: string;
  owner: string;
  fieldName: string;
  winClientOffset: number | null;
  winServerOffset: number | null;
  linuxOffset: number | null;
  /** `linuxOffset - winServerOffset` (falls back to `winClientOffset` when server layer is absent). */
  delta: number | null;
  typeName: string;
  size: number | null;
  bitInfo?: string;
  innerType?: string;
}

export interface UnifiedClassView {
  className: string;
  rawLinuxName: string | null;
  winClientSize: number | null;
  winServerSize: number | null;
  linuxSize: number | null;
  sizeDelta: number | null;
  inheritance: string[];
  fields: UnifiedFieldRow[];
  virtuals: WinSdkVirtual[];
  linuxFunctions: LinuxReflectFunction[];
  layersPresent: {
    winClient: boolean;
    winServer: boolean;
    linuxReflect: boolean;
  };
}

export interface UnifiedFuncHit {
  name: string;
  addr: number;
  size: number;
  prologueHex: string;
  winRva: number | null;
  winSig: string | null;
  strings: string[];
}

// ============================================================================
// Pure Name Normalization & Formatting Helpers
// ============================================================================

/** Strips a single UE C++ prefix (`A`/`U`/`F`/`I`/`S`) when followed by an uppercase letter. */
export function stripUePrefix(name: string): string {
  if (name.length >= 2 && /^[AUFIS][A-Z]/.test(name) && !name.endsWith("_C")) {
    return name.slice(1);
  }
  return name;
}

/** Canonical lowercase lookup key bridging `APrimalWorldSettings` <-> `PrimalWorldSettings`. */
export function canonicalClassKey(name: string): string {
  return stripUePrefix(name.trim()).toLowerCase();
}

export function formatHexOffset(off: number): string {
  return `+0x${off.toString(16).padStart(4, "0")}`;
}

export function formatHexDelta(delta: number): string {
  if (delta === 0) return "0";
  const sign = delta > 0 ? "+" : "-";
  return `${sign}0x${Math.abs(delta).toString(16)}`;
}

function readJsonIfExists<T>(path: string): T | null {
  if (!existsSync(path)) return null;
  try {
    return JSON.parse(readFileSync(path, "utf8")) as T;
  } catch {
    return null;
  }
}

export function writeFileAtomic(dst: string, body: string | Buffer): void {
  mkdirSync(dirname(dst), { recursive: true });
  const tmp = `${dst}.${process.pid}.tmp`;
  writeFileSync(tmp, body);
  renameSync(tmp, dst);
}

/** Loads all available cached JSON layers from `sdkDir`, tolerating any missing layer cleanly. */
export function loadSdkLayers(sdkDir = DEFAULT_SDK_DIR): UnifiedSdkLayers {
  return {
    winClient: readJsonIfExists<WinSdkFile>(join(sdkDir, LAYER_FILES.winClient)),
    winServer: readJsonIfExists<WinSdkFile>(join(sdkDir, LAYER_FILES.winServer)),
    linuxReflect: readJsonIfExists<LinuxReflectSdkFile>(join(sdkDir, LAYER_FILES.linuxReflect)),
    linuxBin: readJsonIfExists<LinuxBinIndexFile>(join(sdkDir, LAYER_FILES.linuxBin)),
  };
}

// ============================================================================
// Linux Reflection Inheritance Resolution
// ============================================================================

interface ResolvedLinuxProp extends LinuxReflectProperty {
  ownerCpp: string;
}

function buildLinuxClassMaps(reflect: LinuxReflectSdkFile | null) {
  const byExact = new Map<string, LinuxReflectClass>();
  const byRaw = new Map<string, LinuxReflectClass>();
  const byCanon = new Map<string, LinuxReflectClass>();
  if (!reflect) return { byExact, byRaw, byCanon };
  for (const c of reflect.classes) {
    byExact.set(c.cpp_name.toLowerCase(), c);
    byRaw.set(c.name.toLowerCase(), c);
    const ck = canonicalClassKey(c.cpp_name || c.name);
    if (!byCanon.has(ck) || c.properties.length > (byCanon.get(ck)?.properties.length ?? 0)) {
      byCanon.set(ck, c);
    }
  }
  return { byExact, byRaw, byCanon };
}

function resolveLinuxInheritance(
  cls: LinuxReflectClass,
  byRaw: Map<string, LinuxReflectClass>,
): LinuxReflectClass[] {
  const chain: LinuxReflectClass[] = [];
  const seen = new Set<string>();
  let cur: LinuxReflectClass | undefined = cls;
  while (cur && chain.length < 64) {
    const key = cur.name.toLowerCase();
    if (seen.has(key)) break;
    seen.add(key);
    chain.push(cur);
    cur = cur.super_name ? byRaw.get(cur.super_name.toLowerCase()) : undefined;
  }
  return chain;
}

function resolveLinuxProperties(
  cls: LinuxReflectClass,
  byRaw: Map<string, LinuxReflectClass>,
  directOnly: boolean,
): ResolvedLinuxProp[] {
  if (directOnly) {
    return cls.properties.map((p) => ({ ...p, ownerCpp: cls.cpp_name || cls.name }));
  }
  const chain = resolveLinuxInheritance(cls, byRaw).reverse(); // base -> derived
  const out: ResolvedLinuxProp[] = [];
  for (const node of chain) {
    const ownerCpp = node.cpp_name || node.name;
    for (const p of node.properties) {
      out.push({ ...p, ownerCpp });
    }
  }
  out.sort((a, b) => a.offset - b.offset || a.name.localeCompare(b.name));
  return out;
}

function formatBoolOrBitInfo(
  winField: WinSdkField | undefined,
  linuxProp: LinuxReflectProperty | undefined,
): string | undefined {
  if (linuxProp?.bool_field_mask !== undefined) {
    const bo = linuxProp.bool_byte_offset ? `+${linuxProp.bool_byte_offset}B ` : "";
    return `bit ${bo}mask=0x${linuxProp.bool_field_mask.toString(16)}`;
  }
  if (winField?.bit_len && winField.bit_len > 0) {
    const mask = winField.bit_mask ?? `0x${(((1 << winField.bit_len) - 1) << (winField.bit_pos ?? 0)).toString(16)}`;
    return `bit ${winField.bit_pos ?? 0} mask=${mask}`;
  }
  return undefined;
}

function describeTypeAndSize(
  winField: WinSdkField | undefined,
  linuxProp: LinuxReflectProperty | undefined,
): { typeName: string; size: number | null; innerType?: string } {
  if (linuxProp) {
    const dim = linuxProp.array_dim > 1 ? `[${linuxProp.array_dim}]` : "";
    const typeName = linuxProp.inner_type
      ? `${linuxProp.prop_class}<${linuxProp.inner_type}>${dim}`
      : `${linuxProp.prop_class}${dim}`;
    const size = linuxProp.elem_size > 0 ? linuxProp.elem_size * Math.max(1, linuxProp.array_dim) : (winField?.size ?? null);
    return { typeName, size, innerType: linuxProp.inner_type };
  }
  if (winField) {
    return { typeName: winField.type, size: winField.size };
  }
  return { typeName: "unknown", size: null };
}

function computeDelta(winServerOffset: number | null, winClientOffset: number | null, linuxOffset: number | null): number | null {
  const winRef = winServerOffset ?? winClientOffset;
  if (winRef === null || linuxOffset === null) return null;
  return linuxOffset - winRef;
}

// ============================================================================
// Side-by-Side Field Search (`field <pattern>`)
// ============================================================================

export interface FieldSearchOptions {
  classFilter?: string;
  diffOnly?: boolean;
  limit?: number;
}

export function searchUnifiedFields(
  layers: UnifiedSdkLayers,
  pattern: string,
  opts: FieldSearchOptions = {},
): UnifiedFieldRow[] {
  let effClass = opts.classFilter;
  let effField = pattern;
  if (!effClass && pattern.includes("::")) {
    const idx = pattern.lastIndexOf("::");
    const c = pattern.slice(0, idx).trim();
    const f = pattern.slice(idx + 2).trim();
    if (c && f) {
      effClass = c;
      effField = f;
    }
  }
  const fieldLower = effField.toLowerCase();
  const classLower = effClass ? effClass.toLowerCase() : null;
  const classCanon = effClass ? canonicalClassKey(effClass) : null;

  const matchesClass = (name: string): boolean => {
    if (!classLower || !classCanon) return true;
    const nl = name.toLowerCase();
    return nl.includes(classLower) || canonicalClassKey(name).includes(classCanon);
  };

  const matchRank = (fname: string): number => {
    const fl = fname.toLowerCase();
    if (fl === fieldLower) return 3;
    if (fl.startsWith(fieldLower)) return 2;
    if (fl.includes(fieldLower)) return 1;
    return 0;
  };

  // Key: `${canonOwner}|${fieldLower}` so owner-declared fields deduplicate cleanly across subclasses.
  interface Acc {
    rank: number;
    className: string;
    owner: string;
    fieldName: string;
    winClient?: WinSdkField;
    winServer?: WinSdkField;
    linux?: ResolvedLinuxProp;
  }
  const byKey = new Map<string, Acc>();

  const upsertWin = (sdk: WinSdkFile | null, side: "winClient" | "winServer") => {
    if (!sdk) return;
    for (const c of sdk.classes) {
      const classOk = matchesClass(c.name);
      for (const f of c.fields) {
        const ownerName = f.owner || c.name;
        if (!classOk && !matchesClass(ownerName)) continue;
        // When no class filter is given, attribute inherited fields to their declaring owner once.
        const attrClass = effClass ? (classOk ? c.name : ownerName) : ownerName;
        if (!matchesClass(attrClass)) continue;
        const rank = matchRank(f.name);
        if (rank === 0) continue;
        const key = `${canonicalClassKey(attrClass)}|${f.name.toLowerCase()}`;
        let acc = byKey.get(key);
        if (!acc) {
          acc = { rank, className: attrClass, owner: ownerName, fieldName: f.name };
          byKey.set(key, acc);
        } else {
          if (rank > acc.rank) acc.rank = rank;
          // Prefer C++ prefixed display name (e.g. `APrimalWorldSettings` over `PrimalWorldSettings`).
          if (attrClass.length > acc.className.length) acc.className = attrClass;
        }
        if (side === "winClient") acc.winClient = f;
        else acc.winServer = f;
      }
    }
  };

  upsertWin(layers.winClient, "winClient");
  upsertWin(layers.winServer, "winServer");

  if (layers.linuxReflect) {
    const { byRaw } = buildLinuxClassMaps(layers.linuxReflect);
    for (const c of layers.linuxReflect.classes) {
      const displayClass = c.cpp_name || c.name;
      if (effClass) {
        if (!matchesClass(displayClass) && !matchesClass(c.name)) continue;
        // With an explicit class filter, search full inherited properties on the matching class.
        const resolved = resolveLinuxProperties(c, byRaw, false);
        for (const p of resolved) {
          const rank = matchRank(p.name);
          if (rank === 0) continue;
          const key = `${canonicalClassKey(displayClass)}|${p.name.toLowerCase()}`;
          let acc = byKey.get(key);
          if (!acc) {
            acc = { rank, className: displayClass, owner: p.ownerCpp, fieldName: p.name };
            byKey.set(key, acc);
          } else if (rank > acc.rank) {
            acc.rank = rank;
          }
          acc.linux = p;
        }
      } else {
        // Global search: walk each class's own properties once (no subclass duplication).
        for (const p of c.properties) {
          const rank = matchRank(p.name);
          if (rank === 0) continue;
          const key = `${canonicalClassKey(displayClass)}|${p.name.toLowerCase()}`;
          let acc = byKey.get(key);
          if (!acc) {
            acc = { rank, className: displayClass, owner: displayClass, fieldName: p.name };
            byKey.set(key, acc);
          } else if (rank > acc.rank) {
            acc.rank = rank;
          }
          acc.linux = { ...p, ownerCpp: displayClass };
        }
      }
    }
  }

  let rows: Array<{ rank: number; row: UnifiedFieldRow }> = [];
  for (const acc of byKey.values()) {
    const winClientOffset = acc.winClient ? acc.winClient.offset : null;
    const winServerOffset = acc.winServer ? acc.winServer.offset : null;
    const linuxOffset = acc.linux ? acc.linux.offset : null;
    const delta = computeDelta(winServerOffset, winClientOffset, linuxOffset);
    if (opts.diffOnly) {
      const winDiff = winClientOffset !== null && winServerOffset !== null && winClientOffset !== winServerOffset;
      const linuxDiff = delta !== null && delta !== 0;
      const oneSided = (winClientOffset === null && winServerOffset === null) || linuxOffset === null;
      if (!winDiff && !linuxDiff && !oneSided) continue;
    }
    const winRef = acc.winServer ?? acc.winClient;
    const { typeName, size, innerType } = describeTypeAndSize(winRef, acc.linux);
    const bitInfo = formatBoolOrBitInfo(winRef, acc.linux);
    rows.push({
      rank: acc.rank,
      row: {
        className: acc.className,
        owner: acc.owner,
        fieldName: acc.fieldName,
        winClientOffset,
        winServerOffset,
        linuxOffset,
        delta,
        typeName,
        size,
        bitInfo,
        innerType,
      },
    });
  }

  rows.sort((a, b) => {
    if (b.rank !== a.rank) return b.rank - a.rank;
    // Prefer rows that have both Win & Linux matched so side-by-side hits rise to the top.
    const aBoth = a.row.delta !== null ? 1 : 0;
    const bBoth = b.row.delta !== null ? 1 : 0;
    if (bBoth !== aBoth) return bBoth - aBoth;
    const cCmp = a.row.className.localeCompare(b.row.className);
    if (cCmp !== 0) return cCmp;
    return (a.row.linuxOffset ?? a.row.winServerOffset ?? 0) - (b.row.linuxOffset ?? b.row.winServerOffset ?? 0);
  });

  const limit = opts.limit ?? 100;
  return rows.slice(0, limit).map((r) => r.row);
}

export function formatFieldRow(row: UnifiedFieldRow): string {
  const qual = `${row.className}::${row.fieldName}`;
  const winStr = (() => {
    if (row.winClientOffset !== null && row.winServerOffset !== null && row.winClientOffset !== row.winServerOffset) {
      return `WinCli:${formatHexOffset(row.winClientOffset)}  WinSrv:${formatHexOffset(row.winServerOffset)}`;
    }
    const w = row.winServerOffset ?? row.winClientOffset;
    return w !== null ? `Win:${formatHexOffset(w)}` : "Win:N/A";
  })();
  const linuxStr = row.linuxOffset !== null ? `Linux:${formatHexOffset(row.linuxOffset)}` : "Linux:N/A";
  const deltaStr = row.delta !== null ? `delta:${formatHexDelta(row.delta)}` : "delta:N/A";
  const sizeStr = row.size !== null ? ` (${row.size}B)` : "";
  const bitStr = row.bitInfo ? ` [${row.bitInfo}]` : "";
  return `${qual}  ${winStr}  ${linuxStr}  ${deltaStr}  ${row.typeName}${sizeStr}${bitStr}`;
}

// ============================================================================
// Side-by-Side Class View (`class <ClassName>`)
// ============================================================================

function findWinClass(sdk: WinSdkFile | null, query: string): WinSdkClass | null {
  if (!sdk) return null;
  const ql = query.toLowerCase();
  const qc = canonicalClassKey(query);
  return (
    sdk.classes.find((c) => c.name.toLowerCase() === ql) ??
    sdk.classes.find((c) => canonicalClassKey(c.name) === qc) ??
    null
  );
}

function findLinuxClass(sdk: LinuxReflectSdkFile | null, query: string): LinuxReflectClass | null {
  if (!sdk) return null;
  const { byExact, byRaw, byCanon } = buildLinuxClassMaps(sdk);
  const ql = query.toLowerCase();
  return byExact.get(ql) ?? byRaw.get(ql) ?? byCanon.get(canonicalClassKey(query)) ?? null;
}

export function inspectUnifiedClass(
  layers: UnifiedSdkLayers,
  className: string,
  opts: { diffOnly?: boolean; direct?: boolean } = {},
): UnifiedClassView | null {
  const wc = findWinClass(layers.winClient, className);
  const ws = findWinClass(layers.winServer, className);
  const lr = findLinuxClass(layers.linuxReflect, className);
  if (!wc && !ws && !lr) return null;

  const displayName = ws?.name ?? wc?.name ?? lr?.cpp_name ?? lr?.name ?? className;
  const { byRaw } = buildLinuxClassMaps(layers.linuxReflect);
  const linuxChain = lr ? resolveLinuxInheritance(lr, byRaw) : [];
  const inheritance =
    ws?.inheritance?.length
      ? ws.inheritance
      : wc?.inheritance?.length
        ? wc.inheritance
        : linuxChain.map((c) => c.cpp_name || c.name);

  const filterWinFields = (cls: WinSdkClass | null): WinSdkField[] => {
    if (!cls) return [];
    if (!opts.direct) return cls.fields;
    return cls.fields.filter((f) => canonicalClassKey(f.owner || cls.name) === canonicalClassKey(cls.name));
  };

  const wcFields = filterWinFields(wc);
  const wsFields = filterWinFields(ws);
  const lrProps = lr ? resolveLinuxProperties(lr, byRaw, Boolean(opts.direct)) : [];

  interface FieldAcc {
    owner: string;
    fieldName: string;
    wc?: WinSdkField;
    ws?: WinSdkField;
    lr?: ResolvedLinuxProp;
  }
  const byField = new Map<string, FieldAcc>();

  const putWin = (list: WinSdkField[], side: "wc" | "ws") => {
    for (const f of list) {
      const k = f.name.toLowerCase();
      let acc = byField.get(k);
      if (!acc) {
        acc = { owner: f.owner || displayName, fieldName: f.name };
        byField.set(k, acc);
      }
      acc[side] = f;
    }
  };
  putWin(wcFields, "wc");
  putWin(wsFields, "ws");

  for (const p of lrProps) {
    const k = p.name.toLowerCase();
    let acc = byField.get(k);
    if (!acc) {
      acc = { owner: p.ownerCpp, fieldName: p.name };
      byField.set(k, acc);
    }
    acc.lr = p;
  }

  const fields: UnifiedFieldRow[] = [];
  for (const acc of byField.values()) {
    const winClientOffset = acc.wc ? acc.wc.offset : null;
    const winServerOffset = acc.ws ? acc.ws.offset : null;
    const linuxOffset = acc.lr ? acc.lr.offset : null;
    const delta = computeDelta(winServerOffset, winClientOffset, linuxOffset);
    if (opts.diffOnly) {
      const winDiff = winClientOffset !== null && winServerOffset !== null && winClientOffset !== winServerOffset;
      const linuxDiff = delta !== null && delta !== 0;
      const oneSided = (winClientOffset === null && winServerOffset === null) || linuxOffset === null;
      if (!winDiff && !linuxDiff && !oneSided) continue;
    }
    const winRef = acc.ws ?? acc.wc;
    const { typeName, size, innerType } = describeTypeAndSize(winRef, acc.lr);
    const bitInfo = formatBoolOrBitInfo(winRef, acc.lr);
    fields.push({
      className: displayName,
      owner: acc.owner,
      fieldName: acc.fieldName,
      winClientOffset,
      winServerOffset,
      linuxOffset,
      delta,
      typeName,
      size,
      bitInfo,
      innerType,
    });
  }

  fields.sort(
    (a, b) =>
      (a.linuxOffset ?? a.winServerOffset ?? a.winClientOffset ?? 0) -
        (b.linuxOffset ?? b.winServerOffset ?? b.winClientOffset ?? 0) ||
      a.fieldName.localeCompare(b.fieldName),
  );

  const winClientSize = wc ? wc.size : null;
  const winServerSize = ws ? ws.size : null;
  const linuxSize = lr ? lr.size : null;
  const refWinSize = winServerSize ?? winClientSize;
  const sizeDelta = refWinSize !== null && linuxSize !== null ? linuxSize - refWinSize : null;

  return {
    className: displayName,
    rawLinuxName: lr?.name ?? null,
    winClientSize,
    winServerSize,
    linuxSize,
    sizeDelta,
    inheritance,
    fields,
    virtuals: ws?.virtuals ?? wc?.virtuals ?? [],
    linuxFunctions: lr?.functions ?? [],
    layersPresent: {
      winClient: Boolean(wc),
      winServer: Boolean(ws),
      linuxReflect: Boolean(lr),
    },
  };
}

export function formatClassView(view: UnifiedClassView): string {
  const lines: string[] = [];
  const szParts: string[] = [];
  if (view.winClientSize !== null) szParts.push(`WinCli=0x${view.winClientSize.toString(16)}`);
  if (view.winServerSize !== null) szParts.push(`WinSrv=0x${view.winServerSize.toString(16)}`);
  if (view.linuxSize !== null) szParts.push(`Linux=0x${view.linuxSize.toString(16)}`);
  if (view.sizeDelta !== null) szParts.push(`delta=${formatHexDelta(view.sizeDelta)}`);
  lines.push(`=== ${view.className} (${szParts.join(", ") || "no size"}) ===`);
  if (view.inheritance.length > 1) {
    lines.push(`  Inheritance: ${view.inheritance.join(" -> ")}`);
  }
  lines.push(`  Fields (${view.fields.length}):`);
  for (const f of view.fields) {
    const ownerTag = canonicalClassKey(f.owner) !== canonicalClassKey(view.className) ? ` [${f.owner}]` : "";
    const winRef = f.winServerOffset ?? f.winClientOffset;
    const winCol = winRef !== null ? formatHexOffset(winRef) : "   N/A ";
    const linCol = f.linuxOffset !== null ? formatHexOffset(f.linuxOffset) : "   N/A ";
    const delCol = f.delta !== null ? formatHexDelta(f.delta).padStart(7) : "    N/A";
    const sz = f.size !== null ? `${f.size}B` : "?B";
    const bit = f.bitInfo ? ` [${f.bitInfo}]` : "";
    lines.push(`    Win:${winCol}  Linux:${linCol}  d:${delCol}  ${f.fieldName}  ${f.typeName} (${sz})${bit}${ownerTag}`);
  }
  if (view.virtuals.length > 0) {
    lines.push(`  Win VTable (${view.virtuals.length} slots; showing up to 20):`);
    for (const v of view.virtuals.slice(0, 20)) {
      lines.push(`    [${String(v.slot).padStart(3)}] ${v.owner}::${v.signature}`);
    }
    if (view.virtuals.length > 20) {
      lines.push(`    ... (+${view.virtuals.length - 20} more vtable slots)`);
    }
  }
  if (view.linuxFunctions.length > 0) {
    lines.push(`  Linux UFunctions (${view.linuxFunctions.length}; showing up to 20):`);
    for (const fn of view.linuxFunctions.slice(0, 20)) {
      const ptr = fn.func_ptr > 0 ? `0x${fn.func_ptr.toString(16)}` : "script/blueprint";
      lines.push(`    ${fn.name}  ptr=${ptr}  parms=${fn.num_parms} (${fn.parms_size}B)`);
    }
    if (view.linuxFunctions.length > 20) {
      lines.push(`    ... (+${view.linuxFunctions.length - 20} more UFunctions)`);
    }
  }
  return lines.join("\n");
}

// ============================================================================
// Linux Binary Function + Prologue Search (`fn <pattern>`)
// ============================================================================

export function searchLinuxFunctions(
  linuxBin: LinuxBinIndexFile | null,
  pattern: string,
  limit = 50,
): UnifiedFuncHit[] {
  if (!linuxBin) return [];
  const trimmed = pattern.trim();
  if (!trimmed) return [];

  // Hex address lookup (`0x...`) -> exact match or enclosing function.
  if (/^0x[0-9a-fA-F]+$/.test(trimmed)) {
    const addr = Number.parseInt(trimmed.slice(2), 16);
    const hits = linuxBin.functions.filter((f) => f.addr === addr || (addr > f.addr && addr < f.addr + f.size));
    return hits.slice(0, limit).map((f) => ({
      name: f.name,
      addr: f.addr,
      size: f.size,
      prologueHex: f.prologue_hex,
      winRva: f.win_rva ?? null,
      winSig: f.win_sig ?? null,
      strings: f.strings ?? [],
    }));
  }

  const ql = trimmed.toLowerCase();
  const ranked: Array<{ rank: number; f: LinuxBinFunc }> = [];
  for (const f of linuxBin.functions) {
    const nl = f.name.toLowerCase();
    let rank = 0;
    if (nl === ql) rank = 4;
    else if (nl.endsWith(`::${ql}`)) rank = 3;
    else if (nl.startsWith(ql)) rank = 2;
    else if (nl.includes(ql)) rank = 1;
    else if (f.win_sig && f.win_sig.toLowerCase().includes(ql)) rank = 1;
    if (rank > 0) ranked.push({ rank, f });
  }

  ranked.sort((a, b) => b.rank - a.rank || a.f.name.length - b.f.name.length || a.f.addr - b.f.addr);
  return ranked.slice(0, limit).map(({ f }) => ({
    name: f.name,
    addr: f.addr,
    size: f.size,
    prologueHex: f.prologue_hex,
    winRva: f.win_rva ?? null,
    winSig: f.win_sig ?? null,
    strings: f.strings ?? [],
  }));
}

export function formatFuncHit(hit: UnifiedFuncHit): string {
  const addr = `0x${hit.addr.toString(16).padStart(7, "0")}`;
  const sz = `0x${hit.size.toString(16)}`;
  const win = hit.winRva !== null ? `Win:0x${hit.winRva.toString(16).padStart(8, "0")}` : "Win:N/A";
  const pro = hit.prologueHex || "(no-bytes)";
  const sig = hit.winSig ? `  sig=${hit.winSig}` : "";
  const strs = hit.strings.length > 0 ? `  strings=[${hit.strings.slice(0, 3).map((s) => JSON.stringify(s)).join(", ")}]` : "";
  return `${addr} (${sz})  ${hit.name}  pro=${pro}  ${win}${sig}${strs}`;
}

// ============================================================================
// VPS Builders & Event-Driven `dump-linux`
// ============================================================================

export function resolveRemoteStateDir(opts: { map?: string; testmap?: string }): string {
  if (opts.testmap) {
    const safe = opts.testmap.replace(/[^A-Za-z0-9_.-]/g, "");
    return `/srv/ark/testmaps/${safe}`;
  }
  const safeMap = (opts.map || "TheIsland").replace(/[^A-Za-z0-9_.-]/g, "");
  return `/srv/ark/maps/${safeMap}`;
}

/**
 * Generates the event-driven remote shell script for `dump-linux`:
 * clears stale `sdk-dump.done`, touches `sdk-dump.req`, waits on `watch-run wait --until`
 * (zero blind sleeps!), copies `linux-reflect-sdk.json` atomically to `/srv/ark/sdk/`,
 * and prints the JSON receipt.
 */
export function buildDumpLinuxRemoteScript(
  stateDir: string,
  remoteSdkPath = `${VPS_SDK_DIR}/${LAYER_FILES.linuxReflect}`,
  timeoutSec = 30,
): string {
  const req = `${stateDir}/sdk-dump.req`;
  const done = `${stateDir}/sdk-dump.done`;
  const src = `${stateDir}/linux-reflect-sdk.json`;
  const tmp = `${remoteSdkPath}.tmp.$$`;
  return [
    `set -euo pipefail`,
    `if [ ! -d ${shQuote(stateDir)} ]; then echo "state dir not found: ${stateDir}" >&2; exit 1; fi`,
    `rm -f ${shQuote(done)}`,
    `date +%s > ${shQuote(req)}`,
    `watch-run wait --timeout ${Math.max(5, Math.floor(timeoutSec))}s --until ${shQuote(done)}`,
    `mkdir -p ${shQuote(dirname(remoteSdkPath))}`,
    `cp ${shQuote(src)} ${shQuote(tmp)} && mv -f ${shQuote(tmp)} ${shQuote(remoteSdkPath)}`,
    `cat ${shQuote(done)}`,
  ].join("\n");
}

function localPdbscanSupports(bin: string, subcmd: string): boolean {
  if (!existsSync(bin)) return false;
  const r = spawnSync(bin, [], { encoding: "utf8" });
  const text = `${r.stdout || ""}\n${r.stderr || ""}`;
  return text.includes(subcmd);
}

async function pullRemoteFile(remotePath: string, localPath: string): Promise<boolean> {
  const res = await sshRun(`test -f ${shQuote(remotePath)} && cat ${shQuote(remotePath)}`, {
    capture: true,
    binary: true,
  });
  if (res.status !== 0 || !(res.stdout instanceof Buffer) || res.stdout.length === 0) {
    return false;
  }
  writeFileAtomic(localPath, res.stdout);
  return true;
}

export async function cmdBuild(opts: { sdkDir?: string; noVps?: boolean; rebuild?: boolean } = {}): Promise<void> {
  const t0 = performance.now();
  const sdkDir = opts.sdkDir ?? DEFAULT_SDK_DIR;
  mkdirSync(sdkDir, { recursive: true });
  const localPdb = resolvePdbscanPath();
  const useLocalSdk = localPdb.exists && localPdbscanSupports(localPdb.path, "sdk dump");
  const useLocalLinuxIdx = localPdb.exists && localPdbscanSupports(localPdb.path, "linux-index");

  const winClientOut = join(sdkDir, LAYER_FILES.winClient);
  const winServerOut = join(sdkDir, LAYER_FILES.winServer);
  const linuxBinOut = join(sdkDir, LAYER_FILES.linuxBin);
  const linuxReflectOut = join(sdkDir, LAYER_FILES.linuxReflect);

  // 1. Windows Client & Server SDK layers
  const rebuildArgs = opts.rebuild ? ["--rebuild"] : [];
  for (const [target, outFile, remoteFile] of [
    ["client", winClientOut, `${VPS_SDK_DIR}/${LAYER_FILES.winClient}`],
    ["server", winServerOut, `${VPS_SDK_DIR}/${LAYER_FILES.winServer}`],
  ] as const) {
    let ok = false;
    if (useLocalSdk) {
      const r = spawnSync(localPdb.path, [target, "sdk", "dump", "--json", "--out", outFile, ...rebuildArgs], {
        stdio: "inherit",
      });
      ok = r.status === 0 && existsSync(outFile);
    }
    if (!ok && !opts.noVps) {
      const cmd = `mkdir -p ${shQuote(VPS_SDK_DIR)} && ${shQuote(VPS_PDBSCAN)} ${target} sdk dump --json --out ${shQuote(remoteFile)} ${rebuildArgs.join(" ")}`;
      const r = await sshRun(cmd);
      if (r.status === 0) {
        ok = await pullRemoteFile(remoteFile, outFile);
      }
    }
    console.log(`[ark-sdk] ${target} Win SDK: ${ok ? `ready (${outFile})` : "unavailable"}`);
  }

  // 2. Linux binary function + prologue + Win RVA index
  let binOk = false;
  if (useLocalLinuxIdx && opts.noVps) {
    const r = spawnSync(localPdb.path, ["server", "linux-index", "--out", linuxBinOut, ...rebuildArgs], {
      stdio: "inherit",
    });
    binOk = r.status === 0 && existsSync(linuxBinOut);
  } else if (!opts.noVps) {
    const remoteBin = `${VPS_SDK_DIR}/${LAYER_FILES.linuxBin}`;
    const cmd = `mkdir -p ${shQuote(VPS_SDK_DIR)} && ${shQuote(VPS_PDBSCAN)} server linux-index --out ${shQuote(remoteBin)} ${rebuildArgs.join(" ")}`;
    const r = await sshRun(cmd);
    if (r.status === 0) {
      binOk = await pullRemoteFile(remoteBin, linuxBinOut);
    }
  }
  console.log(`[ark-sdk] Linux binary index: ${binOk ? `ready (${linuxBinOut})` : "unavailable"}`);

  // 3. Linux reflection SDK (pull from VPS if already dumped)
  let reflOk = existsSync(linuxReflectOut);
  if (!opts.noVps) {
    const pulled = await pullRemoteFile(`${VPS_SDK_DIR}/${LAYER_FILES.linuxReflect}`, linuxReflectOut);
    if (pulled) reflOk = true;
  }
  console.log(
    `[ark-sdk] Linux reflection SDK: ${
      reflOk
        ? `ready (${linuxReflectOut})`
        : "not on VPS yet (run: bun tools/ark-sdk.ts dump-linux --testmap <name>)"
    }`,
  );
  console.log(`[ark-sdk] build finished in ${Math.round(performance.now() - t0)} ms`);
}

export async function cmdDumpLinux(opts: {
  map?: string;
  testmap?: string;
  timeoutSec?: number;
  sdkDir?: string;
}): Promise<void> {
  const sdkDir = opts.sdkDir ?? DEFAULT_SDK_DIR;
  mkdirSync(sdkDir, { recursive: true });
  const stateDir = resolveRemoteStateDir(opts);
  const remoteSdk = `${VPS_SDK_DIR}/${LAYER_FILES.linuxReflect}`;
  const localSdk = join(sdkDir, LAYER_FILES.linuxReflect);

  // Confirm ark binary / state dir visibility and trigger event-driven dump.
  const script = buildDumpLinuxRemoteScript(stateDir, remoteSdk, opts.timeoutSec ?? 30);
  const r = await sshRun(script, { capture: true });
  if (r.status !== 0) {
    console.error(`[ark-sdk] dump-linux failed (stateDir=${stateDir}, ark=${ARK_BIN}):\n${String(r.stderr || r.stdout)}`);
    process.exit(1);
  }
  const receiptRaw = String(r.stdout).trim();
  const pulled = await pullRemoteFile(remoteSdk, localSdk);
  if (!pulled) {
    console.error(`[ark-sdk] dump succeeded on VPS, but failed to pull ${remoteSdk}`);
    process.exit(1);
  }
  try {
    const rec = JSON.parse(receiptRaw) as {
      classes?: number;
      structs?: number;
      properties?: number;
      functions?: number;
      enums?: number;
      dump_ms?: number;
    };
    console.log(
      `[ark-sdk] dumped Linux reflection SDK -> ${localSdk}: ${rec.classes ?? "?"} classes, ${rec.structs ?? "?"} structs, ${rec.properties ?? "?"} properties, ${rec.functions ?? "?"} functions, ${rec.enums ?? "?"} enums (${rec.dump_ms ?? "?"} ms)`,
    );
  } catch {
    console.log(`[ark-sdk] dumped Linux reflection SDK -> ${localSdk} (${receiptRaw})`);
  }
}

// ============================================================================
// CLI Entrypoint
// ============================================================================

const USAGE = `Usage: bun tools/ark-sdk.ts <command> [args...]
  build [--no-vps] [--rebuild] [--dir <path>]
      Build/fetch cached Win Client, Win Server, Linux binary index, and Linux reflection SDK under target/ark-sdk/.
  field <pattern|Class::Field> [--class <Class>] [--diff-only] [--limit N] [--json] [--dir <path>]
      Instant side-by-side Windows Client / Windows Server / Linux Server offset search.
  class <ClassName> [--diff-only] [--direct] [--json] [--dir <path>]
      Full side-by-side Windows vs Linux field table, inheritance chain, sizes, vtable & UFunctions.
  fn <pattern|0xaddr> [--limit N] [--json] [--dir <path>]
      Instant Linux function address, 16-byte prologue hex, Windows PDB RVA & signature search.
  dump-linux [--map <Map>|--testmap <name>] [--timeout <sec>] [--dir <path>]
      Trigger live Linux UE4 reflection dump via sdk-dump.req, copy to /srv/ark/sdk/, and cache locally.`;

function parseFlagValue(args: string[], i: number, flag: string): { value: string; nextIdx: number } {
  const val = args[i + 1];
  if (!val) {
    console.error(`missing value for ${flag}`);
    process.exit(2);
  }
  return { value: val, nextIdx: i + 1 };
}

async function main() {
  const args = process.argv.slice(2);
  const sub = args[0];
  if (!sub || sub === "-h" || sub === "--help") {
    console.log(USAGE);
    process.exit(0);
  }
  const rest = args.slice(1);

  if (sub === "build") {
    let sdkDir = DEFAULT_SDK_DIR;
    let noVps = false;
    let rebuild = false;
    for (let i = 0; i < rest.length; i++) {
      if (rest[i] === "--no-vps") noVps = true;
      else if (rest[i] === "--rebuild") rebuild = true;
      else if (rest[i] === "--dir") ({ value: sdkDir, nextIdx: i } = parseFlagValue(rest, i, "--dir"));
      else {
        console.error(`unknown option: ${rest[i]}\n${USAGE}`);
        process.exit(2);
      }
    }
    await cmdBuild({ sdkDir, noVps, rebuild });
    return;
  }

  if (sub === "dump-linux") {
    let map: string | undefined;
    let testmap: string | undefined;
    let timeoutSec = 30;
    let sdkDir = DEFAULT_SDK_DIR;
    for (let i = 0; i < rest.length; i++) {
      if (rest[i] === "--map") ({ value: map, nextIdx: i } = parseFlagValue(rest, i, "--map"));
      else if (rest[i] === "--testmap") ({ value: testmap, nextIdx: i } = parseFlagValue(rest, i, "--testmap"));
      else if (rest[i] === "--timeout") {
        let v: string;
        ({ value: v, nextIdx: i } = parseFlagValue(rest, i, "--timeout"));
        timeoutSec = Number.parseInt(v, 10) || 30;
      } else if (rest[i] === "--dir") ({ value: sdkDir, nextIdx: i } = parseFlagValue(rest, i, "--dir"));
      else {
        console.error(`unknown option: ${rest[i]}\n${USAGE}`);
        process.exit(2);
      }
    }
    await cmdDumpLinux({ map, testmap, timeoutSec, sdkDir });
    return;
  }

  if (sub === "field") {
    let pattern: string | undefined;
    let classFilter: string | undefined;
    let diffOnly = false;
    let asJson = false;
    let limit = 100;
    let sdkDir = DEFAULT_SDK_DIR;
    for (let i = 0; i < rest.length; i++) {
      const a = rest[i];
      if (a === "--class" || a === "-c") ({ value: classFilter, nextIdx: i } = parseFlagValue(rest, i, a));
      else if (a === "--diff-only") diffOnly = true;
      else if (a === "--json") asJson = true;
      else if (a === "--limit" || a === "-n") {
        let v: string;
        ({ value: v, nextIdx: i } = parseFlagValue(rest, i, a));
        limit = Number.parseInt(v, 10) || 100;
      } else if (a === "--dir") ({ value: sdkDir, nextIdx: i } = parseFlagValue(rest, i, a));
      else if (!a.startsWith("-") && !pattern) pattern = a;
      else {
        console.error(`unknown option: ${a}\n${USAGE}`);
        process.exit(2);
      }
    }
    if (!pattern) {
      console.error(`missing <pattern>\n${USAGE}`);
      process.exit(2);
    }
    const layers = loadSdkLayers(sdkDir);
    if (!layers.winClient && !layers.winServer && !layers.linuxReflect) {
      console.error(`no SDK layers cached in ${sdkDir} (run: bun tools/ark-sdk.ts build)`);
      process.exit(1);
    }
    const hits = searchUnifiedFields(layers, pattern, { classFilter, diffOnly, limit });
    if (asJson) {
      console.log(JSON.stringify(hits, null, 2));
    } else if (hits.length === 0) {
      console.log(`no fields matching ${JSON.stringify(pattern)}`);
    } else {
      console.log(hits.map(formatFieldRow).join("\n"));
    }
    return;
  }

  if (sub === "class") {
    let className: string | undefined;
    let diffOnly = false;
    let direct = false;
    let asJson = false;
    let sdkDir = DEFAULT_SDK_DIR;
    for (let i = 0; i < rest.length; i++) {
      const a = rest[i];
      if (a === "--diff-only") diffOnly = true;
      else if (a === "--direct") direct = true;
      else if (a === "--json") asJson = true;
      else if (a === "--dir") ({ value: sdkDir, nextIdx: i } = parseFlagValue(rest, i, a));
      else if (!a.startsWith("-") && !className) className = a;
      else {
        console.error(`unknown option: ${a}\n${USAGE}`);
        process.exit(2);
      }
    }
    if (!className) {
      console.error(`missing <ClassName>\n${USAGE}`);
      process.exit(2);
    }
    const layers = loadSdkLayers(sdkDir);
    if (!layers.winClient && !layers.winServer && !layers.linuxReflect) {
      console.error(`no SDK layers cached in ${sdkDir} (run: bun tools/ark-sdk.ts build)`);
      process.exit(1);
    }
    const view = inspectUnifiedClass(layers, className, { diffOnly, direct });
    if (!view) {
      console.error(`class ${JSON.stringify(className)} not found in cached SDK layers`);
      process.exit(1);
    }
    console.log(asJson ? JSON.stringify(view, null, 2) : formatClassView(view));
    return;
  }

  if (sub === "fn") {
    let pattern: string | undefined;
    let limit = 50;
    let asJson = false;
    let sdkDir = DEFAULT_SDK_DIR;
    for (let i = 0; i < rest.length; i++) {
      const a = rest[i];
      if (a === "--limit" || a === "-n") {
        let v: string;
        ({ value: v, nextIdx: i } = parseFlagValue(rest, i, a));
        limit = Number.parseInt(v, 10) || 50;
      } else if (a === "--json") asJson = true;
      else if (a === "--dir") ({ value: sdkDir, nextIdx: i } = parseFlagValue(rest, i, a));
      else if (!a.startsWith("-") && !pattern) pattern = a;
      else {
        console.error(`unknown option: ${a}\n${USAGE}`);
        process.exit(2);
      }
    }
    if (!pattern) {
      console.error(`missing <pattern>\n${USAGE}`);
      process.exit(2);
    }
    const layers = loadSdkLayers(sdkDir);
    if (!layers.linuxBin) {
      console.error(`linux-bin-index.json not cached in ${sdkDir} (run: bun tools/ark-sdk.ts build)`);
      process.exit(1);
    }
    const hits = searchLinuxFunctions(layers.linuxBin, pattern, limit);
    if (asJson) {
      console.log(JSON.stringify(hits, null, 2));
    } else if (hits.length === 0) {
      console.log(`no Linux functions matching ${JSON.stringify(pattern)}`);
    } else {
      console.log(hits.map(formatFuncHit).join("\n"));
    }
    return;
  }

  console.error(`unknown command: ${sub}\n${USAGE}`);
  process.exit(2);
}

if (import.meta.main) {
  main().catch((err) => {
    console.error(err instanceof Error ? err.message : String(err));
    process.exit(1);
  });
}

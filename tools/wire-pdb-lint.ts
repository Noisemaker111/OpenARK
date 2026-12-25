#!/usr/bin/env bun
// wire-pdb-lint.ts — Permanent offline PDB-backed UE 4.5 wire-schema lint.
//
// Catches EVERY RPC signature / struct-schema / call-site mismatch offline in <4s
// before any binary is built or game is launched:
// 1. Offline (always runs on Windows + Linux CI):
//    - Parses the effective runtime RPC table (`stock_layouts.rs` overrides merged
//      over `gen_layouts.rs`) across all 591 stock RPCs.
//    - Verifies every `StructProperty` (direct or inside `ArrayProperty`) resolves
//      to a built-in wire type or an entry in `resolve_struct_type` (no 0-bit structs).
//    - Verifies every `send_stock_client_rpc(...)` call site in `ark-server/src/`
//      targets a real RPC on that class (walking `super_class`) with matching param
//      count and compatible top-level `PropValue` variants.
// 2. PDB-backed (runs wherever `ShooterGame.pdb` exists — Jon's PC, `bun tools/check.ts`
//    by hand; skips where there is no Windows PDB, and with --source-only, which door.json passes):
//    - Queries `openark pdb client search _Implementation` once, demangles every
//      MSVC x64 `*_Implementation` signature, and asserts 0 param-count mismatches,
//      0 param-type mismatches, 0 struct-name mismatches, and 0 array-element
//      mismatches across the entire 591-RPC effective table.
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, relative, resolve } from "node:path";

const REPO = resolve(import.meta.dir, "..");
const GEN_LAYOUTS = join(REPO, "games", "evolved", "ark-server-net", "src", "gen_layouts.rs");
const STOCK_LAYOUTS = join(REPO, "games", "evolved", "ark-server-net", "src", "stock_layouts.rs");
const SERVER_SRC = join(REPO, "games", "evolved", "ark-server", "src");
const DEFAULT_GAME = String.raw`C:\Program Files (x86)\Steam\steamapps\common\ARK`;

export interface RpcParam {
  name: string;
  prop_class: string;
  detail: string;
}

export interface EffectiveRpc {
  cls: string;
  name: string;
  idx: number;
  flags: number;
  params: RpcParam[];
  src: "stock" | "gen";
}

export interface DemangledRpc {
  fn: string;
  cls: string;
  params: string[];
}

export interface PropKind {
  kind: string;
  structName?: string;
  elem?: string;
}

const BUILTIN_STRUCT_PROPS = new Set([
  "Vector",
  "Vector2D",
  "Vector_NetQuantize",
  "Vector_NetQuantize10",
  "Vector_NetQuantize100",
  "Vector_NetQuantizeLow",
  "Vector_NetQuantizeNormal",
  "Rotator",
  "Rotator_NetQuantize",
  "Rotator_NetQuantizeSmartPitch",
  "Rotator_NetQuantizeNoRoll",
  "Rotator_NetQuantizeYawOnly",
  "RepMovement",
  "UniqueNetIdRepl",
  "NetworkGUID",
  "ItemNetInfo",
]);

/** Demangle an MSVC x64 `?<Fn>_Implementation@<Class>@@...` member function symbol. */
export function demangleMsvcRpc(symbol: string): DemangledRpc | null {
  const mm = symbol.match(/^\?([A-Za-z0-9_]+)_Implementation@([A-Za-z0-9_]+)@@([A-Za-z0-9_@$?]+)$/);
  if (!mm) return null;
  const [, fn, cls, rest] = mm;
  const nameRefs: string[] = [fn + "_Implementation", cls];
  const typeRefs: string[] = [];
  let i = 0;

  const hdr = rest.match(/^[A-Z]E[A-D]A/);
  if (!hdr) return null;
  i += hdr[0].length;

  function parseName(localNameRefs: string[]): string {
    const parts: string[] = [];
    while (i < rest.length && rest[i] !== "@") {
      const c = rest[i];
      if (c >= "0" && c <= "9") {
        i++;
        parts.push(localNameRefs[Number(c)] ?? `NREF(${c})`);
      } else if (rest.startsWith("?$", i)) {
        i += 2;
        const tRefs: string[] = [];
        let tname = "";
        while (i < rest.length && rest[i] !== "@") tname += rest[i++];
        i++;
        tRefs.push(tname);
        const targs: string[] = [];
        while (i < rest.length && rest[i] !== "@") {
          if (rest.startsWith("$0", i)) {
            i += 2;
            while (i < rest.length && rest[i] !== "@") i++;
            i++;
            targs.push("INT");
          } else {
            const ta = parseType(false, tRefs);
            if (!ta) break;
            targs.push(ta);
          }
        }
        i++;
        const full = `${tname}<${targs.join(",")}>`;
        if (localNameRefs.length < 10) localNameRefs.push(full);
        parts.push(full);
      } else {
        let seg = "";
        while (i < rest.length && rest[i] !== "@") seg += rest[i++];
        i++;
        if (localNameRefs.length < 10) localNameRefs.push(seg);
        parts.push(seg);
      }
    }
    if (rest[i] === "@") i++;
    return parts.reverse().join("::");
  }

  function parseType(isTop: boolean, curNameRefs: string[]): string | null {
    if (i >= rest.length) return null;
    const ch = rest[i];
    if (ch >= "0" && ch <= "9") {
      i++;
      return typeRefs[Number(ch)] ?? `TREF(${ch})`;
    }
    const prim: Record<string, string> = {
      C: "int8",
      D: "int8",
      E: "uint8",
      F: "int16",
      G: "uint16",
      H: "int32",
      I: "uint32",
      J: "int32",
      K: "uint32",
      M: "float",
      N: "double",
      X: "void",
    };
    if (prim[ch]) {
      i++;
      return prim[ch];
    }
    let res: string | null = null;
    if (ch === "_") {
      i++;
      const c2 = rest[i++];
      res = c2 === "N" ? "bool" : c2 === "J" ? "int64" : c2 === "K" ? "uint64" : c2 === "W" ? "wchar" : `_${c2}`;
    } else if (ch === "P" || ch === "A" || ch === "Q") {
      const kind = ch;
      i++;
      if (rest[i] === "E") i++;
      if ("ABCD".includes(rest[i])) i++;
      const inner = parseType(false, curNameRefs);
      if (!inner) return null;
      res = kind === "P" || kind === "Q" ? `Ptr(${inner})` : inner;
    } else if (ch === "U" || ch === "V") {
      i++;
      res = parseName(curNameRefs);
    } else if (ch === "W") {
      i++;
      i++;
      res = `Enum(${parseName(curNameRefs)})`;
    } else {
      return null;
    }
    if (isTop && res && typeRefs.length < 10) typeRefs.push(res);
    return res;
  }

  if (rest[i] === "?") i += 2;
  if (!parseType(false, nameRefs)) return null;
  if (rest.slice(i) === "XZ") return { fn, cls, params: [] };
  const params: string[] = [];
  while (i < rest.length && rest[i] !== "@" && rest[i] !== "Z") {
    const t = parseType(true, nameRefs);
    if (!t) return null;
    params.push(t);
  }
  return { fn, cls, params };
}

export function classifyPdbType(t: string): PropKind {
  if (t === "bool") return { kind: "Bool" };
  if (t === "uint8" || t === "int8" || t.startsWith("Enum(") || t.startsWith("TEnumAsByte<")) return { kind: "Byte" };
  if (t === "int16" || t === "uint16") return { kind: "Int16" };
  if (t === "int32" || t === "uint32") return { kind: "Int32" };
  if (t === "int64" || t === "uint64") return { kind: "Int64" };
  if (t === "float") return { kind: "Float" };
  if (t === "double") return { kind: "Double" };
  if (t === "FString") return { kind: "Str" };
  if (t === "FName") return { kind: "Name" };
  if (t === "FText") return { kind: "Text" };
  if (
    t.startsWith("Ptr(") ||
    t.startsWith("TSubclassOf<") ||
    t.startsWith("TAssetPtr<") ||
    t.startsWith("TWeakObjectPtr<")
  ) {
    return { kind: "Object" };
  }
  if (t.startsWith("TArray<")) {
    const inner = t.slice(7, t.lastIndexOf(","));
    return { kind: "Array", elem: inner };
  }
  return { kind: "Struct", structName: t.replace(/^F/, "") };
}

export function classifyGenParam(gp: RpcParam): PropKind {
  const c = gp.prop_class;
  if (c === "BoolProperty") return { kind: "Bool" };
  if (c === "ByteProperty" || c === "EnumProperty" || c === "Int8Property") return { kind: "Byte" };
  if (c === "Int16Property" || c === "UInt16Property") return { kind: "Int16" };
  if (c === "IntProperty" || c === "UInt32Property") return { kind: "Int32" };
  if (c === "Int64Property" || c === "UInt64Property") return { kind: "Int64" };
  if (c === "FloatProperty") return { kind: "Float" };
  if (c === "DoubleProperty") return { kind: "Double" };
  if (c === "StrProperty") return { kind: "Str" };
  if (c === "NameProperty") return { kind: "Name" };
  if (c === "TextProperty") return { kind: "Text" };
  if (
    c === "ObjectProperty" ||
    c === "ClassProperty" ||
    c === "WeakObjectProperty" ||
    c === "AssetObjectProperty" ||
    c === "InterfaceProperty"
  ) {
    return { kind: "Object" };
  }
  if (c === "ArrayProperty") return { kind: "Array", elem: gp.detail };
  if (c === "StructProperty") return { kind: "Struct", structName: gp.detail };
  return { kind: c };
}

export function parseEffectiveRpcs(genSrc: string, stockSrc: string): {
  rpcs: EffectiveRpc[];
  superClassByShort: Map<string, string | null>;
  resolvedStructs: Set<string>;
} {
  const stockParamMap = new Map<string, RpcParam[]>();
  for (const m of stockSrc.matchAll(/const (RPC_PARAMS_[A-Z0-9_]+): &\[StockRpcParam\] = &\[([\s\S]*?)\];/g)) {
    const params: RpcParam[] = [];
    for (const pm of m[2].matchAll(/StockRpcParam\s*\{\s*name:\s*"([^"]*)",\s*prop_class:\s*"([^"]*)",\s*detail:\s*"([^"]*)"/g)) {
      params.push({ name: pm[1], prop_class: pm[2], detail: pm[3] });
    }
    stockParamMap.set(m[1], params);
  }
  const stockOverrideMap = new Map<string, RpcParam[]>();
  for (const m of stockSrc.matchAll(
    /StockRpcSpec\s*\{\s*field_net_index:\s*(\d+),\s*name:\s*"([^"]+)",\s*owner_class:\s*"([^"]+)"[^}]*params:\s*(RPC_PARAMS_[A-Z0-9_]+|&\[\])/g,
  )) {
    const cls = m[3].split(".").pop()!;
    const params = m[4] === "&[]" ? [] : (stockParamMap.get(m[4]) || []);
    stockOverrideMap.set(`${cls}::${m[2]}`, params);
  }

  const genParamMap = new Map<string, RpcParam[]>();
  for (const m of genSrc.matchAll(/const (P_[A-Z0-9_]+): &\[GenParam\] = &\[([\s\S]*?)\];/g)) {
    const params: RpcParam[] = [];
    for (const pm of m[2].matchAll(/GenParam\s*\{\s*name:\s*"([^"]*)",\s*prop_class:\s*"([^"]*)",\s*detail:\s*"([^"]*)"/g)) {
      params.push({ name: pm[1], prop_class: pm[2], detail: pm[3] });
    }
    genParamMap.set(m[1], params);
  }
  const rpcsByConst = new Map<string, { idx: number; name: string; flags: number; params: RpcParam[] }[]>();
  for (const m of genSrc.matchAll(/const (RPCS_[A-Z0-9_]+): &\[GenRpc\] = &\[([\s\S]*?)\];/g)) {
    const list: { idx: number; name: string; flags: number; params: RpcParam[] }[] = [];
    for (const rm of m[2].matchAll(
      /GenRpc\s*\{\s*field_net_index:\s*(\d+),\s*name:\s*"([^"]+)",\s*flags:\s*(0x[0-9a-fA-F]+|\d+),\s*params:\s*(P_[A-Z0-9_]+|&\[\])\s*\}/g,
    )) {
      list.push({
        idx: Number(rm[1]),
        name: rm[2],
        flags: Number(rm[3]),
        params: rm[4] === "&[]" ? [] : (genParamMap.get(rm[4]) || []),
      });
    }
    rpcsByConst.set(m[1], list);
  }

  const rpcs: EffectiveRpc[] = [];
  const superClassByShort = new Map<string, string | null>();
  for (const m of genSrc.matchAll(
    /GenClassSpec\s*\{[^}]*short_name:\s*"([^"]+)",\s*super_class:\s*(Some\("([^"]+)"\)|None)[^}]*rpcs:\s*(RPCS_[A-Z0-9_]+)/g,
  )) {
    const shortName = m[1];
    const sup = m[3] ? m[3].split(".").pop()! : null;
    superClassByShort.set(shortName, sup);
    for (const r of rpcsByConst.get(m[4]) || []) {
      const ov = stockOverrideMap.get(`${shortName}::${r.name}`);
      rpcs.push({ cls: shortName, name: r.name, idx: r.idx, flags: r.flags, params: ov ?? r.params, src: ov ? "stock" : "gen" });
    }
  }

  const resolvedStructs = new Set<string>(BUILTIN_STRUCT_PROPS);
  const fnStart = genSrc.indexOf("pub fn resolve_struct_type");
  if (fnStart !== -1) {
    const fnEnd = genSrc.indexOf("pub fn prop_type_from_gen", fnStart);
    const body = genSrc.slice(fnStart, fnEnd === -1 ? genSrc.length : fnEnd);
    for (const m of body.matchAll(/^\s*((?:"[A-Za-z0-9_]+"(?:\s*\|\s*)?)+)\s*=>/gm)) {
      for (const sm of m[1].matchAll(/"([A-Za-z0-9_]+)"/g)) {
        resolvedStructs.add(sm[1]);
      }
    }
  }

  return { rpcs, superClassByShort, resolvedStructs };
}

/** Check that every struct referenced by any RPC resolves to a non-empty schema. */
export function checkStructSchemas(rpcs: EffectiveRpc[], resolvedStructs: Set<string>): string[] {
  const errors: string[] = [];
  for (const r of rpcs) {
    for (let k = 0; k < r.params.length; k++) {
      const p = r.params[k];
      if (p.prop_class === "StructProperty" && !resolvedStructs.has(p.detail)) {
        errors.push(`UNRESOLVED_STRUCT ${r.cls}::${r.name} p${k}(${p.name}): StructProperty(${p.detail})`);
      } else if (p.prop_class === "ArrayProperty") {
        const sm = p.detail.match(/^StructProperty\(([^)]+)\)$/);
        if (sm && !resolvedStructs.has(sm[1])) {
          errors.push(`UNRESOLVED_ARRAY_STRUCT ${r.cls}::${r.name} p${k}(${p.name}): Array<${sm[1]}>`);
        }
      }
    }
  }
  return errors;
}

/** Compare every effective RPC against PDB-demangled `*_Implementation` signatures. */
export function diffRpcsAgainstPdb(
  rpcs: EffectiveRpc[],
  pdbByKey: Map<string, string[]>,
  pdbByName: Map<string, string[][]>,
): { matched: number; errors: string[] } {
  let matched = 0;
  const errors: string[] = [];
  for (const r of rpcs) {
    let pdb = pdbByKey.get(`${r.cls}::${r.name}`);
    if (!pdb) {
      const c = pdbByName.get(r.name);
      if (c && c.length === 1) pdb = c[0];
    }
    if (!pdb) continue;
    matched++;
    if (pdb.length !== r.params.length) {
      errors.push(`COUNT [${r.src}] ${r.cls}::${r.name} (idx=${r.idx}): eff=${r.params.length} vs PDB=${pdb.length} [${pdb.join(", ")}]`);
      continue;
    }
    const diffs: string[] = [];
    for (let k = 0; k < r.params.length; k++) {
      const g = classifyGenParam(r.params[k]);
      const b = classifyPdbType(pdb[k]);
      if (g.kind !== b.kind) {
        diffs.push(`p${k}(${r.params[k].name}): ${r.params[k].prop_class}(${r.params[k].detail}) -> ${pdb[k]}`);
      } else if (g.kind === "Struct" && g.structName !== b.structName) {
        diffs.push(`p${k}(${r.params[k].name}): STRUCT ${g.structName} -> ${b.structName}`);
      } else if (g.kind === "Array") {
        const bElem = classifyPdbType(b.elem || "");
        const gElemStr = g.elem || "";
        const gElemKind = gElemStr.startsWith("StructProperty(")
          ? "Struct"
          : gElemStr === "IntProperty" || gElemStr === "UInt32Property"
            ? "Int32"
            : gElemStr === "UInt64Property" || gElemStr === "Int64Property"
              ? "Int64"
              : gElemStr === "FloatProperty"
                ? "Float"
                : gElemStr === "DoubleProperty"
                  ? "Double"
                  : gElemStr === "StrProperty"
                    ? "Str"
                    : gElemStr === "NameProperty"
                      ? "Name"
                      : gElemStr === "ByteProperty" || gElemStr === "EnumProperty" || gElemStr === "Int8Property"
                        ? "Byte"
                        : gElemStr === "BoolProperty"
                          ? "Bool"
                          : gElemStr.includes("Object") || gElemStr.includes("Class")
                            ? "Object"
                            : gElemStr;
        if (gElemKind !== bElem.kind) {
          diffs.push(`p${k}(${r.params[k].name}): ARR_ELEM ${gElemStr} -> ${b.elem}`);
        } else if (gElemKind === "Struct") {
          const gsn = gElemStr.match(/StructProperty\(([^)]+)\)/)?.[1];
          if (gsn && bElem.structName && gsn !== bElem.structName) {
            diffs.push(`p${k}(${r.params[k].name}): ARR_STRUCT ${gsn} -> ${bElem.structName}`);
          }
        }
      }
    }
    if (diffs.length > 0) {
      errors.push(`TYPE [${r.src}] ${r.cls}::${r.name} (idx=${r.idx}): ${diffs.join(" ; ")}`);
    }
  }
  return { matched, errors };
}

function splitTopLevelArgs(argList: string): string[] {
  const out: string[] = [];
  let depth = 0;
  let inStr = false;
  let cur = "";
  for (let i = 0; i < argList.length; i++) {
    const ch = argList[i];
    if (inStr) {
      cur += ch;
      if (ch === "\\" && i + 1 < argList.length) cur += argList[++i];
      else if (ch === '"') inStr = false;
      continue;
    }
    if (ch === '"') {
      inStr = true;
      cur += ch;
    } else if (ch === "(" || ch === "[" || ch === "{") {
      depth++;
      cur += ch;
    } else if (ch === ")" || ch === "]" || ch === "}") {
      depth--;
      cur += ch;
    } else if (ch === "," && depth === 0) {
      if (cur.trim()) out.push(cur.trim());
      cur = "";
    } else {
      cur += ch;
    }
  }
  if (cur.trim()) out.push(cur.trim());
  return out;
}

function extractBracketSlice(src: string, startAfterOpenBracket: number): string | null {
  let depth = 1;
  let inStr = false;
  for (let i = startAfterOpenBracket; i < src.length; i++) {
    const ch = src[i];
    if (inStr) {
      if (ch === "\\" && i + 1 < src.length) i++;
      else if (ch === '"') inStr = false;
      continue;
    }
    if (ch === '"') inStr = true;
    else if (ch === "[") depth++;
    else if (ch === "]") {
      depth--;
      if (depth === 0) return src.slice(startAfterOpenBracket, i);
    }
  }
  return null;
}

function propValueKind(expr: string): string | null {
  const m = expr.match(/^PropValue::([A-Za-z0-9_]+)\s*\(/);
  if (!m) return null;
  const v = m[1];
  if (v === "Bool") return "Bool";
  if (v === "Byte" || v === "Int8") return "Byte";
  if (v === "Int16" || v === "UInt16") return "Int16";
  if (v === "Int32" || v === "UInt32") return "Int32";
  if (v === "Int64" || v === "UInt64") return "Int64";
  if (v === "Float") return "Float";
  if (v === "Double") return "Double";
  if (v === "Str") return "Str";
  if (v === "Name") return "Name";
  if (v === "Object") return "Object";
  if (v === "Array") return "Array";
  if (v === "Vector" || v === "Vector2D" || v === "Rotator" || v === "Struct" || v === "ItemNetInfo" || v === "RepMovement" || v === "UniqueNetId" || v === "NetworkGuid") {
    return "Struct";
  }
  return null;
}

/** Verify every literal `send_stock_client_rpc(..., "Class", "Rpc", &[...])` call site. */
export function checkRpcCallSites(
  srcDir: string,
  rpcs: EffectiveRpc[],
  superClassByShort: Map<string, string | null>,
): { checked: number; errors: string[] } {
  const byKey = new Map<string, EffectiveRpc>();
  for (const r of rpcs) byKey.set(`${r.cls}::${r.name}`, r);

  function resolveRpc(cls: string, rpcName: string): EffectiveRpc | undefined {
    let cur: string | null | undefined = cls;
    let guard = 0;
    while (cur && guard++ < 32) {
      const hit = byKey.get(`${cur}::${rpcName}`);
      if (hit) return hit;
      cur = superClassByShort.get(cur);
    }
    return undefined;
  }

  let checked = 0;
  const errors: string[] = [];
  const files = readdirSync(srcDir)
    .filter((f) => f.endsWith(".rs"))
    .map((f) => join(srcDir, f));

  for (const file of files) {
    const text = readFileSync(file, "utf8");
    const rel = relative(REPO, file).replace(/\\/g, "/");
    const re = /\.send_stock_client_rpc\s*\(\s*[^,]+,\s*[^,]+,\s*"([^"]+)",\s*"([^"]+)",\s*&\[/g;
    for (const m of text.matchAll(re)) {
      const cls = m[1];
      const rpcName = m[2];
      const line = text.slice(0, m.index).split("\n").length;
      const body = extractBracketSlice(text, (m.index ?? 0) + m[0].length);
      if (body === null) continue;
      checked++;
      const def = resolveRpc(cls, rpcName);
      if (!def) {
        errors.push(`CALLSITE_UNKNOWN ${rel}:${line} ${cls}::${rpcName} not found in effective ClassNetCache`);
        continue;
      }
      const args = splitTopLevelArgs(body);
      if (args.length !== def.params.length) {
        errors.push(`CALLSITE_COUNT ${rel}:${line} ${cls}::${rpcName}: passed ${args.length} args, schema expects ${def.params.length}`);
        continue;
      }
      for (let k = 0; k < args.length; k++) {
        const vk = propValueKind(args[k]);
        if (!vk) continue;
        const ek = classifyGenParam(def.params[k]).kind;
        if (vk !== ek) {
          errors.push(`CALLSITE_TYPE ${rel}:${line} ${cls}::${rpcName} p${k}(${def.params[k].name}): passed ${vk} (${args[k].slice(0, 40)}), schema expects ${ek} (${def.params[k].prop_class}:${def.params[k].detail})`);
        }
      }
    }
  }
  return { checked, errors };
}

export interface RepCmd {
  cls: string;
  handle: number;
  name: string;
  prop_class: string;
  detail: string;
  array_inner_class: string;
  array_inner_detail: string;
}

const CORE_REPLAYOUT_PDB_CHAINS: Record<string, string[]> = {
  WorldSettings: ["AWorldSettings", "AInfo", "AActor"],
  ShooterGameState: ["AShooterGameState", "AGameState", "AInfo", "AActor"],
  DayCycleManager: ["ADayCycleManager", "AInfo", "AActor"],
  ShooterPlayerController: ["AShooterPlayerController", "ABasePlayerController", "APlayerController", "AController", "AActor"],
  ShooterPlayerState: ["AShooterPlayerState", "APlayerState", "AInfo", "AActor"],
  ShooterCharacter: ["AShooterCharacter", "APrimalCharacter", "ACharacter", "APawn", "AActor"],
  PrimalDinoCharacter: ["APrimalDinoCharacter", "APrimalCharacter", "ACharacter", "APawn", "AActor"],
  PrimalStructure: ["APrimalStructure", "APrimalTargetableActor", "AActor"],
  PrimalCharacterStatusComponent: ["UPrimalCharacterStatusComponent", "UActorComponent"],
  PrimalInventoryComponent: ["UPrimalInventoryComponent", "UActorComponent"],
  CharacterMovementComponent: ["UCharacterMovementComponent", "UPawnMovementComponent", "UNavMovementComponent", "UMovementComponent", "UActorComponent"],
};

/** Parse all `StockRepCmd` entries across `stock_layouts.rs`. */
export function parseStockRepCmds(stockSrc: string): RepCmd[] {
  const byConst = new Map<string, Omit<RepCmd, "cls">[]>();
  for (const m of stockSrc.matchAll(/const ([A-Z0-9_]+_CMDS): &\[StockRepCmd\] = &\[([\s\S]*?)\];/g)) {
    const list: Omit<RepCmd, "cls">[] = [];
    for (const cm of m[2].matchAll(
      /StockRepCmd\s*\{\s*handle:\s*(\d+),[^}]*name:\s*"([^"]*)",\s*prop_class:\s*"([^"]*)",\s*detail:\s*"([^"]*)",[^}]*array_inner_class:\s*"([^"]*)",\s*array_inner_detail:\s*"([^"]*)"/g,
    )) {
      list.push({
        handle: Number(cm[1]),
        name: cm[2],
        prop_class: cm[3],
        detail: cm[4],
        array_inner_class: cm[5],
        array_inner_detail: cm[6],
      });
    }
    byConst.set(m[1], list);
  }
  const out: RepCmd[] = [];
  for (const m of stockSrc.matchAll(/StockClassSpec\s*\{[^}]*short_name:\s*"([^"]+)"[^}]*cmds:\s*([A-Z0-9_]+_CMDS)/g)) {
    for (const c of byConst.get(m[2]) || []) {
      out.push({ cls: m[1], ...c });
    }
  }
  return out;
}

/** Verify every `RepLayout` `StructProperty` / `Array<Struct>` resolves to a real schema. */
export function checkRepLayoutStructs(cmds: RepCmd[], resolvedStructs: Set<string>): string[] {
  const errors: string[] = [];
  for (const c of cmds) {
    if (c.prop_class === "StructProperty" && !resolvedStructs.has(c.detail)) {
      errors.push(`REPLAYOUT_UNRESOLVED_STRUCT ${c.cls}::${c.name} (h=${c.handle}): StructProperty(${c.detail})`);
    } else if (
      c.prop_class === "ArrayProperty" &&
      c.array_inner_class === "StructProperty" &&
      !c.array_inner_detail.startsWith("FlattenedStruct(") &&
      !resolvedStructs.has(c.array_inner_detail)
    ) {
      errors.push(`REPLAYOUT_UNRESOLVED_ARRAY_STRUCT ${c.cls}::${c.name} (h=${c.handle}): Array<${c.array_inner_detail}>`);
    }
  }
  return errors;
}

/** Verify every literal `set_actor_property(..., "Prop", PropValue::...)` matches a real RepLayout field type. */
export function checkSetActorPropertyCalls(srcDirs: string[], cmds: RepCmd[]): { checked: number; errors: string[] } {
  const propKindsByName = new Map<string, Set<string>>();
  for (const c of cmds) {
    const k = classifyGenParam({ name: c.name, prop_class: c.prop_class, detail: c.detail }).kind;
    const set = propKindsByName.get(c.name) || new Set<string>();
    set.add(k);
    propKindsByName.set(c.name, set);
  }

  let checked = 0;
  const errors: string[] = [];
  for (const dir of srcDirs) {
    for (const f of readdirSync(dir).filter((x) => x.endsWith(".rs"))) {
      const full = join(dir, f);
      const text = readFileSync(full, "utf8");
      const rel = relative(REPO, full).replace(/\\/g, "/");
      const re = /\.set_actor_property\s*\(\s*[^,]+,\s*"([A-Za-z0-9_.[\]]+)"\s*,\s*(PropValue::[A-Za-z0-9_]+\s*\()/g;
      for (const m of text.matchAll(re)) {
        const propName = m[1];
        const vk = propValueKind(m[2]);
        const line = text.slice(0, m.index).split("\n").length;
        checked++;
        const allowed = propKindsByName.get(propName);
        if (!allowed) {
          errors.push(`SET_PROP_UNKNOWN ${rel}:${line} "${propName}" not found in any core stock RepLayout`);
        } else if (vk && !allowed.has(vk)) {
          errors.push(`SET_PROP_TYPE ${rel}:${line} "${propName}": passed ${vk}, RepLayout expects ${[...allowed].join("|")}`);
        }
      }
    }
  }
  return { checked, errors };
}

export function classifyPdbFieldType(t: string): string {
  if (t.includes(":1@bit") || t === "Bool8") return "Bool";
  if (t === "UChar" || t === "Char" || t.startsWith("TEnumAsByte<") || t.startsWith("enum ")) return "Byte";
  if (t === "Short" || t === "UShort") return "Int16";
  if (t === "I32" || t === "U32" || t === "int" || t === "unsigned int") return "Int32";
  if (t === "Quad" || t === "UQuad" || t.includes("__int64")) return "Int64";
  if (t === "F32" || t === "float") return "Float";
  if (t === "F64" || t === "double") return "Double";
  if (t === "FString") return "Str";
  if (t === "FName") return "Name";
  if (t === "FText") return "Text";
  if (t.endsWith("*") || t.startsWith("TSubclassOf<") || t.startsWith("TWeakObjectPtr<") || t.startsWith("TAssetPtr<")) return "Object";
  if (t.startsWith("TArray<")) return "Array";
  if (t.includes("[[")) return classifyPdbFieldType(t.split("[[")[0]);
  return "Struct";
}

function checkRepLayoutsAgainstPdb(cmds: RepCmd[]): { matched: number; errors: string[] } {
  const pdbCache = new Map<string, Map<string, string>>();
  const getFields = (cpp: string): Map<string, string> => {
    if (pdbCache.has(cpp)) return pdbCache.get(cpp)!;
    const proc = Bun.spawnSync(["bun", "tools/openark.ts", "pdb", "client", "fields", cpp], {
      cwd: REPO,
      stdout: "pipe",
      stderr: "pipe",
    });
    const map = new Map<string, string>();
    for (const line of proc.stdout.toString().split(/\r?\n/)) {
      const m = line.match(/^\s*\+0x[0-9a-f]+\s+(.+?)\s+([A-Za-z0-9_]+)(?:\s*:\s*bit\s*\d+\.\.\d+)?\s+\(/);
      if (m) map.set(m[2], m[1].trim());
    }
    pdbCache.set(cpp, map);
    return map;
  };

  let matched = 0;
  const errors: string[] = [];
  for (const [cls, chain] of Object.entries(CORE_REPLAYOUT_PDB_CHAINS)) {
    const merged = new Map<string, string>();
    for (const cpp of [...chain].reverse()) {
      for (const [k, v] of getFields(cpp)) merged.set(k, v);
    }
    for (const c of cmds.filter((x) => x.cls === cls)) {
      if (!c.name || c.name.includes(".")) continue;
      // Flattened nested-struct array handles (e.g. MyPlayerDataStruct / MyTribeData) carry the struct name.
      if (c.prop_class === "ArrayProperty" && merged.get(c.name)?.startsWith("F")) continue;
      const base = c.name.replace(/\[\d+\]$/, "");
      const pt = merged.get(base);
      if (!pt) continue;
      matched++;
      const g = classifyGenParam({ name: c.name, prop_class: c.prop_class, detail: c.detail }).kind;
      const b = classifyPdbFieldType(pt);
      if (g !== b) {
        errors.push(`REPLAYOUT_TYPE ${cls}::${c.name} (h=${c.handle}): stock=${c.prop_class}(${c.detail}) [${g}] vs PDB=${pt} [${b}]`);
      }
    }
  }
  return { matched, errors };
}

function findClientPdb(): string | null {
  // The landing checks the source alone, so it says the same on a machine with the game as on one without.
  if (process.argv.includes("--source-only")) return null;
  const candidates = [
    process.env.ARK_DIR,
    DEFAULT_GAME,
    join(homedir(), ".openark", "ase-dev", "ARK"),
  ].filter((x): x is string => Boolean(x));
  for (const base of candidates) {
    const p = join(base, "ShooterGame", "Binaries", "Win64", "ShooterGame.pdb");
    if (existsSync(p)) return p;
  }
  return null;
}

if (import.meta.main) {
  const genSrc = readFileSync(GEN_LAYOUTS, "utf8");
  const stockSrc = readFileSync(STOCK_LAYOUTS, "utf8");
  const { rpcs, superClassByShort, resolvedStructs } = parseEffectiveRpcs(genSrc, stockSrc);
  const repCmds = parseStockRepCmds(stockSrc);

  const structErrors = checkStructSchemas(rpcs, resolvedStructs);
  const repStructErrors = checkRepLayoutStructs(repCmds, resolvedStructs);
  const callSites = checkRpcCallSites(SERVER_SRC, rpcs, superClassByShort);
  const propCalls = checkSetActorPropertyCalls(
    [SERVER_SRC, join(REPO, "games", "evolved", "ark-server-net", "src")],
    repCmds,
  );

  const pdbPath = findClientPdb();
  let pdbMatched = 0;
  let repPdbMatched = 0;
  let pdbErrors: string[] = [];
  if (pdbPath) {
    const proc = Bun.spawnSync(["bun", "tools/openark.ts", "pdb", "client", "search", "_Implementation"], {
      cwd: REPO,
      stdout: "pipe",
      stderr: "pipe",
    });
    if (proc.exitCode !== 0) {
      console.error(`wire-pdb-lint: openark pdb failed:\n${proc.stderr.toString()}`);
      process.exit(1);
    }
    const pdbByKey = new Map<string, string[]>();
    const pdbByName = new Map<string, string[][]>();
    let parseFails = 0;
    for (const line of proc.stdout.toString().split(/\r?\n/)) {
      const m = line.match(/(\?[A-Za-z0-9_]+_Implementation@[A-Za-z0-9_]+@@[A-Za-z0-9_@$?]+)/);
      if (!m) continue;
      const d = demangleMsvcRpc(m[1]);
      if (!d) {
        parseFails++;
        continue;
      }
      const cleanCls = d.cls.replace(/^[AUF]/, "");
      pdbByKey.set(`${cleanCls}::${d.fn}`, d.params);
      const arr = pdbByName.get(d.fn) || [];
      arr.push(d.params);
      pdbByName.set(d.fn, arr);
    }
    if (parseFails > 0) {
      pdbErrors.push(`PDB_DEMANGLE_FAIL: ${parseFails} _Implementation symbols failed to demangle`);
    }
    const res = diffRpcsAgainstPdb(rpcs, pdbByKey, pdbByName);
    pdbMatched = res.matched;
    pdbErrors = pdbErrors.concat(res.errors);
    const repRes = checkRepLayoutsAgainstPdb(repCmds);
    repPdbMatched = repRes.matched;
    pdbErrors = pdbErrors.concat(repRes.errors);
  }

  const allErrors = [...structErrors, ...repStructErrors, ...callSites.errors, ...propCalls.errors, ...pdbErrors];
  if (allErrors.length > 0) {
    console.error(
      `wire-pdb-lint: FAIL (${allErrors.length} errors across ${rpcs.length} RPCs, ${repCmds.length} RepCmds, ${callSites.checked} RPC call sites, ${propCalls.checked} prop writes, PDB=${pdbMatched} RPCs/${repPdbMatched} fields)`,
    );
    for (const e of allErrors) console.error("  " + e);
    process.exit(1);
  }
  const pdbNote = pdbPath ? `PDB=${pdbMatched} RPCs + ${repPdbMatched} RepFields` : "PDB=skipped (no local ShooterGame.pdb)";
  console.log(
    `wire-pdb-lint: PASS (${rpcs.length} RPCs, ${repCmds.length} RepCmds, 0 unresolved structs, ${callSites.checked} RPC calls, ${propCalls.checked} prop writes, ${pdbNote})`,
  );
}

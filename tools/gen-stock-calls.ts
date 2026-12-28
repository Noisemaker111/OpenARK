#!/usr/bin/env bun
// Writes blood-ark-server/stock_calls.blood: every networked call of ARK's own classes, with its field index, flags and
// parameters, and the fields of every struct those carry.
//   bun tools/gen-stock-calls.ts
// The calls come from the table a running stock server built (games/evolved/ark-server-net/src/gen_layouts.rs). A struct's
// fields come from ARK's own registration code, put in the order FRepLayout::InitFromProperty_r puts them (by offset).
import { readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { fastBin, fastImage, fetchBoxEngine } from "./pdb-fast.ts";
import { wholeCode } from "./whole-code.ts";

const repo = resolve(import.meta.dir, "..");
const table = readFileSync(join(repo, "games/evolved/ark-server-net/src/gen_layouts.rs"), "utf8");
if (!wholeCode("server")) process.exit(1);
const code = join(homedir(), ".cache/openark/decompiled/server");
if (!fastImage("server") && !fetchBoxEngine()) throw new Error("ARK's server program is not here");
const pdb = fastImage("server")!.pdb, bin = fastBin()!;

// ---- ARK's registrations ----
const places = new Map<string, { file: string; line: number; lines: number }>();
const packs = new Set<string>();
for (const row of readFileSync(join(code, "index.tsv"), "utf8").split("\n")) {
  const [name, , file, line, lines] = row.split("\t");
  if (!name || !file) continue;
  if (/^Z_Construct_U(ScriptStruct|Enum|Function)_/.test(name)) places.set(name, { file, line: Number(line), lines: Number(lines) });
  // A struct with its own NetSerialize is sent whole by it (STRUCT_NetSerializeNative).
  const own = /^F(\w+)::NetSerialize$/.exec(name);
  if (own) packs.add(own[1]!);
}
const files = new Map<string, string[]>();
function body(name: string): string {
  const at = places.get(name);
  if (!at) throw new Error(`ARK registers no ${name}`);
  let lines = files.get(at.file);
  if (!lines) files.set(at.file, (lines = readFileSync(join(code, at.file), "utf8").split("\n")));
  return lines.slice(at.line - 1, at.line - 1 + at.lines).join("\n");
}
const registrationOf = (struct: string) => [...places.keys()].find((k) => k === `Z_Construct_UScriptStruct_F${struct}` || (k.startsWith("Z_Construct_UScriptStruct_") && k.endsWith(`_F${struct}`)));

/** Where each member lies and how many there are, bases included. */
function members(struct: string): Map<string, { at: number; count: number }> {
  const out = new Map<string, { at: number; count: number }>();
  const text = String(Bun.spawnSync([bin, "struct", pdb, `F${struct}`]).stdout);
  for (const line of text.split("\n")) {
    const m = /^\s+0x([0-9a-f]+)(?:\.(\d+))?\s+\+0x[0-9a-f]+\s+.*?(\w+)(?:\[(\d+)\])?(?: : \d+)?;$/.exec(line);
    if (m) out.set(m[3]!, { at: parseInt(m[1]!, 16) + Number(m[2] ?? 0) / 64, count: Number(m[4] ?? 1) });
  }
  return out;
}

const plain: Record<string, string> = {
  Bool: "Bool", Int8: "Int8", Int16: "Int16", Int: "Int32", Int64: "Int64", UInt16: "UInt16", UInt32: "UInt32", UInt64: "UInt64",
  Float: "Float", Double: "Double", Name: "Name", Str: "Str", Object: "Object", Class: "Object", WeakObject: "Object", LazyObject: "Object",
};
/** Structs our codec has a wire form of its own for. */
const whole: Record<string, string> = {
  Vector: "Vector", Vector2D: "Vector2D", Vector_NetQuantize: "VectorWhole", Vector_NetQuantize10: "VectorTenth", Vector_NetQuantize100: "VectorHundredth",
  Vector_NetQuantizeNormal: "VectorNormal", Rotator: "RotatorShort", Rotator_NetQuantize: "RotatorBytes", Rotator_NetQuantizeSmartPitch: "RotatorSmartPitch",
  RepMovement: "RepMovement", UniqueNetIdRepl: "UniqueNetId", NetworkGUID: "NetworkGuid",
};
/** Structs other code of ours already builds by these names. */
const kinds: Record<string, string> = {
  ItemNetID: "ItemNetId", ItemNetInfo: "ItemNetInfo", Guid: "GuidStruct", ViewTargetTransitionParams: "ViewTargetTransitionParams", LinearColor: "LinearColor",
  HitResult: "HitResult", ChatMessage: "ChatMessage", TribeGovernment: "TribeGovernment", TribeRankGroup: "TribeRankGroup", TribeAlliance: "TribeAlliance", TribeWar: "TribeWar",
  DinoOrderGroup: "DinoOrderGroup", DinoOrderID: "DinoOrderId", ServerCustomFolder: "ServerCustomFolder", ItemCraftQueueEntry: "ItemCraftQueueEntry",
  SpawnPointInfo: "SpawnPointInfo", TamingDinoInfo: "TamingDinoInfo", ArkTributePlayerData: "ArkTributePlayerData", ArkTributePlayerDataListing: "ArkPlayerListing",
  ARKTributeDino: "ArkTributeDino", ARKTributeDinoListing: "ArkDinoListing", PrimalPlayerCharacterConfigStructReplicated: "PlayerCharacterConfig",
  DinoAncestorsEntry: "DinoAncestorsEntry", HitMarkerSettings: "HitMarkerSettings", NetExecParams: "NetExecParamsNative", BPNetExecParams: "NetExecParams",
};

/** Structs that pack themselves in a way plain fields can say, read from each one's NetSerialize. */
const packed: Record<string, string> = {
  // The scalar part is not sent: it is the root of what the three leave of 1.
  Quat: "X:Float Y:Float Z:Float",
  Plane: "X:Int16 Y:Int16 Z:Int16 W:Int16",
  CraftingResourceRequirement: "BaseResourceRequirement:PackedFloat ResourceItemType:PackedObject bCraftingRequireExactResourceType:BoolWord",
};

const structs = new Map<string, string>();
const notRead: string[] = [];

function enumType(name: string): string {
  const key = [...places.keys()].find((k) => k.startsWith("Z_Construct_UEnum_") && k.endsWith(`_${name}`));
  if (!key) throw new Error(`ARK registers no enum ${name}`);
  // Its last name, the MAX one, counts: the dump of a running server says so (ETravelType 4).
  const names = new Set([...body(key).matchAll(/L"([\w:]+)"/g)].map((m) => m[1]!));
  names.delete(name);
  names.delete("Enum");
  return `Enum${names.size}`;
}

function structType(name: string): string {
  if (whole[name]) return whole[name]!;
  if (kinds[name]) return `@${kinds[name]}`;
  if (packed[name]) { structs.set(name, packed[name]!); return `@${name}`; }
  if (packs.has(name)) throw new Error(`F${name} packs itself (F${name}::NetSerialize) and our codec cannot`);
  if (!structs.has(name)) {
    structs.set(name, "");
    try { structs.set(name, fieldsOf(name)); } catch (e) { structs.delete(name); throw e; }
  }
  return `@${name}`;
}

interface Field { name: string; type: string; skipped: boolean }
/** The properties one registration makes, in the order it makes them (last declared first). */
function madeIn(owner: string, text: string, marks: RegExpMatchArray[], ofStruct: boolean): Field[] {
  const out: Field[] = [];
  for (let i = 1; i < marks.length; i++) {
    const part = text.slice(marks[i]!.index, marks[i + 1]?.index ?? text.length);
    const name = marks[i]![1]!;
    // The constructor is called, or built in place after the object is allocated by its class.
    const kind = /U(\w+)Property::(?:U\1Property\s*\(|operator_new)/.exec(part)?.[1] ?? /L"(\w+)Property"/.exec(part)?.[1] ?? /\(U(\w+)Property \*\)\s*StaticAllocateObject/.exec(part)?.[1];
    const how = /Property(?:_\w+)?(?:<[^;()]*>)?\s*\(\s*\w+,\s*[&\w]+,\s*[\w.]+,\s*([^;]*)\)\s*;/.exec(part);
    // Only a struct's member can be left unsent, so a parameter built in place needs no more than its class.
    if (!kind || (!how && ofStruct)) throw new Error(`${owner}::${name}: no property is made`);
    // FRepLayout passes over CPF_RepSkip.
    const skipped = ofStruct && how![1]!.split(",").some((a) => /^0x[0-9a-f]+$/.test(a.trim()) && ((BigInt(a.trim()) >> 31n) & 1n) === 1n);
    let type: string;
    if (kind === "Array") type = "[]";
    else if (kind === "Struct") type = structType(/Z_Construct_UScriptStruct_\w*?F([A-Z]\w+)\s*\(\)/.exec(part)![1]!.replace(/^.*_F(?=[A-Z])/, ""));
    else if (kind === "Byte") {
      const e = /Z_Construct_UEnum_\w*?_(E\w+)\(\)/.exec(part);
      type = e ? enumType(e[1]!) : "Byte";
    } else if (plain[kind]) type = plain[kind]!;
    else throw new Error(`${owner}::${name} is a U${kind}Property, which our codec does not write`);
    const last = out.at(-1);
    if (last && last.name === name && last.type === "[]") last.type = `[${type}]`;
    else out.push({ name, type, skipped });
  }
  if (out.some((f) => f.type === "[]")) throw new Error(`${owner} has an array whose element is not registered next to it`);
  return out;
}
const marksOf = (text: string) => [...text.matchAll(/FName::(?:FName|Init)\([^;]*?L"(\w+)"/g)];

function registered(struct: string): Field[] {
  const key = registrationOf(struct);
  if (!key) throw new Error(`ARK registers no struct F${struct}`);
  const text = body(key), marks = marksOf(text);
  const base = /= Z_Construct_UScriptStruct_\w*?F(\w+)\(\);/.exec(text.slice(marks[0]!.index, marks[1]?.index));
  return [...(base ? registered(base[1]!) : []), ...madeIn(`F${struct}`, text, marks, true).filter((f) => !f.skipped)];
}

/** A call's flags and parameters as ARK registers it; nothing for one only a Blueprint has. */
function registeredCall(cls: string, name: string): { flags: number; params: string } | undefined {
  const key = [`A${cls}`, `U${cls}`].map((c) => `Z_Construct_UFunction_${c}_${name}`).find((k) => places.has(k));
  if (!key) return;
  const text = body(key);
  const flags = /UFunction::UFunction\s*\(([^;]*)\)\s*;/.exec(text)?.[1]?.split(",").at(-3)?.trim() ?? /->FunctionFlags = (\w+)/.exec(text)?.[1];
  if (!flags) throw new Error("its flags are not found");
  const fields = madeIn(name, text, marksOf(text), false).filter((f) => f.name !== "ReturnValue");
  return { flags: Number(flags), params: fields.reverse().map((f) => `${f.name}:${f.type}`).join(" ") };
}

function fieldsOf(struct: string): string {
  const where = members(struct);
  const fields = registered(struct).map((f) => ({ ...f, ...(where.get(f.name) ?? (() => { throw new Error(`F${struct}::${f.name} has no place`); })()) }));
  fields.sort((a, b) => a.at - b.at);
  return fields.flatMap((f) => Array.from({ length: f.count }, () => `${f.name}:${f.type}`)).join(" ");
}

function paramType(cls: string, detail: string): string {
  const kind = cls.replace(/Property$/, "");
  if (kind === "Array") {
    const m = /^(\w+?)(?:\((\w+)\))?$/.exec(detail)!;
    return `[${paramType(m[1]!, m[2] ?? "-")}]`;
  }
  if (kind === "Struct") return structType(detail === "ExecParams" ? "NetExecParams" : detail);
  if (kind === "Byte") return detail === "-" ? "Byte" : `Enum${detail.split(":")[0]}`;
  if (plain[kind]) return plain[kind]!;
  throw new Error(`a ${cls} parameter, which our codec does not write`);
}

// ---- the calls ----
const params = new Map<string, { name: string; cls: string; detail: string }[]>();
for (const m of table.matchAll(/^const (P_\w+): &\[GenParam\] = &\[\n([\s\S]*?)^\];/gm))
  params.set(m[1]!, [...m[2]!.matchAll(/GenParam \{ name: "([^"]*)", prop_class: "(\w+)", detail: "([^"]*)"/g)].map((p) => ({ name: p[1]!, cls: p[2]!, detail: p[3]! })));
const calls = new Map<string, string[]>();
const owners = new Map([...table.matchAll(/short_name: "(\w+)"[^}]*?rpcs: (RPCS_\w+)/g)].map((m) => [m[2]!, m[1]!]));
const byDump: string[] = [], flagged: string[] = [];
for (const m of table.matchAll(/^const (RPCS_\w+): &\[GenRpc\] = &\[\n([\s\S]*?)^\];/gm)) {
  const rows: string[] = [];
  for (const r of m[2]!.matchAll(/GenRpc \{ field_net_index: (\d+), name: "(\w+)", flags: 0x([0-9a-f]+), params: (&\[\]|P_\w+) \}/g)) {
    try {
      const own = registeredCall(owners.get(m[1]!)!, r[2]!);
      const list = own?.params ?? (params.get(r[4]!) ?? []).map((p) => `${p.name}:${paramType(p.cls, p.detail)}`).join(" ");
      if (!own) byDump.push(`${owners.get(m[1]!)}::${r[2]}`);
      // FUNC_Native and the like are the linker's to add; the dump has the flags as they run.
      if (own && ((own.flags ^ parseInt(r[3]!, 16)) & 0x81204040) !== 0) flagged.push(`${r[2]}: registered 0x${own.flags.toString(16)}, dumped 0x${r[3]}`);
      const flags = own ? own.flags >>> 0 : parseInt(r[3]!, 16);
      rows.push(`    c.add_rpc(${r[1]}u32, "${r[2]}", 0x${flags.toString(16).toUpperCase().padStart(8, "0")}u32, stock_params("${list}"))`);
    } catch (e) { notRead.push(`${m[1]!.slice(5)}::${r[2]}: ${(e as Error).message}`); }
  }
  calls.set(m[1]!, rows);
}
const classes = [...table.matchAll(/GenClassSpec \{ class_path: "([^"]+)", short_name: "(\w+)", super_class: (?:Some\("([^"]+)"\)|None), fields_base: (\d+), field_count: \d+, max_field_index: (\d+), rpcs: (\w+)/g)]
  .map((m) => ({ path: m[1]!, name: m[2]!, base: m[3], first: Number(m[4]), max: Number(m[5]), rows: calls.get(m[6]!) ?? [] }));
const fn = (name: string) => `add_${name.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase()}_calls`;
const used = classes.filter((c) => c.rows.length > 0);
const lineage = (c: (typeof classes)[number]): (typeof classes)[number][] => {
  const up = classes.find((x) => x.path === c.base);
  return [...(up ? lineage(up) : []), c];
};

const out: string[] = [
  "/// Every networked call of ARK's own classes, as a running stock server numbers them, and the structs they carry.",
  "/// Written by `bun tools/gen-stock-calls.ts` from ARK's own tables and registrations: change that, not this.",
  "namespace blood_ark_server",
  "",
  "/// The fields of a struct parameter, in wire order.",
  "/// @derived ShooterGameServer.pdb FRepLayout::InitFromProperty_r (0x02665590) by offset, each struct's Z_Construct_UScriptStruct",
  "pub fn listed_struct_fields(index: u32) -> str {",
  "    match index {",
  ...[...structs].map(([name, f], i) => `        ${i}u32 => "${f}" // F${name}`),
  "        _ => \"\"",
  "    }",
  "}",
  "",
  "/// The number `listed_struct_fields` knows a struct by.",
  "/// @derived ShooterGameServer.pdb UScriptStruct names",
  "pub fn listed_struct_index(name: str) -> Option<u32> {",
  "    match name {",
  ...[...structs.keys()].map((name, i) => `        "${name}" => .Some(${i}u32)`),
  "        _ => .None",
  "    }",
  "}",
  "",
  "/// Every call a class has of its own and from its parents.",
  "/// @derived ShooterGameServer.pdb FClassNetCacheMgr::GetClassNetCache (0x01f87200)",
  "pub fn add_listed_calls(mut c: ClassNetCache, class_name: str) {",
  ...classes.filter((c) => lineage(c).some((x) => x.rows.length > 0)).map((c) => `    if class_name == "${c.name}" { ${lineage(c).filter((x) => x.rows.length > 0).map((x) => `${fn(x.name)}(mut c)`).join("; ")} }`),
  "}",
  "",
  "/// The first index past a class's own fields, which sets how many bits a call's index takes.",
  "/// @derived ShooterGameServer.pdb FClassNetCacheMgr::GetClassNetCache (0x01f87200) FieldsBase, field count",
  "pub fn listed_field_range(class_name: str) -> Option<(u32, u32)> {",
  "    match class_name {",
  ...classes.map((c) => `        "${c.name}" => .Some((${c.first}u32, ${c.max}u32))`),
  "        _ => .None",
  "    }",
  "}",
];
for (const c of used) out.push("", `/// @derived ShooterGameServer.pdb FClassNetCacheMgr::GetClassNetCache (0x01f87200) ${c.path}`, `fn ${fn(c.name)}(mut c: ClassNetCache) {`, ...c.rows, "}");
writeFileSync(join(repo, "blood-ark-server/stock_calls.blood"), `${out.join("\n")}\n`);
console.log(`${used.reduce((n, c) => n + c.rows.length, 0)} calls of ${used.length} classes, ${structs.size} structs`);
if (byDump.length) console.log(`only a Blueprint's or not registered, taken from the dump: ${byDump.join(" ")}`);
for (const line of flagged) console.log(`its direction differs: ${line}`);
for (const line of notRead) console.log(`left out: ${line}`);

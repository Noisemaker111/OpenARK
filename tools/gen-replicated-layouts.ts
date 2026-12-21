#!/usr/bin/env bun
// gen-replicated-layouts.ts — generates ark-server-net/src/gen_replicated_classes.rs
// from local openark-engine ground truth (ShooterGameServer PDB types + decompiled
// GetLifetimeReplicatedProps). Never copies raw C++ into the public repo.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { homedir } from "node:os";

const REPO = resolve(import.meta.dir, "..");
const GEN_LAYOUTS = join(REPO, "games", "evolved", "ark-server-net", "src", "gen_layouts.rs");
const STOCK_LAYOUTS = join(REPO, "games", "evolved", "ark-server-net", "src", "stock_layouts.rs");
const OUT_FILE = join(REPO, "games", "evolved", "ark-server-net", "src", "gen_replicated_classes.rs");

function findEngine(): string {
  const candidates = [
    process.env.OPENARK_ENGINE,
    join(homedir(), "Projects", "openark-engine"),
    resolve(REPO, "..", "openark-engine"),
  ].filter((x): x is string => Boolean(x));
  for (const c of candidates) if (existsSync(join(c, "decompile", "server", "index.tsv"))) return c;
  throw new Error(`openark-engine not found (set OPENARK_ENGINE); tried ${candidates.join(", ")}`);
}
const ENGINE = findEngine();
const DECOMPILE = join(ENGINE, "decompile", "server");
const TYPES = join(ENGINE, "map", "server", "src", "types");
const ENUMS_FILE = join(ENGINE, "map", "server", "src", "enums.rs");

interface PdbField { name: string; cppType: string; arrayDim: number; bitfield: boolean; size: number; }
interface TypeModule { cppName: string; shortName: string; classPath: string; superCpp: string | null; superShort: string | null; fields: Map<string, PdbField>; doc: string; }
interface GlrpProp { name: string; condition: number; }

const typeFileCache = new Map<string, string[]>();
function readTypeFile(firstLetter: string): string[] {
  const f = firstLetter.toLowerCase() + ".rs";
  let lines = typeFileCache.get(f);
  if (!lines) {
    lines = readFileSync(join(TYPES, f), "utf8").split(/\r?\n/);
    typeFileCache.set(f, lines);
  }
  return lines;
}
function stripPrefix(cpp: string): string { return cpp.replace(/^[AU]/, ""); }

const typeModuleCache = new Map<string, TypeModule | null>();
function tryParseTypeModule(cppName: string): TypeModule | null {
  if (typeModuleCache.has(cppName)) return typeModuleCache.get(cppName)!;
  try {
    const m = parseTypeModule(cppName);
    typeModuleCache.set(cppName, m);
    return m;
  } catch {
    typeModuleCache.set(cppName, null);
    return null;
  }
}
function findTypeModuleByShort(shortName: string): TypeModule | null {
  for (const prefix of ["A", "U"]) {
    const m = tryParseTypeModule(prefix + shortName);
    if (m) return m;
  }
  return null;
}
function resolveFieldModule(types: TypeModule, fieldName: string): { owner: TypeModule; field: PdbField } | null {
  let cur: TypeModule | null = types;
  let guard = 0;
  while (cur && guard++ < 64) {
    const f = cur.fields.get(fieldName);
    if (f) return { owner: cur, field: f };
    // walk the types superclass chain (parseTypeModule records super C++ name)
    const parent: TypeModule | null = cur.superCpp ? tryParseTypeModule(cur.superCpp) : null;
    if (!parent || parent.cppName === cur.cppName) break;
    cur = parent;
  }
  return null;
}

function parseTypeModule(cppName: string): TypeModule {
  const lines = readTypeFile(cppName[0] ?? "u");
  const docRe = new RegExp("^/// `" + cppName + "` \\(0x[0-9a-f]+ bytes\\)(.*)$");
  let start = -1;
  let doc = "";
  for (let i = 0; i < lines.length; i++) {
    if (lines[i]!.startsWith("/// `" + cppName + "` (")) {
      const m = docRe.exec(lines[i]!);
      if (m && (lines[i + 1] ?? "") === `pub mod ${cppName} {`) {
        start = i;
        doc = m[1] ?? "";
        break;
      }
    }
  }
  if (start < 0) throw new Error(`types module ${cppName} not found`);
  // top-level block ends at next line starting "/// `" or "pub mod " at col 0
  let end = lines.length;
  for (let i = start + 2; i < lines.length; i++) {
    const l = lines[i]!;
    if (l.startsWith("/// `") || l.startsWith("pub mod ")) { end = i; break; }
  }
  let classPath = "";
  const fields = new Map<string, PdbField>();
  const bitRe = /^    \/\/\/ `([^`]+)` bit \d+ \(\d+ bits\) of the field at \+0x[0-9a-f]+(?:, (\d+) bytes)?/;
  const normRe = /^    \/\/\/ `([^`]+)` at \+0x([0-9a-f]+), (\d+) bytes/;
  for (let i = start + 1; i < end; i++) {
    const l = lines[i]!;
    if (!classPath) {
      const pm = /\/Script\/[A-Za-z0-9_]+\.[A-Za-z0-9_]+/.exec(l);
      if (pm) classPath = pm[0];
    }
    if (l.startsWith("    /// Linux server")) break;
    let inner: string | null = null;
    let size = 0;
    let bm = bitRe.exec(l);
    if (bm) { inner = bm[1]!; size = Number(bm[2]); }
    else {
      const nm = normRe.exec(l);
      if (nm) { inner = nm[1]!; size = Number(nm[3]); }
    }
    if (inner === null) continue;
    let bitfield = false;
    let fieldName = "";
    let typeAndDim = "";
    const bitInner = /^(.+):(\d+)@bit(\d+) ([A-Za-z0-9_]+)$/.exec(inner);
    if (bm && bitInner) {
      bitfield = true;
      fieldName = bitInner[4]!;
      typeAndDim = bitInner[1]!;
    } else {
      const sp = inner.lastIndexOf(" ");
      if (sp < 0) continue;
      typeAndDim = inner.slice(0, sp).trim();
      fieldName = inner.slice(sp + 1).trim();
    }
    let arrayDim = 1;
    const arr = /^(.*?)\[\[(\d+)\]\]$/.exec(typeAndDim);
    if (arr) { typeAndDim = arr[1]!.trim(); arrayDim = Number(arr[2]); }
    if (fields.has(fieldName)) continue;
    fields.set(fieldName, { name: fieldName, cppType: typeAndDim, arrayDim, bitfield, size });
  }
  // parse superclass from doc: first base "AFoo at 0x0" or "AFoo at 0x0, IBar..."
  let superCpp: string | null = null;
  const dm = /^:\s*([AU][A-Za-z0-9_]+)\s+at\s+0x0/.exec(doc);
  if (dm) superCpp = dm[1]!;
  return {
    cppName,
    shortName: stripPrefix(cppName),
    classPath: classPath || `/Script/${cppName.startsWith("U") ? "Engine" : "ShooterGame"}.${stripPrefix(cppName)}`,
    superCpp,
    superShort: superCpp ? stripPrefix(superCpp) : null,
    fields,
    doc,
  };
}

// Parse enums.rs module constant counts (enum max values).
function parseEnumCounts(): Map<string, number> {
  const text = readFileSync(ENUMS_FILE, "utf8");
  const map = new Map<string, number>();
  let cur: string | null = null;
  let count = 0;
  for (const line of text.split(/\r?\n/)) {
    if (line.startsWith("pub mod ") && line.endsWith(" {")) {
      if (cur) map.set(cur, count);
      cur = line.slice("pub mod ".length, -2).trim();
      count = 0;
    } else if (cur && line.startsWith("}")) {
      map.set(cur, count);
      cur = null;
      count = 0;
    } else if (cur && line.trimStart().startsWith("pub const ")) {
      count++;
    }
  }
  if (cur) map.set(cur, count);
  return map;
}
const enumCounts = parseEnumCounts();
function enumDetail(typeName: string): { propClass: string; detail: string } {
  const base = typeName.replace(/^TEnumAsByte\s*<|>$/g, "").replace(/^enum\s+/, "").replace(/::Type$/, "").replace(/_Type$/, "");
  const n = enumCounts.get(base) ?? enumCounts.get(base + "_Type");
  if (n && n > 1) return { propClass: "ByteProperty", detail: `${n}:${base}` };
  return { propClass: "ByteProperty", detail: "-" };
}

function firstTemplateArg(t: string): string {
  const open = t.indexOf("<");
  if (open < 0) return t;
  let depth = 0;
  for (let i = open; i < t.length; i++) {
    const c = t[i]!;
    if (c === "<") depth++;
    else if (c === ">") {
      depth--;
      if (depth === 0) return t.slice(open + 1, i).trim();
    } else if (c === "," && depth === 1) return t.slice(open + 1, i).trim();
  }
  return t.slice(open + 1).replace(/>\s*$/, "").trim();
}

function mapCppType(rawType: string, fieldName: string): { propClass: string; detail: string } {
  const t = rawType.trim();
  if (/^TArray\s*</.test(t)) {
    const inner = firstTemplateArg(t);
    const im = mapCppType(inner, `${fieldName}[]`);
    let d: string;
    if (im.propClass === "StructProperty") d = `StructProperty(${im.detail})`;
    else if (im.propClass === "ByteProperty" && im.detail !== "-") d = "ByteProperty";
    else d = im.propClass;
    return { propClass: "ArrayProperty", detail: d };
  }
  if (/^TSubclassOf\s*</.test(t)) return { propClass: "ClassProperty", detail: "-" };
  if (/^TWeakObjectPtr\s*</.test(t)) return { propClass: "WeakObjectProperty", detail: "-" };
  if (/^TSoftObjectPtr\s*</.test(t)) return { propClass: "SoftObjectProperty", detail: "-" };
  if (t.endsWith("*")) return { propClass: "ObjectProperty", detail: "-" };
  if (t === "Bool8" || t === "bool") return { propClass: "BoolProperty", detail: "-" };
  if (t === "I8" || t === "Char" || t === "Int8" || t === "signed char") return { propClass: "Int8Property", detail: "-" };
  if (t === "UChar" || t === "uint8" || t === "unsigned char") return { propClass: "ByteProperty", detail: "-" };
  if (t === "I16" || t === "Short" || t === "Int16" || t === "short") return { propClass: "Int16Property", detail: "-" };
  if (t === "UShort" || t === "UInt16" || t === "unsigned short") return { propClass: "UInt16Property", detail: "-" };
  if (t === "I32" || t === "int" || t === "Int32") return { propClass: "IntProperty", detail: "-" };
  if (t === "U32" || t === "unsigned int" || t === "UInt32" || t === "unsigned") return { propClass: "UInt32Property", detail: "-" };
  if (t === "I64" || t === "Int64" || t === "long long") return { propClass: "Int64Property", detail: "-" };
  if (t === "U64" || t === "UInt64" || t === "UQuad" || t === "unsigned long long" || t === "ULong") return { propClass: "UInt64Property", detail: "-" };
  if (t === "F32" || t === "float") return { propClass: "FloatProperty", detail: "-" };
  if (t === "F64" || t === "double") return { propClass: "DoubleProperty", detail: "-" };
  if (t === "FString") return { propClass: "StrProperty", detail: "-" };
  if (t === "FText" || t === "Text") return { propClass: "TextProperty", detail: "-" };
  if (t === "FName") return { propClass: "NameProperty", detail: "-" };
  if (t.startsWith("TEnumAsByte")) return enumDetail(t);
  if (t.startsWith("E") && (enumCounts.has(t) || enumCounts.has(t.replace(/::Type$/, "") + "_Type") || enumCounts.has(t.replace(/::Type$/, "")))) return enumDetail(t);
  if (t.startsWith("F")) {
    let detail = t.slice(1);
    if (detail === "Vector" || detail.startsWith("Vector_") || detail === "Vector2D") {
      if (detail === "Vector") return { propClass: "StructProperty", detail: "Vector" };
      if (detail === "Vector2D") return { propClass: "StructProperty", detail: "Vector2D" };
      // FVector_NetQuantize* -> Vector_NetQuantize* (strip F only)
      return { propClass: "StructProperty", detail };
    }
    if (detail.startsWith("Rotator")) return { propClass: "StructProperty", detail };
    return { propClass: "StructProperty", detail };
  }
  throw new Error(`unmapped C++ type ${JSON.stringify(rawType)} for field ${fieldName}`);
}

const COND: Record<string, number> = {
  COND_None: 0,
  COND_InitialOnly: 1,
  COND_OwnerOnly: 2,
  COND_SkipOwner: 3,
  COND_SimulatedOnly: 4,
  COND_AutonomousOnly: 5,
  COND_SimulatedOrPhysics: 6,
  COND_InitialOrOwner: 7,
  COND_Custom: 8,
  COND_ReplayOrOwner: 9,
  COND_ReplayOnly: 10,
  COND_SimulatedOnlyNoReplay: 11,
  COND_SimulatedOrPhysicsNoReplay: 12,
};

interface GlrpRow { cppName: string; shortName: string; file: string; line: number; size: number; }
function parseIndex(): GlrpRow[] {
  const idx = readFileSync(join(DECOMPILE, "index.tsv"), "utf8").split(/\r?\n/);
  const rows: GlrpRow[] = [];
  for (const line of idx) {
    const cols = line.split("\t");
    if (cols.length < 5) continue;
    const name = cols[0]!;
    if (!name.endsWith("::GetLifetimeReplicatedProps")) continue;
    const cppName = name.slice(0, -"::GetLifetimeReplicatedProps".length);
    if (!/^[AU][A-Za-z0-9_]+$/.test(cppName)) continue;
    rows.push({ cppName, shortName: stripPrefix(cppName), file: cols[2]!, line: Number(cols[3]), size: Number(cols[4]) });
  }
  return rows;
}

function parseGlrp(row: GlrpRow): GlrpProp[] {
  const lines = readFileSync(join(DECOMPILE, row.file), "utf8").split(/\r?\n/);
  const body = lines.slice(row.line - 1, row.line - 1 + row.size).join("\n");
  const lits: string[] = [];
  for (const m of body.matchAll(/L"([^"]+)"/g)) {
    const s = m[1]!;
    if (s.includes("/") || s.includes("Script")) continue;
    if (s === row.shortName || s === row.cppName) continue;
    if (!lits.includes(s)) lits.push(s);
  }
  const props: GlrpProp[] = [];
  for (let i = 0; i < lits.length; i++) {
    const name = lits[i]!;
    const first = body.indexOf(`L"${name}"`);
    const next = i + 1 < lits.length ? body.indexOf(`L"${lits[i + 1]!}"`) : body.length;
    const window = body.slice(first, next < 0 ? body.length : next);
    const cm = /COND_[A-Za-z0-9_]+/.exec(window);
    const condition = cm ? (COND[cm[0]] ?? 0) : 0;
    props.push({ name, condition });
  }
  return props;
}

const rows = parseIndex();
if (rows.length !== 84) throw new Error(`expected 84 GLRP classes, parsed ${rows.length}`);
const genSpecs = readFileSync(GEN_LAYOUTS, "utf8");
const stockSpecs = readFileSync(STOCK_LAYOUTS, "utf8");
const represented = new Set<string>();
for (const m of genSpecs.matchAll(/short_name: "([^"]+)"/g)) represented.add(m[1]!);
for (const m of stockSpecs.matchAll(/short_name: "([^"]+)"/g)) represented.add(m[1]!);

interface ClassData {
  row: GlrpRow;
  types: TypeModule;
  props: GlrpProp[];
  fields: Array<{ name: string; propClass: string; detail: string; arrayIndex: number; condition: number }>;
}
const classes: ClassData[] = [];
for (const row of rows) {
  const types = parseTypeModule(row.cppName);
  const props = parseGlrp(row);
  const fields: ClassData["fields"] = [];
  for (const p of props) {
    const resolved = types.fields.has(p.name)
      ? { owner: types, field: types.fields.get(p.name)! }
      : resolveFieldModule(types, p.name);
    if (!resolved) throw new Error(`${row.shortName}: replicated field ${p.name} not found in types module`);
    if (resolved.owner.cppName !== types.cppName) {
      // inherited re-registration in a child GLRP; the declaring class emits it
      continue;
    }
    const tf = resolved.field;
    const mapped = tf.bitfield
      ? { propClass: "BoolProperty", detail: "-" }
      : mapCppType(tf.cppType, p.name);
    const dim = tf.arrayDim > 1 ? tf.arrayDim : 1;
    for (let ai = 0; ai < dim; ai++) {
      const fname = ai === 0 ? p.name : `${p.name}[${ai}]`;
      fields.push({ name: fname, propClass: mapped.propClass, detail: mapped.detail, arrayIndex: ai, condition: p.condition });
    }
  }
  classes.push({ row, types, props, fields });
}

const extras = classes.filter((c) => !represented.has(c.row.shortName));
console.error(`classes=${classes.length} extras=${extras.length}: ${extras.map((e) => e.row.shortName).join(", ")}`);

// Collect struct schemas referenced by generated fields (including nested structs).
const structDetails = new Set<string>();
function addStructRefs(propClass: string, detail: string, out: Set<string>) {
  if (propClass === "StructProperty" && detail !== "-") out.add(detail);
  else if (propClass === "ArrayProperty" && detail.startsWith("StructProperty(") && detail.endsWith(")")) {
    out.add(detail.slice("StructProperty(".length, -1));
  }
}
for (const c of classes) for (const f of c.fields) addStructRefs(f.propClass, f.detail, structDetails);
const genLogicText = readFileSync(GEN_LAYOUTS, "utf8");
const resolveBody = genLogicText.slice(
  genLogicText.indexOf("pub fn resolve_struct_type"),
  genLogicText.indexOf("pub fn prop_type_from_gen"),
);
const knownStructs = new Set<string>();
for (const m of resolveBody.matchAll(/^\s*"([A-Za-z0-9_]+)"\s*=>/gm)) knownStructs.add(m[1]!);
for (const b of [
  "Vector", "Vector2D", "Vector_NetQuantize", "Vector_NetQuantize10", "Vector_NetQuantize100",
  "Vector_NetQuantizeLow", "Vector_NetQuantizeNormal", "Rotator", "Rotator_NetQuantize",
  "Rotator_NetQuantizeSmartPitch", "RepMovement", "UniqueNetIdRepl", "NetworkGUID", "ItemNetInfo",
]) knownStructs.add(b);
const structSchemas = new Map<string, Array<{ name: string; propClass: string; detail: string }>>();
function collectStruct(detail: string) {
  if (knownStructs.has(detail) || structSchemas.has(detail)) return;
  const mod = tryParseTypeModule("F" + detail);
  if (!mod) return;
  const fields: Array<{ name: string; propClass: string; detail: string }> = [];
  // reserve before recursing against self-reference
  structSchemas.set(detail, fields);
  for (const f of mod.fields.values()) {
    let mapped: { propClass: string; detail: string };
    if (f.bitfield) mapped = { propClass: "BoolProperty", detail: "-" };
    else {
      try { mapped = mapCppType(f.cppType, f.name); }
      catch { mapped = { propClass: "ByteProperty", detail: "-" }; }
    }
    const refs = new Set<string>();
    addStructRefs(mapped.propClass, mapped.detail, refs);
    for (const r of refs) collectStruct(r);
    fields.push({ name: f.name, propClass: mapped.propClass, detail: mapped.detail });
  }
}
for (const d of structDetails) collectStruct(d);

function rustTypeExpr(propClass: string, detail: string): string {
  const needsStruct = (d: string) => !knownStructs.has(d) && !structSchemas.has(d);
  if (propClass === "StructProperty" && detail !== "-" && needsStruct(detail)) return "PropType::Byte";
  if (propClass === "ArrayProperty" && detail.startsWith("StructProperty(") && detail.endsWith(")")) {
    const inner = detail.slice("StructProperty(".length, -1);
    if (needsStruct(inner)) return "PropType::DynamicArray(Box::new(PropType::Byte))";
  }
  return `prop_type_from_gen("${propClass}", "${detail}")`;
}

// emit Rust
const lines: string[] = [];
function constName(s: string): string { return s.toUpperCase().replace(/[^A-Z0-9]/g, "_"); }
function emitFieldsConst(name: string, cls: ClassData) {
  lines.push(`const ${name}: &[GenField] = &[`);
  if (cls.fields.length === 0) {
    lines.push(`];`);
    return;
  }
  for (const f of cls.fields) {
    lines.push(`    GenField { handle: 0, name: "${f.name}", prop_class: "${f.propClass}", detail: "${f.detail}", array_index: ${f.arrayIndex}, condition: ${f.condition}, flags: 0x0 },`);
  }
  lines.push(`];`);
}

lines.push(`//! GENERATED by tools/gen-replicated-layouts.ts from the local private`);
lines.push(`//! openark-engine decompile + PDB map (do not edit by hand).`);
lines.push(`//!`);
lines.push(`//! Covers all 84 ShooterGame classes with GetLifetimeReplicatedProps.`);
lines.push(`//! EXTRA_REPLICATED_CLASSES are the 31 PDB replicated classes absent from`);
lines.push(`//! the Stage 88.41/149-C/150-C layout tables in gen_layouts.`);
lines.push(`use crate::gen_layouts::{GenClassSpec, GenField, prop_type_from_gen};`);
lines.push(`use crate::replayout::{LifetimeCondition, PropType, RepLayout};`);
lines.push(``);
lines.push(`/// One PDB-derived replicated class (own GLRP fields in registration order).`);
lines.push(`#[derive(Clone, Copy, Debug)]`);
lines.push(`pub struct PdbReplicatedClass {`);
lines.push(`    pub short_name: &'static str,`);
lines.push(`    pub class_path: &'static str,`);
lines.push(`    pub super_class: Option<&'static str>,`);
lines.push(`    pub fields: &'static [GenField],`);
lines.push(`}`);
lines.push(``);

for (const cls of classes) {
  const isExtra = !represented.has(cls.row.shortName);
  const cname = (isExtra ? "FIELDS_" : "PDB_FIELDS_") + constName(cls.row.shortName);
  emitFieldsConst(cname, cls);
  lines.push(``);
}

lines.push(`/// The 31 PDB replicated classes missing from the older generated layout tables.`);
lines.push(`pub const EXTRA_REPLICATED_CLASSES: &[GenClassSpec] = &[`);
for (const cls of extras) {
  const path = cls.types.classPath;
  const sup = cls.types.superShort ? `Some("/Script/${cls.types.classPath.includes("/Script/Engine.") || cls.types.classPath.startsWith("/Script/ShooterGame.") ? (cls.types.superShort?.startsWith("Object") || isEngineSuper(cls.types.superShort) ? "Engine" : "ShooterGame") : "ShooterGame"}.${cls.types.superShort}")` : "None";
  lines.push(`    GenClassSpec { class_path: "${path}", short_name: "${cls.row.shortName}", super_class: ${sup}, fields_base: 0, field_count: 0, max_field_index: 0, rpcs: &[], fields: FIELDS_${constName(cls.row.shortName)} },`);
}
lines.push(`];`);
lines.push(``);

function isEngineSuper(short: string | null | undefined): boolean {
  if (!short) return false;
  return ["Object", "Actor", "ActorComponent", "SceneComponent", "Info", "Pawn", "Character", "Volume", "Brush", "PhysicsVolume", "MeshComponent", "PrimitiveComponent"].includes(short);
}

// PDB_REPLICATED_CLASSES all 84
lines.push(`/// All 84 PDB replicated classes with their own GLRP fields and exact super chains.`);
lines.push(`pub const PDB_REPLICATED_CLASSES: &[PdbReplicatedClass] = &[`);
for (const cls of classes) {
  const isExtra = !represented.has(cls.row.shortName);
  const cname = (isExtra ? "FIELDS_" : "PDB_FIELDS_") + constName(cls.row.shortName);
  let sup = "None";
  if (cls.types.superShort) {
    const parent = classes.find((p) => p.row.shortName === cls.types.superShort) || null;
    const pkg = parent?.types.classPath.includes("/Script/Engine.") ? "Engine" : (parent?.types.classPath.includes("/Script/ShooterGame.") ? "ShooterGame" : (isEngineSuper(cls.types.superShort) ? "Engine" : "ShooterGame"));
    sup = `Some("/Script/${pkg}.${cls.types.superShort}")`;
  }
  lines.push(`    PdbReplicatedClass { short_name: "${cls.row.shortName}", class_path: "${cls.types.classPath}", super_class: ${sup}, fields: ${cname} },`);
}
lines.push(`];`);
lines.push(``);

// append builder functions
lines.push(`impl PdbReplicatedClass {`);
lines.push(`    pub fn build_rep_layout(&self) -> RepLayout {`);
lines.push(`        let mut chain: Vec<&PdbReplicatedClass> = Vec::new();`);
lines.push(`        let mut cur: Option<&PdbReplicatedClass> = Some(self);`);
lines.push(`        while let Some(c) = cur {`);
lines.push(`            chain.push(c);`);
lines.push(`            cur = c`);
lines.push(`                .super_class`);
lines.push(`                .and_then(|p| p.rsplit('.').next())`);
lines.push(`                .and_then(find_pdb_replicated_class);`);
lines.push(`            if chain.len() > 64 { break; }`);
lines.push(`        }`);
lines.push(`        chain.reverse();`);
lines.push(`        let mut b = RepLayout::builder(self.short_name);`);
lines.push(`        for c in chain {`);
lines.push(`            for f in c.fields {`);
lines.push(`                let ty = prop_type_from_gen(f.prop_class, f.detail);`);
lines.push(`                b.add_with_index(f.name, f.array_index, ty, LifetimeCondition::from_ue4(f.condition), None);`);
lines.push(`            }`);
lines.push(`        }`);
lines.push(`        b.build()`);
lines.push(`    }`);
lines.push(`}`);
lines.push(``);
lines.push(`pub fn find_pdb_replicated_class(name_or_path: &str) -> Option<&'static PdbReplicatedClass> {`);
lines.push(`    PDB_REPLICATED_CLASSES.iter().find(|c| c.short_name == name_or_path || c.class_path == name_or_path || c.class_path.ends_with(&format!(".{name_or_path}")))`);
lines.push(`}`);
lines.push(``);
lines.push(`/// Builds live RepLayouts for all 84 PDB GetLifetimeReplicatedProps classes.`);
lines.push(`pub fn all_pdb_replicated_layouts() -> Vec<(&'static str, RepLayout)> {`);
lines.push(`    PDB_REPLICATED_CLASSES.iter().map(|c| (c.short_name, c.build_rep_layout())).collect()`);
lines.push(`}`);
lines.push(``);
lines.push(`/// Resolves PDB struct schemas referenced by generated replicated fields.`);
lines.push(`pub fn resolve_replicated_struct_type(name: &str) -> Option<PropType> {`);
lines.push(`    Some(match name {`);
for (const [name, fields] of [...structSchemas.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
  lines.push(`        "${name}" => PropType::Struct {`);
  lines.push(`            name: "${name}".to_string(),`);
  lines.push(`            fields: vec![`);
  for (const f of fields) {
    lines.push(`                ("${f.name}".to_string(), ${rustTypeExpr(f.propClass, f.detail)}),`);
  }
  lines.push(`            ],`);
  lines.push(`        },`);
}
lines.push(`        _ => return None,`);
lines.push(`    })`);
lines.push(`}`);
lines.push(``);

mkdirSync(dirname(OUT_FILE), { recursive: true });
writeFileSync(OUT_FILE, lines.join("\n"));
console.error(`wrote ${OUT_FILE}`);
console.error(`generated struct schemas: ${[...structSchemas.keys()].sort().join(", ")}`);

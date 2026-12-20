import { classifyReplicatedField, type ReplicatedFieldClass } from "./replicated-field-classification.ts";
import { stripCfgTestModules } from "./openark-hygiene.ts";
import type { RepCmd } from "./wire-pdb-lint.ts";
import { extractBalanced, extractFnBody, type Ledger, type RepClassVerdict, type SourceFile } from "./server-ledger.ts";

// ---------------------------------------------------------------------------
// Replicated-property evidence
// ---------------------------------------------------------------------------

export interface PropWrite {
  dynamic: number;
  constantSites: Array<{ file: string; line: number; expr: string }>;
}

const LITERAL_PROP_RE = /PropValue::(Float|Int32|UInt32|Int64|UInt16|Int16|Bool|Byte)\s*\(\s*(-?\d+(?:\.\d+)?|true|false)\s*\)/;

/** Strip `#[cfg(test)] mod ...` blocks (attach/write sites in tests are not live evidence). */
export const stripTestModule = stripCfgTestModules;

/** Split a call's argument list on top-level commas (string/paren aware). */
export function splitTopLevelArgs(argsText: string): string[] {
  const out: string[] = [];
  let depth = 0;
  let inStr = false;
  let cur = "";
  for (let i = 0; i < argsText.length; i++) {
    const ch = argsText[i] as string;
    if (inStr) {
      cur += ch;
      if (ch === "\\") cur += argsText[++i] ?? "";
      else if (ch === '"') inStr = false;
      continue;
    }
    if (ch === '"') inStr = true;
    else if (ch === "(" || ch === "[" || ch === "{") depth++;
    else if (ch === ")" || ch === "]" || ch === "}") depth--;
    if (ch === "," && depth === 0) {
      out.push(cur);
      cur = "";
      continue;
    }
    cur += ch;
  }
  if (cur.trim()) out.push(cur);
  return out;
}

/** `const NAME: [&str; N] = [ "A", "B[1]" ]` tables in one file (name-array prop writes). */
export function parseConstStrArrays(text: string): Map<string, string[]> {
  const out = new Map<string, string[]>();
  for (const m of text.matchAll(/const\s+([A-Z_][A-Z0-9_]*)\s*:\s*\[&str(?:;\s*\d+)?\]\s*=\s*\[/g)) {
    const open = text.indexOf("[", (m.index ?? 0) + m[0].length - 1);
    const body = extractBalanced(text, open, "[", "]") ?? "";
    const literals = [...body.matchAll(/"([A-Za-z0-9_.]+(?:\[\d+\])?)"/g)].map((q) => q[1] as string);
    if (literals.length) out.set(m[1] as string, literals);
  }
  return out;
}

/**
 * Prop names a `set_*_property` name argument resolves to: a string literal,
 * a `const [&str]` table indexed by position (`GLOBAL_MAX_NAMES[idx]`), or a
 * `format!("Base{suffix}")` dynamic name (base credited; the ledger strips
 * `[n]` suffixes when matching, so indexed siblings inherit the credit).
 */
export function propNamesFromExpr(expr: string, constArrays: Map<string, string[]>): string[] {
  const e = expr.trim();
  const lit = e.match(/^"([A-Za-z0-9_.]+(?:\[\d+\])?)"/);
  if (lit) return [lit[1] as string];
  const idx = e.match(/^([A-Z_][A-Z0-9_]*)\s*\[/);
  if (idx) return constArrays.get(idx[1] as string) ?? [];
  const fmt = e.match(/format!\(\s*"([A-Za-z0-9_.]+)/);
  if (fmt) return [fmt[1] as string];
  return [];
}

export function scanPropWrites(files: SourceFile[]): Map<string, PropWrite> {
  const out = new Map<string, PropWrite>();
  for (const { file, text } of files) {
    const live = stripTestModule(text);
    const constArrays = parseConstStrArrays(live);
    for (const m of live.matchAll(/\.(?:set_actor_property|set_subobject_property)\s*\(/g)) {
      const open = live.indexOf("(", m.index ?? 0);
      const call = extractBalanced(live, open, "(", ")");
      if (!call) continue;
      const args = splitTopLevelArgs(call.slice(1, -1));
      // set_actor_property(guid, name, value); set_subobject_property(guid, sub, name, value)
      if (args.length < 3) continue;
      const nameExpr = args[args.length - 2] as string;
      const rhs = args[args.length - 1] as string;
      const names = propNamesFromExpr(nameExpr, constArrays);
      if (!names.length) continue;
      const lit = rhs.match(LITERAL_PROP_RE);
      // A following `if idx == N { 0.0 }`-style conditional constant also counts.
      const condConst = /==\s*\d+\s*\{\s*-?\d+(?:\.\d+)?\s*\}/.test(rhs) || /==\s*\d+\s*\{\s*(?:true|false)\s*\}/.test(rhs);
      const line = live.slice(0, m.index).split("\n").length;
      for (const prop of names) {
        const entry = out.get(prop) ?? { dynamic: 0, constantSites: [] };
        if (lit || condConst) {
          entry.constantSites.push({ file, line, expr: (lit?.[0] ?? rhs.trim()).slice(0, 80) });
        } else {
          entry.dynamic++;
        }
        out.set(prop, entry);
      }
    }
  }
  // Dynamic-name loops: `for (name, value) in helper(...) { set_*_property(g, name, value) }`
  // where helper builds ("PropName", value) tuples. Resolve the callee's tuple
  // literals across all scanned files and credit each as a dynamic write.
  const fnBodies = new Map<string, string>();
  for (const { text } of files) {
    const live = stripTestModule(text);
    for (const m of live.matchAll(/fn\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(/g)) {
      const name = m[1] as string;
      if (fnBodies.has(name)) continue;
      const body = extractFnBody(live, name);
      if (body) fnBodies.set(name, body);
    }
  }
  for (const { text } of files) {
    const live = stripTestModule(text);
    for (const m of live.matchAll(/for\s+\(\s*([A-Za-z_][A-Za-z0-9_]*)\s*,\s*[A-Za-z_][A-Za-z0-9_]*\s*\)\s+in\s+(?:\[|(?:crate::[A-Za-z_][A-Za-z0-9_:.]*::)?([A-Za-z_][A-Za-z0-9_]*)\s*\()/g)) {
      const varName = m[1] as string;
      const open = m.index! + m[0].length - 1;
      const body = m[2] ? fnBodies.get(m[2]) : extractBalanced(live, open, "[", "]");
      if (!body) continue;
      const braceIdx = live.indexOf("{", open + (m[2] ? 1 : body.length));
      const loopBody = braceIdx === -1 ? "" : extractBalanced(live, braceIdx) ?? "";
      if (!new RegExp(`\\.(?:set_actor_property|set_subobject_property)\\s*\\([^)]*\\b${varName}\\b`).test(loopBody)) continue;
      for (const q of body.matchAll(/\(\s*"([A-Za-z0-9_.]+(?:\[\d+\])?)"\s*,/g)) {
        const prop = q[1] as string;
        const entry = out.get(prop) ?? { dynamic: 0, constantSites: [] };
        entry.dynamic++;
        out.set(prop, entry);
      }
    }
  }
  return out;
}

/** Parse gen_layouts.rs (+ gen_replicated_classes.rs) `FIELDS_*` tables per class. */
export function parseGenFields(genSrc: string, replicatedSrc = ""): Map<string, string[]> {
  const out = new Map<string, string[]>();
  for (const src of [genSrc, replicatedSrc]) {
    if (!src) continue;
    const byConst = new Map<string, string[]>();
    for (const m of src.matchAll(/const (FIELDS_[A-Z0-9_]+): &\[GenField\] = &\[([\s\S]*?)\];/g)) {
      const fields = [...m[2].matchAll(/GenField\s*\{\s*handle:\s*\d+,\s*name:\s*"([^"]*)"/g)].map((q) => q[1] as string);
      byConst.set(m[1], fields);
    }
    for (const m of src.matchAll(
      /GenClassSpec\s*\{[^}]*short_name:\s*"([^"]+)"[^}]*fields:\s*(FIELDS_[A-Z0-9_]+)/g,
    )) {
      out.set(m[1] as string, byConst.get(m[2] as string) ?? []);
    }
  }
  return out;
}

export interface AttachSite {
  file: string;
  argsText: string;
}

export function scanAttachSites(files: SourceFile[]): AttachSite[] {
  const out: AttachSite[] = [];
  for (const { file, text } of files) {
    if (/(^|\/)tests\.rs$/.test(file)) continue;
    const live = stripTestModule(text);
    for (const m of live.matchAll(/\.(?:attach_subobject|spawn_component|spawn_subobject)\s*\(/g)) {
      const open = live.indexOf("(", m.index ?? 0);
      const call = extractBalanced(live, open, "(", ")");
      if (call) out.push({ file, argsText: call });
    }
  }
  return out;
}

export interface CriticalSubobject {
  cls: string;
  token: string;
  kind: "attach" | "prop";
}

// Critical attachments/props named in the Stage 148 brief. `attach` = a
// subobject attach/spawn site must reference the token in non-test sources;
// `prop` = the replicated prop must be written somewhere.
export const CRITICAL_SUBOBJECTS: CriticalSubobject[] = [
  { cls: "PrimalDinoCharacter", token: "MyCharacterStatusComponent", kind: "attach" },
  { cls: "ShooterPlayerState", token: "EngramItemBlueprints", kind: "prop" },
  { cls: "DayCycleManager", token: "bIsRaining", kind: "prop" },
];

export function buildReplicatedVerdict(
  repCmds: RepCmd[],
  genFields: Map<string, string[]>,
  writes: Map<string, PropWrite>,
  attachSites: AttachSite[],
  pdbReplicatedClasses: string[],
): Ledger["replicated"] {
  const fieldsByCls = new Map<string, Set<string>>();
  for (const c of repCmds) {
    if (!c.name) continue;
    const set = fieldsByCls.get(c.cls) ?? new Set<string>();
    set.add(c.name);
    fieldsByCls.set(c.cls, set);
  }
  // Gen-only classes: gen dumps flatten inherited fields per Blueprint subclass,
  // so a gen class whose fields are ≥80% contained in an already-counted class
  // is a duplicate view of that parent, not a separate denominator class.
  // Zero-field gen classes carry no replicated denominator either (they still
  // count as known layout classes for the PDB-missing computation below).
  const layoutClassNames = new Set<string>([...fieldsByCls.keys(), ...genFields.keys()]);
  for (const [cls, fields] of genFields) {
    if (!fields.length || fieldsByCls.has(cls)) continue;
    const fieldSet = new Set(fields);
    let duplicate = false;
    for (const existing of fieldsByCls.values()) {
      let contained = 0;
      for (const f of fieldSet) if (existing.has(f)) contained++;
      if (contained / fieldSet.size >= 0.8) {
        duplicate = true;
        break;
      }
    }
    if (!duplicate) fieldsByCls.set(cls, fieldSet);
  }

  // Base AActor/AInfo fields: names present in at least half the stock RepCmd
  // classes. The remainder are class-specific (e.g. DayCycleManager.bIsRaining;
  // DayNumber/DayTime live on ShooterGameState, not DayCycleManager).
  const stockClasses = [...new Set(repCmds.map((c) => c.cls))];
  const baseFields = new Set<string>();
  {
    const freq = new Map<string, number>();
    for (const cls of stockClasses) {
      for (const f of fieldsByCls.get(cls) ?? []) freq.set(f, (freq.get(f) ?? 0) + 1);
    }
    for (const [f, n] of freq) if (n >= Math.max(2, Math.floor(stockClasses.length / 2))) baseFields.add(f);
  }

  const classes: RepClassVerdict[] = [];
  const constantHardcodedWrites: Ledger["replicated"]["constantHardcodedWrites"] = [];
  for (const [cls, set] of [...fieldsByCls.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
    const fields = [...set];
    const written = fields.filter((f) => writes.has(f) || writes.has(f.replace(/\[\d+\]$/, "")));
    const specific = fields.filter((f) => !baseFields.has(f) && !baseFields.has(f.replace(/\[\d+\]$/, "")));
    const specificWritten = specific.filter((f) => writes.has(f) || writes.has(f.replace(/\[\d+\]$/, "")));
    const constantOnlyProps = fields.filter((f) => {
      const w = writes.get(f) ?? writes.get(f.replace(/\[\d+\]$/, ""));
      return w !== undefined && w.dynamic === 0 && w.constantSites.length > 0;
    });
    for (const prop of constantOnlyProps) {
      for (const s of writes.get(prop)?.constantSites ?? []) constantHardcodedWrites.push({ prop, ...s });
    }
    classes.push({
      cls,
      totalFields: fields.length,
      writtenFields: new Set(written.map((f) => f.replace(/\[\d+\]$/, ""))).size,
      specificFields: specific.length,
      specificWritten: specificWritten.length,
      unwrittenSpecific: specific.filter((f) => !writes.has(f) && !writes.has(f.replace(/\[\d+\]$/, ""))),
      constantOnlyProps,
    });
  }

  const neverAttachedCritical: Ledger["replicated"]["neverAttachedCritical"] = [];
  for (const crit of CRITICAL_SUBOBJECTS) {
    const attached =
      crit.kind === "attach"
        ? attachSites.some((s) => s.argsText.includes(crit.token))
        : writes.has(crit.token);
    if (!attached) neverAttachedCritical.push({ cls: crit.cls, token: crit.token, kind: crit.kind });
  }

  // Every unwritten specific field must carry a classification in
  // replicated-field-classification.ts (evidence: stock decompile writers +
  // stock capture). Unclassified fields fail CI via main()'s exit code.
  const byClass: Record<ReplicatedFieldClass, number> = {
    DEFAULT_CORRECT: 0,
    CONSTANT: 0,
    CLIENT_IRRELEVANT: 0,
    REAL_MISSING: 0,
  };
  const byOwner: Record<string, number> = {};
  const unclassified: Array<{ cls: string; field: string }> = [];
  const realMissing: Array<{ cls: string; field: string; owner: string }> = [];
  for (const c of classes) {
    for (const field of c.unwrittenSpecific) {
      const hit = classifyReplicatedField(c.cls, field);
      if (!hit) {
        unclassified.push({ cls: c.cls, field });
        continue;
      }
      byClass[hit.klass]++;
      if (hit.klass === "REAL_MISSING") {
        byOwner[hit.owner] = (byOwner[hit.owner] ?? 0) + 1;
        realMissing.push({ cls: c.cls, field, owner: hit.owner });
      }
    }
  }

  const layoutClasses = layoutClassNames;
  return {
    classes,
    totalFields: classes.reduce((a, c) => a + c.totalFields, 0),
    writtenFields: classes.reduce((a, c) => a + c.writtenFields, 0),
    pdbReplicatedClasses,
    pdbClassesMissingFromLayouts: pdbReplicatedClasses.filter((c) => !layoutClasses.has(c)),
    constantHardcodedWrites,
    neverAttachedCritical,
    fieldClassification: { byClass, byOwner, unclassified, realMissing },
  };
}

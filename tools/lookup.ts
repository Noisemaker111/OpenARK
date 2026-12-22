#!/usr/bin/env bun
// lookup.ts — `openark lookup <Class|Class::Method|field|symbol> [--match <filter>] [--src] [--limit <n>] [--json]`
//
// Sub-second (<150 ms) unified ARK engine fact lookup from the local pre-built indexes:
//   - openark-engine/map/{client,server}/index/{types,symbols,vtables}.tsv
//   - openark-engine/decompile/{client,server}/index.tsv (+ pseudo-C body with --src)
//   - openark-engine/map/server/src/linux.rs + shared ~/.cache/openark/linux-reflect-sdk.json
//   - Existing OpenARK Rust bindings (GAME_FIELDS / reflect::*) so agents reuse what exists
//
// Replaces 10-40 exploratory `openark pdb` + `rg` round-trips with ONE compact, cross-platform answer.
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { engineRepo } from "./map.ts";
import { commandError, flagValue, wantsJson } from "./openark-shared.ts";

const root = path.resolve(fileURLToPath(new URL("../", import.meta.url)));

export interface FieldHit {
  className: string;
  field: string;
  winClient?: string;
  winServer?: string;
  linuxReflect?: string;
  bit?: string;
}

export interface MethodHit {
  name: string;
  winClient?: string;
  winServer?: string;
  vtableSlot?: string;
  signature?: string;
  decompileLines?: number;
  decompileFile?: string;
  decompileStart?: number;
}

export interface LookupResult {
  query: string;
  kind: "class" | "method" | "search";
  ms: number;
  classInfo?: {
    name: string;
    winClientSize?: string;
    winServerSize?: string;
    base?: string;
  };
  fields: FieldHit[];
  methods: MethodHit[];
  linuxSymbols: { name: string; addr: string }[];
  openarkUsages: string[];
  sourceSnippet?: string[];
  warnings: string[];
}

function rgLines(pattern: string, files: string[], opts: { ignoreCase?: boolean; fixed?: boolean; maxPerFile?: number } = {}): string[] {
  const existing = files.filter((f) => existsSync(f));
  if (!existing.length) return [];
  const rg = Bun.which("rg") ?? "rg";
  const args = ["--no-heading", "--color=never"];
  if (existing.length > 1) args.push("--with-filename");
  else args.push("--no-filename");
  if (opts.ignoreCase) args.push("-i");
  if (opts.fixed) args.push("-F");
  if (opts.maxPerFile) args.push("-m", String(opts.maxPerFile));
  args.push(pattern, ...existing);
  const r = spawnSync(rg, args, { encoding: "utf8", maxBuffer: 16 << 20, timeout: 10_000 });
  if (r.status !== 0 && r.status !== 1) return [];
  return (r.stdout ?? "").split(/\r?\n/).filter(Boolean);
}

export function sharedReflectSdkPath(): string | null {
  const candidates = [
    path.join(homedir(), ".cache", "openark", "linux-reflect-sdk.json"),
    path.join(root, "target", "ark-sdk", "linux-reflect-sdk.json"),
  ];
  return candidates.find((p) => existsSync(p)) ?? null;
}

interface ReflectDumpMini {
  classes: {
    name: string;
    cpp_name: string;
    properties: { name: string; prop_class: string; offset: number; inner_type?: string }[];
  }[];
}

function loadLinuxReflectFields(className: string, match?: string): Map<string, string> {
  const out = new Map<string, string>();
  const p = sharedReflectSdkPath();
  if (!p) return out;
  try {
    const dump = JSON.parse(readFileSync(p, "utf8")) as ReflectDumpMini;
    const lc = className.toLowerCase();
    const cls = dump.classes.find((c) => c.cpp_name.toLowerCase() === lc || c.name.toLowerCase() === lc);
    if (!cls) return out;
    const want = match?.toLowerCase();
    for (const prop of cls.properties) {
      if (want && !prop.name.toLowerCase().includes(want)) continue;
      const ty = prop.inner_type ? `${prop.prop_class}<${prop.inner_type}>` : prop.prop_class;
      out.set(prop.name, `+0x${prop.offset.toString(16)} (${ty})`);
    }
  } catch {}
  return out;
}

function escapeRe(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Parses `S\tClass\t0xSIZE\tBase@0x0` and `F\tClass\tField\t0xOFF\tbit` lines from types.tsv. */
export function parseTypesLines(lines: string[]): {
  structMeta: Map<string, { size: string; base: string }>;
  fields: { className: string; field: string; offset: string; bit: string }[];
} {
  const structMeta = new Map<string, { size: string; base: string }>();
  const fields: { className: string; field: string; offset: string; bit: string }[] = [];
  for (const line of lines) {
    const parts = line.split("\t");
    if (parts[0] === "S" && parts.length >= 4) {
      structMeta.set(parts[1]!, { size: parts[2]!, base: parts[3]! });
    } else if (parts[0] === "F" && parts.length >= 5) {
      fields.push({ className: parts[1]!, field: parts[2]!, offset: parts[3]!, bit: parts[4]! });
    }
  }
  return { structMeta, fields };
}

/** Parses `R\tSymbol\t0xRVA` lines from symbols.tsv. */
export function parseSymbolLines(lines: string[]): { name: string; rva: string }[] {
  const out: { name: string; rva: string }[] = [];
  for (const line of lines) {
    const parts = line.split("\t");
    if (parts[0] === "R" && parts.length >= 3) out.push({ name: parts[1]!, rva: parts[2]! });
  }
  return out;
}

/** Parses `V\tClass\tMethod\tSlot` lines from vtables.tsv. */
export function parseVtableLines(lines: string[]): Map<string, string> {
  const out = new Map<string, string>();
  for (const line of lines) {
    const parts = line.split("\t");
    if (parts[0] === "V" && parts.length >= 4) out.set(`${parts[1]}::${parts[2]}`, parts[3]!);
  }
  return out;
}

/** Parses `Name\tVA\tRelPath\tStartLine\tLineCount\tSignature` from decompile index.tsv. */
export function parseDecompileIndexLines(lines: string[]): Map<string, { file: string; start: number; lines: number; sig: string }> {
  const out = new Map<string, { file: string; start: number; lines: number; sig: string }>();
  for (const line of lines) {
    const parts = line.split("\t");
    if (parts.length >= 6) {
      out.set(parts[0]!, {
        file: parts[2]!,
        start: Number(parts[3]!),
        lines: Number(parts[4]!),
        sig: parts[5]!,
      });
    }
  }
  return out;
}

function findLinuxSymbols(engine: string, term: string, limit: number): { name: string; addr: string }[] {
  const linuxRs = path.join(engine, "map", "server", "src", "linux.rs");
  if (!existsSync(linuxRs)) return [];
  const raw = rgLines(escapeRe(term), [linuxRs], { ignoreCase: true, maxPerFile: limit * 2 });
  const out: { name: string; addr: string }[] = [];
  for (const line of raw) {
    const m = /pub const (\S+):\s*usize\s*=\s*(0x[0-9a-fA-F]+);/.exec(line);
    if (m) out.push({ name: m[1]!, addr: m[2]! });
    if (out.length >= limit) break;
  }
  return out;
}

function findOpenarkUsages(term: string, limit: number): string[] {
  const dirs = [
    path.join(root, "games", "evolved", "arkpdb", "src", "bindings.rs"),
    path.join(root, "ark-render", "crates", "ark-render", "src"),
    path.join(root, "ark-render", "crates", "livemods", "src"),
    path.join(root, "ark-render", "crates", "arkfix", "src"),
  ].filter((d) => existsSync(d));
  if (!dirs.length) return [];
  const rg = Bun.which("rg") ?? "rg";
  const r = spawnSync(rg, ["-n", "--no-heading", "--color=never", "-m", "3", "-F", term, ...dirs], {
    encoding: "utf8",
    maxBuffer: 4 << 20,
    timeout: 5_000,
  });
  if (r.status !== 0 && r.status !== 1) return [];
  return (r.stdout ?? "")
    .split(/\r?\n/)
    .filter(Boolean)
    .slice(0, limit)
    .map((l) => l.replace(root + path.sep, "").replace(/\\/g, "/"));
}

function walkInheritanceChain(startClass: string, typesFile: string, maxHops = 16): string[] {
  if (!existsSync(typesFile)) return [startClass];
  const chain: string[] = [];
  const seen = new Set<string>();
  let cur: string | undefined = startClass;
  while (cur && !seen.has(cur) && chain.length < maxHops) {
    seen.add(cur);
    chain.push(cur);
    const lines = rgLines(`^S\\t${escapeRe(cur)}\\t`, [typesFile], { maxPerFile: 2 });
    const parsed = parseTypesLines(lines).structMeta.get(cur);
    if (!parsed || !parsed.base || parsed.base === "-") break;
    // Base column format: `ABasePlayerController@0x0` (or comma-separated bases)
    const primaryBase = parsed.base.split(",")[0]?.split("@")[0]?.trim();
    if (!primaryBase || primaryBase === "-") break;
    cur = primaryBase;
  }
  return chain;
}

function lookupFieldsInChain(
  startClass: string,
  clientTypes: string,
  serverTypes: string,
  opts: { exactField?: string; matchRe?: RegExp | null; linuxClass?: string },
): FieldHit[] {
  const srvChain = walkInheritanceChain(startClass, serverTypes);
  const cliChain = walkInheritanceChain(startClass, clientTypes);
  const classes = [...new Set([...srvChain, ...cliChain])];
  const map = new Map<string, FieldHit>();
  for (const cls of classes) {
    const pat = opts.exactField
      ? `^F\\t${escapeRe(cls)}\\t${escapeRe(opts.exactField)}\\t`
      : `^F\\t${escapeRe(cls)}\\t`;
    const cliF = parseTypesLines(rgLines(pat, [clientTypes], { maxPerFile: 500 })).fields;
    const srvF = parseTypesLines(rgLines(pat, [serverTypes], { maxPerFile: 500 })).fields;
    const linuxReflect = loadLinuxReflectFields(cls, opts.exactField);
    for (const f of cliF) {
      if (opts.matchRe && !opts.matchRe.test(f.field)) continue;
      const key = `${cls}.${f.field}`;
      map.set(key, {
        className: cls,
        field: f.field,
        winClient: f.offset,
        bit: f.bit !== "-" ? `bit ${f.bit}` : undefined,
        linuxReflect: linuxReflect.get(f.field),
      });
    }
    for (const f of srvF) {
      if (opts.matchRe && !opts.matchRe.test(f.field)) continue;
      const key = `${cls}.${f.field}`;
      const prev = map.get(key) ?? { className: cls, field: f.field, linuxReflect: linuxReflect.get(f.field) };
      prev.winServer = f.offset;
      if (f.bit !== "-") prev.bit = `bit ${f.bit}`;
      map.set(key, prev);
    }
    // If looking up an exact field and we found it on this class/ancestor, stop walking further.
    if (opts.exactField && map.size > 0) break;
  }
  return [...map.values()];
}

export function lookupEngine(
  query: string,
  opts: { match?: string; limit?: number; includeSrc?: boolean; engine?: string } = {},
): LookupResult {
  const t0 = performance.now();
  const engine = opts.engine ?? engineRepo();
  const limit = opts.limit ?? 25;
  const warnings: string[] = [];

  const clientTypes = path.join(engine, "map", "client", "index", "types.tsv");
  const serverTypes = path.join(engine, "map", "server", "index", "types.tsv");
  const clientSyms = path.join(engine, "map", "client", "index", "symbols.tsv");
  const serverSyms = path.join(engine, "map", "server", "index", "symbols.tsv");
  const serverVtables = path.join(engine, "map", "server", "index", "vtables.tsv");
  const serverDecIdx = path.join(engine, "decompile", "server", "index.tsv");
  const clientDecIdx = path.join(engine, "decompile", "client", "index.tsv");

  if (!existsSync(serverTypes) && !existsSync(clientTypes)) {
    warnings.push(`openark-engine map index not found under ${engine}/map/{client,server}/index`);
  }

  const isMethod = query.includes("::");
  const matchRe = opts.match ? new RegExp(opts.match, "i") : null;

  // Check if query is an exact class/struct name
  const exactClassPat = `^[SF]\\t${escapeRe(query)}\\t`;
  const srvClassRaw = !isMethod ? rgLines(exactClassPat, [serverTypes], { maxPerFile: 2000 }) : [];
  const cliClassRaw = !isMethod ? rgLines(exactClassPat, [clientTypes], { maxPerFile: 2000 }) : [];

  const isClass = !isMethod && (srvClassRaw.length > 0 || cliClassRaw.length > 0);
  const kind: LookupResult["kind"] = isMethod ? "method" : isClass ? "class" : "search";

  const fieldsMap = new Map<string, FieldHit>();
  const methodsMap = new Map<string, MethodHit>();
  let classInfo: LookupResult["classInfo"];

  if (kind === "class") {
    const srv = parseTypesLines(srvClassRaw);
    const cli = parseTypesLines(cliClassRaw);
    const sMeta = srv.structMeta.get(query);
    const cMeta = cli.structMeta.get(query);
    classInfo = {
      name: query,
      winClientSize: cMeta?.size,
      winServerSize: sMeta?.size,
      base: sMeta?.base ?? cMeta?.base,
    };
    const linuxReflect = loadLinuxReflectFields(query, opts.match);

    for (const f of cli.fields) {
      if (matchRe && !matchRe.test(f.field)) continue;
      fieldsMap.set(f.field, {
        className: query,
        field: f.field,
        winClient: f.offset,
        bit: f.bit !== "-" ? `bit ${f.bit}` : undefined,
        linuxReflect: linuxReflect.get(f.field),
      });
    }
    for (const f of srv.fields) {
      if (matchRe && !matchRe.test(f.field)) continue;
      const prev = fieldsMap.get(f.field) ?? { className: query, field: f.field, linuxReflect: linuxReflect.get(f.field) };
      prev.winServer = f.offset;
      if (f.bit !== "-") prev.bit = `bit ${f.bit}`;
      fieldsMap.set(f.field, prev);
    }
    // If --match matched no direct fields on this class, walk its inheritance chain automatically (e.g. AShooterPlayerController -> APlayerController::PlayerInput).
    if (matchRe && fieldsMap.size === 0) {
      for (const hit of lookupFieldsInChain(query, clientTypes, serverTypes, { matchRe })) {
        fieldsMap.set(`${hit.className}.${hit.field}`, hit);
      }
    }

    const symPat = `^R\\t${escapeRe(query)}::`;
    const cliSymLines = parseSymbolLines(rgLines(symPat, [clientSyms], { maxPerFile: 2000 }));
    const srvSymLines = parseSymbolLines(rgLines(symPat, [serverSyms], { maxPerFile: 2000 }));
    const vtables = parseVtableLines(rgLines(`^V\\t${escapeRe(query)}\\t`, [serverVtables], { maxPerFile: 2000 }));
    const decIdx = parseDecompileIndexLines(rgLines(`^${escapeRe(query)}::`, [serverDecIdx], { maxPerFile: 2000 }));

    for (const s of srvSymLines) {
      if (matchRe && !matchRe.test(s.name)) continue;
      const dec = decIdx.get(s.name);
      methodsMap.set(s.name, {
        name: s.name,
        winServer: s.rva,
        vtableSlot: vtables.get(s.name),
        signature: dec?.sig,
        decompileLines: dec?.lines,
        decompileFile: dec?.file,
        decompileStart: dec?.start,
      });
    }
    for (const s of cliSymLines) {
      if (matchRe && !matchRe.test(s.name)) continue;
      const prev = methodsMap.get(s.name) ?? { name: s.name, vtableSlot: vtables.get(s.name) };
      prev.winClient = s.rva;
      methodsMap.set(s.name, prev);
    }
  } else if (kind === "method") {
    const exactPat = `^R\\t${escapeRe(query)}\\t`;
    const loosePat = `^R\\t.*${escapeRe(query)}`;
    const srvRaw = rgLines(exactPat, [serverSyms], { maxPerFile: 20 });
    const cliRaw = rgLines(exactPat, [clientSyms], { maxPerFile: 20 });
    const srvSyms = parseSymbolLines(srvRaw.length ? srvRaw : rgLines(loosePat, [serverSyms], { ignoreCase: true, maxPerFile: limit }));
    const cliSyms = parseSymbolLines(cliRaw.length ? cliRaw : rgLines(loosePat, [clientSyms], { ignoreCase: true, maxPerFile: limit }));
    const [cls, meth] = query.split("::");
    const vtables = cls && meth ? parseVtableLines(rgLines(`^V\\t${escapeRe(cls)}\\t${escapeRe(meth)}\\t`, [serverVtables], { maxPerFile: 10 })) : new Map<string, string>();
    const srvDec = parseDecompileIndexLines(rgLines(`^${escapeRe(query)}\\t`, [serverDecIdx], { maxPerFile: 10 }));
    const cliDec = parseDecompileIndexLines(rgLines(`^${escapeRe(query)}\\t`, [clientDecIdx], { maxPerFile: 10 }));
    // Also check if `Class::Member` is a direct or inherited field (e.g. `AShooterPlayerController::PlayerInput`).
    if (cls && meth) {
      for (const hit of lookupFieldsInChain(cls, clientTypes, serverTypes, { exactField: meth })) {
        fieldsMap.set(`${hit.className}.${hit.field}`, hit);
      }
    }

    for (const s of srvSyms) {
      const dec = srvDec.get(s.name);
      methodsMap.set(s.name, {
        name: s.name,
        winServer: s.rva,
        vtableSlot: vtables.get(s.name),
        signature: dec?.sig,
        decompileLines: dec?.lines,
        decompileFile: dec?.file,
        decompileStart: dec?.start,
      });
    }
    for (const s of cliSyms) {
      const dec = cliDec.get(s.name);
      const prev = methodsMap.get(s.name) ?? { name: s.name, vtableSlot: vtables.get(s.name) };
      prev.winClient = s.rva;
      if (!prev.signature && dec) {
        prev.signature = dec.sig;
        prev.decompileLines = dec.lines;
        prev.decompileFile = dec.file;
        prev.decompileStart = dec.start;
      }
      methodsMap.set(s.name, prev);
    }
  } else {
    // Generic search across BOTH field names AND symbol names!
    const fieldPat = `^F\\t[^\\t]+\\t[^\\t]*${escapeRe(query)}`;
    const srvF = parseTypesLines(rgLines(fieldPat, [serverTypes], { ignoreCase: true, maxPerFile: limit })).fields;
    const cliF = parseTypesLines(rgLines(fieldPat, [clientTypes], { ignoreCase: true, maxPerFile: limit })).fields;
    for (const f of srvF) {
      if (matchRe && !matchRe.test(`${f.className}.${f.field}`)) continue;
      fieldsMap.set(`${f.className}.${f.field}`, { className: f.className, field: f.field, winServer: f.offset, bit: f.bit !== "-" ? `bit ${f.bit}` : undefined });
    }
    for (const f of cliF) {
      if (matchRe && !matchRe.test(`${f.className}.${f.field}`)) continue;
      const k = `${f.className}.${f.field}`;
      const prev = fieldsMap.get(k) ?? { className: f.className, field: f.field };
      prev.winClient = f.offset;
      if (f.bit !== "-") prev.bit = `bit ${f.bit}`;
      fieldsMap.set(k, prev);
    }

    const symPat = `^R\\t[^\\t]*${escapeRe(query)}`;
    const srvS = parseSymbolLines(rgLines(symPat, [serverSyms], { ignoreCase: true, maxPerFile: limit }));
    const cliS = parseSymbolLines(rgLines(symPat, [clientSyms], { ignoreCase: true, maxPerFile: limit }));
    for (const s of srvS) {
      if (matchRe && !matchRe.test(s.name)) continue;
      methodsMap.set(s.name, { name: s.name, winServer: s.rva });
    }
    for (const s of cliS) {
      if (matchRe && !matchRe.test(s.name)) continue;
      const prev = methodsMap.get(s.name) ?? { name: s.name };
      prev.winClient = s.rva;
      methodsMap.set(s.name, prev);
    }
  }

  let sourceSnippet: string[] | undefined;
  if (opts.includeSrc && kind === "method") {
    const exact = methodsMap.get(query) ?? [...methodsMap.values()][0];
    if (exact?.decompileFile && exact.decompileStart) {
      const fullPath = path.join(engine, "decompile", exact.winServer ? "server" : "client", exact.decompileFile);
      if (existsSync(fullPath)) {
        const allLines = readFileSync(fullPath, "utf8").split(/\r?\n/);
        const count = Math.min(exact.decompileLines ?? 80, 120);
        sourceSnippet = allLines.slice(exact.decompileStart - 1, exact.decompileStart - 1 + count);
      }
    }
  }

  const fields = [...fieldsMap.values()].slice(0, limit);
  const methods = [...methodsMap.values()].slice(0, limit);
  const linuxSymbols = findLinuxSymbols(engine, query.replace(/::/g, "_"), Math.min(limit, 10));
  const openarkUsages = findOpenarkUsages(query.includes("::") ? query.split("::").pop()! : query, 10);

  return {
    query,
    kind,
    ms: Math.round(performance.now() - t0),
    classInfo,
    fields,
    methods,
    linuxSymbols,
    openarkUsages,
    sourceSnippet,
    warnings,
  };
}

export function formatLookup(res: LookupResult): string {
  const lines: string[] = [];
  if (res.classInfo) {
    lines.push(
      `class ${res.classInfo.name}  win-client=${res.classInfo.winClientSize ?? "?"}  win-server=${res.classInfo.winServerSize ?? "?"}  base=${res.classInfo.base ?? "-"}  (${res.ms} ms)`,
    );
  } else {
    lines.push(`lookup "${res.query}" [${res.kind}]  (${res.ms} ms)`);
  }
  for (const w of res.warnings) lines.push(`  WARN: ${w}`);
  if (res.fields.length) {
    lines.push(`fields (${res.fields.length}):`);
    for (const f of res.fields) {
      const label = res.kind === "class" && f.className === res.classInfo?.name ? f.field : `${f.className}.${f.field}`;
      const cols = [
        f.winClient ? `cli=${f.winClient}` : "",
        f.winServer ? `srv=${f.winServer}` : "",
        f.linuxReflect ? `linux=${f.linuxReflect}` : "",
        f.bit ?? "",
      ].filter(Boolean).join("  ");
      lines.push(`  ${label.padEnd(40)} ${cols}`);
    }
  }
  if (res.methods.length) {
    lines.push(`methods (${res.methods.length}):`);
    for (const m of res.methods) {
      const cols = [
        m.winClient ? `cli=${m.winClient}` : "",
        m.winServer ? `srv=${m.winServer}` : "",
        m.vtableSlot ? `vslot=${m.vtableSlot}` : "",
        m.decompileLines ? `src=${m.decompileLines}L` : "",
      ].filter(Boolean).join("  ");
      lines.push(`  ${m.name}  [${cols}]`);
      if (m.signature) lines.push(`    sig: ${m.signature}`);
    }
  }
  if (res.linuxSymbols.length) {
    lines.push(`linux.rs (${res.linuxSymbols.length}):`);
    for (const l of res.linuxSymbols) lines.push(`  ${l.name} = ${l.addr}`);
  }
  if (res.openarkUsages.length) {
    lines.push(`existing OpenARK bindings/usages (${res.openarkUsages.length}):`);
    for (const u of res.openarkUsages) lines.push(`  ${u}`);
  }
  if (res.sourceSnippet?.length) {
    lines.push(`pseudo-C (${res.sourceSnippet.length} lines):`);
    for (const l of res.sourceSnippet) lines.push(`  ${l}`);
  }
  if (!res.fields.length && !res.methods.length && !res.linuxSymbols.length && !res.openarkUsages.length) {
    lines.push("  (no matches — try a shorter substring or `openark pdb <client|server> search <term>`)");
  }
  return lines.join("\n");
}

export async function main(args: string[]): Promise<number> {
  const json = wantsJson(args);
  const includeSrc = args.includes("--src");
  const match = flagValue(args, "--match");
  const rawLimit = flagValue(args, "--limit");
  const limit = rawLimit ? Number(rawLimit) : 25;
  const valueFlags = new Set(["--match", "--limit"]);
  const pos = args.filter((a, i, arr) => !a.startsWith("--") && !valueFlags.has(arr[i - 1] ?? ""));

  if (!pos.length || args.includes("--help") || args.includes("-h")) {
    console.log("usage: openark lookup <Class|Class::Method|field|symbol> [--match <regex>] [--src] [--limit <n>] [--json]");
    console.log("Instant (<150 ms) unified lookup: Windows client + Windows server + Linux reflect + decompile signature + existing OpenARK bindings.");
    return pos.length ? 0 : 2;
  }

  const res = lookupEngine(pos[0]!, { match, limit: Number.isFinite(limit) && limit > 0 ? limit : 25, includeSrc });
  if (json) console.log(JSON.stringify(res, null, 2));
  else console.log(formatLookup(res));
  const found = res.fields.length + res.methods.length + res.linuxSymbols.length + res.openarkUsages.length > 0;
  return found ? 0 : 1;
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)).catch((e) => commandError(String(e), wantsJson(process.argv.slice(2)))));
}

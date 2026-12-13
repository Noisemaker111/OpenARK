#!/usr/bin/env bun
// prologues.ts — every hook's expected prologue bytes checked against ShooterGame.exe (`bun ark-render/tools/prologues.ts`).
//
// 1. Scans the payload source (crates/ark-render/src) for every `*PROLOGUE*` byte-array const and pairs it with
//    the symbol it is read at, by name: `PROLOGUE_X` / `X_PROLOGUE` -> `SYM_X`, a bare `PROLOGUE` -> `SYM`
//    (same file first, then a crate-wide unique name). A prologue at an offset into a symbol says so on the
//    line above it: `// prologue-at: SYM_X + OFF_Y` (or `+ 0x1E0`). An unpaired prologue fails here, offline.
// 2. Where ShooterGame.pdb exists (ARK_DIR, the Steam install, or ~/.openark/ase-dev/ARK, as build.rs looks),
//    `cargo run -p arkpdb --example prologues` compares each one with the exe at the PDB's RVA and prints the
//    real bytes; anywhere else that step is skipped.
// A wrong prologue only failed live before (mod_panel's `sub rsp` was `48 83`, the exe has `48 81 ec imm32`).
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, relative, resolve } from "node:path";

const REPO = resolve(import.meta.dir, "..", "..");
export const PAYLOAD_SRC = join(REPO, "ark-render", "crates", "ark-render", "src");
const DEFAULT_GAME = String.raw`C:\Program Files (x86)\Steam\steamapps\common\ARK`;

export interface Prologue {
  name: string;
  /** `path/from/repo:line` of the const. */
  at: string;
  sym: string;
  offset: number;
  bytes: number[];
}

interface Const {
  name: string;
  file: string;
  line: number;
  value: string;
  /** Comment lines directly above the const. */
  above: string[];
}

// The type may be `[u8; 16]`, so a `[...]` group is skipped whole before the `=`.
const CONST = /^[ \t]*(?:pub(?:\([^)]*\))?\s+)?const\s+([A-Z][A-Z0-9_]*)\s*:(?:\[[^\]]*\]|[^=;[])*=\s*([^;]*);/gm;

function constsOf(file: string, text: string): Const[] {
  const out: Const[] = [];
  const lines = text.split("\n");
  for (const m of text.matchAll(CONST)) {
    const line = text.slice(0, m.index).split("\n").length;
    const above: string[] = [];
    for (let i = line - 2; i >= 0 && /^\s*\/\//.test(lines[i] ?? ""); i--) above.unshift((lines[i] ?? "").trim());
    out.push({ name: m[1]!, file, line, value: m[2]!.trim(), above });
  }
  return out;
}

const stripComments = (s: string) => s.replace(/\/\/[^\n]*/g, "");
const strValue = (v: string) => /^r?"([^"]*)"$/.exec(v.trim())?.[1];
const numValue = (v: string) => (/^(0x[0-9a-fA-F_]+|\d[\d_]*)(?:usize|u32|u64)?$/.test(v.trim()) ? Number(v.trim().replace(/_|usize|u32|u64/g, "")) : undefined);
const bytesValue = (v: string) => {
  const body = /^&?\[([\s\S]*)\]$/.exec(stripComments(v).trim())?.[1];
  if (body === undefined || !/^[\s,0-9a-fA-Fx]*$/.test(body)) return undefined;
  const parts = body.split(",").map((t) => t.trim()).filter(Boolean);
  return parts.every((p) => /^0x[0-9a-fA-F]{1,2}$/.test(p)) ? parts.map((p) => Number(p)) : undefined;
};

/** Every `*PROLOGUE*` byte const under `files`, paired with its symbol; `errors` lists the unpaired. */
export function scanPrologues(files: { path: string; text: string }[]): { prologues: Prologue[]; errors: string[] } {
  const all = files.flatMap((f) => constsOf(f.path, f.text));
  const byName = new Map<string, Const[]>();
  for (const c of all) byName.set(c.name, [...(byName.get(c.name) ?? []), c]);
  const lookup = (name: string, file: string): Const | string => {
    const same = all.find((c) => c.file === file && c.name === name);
    if (same) return same;
    const found = byName.get(name) ?? [];
    if (found.length === 0) return `no const ${name}`;
    if (new Set(found.map((c) => c.value)).size > 1) return `${name} is defined differently in ${found.map((c) => c.file).join(", ")}`;
    return found[0]!;
  };
  const prologues: Prologue[] = [];
  const errors: string[] = [];
  for (const c of all) {
    if (!c.name.includes("PROLOGUE")) continue;
    const bytes = bytesValue(c.value);
    if (!bytes) continue;
    const at = `${c.file}:${c.line}`;
    const pin = c.above.map((l) => /^\/\/\s*prologue-at:\s*([A-Z0-9_]+)\s*(?:\+\s*([A-Za-z0-9_]+))?\s*$/.exec(l)).find(Boolean);
    const symName = pin?.[1] ?? (c.name === "PROLOGUE" ? "SYM" : `SYM_${c.name.replace(/^PROLOGUE_|_PROLOGUE$/g, "")}`);
    const sym = lookup(symName, c.file);
    const symValue = typeof sym === "string" ? undefined : strValue(sym.value);
    if (typeof sym === "string" || symValue === undefined) {
      errors.push(
        `${at}: ${c.name} has no symbol (${typeof sym === "string" ? sym : `${symName} is not a string literal`}). ` +
          `Name it after its symbol const (PROLOGUE_X / X_PROLOGUE -> SYM_X) or put \`// prologue-at: SYM_X [+ OFF_Y]\` on the line above.`,
      );
      continue;
    }
    let offset = 0;
    if (pin?.[2]) {
      const lit = numValue(pin[2]);
      const off = lit === undefined ? lookup(pin[2], c.file) : lit;
      const n = typeof off === "number" ? off : typeof off === "string" ? undefined : numValue(off.value);
      if (n === undefined) {
        errors.push(`${at}: ${c.name}'s offset ${pin[2]} is not a number or a numeric const`);
        continue;
      }
      offset = n;
    }
    prologues.push({ name: c.name, at, sym: symValue, offset, bytes });
  }
  return { prologues, errors };
}

function rustFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) =>
    e.isDirectory() ? rustFiles(join(dir, e.name)) : e.name.endsWith(".rs") ? [join(dir, e.name)] : [],
  );
}

export function scanPayload(src = PAYLOAD_SRC) {
  const files = rustFiles(src).map((p) => ({ path: relative(REPO, p).replace(/\\/g, "/"), text: readFileSync(p, "utf8").replace(/\r\n/g, "\n") }));
  return scanPrologues(files);
}

/** The game folder holding ShooterGame.pdb, looked up as `ark-render/crates/ark-render/build.rs` does. */
export function arkDir(env = process.env, has = existsSync): string | undefined {
  const pdb = (g: string) => join(g, "ShooterGame", "Binaries", "Win64", "ShooterGame.pdb");
  const dev = env.USERPROFILE ? join(env.USERPROFILE, ".openark", "ase-dev", "ARK") : join(homedir(), ".openark", "ase-dev", "ARK");
  return [env.ARK_DIR, DEFAULT_GAME, dev].find((g): g is string => !!g && has(pdb(g)));
}

export const toTsv = (ps: Prologue[]) =>
  ps.map((p) => [p.name, p.at, p.sym, p.offset, p.bytes.map((b) => b.toString(16).padStart(2, "0")).join("")].join("\t")).join("\n") + "\n";

if (import.meta.main) {
  const { prologues, errors } = scanPayload();
  for (const e of errors) console.log(`BAD  ${e}`);
  console.log(`[prologues] ${prologues.length} hook prologues paired with their symbols, ${errors.length} unpaired`);
  if (errors.length) process.exit(1);
  const game = arkDir();
  const cargo = Bun.which("cargo");
  if (!game || !cargo) {
    console.log(`[prologues] exe check skipped: ${game ? "cargo not on PATH" : "no ShooterGame.pdb (set ARK_DIR to the game folder)"}`);
    process.exit(0);
  }
  const tmp = mkdtempSync(join(tmpdir(), "openark-prologues-"));
  try {
    const list = join(tmp, "prologues.tsv");
    writeFileSync(list, toTsv(prologues));
    const bin = join(game, "ShooterGame", "Binaries", "Win64");
    const p = Bun.spawnSync([cargo, "run", "--quiet", "--profile", "fast", "-p", "arkpdb", "--example", "prologues", "--", bin, list], {
      cwd: REPO,
      stdout: "inherit",
      stderr: "inherit",
    });
    process.exit(p.exitCode ?? 1);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

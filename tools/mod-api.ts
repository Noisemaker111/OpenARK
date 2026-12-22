// mod-api.ts — `openark mod check`'s static half: the mod's Rust source against the real game's
// API (ShooterGame.pdb / ShooterGameServer.pdb), in seconds, without launching ARK.
//
// What it catches, each of which otherwise surfaces only in the game as a feature that quietly
// does nothing:
//   reflect   server code (livemods, arkfix) reading a UPROPERTY by name: the name must exist in
//             ShooterGameServer and the Rust type must fit it (get_bool on a bool, f32 on a float,
//             no read wider than the field, no plain read of a bitfield).
//   symbols   every `?mangled` / `__imp_` name the client payload calls resolves in ShooterGame.pdb
//             (the same scan that builds ark_symbols.bin for Tiny).
//   bindings  every GAME_FIELDS / GAME_SIZES / GAME_VIRTUALS entry (`field::Class_Field`) exists in
//             ShooterGame.pdb, without the 4-minute payload build that otherwise finds out.
//   contract  every `arkmods <verb>` one side sends is a word the other side's source names
//             (a warning: a dropped message is sometimes deliberate).
// A name that is real but invisible to the PDB (a Blueprint-only property) says so on its line:
// `// bp-field`.
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import path from "node:path";

export const BP_MARKER = "// bp-field";

export interface Finding {
  check: "reflect" | "symbols" | "bindings" | "contract";
  level: "error" | "warn";
  at: string;
  msg: string;
}

// ---------------------------------------------------------------- Rust lexing

export interface StrLit {
  value: string;
  line: number;
  /** Byte offset of the opening quote. */
  at: number;
}

/**
 * Every string literal in Rust source, skipping comments, char/byte literals and lifetimes, and
 * reading raw strings (`r"…"`, `r#"…"#`) without escapes. A lexer that treats `'"'` or a raw
 * string ending in `\` as a string boundary loses sync and drops every literal after it.
 */
export function rustStrings(src: string): StrLit[] {
  const out: StrLit[] = [];
  let line = 1;
  let i = 0;
  const n = src.length;
  const isIdent = (c: string | undefined) => c !== undefined && /[A-Za-z0-9_]/.test(c);
  while (i < n) {
    const c = src[i]!;
    if (c === "\n") { line++; i++; continue; }
    if (c === "/" && src[i + 1] === "/") {
      while (i < n && src[i] !== "\n") i++;
      continue;
    }
    if (c === "/" && src[i + 1] === "*") {
      let depth = 1;
      i += 2;
      while (i < n && depth > 0) {
        if (src[i] === "\n") line++;
        if (src[i] === "/" && src[i + 1] === "*") { depth++; i += 2; continue; }
        if (src[i] === "*" && src[i + 1] === "/") { depth--; i += 2; continue; }
        i++;
      }
      continue;
    }
    // Raw string: r"…", r#"…"#, br"…" (not part of a longer identifier like `for"`).
    if ((c === "r" || (c === "b" && src[i + 1] === "r")) && !isIdent(src[i - 1])) {
      let j = c === "b" ? i + 2 : i + 1;
      let hashes = 0;
      while (src[j] === "#") { hashes++; j++; }
      if (src[j] === '"') {
        const close = '"' + "#".repeat(hashes);
        const end = src.indexOf(close, j + 1);
        const stop = end < 0 ? n : end;
        const value = src.slice(j + 1, stop);
        out.push({ value, line, at: j });
        for (const ch of value) if (ch === "\n") line++;
        i = stop + close.length;
        continue;
      }
    }
    if (c === "'") {
      // Char literal ('x', '\n', '\'', '"', '\u{..}') vs lifetime ('a).
      if (src[i + 1] === "\\") {
        let j = i + 2;
        if (src[j] === "u" && src[j + 1] === "{") j = src.indexOf("}", j) + 1;
        else j++;
        if (src[j] === "'") { i = j + 1; continue; }
      } else {
        const cp = src.codePointAt(i + 1);
        const w = cp !== undefined && cp > 0xffff ? 2 : 1;
        if (src[i + 1 + w] === "'") { i += 2 + w; continue; }
      }
      i++;
      continue;
    }
    if (c === '"') {
      const start = i;
      const startLine = line;
      let v = "";
      i++;
      while (i < n && src[i] !== '"') {
        if (src[i] === "\\") {
          const e = src[i + 1];
          if (e === "\n") { line++; i += 2; while (i < n && /\s/.test(src[i]!)) { if (src[i] === "\n") line++; i++; } continue; }
          v += e === "n" ? "\n" : e === "t" ? "\t" : e === "0" ? "\0" : e ?? "";
          i += 2;
          continue;
        }
        if (src[i] === "\n") line++;
        v += src[i];
        i++;
      }
      out.push({ value: v, line: startLine, at: start });
      i++;
      continue;
    }
    i++;
  }
  return out;
}

// ---------------------------------------------------------------- reflect (server)

/** ShooterGameServer fields by name: each distinct (type, size) with up to 3 example classes. */
export interface FieldIndex {
  fields: Record<string, { type: string; size: number; classes: string[] }[]>;
  classes: string[];
}

export function buildFieldIndex(matches: { class: string; field: string; type: string; size: number }[]): FieldIndex {
  const fields: FieldIndex["fields"] = {};
  const classes = new Set<string>();
  for (const m of matches) {
    classes.add(m.class);
    const list = (fields[m.field] ??= []);
    const hit = list.find((e) => e.type === m.type && e.size === m.size);
    if (hit) { if (hit.classes.length < 3) hit.classes.push(m.class); }
    else list.push({ type: m.type, size: m.size, classes: [m.class] });
  }
  return { fields, classes: [...classes].sort() };
}

export interface ReflectRef {
  at: string;
  fn: string;
  ty?: string;
  name: string;
  marked: boolean;
}

// Functions whose second argument is a UPROPERTY (or struct member) name.
const NAME_FNS = "get|set|get_bool|set_bool|get_fstring|get_fname|offset|bool_spec|object_array|u32_array|struct_array_info|struct_field_offset|struct_bool_spec|read_prop_string";
const REFLECT_RE = new RegExp(String.raw`reflect::(${NAME_FNS})(?:::<([^>]+(?:<[^>]*>)?)>)?\(`, "g");
const IS_A_RE = /reflect::is_a\(/g;

/** The `"name"` string literal that is the call's second argument, if it is a literal. */
function secondArgLiteral(src: string, open: number): string | undefined {
  let depth = 0;
  for (let i = open; i < src.length; i++) {
    const c = src[i];
    if (c === "(" || c === "[" || c === "{") depth++;
    else if (c === ")" || c === "]" || c === "}") { if (--depth === 0) return undefined; }
    else if (c === "," && depth === 1) {
      const m = /^\s*"([A-Za-z0-9_]+)"/.exec(src.slice(i + 1, i + 200));
      return m?.[1];
    }
  }
  return undefined;
}

function lineAt(src: string, idx: number): number {
  let l = 1;
  for (let i = 0; i < idx; i++) if (src.charCodeAt(i) === 10) l++;
  return l;
}

export function reflectRefs(file: string, src: string): { names: ReflectRef[]; classes: ReflectRef[] } {
  const lines = src.split("\n");
  const names: ReflectRef[] = [];
  const classes: ReflectRef[] = [];
  for (const m of src.matchAll(REFLECT_RE)) {
    const name = secondArgLiteral(src, m.index! + m[0].length - 1);
    if (!name) continue;
    const ln = lineAt(src, m.index!);
    names.push({ at: `${file}:${ln}`, fn: m[1]!, ty: m[2], name, marked: (lines[ln - 1] ?? "").includes(BP_MARKER) });
  }
  for (const m of src.matchAll(IS_A_RE)) {
    const name = secondArgLiteral(src, m.index! + m[0].length - 1);
    if (!name) continue;
    const ln = lineAt(src, m.index!);
    classes.push({ at: `${file}:${ln}`, fn: "is_a", name, marked: (lines[ln - 1] ?? "").includes(BP_MARKER) });
  }
  return { names, classes };
}

const RUST_SIZE: Record<string, number> = { u8: 1, i8: 1, bool: 1, u16: 2, i16: 2, u32: 4, i32: 4, f32: 4, u64: 8, i64: 8, f64: 8, usize: 8, isize: 8, WeakPtr: 8 };
const isBit = (t: string) => /:\d+@bit\d+$/.test(t);
const isBool = (t: string) => t === "Bool8" || isBit(t);
const isFloat = (t: string) => t === "F32" || t === "F64";
const isIntScalar = (t: string) => /^(I32|U32|UChar|Char|UShort|Short|ULong|Long|UQuad|Quad|I64|U64|Bool8)$/.test(t) || isBit(t) || t.startsWith("TEnumAsByte");

/** Why `fn<ty>` cannot be reading a field of this type, or undefined when it fits. */
export function typeMismatch(fn: string, ty: string | undefined, f: { type: string; size: number }): string | undefined {
  if (fn === "get_bool" || fn === "set_bool" || fn === "bool_spec" || fn === "struct_bool_spec") return isBool(f.type) ? undefined : `${fn} on a ${f.type}`;
  if (fn === "get_fstring") return f.type === "FString" ? undefined : `get_fstring on a ${f.type}`;
  if (fn === "get_fname") return f.type === "FName" ? undefined : `get_fname on a ${f.type}`;
  if ((fn === "get" || fn === "set") && ty) {
    if (isBit(f.type)) return `${fn}::<${ty}> on a bitfield (${f.type}) ignores its bit mask; use ${fn}_bool`;
    const size = RUST_SIZE[ty];
    if (size !== undefined && size > f.size) return `${fn}::<${ty}> reads ${size} bytes from a ${f.size}-byte ${f.type}`;
    if ((ty === "f32" || ty === "f64") && isIntScalar(f.type)) return `${fn}::<${ty}> on an integer ${f.type}`;
    if (/^[iu](8|16|32|64)$/.test(ty) && isFloat(f.type)) return `${fn}::<${ty}> on a float ${f.type}`;
    if (ty === "WeakPtr" && !f.type.startsWith("TWeakObjectPtr")) return `get::<WeakPtr> on a ${f.type}`;
  }
  return undefined;
}

/** Closest names: case-insensitive match first, then by edit distance (at most 3). */
export function didYouMean(name: string, all: Iterable<string>, max = 3): string[] {
  const lower = name.toLowerCase();
  const scored: [number, string][] = [];
  for (const c of all) {
    if (Math.abs(c.length - name.length) > 4) continue;
    if (c.toLowerCase() === lower) { scored.push([0, c]); continue; }
    const d = editDistance(lower, c.toLowerCase(), 4);
    if (d <= 4) scored.push([d, c]);
  }

  return scored.sort((a, b) => a[0] - b[0] || a[1].localeCompare(b[1])).slice(0, max).map(([, c]) => c);
}

function editDistance(a: string, b: string, cap: number): number {
  let prev = Array.from({ length: b.length + 1 }, (_, j) => j);
  for (let i = 1; i <= a.length; i++) {
    const cur = [i];
    let rowMin = i;
    for (let j = 1; j <= b.length; j++) {
      cur[j] = Math.min(prev[j]! + 1, cur[j - 1]! + 1, prev[j - 1]! + (a[i - 1] === b[j - 1] ? 0 : 1));
      rowMin = Math.min(rowMin, cur[j]!);
    }
    if (rowMin > cap) return cap + 1;
    prev = cur;
  }
  return prev[b.length]!;
}

export function checkReflect(refs: { names: ReflectRef[]; classes: ReflectRef[] }, idx: FieldIndex): Finding[] {
  const out: Finding[] = [];
  const classSet = new Set(idx.classes);
  for (const r of refs.names) {
    if (r.marked) continue;
    const hits = idx.fields[r.name];
    const call = `${r.fn}${r.ty ? `::<${r.ty}>` : ""}("${r.name}")`;
    if (!hits) {
      const hint = didYouMean(r.name, Object.keys(idx.fields));
      out.push({ check: "reflect", level: "error", at: r.at, msg: `${call}: no field "${r.name}" in ShooterGameServer${hint.length ? `; did you mean ${hint.map((h) => `${h} (${idx.fields[h]![0]!.classes[0]}, ${idx.fields[h]![0]!.type})`).join(", ")}?` : ""} (Blueprint-only? mark the line ${BP_MARKER})` });
      continue;
    }
    const why = hits.map((h) => typeMismatch(r.fn, r.ty, h));
    if (why.every((w) => w)) out.push({ check: "reflect", level: "error", at: r.at, msg: `${call}: ${why[0]} (${hits[0]!.classes.join(", ")})` });
  }
  for (const r of refs.classes) {
    if (r.marked || classSet.has(r.name) || classSet.has(`A${r.name}`) || classSet.has(`U${r.name}`)) continue;
    out.push({ check: "reflect", level: "warn", at: r.at, msg: `is_a("${r.name}"): no such native class in ShooterGameServer (fine for a Blueprint class; check the spelling)` });
  }
  return out;
}

// ---------------------------------------------------------------- contract (arkmods verbs)

export interface Verb { verb: string; at: string }

const VERB = /^([a-z][a-z0-9_]*)(?:[\s|]|\{|$)/;

/**
 * Verbs a side sends, read from the literal that starts each message: on the client every
 * `"arkmods <verb> ..."` literal (the server channel's prefix), on the server the first literal
 * inside each `players::send(..)` call (`"verb ..."` or `format!("verb ...")`).
 */
export function sentVerbs(side: "client" | "server", file: string, src: string): Verb[] {
  const out: Verb[] = [];
  const lits = rustStrings(src);
  if (side === "client") {
    for (const s of lits) {
      const m = /^arkmods ([a-z][a-z0-9_]*)(?:\s|\{|$)/.exec(s.value);
      if (m) out.push({ verb: m[1]!, at: `${file}:${s.line}` });
    }
    return out;
  }
  for (const m of src.matchAll(/players::send\(/g)) {
    const close = callEnd(src, m.index! + m[0].length - 1);
    const lit = lits.find((s) => s.at > m.index! && s.at < close);
    const v = lit && VERB.exec(lit.value);
    if (v) out.push({ verb: v[1]!, at: `${file}:${lit.line}` });
  }
  return out;
}

function callEnd(src: string, open: number): number {
  let depth = 0;
  for (let i = open; i < src.length; i++) {
    if (src[i] === "(") depth++;
    else if (src[i] === ")" && --depth === 0) return i;
  }
  return src.length;
}

/** Every literal word a side's source contains (a handler matches its verbs as literals). */
export function literalWords(srcs: string[]): Set<string> {
  const words = new Set<string>();
  for (const src of srcs) for (const s of rustStrings(src)) {
    const m = VERB.exec(s.value.replace(/^arkmods /, ""));
    if (m) words.add(m[1]!);
  }
  return words;
}

/** Verbs one side sends that the other side's source never names: a message nobody handles. */
export function checkContract(client: { file: string; src: string }[], server: { file: string; src: string }[]): Finding[] {
  const out: Finding[] = [];
  const words = { client: literalWords(client.map((f) => f.src)), server: literalWords(server.map((f) => f.src)) };
  for (const [from, to, files] of [["client", "server", client], ["server", "client", server]] as const) {
    const seen = new Set<string>();
    for (const f of files) for (const v of sentVerbs(from, f.file, f.src)) {
      if (words[to].has(v.verb) || seen.has(v.verb)) continue;
      seen.add(v.verb);
      const hint = didYouMean(v.verb, words[to], 2);
      out.push({ check: "contract", level: "warn", at: v.at, msg: `the ${from} sends "${v.verb}", but no ${to} source names "${v.verb}"${hint.length ? `; did you mean ${hint.join(", ")}?` : ""}` });
    }
  }
  return out;
}

// ---------------------------------------------------------------- sources and caches

export function rustFiles(dir: string): string[] {
  if (!existsSync(dir)) return [];
  if (statSync(dir).isFile()) return dir.endsWith(".rs") ? [dir] : [];
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) =>
    e.isDirectory() ? (e.name === "target" ? [] : rustFiles(path.join(dir, e.name))) : e.name.endsWith(".rs") ? [path.join(dir, e.name)] : [],
  );
}

export function readSources(root: string, dirs: string[]): { file: string; src: string }[] {
  return dirs.flatMap((d) => rustFiles(path.join(root, d))).map((p) => ({
    file: path.relative(root, p).replace(/\\/g, "/"),
    src: readFileSync(p, "utf8").replace(/\r\n/g, "\n"),
  }));
}

export const CLIENT_SRC = ["ark-render/crates/ark-render/src", "ark-render/crates/ark-ui/src"];
export const SERVER_SRC = ["ark-render/crates/livemods/src", "ark-render/crates/arkfix/src"];

export function apiCacheDir(): string {
  return path.join(process.env.OPENARK_CACHE || path.join(homedir(), ".cache", "openark"), "mod-api");
}

/** Cache key for a PDB: its size and mtime (a new game build is a new file). */
export function pdbKey(pdb: string): string {
  const s = statSync(pdb);
  return `${path.basename(pdb, ".pdb")}-${s.size}-${Math.round(s.mtimeMs)}`;
}

/** Content hash over a list of files (sorted by path) plus optional extra salt strings. */
export function filesContentKey(files: string[], extra: string[] = [], rootDir = rootFallback(files)): string {
  const h = createHash("sha256");
  for (const e of extra) h.update(e).update("\0");
  const sorted = [...files].sort();
  for (const f of sorted) {
    const rel = rootDir ? path.relative(rootDir, f).replace(/\\/g, "/") : f.replace(/\\/g, "/");
    h.update(rel).update("\0").update(existsSync(f) ? readFileSync(f) : "<missing>").update("\0");
  }
  return h.digest("hex").slice(0, 20);
}

function rootFallback(files: string[]): string {
  return files.length ? path.dirname(files[0]!) : "";
}

/** Content hash over an already-read `{ file, src }[]` source list plus optional salt strings. */
export function sourcesContentKey(sources: { file: string; src: string }[], extra: string[] = []): string {
  const h = createHash("sha256");
  for (const e of extra) h.update(e).update("\0");
  for (const s of [...sources].sort((a, b) => a.file.localeCompare(b.file))) {
    h.update(s.file).update("\0").update(s.src).update("\0");
  }
  return h.digest("hex").slice(0, 20);
}

function readCachedJson<T>(file: string, key: string): T | null {
  try {
    const raw = JSON.parse(readFileSync(file, "utf8")) as { key?: string; value?: T };
    return raw.key === key && raw.value !== undefined ? raw.value : null;
  } catch {
    return null;
  }
}

function writeCachedJson<T>(file: string, key: string, value: T): void {
  mkdirSync(path.dirname(file), { recursive: true });
  writeFileSync(file, JSON.stringify({ key, value }));
}

function selfHash(): string {
  try {
    return createHash("sha256").update(readFileSync(new URL(import.meta.url))).digest("hex").slice(0, 12);
  } catch {
    return "0";
  }
}

function arkpdbInputs(root: string): string[] {
  const dir = path.join(root, "games/evolved/arkpdb");
  const out = [path.join(dir, "Cargo.toml"), path.join(root, "Cargo.lock")];
  out.push(...rustFiles(path.join(dir, "src")), ...rustFiles(path.join(dir, "examples")));
  return out;
}

/** The server field index for `pdb`, dumped once per PDB with `pdbscan sdk search-field` and cached. */
export function serverFieldIndex(pdb: string, pdbscan: string): { index: FieldIndex; ms: number; cached: boolean } {
  const t0 = performance.now();
  const dir = apiCacheDir();
  const file = path.join(dir, `${pdbKey(pdb)}.fields.json`);
  if (existsSync(file)) return { index: JSON.parse(readFileSync(file, "utf8")), ms: Math.round(performance.now() - t0), cached: true };
  const r = Bun.spawnSync([pdbscan, pdb, "sdk", "search-field", "", "--all", "--json", "--limit", "100000000"], { stdout: "pipe", stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(`pdbscan search-field failed: ${new TextDecoder().decode(r.stderr).slice(-600)}`);
  const dump = JSON.parse(new TextDecoder().decode(r.stdout)) as { matches: { class: string; field: string; type: string; size: number }[] };
  const index = buildFieldIndex(dump.matches);
  mkdirSync(dir, { recursive: true });
  writeFileSync(file, JSON.stringify(index));
  return { index, ms: Math.round(performance.now() - t0), cached: false };
}

// ---------------------------------------------------------------- the whole static pass

export interface ApiStep {
  name: string;
  ms: number;
  /** What was checked, or why it was skipped. */
  note: string;
  skipped?: boolean;
}

export interface ApiReport {
  ok: boolean;
  findings: Finding[];
  steps: ApiStep[];
  ms: number;
}

async function exec(cmd: string[], cwd: string): Promise<{ code: number; out: string; ms: number }> {
  const t0 = performance.now();
  const p = Bun.spawn(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  const [out, err] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
  const code = await p.exited;
  return { code, out: out + err, ms: Math.round(performance.now() - t0) };
}

/** `cargo build` the arkpdb examples (fast profile) when inputs changed, else reuse cached binaries. */
async function buildExamples(root: string, names: string[]): Promise<{ exes: Record<string, string>; ms: number; log: string; ok: boolean; cached: boolean; key: string }> {
  const t0 = performance.now();
  const key = filesContentKey(arkpdbInputs(root), ["arkpdb-ex", ...names], root);
  const cacheFile = path.join(apiCacheDir(), "arkpdb-examples.json");
  const hit = readCachedJson<Record<string, string>>(cacheFile, key);
  if (hit && names.every((n) => hit[n] && existsSync(hit[n]!))) {
    return { exes: hit, ms: Math.round(performance.now() - t0), log: "", ok: true, cached: true, key };
  }
  const cargo = Bun.which("cargo.exe") ?? Bun.which("cargo") ?? "cargo";
  const r = await exec([cargo, "build", "--profile", "fast", "-p", "arkpdb", ...names.flatMap((n) => ["--example", n]), "--message-format=json-render-diagnostics"], root);
  const exes: Record<string, string> = {};
  for (const line of r.out.split("\n")) {
    if (!line.startsWith("{")) continue;
    try {
      const a = JSON.parse(line) as { reason?: string; executable?: string; target?: { name: string; kind: string[] } };
      if (a.reason === "compiler-artifact" && a.executable && a.target?.kind.includes("example")) exes[a.target.name] = a.executable;
    } catch { /* not a cargo message */ }
  }
  const ok = r.code === 0 && names.every((n) => Boolean(exes[n]));
  if (ok) {
    // Persist binaries in the shared user cache so future worktrees never rebuild arkpdb examples after old worktrees are pruned.
    const binDir = path.join(apiCacheDir(), "bin", key);
    mkdirSync(binDir, { recursive: true });
    const persisted: Record<string, string> = {};
    for (const n of names) {
      const src = exes[n]!;
      const dst = path.join(binDir, path.basename(src));
      try {
        copyFileSync(src, dst);
        persisted[n] = dst;
      } catch {
        persisted[n] = src;
      }
    }
    writeCachedJson(cacheFile, key, persisted);
    return { exes: persisted, ms: r.ms, ok: true, log: "", cached: false, key };
  }
  return { exes, ms: r.ms, ok: r.code === 0, log: r.out.split("\n").filter((l) => /^(error|warning: unused)|-->/.test(l)).slice(0, 30).join("\n"), cached: false, key };
}

/**
 * Ensures pre-generated `rhi.rs` + `game.rs` exist in the shared cache for the current `arkpdb` +
 * local `ShooterGame.pdb`, so `openark dev-check` can cross-check `ark-render` on any Linux Boat
 * sandbox without transferring the 336 MB PDB.
 */
export async function ensurePregenBindings(root: string): Promise<{ dir: string; key: string; cached: boolean } | null> {
  const { arkDir } = await import("../ark-render/tools/prologues.ts");
  const game = arkDir();
  const clientPdb = game ? path.join(game, "ShooterGame", "Binaries", "Win64", "ShooterGame.pdb") : undefined;
  if (!clientPdb || !existsSync(clientPdb)) return null;
  const arkpdbKey = filesContentKey(arkpdbInputs(root), ["arkpdb-ex", "payload_symbols", "game_bindings"], root);
  const key = `${pdbKey(clientPdb)}-${arkpdbKey}`;
  const dir = path.join(apiCacheDir(), "bindings", key);
  if (existsSync(path.join(dir, "rhi.rs")) && existsSync(path.join(dir, "game.rs"))) {
    return { dir, key, cached: true };
  }
  const b = await buildExamples(root, ["payload_symbols", "game_bindings"]);
  if (!b.ok || !b.exes.game_bindings) return null;
  const r = await exec([b.exes.game_bindings, clientPdb, "--emit", dir], root);
  if (r.code !== 0 || !existsSync(path.join(dir, "rhi.rs")) || !existsSync(path.join(dir, "game.rs"))) return null;
  return { dir, key, cached: false };
}

/** Whether `arkpdb` examples need a Cargo build right now (lets `mod check` avoid fighting Cargo's lock). */
export function arkpdbExamplesCached(root: string, names: string[] = ["payload_symbols", "game_bindings"]): boolean {
  const key = filesContentKey(arkpdbInputs(root), ["arkpdb-ex", ...names], root);
  const hit = readCachedJson<Record<string, string>>(path.join(apiCacheDir(), "arkpdb-examples.json"), key);
  return Boolean(hit && names.every((n) => hit[n] && existsSync(hit[n]!)));
}

/**
 * Every static check against the installed game's PDBs. Client checks need ShooterGame.pdb
 * (Steam install or the dev copy), server checks ShooterGameServer.pdb; a check whose PDB is not
 * on this PC is reported as skipped, never as passed. Each sub-check caches its findings by
 * content hash of every file it reads plus the PDB size/mtime, so untouched checks take ms while
 * any source edit re-runs the full check.
 */
export async function apiCheck(root: string): Promise<ApiReport> {
  const t0 = performance.now();
  const findings: Finding[] = [];
  const steps: ApiStep[] = [];
  const { localPdb } = await import("./openark-pdb.ts");
  const { resolvePdbscanPath } = await import("../ark-render/tools/lib/env.ts");
  const { arkDir, PAYLOAD_SRC } = await import("../ark-render/tools/prologues.ts");
  const { payloadFiles, templateNames } = await import("../ark-render/tools/symbols.ts");

  const ruleVer = selfHash();
  const cacheDir = apiCacheDir();
  const game = arkDir();
  const clientPdb = game ? path.join(game, "ShooterGame", "Binaries", "Win64", "ShooterGame.pdb") : undefined;
  const clientPdbKey = clientPdb && existsSync(clientPdb) ? pdbKey(clientPdb) : "";
  const pFiles = payloadFiles();
  const arkpdbKey = clientPdb ? filesContentKey(arkpdbInputs(root), ["arkpdb-ex", "payload_symbols", "game_bindings"], root) : "";
  const symCacheFile = path.join(cacheDir, "symbols-result.json");
  const bindCacheFile = path.join(cacheDir, "bindings-result.json");
  const symKey = clientPdbKey
    ? sourcesContentKey(pFiles.map((f) => ({ file: f.path, src: f.text })), [ruleVer, clientPdbKey, arkpdbKey])
    : "";
  const bindKey = clientPdbKey ? `${ruleVer}-${clientPdbKey}-${arkpdbKey}` : "";
  const symHit = symKey ? readCachedJson<{ findings: Finding[]; note: string }>(symCacheFile, symKey) : null;
  const bindHit = bindKey ? readCachedJson<{ findings: Finding[]; note: string }>(bindCacheFile, bindKey) : null;
  // Only invoke Cargo for arkpdb when symbols or bindings actually need to run.
  const needRust = Boolean(clientPdb && (!symHit || !bindHit));
  const rust = needRust ? buildExamples(root, ["payload_symbols", "game_bindings"]) : undefined;

  let t = performance.now();
  const client = readSources(root, CLIENT_SRC);
  const server = readSources(root, SERVER_SRC);
  const serverPdb = localPdb("server").pdb;
  const pdbscan = resolvePdbscanPath(path.join(root, "ark-render"));
  if (serverPdb && pdbscan.exists) {
    const sKey = sourcesContentKey(server, [ruleVer, pdbKey(serverPdb)]);
    const rCacheFile = path.join(cacheDir, "reflect-result.json");
    const rHit = readCachedJson<{ findings: Finding[]; note: string }>(rCacheFile, sKey);
    if (rHit) {
      findings.push(...rHit.findings);
      steps.push({ name: "reflect", ms: Math.round(performance.now() - t), note: `${rHit.note} (cached)` });
    } else {
      const idx = serverFieldIndex(serverPdb, pdbscan.path);
      const refs = { names: [] as ReflectRef[], classes: [] as ReflectRef[] };
      for (const f of server) {
        const r = reflectRefs(f.file, f.src);
        refs.names.push(...r.names);
        refs.classes.push(...r.classes);
      }
      const rFindings = checkReflect(refs, idx.index);
      const note = `${refs.names.length} UPROPERTY reads + ${refs.classes.length} is_a in livemods/arkfix vs ShooterGameServer.pdb${idx.cached ? "" : ` (field index built once, ${idx.ms} ms)`}`;
      writeCachedJson(rCacheFile, sKey, { findings: rFindings, note });
      findings.push(...rFindings);
      steps.push({ name: "reflect", ms: Math.round(performance.now() - t), note });
    }
  } else {
    steps.push({ name: "reflect", ms: 0, skipped: true, note: serverPdb ? `pdbscan not built (${pdbscan.path})` : "no ShooterGameServer.pdb on this PC" });
  }
  t = performance.now();
  findings.push(...checkContract(client, server));
  steps.push({ name: "contract", ms: Math.round(performance.now() - t), note: "arkmods verbs each side sends vs the other side's source" });

  t = performance.now();
  for (const line of templateNames(pFiles)) {
    const [at, ...name] = line.split(" ");
    findings.push({ check: "symbols", level: "error", at: at!, msg: `${name.join(" ")} is a format! template: ark_symbols.bin holds only literal names, write each one out` });
  }
  if (!clientPdb) {
    steps.push({ name: "symbols", ms: 0, skipped: true, note: "no ShooterGame.pdb on this PC (set ARK_DIR)" });
    steps.push({ name: "bindings", ms: 0, skipped: true, note: "no ShooterGame.pdb on this PC (set ARK_DIR)" });
  } else if (symHit && bindHit) {
    findings.push(...symHit.findings, ...bindHit.findings);
    steps.push({ name: "symbols", ms: Math.round(performance.now() - t), note: `${symHit.note} (cached)` });
    steps.push({ name: "bindings", ms: 0, note: `${bindHit.note} (cached)` });
  } else {
    const b = await rust!;
    if (!b.ok || !b.exes.payload_symbols || !b.exes.game_bindings) {
      findings.push({ check: "symbols", level: "error", at: "games/evolved/arkpdb", msg: `arkpdb examples did not build:\n${b.log}` });
    } else {
      const symRun = symHit ? null : exec([b.exes.payload_symbols, path.dirname(clientPdb), path.relative(root, PAYLOAD_SRC)], root);
      const bindRun = bindHit ? null : exec([b.exes.game_bindings, clientPdb], root);
      const [sym, bind] = await Promise.all([symRun, bindRun]);
      if (symHit) {
        findings.push(...symHit.findings);
        steps.push({ name: "symbols", ms: 0, note: `${symHit.note} (cached)` });
      } else if (sym) {
        const sFindings: Finding[] = [];
        for (const m of sym.out.matchAll(/^BAD\s+(\S+(?:, \S+)*) (\S+)(.*)$/gm)) {
          sFindings.push({ check: "symbols", level: "error", at: m[1]!, msg: `${m[2]} is not in ShooterGame.pdb${m[3]} (find the real name: openark pdb client find <Class::Method>)` });
        }
        const symSummary = /\[symbols\] (.*)/.exec(sym.out)?.[1] ?? sym.out.trim().split("\n").at(-1) ?? "";
        const note = `${symSummary}${b.cached ? " (arkpdb cached)" : ` (build ${b.ms} ms)`}`;
        writeCachedJson(symCacheFile, symKey, { findings: sFindings, note: symSummary });
        findings.push(...sFindings);
        steps.push({ name: "symbols", ms: Math.round(performance.now() - t), note });
      }
      if (bindHit) {
        findings.push(...bindHit.findings);
        steps.push({ name: "bindings", ms: 0, note: `${bindHit.note} (cached)` });
      } else if (bind) {
        const bFindings: Finding[] = [];
        for (const m of bind.out.matchAll(/^BAD (.*)$/gm)) bFindings.push({ check: "bindings", level: "error", at: "games/evolved/arkpdb/src/bindings.rs", msg: m[1]! });
        if (bind.code !== 0 && !/^BAD /m.test(bind.out)) bFindings.push({ check: "bindings", level: "error", at: "games/evolved/arkpdb/examples/game_bindings.rs", msg: bind.out.trim().slice(-600) });
        const note = /^ok (.*)/m.exec(bind.out)?.[1] ?? "failed";
        if (bind.code === 0) writeCachedJson(bindCacheFile, bindKey, { findings: bFindings, note });
        findings.push(...bFindings);
        steps.push({ name: "bindings", ms: bind.ms, note });
      }
    }
  }
  return { ok: !findings.some((f) => f.level === "error"), findings, steps, ms: Math.round(performance.now() - t0) };
}

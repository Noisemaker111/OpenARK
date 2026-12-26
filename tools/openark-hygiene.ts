// openark-hygiene.ts — fail-closed root docs + docs/ + doc-drift + code-pattern gate. No line-count
// limits (Jon 12/14: removed; size is findable and fixable, a cap only made agents split files).
//   (a) At repo root, only README.md and AGENTS.md (no STATE.md diary). Research/notes belong in docs/**/*.md.
//   (b) Zero stale detour contradictions in README.md, AGENTS.md.
//   (c) No new raw offset arithmetic on a game pointer in feature code (diff vs origin/main): name the
//       field in games/evolved/ark-server-abi or the generated PDB map instead (offset-lint.ts).
//   (e) Rails ratchet (Stage 5.3b): per-file ceilings for transmute / raw pointer casts /
//       < 0x10000 validity literals in .rs under ark-render/ + installer/ only, in
//       tools/hygiene-rails-baseline.json (ceilings only shrink via `--tighten`; new files must be zero).
//   (e2) Heuristics ratchet: per-file ceilings for string-literal `.contains("...")` heuristics in
//       non-test .rs under games/evolved/ark-server/src/, in tools/hygiene-heuristics-baseline.json
//       (test modules/comments stripped, path/char/punctuation contains excluded; ceilings only shrink).
//   (f) No hand-built FString over Rust memory: an `FString { data: <non-null>, .. }` literal outside
//       ark-render's `ue/` fails (the game frees by-value FStrings with FMemory::Free; see ue/fstring.rs).
//   (f) README.md "What OpenARK does" map: every Code path exists and every `openark`/`vps`/`ark`/
//       `OpenARK.exe`/`bun run` command in How is a real command (CAPABILITY_COMMAND_SOURCES).
//   (g) Doc freshness: every backticked repo path, relative markdown link, and documented `openark`/
//       `bun` command in README.md and AGENTS.md exists (plus relative markdown links in docs/*.md).
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { commandError, wantsJson } from "./openark-shared";
import { addedLinesVsMain, findOffsetArithmetic, OFFSET_FIX, type AddedLine } from "./offset-lint";
import { checkPanelDistFreshness, PANEL_REBUILD_CMD } from "../ark-render/tools/lib/panel-dist.ts";
import { driftRoots, isDriftScoped, scanFile } from "./stock-drift";
import { checkModInfra } from "./mod-infra";

export const HYGIENE_DOC_FILES = [
  "README.md",
  "AGENTS.md",
] as const;

const ALLOWED_MD_FILES = new Set<string>(HYGIENE_DOC_FILES);

export const BANNED_DOC_PHRASES = [
  "Deleted legacy renderer",
  "live.wgsl / wgpu simulator crates were removed",
  "pass-by-pass Vulkan proof",
  "real-shader Vulkan path above is the only renderer",
  "ember-router/",
] as const;

export const HYGIENE_RAILS_BASELINE_FILE = "tools/hygiene-rails-baseline.json";
const RAILS_ROOTS = ["ark-render", "installer"] as const;

export const HYGIENE_HEURISTICS_BASELINE_FILE = "tools/hygiene-heuristics-baseline.json";
/** Per-file ceilings for float literals in server gameplay code that cite no stock function (tools/stock-drift.ts). */
export const HYGIENE_DRIFT_BASELINE_FILE = "tools/hygiene-drift-baseline.json";
const DRIFT_FIX = "Name the stock function the value comes from in a comment beside it (find it with openark pdb server src <Class::Function>), or delete the invented rule. openark rust-loop drift <file> lists each value";
const HEURISTICS_SRC_ROOT = "games/evolved/ark-server/src";
const PANEL_BLOOD_ROOT = "blood/panel";
const PANEL_SECRET_FIX = "Generate fresh random credentials via std.sys.Random or read from env/DB; never commit fixed default passwords, RCON passwords, or salts in blood/panel/*.blood";
const BANNED_PANEL_SECRETS = ["ClusterSecretPW", "AdminSecretPW", "0123456789abcdef"] as const;

export interface PanelSecretHit {
  line: number;
  detail: string;
}

/** Detect hardcoded default passwords, RCON passwords, or static salts in non-test blood/panel/*.blood files. */
export function findPanelHardcodedSecrets(text: string): PanelSecretHit[] {
  const hits: PanelSecretHit[] = [];
  const lines = text.split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    const raw = lines[i]!;
    const trimmed = raw.trim();
    if (trimmed.startsWith("//")) continue;
    const code = raw.replace(/\/\/.*$/, "");
    for (const banned of BANNED_PANEL_SECRETS) {
      if (code.includes(`"${banned}"`)) {
        hits.push({ line: i + 1, detail: `hardcoded default secret literal "${banned}"` });
      }
    }
    if (/\brcon_password\s*:\s*"[^"]+"/.test(code)) {
      hits.push({ line: i + 1, detail: "hardcoded non-empty string literal in rcon_password" });
    }
    const cfgMatch = /\bset_config\(\s*(CFG_ADMIN_PASSWORD|CFG_SERVER_PASSWORD|CFG_FRIENDS_SALT)\s*,\s*"([^"]+)"/.exec(code);
    if (cfgMatch) {
      hits.push({ line: i + 1, detail: `hardcoded non-empty literal passed to set_config(${cfgMatch[1]}, ...)` });
    }
    const seedMatch = /\bseed_defaults\(([^)]*)\)/.exec(code);
    if (seedMatch) {
      const args = seedMatch[1]!.split(",").map((s) => s.trim());
      for (const idx of [1, 2, 3]) {
        const arg = args[idx];
        if (arg && /^"[^"]+"$/.test(arg)) {
          hits.push({ line: i + 1, detail: `hardcoded secret literal in seed_defaults() argument ${idx + 1}` });
        }
      }
    }
  }
  return hits;
}
export type HeuristicsBaseline = Record<string, number>;

export type RailPatternName = "transmute" | "ptr_cast" | "validity_literal";
export const RAIL_PATTERN_NAMES = ["transmute", "ptr_cast", "validity_literal"] as const satisfies readonly RailPatternName[];
export type RailCounts = Record<RailPatternName, number>;
export type RailsBaseline = Record<string, Partial<RailCounts>>;

const SKIP_WALK_DIRS = new Set([".git", "target", "node_modules", ".runs", ".cache", ".tear-failures"]);

export interface HygieneCheck {
  id: string;
  ok: boolean;
  detail: string;
}

export interface HygieneReport {
  ok: boolean;
  checks: HygieneCheck[];
  violations: string[];
}

/** The repo's own files under `dir` (tracked, plus untracked that git does not ignore): agent worktrees,
 *  build output and other ignored trees inside the checkout are not the repo. Falls back to a plain walk. */
function walkFiles(dir: string): string[] {
  const r = spawnSync("git", ["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "."], { cwd: dir, encoding: "utf8" });
  if (r.status === 0) {
    return r.stdout
      .split("\0")
      .filter(Boolean)
      .map((f) => path.join(dir, f))
      .filter((f) => existsSync(f))
      .sort();
  }
  return walkFs(dir);
}

function walkFs(dir: string): string[] {
  const out: string[] = [];
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true, encoding: "utf8" });
  } catch {
    return out;
  }
  for (const e of entries) {
    if (e.isDirectory() && SKIP_WALK_DIRS.has(e.name)) continue;
    const p = path.join(dir, e.name);
    if (e.isDirectory()) out.push(...walkFs(p));
    else if (e.isFile()) out.push(p);
  }
  return out.sort();
}

/** Pure per-text rails counter: line-by-line, skipping lines whose trimmed text starts with `//`. */
export function countRailPatterns(text: string): RailCounts {
  const counts: RailCounts = { transmute: 0, ptr_cast: 0, validity_literal: 0 };
  for (const line of text.split(/\r?\n/)) {
    if (line.trim().startsWith("//")) continue;
    counts.transmute += [...line.matchAll(/\btransmute(_copy)?\b/g)].length;
    counts.ptr_cast += [...line.matchAll(/\bas \*(?:const|mut)\b/g)].length;
    counts.validity_literal += [...line.matchAll(/<\s*0x10000\b/g)].length;
    counts.validity_literal += [...line.matchAll(/>=?\s*0x10000\b/g)].length;
  }
  return counts;
}

/** Rails-exempt paths: helpers/games, generated/target, and test code (path segment or basename). */
export function isRailsExemptPath(relPath: string): boolean {
  const r = relPath.replace(/\\/g, "/");
  if (r.startsWith("helpers/") || r.startsWith("games/")) return true;
  if (r.includes("/generated/") || r.includes("/target/") || r.startsWith("generated/") || r.startsWith("target/")) return true;
  if (/(^|\/)tests?\//.test(r)) return true;
  const base = r.split("/").at(-1) ?? r;
  return base.startsWith("test") || base.includes("_test");
}

/** Rails scope: .rs files under ark-render/ or installer/ only, minus exempt paths. */
export function isRailsScopedPath(relPath: string): boolean {
  const r = relPath.replace(/\\/g, "/");
  if (!r.endsWith(".rs") || isRailsExemptPath(r)) return false;
  return RAILS_ROOTS.some((top) => r.startsWith(`${top}/`));
}

export function scanRailsCounts(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
  walk?: (dir: string) => string[];
} = {}): Map<string, RailCounts> {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  const walk = opts.walk ?? walkFiles;
  const rel = (p: string) => path.relative(root, p).replace(/\\/g, "/");
  const out = new Map<string, RailCounts>();
  for (const top of RAILS_ROOTS) {
    const abs = path.join(root, top);
    if (!exists(abs)) continue;
    for (const f of walk(abs)) {
      const r = rel(f);
      if (!isRailsScopedPath(r)) continue;
      try {
        out.set(r, countRailPatterns(readFile(f)));
      } catch {
        continue;
      }
    }
  }
  return out;
}

/** Strip inline `#[cfg(test)] mod <name> { ... }` blocks and `#[cfg(test)] mod <name>;` declarations so
 *  test fixtures never trip the production heuristic ratchet. String/comment-aware brace matching. */
export function stripCfgTestModules(text: string): string {
  let out = "";
  let i = 0;
  while (i < text.length) {
    const idx = text.indexOf("#[cfg(test)]", i);
    if (idx < 0) {
      out += text.slice(i);
      break;
    }
    out += text.slice(i, idx);
    let j = idx + "#[cfg(test)]".length;
    while (j < text.length && /\s/.test(text[j]!)) j++;
    if (!text.startsWith("mod", j)) {
      out += text.slice(idx, j);
      i = j;
      continue;
    }
    let k = j + 3;
    while (k < text.length && /\s/.test(text[k]!)) k++;
    while (k < text.length && /[A-Za-z0-9_]/.test(text[k]!)) k++;
    while (k < text.length && /\s/.test(text[k]!)) k++;
    if (text[k] === ";") {
      i = k + 1;
      continue;
    }
    if (text[k] !== "{") {
      out += text.slice(idx, k);
      i = k;
      continue;
    }
    let depth = 0;
    let p = k;
    let inStr = false;
    let inLineComment = false;
    let inBlockComment = false;
    while (p < text.length) {
      const ch = text[p]!;
      const next = text[p + 1];
      if (inLineComment) {
        if (ch === "\n") inLineComment = false;
        p++;
        continue;
      }
      if (inBlockComment) {
        if (ch === "*" && next === "/") {
          inBlockComment = false;
          p += 2;
        } else {
          p++;
        }
        continue;
      }
      if (inStr) {
        if (ch === "\\") {
          p += 2;
        } else {
          if (ch === '"') inStr = false;
          p++;
        }
        continue;
      }
      if (ch === "/" && next === "/") {
        inLineComment = true;
        p += 2;
        continue;
      }
      if (ch === "/" && next === "*") {
        inBlockComment = true;
        p += 2;
        continue;
      }
      if (ch === '"') {
        inStr = true;
        p++;
        continue;
      }
      if (ch === "'") {
        const m = /^'(?:\\.|[^'\\])'/.exec(text.slice(p, p + 8));
        if (m) {
          p += m[0].length;
          continue;
        }
      }
      if (ch === "{") depth++;
      else if (ch === "}") {
        depth--;
        if (depth === 0) {
          p++;
          break;
        }
      }
      p++;
    }
    i = p;
  }
  return out;
}

/** Pure per-file counter for string-literal `.contains("...")` heuristics in production Rust.
 *  Strips `#[cfg(test)] mod tests` blocks, comment lines, and excludes path/char/punctuation checks
 *  (`.contains('/')`, `.contains('\\')`, `.contains("::")`, `.contains(".")`). */
export function countStringHeuristicContains(text: string): number {
  const stripped = stripCfgTestModules(text);
  let count = 0;
  const re = /\.contains\(\s*"((?:[^"\\]|\\.)*)"\s*\)/g;
  for (const line of stripped.split(/\r?\n/)) {
    const t = line.trim();
    if (t.startsWith("//")) continue;
    for (const m of line.matchAll(re)) {
      const lit = m[1] ?? "";
      if (lit === "::" || lit === "." || lit === "\\\\" || lit === "/") continue;
      count++;
    }
  }
  return count;
}

/** Heuristics ratchet scope: non-test .rs files under games/evolved/ark-server/src/. */
export function isHeuristicsScopedPath(relPath: string): boolean {
  const r = relPath.replace(/\\/g, "/");
  if (!r.startsWith(`${HEURISTICS_SRC_ROOT}/`) || !r.endsWith(".rs")) return false;
  const base = r.split("/").at(-1) ?? r;
  if (base === "tests.rs" || base.startsWith("test") || base.includes("_test")) return false;
  return true;
}

export function scanHeuristicCounts(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
  walk?: (dir: string) => string[];
} = {}): Map<string, number> {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  const walk = opts.walk ?? walkFiles;
  const rel = (p: string) => path.relative(root, p).replace(/\\/g, "/");
  const out = new Map<string, number>();
  const abs = path.join(root, HEURISTICS_SRC_ROOT);
  if (!exists(abs)) return out;
  for (const f of walk(abs)) {
    const r = rel(f);
    if (!isHeuristicsScopedPath(r)) continue;
    try {
      const count = countStringHeuristicContains(readFile(f));
      if (count > 0) out.set(r, count);
    } catch {
      continue;
    }
  }
  return out;
}

/** The client module allowed to build an `FString` with a buffer (empty / borrowed / FMalloc-owned). */
export const FSTRING_HOME = "ark-render/crates/ark-render/src/ue/";
/** Its Linux-server counterpart (UTF-32 `make_fstring`). */
const FSTRING_SERVER_HOME = "games/evolved/ark-server-abi/src/ue.rs";
const FSTRING_ROOTS = ["ark-render", "games", "helpers", "installer"] as const;
const FSTRING_LITERAL = /\bFString\s*\{([^{}]*)\}/g;
const NULL_DATA = /^(?:(?:std|core)::)?(?:ptr::)?null(?:_mut)?\(\)$/;
export const FSTRING_FIX =
  "use crate::ue::FString::borrowed(&buf) only for `const FString&` params (mangled AEBVFString@@); " +
  "crate::ue::OwnedFString::new(s).into_by_value() for by-value FString params (mangled VFString@@: the game frees the buffer with FMemory::Free); " +
  "FString::empty() for no text";

/** `FString { data: <non-null>, .. }` literals in Rust source: 1-based line + the data expression. */
export function findHandBuiltFStrings(text: string): { line: number; data: string }[] {
  const out: { line: number; data: string }[] = [];
  for (const m of text.matchAll(FSTRING_LITERAL)) {
    const data = /(?:^|,)\s*data\s*:\s*([^,]+)/.exec(m[1] ?? "")?.[1]?.trim();
    if (!data || NULL_DATA.test(data.replace(/\s+/g, ""))) continue;
    const start = m.index ?? 0;
    const lineStart = text.lastIndexOf("\n", start) + 1;
    if (/^\s*\/\//.test(text.slice(lineStart, start))) continue;
    out.push({ line: text.slice(0, start).split("\n").length, data: data.replace(/\s+/g, " ") });
  }
  return out;
}

/**
 * Pure-ish fail-closed lint: injectable exists/readFile/walk for tests.
 * Enforces clean root markdown (README.md, AGENTS.md; research lives in docs/),
 * banned stale phrase detection, rails/FString/offset patterns and the README capability map.
 */
export function checkHygiene(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
  walk?: (dir: string) => string[];
  /** Lines the checked commits add (vs origin/main's merge base); default: read via git. */
  addedLines?: AddedLine[];
} = {}): HygieneReport {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  const walk = opts.walk ?? walkFiles;
  const checks: HygieneCheck[] = [];
  const add = (id: string, ok: boolean, detail: string) => checks.push({ id, ok, detail });
  const rel = (p: string) => path.relative(root, p).replace(/\\/g, "/");

  // 1. Only README.md and AGENTS.md at root; research/notes may live in docs/**/*.md (no STATE.md, no nested AGENTS.md).
  const allMd = walk(root)
    .map(rel)
    .filter((f) => f.toLowerCase().endsWith(".md") && !f.startsWith(".github/"));
  // Repo-local agent skills are one SKILL.md per .agents/skills/<name>/ (global rule: skills live there).
  const isSkill = (f: string) => /^\.agents\/skills\/[\w-]+\/SKILL\.md$/.test(f);
  const forbiddenMd = allMd.filter((f) => !ALLOWED_MD_FILES.has(f) && !f.startsWith("docs/") && !isSkill(f));
  add(
    "root-docs-only",
    forbiddenMd.length === 0,
    forbiddenMd.length === 0
      ? "root markdown limited to README.md and AGENTS.md (research allowed in docs/)"
      : `forbidden markdown file(s) outside {README.md, AGENTS.md, docs/**}: ${forbiddenMd.join(", ")}`,
  );

  // 2. Zero banned stale detour claims in README.md, AGENTS.md.
  for (const doc of HYGIENE_DOC_FILES) {
    const p = path.join(root, doc);
    if (!exists(p)) {
      add(`doc-drift:${doc}`, false, `missing scanned doc ${doc}`);
      continue;
    }
    let text = "";
    try {
      text = readFile(p);
    } catch {
      add(`doc-drift:${doc}`, false, `unreadable scanned doc ${doc}`);
      continue;
    }
    const hits = BANNED_DOC_PHRASES.filter((s) => text.includes(s));
    add(
      `doc-drift:${doc}`,
      hits.length === 0,
      hits.length === 0 ? `${doc} free of banned stale phrases` : `${doc} contains banned stale phrase(s): ${hits.join("; ")}`,
    );
  }

  // 3. No new raw offset arithmetic on game pointers in feature code (offset-lint.ts).
  const offsetHits = findOffsetArithmetic(opts.addedLines ?? addedLinesVsMain(root));
  for (const h of offsetHits) add(`offset:${h.file}:${h.line}`, false, `${h.file}:${h.line}: raw offset arithmetic \`${h.text}\`; ${OFFSET_FIX}`);
  add("offset:scan", true, "no new raw offset arithmetic on game pointers in feature code");

  // 5. Rails ratchet (Stage 5.3b): raw transmute / pointer casts / validity literals may only shrink.
  const railsBaseline = readRailsBaseline(root, exists, readFile);
  const railsCounts = scanRailsCounts(root, { exists, readFile, walk });
  const seenRails = new Set<string>();
  const staleRails: string[] = [];
  for (const [r, counts] of [...railsCounts.entries()].sort(([a], [b]) => a.localeCompare(b))) {
    const entry = railsBaseline[r];
    if (entry !== undefined) seenRails.add(r);
    const exceeded: string[] = [];
    for (const pattern of RAIL_PATTERN_NAMES) {
      const n = counts[pattern];
      const ceiling = entry?.[pattern] ?? 0;
      if (n > ceiling) exceeded.push(`${pattern} count ${n} exceeds ceiling ${ceiling}`);
    }
    if (exceeded.length) {
      add(`rails:${r}`, false, `${r}: ${exceeded.join("; ")}${entry === undefined ? " (not in rails baseline; new slop must use helpers/game-toolkit)" : ""}`);
    } else if (entry !== undefined && RAIL_PATTERN_NAMES.every((p) => counts[p] === 0)) {
      staleRails.push(r);
    }
  }
  for (const r of Object.keys(railsBaseline).sort()) {
    if (!seenRails.has(r) && !staleRails.includes(r)) staleRails.push(r);
  }
  if (staleRails.length) add("ratchet:stale-rails-baseline", false, `stale rails baseline entries (file missing or all counts now 0): ${staleRails.join(", ")} (openark hygiene-check --tighten)`);
  add("rails:count", true, `${Object.keys(railsBaseline).length} baselined files in ${HYGIENE_RAILS_BASELINE_FILE} (ceilings only shrink)`);

  // 5b. Heuristics ratchet: string-literal `.contains("...")` heuristics in ark-server/src may only shrink.
  const heuristicsBaseline = readHeuristicsBaseline(root, exists, readFile);
  const heuristicsCounts = scanHeuristicCounts(root, { exists, readFile, walk });
  const seenHeuristics = new Set<string>();
  const staleHeuristics: string[] = [];
  for (const [r, count] of [...heuristicsCounts.entries()].sort(([a], [b]) => a.localeCompare(b))) {
    const entry = heuristicsBaseline[r];
    if (entry !== undefined) seenHeuristics.add(r);
    if (count > (entry ?? 0)) {
      add(
        `heuristics:${r}`,
        false,
        `${r}: string-literal .contains count ${count} exceeds ceiling ${entry ?? 0}${entry === undefined ? " (not in heuristics baseline; use cdo_compiler token helpers)" : ""}`,
      );
    }
  }
  for (const r of Object.keys(heuristicsBaseline).sort()) {
    if (!seenHeuristics.has(r) && !staleHeuristics.includes(r)) staleHeuristics.push(r);
  }
  if (staleHeuristics.length) add("ratchet:stale-heuristics-baseline", false, `stale heuristics baseline entries (file missing or count now 0): ${staleHeuristics.join(", ")} (openark hygiene-check --tighten)`);
  add("heuristics:count", true, `${Object.keys(heuristicsBaseline).length} baselined files in ${HYGIENE_HEURISTICS_BASELINE_FILE} (ceilings only shrink)`);

  // 5c. Stock-drift ratchet: gameplay numbers that cite no stock function may only shrink.
  const driftBaseline = readCountBaseline(root, HYGIENE_DRIFT_BASELINE_FILE, exists, readFile);
  const driftCounts = scanDriftCounts(root, { exists, readFile, walk });
  for (const [r, count] of [...driftCounts.entries()].sort(([a], [b]) => a.localeCompare(b))) {
    if (count > (driftBaseline[r] ?? 0)) add(`drift:${r}`, false, `${r}: ${count} uncited gameplay literals exceed ceiling ${driftBaseline[r] ?? 0}`);
  }
  const staleDrift = Object.keys(driftBaseline).filter((r) => !driftCounts.has(r)).sort();
  if (staleDrift.length) add("ratchet:stale-drift-baseline", false, `stale drift baseline entries (file missing or count now 0): ${staleDrift.join(", ")} (openark hygiene-check --tighten)`);
  add("drift:count", true, `${[...driftCounts.values()].reduce((a, b) => a + b, 0)} uncited gameplay literals across ${driftCounts.size} files (${HYGIENE_DRIFT_BASELINE_FILE}, ceilings only shrink)`);

  // 6. No hand-built FString over Rust memory outside ue/ (by-value FStrings are freed by the game).
  let fstringFiles = 0;
  for (const top of FSTRING_ROOTS) {
    const abs = path.join(root, top);
    if (!exists(abs)) continue;
    for (const f of walk(abs)) {
      const r = rel(f);
      if (!r.endsWith(".rs") || r.startsWith(FSTRING_HOME) || r === FSTRING_SERVER_HOME) continue;
      let text = "";
      try { text = readFile(f); } catch { continue; }
      fstringFiles++;
      for (const hit of findHandBuiltFStrings(text)) {
        add(`fstring:${r}:${hit.line}`, false, `${r}:${hit.line}: hand-built FString over Rust memory (data: ${hit.data}); ${FSTRING_FIX}`);
      }
    }
  }
  add("fstring:scan", true, `${fstringFiles} .rs files: FString buffers only via ${FSTRING_HOME}fstring.rs`);
  // 6. README "What OpenARK does" map + doc freshness + have-map share one command-set scan.
  const commandSets = loadCommandSets(root, { exists, readFile, walk });
  const mapProblems = checkCapabilityMap(root, { exists, readFile, walk, sets: commandSets });
  add(
    "capability-map",
    mapProblems.length === 0,
    mapProblems.length === 0 ? `README.md "${CAPABILITY_MAP_HEADING.slice(3)}" paths and commands are real` : mapProblems.join("; "),
  );

  // 6b. Doc freshness: backticked repo paths, relative markdown links, and openark/bun commands in
  // README.md + AGENTS.md (plus relative markdown links in docs/**/*.md) must exist.
  const docFiles = allMd.filter((f) => f.startsWith("docs/"));
  const freshnessProblems = checkDocFreshness(root, { exists, readFile, walk, sets: commandSets, docsFiles: docFiles });
  add(
    "doc-freshness",
    freshnessProblems.length === 0,
    freshnessProblems.length === 0
      ? `README.md, AGENTS.md, and ${docFiles.length} docs/*.md links/paths/commands are fresh`
      : freshnessProblems.join("; "),
  );

  // 7. tools/have-map.json (`openark have`): every domain path, crate, and command exists when present.
  if (exists(path.join(root, HAVE_MAP_FILE))) {
    const haveProblems = checkHaveMap(root, { exists, readFile, walk, sets: commandSets });
    add(
      "have-map",
      haveProblems.length === 0,
      haveProblems.length === 0 ? `${HAVE_MAP_FILE} paths, crates, and commands are real` : haveProblems.join("; "),
    );
  }

  // 8. Panel embedded static/dist/ must stay fresh relative to panel/web/ inputs.
  const panelEngineDir = path.join(root, "ark-render");
  if (
    exists(path.join(panelEngineDir, "crates/panel/web/src")) ||
    exists(path.join(panelEngineDir, "crates/panel/static/dist"))
  ) {
    const dist = checkPanelDistFreshness(panelEngineDir);
    add("panel-dist", dist.ok, dist.ok ? `panel static/dist fresh (${dist.mode})` : dist.message);
  }

  // 9. No hardcoded default passwords, RCON passwords, or fixed salts in production blood/panel/*.blood.
  const panelBloodAbs = path.join(root, PANEL_BLOOD_ROOT);
  let panelBloodFiles = 0;
  if (exists(panelBloodAbs)) {
    for (const f of walk(panelBloodAbs)) {
      const r = rel(f);
      if (!r.endsWith(".blood") || r.endsWith("_tests.blood")) continue;
      let text = "";
      try { text = readFile(f); } catch { continue; }
      panelBloodFiles++;
      for (const hit of findPanelHardcodedSecrets(text)) {
        add(`panel-secret:${r}:${hit.line}`, false, `${r}:${hit.line}: ${hit.detail}; ${PANEL_SECRET_FIX}`);
      }
    }
  }
  if (exists(path.join(root, "blood/panel/settings.blood"))) {
    for (const c of checkModInfra(root)) add(c.id, c.ok, c.detail);
  }

  add("panel-secret:scan", true, `${panelBloodFiles} production blood/panel/*.blood files free of hardcoded default secrets`);

  const violations = checks.filter((c) => !c.ok).map((c) => `${c.id}: ${c.detail}`);
  return { ok: violations.length === 0, checks, violations };
}

// ---------- README capability map ----------

export const CAPABILITY_MAP_HEADING = "## What OpenARK does";
export const CAPABILITY_SIDES = ["Client", "Server", "Both"] as const;

/** Where each CLI named in the map keeps its real command list (read as text, so fixtures work). */
export const CAPABILITY_COMMAND_SOURCES = {
  openark: "tools/openark.ts", // REGISTRY `{ name: "x"` + INTERNAL `x: { blurb:`
  vps: "ark-render/tools/vps.ts", // dispatch `case "x":`
  ark: "ark-render/crates/panel/src/api", // command table rows: `const NAME: &'static str = "x"` and `sh("x"` / `terminal("x"`
  exe: "installer/src/api", // `const NAME: &'static str = "x"` per OpenARK.exe API command
  exeFlags: "installer/src/cli.rs", // `"--x"` global flags
  scripts: "package.json", // `bun run <script>`
} as const;
type CommandKind = keyof typeof CAPABILITY_COMMAND_SOURCES;

export interface CapabilityRow {
  line: number;
  side: string;
  task: string;
  how: string;
  code: string;
}

/** Rows of the `| Side | Task | How | Code |` table under CAPABILITY_MAP_HEADING (header + separator skipped). */
export function parseCapabilityMap(readme: string): { rows: CapabilityRow[]; error?: string } {
  const lines = readme.split(/\r?\n/);
  const start = lines.findIndex((l) => l.trim() === CAPABILITY_MAP_HEADING);
  if (start < 0) return { rows: [], error: `README.md has no "${CAPABILITY_MAP_HEADING}" section` };
  const rows: CapabilityRow[] = [];
  let tableLine = 0;
  for (let i = start + 1; i < lines.length && !lines[i]!.startsWith("## "); i++) {
    const l = lines[i]!.trim();
    if (!l.startsWith("|")) continue;
    tableLine++;
    if (tableLine <= 2) continue; // header + |---|
    const cells = l.replace(/^\||\|$/g, "").split("|").map((c) => c.trim());
    if (cells.length !== 4) return { rows, error: `README.md:${i + 1} map row needs 4 cells (Side | Task | How | Code), got ${cells.length}` };
    const [side, task, how, code] = cells as [string, string, string, string];
    rows.push({ line: i + 1, side, task, how, code });
  }
  if (!rows.length) return { rows, error: `README.md "${CAPABILITY_MAP_HEADING}" has no table rows` };
  return { rows };
}

export const backticked = (cell: string): string[] => [...cell.matchAll(/`([^`]+)`/g)].map((m) => m[1]!.trim());

/** Real command names per CLI, parsed from the source files named in CAPABILITY_COMMAND_SOURCES. */
export function loadCommandSets(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
  walk?: (dir: string) => string[];
} = {}): Record<CommandKind, Set<string> | null> {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  const walk = opts.walk ?? walkFiles;
  const read = (rel: string): string | null => {
    const p = path.join(root, rel);
    if (!exists(p)) return null;
    try { return readFile(p); } catch { return null; }
  };
  const grab = (text: string | null, re: RegExp): Set<string> | null => (text === null ? null : new Set([...text.matchAll(re)].map((m) => m[1]!)));
  const S = CAPABILITY_COMMAND_SOURCES;
  const openarkText = read(S.openark);
  const openark = grab(openarkText, /\{ name: "([a-z0-9-]+)"/g);
  for (const n of grab(openarkText, /^\s+"?([a-z0-9-]+)"?: \{ blurb:/gm) ?? []) openark?.add(n);
  /** Command names in every .rs file under `dir` (null when the dir is missing). */
  const tableNames = (rel: string, seed: string[], res: RegExp[]): Set<string> | null => {
    const dir = path.join(root, rel);
    if (!exists(dir)) return null;
    const names = new Set(seed);
    for (const f of walk(dir).filter((f) => f.endsWith(".rs"))) {
      let text = "";
      try { text = readFile(f); } catch { continue; }
      for (const re of res) for (const m of text.matchAll(re)) names.add(m[1]!);
    }
    return names;
  };
  const NAME_RE = /const NAME: &'static str = "([^"]+)"/g;
  const exe = tableNames(S.exe, ["mcp"], [NAME_RE]);
  // `ark` checks the first word, so keep each row's first word.
  const arkRows = tableNames(S.ark, ["mcp", "serve"], [NAME_RE, /\b(?:sh|terminal)\(\s*"([^"]+)"/g]);
  const ark = arkRows === null ? null : new Set([...arkRows].map((n) => n.split(" ")[0]!));
  let scripts: Set<string> | null = null;
  const pkg = read(S.scripts);
  if (pkg !== null) {
    try { scripts = new Set(Object.keys((JSON.parse(pkg) as { scripts?: Record<string, string> }).scripts ?? {})); } catch { scripts = new Set(); }
  }
  return {
    openark,
    vps: grab(read(S.vps), /case "([a-z0-9_-]+)":/g),
    ark,
    exe,
    exeFlags: grab(read(S.exeFlags), /"(--[a-z0-9-]+)"/g),
    scripts,
  };
}

/** Error for one backticked How token, or null when it is real or not a command (e.g. `PUT /api/settings`). */
export function checkCapabilityCommand(cmd: string, sets: Record<CommandKind, Set<string> | null>): string | null {
  const w = cmd.split(/\s+/);
  const need = (kind: CommandKind, name: string | undefined, label: string): string | null => {
    const set = sets[kind];
    if (set === null) return `\`${cmd}\`: ${CAPABILITY_COMMAND_SOURCES[kind]} is missing`;
    if (!name || !set.has(name)) return `\`${cmd}\`: ${label} "${name ?? ""}" is not a command in ${CAPABILITY_COMMAND_SOURCES[kind]}`;
    return null;
  };
  switch (w[0]) {
    case "openark":
      if (w[1] === "vps") return w.length === 2 ? need("openark", "vps", "openark") : need("openark", "vps", "openark") ?? need("vps", w[2], "vps");
      return need("openark", w[1], "openark");
    case "vps":
      return need("vps", w[1], "vps");
    case "ark":
      return w.length === 1 ? null : need("ark", w[1], "ark");
    case "OpenARK.exe": {
      if (w[1]?.startsWith("-")) return need("exeFlags", w[1], "OpenARK.exe flag");
      const two = `${w[1] ?? ""} ${w[2] ?? ""}`;
      if (sets.exe?.has(two) || sets.exe?.has(w[1] ?? "")) return null;
      return need("exe", w[2] && /^[a-z]/.test(w[2]) ? two : w[1], "OpenARK.exe");
    }
    case "bun":
      return w[1] === "run" ? need("scripts", w[2], "package.json script") : null;
    default:
      return null;
  }
}

/** Problems in the README map: bad side, a Code cell without an existing repo path, or a How command that isn't real. */
export function checkCapabilityMap(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
  walk?: (dir: string) => string[];
  sets?: Record<CommandKind, Set<string> | null>;
} = {}): string[] {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  let readme = "";
  try { readme = readFile(path.join(root, "README.md")); } catch { return ["README.md unreadable"]; }
  const { rows, error } = parseCapabilityMap(readme);
  if (error) return [error];
  const sets = opts.sets ?? loadCommandSets(root, opts);
  const problems: string[] = [];
  for (const r of rows) {
    const at = `README.md:${r.line}`;
    if (!(CAPABILITY_SIDES as readonly string[]).includes(r.side)) problems.push(`${at} side "${r.side}" must be ${CAPABILITY_SIDES.join("|")}`);
    if (!r.task || !r.how) problems.push(`${at} needs a task and a how`);
    const paths = backticked(r.code);
    if (!paths.length) problems.push(`${at} Code cell names no \`path\``);
    for (const p of paths) if (!exists(path.join(root, p))) problems.push(`${at} path \`${p}\` does not exist`);
    for (const cmd of backticked(r.how)) {
      const e = checkCapabilityCommand(cmd, sets);
      if (e) problems.push(`${at} ${e}`);
    }
  }
  return problems;
}

// ---------- doc freshness check (README.md, AGENTS.md, docs/*.md links) ----------

const DOC_SOURCE_FILE_EXT = /\.(?:ts|tsx|js|mjs|cjs|rs|blood|md|json|yml|yaml|toml|ps1|sh|c|h|cpp|wgsl|sql|html|css)$/i;
const LOWERCASE_REPO_DIR_RE = /^[a-z0-9._-]+(?:\/[a-z0-9._-]+)*\/$/;

function expandBracePath(token: string): string[] {
  const m = /^([^{]*)\{([^{}]+)\}(.*)$/.exec(token);
  if (!m) return [token];
  return m[2]!.split(",").map((part) => `${m[1]}${part.trim()}${m[3]}`);
}

/** Check a single command snippet (`openark <verb>`, `bun <script>.ts`, `bun run <script>`). Returns null if valid or not one of those commands. */
function checkDocCommand(
  cmd: string,
  root: string,
  exists: (p: string) => boolean,
  sets: Record<CommandKind, Set<string> | null>,
): string | null {
  const mBun = /^bun\s+([A-Za-z0-9_./-]+\.(?:ts|js|mjs))(?:\s+([a-z0-9-]+))?/.exec(cmd);
  if (mBun) {
    const script = mBun[1]!.replace(/^\.\//, "");
    if (!exists(path.join(root, script))) return `script \`${script}\` does not exist`;
    if (script === "tools/openark.ts" && mBun[2] && !mBun[2].startsWith("-")) {
      return checkCapabilityCommand(`openark ${mBun[2]}`, sets);
    }
    return null;
  }
  const mRun = /^bun\s+run\s+([a-z0-9:_-]+)/.exec(cmd);
  if (mRun) return checkCapabilityCommand(`bun run ${mRun[1]}`, sets);
  const mOpenark = /^openark\s+([a-z0-9-]+)(?:\s+([a-z0-9_-]+))?/.exec(cmd);
  if (mOpenark) {
    const verb = mOpenark[1]!;
    const sub = mOpenark[2];
    const normalized = verb === "vps" && sub && !sub.startsWith("-") ? `openark vps ${sub}` : `openark ${verb}`;
    return checkCapabilityCommand(normalized, sets);
  }
  return null;
}

/**
 * Fast (<50 ms) doc-freshness check:
 * - In README.md and AGENTS.md: every backticked repo file/folder path, every relative markdown
 *   link `[text](path)`, and every documented `openark <verb>` / `bun <script>.ts` / `bun run <script>`
 *   command (inline or in fenced code blocks) must exist.
 * - In docs/**\/*.md: every relative markdown link `[text](path)` must exist.
 */
export function checkDocFreshness(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
  walk?: (dir: string) => string[];
  sets?: Record<CommandKind, Set<string> | null>;
  docsFiles?: string[];
} = {}): string[] {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  const walk = opts.walk ?? walkFiles;
  const sets = opts.sets ?? loadCommandSets(root, { exists, readFile, walk });
  const problems: string[] = [];

  const checkMarkdownLinks = (docRel: string, line: string, lineNo: number) => {
    const stripped = line.replace(/`[^`]*`/g, "");
    for (const m of stripped.matchAll(/!?\[[^\]]*\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g)) {
      const raw = m[1]!;
      const clean = raw.split("#")[0]!.split("?")[0]!;
      if (!clean || /^[a-z][a-z0-9+.-]*:/i.test(clean) || clean.startsWith("//")) continue;
      const target = path.resolve(path.dirname(path.join(root, docRel)), clean);
      if (!exists(target)) problems.push(`${docRel}:${lineNo} broken markdown link \`${raw}\` (file does not exist)`);
    }
  };

  for (const docRel of HYGIENE_DOC_FILES) {
    const abs = path.join(root, docRel);
    if (!exists(abs)) continue;
    let text = "";
    try { text = readFile(abs); } catch { continue; }
    const lines = text.split(/\r?\n/);
    let inFence = false;
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i]!;
      const lineNo = i + 1;
      if (/^\s*```/.test(line)) {
        inFence = !inFence;
        continue;
      }
      if (inFence) {
        const trimmed = line.trim().replace(/^\$\s+/, "").replace(/\s+#.*$/, "");
        if (trimmed) {
          const cmdErr = checkDocCommand(trimmed, root, exists, sets);
          if (cmdErr) problems.push(`${docRel}:${lineNo} ${cmdErr}`);
        }
        continue;
      }

      checkMarkdownLinks(docRel, line, lineNo);

      for (const m of line.matchAll(/`([^`]+)`/g)) {
        const tok = m[1]!.trim();
        if (!tok) continue;

        if (/^(?:bun|openark)\s+/.test(tok)) {
          const cmdErr = checkDocCommand(tok, root, exists, sets);
          if (cmdErr) problems.push(`${docRel}:${lineNo} ${cmdErr}`);
          continue;
        }

        // Repo file/folder path check: skip placeholders, URLs, flags, env vars, absolute/home/Windows paths.
        if (/[\s<>*?|:~%$@\\]/.test(tok)) continue;
        if (tok.startsWith("/") || tok.startsWith("http") || tok.includes("..")) continue;
        if (!tok.includes("/")) continue;

        const sample = tok.replace(/\{[^}]+\}/g, "x").replace(/^\.\//, "");
        const firstSeg = sample.split("/")[0]!;
        const isLowerRepoDir = LOWERCASE_REPO_DIR_RE.test(sample);
        const hasSourceExt = DOC_SOURCE_FILE_EXT.test(sample);
        const hasKnownTop = Boolean(firstSeg) && exists(path.join(root, firstSeg));
        if (!isLowerRepoDir && !hasSourceExt && !hasKnownTop) continue;

        for (const expanded of expandBracePath(tok)) {
          const clean = expanded.replace(/^\.\//, "");
          if (!exists(path.join(root, clean))) {
            problems.push(`${docRel}:${lineNo} path \`${expanded}\` does not exist`);
          }
        }
      }
    }
  }

  const docsFiles = opts.docsFiles ?? (() => {
    const docsAbs = path.join(root, "docs");
    if (!exists(docsAbs)) return [];
    return walk(docsAbs)
      .map((f) => path.relative(root, f).replace(/\\/g, "/"))
      .filter((f) => f.toLowerCase().endsWith(".md"));
  })();

  for (const docRel of docsFiles) {
    const abs = path.join(root, docRel);
    if (!exists(abs)) continue;
    let text = "";
    try { text = readFile(abs); } catch { continue; }
    const lines = text.split(/\r?\n/);
    let inFence = false;
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i]!;
      if (/^\s*```/.test(line)) {
        inFence = !inFence;
        continue;
      }
      if (!inFence) checkMarkdownLinks(docRel, line, i + 1);
    }
  }

  return problems;
}

// ---------- `openark have` domain map check ----------

export const HAVE_MAP_FILE = "tools/have-map.json";

interface HaveMapDomainRef {
  id?: string;
  title?: string;
  summary?: string;
  keywords?: string[];
  startWith?: string[];
  crates?: string[];
  paths?: string[];
}

interface HaveMapFile {
  domains?: HaveMapDomainRef[];
  overlaps?: Array<{ id?: string; summary?: string; canonical?: string }>;
}

/** Collect every Cargo package `name = "..."` inside `root` (skipping target/node_modules/.git). */
function loadCrateNames(root: string, opts: {
  exists: (p: string) => boolean;
  readFile: (p: string) => string;
  walk: (dir: string) => string[];
}): Set<string> {
  const names = new Set<string>();
  for (const f of opts.walk(root)) {
    if (path.basename(f) !== "Cargo.toml") continue;
    let text = "";
    try { text = opts.readFile(f); } catch { continue; }
    const nm = /^name\s*=\s*"([^"]+)"/m.exec(text)?.[1];
    if (nm) names.add(nm);
  }
  return names;
}

/** Verify every path, crate, and command referenced by tools/have-map.json exists. */
export function checkHaveMap(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
  walk?: (dir: string) => string[];
  sets?: Record<CommandKind, Set<string> | null>;
} = {}): string[] {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  const walk = opts.walk ?? walkFiles;
  const mapPath = path.join(root, HAVE_MAP_FILE);
  if (!exists(mapPath)) return [`${HAVE_MAP_FILE} is missing`];
  let map: HaveMapFile;
  try { map = JSON.parse(readFile(mapPath)) as HaveMapFile; } catch (e) { return [`${HAVE_MAP_FILE} invalid JSON: ${String(e)}`]; }
  const problems: string[] = [];
  if (!map.domains?.length) return [`${HAVE_MAP_FILE} has no domains`];
  const sets = opts.sets ?? loadCommandSets(root, { exists, readFile, walk });
  const crateNames = loadCrateNames(root, { exists, readFile, walk });
  for (const d of map.domains) {
    const at = `${HAVE_MAP_FILE} domain:${d.id ?? "?"}`;
    if (!d.title || !d.summary || !d.keywords?.length) problems.push(`${at} needs title, summary, and keywords`);
    for (const cmd of d.startWith ?? []) {
      const err = checkCapabilityCommand(cmd, sets);
      if (err) problems.push(`${at} ${err}`);
    }
    for (const c of d.crates ?? []) {
      if (!crateNames.has(c)) problems.push(`${at} crate "${c}" does not exist in repo`);
    }
    for (const p of d.paths ?? []) {
      if (!exists(path.join(root, p))) problems.push(`${at} path "${p}" does not exist`);
    }
  }
  for (const o of map.overlaps ?? []) {
    if (!o.id || !o.summary || !o.canonical) problems.push(`${HAVE_MAP_FILE} overlap:${o.id ?? "?"} needs id, summary, canonical`);
  }
  return problems;
}

function readRailsBaseline(root: string, exists: (p: string) => boolean, readFile: (p: string) => string): RailsBaseline {
  const p = path.join(root, HYGIENE_RAILS_BASELINE_FILE);
  if (!exists(p)) return {};
  try {
    const raw = JSON.parse(readFile(p)) as RailsBaseline;
    const out: RailsBaseline = {};
    for (const [r, entry] of Object.entries(raw)) {
      if (!entry || typeof entry !== "object") continue;
      const clean: Partial<RailCounts> = {};
      for (const pattern of RAIL_PATTERN_NAMES) {
        const v = entry[pattern];
        if (typeof v === "number" && Number.isFinite(v) && v >= 0) clean[pattern] = v;
      }
      out[r] = clean;
    }
    return out;
  } catch {
    return {};
  }
}

/**
 * Rewrite the rails baseline with min(current, ceiling) per pattern, dropping files that are
 * gone or now all-zero. Never raises a ceiling and never adds a file or pattern: growth must
 * refactor onto helpers/game-toolkit instead.
 */
/** Uncited float literals per production gameplay file. Needs no decompile, so CI and every PC agree. */
export function scanDriftCounts(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
  walk?: (dir: string) => string[];
} = {}): Map<string, number> {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  const walk = opts.walk ?? walkFiles;
  const out = new Map<string, number>();
  for (const top of driftRoots) {
    const abs = path.join(root, top);
    if (!exists(abs)) continue;
    for (const f of walk(abs)) {
      const r = path.relative(root, f).replace(/\\/g, "/");
      if (!isDriftScoped(r)) continue;
      try {
        const n = scanFile(r, readFile(f), undefined).filter((l) => l.verdict === "uncited").length;
        if (n > 0) out.set(r, n);
      } catch {
        continue;
      }
    }
  }
  return out;
}

export function tightenDriftBaseline(root: string): { before: number; after: number; removed: string[] } {
  const baseline = readCountBaseline(root, HYGIENE_DRIFT_BASELINE_FILE, existsSync, (p) => readFileSync(p, "utf8"));
  const counts = scanDriftCounts(root);
  const next: Record<string, number> = {};
  for (const [r, ceiling] of Object.entries(baseline).sort(([a], [b]) => a.localeCompare(b))) {
    const v = Math.min(counts.get(r) ?? 0, ceiling);
    if (v > 0) next[r] = v;
  }
  writeFileSync(path.join(root, HYGIENE_DRIFT_BASELINE_FILE), `${JSON.stringify(next, null, 1)}\n`);
  return { before: Object.keys(baseline).length, after: Object.keys(next).length, removed: Object.keys(baseline).filter((r) => !(r in next)) };
}

function readHeuristicsBaseline(root: string, exists: (p: string) => boolean, readFile: (p: string) => string): HeuristicsBaseline {
  return readCountBaseline(root, HYGIENE_HEURISTICS_BASELINE_FILE, exists, readFile);
}

function readCountBaseline(root: string, file: string, exists: (p: string) => boolean, readFile: (p: string) => string): Record<string, number> {
  const p = path.join(root, file);
  if (!exists(p)) return {};
  try {
    const raw = JSON.parse(readFile(p)) as Record<string, unknown>;
    const out: HeuristicsBaseline = {};
    for (const [r, v] of Object.entries(raw)) {
      if (typeof v === "number" && Number.isFinite(v) && v >= 0) out[r] = v;
    }
    return out;
  } catch {
    return {};
  }
}

/** Rewrite the heuristics baseline with min(current, ceiling) per file, dropping files gone/zero. */
export function tightenHeuristicsBaseline(root: string): { before: number; after: number; removed: string[] } {
  const baseline = readHeuristicsBaseline(root, existsSync, (p) => readFileSync(p, "utf8"));
  const counts = scanHeuristicCounts(root);
  const next: HeuristicsBaseline = {};
  const removed: string[] = [];
  for (const [r, ceiling] of Object.entries(baseline).sort(([a], [b]) => a.localeCompare(b))) {
    const cur = counts.get(r) ?? 0;
    if (cur <= 0) {
      removed.push(r);
      continue;
    }
    const v = Math.min(cur, ceiling);
    if (v > 0) next[r] = v;
    else removed.push(r);
  }
  writeFileSync(path.join(root, HYGIENE_HEURISTICS_BASELINE_FILE), `${JSON.stringify(next, null, 1)}\n`);
  return { before: Object.keys(baseline).length, after: Object.keys(next).length, removed };
}

export function tightenRailsBaseline(root: string): { before: number; after: number; removed: string[] } {
  const baseline = readRailsBaseline(root, existsSync, (p) => readFileSync(p, "utf8"));
  const counts = scanRailsCounts(root);
  const next: RailsBaseline = {};
  const removed: string[] = [];
  for (const [r, entry] of Object.entries(baseline).sort(([a], [b]) => a.localeCompare(b))) {
    const cur = counts.get(r);
    if (!cur || RAIL_PATTERN_NAMES.every((p) => cur[p] === 0)) {
      removed.push(r);
      continue;
    }
    const filtered: Partial<RailCounts> = {};
    for (const pattern of RAIL_PATTERN_NAMES) {
      const ceiling = entry[pattern];
      if (ceiling === undefined) continue;
      const v = Math.min(cur[pattern], ceiling);
      if (v > 0) filtered[pattern] = v;
    }
    if (Object.keys(filtered).length) next[r] = filtered;
    else removed.push(r);
  }
  writeFileSync(path.join(root, HYGIENE_RAILS_BASELINE_FILE), `${JSON.stringify(next, null, 1)}\n`);
  return { before: Object.keys(baseline).length, after: Object.keys(next).length, removed };
}

/** One ranked `Fix these:` symptom plus its concrete `How to do that:` step. */
export interface HygieneAction {
  fix: string;
  how: string;
}

/** Flatten failed hygiene checks into concrete, mechanical action steps (one per file/phrase). */
export function hygieneActions(report: HygieneReport): HygieneAction[] {
  const actions: HygieneAction[] = [];
  for (const check of report.checks.filter((c) => !c.ok)) {
    if (check.id === "root-docs-only") {
      const files = check.detail.split(": ").at(-1)?.split(", ").map((f) => f.trim()).filter(Boolean) ?? [];
      if (files.length > 0) {
        for (const f of files) {
          actions.push({
            fix: `[root-docs-only] stray markdown ${f} (keep README.md, AGENTS.md at root; research goes in docs/)`,
            how: `move ${f} into docs/ or remove it  # keep only README.md, AGENTS.md outside docs/`,
          });
        }
        continue;
      }
    }
    if (check.id.startsWith("doc-drift:")) {
      const doc = check.id.slice("doc-drift:".length);
      const phrases = check.detail.split("phrase(s): ").at(-1)?.split("; ").map((s) => s.trim()).filter(Boolean) ?? [];
      if (phrases.length > 0) {
        for (const phrase of phrases) {
          actions.push({
            fix: `[${check.id}] banned stale phrase "${phrase}" in ${doc}`,
            how: `Edit ${doc} -> remove banned phrase "${phrase}"`,
          });
        }
        continue;
      }
    }
    if (check.id.startsWith("offset:")) {
      actions.push({ fix: `[offset] ${check.detail.split("; ")[0]}`, how: OFFSET_FIX });
      continue;
    }
    if (check.id.startsWith("rails:")) {
      const file = check.id.slice("rails:".length);
      const hits = [...check.detail.matchAll(/(\w+) count (\d+) exceeds ceiling (\d+)/g)];
      if (hits.length > 0) {
        for (const hit of hits) {
          actions.push({
            fix: `[${check.id}] ${hit[1]} count ${hit[2]} exceeds ceiling ${hit[3]}`,
            how: `Replace with helpers/game-toolkit (GamePtr/GameFn/OrigSlot) in ${file}, or lower the ceiling via hygiene-check --tighten after the refactor`,
          });
        }
        continue;
      }
    }
    if (check.id.startsWith("heuristics:")) {
      const file = check.id.slice("heuristics:".length);
      const m = /string-literal \.contains count (\d+) exceeds ceiling (\d+)/.exec(check.detail);
      actions.push({
        fix: `[${check.id}] string-literal .contains count ${m?.[1] ?? "?"} exceeds ceiling ${m?.[2] ?? "?"}`,
        how: `Replace the string-literal .contains("...") heuristic in ${file} with cdo_compiler token helpers (name_has_token / Compiled*Cdo), or lower the ceiling via hygiene-check --tighten after the refactor`,
      });
      continue;
    }
    if (check.id.startsWith("drift:")) {
      actions.push({ fix: `[${check.id}] ${check.detail}`, how: DRIFT_FIX });
      continue;
    }
    if (check.id === "ratchet:stale-drift-baseline") {
      actions.push({ fix: `[${check.id}] ${check.detail}`, how: `Run openark hygiene-check --tighten to lower ${HYGIENE_DRIFT_BASELINE_FILE}` });
      continue;
    }
    if (check.id.startsWith("fstring:")) {
      const at = check.id.slice("fstring:".length);
      actions.push({
        fix: `[fstring] ${at}: hand-built FString over Rust memory`,
        how: `Edit ${at} -> ${FSTRING_FIX}`,
      });
      continue;
    }
    if (check.id === "capability-map") {
      for (const problem of check.detail.split("; ")) {
        actions.push({
          fix: `[capability-map] ${problem}`,
          how: `Edit README.md "${CAPABILITY_MAP_HEADING.slice(3)}" -> point the row at a real path/command (sources: ${Object.values(CAPABILITY_COMMAND_SOURCES).join(", ")})`,
        });
      }
      continue;
    }
    if (check.id === "doc-freshness") {
      for (const problem of check.detail.split("; ")) {
        const doc = problem.split(":")[0] ?? "README.md";
        actions.push({
          fix: `[doc-freshness] ${problem}`,
          how: `Edit ${doc} -> update or remove the stale path, markdown link, or command so docs stay accurate`,
        });
      }
      continue;
    }
    if (check.id === "ratchet:stale-rails-baseline") {
      actions.push({
        fix: `[${check.id}] ${check.detail}`,
        how: `Run openark hygiene-check --tighten to drop stale rails baseline entries from ${HYGIENE_RAILS_BASELINE_FILE}`,
      });
      continue;
    }
    if (check.id === "panel-dist") {
      actions.push({
        fix: `[panel-dist] ${check.detail}`,
        how: `Run ${PANEL_REBUILD_CMD} and commit ark-render/crates/panel/static/dist/`,
      });
      continue;
    }
    if (check.id === "ratchet:stale-heuristics-baseline") {
      actions.push({
        fix: `[${check.id}] ${check.detail}`,
        how: `Run openark hygiene-check --tighten to drop stale heuristics baseline entries from ${HYGIENE_HEURISTICS_BASELINE_FILE}`,
      });
      continue;
    }
    actions.push({
      fix: `${check.id}: ${check.detail}`,
      how: `Edit the file named by ${check.id} -> fix: ${check.detail}`,
    });
  }
  return actions;
}

/**
 * Crisp numbered `Fix these:` / `How to do that:` plan for a failed hygiene report
 * (capped at `maxItems`, default 5). Clean reports render `ALL GATES PASS`.
 */
export function formatHygieneActionPlan(report: HygieneReport, maxItems = 5): string {
  if (report.ok) return "ALL GATES PASS: hygiene-check clean (0 violations)";
  const actions = hygieneActions(report).slice(0, Math.max(0, maxItems));
  if (actions.length === 0) return "ALL GATES PASS: hygiene-check clean (0 violations)";
  const lines = ["Fix these:"];
  actions.forEach((a, i) => lines.push(`${i + 1}. ${a.fix}`));
  lines.push("", "How to do that:");
  actions.forEach((a, i) => lines.push(`${i + 1}. ${a.how}`));
  return lines.join("\n");
}

export async function cmdHygieneCheck(args: string[]): Promise<number> {
  const json = wantsJson(args);
  const tighten = args.includes("--tighten");
  const root = fileURLToPath(new URL("../", import.meta.url));
  if (args.some((a) => /^--rules(=|$)/.test(a))) {
    const { cmdHygieneRules } = await import("./openark-hygiene-rules");
    return cmdHygieneRules(root, args, json) ?? 2;
  }
  for (const arg of args) {
    if (arg !== "--json" && arg !== "--tighten") return commandError(`hygiene-check: unexpected argument "${arg}"`, json);
  }
  if (tighten) {
    const rt = tightenRailsBaseline(root);
    console.log(`tightened rails baseline: ${rt.before} -> ${rt.after} files${rt.removed.length ? ` (dropped ${rt.removed.join(", ")})` : ""}`);
    const ht = tightenHeuristicsBaseline(root);
    console.log(`tightened heuristics baseline: ${ht.before} -> ${ht.after} files${ht.removed.length ? ` (dropped ${ht.removed.join(", ")})` : ""}`);
    const dt = tightenDriftBaseline(root);
    console.log(`tightened drift baseline: ${dt.before} -> ${dt.after} files${dt.removed.length ? ` (dropped ${dt.removed.join(", ")})` : ""}`);
  }
  const report = checkHygiene(root);
  if (json) {
    console.log(JSON.stringify(report, null, 1));
  } else if (report.ok) {
    console.log("HYGIENE-CHECK PASS");
    for (const c of report.checks) console.log(`  ok ${c.id}: ${c.detail}`);
  } else {
    console.log(formatHygieneActionPlan(report));
    console.log("");
    for (const c of report.checks) console.log(`  ${c.ok ? "ok" : "VIOLATION"} ${c.id}: ${c.detail}`);
    console.log("HYGIENE-CHECK FAIL");
  }
  return report.ok ? 0 : 1;
}

export async function cmdMapsCheck(args: string[]): Promise<number> {
  const json = wantsJson(args);
  const positional = args.filter((a) => !a.startsWith("--"));
  if (positional.length > 1) return commandError(`maps-check: unexpected argument "${positional[1]}"`, json);
  const root = positional[0] ? path.resolve(positional[0]) : path.resolve(fileURLToPath(new URL("../", import.meta.url)));

  const checks: HygieneCheck[] = [];
  const add = (id: string, ok: boolean, detail: string) => checks.push({ id, ok, detail });

  const mapProblems = checkCapabilityMap(root);
  add(
    "capability-map",
    mapProblems.length === 0,
    mapProblems.length === 0 ? `README.md "${CAPABILITY_MAP_HEADING.slice(3)}" paths and commands are real` : mapProblems.join("; "),
  );

  if (existsSync(path.join(root, HAVE_MAP_FILE))) {
    const haveProblems = checkHaveMap(root);
    add(
      "have-map",
      haveProblems.length === 0,
      haveProblems.length === 0 ? `${HAVE_MAP_FILE} paths, crates, and commands are real` : haveProblems.join("; "),
    );
  }

  const panelEngineDir = path.join(root, "ark-render");
  if (
    existsSync(path.join(panelEngineDir, "crates/panel/web/src")) ||
    existsSync(path.join(panelEngineDir, "crates/panel/static/dist"))
  ) {
    const dist = checkPanelDistFreshness(panelEngineDir);
    add("panel-dist", dist.ok, dist.ok ? `panel static/dist fresh (${dist.mode})` : dist.message);
  }

  const violations = checks.filter((c) => !c.ok).map((c) => `${c.id}: ${c.detail}`);
  const report = { ok: violations.length === 0, checks, violations };
  if (json) {
    console.log(JSON.stringify(report, null, 1));
  } else {
    console.log(`maps-check: ok=${report.ok} checks=${checks.length} violations=${violations.length}`);
    for (const c of checks) console.log(`  [${c.ok ? "PASS" : "FAIL"}] ${c.id}: ${c.detail}`);
  }
  return report.ok ? 0 : 1;
}

export async function cmdOffsetLint(args: string[]): Promise<number> {
  const json = wantsJson(args);
  const positional = args.filter((a) => !a.startsWith("--"));
  if (positional.length > 1) return commandError(`offset-lint: unexpected argument "${positional[1]}"`, json);
  const root = positional[0] ? path.resolve(positional[0]) : path.resolve(fileURLToPath(new URL("../", import.meta.url)));

  const added = addedLinesVsMain(root);
  const hits = findOffsetArithmetic(added);
  const report = { ok: hits.length === 0, added_lines: added.length, hits, fix: OFFSET_FIX };
  if (json) {
    console.log(JSON.stringify(report, null, 1));
  } else {
    console.log(`offset-lint: ok=${report.ok} added_lines=${report.added_lines} hits=${hits.length}`);
    for (const h of hits) console.log(`  [FAIL] ${h.file}:${h.line}: ${h.text}`);
  }
  return report.ok ? 0 : 1;
}

export async function cmdStockDrift(args: string[]): Promise<number> {
  const json = wantsJson(args);
  const positional = args.filter((a) => !a.startsWith("--"));
  let root = path.resolve(fileURLToPath(new URL("../", import.meta.url)));
  let filters = positional;
  if (positional.length > 0) {
    const first = positional[0]!;
    if (first === "." || existsSync(path.join(first, HYGIENE_DRIFT_BASELINE_FILE))) {
      root = path.resolve(first);
      filters = positional.slice(1);
    }
  }
  const normFilter = (f: string) => f.replace(/\\/g, "/").replace(/^\.\//, "");
  const matchesFilter = (rel: string) => {
    if (!filters.length) return true;
    return filters.some((raw) => {
      const f = normFilter(raw);
      return rel === f || rel.startsWith(`${f}/`) || rel.startsWith(f);
    });
  };

  let baseline: Record<string, number> = {};
  const baselinePath = path.join(root, HYGIENE_DRIFT_BASELINE_FILE);
  if (existsSync(baselinePath)) {
    try {
      baseline = JSON.parse(readFileSync(baselinePath, "utf8")) as Record<string, number>;
    } catch {
      baseline = {};
    }
  }

  let filesScanned = 0;
  let totalUncited = 0;
  const counts = new Map<string, number>();
  const entries: Array<{ file: string; uncited: number; ceiling: number; exceeded: boolean }> = [];
  const violations: string[] = [];

  for (const top of driftRoots) {
    const abs = path.join(root, top);
    if (!existsSync(abs)) continue;
    for (const f of walkFiles(abs)) {
      const rel = path.relative(root, f).replace(/\\/g, "/");
      if (!isDriftScoped(rel) || !matchesFilter(rel)) continue;
      let text = "";
      try {
        text = readFileSync(f, "utf8");
      } catch {
        continue;
      }
      filesScanned++;
      const n = scanFile(rel, text, undefined).filter((l) => l.verdict === "uncited").length;
      if (n > 0) {
        totalUncited += n;
        counts.set(rel, n);
        const ceiling = baseline[rel] ?? 0;
        const exceeded = n > ceiling;
        entries.push({ file: rel, uncited: n, ceiling, exceeded });
        if (exceeded) violations.push(`drift:${rel}: ${n} uncited gameplay literals exceed ceiling ${ceiling}`);
      }
    }
  }

  const staleBaseline: string[] = [];
  if (!filters.length) {
    for (const k of Object.keys(baseline).sort()) {
      if (!counts.has(k)) staleBaseline.push(k);
    }
    if (staleBaseline.length) {
      violations.push(`ratchet:stale-drift-baseline: stale drift baseline entries (file missing or count now 0): ${staleBaseline.join(", ")}`);
    }
  }

  const report = {
    ok: violations.length === 0,
    files_scanned: filesScanned,
    files_with_uncited: entries.length,
    total_uncited: totalUncited,
    entries,
    stale_baseline: staleBaseline,
    violations,
  };
  if (json) {
    console.log(JSON.stringify(report, null, 1));
  } else {
    console.log(`stock-drift: ok=${report.ok} files=${filesScanned} with_uncited=${entries.length} total_uncited=${totalUncited} violations=${violations.length}`);
    for (const e of entries) console.log(`  [${e.exceeded ? "FAIL" : "ok"}] ${e.file}: ${e.uncited}/${e.ceiling}`);
  }
  return report.ok ? 0 : 1;
}

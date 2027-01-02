// openark-hygiene.ts — fail-closed root docs + docs/ + doc-drift + code-pattern gate. No line-count
// limits (Jon 12/14: removed; size is findable and fixable, a cap only made agents split files).
//   (a) At repo root, only README.md and AGENTS.md (no STATE.md diary). Research/notes belong in docs/**/*.md.
//   (b) Zero stale detour contradictions in README.md, AGENTS.md.
//   (c) No new raw offset arithmetic on a game pointer in feature code (diff vs origin/main): name the
//       field in games/evolved/ark-server-abi or the generated PDB map instead (offset-lint.ts).
//   (e) Rails ratchet (Stage 5.3b): per-file ceilings for transmute / raw pointer casts /
//       < 0x10000 validity literals in .rs under ark-render/ only, in
//       tools/hygiene-rails-baseline.json (ceilings only shrink via `--tighten`; new files must be zero).
//   (e2) Heuristics ratchet: per-file ceilings for string-literal `.contains("...")` heuristics in
//       non-test .rs under games/evolved/ark-server/src/, in tools/hygiene-heuristics-baseline.json
//       (test modules/comments stripped, path/char/punctuation contains excluded; ceilings only shrink).
//   (f) No hand-built FString over Rust memory: an `FString { data: <non-null>, .. }` literal outside
//       ark-render's `ue/` fails (the game frees by-value FStrings with FMemory::Free; see ue/fstring.rs).
//   (g) Doc freshness: every backticked repo path, relative markdown link, and documented `openark`/
//       `bun` command in README.md and AGENTS.md exists (plus relative markdown links in docs/*.md).
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { commandError, wantsJson } from "./openark-shared";
import { addedLinesVsMain, findOffsetArithmetic, OFFSET_FIX, type AddedLine } from "./offset-lint";
import { checkPanelDistFreshness, PANEL_REBUILD_CMD } from "../ark-render/tools/lib/panel-dist.ts";
import { checkModInfra } from "./mod-infra";
import { checkThunks } from "./thunk-hygiene";
import { readStaticCache, staticCacheKey, writeStaticCache } from "./gate/cache";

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
const RAILS_ROOTS = ["ark-render"] as const;

export const HYGIENE_HEURISTICS_BASELINE_FILE = "tools/hygiene-heuristics-baseline.json";
const HEURISTICS_SRC_ROOT = "games/evolved/ark-server/src";
const PANEL_BLOOD_ROOT = "blood/panel";
const PANEL_SECRET_FIX = "Generate fresh random credentials via std.sys.Random or read from env/DB; never commit fixed default passwords, RCON passwords, or salts in blood/panel/*.blood";
const BANNED_PANEL_SECRETS = ["ClusterSecretPW", "AdminSecretPW", "0123456789abcdef"] as const;

export const ANTI_GAMING_DERIVED_LIMIT = 50;
export const ANTI_GAMING_UNCALLED_DERIVED_MIN = 3;
const ANTI_GAMING_SECURITY_COOKIE_EXEMPT = new Set(["blood-ark-client/compare/effects.blood"]);
const ANTI_GAMING_TRACE_EXEMPT = new Set(["blood-ark-client/stock_answers_shaders.blood"]);
// Existing legitimate files whose @derived cited symbol count exceeds both 50 and their fn count;
// ceilings may only shrink. New files may never have >50 @derived cited symbols exceeding their fn count,
// nor >=3 @derived cited symbols in a 0-fn non-test file.
const ANTI_GAMING_DERIVED_BASELINES: Record<string, number> = {
  "blood-ark-bpvm/animation_life.blood": 66,
  "blood-ark-bpvm/body_answers.blood": 130,
  "blood-ark-bpvm/body_natives.blood": 70,
  "blood-ark-bpvm/buff_life.blood": 108,
  "blood-ark-bpvm/creature_events.blood": 51,
  "blood-ark-bpvm/deed_answers.blood": 87,
  "blood-ark-bpvm/engine_things.blood": 59,
  "blood-ark-bpvm/mission_natives.blood": 51,
  "blood-ark-bpvm/reached_natives.blood": 53,
  "blood-ark-bpvm/script_tools.blood": 75,
  "blood-ark-bpvm/seldom_answers.blood": 234,
  "blood-ark-bpvm/thunks_actor.blood": 59,
  "blood-ark-bpvm/thunks_ark_ext2.blood": 59,
  "blood-ark-bpvm/thunks_ark_ext4.blood": 99,
  "blood-ark-bpvm/thunks_primal.blood": 59,
  "blood-ark-bpvm/world_answers.blood": 287,
  "blood-ark-client/script_world.blood": 75,
  "blood-ark-client/slate_paint.blood": 89,
  "blood-ark-client/umg_change.blood": 98,
  "blood-ark-client/umg_ui.blood": 160,
  "blood-ark-server/cooked_items.blood": 79,
  "blood-ark-server/dino_aggro.blood": 52,
  "blood-ark-server/extra_rep_layouts.blood": 53,
  "blood-ark-server/harvest_cooked.blood": 60,
  "blood-ark-server/native_functions.blood": 62,
  "blood-ark-server/physics.blood": 113,
  "blood-ark-server/ranged_weapons.blood": 57,
  "blood-ark-server/tribe_governance.blood": 56,
  "blood-ark-server/wild_spawner.blood": 59,
  "openark-blood-studio/umg_ui.blood": 89,
};

const DUMMY_READ_RE = /\blet\s+_\s*=\s*[A-Za-z_][A-Za-z0-9_]*\.(?:text|whole|number|property)\s*\(/;
const CLASS_FN_CITE_RE = /\b[A-Za-z_][A-Za-z0-9_]*::[A-Za-z_~][A-Za-z0-9_<>,]*/g;

/** Count individual cited symbols on `@derived` lines (multi-symbol lines count each `Class::Fn` citation). */
export function countDerivedSymbols(text: string): number {
  let count = 0;
  for (const line of text.split(/\r?\n/)) {
    const m = /^\s*\/\/\/?\s*@derived\b(.*)$/.exec(line);
    if (!m) continue;
    const rest = m[1] ?? "";
    const syms = rest.match(CLASS_FN_CITE_RE);
    count += syms && syms.length > 0 ? syms.length : 1;
  }
  return count;
}

/** Count `@derived` symbols plus `Class::Fn` citations in comments (for uncalled-module gating). */
export function countDerivedOrClassCitations(text: string): number {
  let count = 0;
  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trimStart();
    if (!trimmed.startsWith("//")) continue;
    const dm = /^\/\/\/?\s*@derived\b(.*)$/.exec(trimmed);
    if (dm) {
      const syms = (dm[1] ?? "").match(CLASS_FN_CITE_RE);
      count += syms && syms.length > 0 ? syms.length : 1;
      continue;
    }
    const syms = trimmed.match(CLASS_FN_CITE_RE);
    if (syms) count += syms.length;
  }
  return count;
}

export interface AntiGamingHit {
  rule: "security-cookie" | "call-trace" | "derived-stuffing" | "uncalled-module" | "dummy-read" | "noop-branch" | "discard-empty-ctor";
  line: number;
  detail: string;
}

const DISCARD_EMPTY_CTOR_RE = /^\s*let\s+_\s*=.*\bblood_ark_(?:server_)?functions\.[A-Za-z0-9_]+\s*\{\s*\}\s*\.[A-Za-z0-9_]+\s*\(/;
const IDENTICAL_IF_ELSE_RE = /\bif\s+[^{]+\{\s*([^{}]+?)\s*\}\s*else\s*\{\s*([^{}]+?)\s*\}/;

/** Detect hardcoded answer-table, @derived comment-stuffing, and dummy discarded read patterns in .blood files outside functions/. */
export function findAntiGamingViolations(relPath: string, text: string): AntiGamingHit[] {
  const r = relPath.replace(/\\/g, "/");
  if (!r.endsWith(".blood")) return [];
  if (r.startsWith("blood-ark-client/functions/") || r.startsWith("blood-ark-server/functions/")) return [];
  const hits: AntiGamingHit[] = [];
  const lines = text.split(/\r?\n/);
  const checkCookie = !ANTI_GAMING_SECURITY_COOKIE_EXEMPT.has(r);
  const checkTrace = !r.endsWith("_tests.blood") && !ANTI_GAMING_TRACE_EXEMPT.has(r);
  const checkDummyRead = r.startsWith("blood-ark-server/") && !r.endsWith("_tests.blood");
  const checkNoopRuntime = !r.endsWith("_tests.blood") && !r.includes("/tests/");
  let derivedSymbols = 0;
  let fnCount = 0;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    const trimmed = line.trimStart();
    if (checkCookie && line.includes("__security_check_cookie")) {
      hits.push({
        rule: "security-cookie",
        line: i + 1,
        detail: "contains forbidden `__security_check_cookie` trace literal outside functions/",
      });
    }
    if (checkTrace && (line.includes("|>@") || (line.includes("|>") && (line.includes("@this;") || line.includes("@symbol "))))) {
      hits.push({
        rule: "call-trace",
        line: i + 1,
        detail: "contains forbidden verbatim call-trace string (`|>@` or `|>` with `@this;`/`@symbol `) outside functions/",
      });
    }
    if (checkDummyRead && !trimmed.startsWith("//") && DUMMY_READ_RE.test(line)) {
      hits.push({
        rule: "dummy-read",
        line: i + 1,
        detail: "contains forbidden dummy discarded property read (`let _ = <obj>.text|whole|number|property(...)`) in blood-ark-server/",
      });
    }
    if (checkNoopRuntime && !trimmed.startsWith("//")) {
      if (DISCARD_EMPTY_CTOR_RE.test(line)) {
        hits.push({
          rule: "discard-empty-ctor",
          line: i + 1,
          detail: "contains forbidden discarded call on an empty dummy `blood_ark_functions.* {}` struct",
        });
      }
      const m = IDENTICAL_IF_ELSE_RE.exec(line);
      if (m && m[1]!.trim() === m[2]!.trim()) {
        hits.push({
          rule: "noop-branch",
          line: i + 1,
          detail: "contains forbidden identical `if { A } else { A }` branches",
        });
      }
      if (i + 3 < lines.length) {
        const l0 = line.trim();
        const l1 = lines[i + 1]!.trim();
        const l2 = lines[i + 2]!.trim();
        const l3 = lines[i + 3]!.trim();
        if (l0.startsWith("if ") && l0.endsWith("{") && l1.startsWith("return ") && l2 === "}" && l3 === l1.slice(7).trim()) {
          hits.push({
            rule: "noop-branch",
            line: i + 1,
            detail: "contains forbidden dead-code guard (`if cond { return x } x`)",
          });
        }
      }
    }
    const dm = /^\s*\/\/\/?\s*@derived\b(.*)$/.exec(line);
    if (dm) {
      const syms = (dm[1] ?? "").match(CLASS_FN_CITE_RE);
      derivedSymbols += syms && syms.length > 0 ? syms.length : 1;
    }
    if (/^\s*(?:pub\s+|priv\s+)?fn\b/.test(line)) fnCount++;
  }
  const ceiling = ANTI_GAMING_DERIVED_BASELINES[r] ?? ANTI_GAMING_DERIVED_LIMIT;
  const isTest = r.endsWith("_tests.blood") || r.includes("/tests/");
  if (!isTest && derivedSymbols >= ANTI_GAMING_UNCALLED_DERIVED_MIN && fnCount === 0 && ANTI_GAMING_DERIVED_BASELINES[r] === undefined) {
    hits.push({
      rule: "derived-stuffing",
      line: 1,
      detail: `${derivedSymbols} @derived cited symbol(s) in a 0-function file`,
    });
  } else if (derivedSymbols > ceiling && (ANTI_GAMING_DERIVED_BASELINES[r] !== undefined || derivedSymbols > fnCount)) {
    hits.push({
      rule: "derived-stuffing",
      line: 1,
      detail: `${derivedSymbols} @derived cited symbols exceed ceiling ${ceiling} (functions: ${fnCount})`,
    });
  }
  return hits;
}

function stripBloodLineComments(text: string): string {
  return text
    .split(/\r?\n/)
    .filter((line) => !line.trimStart().startsWith("//"))
    .map((line) => line.replace(/\/\/.*$/, ""))
    .join("\n");
}

/** Pattern C: detect any non-test .blood file with >=3 `@derived` or `Class::Fn` citations that has 0 real callers in any other non-test engine .blood file. */
export function findUncalledDerivedModules(files: Map<string, string>): { file: string; rule: "uncalled-module"; line: number; detail: string }[] {
  const hits: { file: string; rule: "uncalled-module"; line: number; detail: string }[] = [];
  // Map each \w+ token to the single file containing it, or "" once 2+ distinct files contain it.
  // Checking `hit !== undefined && hit !== r` is exact for `\b<name>\b` in any other file.
  const globalRefs = new Map<string, string>();
  const pkgRefs = new Map<string, Map<string, string>>();
  const recordToken = (map: Map<string, string>, tok: string, file: string) => {
    const prev = map.get(tok);
    if (prev === undefined) map.set(tok, file);
    else if (prev !== "" && prev !== file) map.set(tok, "");
  };

  for (const [rawPath, text] of files) {
    const r = rawPath.replace(/\\/g, "/");
    if (!r.endsWith(".blood")) continue;
    if (r.startsWith("blood-ark-client/functions/") || r.startsWith("blood-ark-server/functions/")) continue;
    if (r.endsWith("_tests.blood") || r.includes("/tests/")) continue;
    const code = stripBloodLineComments(text);
    const pkg = r.split("/")[0] ?? r;
    let pkgMap = pkgRefs.get(pkg);
    if (!pkgMap) {
      pkgMap = new Map<string, string>();
      pkgRefs.set(pkg, pkgMap);
    }
    const seen = new Set<string>();
    const tokenRe = /[A-Za-z0-9_]+/g;
    let m: RegExpExecArray | null;
    while ((m = tokenRe.exec(code)) !== null) {
      const tok = m[0];
      if (seen.has(tok)) continue;
      seen.add(tok);
      recordToken(globalRefs, tok, r);
      recordToken(pkgMap, tok, r);
    }
  }

  for (const [rawPath, text] of files) {
    const r = rawPath.replace(/\\/g, "/");
    if (!r.endsWith(".blood")) continue;
    if (r.startsWith("blood-ark-client/functions/") || r.startsWith("blood-ark-server/functions/")) continue;
    if (r.endsWith("_tests.blood") || r.includes("/tests/")) continue;
    const base = r.split("/").at(-1) ?? r;
    // Executable entrypoints (`main.blood` or files defining `pub fn main`) are invoked directly by the OS.
    if (base === "main.blood" || /^\s*(?:pub\s+)?fn\s+main\s*\(/m.test(text)) continue;

    const citationCount = countDerivedOrClassCitations(text);
    if (citationCount < ANTI_GAMING_UNCALLED_DERIVED_MIN) continue;

    const freeFns = new Set<string>();
    const pkgFnsAndTypes = new Set<string>();
    for (const m of text.matchAll(/^\s*(?:pub\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\s*[<(]/gm)) freeFns.add(m[1]!);
    for (const m of text.matchAll(/^\s*priv\s+fn\s+([A-Za-z_][A-Za-z0-9_]*)\s*[<(]/gm)) pkgFnsAndTypes.add(m[1]!);
    for (const m of text.matchAll(/^\s*(?:pub\s+|priv\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\.[A-Za-z_][A-Za-z0-9_]*\s*[<(]/gm)) pkgFnsAndTypes.add(m[1]!);
    for (const m of text.matchAll(/^\s*(?:pub\s+|priv\s+)?(?:struct|enum|const|type)\s+([A-Za-z_][A-Za-z0-9_]*)\b/gm)) pkgFnsAndTypes.add(m[1]!);

    let referenced = false;
    for (const name of freeFns) {
      const hit = globalRefs.get(name);
      if (hit !== undefined && hit !== r) {
        referenced = true;
        break;
      }
    }
    if (!referenced && pkgFnsAndTypes.size > 0) {
      const pkg = r.split("/")[0] ?? r;
      const pkgMap = pkgRefs.get(pkg);
      if (pkgMap) {
        for (const name of pkgFnsAndTypes) {
          const hit = pkgMap.get(name);
          if (hit !== undefined && hit !== r) {
            referenced = true;
            break;
          }
        }
      }
    }

    if (!referenced) {
      const total = freeFns.size + pkgFnsAndTypes.size;
      hits.push({
        file: r,
        rule: "uncalled-module",
        line: 1,
        detail: `${citationCount} @derived/Class::Fn citation(s) and ${total} declared symbol(s) with 0 callers in any other non-test .blood file`,
      });
    }
  }
  return hits;
}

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
  const hasTransmute = text.includes("transmute");
  const hasPtrCast = text.includes("as *");
  const hasValidity = text.includes("0x10000");
  if (!hasTransmute && !hasPtrCast && !hasValidity) return counts;
  const reTransmute = /\btransmute(?:_copy)?\b/g;
  const rePtrCast = /\bas \*(?:const|mut)\b/g;
  const reValLt = /<\s*0x10000\b/g;
  const reValGe = />=?\s*0x10000\b/g;
  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trimStart();
    if (trimmed.startsWith("//")) continue;
    if (hasTransmute && line.includes("transmute")) {
      reTransmute.lastIndex = 0;
      while (reTransmute.exec(line) !== null) counts.transmute++;
    }
    if (hasPtrCast && line.includes("as *")) {
      rePtrCast.lastIndex = 0;
      while (rePtrCast.exec(line) !== null) counts.ptr_cast++;
    }
    if (hasValidity && line.includes("0x10000")) {
      reValLt.lastIndex = 0;
      while (reValLt.exec(line) !== null) counts.validity_literal++;
      reValGe.lastIndex = 0;
      while (reValGe.exec(line) !== null) counts.validity_literal++;
    }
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

/** Rails scope: .rs files under ark-render/ only, minus exempt paths. */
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
  if (!text.includes(".contains(")) return 0;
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
const FSTRING_ROOTS = ["ark-render", "games", "helpers"] as const;
const FSTRING_LITERAL = /\bFString\s*\{([^{}]*)\}/g;
const NULL_DATA = /^(?:(?:std|core)::)?(?:ptr::)?null(?:_mut)?\(\)$/;
export const FSTRING_FIX =
  "use crate::ue::FString::borrowed(&buf) only for `const FString&` params (mangled AEBVFString@@); " +
  "crate::ue::OwnedFString::new(s).into_by_value() for by-value FString params (mangled VFString@@: the game frees the buffer with FMemory::Free); " +
  "FString::empty() for no text";

/** `FString { data: <non-null>, .. }` literals in Rust source: 1-based line + the data expression. */
export function findHandBuiltFStrings(text: string): { line: number; data: string }[] {
  if (!text.includes("FString")) return [];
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
 * banned stale phrase detection, and rails/FString/offset patterns.
 */
export function checkHygiene(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
  walk?: (dir: string) => string[];
  /** Lines the checked commits add (vs origin/main's merge base); default: read via git. */
  addedLines?: AddedLine[];
} = {}): HygieneReport {
  const exists = opts.exists ?? existsSync;
  const rawReadFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  const readCache = opts.readFile ? null : new Map<string, string>();
  const readFile = readCache
    ? (p: string) => {
        const hit = readCache.get(p);
        if (hit !== undefined) return hit;
        const data = rawReadFile(p);
        readCache.set(p, data);
        return data;
      }
    : rawReadFile;
  const rootFiles = opts.walk ? null : walkFiles(root);
  const walk = opts.walk ?? ((dir: string) => {
    const absRoot = path.resolve(root);
    const absDir = path.resolve(dir);
    if (absDir === absRoot) return rootFiles!;
    const prefix = absDir.endsWith(path.sep) ? absDir : absDir + path.sep;
    return rootFiles!.filter((f) => f.startsWith(prefix));
  });
  const checks: HygieneCheck[] = [];
  const add = (id: string, ok: boolean, detail: string) => checks.push({ id, ok, detail });
  const rel = (p: string) => path.relative(root, p).replace(/\\/g, "/");

  checkThunks(root, add);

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
  // 6. Doc freshness and have-map share one command-set scan.
  const commandSets = loadCommandSets(root, { exists, readFile, walk });

  // Doc freshness: backticked repo paths, relative markdown links, and openark/bun commands in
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

  // 10. Anti-gaming guard: reject hardcoded TSV call-trace tables, __security_check_cookie, @derived comment-stuffing, uncalled @derived modules, and dummy discarded server reads outside functions/.
  let antiGamingFiles = 0;
  const nonTestBloodFiles = new Map<string, string>();
  for (const f of walk(root)) {
    const r = rel(f);
    if (!r.endsWith(".blood")) continue;
    if (r.startsWith("blood-ark-client/functions/") || r.startsWith("blood-ark-server/functions/")) continue;
    let text = "";
    try { text = readFile(f); } catch { continue; }
    antiGamingFiles++;
    if (!r.endsWith("_tests.blood") && !r.includes("/tests/")) nonTestBloodFiles.set(r, text);
    const seen = new Set<string>();
    for (const hit of findAntiGamingViolations(r, text)) {
      const key = `${hit.rule}:${r}`;
      if (seen.has(key)) continue;
      seen.add(key);
      add(`anti-gaming:${hit.rule}:${r}:${hit.line}`, false, `${r}:${hit.line}: ${hit.detail}`);
    }
  }
  for (const hit of findUncalledDerivedModules(nonTestBloodFiles)) {
    add(`anti-gaming:uncalled-module:${hit.file}:${hit.line}`, false, `${hit.file}:${hit.line}: ${hit.detail}`);
  }
  add("anti-gaming:scan", true, `${antiGamingFiles} .blood files outside functions/ checked for lookup-table/call-trace/@derived/uncalled-module/dummy-read gaming`);

  const violations = checks.filter((c) => !c.ok).map((c) => `${c.id}: ${c.detail}`);
  return { ok: violations.length === 0, checks, violations };
}

// ---------- the real commands a doc may name ----------

/** Where each CLI keeps its real command list (read as text, so fixtures work). */
export const COMMAND_SOURCES = {
  openark: "tools/openark.ts", // REGISTRY `{ name: "x"` + INTERNAL `x: { blurb:`
  vps: "ark-render/tools/vps.ts", // dispatch `case "x":`
  ark: "ark-render/crates/panel/src/api", // command table rows: `const NAME: &'static str = "x"` and `sh("x"` / `terminal("x"`
  exe: "openark-blood-ui/api.blood", // `ApiCommand { name: "x"` per OpenARK.exe API command
  exeFlags: "openark-blood-ui/drive.blood", // `"--x"` flags
  scripts: "package.json", // `bun run <script>`
} as const;
type CommandKind = keyof typeof COMMAND_SOURCES;

/** Real command names per CLI, parsed from the source files named in COMMAND_SOURCES. */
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
  const S = COMMAND_SOURCES;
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
  const exeText = read(S.exe);
  const exe = exeText === null ? null : new Set(["mcp", ...[...exeText.matchAll(/ApiCommand\s*\{\s*name:\s*"([^"]+)"/g)].map((m) => m[1]!)]);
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
export function checkCommand(cmd: string, sets: Record<CommandKind, Set<string> | null>): string | null {
  const w = cmd.split(/\s+/);
  const need = (kind: CommandKind, name: string | undefined, label: string): string | null => {
    const set = sets[kind];
    if (set === null) return `\`${cmd}\`: ${COMMAND_SOURCES[kind]} is missing`;
    if (!name || !set.has(name)) return `\`${cmd}\`: ${label} "${name ?? ""}" is not a command in ${COMMAND_SOURCES[kind]}`;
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
      return checkCommand(`openark ${mBun[2]}`, sets);
    }
    return null;
  }
  const mRun = /^bun\s+run\s+([a-z0-9:_-]+)/.exec(cmd);
  if (mRun) return checkCommand(`bun run ${mRun[1]}`, sets);
  const mOpenark = /^openark\s+([a-z0-9-]+)(?:\s+([a-z0-9_-]+))?/.exec(cmd);
  if (mOpenark) {
    const verb = mOpenark[1]!;
    const sub = mOpenark[2];
    const normalized = verb === "vps" && sub && !sub.startsWith("-") ? `openark vps ${sub}` : `openark ${verb}`;
    return checkCommand(normalized, sets);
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
      const err = checkCommand(cmd, sets);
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
    if (check.id.startsWith("fstring:")) {
      const at = check.id.slice("fstring:".length);
      actions.push({
        fix: `[fstring] ${at}: hand-built FString over Rust memory`,
        how: `Edit ${at} -> ${FSTRING_FIX}`,
      });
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

/** Content hygiene-check actually reads; unrelated files only participate through the path list. */
function hygieneInputFile(rel: string): boolean {
  if (/\.(?:rs|blood|md|toml|json)$/.test(rel)) return true;
  if (/^(?:tools|ark-render\/tools)\/.*\.(?:ts|tsx|mts|cts|js|jsx|mjs|cjs)$/.test(rel)) return true;
  return (
    rel.startsWith("ark-render/crates/panel/web/") ||
    rel.startsWith("ark-render/crates/panel/static/dist/") ||
    rel.startsWith("openark-mod-check/")
  );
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
  }
  // offset-lint reads the working tree's diff against origin/main's merge base; hash that
  // diff's parsed lines rather than the refs themselves, so fetching/rebasing onto unrelated
  // trunk commits keeps the exact same hygiene inputs and still reuses the result.
  const offsetExtra = tighten ? "" : JSON.stringify(addedLinesVsMain(root));
  const cacheKey = tighten
    ? null
    : staticCacheKey(root, "hygiene-check", `${json ? "json" : "text"}\n${offsetExtra}`, process.env, { content: hygieneInputFile });
  if (cacheKey) {
    const hit = readStaticCache(root, "hygiene-check", cacheKey);
    if (hit) {
      if (hit.output) process.stdout.write(hit.output);
      return 0;
    }
  }
  const t0 = performance.now();
  const report = checkHygiene(root);
  const lines: string[] = [];
  if (json) {
    lines.push(JSON.stringify(report, null, 1));
  } else if (report.ok) {
    lines.push("HYGIENE-CHECK PASS");
    for (const c of report.checks) lines.push(`  ok ${c.id}: ${c.detail}`);
  } else {
    lines.push(formatHygieneActionPlan(report));
    lines.push("");
    for (const c of report.checks) lines.push(`  ${c.ok ? "ok" : "VIOLATION"} ${c.id}: ${c.detail}`);
    lines.push("HYGIENE-CHECK FAIL");
  }
  const output = lines.join("\n") + "\n";
  process.stdout.write(output);
  if (report.ok && cacheKey) writeStaticCache(root, "hygiene-check", cacheKey, output, performance.now() - t0);
  return report.ok ? 0 : 1;
}

export async function cmdMapsCheck(args: string[]): Promise<number> {
  const json = wantsJson(args);
  const positional = args.filter((a) => !a.startsWith("--"));
  if (positional.length > 1) return commandError(`maps-check: unexpected argument "${positional[1]}"`, json);
  const root = positional[0] ? path.resolve(positional[0]) : path.resolve(fileURLToPath(new URL("../", import.meta.url)));

  const checks: HygieneCheck[] = [];
  const add = (id: string, ok: boolean, detail: string) => checks.push({ id, ok, detail });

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

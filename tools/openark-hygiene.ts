// openark-hygiene.ts — fail-closed 3-file root docs + doc-drift + clean module size gate.
// Three invariants:
//   (a) Exactly 3 markdown files in the entire repo: README.md, AGENTS.md, STATE.md (no docs/, no NORTH_STAR.md, no nested .md).
//   (b) Zero stale detour contradictions in README.md, AGENTS.md, STATE.md.
//   (c) Every .rs/.ts file inside enforced domain module dirs & tools stays <= HYGIENE_MAX_LINES (1,000).
//   (d) Repo-wide ratchet: every other .rs/.ts/.tsx file is <= 1,000 lines unless listed in
//       tools/hygiene-oversize-baseline.json, whose per-file ceilings may only shrink (`--tighten`).
//   (e) Rails ratchet (Stage 5.3b): per-file ceilings for transmute / raw pointer casts /
//       < 0x10000 validity literals in .rs under ark-render/ + installer/ only, in
//       tools/hygiene-rails-baseline.json (ceilings only shrink via `--tighten`; new files must be zero).
//   (f) No hand-built FString over Rust memory: an `FString { data: <non-null>, .. }` literal outside
//       ark-render's `ue/` fails (the game frees by-value FStrings with FMemory::Free; see ue/fstring.rs).
//   (f) README.md "What OpenARK does" map: every Code path exists and every `openark`/`vps`/`ark`/
//       `OpenARK.exe`/`bun run` command in How is a real command (CAPABILITY_COMMAND_SOURCES).
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { commandError, wantsJson } from "./openark-shared";

export const HYGIENE_MAX_LINES = 1000;

export const HYGIENE_DOC_FILES = [
  "README.md",
  "AGENTS.md",
  "STATE.md",
] as const;

const ALLOWED_MD_FILES = new Set<string>(HYGIENE_DOC_FILES);

export const BANNED_DOC_PHRASES = [
  "Deleted legacy renderer",
  "live.wgsl / wgpu simulator crates were removed",
  "pass-by-pass Vulkan proof",
  "real-shader Vulkan path above is the only renderer",
  "never enforce arbitrary line-count caps",
] as const;

export const HYGIENE_ENFORCED_DIRS = [
  "installer",
] as const;

export const HYGIENE_ENFORCED_FILES = [
  "tools/openark.ts",
  "tools/check.ts",
  "tools/openark-ops.ts",
  "tools/openark-shared.ts",
  "tools/openark-hygiene.ts",
  "tools/openark-handoff.ts",
] as const;

export const HYGIENE_BASELINE_FILE = "tools/hygiene-oversize-baseline.json";
export const HYGIENE_RAILS_BASELINE_FILE = "tools/hygiene-rails-baseline.json";
/** Every ceiling raise, written only by `hygiene-check --raise` (openark-hygiene-rules.ts). */
export const HYGIENE_RAISES_FILE = "tools/hygiene-raises.json";
export type RaiseLedger = Record<string, { from: number | null; to: number; why: string; date: string }[]>;

export function readRaiseLedger(root: string, exists: (p: string) => boolean = existsSync, readFile: (p: string) => string = (p) => readFileSync(p, "utf8")): RaiseLedger {
  const p = path.join(root, HYGIENE_RAISES_FILE);
  try {
    return exists(p) ? (JSON.parse(readFile(p)) as RaiseLedger) : {};
  } catch {
    return {};
  }
}

/** The baseline on origin/main, or null outside a git checkout / without that ref (then raises are not checked). */
export function mainBaseline(root: string): Record<string, number> | null {
  if (!existsSync(path.join(root, ".git"))) return null;
  const r = spawnSync("git", ["-C", root, "show", `origin/main:${HYGIENE_BASELINE_FILE}`], { encoding: "utf8" });
  try {
    return r.status === 0 ? (JSON.parse(r.stdout) as Record<string, number>) : null;
  } catch {
    return null;
  }
}

/** Ceilings above origin/main's (or new entries) that `--raise` did not record: a hand edit of the baseline. */
export function unrecordedRaises(baseline: Record<string, number>, main: Record<string, number>, ledger: RaiseLedger): string[] {
  return Object.entries(baseline)
    .filter(([r, ceiling]) => (main[r] === undefined || ceiling > main[r]!) && !(ledger[r] ?? []).some((x) => x.to >= ceiling))
    .map(([r, ceiling]) => `${r}: ${main[r] ?? "new"} -> ${ceiling}`);
}
const RATCHET_ROOTS = ["ark-render", "tools", "games", "helpers"] as const;
const RAILS_ROOTS = ["ark-render", "installer"] as const;

export type RailPatternName = "transmute" | "ptr_cast" | "validity_literal";
export const RAIL_PATTERN_NAMES = ["transmute", "ptr_cast", "validity_literal"] as const satisfies readonly RailPatternName[];
export type RailCounts = Record<RailPatternName, number>;
export type RailsBaseline = Record<string, Partial<RailCounts>>;
const RATCHET_EXT = /\.(rs|ts|tsx)$/;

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

function walkFiles(dir: string): string[] {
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
    if (e.isDirectory()) out.push(...walkFiles(p));
    else if (e.isFile()) out.push(p);
  }
  return out.sort();
}

export function countLines(text: string): number {
  return text.split(/\r?\n/).length;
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
 * Enforces the 3-file markdown rule (README.md, AGENTS.md, STATE.md only),
 * banned stale phrase detection, and <=1,000-line limits on enforced modules.
 */
export function checkHygiene(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
  walk?: (dir: string) => string[];
  /** origin/main's oversize baseline; null skips the unrecorded-raise check. Default: read via git. */
  mainBaseline?: Record<string, number> | null;
} = {}): HygieneReport {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  const walk = opts.walk ?? walkFiles;
  const checks: HygieneCheck[] = [];
  const add = (id: string, ok: boolean, detail: string) => checks.push({ id, ok, detail });
  const rel = (p: string) => path.relative(root, p).replace(/\\/g, "/");

  // 1. Only README.md, AGENTS.md, and STATE.md may exist anywhere in the repo (zero docs/, zero nested .md).
  const allMd = walk(root)
    .map(rel)
    .filter((f) => f.toLowerCase().endsWith(".md") && !f.startsWith(".github/"));
  const forbiddenMd = allMd.filter((f) => !ALLOWED_MD_FILES.has(f));
  add(
    "root-docs-only",
    forbiddenMd.length === 0,
    forbiddenMd.length === 0
      ? "only README.md, AGENTS.md, and STATE.md exist (zero docs/ or nested .md)"
      : `forbidden markdown file(s) outside {README.md, AGENTS.md, STATE.md}: ${forbiddenMd.join(", ")}`,
  );

  // 2. Zero banned stale detour claims in README.md, AGENTS.md, STATE.md.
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

  // 3. <= 1,000-line ceiling on enforced tool files and untangled domain module directories.
  const checkFile = (p: string, id: string) => {
    let text = "";
    try {
      text = readFile(p);
    } catch {
      add(id, false, `unreadable enforced file ${rel(p)}`);
      return;
    }
    const n = countLines(text);
    add(id, n <= HYGIENE_MAX_LINES, n <= HYGIENE_MAX_LINES ? `${rel(p)}: ${n} lines <= ${HYGIENE_MAX_LINES}` : `${rel(p)}: ${n} lines exceeds ${HYGIENE_MAX_LINES}-line limit`);
  };

  for (const f of HYGIENE_ENFORCED_FILES) {
    const p = path.join(root, f);
    if (!exists(p)) add(`line-limit:${f}`, false, `missing enforced file ${f}`);
    else checkFile(p, `line-limit:${f}`);
  }

  for (const dir of HYGIENE_ENFORCED_DIRS) {
    const abs = path.join(root, dir);
    if (!exists(abs)) {
      add(`line-limit-dir:${dir}`, true, `${dir} not present yet (skipped)`);
      continue;
    }
    const files = walk(abs).filter((f) => /\.(rs|ts)$/.test(f) && !f.replace(/\\/g, "/").includes("/generated/"));
    if (!files.length) {
      add(`line-limit-dir:${dir}`, true, `${dir}: no .rs/.ts files yet`);
      continue;
    }
    for (const f of files) checkFile(f, `line-limit:${rel(f)}`);
  }

  // 4. Repo-wide ratchet: oversize files outside the enforced set may only shrink.
  const baseline = readBaseline(root, exists, readFile);
  const enforced = (r: string) =>
    (HYGIENE_ENFORCED_FILES as readonly string[]).includes(r) || HYGIENE_ENFORCED_DIRS.some((d) => r.startsWith(`${d}/`));
  const seen = new Set<string>();
  for (const top of RATCHET_ROOTS) {
    const abs = path.join(root, top);
    if (!exists(abs)) continue;
    for (const f of walk(abs)) {
      const r = rel(f);
      if (!RATCHET_EXT.test(r) || r.includes("/generated/") || enforced(r)) continue;
      let n = 0;
      try { n = countLines(readFile(f)); } catch { continue; }
      const ceiling = baseline[r];
      if (ceiling !== undefined) seen.add(r);
      if (n <= HYGIENE_MAX_LINES) {
        if (ceiling !== undefined) add(`ratchet:${r}`, false, `${r}: ${n} lines is now <= ${HYGIENE_MAX_LINES}; drop it from ${HYGIENE_BASELINE_FILE} (openark hygiene-check --tighten)`);
        continue;
      }
      if (ceiling === undefined) add(`line-limit:${r}`, false, `${r}: ${n} lines exceeds ${HYGIENE_MAX_LINES}-line limit (new oversize file)`);
      else if (n > ceiling) add(`line-limit:${r}`, false, `${r}: ${n} lines exceeds ${HYGIENE_MAX_LINES}-line limit and grew past its baseline ceiling ${ceiling}`);
    }
  }
  const stale = Object.keys(baseline).filter((r) => !seen.has(r));
  if (stale.length) add("ratchet:stale-baseline", false, `baseline lists missing file(s): ${stale.join(", ")} (openark hygiene-check --tighten)`);
  add("ratchet:oversize-count", true, `${Object.keys(baseline).length} legacy oversize files in ${HYGIENE_BASELINE_FILE} (ceilings only shrink)`);
  const main = opts.mainBaseline !== undefined ? opts.mainBaseline : mainBaseline(root);
  const handRaised = main ? unrecordedRaises(baseline, main, readRaiseLedger(root, exists, readFile)) : [];
  if (handRaised.length) add("ratchet:unrecorded-raise", false, `ceiling raised by hand (not via openark hygiene-check --raise <path> --to <N> --why "..."): ${handRaised.join(", ")}`);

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
  // 6. README "What OpenARK does" map: every owner path exists, every named command is real.
  const mapProblems = checkCapabilityMap(root, { exists, readFile, walk });
  add(
    "capability-map",
    mapProblems.length === 0,
    mapProblems.length === 0 ? `README.md "${CAPABILITY_MAP_HEADING.slice(3)}" paths and commands are real` : mapProblems.join("; "),
  );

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
      if (w[1] === "vps") return need("openark", "vps", "openark") ?? need("vps", w[2], "vps");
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
} = {}): string[] {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  let readme = "";
  try { readme = readFile(path.join(root, "README.md")); } catch { return ["README.md unreadable"]; }
  const { rows, error } = parseCapabilityMap(readme);
  if (error) return [error];
  const sets = loadCommandSets(root, opts);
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

function readBaseline(root: string, exists: (p: string) => boolean, readFile: (p: string) => string): Record<string, number> {
  const p = path.join(root, HYGIENE_BASELINE_FILE);
  if (!exists(p)) return {};
  try {
    return JSON.parse(readFile(p)) as Record<string, number>;
  } catch {
    return {};
  }
}

/**
 * Rewrite the baseline with min(current, ceiling) per file, dropping files that are gone or now
 * <= HYGIENE_MAX_LINES. Never raises a ceiling and never adds a file: growth must be split instead.
 */
export function tightenBaseline(root: string): { before: number; after: number; removed: string[] } {
  const baseline = readBaseline(root, existsSync, (p) => readFileSync(p, "utf8"));
  const next: Record<string, number> = {};
  const removed: string[] = [];
  for (const [r, ceiling] of Object.entries(baseline).sort(([a], [b]) => a.localeCompare(b))) {
    const p = path.join(root, r);
    const n = existsSync(p) ? countLines(readFileSync(p, "utf8")) : 0;
    if (n <= HYGIENE_MAX_LINES) removed.push(r);
    else next[r] = Math.min(n, ceiling);
  }
  writeFileSync(path.join(root, HYGIENE_BASELINE_FILE), `${JSON.stringify(next, null, 1)}\n`);
  return { before: Object.keys(baseline).length, after: Object.keys(next).length, removed };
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
            fix: `[root-docs-only] stray markdown ${f} (only README.md, AGENTS.md, STATE.md may exist)`,
            how: `git rm ${f}  # keep only README.md, AGENTS.md, STATE.md at repo root`,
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
    const lineMatch = /^(.+?): (\d+) lines exceeds/.exec(check.detail);
    if (check.id.startsWith("line-limit") && lineMatch) {
      const file = lineMatch[1] ?? check.detail;
      const lines = lineMatch[2] ?? "?";
      actions.push({
        fix: `[${check.id}] ${file} is ${lines} lines (limit ${HYGIENE_MAX_LINES})`,
        how: `Split ${file} (${lines} lines) into cohesive domain modules <= ${HYGIENE_MAX_LINES} lines`,
      });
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
    if (check.id === "ratchet:stale-rails-baseline") {
      actions.push({
        fix: `[${check.id}] ${check.detail}`,
        how: `Run openark hygiene-check --tighten to drop stale rails baseline entries from ${HYGIENE_RAILS_BASELINE_FILE}`,
      });
      continue;
    }
    if (check.id === "ratchet:unrecorded-raise") {
      actions.push({
        fix: `[${check.id}] ${check.detail}`,
        how: `Restore ${HYGIENE_BASELINE_FILE} (git checkout origin/main -- ${HYGIENE_BASELINE_FILE}) and split the file; if it truly must grow: openark hygiene-check --raise <path> --to <N> --why "<reason>"`,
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
  if (args.some((a) => /^--(rules|raise)(=|$)/.test(a))) {
    const { cmdHygieneRules } = await import("./openark-hygiene-rules");
    return cmdHygieneRules(root, args, json) ?? 2;
  }
  for (const arg of args) {
    if (arg !== "--json" && arg !== "--tighten") return commandError(`hygiene-check: unexpected argument "${arg}"`, json);
  }
  if (tighten) {
    const t = tightenBaseline(root);
    console.log(`tightened ${HYGIENE_BASELINE_FILE}: ${t.before} -> ${t.after} oversize files${t.removed.length ? ` (dropped ${t.removed.join(", ")})` : ""}`);
    const rt = tightenRailsBaseline(root);
    console.log(`tightened rails baseline: ${rt.before} -> ${rt.after} files${rt.removed.length ? ` (dropped ${rt.removed.join(", ")})` : ""}`);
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

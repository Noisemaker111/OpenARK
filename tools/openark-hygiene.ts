// openark-hygiene.ts — fail-closed 3-file root docs + doc-drift + clean module size gate.
// Three invariants:
//   (a) Exactly 3 markdown files in the entire repo: README.md, AGENTS.md, STATE.md (no docs/, no NORTH_STAR.md, no nested .md).
//   (b) Zero stale detour contradictions in README.md, AGENTS.md, STATE.md.
//   (c) Every .rs/.ts file inside enforced domain module dirs & tools stays <= HYGIENE_MAX_LINES (1,000).
import { existsSync, readFileSync, readdirSync } from "node:fs";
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
  "asa-render/crates/ark-ue-bridge/src/live_mesh/nanite",
  "asa-render/crates/ark-ue-bridge/src/live_mesh/landscape",
  "asa-render/crates/ark-renderer-host/src/live/cache_tex",
] as const;

export const HYGIENE_ENFORCED_FILES = [
  "tools/openark.ts",
  "tools/check.ts",
  "tools/openark-ops.ts",
  "tools/openark-shared.ts",
  "tools/openark-hygiene.ts",
  "tools/openark-handoff.ts",
] as const;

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
  let entries: ReturnType<typeof readdirSync>;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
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

/**
 * Pure-ish fail-closed lint: injectable exists/readFile/walk for tests.
 * Enforces the 3-file markdown rule (README.md, AGENTS.md, STATE.md only),
 * banned stale phrase detection, and <=1,000-line limits on enforced modules.
 */
export function checkHygiene(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
  walk?: (dir: string) => string[];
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

  const violations = checks.filter((c) => !c.ok).map((c) => `${c.id}: ${c.detail}`);
  return { ok: violations.length === 0, checks, violations };
}

export async function cmdHygieneCheck(args: string[]): Promise<number> {
  const json = wantsJson(args);
  for (const arg of args) {
    if (arg !== "--json") return commandError(`hygiene-check: unexpected argument "${arg}"`, json);
  }
  const root = fileURLToPath(new URL("../", import.meta.url));
  const report = checkHygiene(root);
  if (json) {
    console.log(JSON.stringify(report, null, 1));
  } else if (report.ok) {
    console.log("HYGIENE-CHECK PASS");
    for (const c of report.checks) console.log(`  ok ${c.id}: ${c.detail}`);
  } else {
    for (const c of report.checks) console.log(`  ${c.ok ? "ok" : "VIOLATION"} ${c.id}: ${c.detail}`);
    console.log("HYGIENE-CHECK FAIL");
  }
  return report.ok ? 0 : 1;
}

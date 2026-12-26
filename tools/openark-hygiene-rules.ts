// `openark hygiene-check --rules <path>`: every pattern rule that applies to one file (docs, rails
// counts, FString, raw offsets). There is no line-count limit (Jon 12/14).
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import {
  BANNED_DOC_PHRASES,
  countRailPatterns,
  countStringHeuristicContains,
  findHandBuiltFStrings,
  FSTRING_HOME,
  HYGIENE_DOC_FILES,
  HYGIENE_HEURISTICS_BASELINE_FILE,
  HYGIENE_RAILS_BASELINE_FILE,
  isHeuristicsScopedPath,
  isRailsScopedPath,
  RAIL_PATTERN_NAMES,
} from "./openark-hygiene";
import { OFFSET_FIX, offsetLintScoped } from "./offset-lint";
import { commandError } from "./openark-shared";

export interface FileRules {
  path: string;
  exists: boolean;
  rails: { pattern: string; count: number; ceiling: number }[] | null;
  heuristics: { count: number; ceiling: number } | null;
  rules: string[];
}

const norm = (p: string) => p.replace(/\\/g, "/").replace(/^\.\//, "");

function readJson<T>(file: string, fallback: T): T {
  try {
    return existsSync(file) ? (JSON.parse(readFileSync(file, "utf8")) as T) : fallback;
  } catch {
    return fallback;
  }
}

export function fileRules(root: string, relPath: string): FileRules {
  const r = norm(path.isAbsolute(relPath) ? path.relative(root, relPath) : relPath);
  const abs = path.join(root, r);
  const exists = existsSync(abs);
  const text = exists ? readFileSync(abs, "utf8") : "";
  const rules: string[] = [];
  if (r.toLowerCase().endsWith(".md")) {
    rules.push((HYGIENE_DOC_FILES as readonly string[]).includes(r)
      ? `doc: must not contain the banned stale phrases (${BANNED_DOC_PHRASES.length}); every backticked repo path, relative markdown link, and openark/bun command must exist`
      : r.startsWith("docs/")
        ? "doc: research/notes under docs/ are allowed (relative markdown links must exist)"
        : "doc: keep only README.md and AGENTS.md at root; put research/notes in docs/");
  }
  let rails: FileRules["rails"] = null;
  if (isRailsScopedPath(r)) {
    const counts = countRailPatterns(text);
    const entry = readJson<Record<string, Record<string, number>>>(path.join(root, HYGIENE_RAILS_BASELINE_FILE), {})[r] ?? {};
    rails = RAIL_PATTERN_NAMES.map((p) => ({ pattern: p, count: counts[p], ceiling: entry[p] ?? 0 }));
    rules.push("rails: transmute / `as *const|*mut` / `< 0x10000` validity literals only up to their ceiling; use helpers/game-toolkit");
  }
  let heuristics: FileRules["heuristics"] = null;
  if (isHeuristicsScopedPath(r)) {
    const count = exists ? countStringHeuristicContains(text) : 0;
    const baseline = readJson<Record<string, number>>(path.join(root, HYGIENE_HEURISTICS_BASELINE_FILE), {});
    const ceiling = typeof baseline[r] === "number" ? baseline[r] : 0;
    heuristics = { count, ceiling };
    rules.push("heuristics: string-literal `.contains(\"...\")` only up to its ceiling; use cdo_compiler token helpers");
  }
  if (r.endsWith(".rs") && !r.startsWith(FSTRING_HOME)) {
    const hits = exists ? findHandBuiltFStrings(text).length : 0;
    rules.push(`fstring: no \`FString { data: <non-null> }\` outside ${FSTRING_HOME} (pass ue::OwnedFString)${hits ? ` - ${hits} here now` : ""}`);
  }
  if (offsetLintScoped(r)) rules.push(`offsets: no new \`ptr + 0x..\` arithmetic; ${OFFSET_FIX}`);
  return { path: r, exists, rails, heuristics, rules };
}

export function formatFileRules(f: FileRules): string {
  const out = [`${f.path}${f.exists ? "" : ": does not exist yet"}`];
  for (const r of f.rules) out.push(`  ${r}`);
  for (const x of f.rails ?? []) out.push(`  rails ${x.pattern}: ${x.count} / ceiling ${x.ceiling}${x.count > x.ceiling ? " (FAILS)" : ""}`);
  if (f.heuristics) out.push(`  heuristics string-literal .contains: ${f.heuristics.count} / ceiling ${f.heuristics.ceiling}${f.heuristics.count > f.heuristics.ceiling ? " (FAILS)" : ""}`);
  if (!f.rules.length) out.push("  no pattern rules apply");
  return out.join("\n");
}

/** `--rules <path>` from hygiene-check's args; null when absent. */
export function cmdHygieneRules(root: string, args: string[], json: boolean): number | null {
  const i = args.indexOf("--rules");
  const rulesPath = i >= 0 ? args[i + 1] : args.find((a) => a.startsWith("--rules="))?.slice(8);
  if (rulesPath === undefined) return null;
  if (!rulesPath) return commandError("hygiene-check --rules <path>", json);
  const f = fileRules(root, rulesPath);
  console.log(json ? JSON.stringify(f, null, 1) : formatFileRules(f));
  return 0;
}

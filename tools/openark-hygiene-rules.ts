// `openark hygiene-check --rules <path>` and `--raise <path> --to <N> --why "<reason>"`.
//
// Agents read openark-hygiene.ts to learn a file's line cap and raised ceilings with sed. --rules
// prints every rule that applies to one file (cap, baseline ceiling, headroom, rails counts, banned
// patterns). --raise is the only way to lift a ceiling: it writes the baseline and records who/why
// in tools/hygiene-raises.json; a ceiling raised any other way fails hygiene-check
// (`ratchet:unrecorded-raise`, compared against origin/main).
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import {
  BANNED_DOC_PHRASES,
  countLines,
  countRailPatterns,
  findHandBuiltFStrings,
  FSTRING_HOME,
  HYGIENE_BASELINE_FILE,
  HYGIENE_DOC_FILES,
  HYGIENE_ENFORCED_DIRS,
  HYGIENE_ENFORCED_FILES,
  HYGIENE_MAX_LINES,
  HYGIENE_RAILS_BASELINE_FILE,
  HYGIENE_RAISES_FILE,
  isRailsScopedPath,
  RAIL_PATTERN_NAMES,
  type RaiseLedger,
  readRaiseLedger,
} from "./openark-hygiene";
import { commandError } from "./openark-shared";

export interface FileRules {
  path: string;
  exists: boolean;
  lines: number | null;
  cap: number;
  /** Baseline ceiling for a legacy oversize file (may only shrink). */
  ceiling: number | null;
  /** Lines left before the check fails. */
  headroom: number | null;
  /** Always <= cap, no baseline allowed (tools/openark*.ts, installer/). */
  strict: boolean;
  rails: { pattern: string; count: number; ceiling: number }[] | null;
  rules: string[];
  raises: RaiseLedger[string];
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
  const lines = exists ? countLines(text) : null;
  const strict = (HYGIENE_ENFORCED_FILES as readonly string[]).includes(r) || HYGIENE_ENFORCED_DIRS.some((d) => r.startsWith(`${d}/`));
  const ceiling = readJson<Record<string, number>>(path.join(root, HYGIENE_BASELINE_FILE), {})[r] ?? null;
  const limit = strict ? HYGIENE_MAX_LINES : Math.max(HYGIENE_MAX_LINES, ceiling ?? 0);
  const rules: string[] = [];
  const code = /\.(rs|ts|tsx)$/.test(r);
  if (r.toLowerCase().endsWith(".md")) {
    rules.push((HYGIENE_DOC_FILES as readonly string[]).includes(r)
      ? `doc: must not contain the banned stale phrases (${BANNED_DOC_PHRASES.length})`
      : "doc: only README.md, AGENTS.md and STATE.md may exist; put this in code comments or tests");
  }
  if (code) {
    rules.push(strict
      ? `lines: <= ${HYGIENE_MAX_LINES}, no baseline (split into domain modules)`
      : ceiling !== null
        ? `lines: legacy oversize, ceiling ${ceiling} (only shrinks: openark hygiene-check --tighten)`
        : `lines: <= ${HYGIENE_MAX_LINES}`);
  }
  let rails: FileRules["rails"] = null;
  if (isRailsScopedPath(r)) {
    const counts = countRailPatterns(text);
    const entry = readJson<Record<string, Record<string, number>>>(path.join(root, HYGIENE_RAILS_BASELINE_FILE), {})[r] ?? {};
    rails = RAIL_PATTERN_NAMES.map((p) => ({ pattern: p, count: counts[p], ceiling: entry[p] ?? 0 }));
    rules.push("rails: transmute / `as *const|*mut` / `< 0x10000` validity literals only up to their ceiling; use helpers/game-toolkit");
  }
  if (r.endsWith(".rs") && !r.startsWith(FSTRING_HOME)) {
    const hits = exists ? findHandBuiltFStrings(text).length : 0;
    rules.push(`fstring: no \`FString { data: <non-null> }\` outside ${FSTRING_HOME} (pass ue::OwnedFString)${hits ? ` - ${hits} here now` : ""}`);
  }
  return {
    path: r, exists, lines, cap: HYGIENE_MAX_LINES, ceiling, strict,
    headroom: lines === null || !code ? null : limit - lines,
    rails, rules,
    raises: readRaiseLedger(root)[r] ?? [],
  };
}

export function formatFileRules(f: FileRules): string {
  const out = [`${f.path}: ${f.exists ? `${f.lines} lines` : "does not exist yet"}`];
  if (f.headroom !== null) out.push(`  headroom: ${f.headroom} lines${f.headroom < 0 ? " (FAILS hygiene-check)" : ""}`);
  for (const r of f.rules) out.push(`  ${r}`);
  for (const x of f.rails ?? []) out.push(`  rails ${x.pattern}: ${x.count} / ceiling ${x.ceiling}${x.count > x.ceiling ? " (FAILS)" : ""}`);
  for (const x of f.raises) out.push(`  raised ${x.from ?? "new"} -> ${x.to} on ${x.date}: ${x.why}`);
  if (!f.strict && f.lines !== null && f.lines > (f.ceiling ?? f.cap)) {
    out.push(`  to lift the ceiling (last resort, split first): openark hygiene-check --raise ${f.path} --to ${f.lines} --why "<reason>"`);
  }
  return out.join("\n");
}

/** Set a legacy file's ceiling to `to` and record why. Refuses strict files and lowering (use --tighten). */
export function raiseCeiling(root: string, relPath: string, to: number, why: string, today = new Date().toISOString().slice(0, 10)): string {
  const r = norm(relPath);
  const f = fileRules(root, r);
  if (!f.exists) throw new Error(`${r} does not exist`);
  if (f.strict) throw new Error(`${r} is held to ${HYGIENE_MAX_LINES} lines with no baseline; split it`);
  if (!/\.(rs|ts|tsx)$/.test(r)) throw new Error(`${r} is not a .rs/.ts file`);
  if (why.trim().length < 12) throw new Error(`--why needs a real reason (got "${why}")`);
  if (!Number.isInteger(to) || to <= HYGIENE_MAX_LINES) throw new Error(`--to must be a line count above ${HYGIENE_MAX_LINES}`);
  if (f.ceiling !== null && to <= f.ceiling) throw new Error(`${r} ceiling is already ${f.ceiling}; lowering is openark hygiene-check --tighten`);
  if (f.lines !== null && to > f.lines + 50) throw new Error(`--to ${to} is far above the file's ${f.lines} lines; raise to what it needs`);
  const baselineFile = path.join(root, HYGIENE_BASELINE_FILE);
  const baseline = readJson<Record<string, number>>(baselineFile, {});
  baseline[r] = to;
  const sorted = Object.fromEntries(Object.entries(baseline).sort(([a], [b]) => a.localeCompare(b)));
  writeFileSync(baselineFile, `${JSON.stringify(sorted, null, 1)}\n`);
  const ledger = readRaiseLedger(root);
  (ledger[r] ??= []).push({ from: f.ceiling, to, why: why.trim(), date: today });
  const sortedLedger = Object.fromEntries(Object.entries(ledger).sort(([a], [b]) => a.localeCompare(b)));
  writeFileSync(path.join(root, HYGIENE_RAISES_FILE), `${JSON.stringify(sortedLedger, null, 1)}\n`);
  return `raised ${r}: ${f.ceiling ?? "new"} -> ${to} (recorded in ${HYGIENE_RAISES_FILE})`;
}

/** `--rules <path>` / `--raise <path> --to N --why "..."` from hygiene-check's args; null when neither. */
export function cmdHygieneRules(root: string, args: string[], json: boolean): number | null {
  const val = (flag: string) => {
    const i = args.indexOf(flag);
    return i >= 0 ? args[i + 1] : args.find((a) => a.startsWith(`${flag}=`))?.slice(flag.length + 1);
  };
  const rulesPath = val("--rules");
  const raisePath = val("--raise");
  if (rulesPath === undefined && raisePath === undefined) return null;
  if (raisePath !== undefined) {
    try {
      console.log(raiseCeiling(root, raisePath, Number(val("--to")), val("--why") ?? ""));
    } catch (e) {
      return commandError(`hygiene-check --raise: ${(e as Error).message}`, json);
    }
    console.log(formatFileRules(fileRules(root, raisePath)));
    return 0;
  }
  if (!rulesPath) return commandError("hygiene-check --rules <path>", json);
  const f = fileRules(root, rulesPath);
  console.log(json ? JSON.stringify(f, null, 1) : formatFileRules(f));
  return 0;
}

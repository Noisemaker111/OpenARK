// `openark parity` subcommands that do not run a wave. `explain` is the Stage 123 Stock-vs-Rust
// diff-explainer (explain.ts); the wave verbs (list/run/status/wait/down/diff/gate) stay in run.ts.
// NOTE for the Lead: run.ts (owned by Stage 121) needs its one-line dispatch —
//   if (sub === "explain") return parityExplain(rest);
// with `import { parityExplain } from "./parity.ts"` — after Stage 121 lands, since this stage must
// not edit run.ts. Until then: `bun tools/parity/parity.ts explain <report> [--diag <jsonl>] [--json]`.
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { explain, explainJson, explainText, parseExplainJson, parseExplainText, type ExplainInput } from "./explain.ts";

export interface ExplainArgs { path: string; diag?: string; json: boolean }

export function parseExplainArgs(rest: string[]): ExplainArgs {
  let path = "";
  let diag: string | undefined;
  let json = false;
  for (let i = 0; i < rest.length; i++) {
    const a = rest[i]!;
    if (a === "--json") json = true;
    else if (a === "--diag") { diag = rest[++i]; if (!diag) throw new Error("openark parity explain: --diag needs a boot_diag.jsonl path"); }
    else if (a === "--help" || a === "-h") throw new Error("usage: openark parity explain <report-or-dir> [--diag <boot_diag.jsonl>] [--json]");
    else if (!path) path = a;
    else throw new Error(`openark parity explain: unexpected argument '${a}'`);
  }
  if (!path) throw new Error("usage: openark parity explain <report-or-dir> [--diag <boot_diag.jsonl>] [--json]");
  return { path, diag, json };
}

/** A report file, or the newest parseable report inside a directory. */
export function resolveReport(path: string): { text: string; file: string } {
  const abs = resolve(path);
  if (!existsSync(abs)) throw new Error(`parity explain: no such path '${path}'`);
  if (!statSync(abs).isDirectory()) return { text: readFileSync(abs, "utf8"), file: abs };
  const files = readdirSync(abs)
    .filter((f) => f.endsWith(".json") || f.endsWith(".txt"))
    .map((f) => join(abs, f))
    .sort((x, y) => statSync(y).mtimeMs - statSync(x).mtimeMs);
  for (const f of files) {
    const text = readFileSync(f, "utf8");
    try { const inp = parseReportText(text); if (inp.metrics.length || inp.problems.length) return { text, file: f }; } catch { /* try next */ }
  }
  throw new Error(`parity explain: no parseable parity report (*.json / *.txt) in directory '${path}'`);
}

export function parseReportText(text: string): ExplainInput {
  const t = text.trimStart();
  if (t.startsWith("{")) {
    try { return parseExplainJson(text); } catch { /* fall through to text rows */ }
  }
  return parseExplainText(text);
}

/** `openark parity explain <report-or-dir> [--diag <jsonl>] [--json]`; exit code follows the verdict. */
export function parityExplain(rest: string[]): number {
  const args = parseExplainArgs(rest);
  const { text } = resolveReport(args.path);
  const diagText = args.diag ? readFileSync(resolve(args.diag), "utf8") : undefined;
  const e = explain(parseReportText(text), diagText);
  console.log(args.json ? explainJson(e) : explainText(e));
  return e.pass ? 0 : 1;
}

export function parityMain(argv: string[]): number {
  const [sub, ...rest] = argv;
  if (sub === "explain") return parityExplain(rest);
  throw new Error("usage: openark parity explain <report-or-dir> [--diag <boot_diag.jsonl>] [--json]  (wave verbs list|run|status|wait|collect|down|diff|gate live in tools/parity/run.ts)");
}

if (import.meta.main) {
  try { process.exit(parityMain(process.argv.slice(2))); }
  catch (err) { console.error(err instanceof Error ? err.message : err); process.exit(1); }
}

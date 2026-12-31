#!/usr/bin/env bun
/**
 * Validates score-list publication evidence and summarizes client function coverage.
 *
 *   list-publication.ts fetch-scripts <server|client> <repo-root> <evidence-dir>
 *   list-publication.ts check-scripts <server|client> <repo-root> <evidence-dir>
 *   list-publication.ts check-verdicts <verdicts.tsv>
 *   list-publication.ts coverage <marks.tsv> <verdicts.tsv> <out.json>
 *       [--commit SHA] [--script-commit SHA] [--at ISO]
 */
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export type Side = "server" | "client";

const VERDICTS_HEADER = "function\tcolumn\tsame\tdiffer\tnot_asked\treason\tblocks_reached\tblocks_total";
const ANSWER_METADATA = /^# [0-9a-f]{16}$/;
const NATIVE_FRAME_COLUMN = "effect...";
const SCRIPT_STATES = new Set(["exact", "partly", "differs", "missing", "unasked", "carries"]);
const STOCK_SCRIPTS = "stock-answers/script-verdicts.tsv";
const CLIENT_SCRIPTS = "client-answers/script-verdicts.tsv";

function linesOf(text: string): string[] {
  return text.split(/\r?\n/).filter((line) => line.length > 0);
}

function parseJsonObject(text: string, what: string): Record<string, unknown> {
  if (text.trim().length === 0) throw new Error(`${what} is empty`);
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    throw new Error(`${what} is not valid JSON`);
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error(`${what} is not a JSON object`);
  }
  return parsed as Record<string, unknown>;
}

export function scriptCommitFromScore(text: string): string {
  const score = parseJsonObject(text, "script-verdicts score.json");
  const commit = score.commit;
  if (typeof commit !== "string" || commit.length === 0) throw new Error("script-verdicts score.json has no commit");
  if (!/^[0-9a-f]{40}$/.test(commit)) throw new Error(`script-verdicts score.json commit ${JSON.stringify(commit)} is not a full git commit`);
  return commit;
}

export function validateScriptVerdictsText(name: string, text: string): number {
  const rows = linesOf(text);
  if (rows.length === 0) throw new Error(`script-verdicts ${name} is empty`);
  let scripts = 0;
  const seen = new Map<string, string>();
  for (let i = 0; i < rows.length; i++) {
    const line = rows[i];
    const fields = line.split("\t");
    if (fields.length !== 8) throw new Error(`script-verdicts ${name} line ${i + 1} has ${fields.length} columns, expected 8`);
    if (fields[0].length === 0) throw new Error(`script-verdicts ${name} line ${i + 1} has no package`);
    if (!SCRIPT_STATES.has(fields[2])) throw new Error(`script-verdicts ${name} line ${i + 1} has invalid state ${JSON.stringify(fields[2])}`);
    if (fields[2] === "carries") {
      if (fields[1].length > 0) throw new Error(`script-verdicts ${name} line ${i + 1} has a carries row with a script name`);
      if (!/^\d+$/.test(fields[3])) throw new Error(`script-verdicts ${name} line ${i + 1} has an invalid count ${JSON.stringify(fields[3])}`);
      if (fields[4].length > 0 || fields[5].length > 0) throw new Error(`script-verdicts ${name} line ${i + 1} has carries step or run counts`);
    } else {
      if (fields[1].length === 0) throw new Error(`script-verdicts ${name} line ${i + 1} has no script name`);
      for (const [index, label] of [[3, "asked"], [4, "need"], [5, "runs"]] as const) {
        if (!/^\d+$/.test(fields[index])) throw new Error(`script-verdicts ${name} line ${i + 1} has an invalid ${label} count ${JSON.stringify(fields[index])}`);
      }
      const asked = Number(fields[3]);
      const need = Number(fields[4]);
      const runs = Number(fields[5]);
      if (asked > need) throw new Error(`script-verdicts ${name} line ${i + 1} has mismatched steps ${asked} > ${need}`);
      if (fields[2] === "exact") {
        if (asked !== need) throw new Error(`script-verdicts ${name} line ${i + 1} is exact with mismatched steps ${asked} != ${need}`);
        if (asked === 0 || runs === 0) throw new Error(`script-verdicts ${name} line ${i + 1} is exact with no probes`);
      }
    }
    const key = `${fields[0]}\t${fields[1]}`;
    const earlier = seen.get(key);
    if (earlier !== undefined) {
      if (earlier !== line) throw new Error(`script-verdicts ${name} line ${i + 1} has a conflicting duplicate key ${key}`);
      continue;
    }
    seen.set(key, line);
    if (fields[2] !== "carries") scripts++;
  }
  if (scripts === 0) throw new Error(`script-verdicts ${name} has no script verdicts`);
  return rows.length;
}

export function validateScriptEvidence(side: Side, evidenceDir: string): string {
  const scorePath = join(evidenceDir, "score.json");
  if (!existsSync(scorePath)) throw new Error(`script-verdicts has no score.json at ${scorePath}`);
  const commit = scriptCommitFromScore(readFileSync(scorePath, "utf8"));

  const verdictsPath = join(evidenceDir, "verdicts.tsv");
  if (!existsSync(verdictsPath)) throw new Error("script-verdicts has no verdicts.tsv");
  validateScriptVerdictsText("verdicts.tsv", readFileSync(verdictsPath, "utf8"));

  if (side === "client") {
    const clientPath = join(evidenceDir, "client-verdicts.tsv");
    if (!existsSync(clientPath)) throw new Error("script-verdicts has no client-verdicts.tsv required by the client list");
    validateScriptVerdictsText("client-verdicts.tsv", readFileSync(clientPath, "utf8"));
  }
  return commit;
}

/** Stages exactly the fetched script evidence at the paths the list matchers read, removing stale copies first. */
export function stageScriptEvidence(side: Side, evidenceDir: string, root: string): string {
  const commit = validateScriptEvidence(side, evidenceDir);
  const verdicts = readFileSync(join(evidenceDir, "verdicts.tsv"));
  const clientVerdicts = side === "client" ? readFileSync(join(evidenceDir, "client-verdicts.tsv")) : null;

  for (const path of [STOCK_SCRIPTS, CLIENT_SCRIPTS]) rmSync(join(root, path), { force: true });
  mkdirSync(join(root, "stock-answers"), { recursive: true });
  writeFileSync(join(root, STOCK_SCRIPTS), verdicts);
  if (clientVerdicts !== null) {
    mkdirSync(join(root, "client-answers"), { recursive: true });
    writeFileSync(join(root, CLIENT_SCRIPTS), clientVerdicts);
  }
  return commit;
}

/** Checks the working tree still holds exactly the staged fetched evidence, with no duplicate script-verdicts path. */
export function checkStagedScripts(side: Side, evidenceDir: string, root: string): void {
  const expected: Array<[string, string]> = [[STOCK_SCRIPTS, "verdicts.tsv"]];
  if (side === "client") expected.push([CLIENT_SCRIPTS, "client-verdicts.tsv"]);
  for (const [target, source] of expected) {
    const path = join(root, target);
    if (!existsSync(path)) throw new Error(`missing staged script evidence ${target}`);
    if (!readFileSync(path).equals(readFileSync(join(evidenceDir, source)))) {
      throw new Error(`staged ${target} does not match fetched script-verdicts ${source}`);
    }
  }
  if (side === "server" && existsSync(join(root, CLIENT_SCRIPTS))) {
    throw new Error(`unexpected duplicate script evidence path ${CLIENT_SCRIPTS} on the server side`);
  }
}

function runGit(root: string, args: string[]): { code: number; out: string; err: string } {
  const result = Bun.spawnSync(["git", "-C", root, ...args], { stdout: "pipe", stderr: "pipe" });
  return { code: result.exitCode, out: result.stdout.toString(), err: result.stderr.toString() };
}

/** Fetches script-verdicts from origin, validates it and stages it; returns the source commit it names. */
export function fetchScripts(side: Side, root: string, evidenceDir: string): string {
  rmSync(evidenceDir, { recursive: true, force: true });
  mkdirSync(evidenceDir, { recursive: true });
  const ref = "refs/remotes/origin/script-verdicts";
  const fetched = runGit(root, ["fetch", "-q", "origin", `+refs/heads/script-verdicts:${ref}`]);
  if (fetched.code !== 0) {
    const detail = fetched.err.trim();
    throw new Error(`could not fetch script-verdicts from origin${detail ? `: ${detail}` : ""}`);
  }
  const head = runGit(root, ["rev-parse", "--verify", ref]).out.trim();
  if (!head) throw new Error("fetched script-verdicts has no head commit");
  const names = ["score.json", "verdicts.tsv", ...(side === "client" ? ["client-verdicts.tsv"] : [])];
  for (const name of names) {
    const shown = runGit(root, ["show", `${head}:${name}`]);
    if (shown.code !== 0) throw new Error(`fetched script-verdicts is missing ${name}`);
    writeFileSync(join(evidenceDir, name), shown.out);
  }
  const commit = stageScriptEvidence(side, evidenceDir, root);
  const known = runGit(root, ["cat-file", "-e", `${commit}^{commit}`]);
  if (known.code !== 0) throw new Error(`script-verdicts score.json names commit ${commit}, which is not in this repository`);
  return commit;
}

function isAnswerMetadata(line: string): boolean {
  return ANSWER_METADATA.test(line);
}

export function validateAnswerVerdictsText(text: string): number {
  const rows = linesOf(text);
  if (rows.length === 0) throw new Error("answer verdicts file is empty");
  if (rows[0] !== VERDICTS_HEADER) throw new Error("answer verdicts file has an invalid header");
  let data = 0;
  for (let i = 1; i < rows.length; i++) {
    if (isAnswerMetadata(rows[i])) continue;
    const fields = rows[i].split("\t");
    if (fields.length !== 8) throw new Error(`answer verdicts line ${i + 1} has ${fields.length} columns, expected 8`);
    if (fields[0].length === 0 || fields[1].length === 0) throw new Error(`answer verdicts line ${i + 1} has an empty function or column`);
    for (const n of [fields[2], fields[3], fields[4]]) {
      if (!/^\d+$/.test(n)) throw new Error(`answer verdicts line ${i + 1} has an invalid count`);
    }
    data++;
  }
  if (data === 0) throw new Error("answer verdicts file has no rows");
  return data;
}

export function checkAnswerVerdicts(path: string): number {
  if (!existsSync(path)) throw new Error(`missing answer verdicts file ${path}`);
  return validateAnswerVerdictsText(readFileSync(path, "utf8"));
}

export interface CoverageUnit {
  functions: number;
  partial: number;
  complete: number;
  reached: number;
  total: number;
  percent: number | null;
}

export interface BlockCoverage {
  basis: string;
  markedExactKeys: number;
  exactKeysWithCoverage: number;
  partialKeys: number;
  completeKeys: number;
  unknownKeys: number;
  conflictingKeys: number;
  units: { basicBlocks: CoverageUnit; entryPlusEdges: CoverageUnit };
}

interface FunctionFigures {
  pairs: Set<string>;
  units: Set<"basicBlocks" | "entryPlusEdges">;
  invalid: boolean;
}

export function blockCoverage(marksText: string, verdictsText: string, meta: { commit?: string; scriptCommit?: string; at?: string } = {}): BlockCoverage & {
  product?: string;
  commit?: string;
  scriptCommit?: string;
  at?: string;
} {
  validateAnswerVerdictsText(verdictsText);

  const exactKeys = new Set<string>();
  for (const line of linesOf(marksText)) {
    const fields = line.split("\t");
    if (fields.length !== 3) continue;
    if (fields[0] !== "exact" || fields[1] === "script") continue;
    if (fields[2].length > 0) exactKeys.add(fields[2]);
  }

  const figures = new Map<string, FunctionFigures>();
  for (const line of linesOf(verdictsText).slice(1)) {
    if (isAnswerMetadata(line)) continue;
    const fields = line.split("\t");
    if (fields[0].startsWith("/")) continue; // package proof rows, not function rows
    const functionName = fields[0];
    let entry = figures.get(functionName);
    if (!entry) {
      entry = { pairs: new Set(), units: new Set(), invalid: false };
      figures.set(functionName, entry);
    }
    const reached = fields[6].trim();
    const total = fields[7].trim();
    if (!/^\d+$/.test(reached) || !/^\d+$/.test(total)) {
      entry.invalid = true;
      continue;
    }
    const r = Number(reached);
    const t = Number(total);
    if (!Number.isSafeInteger(r) || !Number.isSafeInteger(t) || t <= 0 || r > t) {
      entry.invalid = true;
      continue;
    }
    entry.pairs.add(`${r}/${t}`);
    entry.units.add(fields[1] === NATIVE_FRAME_COLUMN ? "entryPlusEdges" : "basicBlocks");
  }

  const units: Record<"basicBlocks" | "entryPlusEdges", CoverageUnit> = {
    basicBlocks: { functions: 0, partial: 0, complete: 0, reached: 0, total: 0, percent: null },
    entryPlusEdges: { functions: 0, partial: 0, complete: 0, reached: 0, total: 0, percent: null },
  };
  let covered = 0;
  let partial = 0;
  let complete = 0;
  let unknown = 0;
  let conflicts = 0;

  for (const key of exactKeys) {
    const entry = figures.get(key);
    if (!entry) {
      unknown++;
      continue;
    }
    if (entry.invalid || entry.pairs.size !== 1 || entry.units.size !== 1) {
      unknown++;
      if (entry.pairs.size > 1 || entry.units.size > 1) conflicts++;
      continue;
    }
    const [pair] = [...entry.pairs];
    const [unit] = [...entry.units];
    const [r, t] = pair.split("/").map(Number);
    const tally = units[unit];
    covered++;
    tally.functions++;
    tally.reached += r;
    tally.total += t;
    if (r < t) {
      partial++;
      tally.partial++;
    } else {
      complete++;
      tally.complete++;
    }
  }
  for (const unit of Object.values(units)) {
    unit.percent = unit.total > 0 ? Math.round((unit.reached / unit.total) * 1_000_000) / 10_000 : null;
  }

  return {
    ...(meta.commit !== undefined ? { commit: meta.commit } : {}),
    ...(meta.scriptCommit !== undefined ? { scriptCommit: meta.scriptCommit } : {}),
    ...(meta.at !== undefined ? { at: meta.at } : {}),
    basis: "Exact non-script client-list keys joined to client-answers/verdicts.tsv on asked inputs; basic blocks and native frame entry-plus-conditional-edges are separate counters and are not summed; reached < total means partial, not wrong.",
    markedExactKeys: exactKeys.size,
    exactKeysWithCoverage: covered,
    partialKeys: partial,
    completeKeys: complete,
    unknownKeys: unknown,
    conflictingKeys: conflicts,
    units,
  };
}

function argAfter(args: string[], flag: string): string | undefined {
  const at = args.indexOf(flag);
  if (at < 0) return undefined;
  if (at + 1 >= args.length) throw new Error(`${flag} needs a value`);
  return args[at + 1];
}

function sideOf(text: string): Side {
  if (text === "server" || text === "client") return text;
  throw new Error(`unknown side ${JSON.stringify(text)}`);
}

if (import.meta.main) {
  try {
    const [command, ...args] = process.argv.slice(2);
    if (command === "fetch-scripts") {
      if (args.length !== 3) throw new Error("usage: list-publication.ts fetch-scripts <server|client> <repo-root> <evidence-dir>");
      console.log(fetchScripts(sideOf(args[0]), args[1], args[2]));
    } else if (command === "check-scripts") {
      if (args.length !== 3) throw new Error("usage: list-publication.ts check-scripts <server|client> <repo-root> <evidence-dir>");
      checkStagedScripts(sideOf(args[0]), args[2], args[1]);
    } else if (command === "check-verdicts") {
      if (args.length !== 1) throw new Error("usage: list-publication.ts check-verdicts <verdicts.tsv>");
      const rows = checkAnswerVerdicts(args[0]);
      console.log(`${args[0]}: ${rows} verdict rows`);
    } else if (command === "coverage") {
      if (args.length < 3) throw new Error("usage: list-publication.ts coverage <marks.tsv> <verdicts.tsv> <out.json> [--commit SHA] [--script-commit SHA] [--at ISO]");
      const [marksPath, verdictsPath, outPath] = args;
      const summary = {
        product: "ARK client, whole list",
        ...blockCoverage(readFileSync(marksPath, "utf8"), readFileSync(verdictsPath, "utf8"), {
          commit: argAfter(args, "--commit"),
          scriptCommit: argAfter(args, "--script-commit"),
          at: argAfter(args, "--at"),
        }),
      };
      writeFileSync(outPath, `${JSON.stringify(summary, null, 2)}\n`);
      console.log(`coverage: ${summary.exactKeysWithCoverage} exact keys with figures, ${summary.unknownKeys} unknown`);
    } else {
      throw new Error("usage: list-publication.ts <fetch-scripts|check-scripts|check-verdicts|coverage> ...");
    }
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    console.error(`::error::${message}`);
    process.exit(1);
  }
}

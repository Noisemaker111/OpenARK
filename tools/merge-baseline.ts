#!/usr/bin/env bun
// merge-baseline.ts — git merge driver for tools/hygiene-oversize-baseline.json (Stage 57).
//
// The baseline is a JSON map of file -> ceiling, and ceilings only shrink
// (`openark hygiene-check --tighten`); parallel worker branches based on a stale main used to
// conflict on it constantly (4 hand-resolutions on Dec 13 alone). Registered as the
// `openark-baseline` driver (see .gitattributes) by `openark setup-worktree` and `openark ready`,
// this driver merges it mechanically: union the keys, keep the LOWER ceiling when both sides
// changed a key, honour a deletion from either side, and drop keys whose file is visibly now
// <= HYGIENE_MAX_LINES (files the other side added/shrunk are invisible mid-merge and keep their
// entry for `hygiene-check --tighten` to judge on the merged tree — see baselineKeep). A legit ceiling raise recorded via
// `hygiene-check --raise` loses to a lower ceiling here on purpose (fail-closed): re-raise after
// landing and hygiene-check's unrecorded-raise gate still guards the baseline.
//
// Driver protocol (gitattributes(5)): invoked as
//   <bun> merge-baseline.ts %O %A %B %P
// %O = ancestor, %A = ours (the merged result is written here), %B = theirs, %P = pathname.
// Exit 0 = merged clean; exit 1 leaves %A untouched so git reports a normal conflict.
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { HYGIENE_BASELINE_FILE, HYGIENE_MAX_LINES, countLines } from "./openark-hygiene.ts";

export const BASELINE_MERGE_DRIVER = "openark-baseline";
export const BASELINE_MERGE_DRIVER_NAME = "OpenARK hygiene oversize baseline (union keys, lower ceiling wins)";
export type OversizeBaseline = Record<string, number>;

/** Parse a baseline JSON text (empty text = no ancestor entries). Throws on anything malformed. */
export function parseBaseline(text: string): OversizeBaseline {
  if (!text.trim()) return {};
  const raw = JSON.parse(text) as unknown;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) throw new Error("baseline is not a JSON object");
  const out: OversizeBaseline = {};
  for (const [rel, ceiling] of Object.entries(raw)) {
    if (typeof ceiling !== "number" || !Number.isFinite(ceiling) || ceiling <= 0) {
      throw new Error(`baseline ceiling for ${rel} is not a positive number`);
    }
    out[rel] = ceiling;
  }
  return out;
}

/**
 * Three-way merge of two baselines against their ancestor: keys added on either side survive,
 * a key deleted on either side stays deleted, a key changed on both sides keeps the lower
 * ceiling, and `keep(rel)` drops entries whose file is gone or no longer oversize.
 */
export function mergeBaselineObjects(
  ancestor: OversizeBaseline,
  ours: OversizeBaseline,
  theirs: OversizeBaseline,
  keep: (rel: string) => boolean,
): OversizeBaseline {
  const keys = new Set([...Object.keys(ours), ...Object.keys(theirs)]);
  const out: OversizeBaseline = {};
  for (const rel of [...keys].sort()) {
    const inOurs = Object.hasOwn(ours, rel);
    const inTheirs = Object.hasOwn(theirs, rel);
    const inAncestor = Object.hasOwn(ancestor, rel);
    let ceiling: number | undefined;
    if (inOurs && inTheirs) ceiling = Math.min(ours[rel]!, theirs[rel]!);
    else if (inOurs) ceiling = inAncestor ? undefined : ours[rel]; // deleted by theirs
    else ceiling = inAncestor ? undefined : theirs[rel]; // deleted by ours
    if (ceiling !== undefined && keep(rel)) out[rel] = ceiling;
  }
  return out;
}

/** The canonical on-disk baseline form: sorted keys, one-space indent, trailing newline. */
export function formatBaseline(baseline: OversizeBaseline): string {
  const sorted = Object.fromEntries(Object.entries(baseline).sort(([a], [b]) => a.localeCompare(b)));
  return `${JSON.stringify(sorted, null, 1)}\n`;
}

/**
 * Keep entries whose file is still over the line cap, judging from every version visible
 * mid-merge: index stages first, then the working tree.
 *
 * Verified limitation (Stage 57 debug): when git runs this driver during an ort merge, the
 * other side's files are not yet in the index or on disk, and MERGE_HEAD is not written, so
 * a file added (or shrunk) by theirs is INVISIBLE here. Dropping its entry would be wrong
 * and expensive to undo (`--raise`), so an unseen file keeps its entry and hygiene-check
 * defers the verdict: `openark hygiene-check --tighten` drops entries whose file is gone
 * or <= the cap once the merged tree is on disk. A visible file over the cap on any side
 * keeps its entry; a visible file at/under the cap on every visible side drops it.
 */
export function baselineKeep(root: string): (rel: string) => boolean {
  let stageCache: Map<string, string[]> | null = null;
  const stages = (): Map<string, string[]> => {
    if (stageCache) return stageCache;
    stageCache = new Map();
    const r = spawnSync("git", ["ls-files", "-s", "-z"], { cwd: root, encoding: "utf8" });
    if (r.status === 0 && r.stdout) {
      for (const entry of r.stdout.split("\0")) {
        const m = /^(\d+) ([0-9a-f]{40}) \d+\t(.*)$/.exec(entry);
        if (m?.[3] && m[2]) (stageCache.get(m[3]) ?? stageCache.set(m[3], []).get(m[3])!).push(m[2]);
      }
    }
    return stageCache;
  };
  const blobLines = (sha: string): number | null => {
    const r = spawnSync("git", ["cat-file", "-p", sha], { cwd: root, encoding: "utf8" });
    return r.status === 0 ? countLines(r.stdout ?? "") : null;
  };
  return (rel) => {
    const seen: number[] = [];
    for (const sha of stages().get(rel) ?? []) {
      const n = blobLines(sha);
      if (n !== null) seen.push(n);
    }
    const abs = path.join(root, rel.replace(/\//g, path.sep));
    if (existsSync(abs)) {
      try {
        seen.push(countLines(readFileSync(abs, "utf8")));
      } catch {
        // unreadable visible file: fall through to the unseen rule below
      }
    }
    if (!seen.length) return true; // not visible mid-merge: defer to hygiene --tighten
    return seen.some((n) => n > HYGIENE_MAX_LINES);
  };
}

function gitText(cwd: string, args: string[]): { code: number; out: string } {
  const r = spawnSync("git", args, { cwd, encoding: "utf8" });
  return { code: r.status ?? 1, out: (r.stdout ?? "").trim() };
}

/** The exact `merge.<driver>.driver` command value pointing at `scriptAbs` via `bunAbs`. */
export function baselineDriverCommand(scriptAbs: string, bunAbs: string): string {
  const q = (p: string) => `"${p.replace(/\\/g, "/").replace(/"/g, '\\"')}"`;
  return `${q(bunAbs)} ${q(scriptAbs)} %O %A %B %P`;
}

export interface BaselineMergeDriverResult {
  action: "registered" | "present" | "would-register" | "skipped";
  /** The desired driver command, when a script was found. */
  driver?: string;
  /** The driver script the command points at. */
  script?: string;
  note?: string;
}

/**
 * Register the `openark-baseline` merge driver in this checkout's git config (shared across
 * worktrees). Prefers the MAIN checkout's copy of this script (found via --git-common-dir) so
 * the registration survives worktree pruning; falls back to the current checkout's copy.
 * `check: true` reports without writing. Never throws: a non-git dir or a missing script is a
 * `skipped` result, so worktree setup in a scratch dir stays harmless.
 */
export function ensureBaselineMergeDriver(
  checkoutDir: string,
  opts: { check?: boolean; scriptPath?: string; bunPath?: string } = {},
): BaselineMergeDriverResult {
  const probe = gitText(checkoutDir, ["rev-parse", "--path-format=absolute", "--git-common-dir", "--show-toplevel"]);
  if (probe.code !== 0) return { action: "skipped", note: "not a git checkout" };
  const [commonDir, topLevel] = probe.out.split(/\r?\n/).map((l) => l.trim());
  if (!commonDir || !topLevel) return { action: "skipped", note: "could not resolve git dirs" };
  const mainRoot = path.dirname(commonDir);
  const scriptRel = path.join("tools", "merge-baseline.ts");
  const candidates = [opts.scriptPath, path.join(mainRoot, scriptRel), path.join(topLevel, scriptRel)].filter(
    (p): p is string => Boolean(p),
  );
  const script = candidates.find((p) => existsSync(p));
  if (!script) return { action: "skipped", note: `driver script not found (${scriptRel} in main or current checkout)` };
  const bunAbs =
    opts.bunPath ??
    (typeof Bun !== "undefined" ? (Bun.which("bun") ?? process.execPath) : process.execPath);
  const driver = baselineDriverCommand(script, bunAbs);
  const existing = gitText(checkoutDir, ["config", "--get", `merge.${BASELINE_MERGE_DRIVER}.driver`]);
  if (existing.code === 0 && existing.out === driver) return { action: "present", driver, script };
  if (opts.check) return { action: "would-register", driver, script };
  const set = gitText(checkoutDir, ["config", `merge.${BASELINE_MERGE_DRIVER}.driver`, driver]);
  if (set.code !== 0) return { action: "skipped", driver, script, note: "git config merge driver failed" };
  gitText(checkoutDir, ["config", `merge.${BASELINE_MERGE_DRIVER}.name`, BASELINE_MERGE_DRIVER_NAME]);
  return { action: "registered", driver, script };
}

/** The live driver: merge %O/%A/%B in place. Returns the process exit code (0 = clean). */
export function runBaselineMergeDriver(argv: string[], cwd: string = process.cwd()): number {
  const [ancestorFile, oursFile, theirsFile] = argv;
  if (!ancestorFile || !oursFile || !theirsFile) {
    console.error("merge-baseline: usage: merge-baseline.ts %O %A %B [%P]");
    return 2;
  }
  try {
    const read = (f: string) => (existsSync(f) ? readFileSync(f, "utf8") : "");
    const top = gitText(cwd, ["rev-parse", "--show-toplevel"]);
    const root = top.code === 0 && top.out ? top.out : cwd;
    const merged = mergeBaselineObjects(
      parseBaseline(read(ancestorFile)),
      parseBaseline(read(oursFile)),
      parseBaseline(read(theirsFile)),
      baselineKeep(root),
    );
    writeFileSync(oursFile, formatBaseline(merged));
    return 0;
  } catch (e) {
    console.error(`merge-baseline: ${(e as Error).message} (leaving conflict for a human)`);
    return 1;
  }
}

export { HYGIENE_BASELINE_FILE };

if (import.meta.main) {
  process.exit(runBaselineMergeDriver(process.argv.slice(2)));
}

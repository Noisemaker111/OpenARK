// The last green tools/check.ts run, keyed by the exact content it tested, so `openark ready`
// does not run the same gate again on the same tree (Dec 13: workers ran check.ts and then
// `ready` ran it again, ~2.5 h of duplicate gates across one day's workers).
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";

export interface CheckPass {
  /** git tree id of every non-ignored file in the checkout (committed or not) when the gate passed. */
  tree: string;
  /** gateOs() of the run: a Windows pass says nothing about Linux-only crates and the other way round. */
  os: string;
  head: string;
  at: string;
  wallS: number;
}

function git(root: string, args: string[], env?: Record<string, string>): string | null {
  const r = spawnSync("git", args, { cwd: root, encoding: "utf8", env: env ? { ...process.env, ...env } : undefined });
  return r.status === 0 ? r.stdout.trim() : null;
}

/**
 * Lives in the repo's common git dir, never in the tree it describes, and is shared by every worktree:
 * a pass is keyed by the content tree id, so a worker's `ready` pass is reused by `land` on main once
 * main fast-forwards to the same tree (Dec 14: each worktree kept its own pass, so land re-ran check
 * every time, median 114 s).
 */
export function passFile(root: string): string | null {
  const p = git(root, ["rev-parse", "--path-format=absolute", "--git-common-dir"]);
  return p ? path.join(path.resolve(root, p), "openark-check-passes.json") : null;
}

/** Passes kept: enough for every worktree's latest few. */
const KEEP = 64;

export function readPasses(root: string): CheckPass[] {
  const f = passFile(root);
  if (!f || !existsSync(f)) return [];
  try {
    const v = JSON.parse(readFileSync(f, "utf8"));
    return Array.isArray(v) ? (v as CheckPass[]) : [];
  } catch {
    return [];
  }
}

/**
 * The tree id of what is on disk now: tracked and untracked files minus .gitignore, through a
 * scratch index (a copy of the real one, so unchanged files are not re-hashed). Null outside git.
 */
export function contentTree(root: string): string | null {
  const index = git(root, ["rev-parse", "--git-path", "index"]);
  const scratch = git(root, ["rev-parse", "--git-path", `openark-check-index-${process.pid}`]);
  if (!index || !scratch) return null;
  const idx = path.resolve(root, index);
  const tmp = path.resolve(root, scratch);
  try {
    if (existsSync(idx)) copyFileSync(idx, tmp);
    const env = { GIT_INDEX_FILE: tmp };
    if (git(root, ["add", "-A", "."], env) === null) return null;
    return git(root, ["write-tree"], env);
  } finally {
    rmSync(tmp, { force: true });
  }
}

/** The newest recorded pass from any worktree. */
export function readPass(root: string): CheckPass | null {
  return readPasses(root).at(-1) ?? null;
}

export function recordPass(root: string, pass: CheckPass): void {
  const f = passFile(root);
  if (!f) return;
  const kept = readPasses(root).filter((p) => !(p.tree === pass.tree && p.os === pass.os));
  const tmp = `${f}.${process.pid}.tmp`;
  writeFileSync(tmp, `${JSON.stringify([...kept, pass].slice(-KEEP), null, 1)}\n`);
  renameSync(tmp, f);
}

/** A recorded pass (from any worktree) that covers exactly `tree` on `os`, else null. */
export function passFor(root: string, tree: string | null, os: string): CheckPass | null {
  if (!tree) return null;
  return readPasses(root).findLast((p) => p.tree === tree && p.os === os) ?? null;
}

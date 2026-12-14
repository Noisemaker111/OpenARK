// The last green tools/check.ts run, keyed by the exact content it tested, so `openark ready`
// does not run the same gate again on the same tree (Dec 13: workers ran check.ts and then
// `ready` ran it again, ~2.5 h of duplicate gates across one day's workers).
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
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

/** Lives in the checkout's own git dir, never in the tree it describes. */
export function passFile(root: string): string | null {
  const p = git(root, ["rev-parse", "--git-path", "openark-check-pass.json"]);
  return p ? path.resolve(root, p) : null;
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

export function readPass(root: string): CheckPass | null {
  const f = passFile(root);
  if (!f || !existsSync(f)) return null;
  try {
    return JSON.parse(readFileSync(f, "utf8")) as CheckPass;
  } catch {
    return null;
  }
}

export function recordPass(root: string, pass: CheckPass): void {
  const f = passFile(root);
  if (f) writeFileSync(f, `${JSON.stringify(pass, null, 1)}\n`);
}

/** The recorded pass when it covers exactly `tree` on `os`, else null. */
export function passFor(root: string, tree: string | null, os: string): CheckPass | null {
  const p = readPass(root);
  return tree && p && p.tree === tree && p.os === os ? p : null;
}

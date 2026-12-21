// Hot reload's record: `openark dev` appends one line when a clean tree's client payload went fully live in a
// running game (Jon, Dec 20: in-game changes are tried by hot reloading them into the game and servers he
// already runs, never by booting a second ARK). The record is evidence of real use; it never gates landing
// (`door` is the one check on main).
import { createHash } from "node:crypto";
import { appendFileSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";

/** Inputs of the client payload `openark dev` hot-swaps into a running Tiny (its build, symbols and staging). */
export const HOT_CLIENT = [
  "ark-render/Cargo.toml",
  "ark-render/Cargo.lock",
  "ark-render/crates/ark-render/",
  "games/evolved/arkpdb/",
  "helpers/",
  "tools/dev.ts",
  "tools/symbols.ts",
];

export interface HotReloadProof {
  /** clientKey() of the tree that went live. */
  key: string;
  at: string;
  head: string;
  version: string;
  target: string;
  reason: string;
}

/** The primary checkout root for `cwd` (the first `git worktree list` entry); `cwd` when git fails. */
export function primaryCheckoutRoot(cwd: string): string {
  const p = Bun.spawnSync(["git", "worktree", "list", "--porcelain"], { cwd, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode === 0) {
    for (const line of p.stdout.toString().split(/\r?\n/)) {
      const dir = line.startsWith("worktree ") ? line.slice("worktree ".length).trim() : "";
      if (dir) return dir;
    }
  }
  return cwd;
}

/** A stable key for the client payload's inputs at `rev` (git blob ids, so a dirty tree never matches). */
export function clientKey(root: string, rev = "HEAD"): string {
  const p = Bun.spawnSync(["git", "ls-tree", "-r", rev, "--", ...HOT_CLIENT.map((s) => s.replace(/\/$/, ""))], { cwd: root, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) throw new Error(`git ls-tree failed: ${p.stderr.toString().trim()}`);
  return createHash("sha256").update(p.stdout.toString()).digest("hex").slice(0, 16);
}

/** True when the working tree differs from HEAD in any client payload input. */
export function clientDirty(root: string): boolean {
  const p = Bun.spawnSync(["git", "status", "--porcelain", "--", ...HOT_CLIENT.map((s) => s.replace(/\/$/, ""))], { cwd: root, stdout: "pipe" });
  return p.stdout.toString().trim().length > 0;
}

/** The shared record (primary checkout's target/, so every worktree's `openark dev` writes to one file). */
export const proofFile = (primaryRoot: string) => join(primaryRoot, "target", "hot-reload-proofs.jsonl");

export function writeProof(file: string, proof: HotReloadProof) {
  mkdirSync(dirname(file), { recursive: true });
  appendFileSync(file, `${JSON.stringify(proof)}\n`);
}

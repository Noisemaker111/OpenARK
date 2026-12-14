// Single source of truth for repo-root-relative POSIX paths (matching `git diff/log --name-only` and `repo-map`).
import { existsSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";

/** Engine workspace directory (`<repoRoot>/ark-render`). */
export const ENGINE_DIR = resolve(import.meta.dir, "..", "..");

/** Normalizes slashes to POSIX `/` and drops any leading `./`. */
export function toPosixPath(p: string): string {
  return p.replace(/\\/g, "/").replace(/^\.\//, "");
}

/**
 * Finds the enclosing git repository root (handles both `.git` directories and worktree `.git` files).
 * Falls back to `resolve(fromDir)` for standalone temp fixtures outside any git checkout.
 */
export function findRepoRoot(fromDir = ENGINE_DIR): string {
  let cur = resolve(fromDir);
  while (true) {
    if (existsSync(join(cur, ".git"))) return cur;
    const parent = dirname(cur);
    if (parent === cur) return resolve(fromDir);
    cur = parent;
  }
}

/** Enclosing git repository root for this checkout. */
export const REPO_ROOT = findRepoRoot(ENGINE_DIR);

/**
 * Converts a path relative to `baseDir` (default `ENGINE_DIR`, i.e. `ark-render/`) — or an absolute path
 * inside the repo — into the repo-root-relative POSIX path that `git diff --name-only`, `git log --name-only`,
 * and `repo-map` emit. Preserves a trailing `/` for directory prefixes.
 */
export function repoRelativePath(
  pathFromBase: string,
  baseDir = ENGINE_DIR,
  repoRoot = findRepoRoot(baseDir),
): string {
  const trailingSlash = /[\\/]$/.test(pathFromBase);
  const abs = resolve(baseDir, pathFromBase);
  const rel = toPosixPath(relative(repoRoot, abs));
  return trailingSlash && rel && !rel.endsWith("/") ? `${rel}/` : rel;
}

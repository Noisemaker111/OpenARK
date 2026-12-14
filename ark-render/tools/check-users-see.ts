#!/usr/bin/env bun
// Enforces that any commit or PR touching user-visible UI or gameplay settings carries a "Users see:" line.
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { ENGINE_DIR, repoRelativePath, toPosixPath } from "./lib/repo-paths.ts";

const REPO = ENGINE_DIR;

const USER_VISIBLE_ENGINE_PATHS = [
  "crates/panel/web/",
  "crates/panel/static/dist/",
  "crates/panel/static/settings.json",
  "crates/panel/src/pack.rs",
  "crates/panel/src/config.rs",
  "crates/panel/src/config/",
  "crates/livemods/src/spawns/",
  "crates/livemods/src/live_settings/",
  "crates/ark-render/src/join_overlay.rs",
  "crates/ark-render/src/modsync.rs",
  "crates/ark-render/src/modsync/",
] as const;

export function userVisiblePaths(repoDir = REPO): string[] {
  return USER_VISIBLE_ENGINE_PATHS.map((p) => repoRelativePath(p, repoDir));
}

/** Repo-root-relative paths/prefixes (trailing `/` = directory) requiring a `Users see:` commit line. */
export const USER_VISIBLE_PATHS: readonly string[] = userVisiblePaths();

export function isUserVisiblePath(p: string): boolean {
  const norm = toPosixPath(p);
  return USER_VISIBLE_PATHS.some((target) => (target.endsWith("/") ? norm.startsWith(target) : norm === target));
}

export function hasUsersSeeLine(message: string): boolean {
  return /^Users see:\s*\S.{4,}/im.test(message);
}

/** A pushed commit cannot be amended, so a later commit may carry its line as
 *  `Users see (<sha, 7+ hex>): ...`. Returns the sha prefixes such lines cover. */
export function usersSeeFor(message: string): string[] {
  return [...message.matchAll(/^Users see \(([0-9a-f]{7,40})\):\s*\S.{4,}/gim)].map((m) => m[1].toLowerCase());
}

function git(args: string[], repo = REPO): { ok: boolean; stdout: string; stderr: string } {
  const r = spawnSync("git", args, { cwd: repo, encoding: "utf8", maxBuffer: 64 * 1024 * 1024 });
  return { ok: r.status === 0, stdout: (r.stdout || "").trim(), stderr: (r.stderr || "").trim() };
}

export interface CommitInfo {
  sha: string;
  message: string;
  files: string[];
}

const REC = "\x1e";
const FLD = "\x1f";

/** Parses `git log --format=%x1e%H%x1f%B%x1f --name-only` output into one record per commit. */
export function parseCommitLog(out: string): CommitInfo[] {
  return out
    .split(REC)
    .filter((r) => r.trim())
    .map((rec) => {
      const [sha, message = "", files = ""] = rec.split(FLD);
      return {
        sha: sha.trim(),
        message: message.trim(),
        files: files.split("\n").map((l) => l.trim()).filter(Boolean),
      };
    });
}

/**
 * Every commit in `spec` (a `base..head` range, or one commit) with its message and touched
 * paths, from ONE `git log` call. (It used to cost 3 git spawns per commit, ~2.6 s for 26
 * commits on Windows, which made every `vps.ts ship` and its test pay that.)
 */
export function readCommits(spec: { range?: string; commit?: string }, repo = REPO): { ok: true; commits: CommitInfo[] } | { ok: false; error: string } {
  const sel = spec.range ? [spec.range] : ["-1", spec.commit ?? "HEAD"];
  // --no-renames matches the old per-commit `diff-tree -r` (both sides of a rename are listed);
  // merges list no files, as `diff-tree` without -m did.
  const r = git(["-c", "core.quotePath=false", "log", "--no-renames", "--name-only", `--format=${"%x1e%H%x1f%B%x1f"}`, ...sel, "--"], repo);
  if (!r.ok) return { ok: false, error: r.stderr || `invalid ${spec.range ? "range" : "commit"} ${spec.range ?? spec.commit ?? "HEAD"}` };
  return { ok: true, commits: parseCommitLog(r.stdout) };
}

/** The refusal text for one commit, or null when it is fine. Pure. */
export function checkCommit(c: CommitInfo, coveredLater: string[] = []): string | null {
  const touched = c.files.filter(isUserVisiblePath);
  if (touched.length === 0) return null;
  if (hasUsersSeeLine(c.message)) return null;
  if (coveredLater.some((p) => c.sha.toLowerCase().startsWith(p))) return null;
  const short = c.sha.slice(0, 8);
  const subj = c.message.split("\n")[0] || "(no subject)";
  return [
    `REFUSED: commit ${short} ("${subj}") touches user-visible UI or gameplay settings without a "Users see:" line:`,
    ...touched.slice(0, 8).map((f) => `  - ${f}`),
    touched.length > 8 ? `  ... and ${touched.length - 8} more` : "",
    `Add a plain line to the commit/PR body:  Users see: <what Jon & friends will notice>`,
    `(already pushed? a later commit can carry:  Users see (${short}): <what they will notice>)`,
  ]
    .filter(Boolean)
    .join("\n");
}

/** Pure: refusals for a list of commits, honoring later `Users see (<sha>):` cover lines. */
export function checkCommits(commits: CommitInfo[]): string[] {
  const covered = commits.flatMap((c) => usersSeeFor(c.message));
  return commits.map((c) => checkCommit(c, covered)).filter((e): e is string => e !== null);
}

/** In-process check used by `vps.ts ship/stage`: prints like the CLI, returns pass/fail. */
export function runUsersSeeCheck(spec: { range?: string; commit?: string }, repo = REPO): boolean {
  const read = readCommits(spec, repo);
  if (!read.ok) {
    console.error(read.error);
    return false;
  }
  const failures = checkCommits(read.commits);
  for (const f of failures) console.error(f);
  if (failures.length === 0) console.log(`users-see check ok (${read.commits.length} commit${read.commits.length === 1 ? "" : "s"})`);
  return failures.length === 0;
}

function main() {
  const args = process.argv.slice(2);
  if (args.includes("-h") || args.includes("--help")) {
    console.log(`Usage:
  bun tools/check-users-see.ts                       check HEAD
  bun tools/check-users-see.ts --commit <sha>        check one commit
  bun tools/check-users-see.ts --range <base..head>  check every commit in range
  bun tools/check-users-see.ts --commit-msg <file>   check staged diff against commit message file`);
    process.exit(0);
  }

  const msgIdx = args.indexOf("--commit-msg");
  if (msgIdx >= 0 && args[msgIdx + 1]) {
    const msg = readFileSync(args[msgIdx + 1], "utf8");
    const staged = git(["diff", "--cached", "--name-only"]).stdout.split("\n").map((s) => s.trim()).filter(Boolean);
    const touched = staged.filter(isUserVisiblePath);
    if (touched.length > 0 && !hasUsersSeeLine(msg)) {
      console.error('REFUSED: staged changes touch user-visible UI or gameplay settings without a "Users see:" line:');
      for (const f of touched.slice(0, 10)) console.error(`  - ${f}`);
      console.error("Add to the commit message:  Users see: <what Jon & friends will notice>");
      process.exit(1);
    }
    process.exit(0);
  }

  const rangeIdx = args.indexOf("--range");
  const commitIdx = args.indexOf("--commit");
  const spec =
    rangeIdx >= 0 && args[rangeIdx + 1]
      ? { range: args[rangeIdx + 1] }
      : { commit: commitIdx >= 0 && args[commitIdx + 1] ? args[commitIdx + 1] : "HEAD" };
  process.exit(runUsersSeeCheck(spec) ? 0 : 1);
}

if (import.meta.main) main();

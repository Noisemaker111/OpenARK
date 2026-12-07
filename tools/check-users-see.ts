#!/usr/bin/env bun
// Enforces that any commit or PR touching user-visible UI or gameplay settings carries a "Users see:" line.
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const REPO = resolve(import.meta.dir, "..");

const USER_VISIBLE_PATTERNS: RegExp[] = [
  /^crates\/panel\/web\//,
  /^crates\/panel\/static\/dist\//,
  /^crates\/panel\/static\/settings\.json$/,
  /^crates\/panel\/src\/pack\.rs$/,
  /^crates\/panel\/src\/config\.rs$/,
  /^crates\/livemods\/src\/spawns\.rs$/,
  /^crates\/livemods\/src\/live_settings\.rs$/,
  /^crates\/ark-render\/src\/join\.rs$/,
  /^crates\/ark-render\/src\/modsync\.rs$/,
];

export function isUserVisiblePath(p: string): boolean {
  const norm = p.replace(/\\/g, "/");
  return USER_VISIBLE_PATTERNS.some((re) => re.test(norm));
}

export function hasUsersSeeLine(message: string): boolean {
  return /^Users see:\s*\S.{4,}/im.test(message);
}

/** A pushed commit cannot be amended, so a later commit may carry its line as
 *  `Users see (<sha, 7+ hex>): ...`. Returns the sha prefixes such lines cover. */
export function usersSeeFor(message: string): string[] {
  return [...message.matchAll(/^Users see \(([0-9a-f]{7,40})\):\s*\S.{4,}/gim)].map((m) => m[1].toLowerCase());
}

function git(args: string[]): { ok: boolean; stdout: string; stderr: string } {
  const r = spawnSync("git", args, { cwd: REPO, encoding: "utf8" });
  return { ok: r.status === 0, stdout: (r.stdout || "").trim(), stderr: (r.stderr || "").trim() };
}

function checkCommit(sha: string, coveredLater: string[] = []): string | null {
  const filesRes = git(["diff-tree", "--no-commit-id", "--name-only", "-r", sha]);
  if (!filesRes.ok) return `failed to inspect commit ${sha}: ${filesRes.stderr}`;
  const touched = filesRes.stdout.split("\n").map((s) => s.trim()).filter(Boolean).filter(isUserVisiblePath);
  if (touched.length === 0) return null;
  const msgRes = git(["log", "-1", "--format=%B", sha]);
  if (!msgRes.ok) return `failed to read commit message for ${sha}: ${msgRes.stderr}`;
  if (hasUsersSeeLine(msgRes.stdout)) return null;
  if (coveredLater.some((p) => sha.toLowerCase().startsWith(p))) return null;
  const short = sha.slice(0, 8);
  const subj = msgRes.stdout.split("\n")[0] || "(no subject)";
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
      console.error("REFUSED: staged changes touch user-visible UI or gameplay settings without a \"Users see:\" line:");
      for (const f of touched.slice(0, 10)) console.error(`  - ${f}`);
      console.error("Add to the commit message:  Users see: <what Jon & friends will notice>");
      process.exit(1);
    }
    process.exit(0);
  }

  const rangeIdx = args.indexOf("--range");
  const commitIdx = args.indexOf("--commit");
  let commits: string[] = [];
  if (rangeIdx >= 0 && args[rangeIdx + 1]) {
    const r = git(["rev-list", args[rangeIdx + 1]]);
    if (!r.ok) {
      console.error(r.stderr || `invalid range ${args[rangeIdx + 1]}`);
      process.exit(1);
    }
    commits = r.stdout.split("\n").map((s) => s.trim()).filter(Boolean);
  } else {
    const target = commitIdx >= 0 && args[commitIdx + 1] ? args[commitIdx + 1] : "HEAD";
    const r = git(["rev-parse", target]);
    if (!r.ok) {
      console.error(r.stderr || `invalid commit ${target}`);
      process.exit(1);
    }
    commits = [r.stdout];
  }

  const covered = commits.flatMap((sha) => usersSeeFor(git(["log", "-1", "--format=%B", sha]).stdout));
  const failures: string[] = [];
  for (const sha of commits) {
    const err = checkCommit(sha, covered);
    if (err) failures.push(err);
  }
  if (failures.length > 0) {
    for (const f of failures) console.error(f);
    process.exit(1);
  }
  console.log(`users-see check ok (${commits.length} commit${commits.length === 1 ? "" : "s"})`);
}

if (import.meta.main) main();

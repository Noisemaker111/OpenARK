#!/usr/bin/env bun
// What this checkout's server matches that trunk's did not, and what it lost, from the score the merge queue published for the trunk
// commit this checkout started from. So nobody plays trunk again to know. `server-box.sh` runs it after a full score.
//   bun tools/server-against-trunk.ts <file with score.ts --json>
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
type Published = { commit: string; matched: number; total: number; passed: string[] };
type Mine = { matched: number; total: number; features: { id: string; pass: boolean }[] };

export function against(mine: Mine, trunk: Published): string {
  const was = new Set(trunk.passed);
  const gained = mine.features.filter((f) => f.pass && !was.has(f.id)).map((f) => f.id);
  const lost = mine.features.filter((f) => !f.pass && was.has(f.id)).map((f) => f.id);
  return [
    `against trunk at ${trunk.commit.slice(0, 9)} (${trunk.matched} of ${trunk.total}): ${gained.length} gained, ${lost.length} lost`,
    ...lost.map((f) => `  LOST ${f}`),
    ...gained.map((f) => `  gained ${f}`),
  ].join("\n");
}

const git = (...args: string[]): string | null => {
  const r = Bun.spawnSync(["git", ...args], { cwd: ROOT, stderr: "ignore", windowsHide: true });
  return r.exitCode === 0 ? r.stdout.toString().trim() : null;
};

/** The newest published score of a commit this checkout has in its history. */
function published(): Published | null {
  if (git("fetch", "-q", "--depth", "60", "origin", "+refs/heads/score:refs/remotes/origin/score") === null) return null;
  for (const at of git("log", "--format=%H", "origin/score")?.split("\n") ?? []) {
    const score = JSON.parse(git("show", `${at}:score.json`) ?? "null") as Published | null;
    if (score && git("merge-base", "--is-ancestor", score.commit, "HEAD") !== null) return score;
  }
  return null;
}

if (import.meta.main) {
  const trunk = published();
  console.error(trunk ? against(JSON.parse(readFileSync(process.argv[2]!, "utf8")) as Mine, trunk) : "no published score of a trunk commit this checkout has: git fetch, or merge trunk");
}

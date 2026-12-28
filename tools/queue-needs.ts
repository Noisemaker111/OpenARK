#!/usr/bin/env bun
// What the queue on GitHub has to set up before it judges: its machine comes with no game files, and fetching them takes
// minutes, so only what something here would read pays for them.
//
//   bun tools/queue-needs.ts list          writes `blood`, `heavy`, `rust` and `packs` to $GITHUB_OUTPUT
//   bun tools/queue-needs.ts build <dir>   compiles every live crate's tests in <dir> (rust-warm.sh, for warm.yml)
import { appendFileSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { isRustLint, linuxBuildSuites, staticSuites } from "./check.ts";
import { cargoTestArgs, cargoWorkspaces, onlyReached } from "./gate/plan.ts";
import { refOf } from "./pack-store.ts";

const ROOT = resolve(import.meta.dir, "..");

function run(...cmd: string[]): string {
  const r = Bun.spawnSync(cmd, { cwd: ROOT, stderr: "inherit" });
  if (r.exitCode !== 0) throw new Error(`${cmd.slice(0, 3).join(" ")} failed`);
  return r.stdout.toString();
}

const globs = (patterns: string[] = []) => (file: string) => patterns.some((p) => new Bun.Glob(p.replace(/^\//, "")).match(file));

/** The commit everything was last judged at: the newest score that names what matched. One without was of the client alone, and
 *  what the server took before it still waits. */
export function lastJudged(scores: string[], read: (at: string) => { commit: string; passed?: string[] }): string {
  for (const at of scores) {
    const { commit, passed } = read(at);
    if (passed?.length) return commit;
  }
  throw new Error("no score kept on the `score` branch names what matched");
}

function list(): void {
  const door = JSON.parse(readFileSync(join(ROOT, "door.json"), "utf8"));
  const [rustCheck, ...others] = door.queue.check as { when: string[] }[];
  // A change of a scorer is judged by playing it, so what a score locks needs the same machine as what it reads.
  const of = (steps: { when?: string[]; locked?: string[] }[]) => globs(steps.flatMap((s) => [...(s.when ?? []), ...(s.locked ?? [])]));
  const client = (p: { score: string }) => p.score.startsWith("bun truth-pack/score.ts");
  const reads = of([...others, ...door.truthPack.filter((p: { score: string }) => !client(p))]);
  // The client's score fetches the few files it reads by itself.
  const scoresClient = of(door.truthPack.filter(client));
  const locked = globs(door.truthPack.flatMap((p: { locked: string[] }) => p.locked));
  const packs = new Set([refOf(JSON.parse(readFileSync(join(ROOT, "truth", "pack.json"), "utf8")))]);
  // What merged since main was last judged, and what is judged before it merges: a change of a scorer or its recordings.
  run("git", "fetch", "-q", "origin", "refs/heads/score");
  const commit = lastJudged(run("git", "log", "--format=%H", "-200", "FETCH_HEAD").split("\n").filter(Boolean), (at) => JSON.parse(run("git", "show", `${at}:score.json`)));
  const files = run("git", "diff", "--name-only", commit, "HEAD").split("\n").filter(Boolean);
  const open = JSON.parse(run("gh", "pr", "list", "--state", "open", "--limit", "100", "--json", "number,isDraft,isCrossRepository,files")) as { number: number; isDraft: boolean; isCrossRepository: boolean; files: { path: string }[] }[];
  for (const pr of open) {
    // The list holds a pull request's first hundred files.
    const own = pr.files.length < 100 ? pr.files.map((f) => f.path) : run("gh", "api", `repos/{owner}/{repo}/pulls/${pr.number}/files`, "--paginate", "--jq", ".[].filename").split("\n").filter(Boolean);
    if (pr.isDraft || pr.isCrossRepository || !own.some((f) => locked(f) || f === "door.json")) continue;
    files.push(...own);
    if (!own.includes("truth/pack.json")) continue;
    run("git", "fetch", "-q", "origin", `refs/pull/${pr.number}/head`);
    packs.add(refOf(JSON.parse(run("git", "show", "FETCH_HEAD:truth/pack.json"))));
  }
  const heavy = files.some(reads);
  const blood = heavy || files.some(scoresClient);
  const rust = files.some(globs(rustCheck!.when)); // Rust tests read no game file
  console.log(`main since ${commit.slice(0, 9)}: ${files.length} files to judge, game files ${heavy ? "needed" : "not needed"}`);
  appendFileSync(process.env.GITHUB_OUTPUT!, `blood=${blood}\nheavy=${heavy}\nrust=${rust}\npacks=${JSON.stringify(heavy ? [...packs] : [])}\n`);
}

/** Every live crate's tests, and the lints the check runs, as warm.yml keeps them. */
function build(dir: string): void {
  const cargo = (...args: string[]) => {
    if (Bun.spawnSync(["cargo", ...args], { cwd: dir, stdout: "inherit", stderr: "inherit" }).exitCode !== 0) throw new Error(`cargo ${args.join(" ")} failed`);
  };
  // A changed lock file reaches every crate.
  const workspaces = onlyReached(dir, cargoWorkspaces(dir, "linux"), ["Cargo.lock"]);
  for (const ws of workspaces.filter((w) => !w.skip)) cargo(...cargoTestArgs(ws), "--no-run");
  for (const lint of [...staticSuites(dir).filter(isRustLint), ...linuxBuildSuites(dir, workspaces)]) cargo(...lint.cmd.slice(1));
}

if (import.meta.main) {
  const [verb, arg] = process.argv.slice(2);
  if (verb === "list") list();
  else if (verb === "build" && arg) build(arg);
  else throw new Error("usage: bun tools/queue-needs.ts list | build <dir>");
}

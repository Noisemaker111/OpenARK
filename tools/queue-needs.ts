#!/usr/bin/env bun
// What the queue on GitHub has to set up before it judges, on a machine that comes with nothing.
//
//   bun tools/queue-needs.ts packs         writes the refs of the recordings to score the server with to $GITHUB_OUTPUT, and
//                                          the open changes to what scores it to $RUNNER_TEMP/scorers
//   bun tools/queue-needs.ts scorers       builds the scorer of each of those as main would have it, before the clock of its judgement runs
//   bun tools/queue-needs.ts build <dir>   compiles every live crate's tests in <dir> (rust-warm.sh, for warm.yml)
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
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

/** Whether a change may build another scorer: it is what `SCORER` in truth/score.ts lists, or near it. One too many costs a second. */
export const mayChangeScorer = (files: string[]): boolean => files.length >= 100 || files.some((f) => /^(truth\/|games\/evolved\/|helpers\/ark-contracts\/)/.test(f));

const scorersFile = (): string => join(process.env.RUNNER_TEMP!, "scorers");

/** Main's recordings, and those of an open change that brings new ones: it is judged before it merges. */
function packs(): void {
  const refs = new Set([refOf(JSON.parse(readFileSync(join(ROOT, "truth", "pack.json"), "utf8")))]);
  const open = JSON.parse(run("gh", "pr", "list", "--state", "open", "--limit", "100", "--json", "number,isDraft,isCrossRepository,files")) as { number: number; isDraft: boolean; isCrossRepository: boolean; files: { path: string }[] }[];
  const scorers = open.filter((pr) => !pr.isDraft && !pr.isCrossRepository && mayChangeScorer(pr.files.map((f) => f.path)));
  writeFileSync(scorersFile(), scorers.map((pr) => `${pr.number}\n`).join(""));
  for (const pr of open) {
    // The list holds a pull request's first hundred files.
    if (pr.isDraft || pr.isCrossRepository || (pr.files.length < 100 && !pr.files.some((f) => f.path === "truth/pack.json"))) continue;
    run("git", "fetch", "-q", "origin", `refs/pull/${pr.number}/head`);
    refs.add(refOf(JSON.parse(run("git", "show", "FETCH_HEAD:truth/pack.json"))));
  }
  appendFileSync(process.env.GITHUB_OUTPUT!, `packs=${JSON.stringify([...refs])}\n`);
}

/** A judgement has five minutes, and compiling another scorer takes most of them. One that does not build is for its judgement to say. */
function scorers(): void {
  for (const pr of readFileSync(scorersFile(), "utf8").split("\n").filter(Boolean)) {
    const dir = join(process.env.RUNNER_TEMP!, `scorer-${pr}`);
    try {
      run("git", "fetch", "-q", "origin", `refs/pull/${pr}/head`);
      const tree = run("git", "merge-tree", "--write-tree", "HEAD", "FETCH_HEAD").trim();
      const merged = run("git", "-c", "user.name=queue", "-c", "user.email=queue@localhost", "commit-tree", tree, "-p", "HEAD", "-m", `#${pr} in main`).trim();
      run("git", "worktree", "add", "-q", "--detach", dir, merged);
      const made = Bun.spawnSync(["bun", "-e", 'import { scorer } from "./truth/score.ts"; console.log(scorer())'], { cwd: dir, stdout: "inherit", stderr: "inherit" });
      console.log(`#${pr}: its scorer ${made.exitCode === 0 ? "is built" : "does not build"}`);
    } catch (e) {
      console.log(`#${pr}: ${(e as Error).message}`);
    }
  }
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
  if (verb === "packs") packs();
  else if (verb === "scorers") scorers();
  else if (verb === "build" && arg) build(arg);
  else throw new Error("usage: bun tools/queue-needs.ts packs | scorers | build <dir>");
}

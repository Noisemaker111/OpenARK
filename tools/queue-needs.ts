#!/usr/bin/env bun
// What the queue on GitHub has to set up before it judges, on a machine that comes with nothing.
//
//   bun tools/queue-needs.ts packs         writes the refs of the recordings to score the server with to $GITHUB_OUTPUT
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

/** Main's recordings, and those of an open change that brings new ones: it is judged before it merges. */
function packs(): void {
  const refs = new Set([refOf(JSON.parse(readFileSync(join(ROOT, "truth", "pack.json"), "utf8")))]);
  const open = JSON.parse(run("gh", "pr", "list", "--state", "open", "--limit", "100", "--json", "number,isDraft,isCrossRepository,files")) as { number: number; isDraft: boolean; isCrossRepository: boolean; files: { path: string }[] }[];
  for (const pr of open) {
    // The list holds a pull request's first hundred files.
    if (pr.isDraft || pr.isCrossRepository || (pr.files.length < 100 && !pr.files.some((f) => f.path === "truth/pack.json"))) continue;
    run("git", "fetch", "-q", "origin", `refs/pull/${pr.number}/head`);
    refs.add(refOf(JSON.parse(run("git", "show", "FETCH_HEAD:truth/pack.json"))));
  }
  appendFileSync(process.env.GITHUB_OUTPUT!, `packs=${JSON.stringify([...refs])}\n`);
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
  else if (verb === "build" && arg) build(arg);
  else throw new Error("usage: bun tools/queue-needs.ts packs | build <dir>");
}

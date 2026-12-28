#!/usr/bin/env bun
// What the queue on GitHub has to set up before it judges: its machine comes with no game files, and fetching them takes
// minutes, so only a waiting change that something here would read pays for them.
//
//   bun tools/queue-needs.ts list <tools dir>   writes `any`, `heavy`, `rust` and `packs` to $GITHUB_OUTPUT
//   bun tools/queue-needs.ts build <dir>        compiles every live crate's tests in <dir> (rust-warm.sh, for warm.yml)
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

async function list(tools: string): Promise<void> {
  const { waiting } = (await import(resolve(tools, "merge-queue.mjs"))) as { waiting: (prs: unknown[], trunk: string, running?: boolean) => { number: number }[] };
  const open = JSON.parse(run("gh", "pr", "list", "--state", "open", "--limit", "100", "--json", "number,isDraft,isCrossRepository,baseRefName,headRefOid,statusCheckRollup")) as unknown[];
  const prs = [...waiting(open, "main"), ...waiting(open, "main", true)];
  const door = JSON.parse(readFileSync(join(ROOT, "door.json"), "utf8"));
  const [rustCheck, ...others] = door.queue.check as { when: string[] }[];
  // A change of a scorer is judged by playing it, so what a score locks needs the same machine as what it reads.
  const reads = globs([...others, ...door.truthPack].flatMap((s: { when?: string[]; locked?: string[] }) => [...(s.when ?? []), ...(s.locked ?? [])]));
  const direct = door.queue.direct as string[];
  let heavy = false;
  let rust = false;
  const packs = new Set([refOf(JSON.parse(readFileSync(join(ROOT, "truth", "pack.json"), "utf8")))]);
  for (const { number } of prs) {
    const files = run("gh", "api", `repos/{owner}/{repo}/pulls/${number}/files`, "--paginate", "--jq", ".[].filename").split("\n").filter(Boolean);
    // One scored elsewhere is turned away before anything runs.
    if (files.some((f) => direct.some((d) => f.startsWith(d)))) continue;
    // Rust tests read no game file.
    rust ||= files.some(globs(rustCheck!.when));
    if (!files.some(reads)) continue;
    heavy = true;
    if (files.includes("truth/pack.json")) {
      run("git", "fetch", "-q", "origin", `refs/pull/${number}/head`);
      packs.add(refOf(JSON.parse(run("git", "show", "FETCH_HEAD:truth/pack.json"))));
    }
    console.log(`#${number} needs the game's files`);
  }
  console.log(`${prs.length} waiting, game files ${heavy ? "needed" : "not needed"}`);
  appendFileSync(process.env.GITHUB_OUTPUT!, `any=${prs.length > 0}\nheavy=${heavy}\nrust=${rust}\npacks=${JSON.stringify([...packs])}\n`);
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
  if (verb === "list" && arg) await list(arg);
  else if (verb === "build" && arg) build(arg);
  else throw new Error("usage: bun tools/queue-needs.ts list <tools dir> | build <dir>");
}

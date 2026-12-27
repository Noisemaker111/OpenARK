#!/usr/bin/env bun
// What the queue on GitHub has to set up before it judges: its machine comes with no game files, and fetching them takes
// minutes, so only a waiting change that something here would read pays for them.
//
//   bun tools/queue-needs.ts list <tools dir>   writes `any`, `heavy`, `rust` and `packs` to $GITHUB_OUTPUT
//   bun tools/queue-needs.ts build <dir>        compiles trunk's Rust tests that the waiting changes reach, in <dir>, so
//                                               the judged check (5 minutes) compiles only the change itself
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { cargoTestArgs, cargoWorkspaces, onlyReached } from "./gate/plan.ts";
import { refOf } from "./pack-store.ts";

const ROOT = resolve(import.meta.dir, "..");
const CHANGED = join(process.env.RUNNER_TEMP ?? ROOT, "waiting-files");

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
  const reads = globs([rustCheck!, ...others, ...door.truthPack].flatMap((s: { when?: string[] }) => s.when ?? []));
  const direct = door.queue.direct as string[];
  let heavy = false;
  let rust = false;
  const packs = new Set([refOf(JSON.parse(readFileSync(join(ROOT, "truth", "pack.json"), "utf8")))]);
  const changed: string[] = [];
  for (const { number } of prs) {
    const files = run("gh", "api", `repos/{owner}/{repo}/pulls/${number}/files`, "--paginate", "--jq", ".[].filename").split("\n").filter(Boolean);
    // One scored elsewhere is turned away before anything runs.
    if (files.some((f) => direct.some((d) => f.startsWith(d))) || !files.some(reads)) continue;
    heavy = true;
    if (files.some(globs(rustCheck!.when))) {
      rust = true;
      changed.push(...files);
    }
    if (files.includes("truth/pack.json")) {
      run("git", "fetch", "-q", "origin", `refs/pull/${number}/head`);
      packs.add(refOf(JSON.parse(run("git", "show", "FETCH_HEAD:truth/pack.json"))));
    }
    console.log(`#${number} needs the game's files`);
  }
  writeFileSync(CHANGED, changed.join("\n"));
  console.log(`${prs.length} waiting, game files ${heavy ? "needed" : "not needed"}`);
  appendFileSync(process.env.GITHUB_OUTPUT!, `any=${prs.length > 0}\nheavy=${heavy}\nrust=${rust}\npacks=${JSON.stringify([...packs])}\n`);
}

function build(dir: string): void {
  const changed = readFileSync(CHANGED, "utf8").split("\n").filter(Boolean);
  for (const ws of onlyReached(dir, cargoWorkspaces(dir, "linux"), changed).filter((w) => !w.skip)) {
    const r = Bun.spawnSync(["cargo", ...cargoTestArgs(ws), "--no-run"], { cwd: dir, stdout: "inherit", stderr: "inherit" });
    // What does not compile is for the check to say.
    if (r.exitCode !== 0) console.log(`${ws.dir} did not compile`);
  }
}

if (import.meta.main) {
  const [verb, arg] = process.argv.slice(2);
  if (verb === "list" && arg) await list(arg);
  else if (verb === "build" && arg) build(arg);
  else throw new Error("usage: bun tools/queue-needs.ts list <tools dir> | build <dir>");
}

// `openark parity`: A/B a performance change against stock on testmaps booted from one save copy.
//   openark parity list                      cases and what the gate needs
//   openark parity run <case> [<case>...] [--map TheIsland] [--empty 60] [--route 240] [--seed 1] [--keep] [--background]
//   openark parity status [<id>]             runs on the box (state, step, last lines) and the lease; collects
//                                            this checkout's finished runs
//   openark parity wait <id>                 follows a run to its end, collects it, ends with one PARITY line
//   openark parity collect <id>              copies a finished run's records into tools/parity/records/
//   openark parity down <id>                 stops a run; its testmaps are torn down
//   openark parity lease [--wait]            who measures on the box; --wait blocks until it is free
//   openark parity diff <a.jsonl> <b.jsonl>  compare two probe files
//   openark parity gate [--release]          the check.ts / app-release gate
// A run: this PC resolves the cases, hashes the code they cover and builds this checkout's arkfix +
// livemods on the box (the live build); then the run itself (box.ts, bundled) starts on the host under
// systemd-run inside the measurement lease (one measuring run at a time), so it survives this process,
// the agent shell and a dropped session. On the box, per wave: a host preflight (load, paging, other
// parity testmaps; waits up to 20 min), one stock testmap plus one per case from the same save (hashes
// must match), a check that every side booted this build with its mask (the game's env and arkfix's
// own log line), each side settled (`SETTLE_RULES`; boot cost recorded apart), every side started at
// one world time on one route, CPU and RAM at each phase edge, both parity.jsonl diffed, the testmaps
// torn down. `run` follows the run to its end and files the records (tools/parity/records/, one file
// per record); with --background it returns at once (then `status` / `wait <id>`). Ctrl-C only stops
// following; `parity down <id>` stops the run.
import { spawn } from "node:child_process";
import { appendFileSync, existsSync, mkdirSync, openSync, readdirSync, readFileSync, watch, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { buildServerLibs } from "../../ark-render/tools/vps/live.ts";
import { arkfixBits, cases, findCase, hex, ROOT, type Side } from "./cases.ts";
import { compare, verdictTable } from "./diff.ts";
import { gateText, parityGate } from "./gate.ts";
import { codeHash, HASH_V } from "./ledger.ts";
import { parseProbe } from "./probe.ts";
import { boxStatus, type CollectResult, collect, collected, down, follow, launch, lease, OUT, owner } from "./remote.ts";
import { bootReclaims, bootReclaimWaitS, caseArgs, type PlanSide, type RunPlan, unitOf } from "./steps.ts";

// The steps moved to steps.ts (shared with the box driver); tests and tools import them from here too.
export * from "./steps.ts";

function flag(args: string[], name: string, dflt: string): string {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? args[i + 1]! : dflt;
}

const DONE_STATES = new Set(["done", "failed", "stopped"]);

/** The cases resolved on this PC (masks, code hashes, boot reclaim); the build is filled in later. */
function planRun(ids: string[], args: string[]): RunPlan {
  const list = ids.map(findCase);
  const bits = arkfixBits();
  const side = (s: Side): PlanSide => ({ mask: hex(s.mask), idle: s.idle, ...(s.tick ? { tick: s.tick } : {}), ...(s.freezeWild ? { freeze_wild: true as const } : {}), reclaims: bootReclaims(s.mask, bits) });
  const commit = Bun.spawnSync(["git", "rev-parse", "--short", "HEAD"], { cwd: ROOT }).stdout.toString().trim();
  const plan: RunPlan = {
    id: Date.now().toString(36).slice(-6),
    at: new Date().toISOString(),
    commit,
    owner: owner(),
    map: flag(args, "--map", "TheIsland"),
    empty: Number(flag(args, "--empty", "60")),
    route: Number(flag(args, "--route", "240")),
    seed: Number(flag(args, "--seed", "1")),
    keep: args.includes("--keep"),
    build: { arkfix: "", livemods: "", hashes: { arkfix: "", livemods: "" } },
    waitS: bootReclaimWaitS(),
    hash_v: HASH_V,
    cases: list.map((c) => ({ id: c.id, says: c.says, expect: c.expect, ...(c.bits ? { bits: c.bits } : {}), code_hash: codeHash(c.covers), a: side(c.a), b: side(c.b) })),
  };
  const tick = (s: PlanSide) => (s.tick ? ` tick ${s.tick}` : "");
  for (const c of plan.cases) console.log(`parity ${c.id}: ${c.says}\n  A mask ${c.a.mask} idle ${c.a.idle}${tick(c.a)} | B mask ${c.b.mask} idle ${c.b.idle}${tick(c.b)} | code ${c.code_hash}`);
  return plan;
}

/** Builds this checkout's arkfix + livemods on the box and starts the plan there. */
async function buildAndLaunch(plan: RunPlan, say: (s: string) => void) {
  say("building arkfix + livemods (release) on the box");
  const build = await buildServerLibs();
  plan.build = { arkfix: build.arkfix, livemods: build.livemods, hashes: { arkfix: build.hashes.arkfix!, livemods: build.hashes.livemods! } };
  say(`built ${build.compiled}: arkfix ${plan.build.hashes.arkfix.slice(0, 12)} livemods ${plan.build.hashes.livemods.slice(0, 12)}`);
  await launch(plan);
  say(`${LAUNCHED} ${unitOf(plan.id)}`);
}

/** `--background`: the build and launch run in a detached launcher (target/parity/launch/<id>.log), so
 *  `run` returns at once; once launched the run lives on the box. `status` and `wait` read the log. */
const LAUNCHES = resolve(OUT, "launch");
const LAUNCHED = "LAUNCHED";
const LAUNCH_FAILED = "LAUNCH FAILED";
const launchLog = (id: string) => resolve(LAUNCHES, `${id}.log`);

function launchDetached(plan: RunPlan) {
  mkdirSync(LAUNCHES, { recursive: true });
  writeFileSync(resolve(LAUNCHES, `${plan.id}.json`), JSON.stringify(plan, null, 2));
  const out = openSync(launchLog(plan.id), "a");
  const c = spawn(process.execPath, [import.meta.path, "_launch", plan.id], { cwd: ROOT, detached: true, stdio: ["ignore", out, out], windowsHide: true });
  c.unref();
  writeFileSync(resolve(LAUNCHES, `${plan.id}.pid`), String(c.pid));
}

/** A background launch not yet on the box: its state and last line; null once launched. */
export function launchState(log: string, alive: boolean): { state: "building" | "failed"; line: string } | null {
  const lines = log.trim().split("\n").filter(Boolean);
  if (lines.some((l) => l.includes(`] ${LAUNCHED} `))) return null;
  const failed = lines.find((l) => l.includes(`] ${LAUNCH_FAILED}`));
  if (failed) return { state: "failed", line: failed };
  if (alive) return { state: "building", line: lines.at(-1) ?? "starting" };
  return { state: "failed", line: `${LAUNCH_FAILED}: the launcher exited without launching (${lines.at(-1) ?? "no output"})` };
}

function pidAlive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

function localLaunch(id: string) {
  if (!existsSync(launchLog(id))) return null;
  const pid = Number(readFileSync(resolve(LAUNCHES, `${id}.pid`), "utf8"));
  return launchState(readFileSync(launchLog(id), "utf8"), pidAlive(pid));
}

/** Waits on the launcher's log (each write is an event) until a background launch is on the box
 *  (true) or failed; a launcher that dies without a last line is caught by its pid. */
async function launched(id: string): Promise<boolean> {
  let shown = 0;
  const step = () => {
    const lines = existsSync(launchLog(id)) ? readFileSync(launchLog(id), "utf8").split("\n").filter(Boolean) : [];
    for (const l of lines.slice(shown)) console.log(`  ${l}`);
    shown = lines.length;
    return localLaunch(id);
  };
  let s = step();
  if (s?.state === "building") {
    await new Promise<void>((done) => {
      const check = () => {
        s = step();
        if (s?.state === "building") return;
        w.close();
        clearInterval(t);
        done();
      };
      const w = watch(LAUNCHES, check);
      const t = setInterval(check, 15_000);
    });
  }
  if (s?.state === "failed") console.log(`PARITY ${id} FAILED: ${s.line}`);
  return !s;
}

/** Prints what a finished run left and returns its exit code (0: done with no unexpected verdict). */
function report(id: string, c: CollectResult): number {
  if (!c.result) {
    console.log(`PARITY ${id} ${c.status?.state ?? "UNKNOWN"}: not finished (openark parity status ${id})`);
    return 1;
  }
  for (const f of c.records) console.log(`  recorded ${f}`);
  if (c.files.length) console.log(`  probe rows ${c.files.join(", ")}`);
  console.log(c.result.line);
  return c.result.state === "done" && !c.result.unexpected.length ? 0 : 1;
}

async function followToEnd(id: string): Promise<number> {
  process.on("SIGINT", () => {
    console.log(`\nstopped following; run ${id} goes on on the box: openark parity wait ${id} | status ${id} | down ${id}`);
    process.exit(130);
  });
  if (!(await launched(id))) return 1;
  return report(id, await follow(id));
}

const age = (iso?: string) => (iso ? `${Math.round((Date.now() - Date.parse(iso)) / 60000)} min` : "?");

async function status(id?: string) {
  // Background launches still building on this PC's side, before the box knows them.
  const local = existsSync(LAUNCHES) ? readdirSync(LAUNCHES).filter((f) => f.endsWith(".log")).map((f) => f.slice(0, -4)) : [];
  for (const l of local.filter((x) => !id || x === id)) {
    const s = localLaunch(l);
    if (s) console.log(`${l}  ${s.state.padEnd(12)} launcher on this PC: ${s.line}`);
  }
  const s = await boxStatus(id);
  console.log(s.lease ? `lease: run ${s.lease.id} measures (since ${age(s.lease.since)} ago, ${s.lease.owner.host}:${s.lease.owner.root})` : "lease: free");
  if (!s.runs.length) console.log(id ? `no run ${id} on the box` : "no parity runs on the box");
  const me = owner();
  for (const r of s.runs) {
    const st = r.status;
    console.log(`${r.id}  ${(st?.state ?? "?").padEnd(12)} unit ${r.active.padEnd(8)} ${st?.cases.join(" ") ?? ""} (started ${age(st?.started)} ago, updated ${age(st?.updated)} ago)`);
    if (st?.step) console.log(`    ${st.step}`);
    if (st && !DONE_STATES.has(st.state) && r.active !== "active" && r.active !== "activating" && r.active !== "deactivating") {
      console.log(`    its unit is ${r.active} but it never wrote an end: the driver died; openark parity down ${r.id} removes what is left`);
    }
    for (const l of r.log.slice(-2)) console.log(`    | ${l}`);
    // Finished runs this checkout started: file their records here.
    if (st && DONE_STATES.has(st.state) && st.owner.host === me.host && st.owner.root === me.root && !collected(r.id)) {
      const c = await collect(r.id);
      console.log(`    collected: ${c.records.length} record(s) into tools/parity/records/; ${c.result?.line ?? ""}`);
    }
  }
}

async function main(argv: string[]) {
  const [sub, ...rest] = argv;
  if (sub === "list" || !sub) {
    for (const c of cases()) console.log(`${c.id.padEnd(34)} expect ${c.expect.padEnd(7)} ${c.says}`);
    return;
  }
  if (sub === "run") {
    const ids = caseArgs(rest);
    if (!ids.length) throw new Error("openark parity run <case> [<case>...]: name at least one case (openark parity list)");
    const plan = planRun(ids, rest);
    if (rest.includes("--background")) {
      launchDetached(plan);
      console.log(`PARITY ${plan.id} STARTED: builds on the box, then runs there (unit ${unitOf(plan.id)}): ${ids.join(" ")}`);
      console.log(`  progress: openark parity status ${plan.id}\n  its end (one PARITY line; files the records): openark parity wait ${plan.id}\n  stop it: openark parity down ${plan.id}`);
      return;
    }
    await buildAndLaunch(plan, (s) => console.log(`  ${s}`));
    console.log(`PARITY ${plan.id} STARTED on the box (unit ${unitOf(plan.id)}): ${ids.join(" ")}`);
    process.exit(await followToEnd(plan.id));
  }
  if (sub === "_launch") {
    // The detached launcher of `run --background` (launchDetached).
    const id = rest[0]!;
    const plan = JSON.parse(readFileSync(resolve(LAUNCHES, `${id}.json`), "utf8")) as RunPlan;
    const say = (s: string) => appendFileSync(launchLog(id), `[${new Date().toISOString().slice(11, 19)}] ${s}\n`);
    try {
      await buildAndLaunch(plan, say);
    } catch (e) {
      say(`${LAUNCH_FAILED}: ${(e instanceof Error ? e.message : String(e)).split("\n").join(" | ")}`);
      process.exit(1);
    }
    return;
  }
  if (sub === "status") return status(rest[0]);
  if (sub === "wait" || sub === "collect") {
    const id = rest[0];
    if (!id) throw new Error(`openark parity ${sub} <id> (openark parity status lists runs)`);
    process.exit(sub === "wait" ? await followToEnd(id) : report(id, await collect(id)));
  }
  if (sub === "down") {
    if (!rest[0]) throw new Error("openark parity down <id> (openark parity status lists runs)");
    console.log((await down(rest[0])).trim());
    return;
  }
  if (sub === "lease") {
    console.log(await lease(rest.includes("--wait")));
    return;
  }
  if (sub === "diff") {
    const v = compare(parseProbe(readFileSync(rest[0]!, "utf8")), parseProbe(readFileSync(rest[1]!, "utf8")));
    console.log(verdictTable(v));
    process.exit(v.pass ? 0 : 1);
  }
  if (sub === "gate") {
    const g = parityGate(rest.includes("--release"));
    console.log(gateText(g));
    process.exit(g.errors.length ? 1 : 0);
  }
  throw new Error(
    "usage: openark parity list | run <case> [<case>...] [--map M] [--empty S] [--route S] [--seed N] [--keep] [--background] | status [<id>] | wait <id> | collect <id> | down <id> | lease [--wait] | diff <a> <b> | gate [--release]",
  );
}

if (import.meta.main) {
  main(process.argv.slice(2)).catch((e) => {
    console.error(e instanceof Error ? e.message : e);
    process.exit(1);
  });
}

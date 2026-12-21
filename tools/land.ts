#!/usr/bin/env bun
// Land local main commits on GitHub main as plain commits, behind one gate.
//
//   bun tools/openark.ts land                 land local main (and everything queued) now
//   bun tools/openark.ts land --queue <sha> [<sha>...]   queue worker `openark ready` SHAs and return at once
//
// The one gate runs every proof the change needs at the same time, then pushes main (fast-forward):
//   check     tools/check.ts through compute (gate/compute.ts: Linux part on a Linux box, PC part in a PC slot;
//             skipped when the same tree already passed)
//   linux     the Linux-only crates (test-os linux) the commits touch, tested + fast-built on the box (gate/linux.ts):
//             inside check.ts on Windows, a land proof of its own elsewhere
//   real use  a change that runs in the game is hot reloaded into Jon's running game first (`openark dev`, which
//             records the live swap); land checks that record for this exact code and never boots a second ARK
//             for it. Only what hot reload cannot carry (loader, installer, the rig itself: tools/gate/real-use.ts
//             COLD_ONLY) runs `accept run` on the rig slots.
//   parity    never run here (it took a median 592 s of every land, Dec 14): the record for the code being landed
//             must already exist (tools/parity/records/; a worker's `openark ready` runs it when its change needs
//             one), else land stops in its first second and names the command
// app-release then only reads the receipts these wrote (tools/accept/gate.ts), so a release adds no gate time.
// Jon, Dec 14: "one gate", no PRs ("they are bloated ... these should be commits"). The GitHub ruleset
// keeps main fast-forward only; CI still runs tools/check.ts on every push.
// Each stage writes a start and an end line to target/land-runs.jsonl and the land one result line, so a land's
// state is read, never guessed (tools/land-lock.ts runState); each proof's full output goes to target/land/<name>.log.
// target/land.lock makes a second land in the same checkout refuse at once. Before its push, land fetches; if origin/main
// moved during the gate it rebases the stack and gates again only when the new commits touch the stack's files. The
// push carries OPENARK_LAND_PUSH and `.githooks/pre-push` refuses any other push to main ("use openark land").
// Queue (Stage 104, tools/land-queue.ts): `--queue` appends to target/land-queue.jsonl and starts a land in the
// background unless one runs. A land takes everything queued, stacks it on main in order (a SHA that conflicts
// is dropped and named in its result line), gates the whole stack once, and when it ends starts the next land
// if more was queued meanwhile. A failed gate puts main back as it was before the batch. Landing never touches
// players: what landed waits for `openark train`, which the Lead runs on Jon's word (tools/train.ts); a commit
// with a `Hotfix: <why>` trailer is named here and listed first in `openark train status`.
import { appendFileSync, createWriteStream, existsSync, mkdirSync, readFileSync, watch } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { acceptGate } from "./accept/gate.ts";
import { passFor, contentTree } from "./gate/pass.ts";
import { gateOs, linuxCrates, linuxCratesTouched } from "./gate/plan.ts";
import { type LandEvent, pidAlive, readLock, releaseLock, takeLock } from "./land-lock.ts";
import { enqueue, gitIn, hotfixWhy, verdictFor, type Verdict, oldCommits, LAND_PUSH_MARKER, primaryCheckoutRoot, queued, rebaseOnMoved, spawnDetached, stackOnto, takeQueue, type StackResult } from "./land-queue.ts";
import { parityGate } from "./parity/gate.ts";
import { readLoopRuns, runLine } from "./gate/budget.ts";
import { clientFilesOf, hold, splitForLive, waiterRunning } from "./gate/live-wait.ts";
import { clientKey, findProof, hotReloadAsk, proofFile, realUseRoute, type RealUseRoute } from "./gate/real-use.ts";

const root = primaryCheckoutRoot(resolve(import.meta.dir, ".."));
const args = process.argv.slice(2);
if (args.includes("-h") || args.includes("--help")) {
  console.log("usage: openark land                 (runs the one gate on local main + everything queued, then pushes it to origin/main)\n" +
    "       openark land --queue <sha> [<sha>...]  (queue worker ready SHAs; returns at once, a land takes every queued SHA in one run)");
  process.exit(0);
}
const bun = process.execPath;
/** Parity records are files under tools/parity/records/ (one per run, so they never conflict). */
const PARITY_RECORDS = "tools/parity/records/";
// OPENARK_LAND_STATE_DIR redirects only the land state files (lock, queue, ledger, logs) —
// tests point it at a private scratch dir so a linked worktree never creates, reads or deletes
// the primary checkout's live land lock/queue. Git operations still run in the primary checkout.
const stateDir = process.env.OPENARK_LAND_STATE_DIR ? resolve(process.env.OPENARK_LAND_STATE_DIR) : join(root, "target");
const queueFile = join(stateDir, "land-queue.jsonl");
const lockFile = join(stateDir, "land.lock");
const stamp = () => new Date().toISOString().replace(/[:.]/g, "-");
/** Starts a land in the background; its output goes to target/land/bg-<time>.log. */
function startBackgroundLand(): string {
  // Tests queue through the real land.ts; with this set they can never start a real land (Dec 21: a
  // land-lock test's queue started one, which fast-forwarded the primary checkout's local main).
  if (process.env.OPENARK_LAND_NO_START) return "would start a land in the background (OPENARK_LAND_NO_START is set: none started)";
  const log = join(stateDir, "land", `bg-${stamp()}.log`);
  process.env.OPENARK_LAND_STATE_DIR = stateDir; // the background successor inherits this state dir
  const pid = spawnDetached([bun, join(root, "tools", "land.ts")], root, log);
  return `started a land in the background (pid ${pid}, log ${log})`;
}

/** Starts the live-game waiter (gate/live-wait.ts) unless one runs; it blocks on presence, never polls a land. */
function startLiveWaiter(): string {
  if (waiterRunning(stateDir)) return "the waiter is already watching for it (bun tools/gate/live-wait.ts status)";
  if (process.env.OPENARK_LAND_NO_START) return "would start the live-game waiter (OPENARK_LAND_NO_START is set: none started)";
  const log = join(stateDir, "land", `live-wait-${stamp()}.log`);
  const pid = spawnDetached([bun, join(root, "tools", "gate", "live-wait.ts")], root, log);
  return `started the waiter (pid ${pid}, log ${log}); status: bun tools/gate/live-wait.ts status`;
}

if (args.includes("--queue")) {
  // Every SHA after --queue (or after each repeated --queue) is queued; `--queue A B` used to
  // silently drop B (Stage 112, Dec 14). All are validated before any is enqueued.
  const shas: string[] = [];
  let badArg: string | null = null;
  let afterQueue = false;
  const wait = args.includes("--wait");
  for (const a of args) {
    if (a === "--wait") continue;
    if (a === "--queue") { afterQueue = true; continue; }
    if (!afterQueue || a.startsWith("-")) { badArg = a; break; }
    shas.push(a);
  }
  if (badArg !== null || !shas.length) {
    console.error(badArg !== null ? `openark land --queue: unexpected argument "${badArg}"\nusage: openark land --queue <sha> [<sha>...] [--wait]` : "usage: openark land --queue <sha> [<sha>...] [--wait]");
    process.exit(2);
  }
  const resolved: { full: string; subject: string }[] = [];
  for (const sha of shas) {
    const p = Bun.spawnSync(["git", "rev-parse", "--verify", "--quiet", `${sha}^{commit}`], { cwd: root, stdout: "pipe" });
    const full = p.stdout.toString().trim();
    if (p.exitCode !== 0 || !full) {
      console.error(`openark land --queue: ${sha} is not a commit in this repository`);
      process.exit(1);
    }
    const subject = Bun.spawnSync(["git", "log", "-1", "--format=%s", full], { cwd: root, stdout: "pipe" }).stdout.toString().trim();
    resolved.push({ full, subject });
  }
  const since = new Date().toISOString();
  // Append first, look at the lock second: a land that is ending releases first and reads the queue second.
  for (const { full, subject } of resolved) enqueue(queueFile, { sha: full, at: new Date().toISOString(), by: subject.slice(0, 120) });
  const n = queued(queueFile).length;
  const held = readLock(lockFile);
  for (const { full, subject } of resolved) console.log(`queued ${full.slice(0, 10)} ${subject} (${n} waiting)`);
  if (held && pidAlive(held.pid)) console.log(`land run ${held.run} (pid ${held.pid}) is running; when it ends the next land takes everything queued`);
  else console.log(startBackgroundLand());
  if (!wait) {
    console.log(`Result: the land's {"event":"result"} line in target/land-runs.jsonl; batch.landed / batch.dropped name each SHA (or queue with --wait).`);
    process.exit(0);
  }
  // --wait: the one command a worker runs. It returns when the land that took these SHAs wrote its result: landed,
  // dropped (and why) or failed. No polling by the worker, no "is anyone else landing": the queue batches them.
  const ledgerFile = join(stateDir, "land-runs.jsonl");
  let code = 0;
  for (const { full } of resolved) {
    const v = await waitForVerdict(ledgerFile, queueFile, lockFile, full, since);
    console.log(`${full.slice(0, 10)}: ${v.text}`);
    // "waiting" is done for the worker too: the live-game waiter lands it, nobody re-queues or polls.
    if (v.kind !== "landed" && v.kind !== "already" && v.kind !== "waiting") code = 1;
  }
  process.exit(code);
}

/** Resolves when a land result after `since` names `sha`, or when no land runs and the SHA still waits in the queue. */
async function waitForVerdict(ledgerFile: string, qFile: string, lFile: string, sha: string, since: string): Promise<Verdict> {
  for (;;) {
    const lines = existsSync(ledgerFile) ? readFileSync(ledgerFile, "utf8").split("\n").slice(-2000) : [];
    const v = verdictFor(lines, sha, since);
    if (v) return v;
    const held = readLock(lFile);
    if (!(held && pidAlive(held.pid)) && queued(qFile).some((e) => e.sha === sha)) {
      // Nothing runs and it was never taken: the last land stopped before taking the queue (dirty main, stale base...).
      const last = lines.map((l) => { try { return JSON.parse(l) as LandEvent; } catch { return null; } }).filter((e) => e?.event === "result").at(-1);
      if (last && last.at >= since) return { kind: "failed", text: `not taken: the land stopped first (${(last as { why?: string }).why ?? "see target/land-runs.jsonl"}); it still waits in the queue` };
    }
    await ledgerChange(ledgerFile, 5_000);
  }
}

function ledgerChange(file: string, ms: number): Promise<void> {
  return new Promise((resolve) => {
    let w: ReturnType<typeof watch> | null = null;
    const done = () => {
      clearTimeout(t);
      w?.close();
      resolve();
    };
    const t = setTimeout(done, ms); // a land killed mid-run writes nothing: re-read the lock on this beat
    try {
      w = watch(dirname(file), done);
    } catch {}
  });
}

const run = stamp();
const ledger = join(stateDir, "land-runs.jsonl");
const logDir = join(stateDir, "land");
mkdirSync(logDir, { recursive: true });
const t0 = performance.now();
const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`);
const event = (e: LandEvent) => appendFileSync(ledger, JSON.stringify(e) + "\n");

const lock = takeLock(lockFile, { pid: process.pid, run, at: new Date().toISOString() });
if (!lock.ok) {
  console.error(`openark land: ${lock.why}\nWait for it: its last line in target/land-runs.jsonl is {"event":"result"} when it ends.`);
  process.exit(1);
}
if (process.env.OPENARK_LAND_NO_START) {
  // A test reached a real land with the lock free: stop before touching git or the primary checkout.
  releaseLock(lockFile);
  console.error("openark land: OPENARK_LAND_NO_START is set (a test); not landing");
  process.exit(3);
}
/** The queued SHAs this land took and stacked, and main before them (put back if the gate fails). */
let batch: StackResult | null = null;
/** Queued SHAs this land handed to the live-game waiter (gate/live-wait.ts) instead of landing. */
let waitingShas: string[] = [];
let batchBase: string | null = null;
let tookQueue = false;
let recordCommit: string | null = null;
let resultWritten = false;
function result(ok: boolean, why?: string) {
  if (resultWritten) return;
  resultWritten = true;
  const b = batch && {
    landed: ok ? batch.applied.map((a) => a.sha) : [],
    dropped: batch.dropped,
    already: batch.already,
    ...(waitingShas.length ? { waiting: waitingShas } : {}),
    ...(ok ? {} : { failed: batch.applied.map((a) => a.sha) }),
  };
  event({ run, stage: "land", event: "result", at: new Date().toISOString(), ms: Math.round(performance.now() - t0), ok, ...(why ? { why: why.slice(0, 300) } : {}), ...(b ? { batch: b } : {}) });
}
/** A failed land leaves main as it was before the batch, so the next land does not inherit a failing stack. */
function restoreMain() {
  if (!batchBase || !batch?.applied.length) return;
  const git = (a: string[]) => Bun.spawnSync(["git", ...a], { cwd: root, stdout: "pipe", stderr: "pipe" });
  git(["cherry-pick", "--abort"]);
  git(["reset", "-q", "--hard", batchBase]);
  if (recordCommit) {
    // Keep a parity record run outside land as the uncommitted file it was.
    git(["checkout", recordCommit, "--", PARITY_RECORDS]);
    git(["reset", "-q", "--", PARITY_RECORDS]);
  }
  console.error(`main put back to ${batchBase.slice(0, 10)} (before the batch); the batch's SHAs: ${batch.applied.map((a) => a.sha.slice(0, 10)).join(", ")}`);
}
process.on("exit", (code) => {
  if (code !== 0) restoreMain();
  result(code === 0, code === 0 ? undefined : `exit ${code}`);
  // The add-a-mod budget for each slice this land took (gate/budget.ts; `bun tools/gate/budget.ts` for every run).
  try {
    for (const r of readLoopRuns(stateDir).filter((x) => x.run === run)) console.log(`budget: ${runLine(r)}`);
  } catch {}
  releaseLock(lockFile);
  // Released first, queue read second (a queuer appends first and reads the lock second): nothing is stranded.
  const waiting = queued(queueFile).length;
  if (waiting && tookQueue && code === 0) console.log(`${waiting} SHA(s) were queued during this land; ${startBackgroundLand()}`);
  else if (waiting) console.error(`${waiting} SHA(s) wait in target/land-queue.jsonl; fix the above, then run openark land`);
});
for (const sig of ["SIGINT", "SIGTERM"] as const) process.on(sig, () => process.exit(130));
console.log(`land run ${run} (pid ${process.pid}); stages: target/land-runs.jsonl`);

function sh(cmd: string[]): string {
  const p = Bun.spawnSync(cmd, { cwd: root, stdout: "pipe", stderr: "pipe", timeout: 60_000 });
  if (p.exitCode !== 0) {
    throw new Error(`${cmd.join(" ")} failed (${p.exitCode}):\n${(p.stdout.toString() + p.stderr.toString()).trim().slice(-1500)}`);
  }
  return p.stdout.toString().trim();
}

function begin(stage: string): number {
  event({ run, stage, event: "start", at: new Date().toISOString(), pid: process.pid });
  return performance.now();
}

function record(stage: string, start: number, ok: boolean): string {
  const ms = Math.round(performance.now() - start);
  event({ run, stage, event: "end", at: new Date().toISOString(), ms, ok });
  return (ms / 1000).toFixed(1);
}

/** Runs one proof with its output in target/land/<name>.log; resolves to an error text or null. */
const running = new Set<string>();
async function proof(name: string, cmd: string[], env: Record<string, string> = {}): Promise<string | null> {
  running.add(name);
  try {
    return await proofRun(name, cmd, env);
  } finally {
    running.delete(name);
  }
}

async function proofRun(name: string, cmd: string[], env: Record<string, string> = {}): Promise<string | null> {
  const start = begin(name);
  const log = join(logDir, `${name}.log`);
  const out = createWriteStream(log);
  say(`   ${name}: ${cmd.slice(cmd[0] === bun ? 1 : 0).join(" ")}`);
  const p = Bun.spawn(cmd, { cwd: root, stdout: "pipe", stderr: "pipe", env: { ...process.env, ...env } });
  const pump = async (s: ReadableStream<Uint8Array>) => {
    for await (const chunk of s) out.write(chunk);
  };
  await Promise.all([pump(p.stdout), pump(p.stderr)]);
  const code = await p.exited;
  out.end();
  const secs = record(name, start, code === 0);
  if (code === 0) {
    say(`   ${name} ok in ${secs}s`);
    return null;
  }
  const tail = readFileSync(log, "utf8").trim().split("\n").slice(-15).join("\n");
  const still = [...running].filter((n) => n !== name);
  say(`   ${name} FAILED in ${secs}s (${log})${still.length ? `; nothing will be pushed, waiting for ${still.join(", ")} so their records are kept` : ""}`);
  return `${name} (exit ${code}, ${log}):\n${tail}`;
}

function fail(msg: string): never {
  console.error(`\n${msg}`);
  result(false, msg.split("\n")[0]);
  process.exit(1);
}

const prepStart = begin("prepare");
let changed: string[] = [];
let originBefore = "";
let nothing = false;
try {
  const curBranch = sh(["git", "branch", "--show-current"]);
  if (curBranch !== "main") throw new Error(`run from main checkout (currently on "${curBranch || "detached HEAD"}" in ${root})`);
  // A parity record from a run outside land is fine to carry; anything else must be committed first.
  const dirty = sh(["git", "status", "--porcelain", "--untracked-files=all"]).split("\n").filter((l) => l && !l.slice(3).startsWith(PARITY_RECORDS));
  if (dirty.length) {
    const shown = dirty.slice(0, 12).join("\n") + (dirty.length > 12 ? `\n... (+${dirty.length - 12} more)` : "");
    throw new Error(`commit or stash ${dirty.length} dirty file(s) first:\n${shown}`);
  }
  sh(["git", "fetch", "-q", "origin", "main"]);
  originBefore = sh(["git", "rev-parse", "origin/main"]);
  const counts = () => sh(["git", "rev-list", "--left-right", "--count", "main...origin/main"]).split(/\s+/).map(Number) as [number, number];
  let [ahead, behind] = counts();
  if (behind && !ahead) {
    sh(["git", "merge", "--ff-only", "-q", "origin/main"]);
    say(`main fast-forwarded to origin/main (${behind} commit(s) pushed from elsewhere)`);
    [ahead, behind] = counts();
  }
  if (behind) throw new Error(`origin/main has ${behind} new commit(s); run: git rebase origin/main`);
  const old = oldCommits(gitIn(root), "origin/main..main", Date.now() / 1000);
  if (old) throw new Error(old);
  const taken = takeQueue(queueFile, join(logDir, `queue-${run}.jsonl`));
  tookQueue = true;
  if (taken.length) {
    batchBase = sh(["git", "rev-parse", "HEAD"]);
    batch = stackOnto(root, taken);
    // Client commits whose client code never went live in a running game wait for Jon's game (gate/live-wait.ts):
    // the rest of the batch lands now. A batch whose client part already has a live-swap record lands whole.
    let acceptOpenNow = false;
    try {
      acceptGate();
    } catch {
      acceptOpenNow = true;
    }
    if (acceptOpenNow && batch.applied.length && !findProof(proofFile(root), clientKey(root))) {
      const base = batchBase;
      const split = splitForLive(taken, (sha) => clientFilesOf(gitIn(root), base, sha));
      if (split.wait.length) {
        sh(["git", "reset", "-q", "--hard", base]);
        batch = stackOnto(root, split.now);
        const list = hold(stateDir, split.wait);
        waitingShas = split.wait.map((w) => w.entry.sha);
        for (const w of split.wait) say(`   WAITS FOR A LIVE GAME ${w.entry.sha.slice(0, 10)}: changes client code (${w.files.slice(0, 3).join(", ")}${w.files.length > 3 ? ", ..." : ""}); lands by itself after its live swap`);
        say(`   ${list.length} commit(s) wait for Jon's game: ${startLiveWaiter()}`);
      }
    }
    say(`queue: ${taken.length} SHA(s) taken (target/land/queue-${run}.jsonl)`);
    for (const a of batch.applied) say(`   stacked ${a.sha.slice(0, 10)} (${a.how}, ${a.commits} commit(s))`);
    for (const a of batch.already) say(`   already on main: ${a.slice(0, 10)}`);
    for (const d of batch.dropped) say(`   DROPPED ${d.sha.slice(0, 10)}: ${d.why}`);
    [ahead, behind] = counts();
  }
  if (!ahead) nothing = true;
  changed = sh(["git", "diff", "--name-only", "origin/main..main"]).split("\n").filter(Boolean);
  say(`landing ${ahead} commit(s), ${changed.length} file(s):\n${sh(["git", "log", "--format=  %h %s", "origin/main..main"])}`);
  record("prepare", prepStart, true);
} catch (e) {
  record("prepare", prepStart, false);
  fail(`prepare FAILED: ${(e as Error).message}`);
}
if (nothing) {
  say("nothing to land: main equals origin/main");
  process.exit(0);
}

/** The one gate on the tree checked out now, for the files `changed` against origin/main; fails the land on any red proof. */
async function gate(changed: string[], label = "gate"): Promise<RealUseRoute["kind"]> {
  // Linux-only crates the commits touch (gate/plan.ts). On Windows check.ts runs them on the box itself
  // (its Linux lane), so a reused or fresh check covers them; elsewhere land runs the lane.
  const linux = linuxCratesTouched(linuxCrates(root), changed, root);
  const parity = parityGate(true);
  const rerun = [...new Set(parity.rerun)];
  if (rerun.length) {
    fail(
      `parity FAILED: no passing record for the code being landed:\n${parity.errors.map((e) => `  ${e}`).join("\n")}\n` +
        `Land never runs parity (~10 min). Run it, then land again (the record file lands with this push):\n  bun tools/openark.ts parity run ${rerun.join(" ")}`,
    );
  }
  let acceptOpen = false;
  try {
    acceptGate();
  } catch {
    acceptOpen = true;
  }

  const proofs: Promise<string | null>[] = [];
  say(`── ${label}`);
  if (process.platform === "win32") {
    const reused = passFor(root, contentTree(root), gateOs());
    if (reused) say(`   check: this tree already passed at ${reused.at} (${reused.wallS}s); not run again`);
    else {
      say("   check: no pass recorded for this exact tree (a worker's `openark ready` records one; fast-forward main to its SHA to reuse it)");
      // Through compute (gate/compute.ts): its Linux part on a Linux box, its PC part queued for a PC slot.
      proofs.push(proof("check", [bun, "tools/gate/compute.ts"], { OPENARK_VERIFYING_LAND: run }));
    }
  }
  // One lane for all of them: they share the box's workspace and its build lock.
  if (linux.length && process.platform !== "win32") proofs.push(proof("linux", [bun, "tools/gate/linux.ts", ...linux.map((c) => c.name)]));
  // Real use: hot-reloadable changes need `openark dev`'s live-swap record for this code; only what hot reload
  // cannot carry (loader, installer, the rig itself) boots the rig's second ARK (tools/gate/real-use.ts).
  const route = realUseRoute(changed, acceptOpen, findProof(proofFile(root), clientKey(root)));
  if (route.kind === "hot-reload") fail(hotReloadAsk(route.files));
  if (route.kind === "proven") say(`   real use: hot reloaded into ${route.proof.target} at ${route.proof.at} (${route.proof.version}, ${route.proof.reason})`);
  if (route.kind === "none" && acceptOpen) say(`   real use: ${route.why}; the rig stays for app-release`);
  if (route.kind === "rig") {
    say(`   real use: hot reload cannot carry ${route.files.map((f) => `${f.file} (${f.why})`).slice(0, 3).join("; ")}: accept rig`);
    const accept = Bun.which("accept");
    if (!accept) fail("accept FAILED: `accept` is not on PATH (Bun.which(\"accept\") found nothing); add the accept CLI to PATH and retry");
    proofs.push(proof("accept", [accept, "run", "--repo", root]));
  }
  const failures = (await Promise.all(proofs)).filter((x): x is string => x !== null);
  if (failures.length) fail(`${label} FAILED; nothing pushed:\n\n${failures.join("\n\n")}`);
  return route.kind;
}
const routeKind = await gate(changed);

// The parity record is tracked (tools/parity/records/): it lands with the code it proved, or a
// later reset of main drops it and app-release finds the record missing (Dec 14, chain5).
if (sh(["git", "status", "--porcelain", "--untracked-files=all", "--", PARITY_RECORDS])) {
  sh(["git", "add", "--", PARITY_RECORDS]);
  sh(["git", "commit", "-q", "-m", "Parity record: run outside land", "--", PARITY_RECORDS]);
  recordCommit = sh(["git", "rev-parse", "HEAD"]);
  say("   committed the parity record");
}

// After a rig run, every receipt app-release reads must now be green. A hot-reload proof does not write accept
// receipts: app-release (what reaches players) still proves a cold boot of the shipped build on the rig.
if (routeKind === "rig") {
  try {
    acceptGate();
  } catch (e) {
    fail(`gate FAILED after its proofs ran; nothing pushed:\n${(e as Error).message}`);
  }
}

// Push: fetch first. If origin/main moved while the gate ran (land 9, Dec 14: a session pushed straight to main
// mid-land and the push was refused), rebase the stack onto it; the gate runs again only when the new commits
// change files the stack changes. The push carries land's marker, so `.githooks/pre-push` lets it through.
let gatedOn = originBefore;
for (let attempt = 1; ; attempt++) {
  sh(["git", "fetch", "-q", "origin", "main"]);
  const origin = sh(["git", "rev-parse", "origin/main"]);
  if (origin !== gatedOn) {
    const start = begin("rebase");
    const m = rebaseOnMoved(root, gatedOn, origin);
    if (m.conflict) {
      record("rebase", start, false);
      fail(`push FAILED: origin/main moved ${m.moved} commit(s) during the gate and the stack does not rebase onto it (${m.conflict.join(", ")}); nothing pushed. Land again.`);
    }
    say(`   origin/main moved ${m.moved} commit(s) during the gate (${m.theirs.length} file(s)); stack rebased in ${record("rebase", start, true)}s`);
    if (m.overlap.length) {
      say(`   they change ${m.overlap.length} file(s) the stack changes (${m.overlap.slice(0, 5).join(", ")}${m.overlap.length > 5 ? ", ..." : ""}): gate again`);
      await gate(sh(["git", "diff", "--name-only", "origin/main..main"]).split("\n").filter(Boolean), "gate again (rebased)");
    } else say("   none of them touch the stack's files: the gate's proof still holds, no new gate");
    gatedOn = origin;
  }
  const pushStart = begin("push");
  const p = Bun.spawnSync(["git", "push", "-q", "origin", "main:main"], { cwd: root, stdout: "pipe", stderr: "pipe", env: { ...process.env, [LAND_PUSH_MARKER]: run } });
  const out = (p.stdout.toString() + p.stderr.toString()).trim();
  if (p.exitCode === 0) {
    sh(["git", "fetch", "-q", "origin", "main"]);
    if (sh(["git", "rev-parse", "main"]) !== sh(["git", "rev-parse", "origin/main"])) {
      record("push", pushStart, false);
      fail("push FAILED: origin/main is not local main after the push");
    }
    say(`   push done in ${record("push", pushStart, true)}s`);
    break;
  }
  record("push", pushStart, false);
  // Refused because origin moved again between the fetch and the push: fetch, rebase and try again.
  if (attempt < 3 && /\[rejected\]|fetch first|non-fast-forward/.test(out)) {
    say(`   push refused (origin/main moved again); attempt ${attempt + 1} of 3`);
    continue;
  }
  fail(`push FAILED: git push origin main:main (${p.exitCode}):\n${out.slice(-1500)}`);
}
say(`landed ${sh(["git", "log", "-1", "--format=%h %s"])}`);

// Landing never touches players: it waits for `openark train` (Jon says when). A hotfix is named so the Lead asks.
const hotfixes = sh(["git", "log", "--format=%H%x00%B%x01", `${gatedOn}..main`]).split("\x01").map((c) => {
  const [sha, body] = c.trim().split("\x00");
  const why = body ? hotfixWhy(body) : null;
  return why && sha ? `${sha.slice(0, 10)} ${why}` : null;
}).filter((x): x is string => !!x);
if (hotfixes.length) say(`HOTFIX landed: ${hotfixes.join("; ")}; ask Jon to ship it (openark train status, then openark train)`);
else say("players get it at the next train (openark train status shows what waits; Jon says when)");

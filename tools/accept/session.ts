#!/usr/bin/env bun
// One rig build and one rig ARK boot per accept run, shared by every scenario in it.
//
// `accept run` starts each scenario as its own process; each used to build OpenARK.exe, stage the payload
// and boot the rig ARK again (55-113 s each, 4 boots per land). Now the first scenario writes
// <slot>/accept-session.json {tree, built, pid}; a later scenario on the same slot whose checkout has the
// same content tree and finds that pid still running reuses the game at its main menu. A scenario that
// passes leaves the game up and starts a detached closer (`session.ts close-idle`) that shuts it after
// IDLE_CLOSE_S unless the next scenario has taken the slot's lease by then; a failed scenario closes it.
//
// Before every fresh launch the slot's loader state is checked against the build just staged: a
// pending_probe left by a close inside the loader's 5-frame probe, or this build in failed_versions, made
// the loader roll the rig back to the previous payload (Dec 14 17:41Z: v1015 ran while v1016 was built).
// The stage just wrote this build, so the state is reset to it and the reset is logged.
import { spawn, spawnSync } from "node:child_process";
import { copyFileSync, existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { clearStaleProbe } from "../dev.ts";
import type { Built, RigLease, RigSlotName } from "./rig.ts";

export const IDLE_CLOSE_S = 90;

export interface Session { slot: RigSlotName; tree: string; built: Built; pid: number; at: string; /** Set when a scenario left it up. */ idleSince?: string }

export const sessionFile = (slotDir: string) => join(slotDir, "accept-session.json");

export function readSession(slotDir: string): Session | null {
  try {
    return JSON.parse(readFileSync(sessionFile(slotDir), "utf8")) as Session;
  } catch {
    return null;
  }
}

export function writeSession(slotDir: string, s: Session): void {
  writeFileSync(sessionFile(slotDir), `${JSON.stringify(s, null, 1)}\n`);
}

export function clearSession(slotDir: string): void {
  rmSync(sessionFile(slotDir), { force: true });
}

/** Why the recorded session can't be reused (null: reuse it). `runningPid` is the slot's ARK now. */
export function sessionMismatch(s: Session | null, tree: string | null, runningPid: number | null): string | null {
  if (!s) return "no session on this slot";
  if (!tree || s.tree !== tree) return `the checkout changed since the session's build (${s.tree.slice(0, 10)} -> ${tree?.slice(0, 10) ?? "?"})`;
  if (runningPid !== s.pid) return runningPid ? `the slot runs pid ${runningPid}, not the session's ${s.pid}` : `the session's ARK (pid ${s.pid}) is gone`;
  return null;
}

export interface LoaderState { pending_probe?: number; active_version?: number; highest_version?: number; failed_versions?: number[] }

/** What in the loader's state would make it load something other than `code` (null: it loads `code`). */
export function loaderStateProblem(st: LoaderState | null, code: number): string | null {
  if (!st) return null; // a fresh slot: the loader takes the highest staged payload
  const bad: string[] = [];
  if (st.pending_probe) bad.push(`pending_probe v${st.pending_probe} (a close inside the 5-frame probe reads as a boot crash: the loader rolls back)`);
  if (st.failed_versions?.includes(code)) bad.push(`v${code} in failed_versions`);
  if (st.active_version !== undefined && st.active_version !== code) bad.push(`active_version v${st.active_version}`);
  return bad.length ? bad.join(", ") : null;
}

/** Resets the slot's loader state to the payload this run staged; returns what was wrong, or null. */
export function ensureLoaderLoads(win64: string, code: number): string | null {
  const pdir = join(win64, "ark-payload");
  const file = join(pdir, "state.json");
  let st: LoaderState | null = null;
  try {
    st = existsSync(file) ? (JSON.parse(readFileSync(file, "utf8")) as LoaderState) : null;
  } catch (e) {
    rmSync(file, { force: true });
    return `unreadable state.json (${e}); removed`;
  }
  const problem = loaderStateProblem(st, code);
  if (problem) clearStaleProbe(pdir, code); // pending 0, code out of failed, active = code, highest >= code
  return problem;
}

/**
 * The build's identity: a hash over every file the rig scenarios cover (accept.json, the scenarios that run
 * tools/accept/scenarios.ts), the same files accept keys their passes on. An edit elsewhere (a lease.ts fix,
 * a doc) keeps the session; any covered edit means a new build.
 */
export function treeNow(root: string): string | null {
  try {
    const acc = JSON.parse(readFileSync(join(root, "accept.json"), "utf8")) as { scenarios: { covers: string[]; run: string[] }[] };
    const globs = [...new Set(acc.scenarios.filter((x) => x.run.includes("tools/accept/scenarios.ts")).flatMap((x) => x.covers))].map((g) => new Bun.Glob(g));
    const ls = Bun.spawnSync(["git", "ls-files", "-co", "--exclude-standard", "-z"], { cwd: root, stdout: "pipe" });
    const files = ls.stdout.toString().split("\0").filter((f) => f && globs.some((g) => g.match(f)) && existsSync(join(root, f))).sort();
    const blobs = Bun.spawnSync(["git", "hash-object", "--stdin-paths"], { cwd: root, stdin: Buffer.from(files.join("\n") + "\n"), stdout: "pipe" }).stdout.toString().trim().split("\n");
    const h = new Bun.CryptoHasher("sha256");
    files.forEach((f, i) => h.update(`${f}\0${blobs[i]}\n`));
    return `${files.length}:${h.digest("hex").slice(0, 20)}`;
  } catch {
    return contentTree(root);
  }
}

/** The tree id of everything on disk (tracked and untracked, minus .gitignore), via a scratch index. Null outside git. */
function contentTree(root: string): string | null {
  const git = (args: string[], env?: Record<string, string>) => {
    const r = spawnSync("git", args, { cwd: root, encoding: "utf8", env: env ? { ...process.env, ...env } : undefined });
    return r.status === 0 ? r.stdout.trim() : null;
  };
  const index = git(["rev-parse", "--git-path", "index"]);
  const scratch = git(["rev-parse", "--git-path", `openark-accept-index-${process.pid}`]);
  if (!index || !scratch) return null;
  const tmp = resolve(root, scratch);
  try {
    if (existsSync(resolve(root, index))) copyFileSync(resolve(root, index), tmp);
    const env = { GIT_INDEX_FILE: tmp };
    if (git(["add", "-A", "."], env) === null) return null;
    return git(["write-tree"], env);
  } finally {
    rmSync(tmp, { force: true });
  }
}

/** Starts the detached closer for this session's ARK; it outlives the scenario and holds no pipe of it. */
export function startIdleCloser(slot: RigSlotName, pid: number): void {
  const child = spawn(process.execPath, [join(import.meta.dir, "session.ts"), "close-idle", slot, String(pid), String(IDLE_CLOSE_S)], {
    detached: true,
    stdio: "ignore",
    windowsHide: true,
  });
  child.unref();
}

/** Whether the closer started at an idle mark should close now: same game, still idle since at least `afterS`. */
export function closeDue(s: Session | null, pid: number, afterS: number, now = Date.now()): boolean {
  if (!s || s.pid !== pid || !s.idleSince) return false;
  return now - Date.parse(s.idleSince) >= afterS * 1000 - 1000;
}

/**
 * After `afterS`: close the session's ARK if it is still the same idle game. When another owner holds the slot it
 * waits for the lease (by event) instead of giving up, so the game never outlives the run; a newer scenario's pass
 * moves idleSince on and its own closer takes over.
 */
async function closeIdle(slot: RigSlotName, pid: number, afterS: number): Promise<void> {
  await Bun.sleep(afterS * 1000); // one idle window, not a poll: the next scenario of the run starts within a second or two
  const rig = await import("./rig.ts");
  // Only wait for the slot while this closer's game is still the slot's game. Dec 14: two closers for pid 26728 waited
  // 33+ min on rig-2's lease after that ARK had already exited and a soak had booted its own game in the slot.
  const stillMine = () => rig.rigPid(slot) === pid;
  if (!stillMine()) return;
  let lease: RigLease;
  try {
    // Its own owner per closer (same-owner leases re-enter) and only this slot (a preferred slot falls back otherwise).
    lease = await rig.acquireOrWait(`accept:session-closer:${process.pid}`, 120, { slot, only: true, wait: true, waitTimeoutS: rig.MAX_LEASE_TTL_S, stillWanted: stillMine, wakePids: [pid], gpuBroker: false });
  } catch {
    return; // the slot never freed within the longest lease: whoever holds it owns the slot's ARK
  }
  try {
    const s = readSession(lease.paths.dir);
    if (!closeDue(s, pid, afterS)) return;
    if (rig.rigPid(slot) === pid) rig.down(lease);
    clearSession(lease.paths.dir);
  } finally {
    lease.release();
  }
}

if (import.meta.main) {
  const [verb, slot, pid, after] = process.argv.slice(2);
  if (verb !== "close-idle" || !slot || !pid) {
    console.error("usage: bun tools/accept/session.ts close-idle <slot> <pid> [<after-s>]");
    process.exit(2);
  }
  await closeIdle(slot as RigSlotName, Number(pid), Number(after ?? IDLE_CLOSE_S));
}

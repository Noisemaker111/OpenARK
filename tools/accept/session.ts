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
import { spawn } from "node:child_process";
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { contentTree } from "../gate/pass.ts";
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
  if (problem && st) {
    if (!clearStaleProbe(pdir, code)) {
      st.active_version = code;
      writeFileSync(file, `${JSON.stringify(st)}\n`);
    }
  }
  return problem;
}

export function treeNow(root: string): string | null {
  return contentTree(root);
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
  let lease: RigLease;
  try {
    lease = await rig.acquireOrWait("accept:session-closer", 120, { slot, wait: true, waitTimeoutS: rig.MAX_LEASE_TTL_S });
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

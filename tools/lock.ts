// A pid lock file: one holder at a time, a dead holder's lock taken over. `openark train` holds
// target/train.lock so two trains never ship at once; parity runs and rust-loop use pidAlive.
import { closeSync, openSync, readFileSync, rmSync, writeSync } from "node:fs";

export interface LockInfo { pid: number; run: string; at: string }

/** Whether a pid is a live process (signal 0 checks without touching it). */
export function pidAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return (e as NodeJS.ErrnoException).code === "EPERM";
  }
}

export function readLock(file: string): LockInfo | null {
  try {
    return JSON.parse(readFileSync(file, "utf8")) as LockInfo;
  } catch {
    return null;
  }
}

/**
 * Takes the lock, or returns why not. A lock whose pid is gone (a killed holder) is taken over;
 * an unreadable one (a holder between creating and writing it) counts as held.
 */
export function takeLock(file: string, me: LockInfo, alive: (pid: number) => boolean = pidAlive): { ok: true } | { ok: false; why: string } {
  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      const fd = openSync(file, "wx");
      writeSync(fd, JSON.stringify(me));
      closeSync(fd);
      return { ok: true };
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code !== "EEXIST") throw e;
    }
    const held = readLock(file);
    if (!held || alive(held.pid)) {
      return { ok: false, why: held ? `held by pid ${held.pid}, run ${held.run}, started ${held.at}` : `${file} is being written by another holder` };
    }
    rmSync(file, { force: true }); // its holder died without releasing it
  }
  return { ok: false, why: `could not take ${file}` };
}

/** Releases the lock only if this process still holds it. */
export function releaseLock(file: string, pid = process.pid): void {
  if (readLock(file)?.pid === pid) rmSync(file, { force: true });
}

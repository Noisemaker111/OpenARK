// One `openark land` per checkout, and a land's state readable from its ledger alone.
//
// Dec 14: the Lead started two lands in the same checkout twice. Both wrote target/land/*.log and
// target/land-runs.jsonl and both ran parity; one corrupted the other. The Lead also read a land that
// was still in parity as finished (its background shell had ended) and another as stuck, because the
// ledger only got a line when a stage ended. Now land takes target/land.lock (created exclusively, so
// two starts can't both win), refuses at once while its holder's pid is alive, and writes a `start`
// line when a stage begins, an `end` line when it ends and one `result` line when the land exits.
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
 * Takes the lock, or returns why not. A lock whose pid is gone (a land that was killed) is taken over;
 * an unreadable one (a land between creating and writing it) counts as held.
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
      return { ok: false, why: held ? `another openark land is running here: pid ${held.pid}, run ${held.run}, started ${held.at} (its stages: target/land-runs.jsonl run ${held.run}; logs target/land/)` : `${file} is being written by another land` };
    }
    rmSync(file, { force: true }); // its land died without releasing it
  }
  return { ok: false, why: `could not take ${file}` };
}

/** Releases the lock only if this process still holds it. */
export function releaseLock(file: string, pid = process.pid): void {
  if (readLock(file)?.pid === pid) rmSync(file, { force: true });
}

export type LandEvent =
  | { run: string; stage: string; event: "start"; at: string; pid: number }
  | { run: string; stage: string; event: "end"; at: string; ms: number; ok: boolean }
  | { run: string; stage: "land"; event: "result"; at: string; ms: number; ok: boolean; why?: string; batch?: { landed: string[]; dropped: { sha: string; why: string }[]; already?: string[]; failed?: string[] } };

/** A run's state from its ledger lines: finished (and how) or which stages are still running. */
export function runState(lines: LandEvent[], run: string): { done: boolean; ok?: boolean; running: string[]; failed: string[] } {
  const mine = lines.filter((l) => l.run === run);
  const result = mine.find((l) => l.event === "result");
  const started = new Set(mine.filter((l) => l.event === "start").map((l) => l.stage));
  const ended = mine.filter((l) => l.event === "end");
  for (const e of ended) started.delete(e.stage);
  return { done: !!result, ok: result?.ok, running: [...started], failed: ended.filter((e) => e.event === "end" && !e.ok).map((e) => e.stage) };
}

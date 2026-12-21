// gate/slot.ts — one test gate on this PC at a time, first come first served, for every checkout of the repo.
//
// Dec 21: five workers' `openark ready` and land's own check ran tools/check.ts at once, each compiling every Cargo
// workspace in its own worktree; the PC sat at 99% CPU and one gate took 30 min instead of 4. The slot lives in the
// repo's common git dir (shared by every worktree), so check.ts, `ready` and `land` all wait their turn in one line.
//   slot.lock          the holder: created exclusively, so two starts can never both win
//   tickets/<n>.json   the line: each waiter's ticket, oldest first; dead waiters' tickets are cleared
// A waiter wakes on changes in the slot dir (fs.watch) and re-checks the holder's pid every few seconds, so a holder
// that was killed without releasing never strands the line. A child gate run started by the holder (ready/land run
// check.ts inside their slot) inherits it through OPENARK_GATE_SLOT instead of queueing behind its own parent.
import { closeSync, existsSync, mkdirSync, openSync, readdirSync, readFileSync, rmSync, watch, writeSync } from "node:fs";
import { spawnSync } from "node:child_process";
import path from "node:path";
import { pidAlive } from "../land-lock.ts";

export interface SlotHolder {
  pid: number;
  label: string;
  at: string;
  token: string;
  cwd: string;
}

/** The env var a slot holder passes to the gate run it starts, so that run does not wait behind its own parent. */
export const SLOT_ENV = "OPENARK_GATE_SLOT";

/** `<git-common-dir>/openark-gate`, shared by every worktree of the repo on this machine. */
export function slotDir(root: string): string {
  const override = process.env.OPENARK_GATE_SLOT_DIR;
  if (override) return path.resolve(override);
  const r = spawnSync("git", ["rev-parse", "--path-format=absolute", "--git-common-dir"], { cwd: root, encoding: "utf8" });
  const common = r.status === 0 ? r.stdout.trim() : path.join(root, ".git");
  return path.join(common, "openark-gate");
}

function readJson<T>(file: string): T | null {
  try {
    return JSON.parse(readFileSync(file, "utf8")) as T;
  } catch {
    return null;
  }
}

export function slotHolder(dir: string): SlotHolder | null {
  return readJson<SlotHolder>(path.join(dir, "slot.lock"));
}

/** Waiting tickets, oldest first, after clearing the ones whose process is gone. */
export function waiting(dir: string, alive: (pid: number) => boolean = pidAlive): { file: string; t: SlotHolder }[] {
  const tdir = path.join(dir, "tickets");
  let names: string[] = [];
  try {
    names = readdirSync(tdir).filter((n) => n.endsWith(".json")).sort();
  } catch {
    return [];
  }
  const out: { file: string; t: SlotHolder }[] = [];
  for (const n of names) {
    const file = path.join(tdir, n);
    const t = readJson<SlotHolder>(file);
    if (!t) continue; // being written
    if (!alive(t.pid)) {
      rmSync(file, { force: true });
      continue;
    }
    out.push({ file, t });
  }
  return out;
}

/** Takes slot.lock if free (or held by a dead pid); true when this process now holds it. */
function tryTake(dir: string, me: SlotHolder, alive: (pid: number) => boolean): boolean {
  const lock = path.join(dir, "slot.lock");
  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      const fd = openSync(lock, "wx");
      writeSync(fd, JSON.stringify(me));
      closeSync(fd);
      return true;
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code !== "EEXIST") throw e;
    }
    const held = slotHolder(dir);
    if (!held || alive(held.pid)) return false; // unreadable = between create and write: held
    rmSync(lock, { force: true }); // its gate was killed without releasing
  }
  return false;
}

export interface Slot {
  holder: SlotHolder;
  /** ms spent waiting in line. */
  waitedMs: number;
  /** Env for a gate run this holder starts (it runs inside this slot). */
  env: Record<string, string>;
  release(): void;
}

/** How often a waiter re-checks that the holder is alive when nothing in the slot dir changed (a killed holder writes nothing). */
const LIVENESS_MS = 3_000;

/**
 * Waits for the gate slot and takes it. `say` gets one line when it has to wait (who holds it, place in line)
 * and one each time the holder changes. Inside a holder's own child run (OPENARK_GATE_SLOT matches the lock)
 * it returns at once without taking anything.
 */
export async function takeSlot(root: string, label: string, say: (s: string) => void = console.log, alive: (pid: number) => boolean = pidAlive): Promise<Slot> {
  const dir = slotDir(root);
  mkdirSync(path.join(dir, "tickets"), { recursive: true });
  const inherited = process.env[SLOT_ENV];
  const held = slotHolder(dir);
  if (inherited && held && held.token === inherited && alive(held.pid)) {
    return { holder: held, waitedMs: 0, env: { [SLOT_ENV]: inherited }, release() {} };
  }
  const token = `${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  const me: SlotHolder = { pid: process.pid, label, at: new Date().toISOString(), token, cwd: root };
  const ticket = path.join(dir, "tickets", `${String(Date.now()).padStart(15, "0")}-${token}.json`);
  const fd = openSync(ticket, "wx");
  writeSync(fd, JSON.stringify(me));
  closeSync(fd);
  const dropTicket = () => rmSync(ticket, { force: true });
  process.once("exit", dropTicket);
  const t0 = performance.now();
  let lastSaid = "";
  try {
    for (;;) {
      const line = waiting(dir, alive);
      const first = line[0]?.file === ticket;
      if (first && tryTake(dir, { ...me, at: new Date().toISOString() }, alive)) {
        dropTicket();
        process.off("exit", dropTicket);
        const lock = path.join(dir, "slot.lock");
        const release = () => {
          if (slotHolder(dir)?.token === token) rmSync(lock, { force: true });
        };
        process.once("exit", release);
        const waitedMs = performance.now() - t0;
        return {
          holder: me,
          waitedMs,
          env: { [SLOT_ENV]: token },
          release() {
            process.off("exit", release);
            release();
          },
        };
      }
      const h = slotHolder(dir);
      const place = line.findIndex((l) => l.file === ticket) + 1;
      const msg = h
        ? `gate: waiting for the PC's one test gate: ${h.label} (pid ${h.pid}) has it since ${h.at}; you are #${place} in line`
        : `gate: waiting in line (#${place})`;
      if (msg !== lastSaid) {
        say(msg);
        lastSaid = msg;
      }
      await changeIn(dir, LIVENESS_MS);
    }
  } catch (e) {
    dropTicket();
    throw e;
  }
}

/** Resolves on the next change in `dir` (lock released, ticket added/removed) or after `ms` (holder liveness re-check). */
function changeIn(dir: string, ms: number): Promise<void> {
  return new Promise((resolve) => {
    let done = false;
    const watchers: ReturnType<typeof watch>[] = [];
    const finish = () => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      for (const w of watchers) w.close();
      resolve();
    };
    const timer = setTimeout(finish, ms);
    for (const d of [dir, path.join(dir, "tickets")]) {
      try {
        if (existsSync(d)) watchers.push(watch(d, finish));
      } catch {
        // no watcher here: the liveness timer still wakes us
      }
    }
  });
}

/** Runs `fn` holding the slot; releases it however `fn` ends. */
export async function withSlot<T>(root: string, label: string, fn: (slot: Slot) => Promise<T>, say: (s: string) => void = console.log): Promise<T> {
  const slot = await takeSlot(root, label, say);
  try {
    return await fn(slot);
  } finally {
    slot.release();
  }
}

if (import.meta.main) {
  // `bun tools/gate/slot.ts` — who holds the PC's gate and who waits.
  const dir = slotDir(process.cwd());
  const h = slotHolder(dir);
  console.log(h && pidAlive(h.pid) ? `gate: ${h.label} (pid ${h.pid}) since ${h.at}` : "gate: free");
  for (const [i, w] of waiting(dir).entries()) console.log(`  #${i + 1} ${w.t.label} (pid ${w.t.pid}) waiting since ${w.t.at}`);
}

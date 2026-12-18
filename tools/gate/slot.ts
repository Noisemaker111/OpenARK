// Machine-wide gate slots: at most GATE_SLOTS full `check.ts` runs at once on this PC.
// Dec 18: nine worker worktrees each ran the whole gate (226 suites, 12-process pool) at the same
// time; every run took several times longer, real-time tests (handover, full_parity_20_clients)
// flaked under the load, and the desktop stalled. Waiting for a slot is faster end to end.
import { closeSync, existsSync, mkdirSync, openSync, readdirSync, readFileSync, rmSync, watch, writeSync } from "node:fs";
import path from "node:path";

export const GATE_SLOTS = 2;

export type SlotHolder = { pid: number; cwd: string; since: string };

export function gateSlotDir(env: Record<string, string | undefined> = process.env): string {
  return path.join(env.LOCALAPPDATA ?? env.TMPDIR ?? "/tmp", "OpenARK-gate");
}

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return (e as { code?: string }).code === "EPERM";
  }
}

export function readHolder(file: string): SlotHolder | null {
  try {
    const h = JSON.parse(readFileSync(file, "utf8")) as SlotHolder;
    return typeof h.pid === "number" ? h : null;
  } catch {
    return null;
  }
}

/** Claims a free slot file (exclusive create), clearing slots whose holder process is gone. Returns the file or null. */
export function tryClaim(dir: string, me: SlotHolder, slots = GATE_SLOTS, isAlive: (pid: number) => boolean = alive): string | null {
  mkdirSync(dir, { recursive: true });
  for (let i = 1; i <= slots; i++) {
    const file = path.join(dir, `slot-${i}.json`);
    if (existsSync(file)) {
      const h = readHolder(file);
      if (h && isAlive(h.pid)) continue;
      rmSync(file, { force: true });
    }
    try {
      const fd = openSync(file, "wx");
      writeSync(fd, JSON.stringify(me));
      closeSync(fd);
      return file;
    } catch {
      // another gate took it between the check and the create
    }
  }
  return null;
}

export function holders(dir: string): SlotHolder[] {
  if (!existsSync(dir)) return [];
  return readdirSync(dir).filter((f) => /^slot-\d+\.json$/.test(f)).map((f) => readHolder(path.join(dir, f))).filter((h): h is SlotHolder => !!h);
}

/** Waits (event-driven on the slot dir, plus a 10 s liveness recheck for crashed holders) until a slot is ours. */
export async function acquireGateSlot(cwd: string, slots = GATE_SLOTS, dir = gateSlotDir()): Promise<() => void> {
  const me: SlotHolder = { pid: process.pid, cwd, since: new Date().toISOString() };
  let file = tryClaim(dir, me, slots);
  if (!file) {
    const busy = holders(dir).map((h) => `${path.basename(h.cwd)} (pid ${h.pid}, since ${h.since})`).join(", ");
    console.log(`check: ${slots} gate runs already going on this PC (${busy}); waiting for a slot`);
    const t0 = Date.now();
    file = await new Promise<string>((resolve) => {
      const attempt = () => {
        const f = tryClaim(dir, me, slots);
        if (!f) return;
        watcher.close();
        clearInterval(timer);
        resolve(f);
      };
      const watcher = watch(dir, attempt);
      const timer = setInterval(attempt, 10_000); // watch-run: ok (liveness recheck for a crashed holder; the watch is the event)
    });
    console.log(`check: got a gate slot after ${((Date.now() - t0) / 1000).toFixed(0)} s`);
  }
  const claimed = file;
  const release = () => rmSync(claimed, { force: true });
  process.on("exit", release);
  return release;
}

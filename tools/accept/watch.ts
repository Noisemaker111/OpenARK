#!/usr/bin/env bun
// The join window watcher: runs the join scenarios (they log in with Jon's Steam account) whenever his ARK is
// closed, and stops the rig the moment he starts it again. No second Steam account (Jon, Dec 13 2026).
//
//   bun tools/accept/watch.ts start     run in the background (one per PC; log in %LOCALAPPDATA%\OpenARK-accept\watch.log)
//   bun tools/accept/watch.ts stop      stop it (and close the rig's ARK if a scenario was mid-run)
//   bun tools/accept/watch.ts status    is it running, which join scenarios wait, is Jon's ARK open
//   bun tools/accept/watch.ts run [--once]   the same loop in the foreground (--once: one window, then exit)
//
// Loop, every step an event (jon.ts): Jon's ARK open -> wait for its pids to exit. Closed -> `accept run` the
// join scenarios that are not PROVEN, racing a ShooterGame start and (via `presence watch ark --until active`,
// rig path excluded) Jon coming back to an idle-open ARK: either way the accept run is killed and the rig's ARK
// closed (only its pid). Then wait for his next launch, so a failure is retried once per window, not in a loop.
// It runs the checkout it was started from (`accept run --repo <that checkout>`).
import { appendFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import * as rig from "./rig.ts";
import { arkStarts, jonPresence, waitExit } from "./jon.ts";
import { steamIds } from "./scenarios.ts";

const STATE = join(rig.rigHome, "watch.json");
export const watchLog = join(rig.rigHome, "watch.log");

export type StatusRow = { id: string; state: string };

/**
 * Join scenarios that wait for a window: neither PROVEN nor FAILED on these files. A FAILED one reruns once a file
 * it covers changes (accept calls it STALE then); rerunning the same files repeats the same crash on Jon's PC.
 */
export function waiting(rows: StatusRow[], steam: string[] = steamIds): string[] {
  return steam.filter((id) => !["PROVEN", "FAILED"].includes(rows.find((r) => r.id === id)?.state ?? ""));
}

export function acceptRows(repo = rig.root): StatusRow[] {
  const p = Bun.spawnSync(["accept", "status", "--repo", repo, "--json"], { cwd: repo, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) throw new Error(`accept status failed (${p.exitCode}): ${p.stderr.toString().trim()}`);
  return JSON.parse(p.stdout.toString()) as StatusRow[];
}

type WatchState = { pid: number; repo: string; startedAt: string };

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

/** The background watcher, when one runs. */
export function watcher(): WatchState | null {
  try {
    const st = JSON.parse(readFileSync(STATE, "utf8")) as WatchState;
    return alive(st.pid) ? st : null;
  } catch {
    return null;
  }
}

function log(s: string): void {
  const line = `[${new Date().toISOString()}] ${s}`;
  console.log(line);
  try {
    appendFileSync(watchLog, line + "\n");
  } catch {}
}

function killTree(pid: number): void {
  Bun.spawnSync(["taskkill", "/PID", String(pid), "/T", "/F"], { stdout: "ignore", stderr: "ignore" });
}

function stopRunningRigSlots(owner: string): void {
  for (const slot of rig.rigPids().keys()) {
    try {
      const lease = rig.acquire(owner, 60, { slot });
      try {
        rig.down(lease);
      } finally {
        lease.release();
      }
    } catch (e) {
      log(`rig down (${slot}) failed: ${e}`);
    }
  }
}

/** `accept run <ids>` with its output in the watch log; null when Jon launched first (run killed, rig closed). */
async function runWindow(ids: string[], nextJon: Promise<number>): Promise<number | null> {
  log(`window open: accept run ${ids.join(" ")}`);
  const child = Bun.spawn(["accept", "run", ...ids, "--repo", rig.root], { cwd: rig.root, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const pump = async (s: ReadableStream<Uint8Array>) => {
    for await (const chunk of s) {
      try {
        appendFileSync(watchLog, chunk);
      } catch {}
    }
  };
  const output = Promise.all([pump(child.stdout), pump(child.stderr)]);
  const won = await Promise.race([child.exited.then((code) => ({ code })), nextJon.then((jon) => ({ jon }))]);
  if ("jon" in won) {
    log(`Jon started ARK (pid ${won.jon}): stopping the accept run and the rig`);
    killTree(child.pid);
    stopRunningRigSlots("watch:jon-preempt");
    return null;
  }
  await output;
  log(`accept run exited ${won.code}`);
  return won.code;
}

/** What the loop sees and does; the real one is below, tests pass a model (scenarios.test.ts). */
export type LoopIo = {
  nextJon: () => Promise<number>;
  jonPids: () => number[];
  waitExit: (pids: number[]) => Promise<void>;
  rows: () => StatusRow[];
  /** Exit code of `accept run`, or null when Jon launched or came back to his ARK first. */
  runWindow: (ids: string[], jonBack: Promise<number>) => Promise<number | null>;
  /** Resolves when Jon's ARK is next active (foreground use); joins the launch race only when present. */
  nextActive?: () => Promise<void>;
  log: (s: string) => void;
};

export async function loop(once: boolean, io: LoopIo): Promise<number> {
  for (;;) {
    // Taken before the look, so a launch right after it still wakes the wait below.
    let nextJon = io.nextJon();
    const jon = io.jonPids();
    if (jon.length) {
      io.log(`Jon's ARK open (pid ${jon.join(", ")}): waiting for it to close`);
      await io.waitExit(jon);
      io.log("Jon's ARK closed");
      continue;
    }
    const todo = waiting(io.rows());
    let code: number | null = 0;
    if (todo.length) {
      const jonBack = io.nextActive ? Promise.race([nextJon, io.nextActive().then(() => 0)]) : nextJon;
      code = await io.runWindow(todo, jonBack);
      if (code === null) continue;
      nextJon = io.nextJon();
    } else io.log("nothing waits: every join scenario is PROVEN on these files");
    if (once) return code;
    if (io.jonPids().length) continue;
    io.log("waiting for Jon's next launch");
    await nextJon;
  }
}

/** `presence watch ark --until active` (rig path excluded): resolves when Jon's own ARK next becomes active. */
function nextJonActive(): Promise<void> {
  const rigHome = rig.rigHome.toLowerCase();
  const p = Bun.spawn(["presence", "watch", "ark", "--until", "active", "--exclude-path", rigHome], { stdin: "ignore", stdout: "pipe", stderr: "ignore" });
  return (async () => {
    for await (const chunk of p.stdout as unknown as AsyncIterable<Uint8Array>) {
      for (const line of new TextDecoder().decode(chunk).split("\n")) {
        if (!line.trim()) continue;
        try {
          const r = JSON.parse(line) as { state: string };
          if (r.state === "active") {
            p.kill();
            return;
          }
        } catch {}
      }
    }
    await p.exited;
  })();
}

async function runLoop(once: boolean): Promise<number> {
  mkdirSync(rig.rigHome, { recursive: true });
  const starts = arkStarts();
  await starts.ready;
  log(`watching ${rig.root}; join scenarios: ${steamIds.join(", ")}`);
  const nextActive = jonPresence() ? nextJonActive : undefined;
  try {
    return await loop(once, { nextJon: starts.nextJon, jonPids: rig.jonPids, waitExit, rows: () => acceptRows(), runWindow, nextActive, log });
  } finally {
    starts.stop();
  }
}

function start(): number {
  const cur = watcher();
  if (cur) {
    console.log(`watcher already running (pid ${cur.pid}, ${cur.repo}); log ${watchLog}`);
    return 0;
  }
  mkdirSync(rig.rigHome, { recursive: true });
  const ps = `(Start-Process -WindowStyle Hidden -PassThru -WorkingDirectory '${rig.root}' -FilePath '${process.execPath}' -ArgumentList 'tools/accept/watch.ts','run').Id`;
  const out = rig.sh(["powershell", "-NoProfile", "-NonInteractive", "-Command", ps]).trim();
  const pid = Number(out);
  if (!pid) throw new Error(`could not start the watcher: ${out}`);
  writeFileSync(STATE, JSON.stringify({ pid, repo: rig.root, startedAt: new Date().toISOString() } satisfies WatchState));
  console.log(`watcher started (pid ${pid}); log ${watchLog}`);
  return 0;
}

function stop(): number {
  const cur = watcher();
  if (!cur) {
    console.log("watcher not running");
    rmSync(STATE, { force: true });
    return 0;
  }
  killTree(cur.pid);
  stopRunningRigSlots("watch:stop");
  rmSync(STATE, { force: true });
  console.log(`watcher pid ${cur.pid} stopped`);
  return 0;
}

/** One line for gates and status: which join scenarios wait for Jon's ARK to close, and who will run them. */
export function windowNote(rows: StatusRow[]): string | null {
  const todo = waiting(rows);
  if (!todo.length) return null;
  const jon = rig.jonPids();
  const p = jonPresence();
  const w = watcher();
  return [
    `waiting for Jon's ARK to close (they log in with his Steam account): ${todo.join(", ")}`,
    jon.length
      ? `Jon's ARK is ${p?.state === "active" ? "active" : "open but not foreground"} now (pid ${jon.join(", ")})`
      : "Jon's ARK is closed now: `accept run` proves them",
    w ? `the watcher (pid ${w.pid}) runs them when it closes` : "start the watcher: bun tools/accept/watch.ts start",
  ].join("; ");
}

async function main(argv: string[]): Promise<number> {
  const [verb, ...rest] = argv;
  switch (verb) {
    case "start":
      return start();
    case "stop":
      return stop();
    case "status": {
      const w = watcher();
      const rows = acceptRows();
      console.log(JSON.stringify({ watcher: w, jon: rig.jonPids(), waiting: waiting(rows), log: existsSync(watchLog) ? watchLog : null }, null, 2));
      return 0;
    }
    case "run":
      return runLoop(rest.includes("--once"));
    default:
      console.error("usage: bun tools/accept/watch.ts start | stop | status | run [--once]");
      return 2;
  }
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));

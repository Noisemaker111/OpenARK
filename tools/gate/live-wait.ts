// gate/live-wait.ts — client-payload commits wait for Jon's game, then land by themselves.
//
//   bun tools/gate/live-wait.ts            the waiter (land starts it detached; one per checkout)
//   bun tools/gate/live-wait.ts status     what is waiting and since when
//
// Land's real-use rule stays: a commit that changes what runs in the game client lands only once that exact
// client code went live in a running game (`openark dev`'s swap record, gate/real-use.ts). Jon's game is often
// closed, and before this the whole batch failed and every worker waited or polled. Now land takes the client
// commits out of its batch, lands the rest, and appends them here; this waiter blocks on `presence watch ark`
// (no polling of ours) until Jon's game is running, stacks the waiting commits on origin/main in a scratch
// worktree, runs the normal `openark dev` live swap there (which writes the record keyed to that client code;
// server-side commits landing meanwhile do not change the key), and queues them again so land takes them.
// A swap that does not go live leaves them waiting, with the reason, for the next time the game opens.
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { clientKey, findProof, hotClientFiles, proofFile } from "./real-use.ts";
import { gitIn, type QueueEntry } from "../land-queue.ts";

export interface Waiting extends QueueEntry {
  /** Client payload files the commit changes (why it waits). */
  files: string[];
  heldAt: string;
  /** The last live-swap attempt's outcome, when one failed. */
  lastTry?: string;
}

export const waitFile = (stateDir: string) => join(stateDir, "land-live-wait.json");
export const waiterLock = (stateDir: string) => join(stateDir, "land-live-wait.lock");

export function readWaiting(stateDir: string): Waiting[] {
  try {
    return JSON.parse(readFileSync(waitFile(stateDir), "utf8")) as Waiting[];
  } catch {
    return [];
  }
}

export function writeWaiting(stateDir: string, list: Waiting[]): void {
  mkdirSync(stateDir, { recursive: true });
  if (!list.length) rmSync(waitFile(stateDir), { force: true });
  else writeFileSync(waitFile(stateDir), JSON.stringify(list, null, 2) + "\n");
}

/** Client payload files a queued SHA changes against `base` (its own side of the merge base). */
export function clientFilesOf(git: ReturnType<typeof gitIn>, base: string, sha: string): string[] {
  const r = git(["diff", "--name-only", `${base}...${sha}`]);
  return r.code === 0 ? hotClientFiles(r.out.split("\n").filter(Boolean)) : [];
}

/**
 * Splits a land's queue: entries whose client code has no live-swap record wait for a live game; the rest land.
 * `proven(entries)` says whether stacking these entries gives client code a record exists for (land checks the
 * whole batch first, so a batch whose client part already went live lands whole).
 */
export function splitForLive(
  entries: QueueEntry[],
  filesOf: (sha: string) => string[],
): { now: QueueEntry[]; wait: { entry: QueueEntry; files: string[] }[] } {
  const now: QueueEntry[] = [];
  const wait: { entry: QueueEntry; files: string[] }[] = [];
  for (const e of entries) {
    const files = filesOf(e.sha);
    if (files.length) wait.push({ entry: e, files });
    else now.push(e);
  }
  return { now, wait };
}

/** Adds entries to the waiting list (one per SHA, first hold time kept). */
export function hold(stateDir: string, add: { entry: QueueEntry; files: string[] }[], now = new Date().toISOString()): Waiting[] {
  const list = readWaiting(stateDir);
  for (const { entry, files } of add) if (!list.some((w) => w.sha === entry.sha)) list.push({ ...entry, files, heldAt: now });
  writeWaiting(stateDir, list);
  return list;
}

function pidAlive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

/** True when a waiter already runs for this state dir. */
export function waiterRunning(stateDir: string): boolean {
  try {
    const pid = Number(readFileSync(waiterLock(stateDir), "utf8").trim());
    return pid > 0 && pidAlive(pid);
  } catch {
    return false;
  }
}

const say = (s: string) => console.log(`[live-wait ${new Date().toISOString()}] ${s}`);

async function run(cmd: string[], cwd: string): Promise<{ code: number; out: string }> {
  const p = Bun.spawn(cmd, { cwd, stdout: "pipe", stderr: "pipe", env: process.env });
  const [a, b] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
  const code = await p.exited;
  return { code, out: (a + b).trim() };
}

/** The waiter: block until Jon's game runs, prove the waiting client code live there, queue it for land. */
export async function waiter(root: string, stateDir: string): Promise<number> {
  if (waiterRunning(stateDir)) return 0;
  mkdirSync(stateDir, { recursive: true });
  writeFileSync(waiterLock(stateDir), String(process.pid));
  try {
    while (readWaiting(stateDir).length) {
      const waiting = readWaiting(stateDir);
      say(`${waiting.length} client commit(s) wait for Jon's game: ${waiting.map((w) => w.sha.slice(0, 10)).join(", ")}`);
      // `presence watch` blocks until the state is reached (its own interval); OPENARK_PRESENCE_CMD stubs it in tests.
      const presence = (process.env.OPENARK_PRESENCE_CMD ?? "presence watch ark --exclude-path openark-accept --until active").split(" ");
      const seen = await run(presence, root);
      if (seen.code !== 0) {
        say(`presence watch exited ${seen.code}: ${seen.out.slice(-300)}; waiting stops (land starts a new waiter next time)`);
        return 1;
      }
      const tmp = mkdtempSync(join(tmpdir(), "openark-live-"));
      const git = gitIn(root);
      const wt = join(tmp, "wt");
      try {
        git(["fetch", "-q", "origin", "main"]);
        const add = git(["worktree", "add", "-q", "--detach", wt, "origin/main"]);
        if (add.code !== 0) throw new Error(`worktree add: ${add.out}`);
        const pick = gitIn(wt);
        for (const w of waiting) {
          const r = pick(["merge", "--ff-only", "-q", w.sha]);
          if (r.code !== 0) {
            const range = pick(["rev-list", "--reverse", "--no-merges", "--right-only", "--cherry-pick", `HEAD...${w.sha}`]).out.split("\n").filter(Boolean);
            const cp = pick(["-c", "user.name=openark-land", "-c", "user.email=land@openark", "cherry-pick", ...range]);
            if (cp.code !== 0) throw new Error(`${w.sha.slice(0, 10)} does not stack on origin/main: ${cp.out.slice(-300)}`);
          }
        }
        const key = clientKey(wt);
        say(`Jon's game is up; live swap of client ${key} from ${wt}`);
        const dev = (process.env.OPENARK_DEV_CMD ?? `${process.execPath} tools/openark.ts dev`).split(" ");
        const r = await run(dev, wt);
        const live = findProof(proofFile(root), key);
        if (!live) {
          const why = `live swap did not go live (openark dev exit ${r.code}): ${r.out.split("\n").slice(-4).join(" ").slice(0, 300)}`;
          say(why);
          writeWaiting(stateDir, readWaiting(stateDir).map((w) => (waiting.some((x) => x.sha === w.sha) ? { ...w, lastTry: why } : w)));
          return 1;
        }
        say(`live at ${live.at} (${live.version}); queueing ${waiting.length} commit(s) for land`);
        const q = await run([process.execPath, join(root, "tools", "land.ts"), "--queue", ...waiting.map((w) => w.sha)], root);
        say(q.out.split("\n").slice(-3).join(" | "));
        if (q.code !== 0) throw new Error(`live, but land --queue exited ${q.code}: ${q.out.slice(-300)}`);
        writeWaiting(stateDir, readWaiting(stateDir).filter((w) => !waiting.some((x) => x.sha === w.sha)));
      } catch (e) {
        say(`not landed: ${(e as Error).message}`);
        writeWaiting(stateDir, readWaiting(stateDir).map((w) => (waiting.some((x) => x.sha === w.sha) ? { ...w, lastTry: (e as Error).message.slice(0, 300) } : w)));
        return 1;
      } finally {
        git(["worktree", "remove", "--force", wt]);
        rmSync(tmp, { recursive: true, force: true });
      }
    }
    return 0;
  } finally {
    rmSync(waiterLock(stateDir), { force: true });
  }
}

if (import.meta.main) {
  const { primaryCheckoutRoot } = await import("../land-queue.ts");
  const root = primaryCheckoutRoot(resolve(import.meta.dir, "..", ".."));
  const stateDir = process.env.OPENARK_LAND_STATE_DIR ? resolve(process.env.OPENARK_LAND_STATE_DIR) : join(root, "target");
  if (process.argv[2] === "status") {
    const list = readWaiting(stateDir);
    if (!list.length) console.log("no client commits wait for a live game");
    for (const w of list) console.log(`${w.sha.slice(0, 10)} since ${w.heldAt} (${w.files.length} client file(s): ${w.files.slice(0, 3).join(", ")})${w.lastTry ? `; last try: ${w.lastTry}` : ""}  ${w.by ?? ""}`);
    console.log(waiterRunning(stateDir) ? "waiter: running (blocks on presence until Jon's game is up)" : "waiter: not running");
    process.exit(0);
  }
  process.exit(await waiter(root, stateDir));
}


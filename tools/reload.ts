#!/usr/bin/env bun
// openark reload: the one way a change reaches Jon's running game and his map, once it has landed.
//
//   openark reload [--since <sha>] [--quiet-s <s>] [--dry-run]   reload what landed on origin/main (land starts this after a push)
//   openark reload status [<sha>...] [--json]                    per commit: live at, first used in game at, errors seen
//   openark reload watch                                         (background) follow the game and server logs for real use
//   openark reload audit [--json]                                exit 1 when Jon's game or a map took a build outside this pipeline
//
// Jon, Dec 20: "why does the dev loop and the workflow not know that its working perfectly in game, and ideally thats
// what a end of a session thing does no? like commit and then this happen". About eight workers each hot-reloaded into his
// game and The Island mid-task: one lag spike per worker, one worker's uncommitted build replaced another's, and nobody
// learned whether the change worked in play. So workers verify offline (`openark mod`, tests, testmaps), land, and this
// pipeline does the rest, one run at a time:
//   batch    waits until no land is running and the last land ended --quiet-s ago (default 60 s), so changes landing
//            close together go in as one reload; a run that ends with newer commits on origin/main goes again
//   build    a clean detached tree at origin/main (target/reload-tree): only committed, landed code, never a worktree's
//   plan     client leg when the commits touch the payload's inputs, server leg (`--server all`, so an empty map is the
//            canary) when they touch arkfix/livemods. Who is online never holds a leg back: a reload is seamless for every
//            player or it is a bug in the reload path (Jon, Dec 21)
//   reload   tools/dev.ts in that tree with OPENARK_RELOAD_RUN set (dev.ts refuses Jon's game and the maps without it)
//   announce <Win64>/ark-payload/reload-notice.json: which side, which feature, the commit's `Users see:` line (else its
//            subject), live or failed. The payload shows it on Jon's HUD (hud/reload_notice.rs)
//   record   target/reload-events.jsonl, one line per commit and event: live / failed / used / error
//   watch    a background `reload watch` follows ark-render.log and the server logs. A commit names what real use looks
//            like with a trailer `In-game: client: <regex>` or `In-game: server: <regex>`; the first matching line is its
//            `used` event. Errors (panics, failed hooks, rollbacks, crash files) after a reload are `error` events.
import { appendFileSync, closeSync, existsSync, type FSWatcher, mkdirSync, openSync, readFileSync, readdirSync, readSync, renameSync, rmSync, statSync, watch, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { HOT_CLIENT } from "./gate/real-use.ts";
import { type LandEvent, pidAlive, readLock, releaseLock, takeLock } from "./land-lock.ts";
import { primaryCheckoutRoot, spawnDetached } from "./land-queue.ts";

// ---------- pure helpers (tools/reload.test.ts) ----------

/** Inputs of the server libraries `openark dev --server` hot-swaps (arkfix + livemods and their path deps). */
export const HOT_SERVER = [
  "ark-render/crates/arkfix/",
  "ark-render/crates/livemods/",
  "ark-render/crates/arkhook/",
  "ark-render/crates/ark-net-fast/",
  "games/evolved/ark-server-abi/",
  "helpers/ark-contracts/",
  "helpers/ark-metrics/",
  "helpers/ark-modkit/",
  "helpers/game-toolkit/",
  "ark-render/Cargo.toml",
  "ark-render/Cargo.lock",
];

const under = (file: string, prefix: string) => (prefix.endsWith("/") ? file.startsWith(prefix) : file === prefix);

export interface Commit {
  sha: string;
  subject: string;
  body: string;
  files: string[];
}

export type Side = "client" | "server";

export function sidesOf(files: string[]): Side[] {
  const s: Side[] = [];
  if (files.some((f) => HOT_CLIENT.some((p) => under(f, p)) && !f.startsWith("tools/"))) s.push("client");
  if (files.some((f) => HOT_SERVER.some((p) => under(f, p)))) s.push("server");
  return s;
}

/** The commit's `Users see:` line (first sentence), else its subject without the `feature:` prefix. */
export function whatsNew(c: Pick<Commit, "subject" | "body">): string {
  const m = /^Users see:[ \t]*(\S.*)$/im.exec(c.body);
  const raw = m ? m[1]!.trim() : c.subject.replace(/^[\w./ -]+?(\([^)]*\))?:\s*/, "");
  const first = raw.split(/(?<=[.!?])\s+/)[0]!.replace(/\.$/, "");
  const s = first.charAt(0).toUpperCase() + first.slice(1);
  return s.length > 110 ? `${s.slice(0, 107).trimEnd()}...` : s;
}

/** The feature a commit changes: its subject's `feature:` / `feature(scope):` prefix, else the first changed crate or module. */
export function featureOf(c: Pick<Commit, "subject" | "files">): string {
  const m = /^([\w./-]+)(?:\(([^)]*)\))?:\s/.exec(c.subject);
  if (m) return (m[1] === "fix" || m[1] === "feat") && m[2] ? m[2] : m[1]!;
  for (const f of c.files) {
    const mod = /^ark-render\/crates\/ark-render\/src\/([\w-]+)/.exec(f) ?? /^ark-render\/crates\/([\w-]+)/.exec(f);
    if (mod) return mod[1]!.replace(/\.rs$/, "");
  }
  return "update";
}

export interface UseSignal { side: Side; re: string }

/** `In-game: client: <regex>` / `In-game: server: <regex>` trailers: the log line that shows the change was used in play. */
export function useSignals(body: string): UseSignal[] {
  const out: UseSignal[] = [];
  for (const m of body.matchAll(/^In-game:[ \t]*(client|server):[ \t]*(\S.*)$/gim)) {
    try {
      new RegExp(m[2]!.trim(), "i");
      out.push({ side: m[1]!.toLowerCase() as Side, re: m[2]!.trim() });
    } catch {}
  }
  return out;
}

export interface NoticeItem { side: Side; feature: string; what: string; sha: string; state: "live" | "failed" | "waiting" }
export interface Notice { id: string; at: string; items: NoticeItem[] }

/** One notice line per commit and side that changed, newest last; at most `max` (the rest summarized by the payload). */
export function noticeItems(commits: Commit[], state: Record<Side, NoticeItem["state"] | undefined>, max = 6): NoticeItem[] {
  const items: NoticeItem[] = [];
  for (const c of commits) {
    for (const side of sidesOf(c.files)) {
      const st = state[side];
      if (st) items.push({ side, feature: featureOf(c), what: whatsNew(c), sha: c.sha.slice(0, 8), state: st });
    }
  }
  return items.slice(-max);
}

/** Wait reason before a batch may start, or null when it may: a land is running, or the last land ended under quietS ago. */
export function batchWait(lockHeld: boolean, lastLandEndMs: number | null, nowMs: number, quietS: number): string | null {
  if (lockHeld) return "a land is running; its commits join this reload";
  if (lastLandEndMs !== null && nowMs - lastLandEndMs < quietS * 1000) {
    return `last land ended ${Math.round((nowMs - lastLandEndMs) / 1000)} s ago; waiting ${quietS} s of quiet so close landings go in together`;
  }
  return null;
}

export interface PlayerLine { map: string; name: string; folder: string | null }

/** `openark server players` output -> one entry per player, with the map heading it sits under. */
export function parsePlayers(out: string): PlayerLine[] {
  const res: PlayerLine[] = [];
  let map = "";
  for (const line of out.split(/\r?\n/)) {
    const h = /^(\S.*?) \((\d+)\)\s*$/.exec(line);
    if (h) {
      map = h[1]!;
      continue;
    }
    const p = /^\s{2,}(.+?)\s{2,}(\d{17})\s+(\S+)(?:\s+(.+))?$/.exec(line);
    if (p && map) res.push({ map, name: p[1]!.trim(), folder: p[4]?.trim() ?? null });
  }
  return res;
}

/** Players who are not Jon (Jon = the player whose game folder is this PC's Tiny). */
export function otherPlayers(players: PlayerLine[], jonWin64: string): PlayerLine[] {
  const norm = (s: string) => s.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
  return players.filter((p) => !p.folder || norm(p.folder) !== norm(jonWin64));
}

export interface LegPlan { client: boolean; server: boolean; held?: string }

/**
 * Which legs this reload runs. Who is online never holds one back (Jon, Dec 21: "the idea of the project is seamless for
 * all users this is core feature"): a server reload has to be seamless for every connected player, and a path that is
 * not is a bug to fix there (tools/reload.test.ts fails if this ever gates on players again).
 */
export function planLegs(clientCommits: number, serverCommits: number, _players: PlayerLine[] | string, _jonWin64: string): LegPlan {
  return { client: clientCommits > 0, server: serverCommits > 0 };
}

export interface LegResult { event: "live" | "failed" | "deferred"; why: string; /** The side counts as reloaded (state moves on). */ done: boolean }

/**
 * One side's outcome from dev.ts's rows. Jon's game being closed is not a failure and never blocks anything: dev.ts
 * stages the signed build into Tiny ("ARK not running here: ... loads at next launch"), so his next launch loads it.
 * That is recorded as `deferred` and the side moves on; `reload watch` then sees it used in play.
 */
export function legResult(side: Side, rows: { target: string; state: string; reason: string }[], devCode: number, log: string): LegResult {
  const mine = rows.filter((r) => r.target.startsWith(side));
  if (!mine.length) return { event: "failed", why: `no ${side} result (dev exit ${devCode}, ${log})`, done: false };
  const closed = (r: { state: string; reason: string }) => side === "client" && r.state === "restart-needed" && /ARK not running here/.test(r.reason);
  const bad = mine.filter((r) => r.state !== "live" && !closed(r));
  if (bad.length) return { event: "failed", why: bad.map((r) => `${r.target} ${r.state}: ${r.reason}`).join("; ").slice(0, 400), done: false };
  if (mine.some(closed)) return { event: "deferred", why: `Jon's game is closed: staged in Tiny, it loads at his next launch (${mine.map((r) => r.reason).join("; ")})`.slice(0, 400), done: true };
  return { event: "live", why: mine.map((r) => `${r.target}: ${r.reason}`).join("; ").slice(0, 400), done: true };
}

/** Client log lines after a reload that mean it is not healthy. */
export const CLIENT_ERROR = /panic at |hook failed|symbols? missing|hot-swap to v\d+ FAILED|payload_rollback|rolling back|\[ERROR\]/i;
/** Server log lines that mean a map is not healthy. */
export const SERVER_ERROR = /Fatal error|panicked at|Segmentation fault|Assertion failed|PROMOTE HALTED|rolled back/i;

export type ReloadEvent =
  | { event: "live" | "failed"; run: string; sha: string; subject: string; side: Side; at: string; why?: string; signals?: UseSignal[] }
  | { event: "used"; run: string; sha: string; side: Side; at: string; line: string }
  | { event: "error"; run: string; side: Side; at: string; line: string; shas: string[] }
  | { event: "deferred"; run: string; sha: string; side: Side; at: string; why: string };

/** Per commit: its newest live/failed, first use, and errors from runs that put it live. */
export function commitStatus(events: ReloadEvent[], sha: string) {
  const mine = events.filter((e) => ("sha" in e && sha.startsWith(e.sha.slice(0, Math.min(sha.length, e.sha.length)))) || (e.event === "error" && e.shas.some((s) => s.startsWith(sha) || sha.startsWith(s))));
  const live = mine.filter((e) => e.event === "live" || e.event === "failed" || e.event === "deferred");
  return {
    reloads: live.map((e) => ({ side: e.side, event: e.event, at: e.at, ...("why" in e && e.why ? { why: e.why } : {}) })),
    used: mine.filter((e) => e.event === "used").map((e) => ({ side: e.side, at: e.at, line: (e as { line: string }).line })),
    errors: mine.filter((e) => e.event === "error").map((e) => ({ side: e.side, at: e.at, line: (e as { line: string }).line })),
  };
}

/** Commits that went live with a use signal and have not been seen used yet, within `maxAgeMs`. */
export function pendingUse(events: ReloadEvent[], nowMs: number, maxAgeMs: number): { sha: string; side: Side; re: RegExp; liveAt: number }[] {
  const used = new Set(events.filter((e) => e.event === "used").map((e) => `${(e as { sha: string }).sha}:${e.side}`));
  const out = new Map<string, { sha: string; side: Side; re: RegExp; liveAt: number }>();
  for (const e of events) {
    if (e.event !== "live" || !e.signals?.length) continue;
    const at = Date.parse(e.at);
    if (nowMs - at > maxAgeMs) continue;
    for (const s of e.signals) {
      if (s.side !== e.side || used.has(`${e.sha}:${s.side}`)) continue;
      out.set(`${e.sha}:${s.side}`, { sha: e.sha, side: s.side, re: new RegExp(s.re, "i"), liveAt: at });
    }
  }
  return [...out.values()];
}

/** dev.ts manifest notes the pipeline writes (`land <sha>`); anything else staged into Jon's game is out of pipeline. */
export const pipelineNote = (sha: string) => `land ${sha.slice(0, 10)}`;

export interface AuditInput {
  cutoverMs: number;
  manifests: { file: string; note: string; mtimeMs: number }[];
  promotes: { at: string; by: string; map: string; what: string }[];
}

/** Every reload into Jon's game or a map since the cutover that did not come from this pipeline. */
export function auditViolations(a: AuditInput): string[] {
  const v: string[] = [];
  for (const m of a.manifests) {
    if (m.mtimeMs >= a.cutoverMs && !m.note.startsWith("land ") && m.note.startsWith("dev ")) {
      v.push(`client: ${m.file} staged "${m.note}" at ${new Date(m.mtimeMs).toISOString()} outside openark reload`);
    }
  }
  for (const p of a.promotes) {
    const t = Date.parse(p.at);
    if (Number.isFinite(t) && t >= a.cutoverMs && /^dev:/.test(p.by)) v.push(`server: ${p.map} took ${p.what} from ${p.by} at ${p.at} outside openark reload`);
  }
  return v;
}

/** `openark server gate log` rows: `20261221-025011  dev:95d7d613 TheIsland  fda14665ba3a canary_ok  promote livemods ...`. */
export function parseGateLog(out: string): { at: string; by: string; map: string; what: string }[] {
  const rows: { at: string; by: string; map: string; what: string }[] = [];
  for (const line of out.split(/\r?\n/)) {
    // by and map are separated by one space (`dev:95d7d613 TheIsland`, `openark server (PC) TheIsland`): map is the last word.
    const m = /^(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})\s+(.+?)\s+(\S+)\s+([0-9a-f]{12})\s+(\S+)\s+(.*)$/.exec(line);
    if (!m) continue;
    rows.push({ at: `${m[1]}-${m[2]}-${m[3]}T${m[4]}:${m[5]}:${m[6]}Z`, by: m[7]!, map: m[8]!, what: `${m[10]} ${m[11]}`.slice(0, 120) });
  }
  return rows;
}

// ---------- side effects ----------

const root = primaryCheckoutRoot(resolve(import.meta.dir, ".."));
const stateDir = process.env.OPENARK_RELOAD_STATE_DIR ? resolve(process.env.OPENARK_RELOAD_STATE_DIR) : join(root, "target");
const files = {
  lock: join(stateDir, "reload.lock"),
  again: join(stateDir, "reload-again"),
  state: join(stateDir, "reload-state.json"),
  events: join(stateDir, "reload-events.jsonl"),
  watchLock: join(stateDir, "reload-watch.lock"),
  logs: join(stateDir, "reload"),
  landLock: join(stateDir, "land.lock"),
  landRuns: join(stateDir, "land-runs.jsonl"),
  tree: join(root, "target", "reload-tree"),
};
const bun = process.execPath;
const t0 = performance.now();
const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`);

interface ReloadState { cutover?: string; client?: { sha: string; at: string }; server?: { sha: string; at: string } }

function readState(): ReloadState {
  try {
    return JSON.parse(readFileSync(files.state, "utf8")) as ReloadState;
  } catch {
    return {};
  }
}
function writeState(s: ReloadState) {
  mkdirSync(stateDir, { recursive: true });
  writeFileSync(files.state, `${JSON.stringify(s, null, 2)}\n`);
}
export function readEvents(file = files.events): ReloadEvent[] {
  if (!existsSync(file)) return [];
  return readFileSync(file, "utf8").split(/\r?\n/).flatMap((l) => {
    if (!l.trim()) return [];
    try {
      return [JSON.parse(l) as ReloadEvent];
    } catch {
      return [];
    }
  });
}
function record(e: ReloadEvent) {
  mkdirSync(stateDir, { recursive: true });
  appendFileSync(files.events, `${JSON.stringify(e)}\n`);
}

function git(args: string[], cwd = root): string {
  const p = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${p.stderr.toString().trim()}`);
  return p.stdout.toString().trim();
}

function commitsIn(from: string, to: string): Commit[] {
  const raw = git(["log", "--reverse", "--format=%H%x00%s%x00%B%x01", `${from}..${to}`]);
  return raw.split("\x01").map((s) => s.trim()).filter(Boolean).map((s) => {
    const [sha, subject, body] = s.split("\x00") as [string, string, string];
    const files = git(["show", "--name-only", "--format=", sha]).split(/\r?\n/).filter(Boolean);
    return { sha, subject, body: body ?? "", files };
  });
}

function tinyWin64(): string {
  let dir: string | undefined;
  try {
    dir = JSON.parse(readFileSync(join(process.env.LOCALAPPDATA ?? "", "OpenARK", "tiny-folder.json"), "utf8")) as string;
  } catch {}
  dir ??= "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK (Stream)";
  return join(dir, "ShooterGame", "Binaries", "Win64");
}

function lastLandEndMs(): number | null {
  if (!existsSync(files.landRuns)) return null;
  const lines = readFileSync(files.landRuns, "utf8").trim().split(/\r?\n/).slice(-200);
  for (let i = lines.length - 1; i >= 0; i--) {
    try {
      const e = JSON.parse(lines[i]!) as LandEvent;
      if (e.event === "result") return Date.parse(e.at);
    } catch {}
  }
  return null;
}

/**
 * Resolves on the first change to any of `paths` (fs.watch) or at `ms`, whichever comes first. The deadline is itself
 * the event when one is known (the end of a quiet window, the next remote log read).
 */
function changeOrDeadline(paths: string[], ms: number): Promise<void> {
  return new Promise((done) => {
    const ws: FSWatcher[] = [];
    const finish = () => {
      clearTimeout(timer);
      for (const w of ws) w.close();
      done();
    };
    const timer = setTimeout(finish, Math.max(0, ms));
    for (const p of paths) {
      try {
        if (existsSync(p)) ws.push(watch(p, finish));
      } catch {}
    }
  });
}

async function waitForQuiet(quietS: number, dryRun: boolean) {
  const start = Date.now();
  let said = "";
  for (;;) {
    const held = readLock(files.landLock);
    const running = !!held && pidAlive(held.pid);
    const lastEnd = lastLandEndMs();
    const why = batchWait(running, lastEnd, Date.now(), quietS);
    if (!why || dryRun) return;
    if (Date.now() - start > 30 * 60_000) {
      say(`batch: still waiting after 30 min (${why}); reloading what is on origin/main now`);
      return;
    }
    if (why !== said) say(`batch: ${why}`);
    said = why;
    // A running land ends with its result line and lock removal (state dir changes); a quiet window ends at its deadline.
    // The 60 s cap covers a land process that dies without either.
    const untilQuiet = running || lastEnd === null ? 60_000 : lastEnd + quietS * 1000 - Date.now() + 50;
    await changeOrDeadline([stateDir], untilQuiet);
  }
}

/** A clean detached checkout of `sha` that only ever holds landed code (cargo keeps its target/ between runs). */
function prepareTree(sha: string) {
  if (!existsSync(join(files.tree, ".git"))) {
    git(["worktree", "add", "-q", "--detach", files.tree, sha]);
    const p = Bun.spawnSync([bun, "tools/openark.ts", "setup-worktree"], { cwd: files.tree, stdout: "pipe", stderr: "pipe" });
    if (p.exitCode !== 0) say(`  setup-worktree: ${(p.stdout.toString() + p.stderr.toString()).trim().split("\n").slice(-3).join(" | ")}`);
  } else {
    git(["reset", "-q", "--hard"], files.tree);
    git(["clean", "-qfd", "-e", "target/"], files.tree);
    git(["checkout", "-q", "--detach", sha], files.tree);
  }
  // Share the primary checkout's release build cache (deps, fingerprints): a cold payload build in a fresh tree took
  // ~22 min on Jon's PC while he played. Only target/release is linked (target/ holds this tree itself).
  const rel = join(files.tree, "target", "release");
  if (!existsSync(rel)) {
    mkdirSync(join(files.tree, "target"), { recursive: true });
    const p = Bun.spawnSync(["cmd", "/c", "mklink", "/J", rel, join(root, "target", "release")], { stdout: "pipe", stderr: "pipe" });
    if (p.exitCode !== 0) say(`  could not link the release build cache: ${(p.stdout.toString() + p.stderr.toString()).trim()}`);
  }
  // Without linked node_modules bun auto-installs on import, which stalled dev.ts for ~6 min in a fresh tree (Dec 21).
  for (const dir of [files.tree, join(files.tree, "ark-render")]) {
    const p = Bun.spawnSync([bun, "install", "--frozen-lockfile"], { cwd: dir, stdout: "pipe", stderr: "pipe", timeout: 300_000 });
    if (p.exitCode !== 0) throw new Error(`bun install in ${dir}: ${(p.stdout.toString() + p.stderr.toString()).trim().slice(-300)}`);
  }
}

function serverPlayers(): PlayerLine[] | string {
  const p = Bun.spawnSync([bun, "tools/openark.ts", "server", "players"], { cwd: root, stdout: "pipe", stderr: "pipe", timeout: 90_000 });
  if (p.exitCode !== 0) return `openark server players failed: ${(p.stdout.toString() + p.stderr.toString()).trim().slice(-200)}`;
  return parsePlayers(p.stdout.toString());
}

type Row = import("../ark-render/tools/vps/live.ts").LiveRow;

async function runDev(sha: string, run: string, legs: { client: boolean; server: boolean }, dryRun: boolean, onClientLive: () => void): Promise<{ rows: Row[]; log: string; code: number }> {
  mkdirSync(files.logs, { recursive: true });
  const log = join(files.logs, `${run}.dev.log`);
  const rowsFile = join(files.logs, `${run}.rows.json`);
  const args = [bun, "tools/dev.ts", ...(legs.client ? [] : ["--no-client"]), ...(legs.server ? ["--server", "all"] : []), ...(dryRun ? ["--dry-run"] : [])];
  say(`reload: ${args.slice(1).join(" ")} in ${files.tree} (output ${log})`);
  const p = Bun.spawn(args, {
    cwd: files.tree,
    stdout: "pipe",
    stderr: "pipe",
    env: { ...process.env, OPENARK_RELOAD_RUN: run, OPENARK_RELOAD_NOTE: pipelineNote(sha), OPENARK_DEV_ROWS: rowsFile },
  });
  const out: string[] = [];
  const pump = async (s: ReadableStream<Uint8Array>) => {
    const dec = new TextDecoder();
    for await (const chunk of s) {
      const t = dec.decode(chunk);
      out.push(t);
      appendFileSync(log, t);
      for (const l of t.split(/\r?\n/)) {
        if (/LIVE:|FAILED|failed|restart-needed|pending|live in gen|saved world/.test(l)) say(`  ${l.trim()}`);
        // dev.ts says LIVE the moment the swap is done; it then settles 15 s. The card shouldn't wait for that.
        if (/^\[\s*[\d.]+s\]\s+LIVE: /.test(l)) onClientLive();
      }
    }
  };
  await Promise.all([pump(p.stdout), pump(p.stderr)]);
  const code = await p.exited;
  let rows: Row[] = [];
  try {
    rows = JSON.parse(readFileSync(rowsFile, "utf8")) as Row[];
  } catch {}
  return { rows, log, code };
}

function writeNotice(win64: string, n: Notice) {
  const dir = join(win64, "ark-payload");
  if (!existsSync(dir)) return;
  const tmp = join(dir, "reload-notice.json.tmp");
  writeFileSync(tmp, `${JSON.stringify(n)}\n`);
  // rename over: the payload's watcher never sees a half-written notice
  renameSync(tmp, join(dir, "reload-notice.json"));
}

function ensureWatcher() {
  const held = readLock(files.watchLock);
  if (held && pidAlive(held.pid)) return `watcher already running (pid ${held.pid})`;
  const pid = spawnDetached([bun, join(root, "tools", "reload.ts"), "watch"], root, join(files.logs, "watch.log"));
  return `watcher started (pid ${pid}, log ${join(files.logs, "watch.log")})`;
}

async function reloadOnce(opts: { since?: string; quietS: number; dryRun: boolean }): Promise<boolean> {
  const run = new Date().toISOString().replace(/[:.]/g, "-");
  await waitForQuiet(opts.quietS, opts.dryRun);
  git(["fetch", "-q", "origin", "main"]);
  const target = git(["rev-parse", "origin/main"]);
  const st = readState();
  const base = (side: Side) => opts.since ?? st[side]?.sha;
  const fromClient = base("client");
  const fromServer = base("server");
  if (!fromClient && !fromServer) {
    throw new Error("first run: pass --since <sha> (the last commit already in Jon's game and maps); later runs continue from target/reload-state.json");
  }
  const range = (side: Side) => {
    const f = base(side);
    if (!f) return [] as Commit[];
    try {
      return commitsIn(f, target).filter((c) => sidesOf(c.files).includes(side));
    } catch (e) {
      throw new Error(`cannot list ${f.slice(0, 10)}..${target.slice(0, 10)}: ${(e as Error).message}`);
    }
  };
  const clientCommits = range("client");
  const serverCommits = range("server");
  say(`reload ${run}: origin/main ${target.slice(0, 10)}; client ${clientCommits.length} commit(s) since ${fromClient?.slice(0, 10) ?? "-"}, server ${serverCommits.length} since ${fromServer?.slice(0, 10) ?? "-"}`);
  const bySha = new Map([...clientCommits, ...serverCommits].map((c) => [c.sha, c]));
  for (const c of bySha.values()) say(`  ${c.sha.slice(0, 10)} [${sidesOf(c.files).join("+")}] ${c.subject}`);
  const now = () => new Date().toISOString();
  if (!clientCommits.length && !serverCommits.length) {
    if (!opts.dryRun) writeState({ ...st, cutover: st.cutover ?? now(), client: { sha: target, at: now() }, server: { sha: target, at: now() } });
    say("nothing that runs in the game or on a map changed: nothing to reload");
    return false;
  }

  const win64 = tinyWin64();
  const players = serverCommits.length ? serverPlayers() : [];
  const plan = planLegs(clientCommits.length, serverCommits.length, players, win64);
  if (typeof players === "string") say(`(who is online: ${players})`);
  else if (players.length) say(`online now: ${players.map((p) => `${p.name} (${p.map})`).join(", ")}`);
  if (plan.held) {
    say(`server leg held: ${plan.held}`);
    for (const c of serverCommits) if (!opts.dryRun) record({ event: "deferred", run, sha: c.sha, side: "server", at: now(), why: plan.held });
  }
  const legs = { client: plan.client, server: plan.server };
  if (!legs.client && !legs.server) return false;

  prepareTree(target);
  if (!opts.dryRun) {
    const pending = [...new Map([...clientCommits, ...(legs.server ? serverCommits : [])].map((c) => [c.sha, c])).values()];
    writeNotice(win64, { id: run, at: now(), items: noticeItems(pending, { client: legs.client ? "waiting" : undefined, server: legs.server ? "waiting" : undefined }) });
  }
  const changed = [...new Map([...clientCommits, ...(legs.server ? serverCommits : [])].map((c) => [c.sha, c])).values()];
  const dev = await runDev(target, run, legs, opts.dryRun, () => {
    if (!opts.dryRun) writeNotice(win64, { id: run, at: now(), items: noticeItems(changed, { client: "live", server: legs.server ? "waiting" : undefined }) });
  });
  const sideState = (side: Side): LegResult | undefined => (legs[side] ? legResult(side, dev.rows, dev.code, dev.log) : undefined);
  const client = sideState("client");
  const server = sideState("server");
  if (opts.dryRun) {
    for (const r of dev.rows) say(`  dry run: ${r.target} ${r.state}: ${r.reason}`);
    return false;
  }
  const at = now();
  for (const [side, res, list] of [["client", client, clientCommits], ["server", server, serverCommits]] as const) {
    if (!res) continue;
    for (const c of list) {
      const signals = useSignals(c.body).filter((s) => s.side === side);
      if (res.event === "deferred") record({ event: "deferred", run, sha: c.sha, side, at, why: res.why });
      else record({ event: res.event, run, sha: c.sha, subject: c.subject.slice(0, 160), side, at, ...(res.event === "live" ? {} : { why: res.why }), ...(signals.length ? { signals } : {}) });
    }
    say(`${side}: ${res.event.toUpperCase()} (${res.why})`);
  }
  const shown = noticeItems(changed, {
    client: client ? (client.event === "live" ? "live" : client.event === "deferred" ? "waiting" : "failed") : undefined,
    server: server ? (server.event === "live" ? "live" : "failed") : undefined,
  });
  writeNotice(win64, { id: run, at, items: shown });
  say(`notice on Jon's HUD: ${shown.map((i) => `[${i.side}] ${i.feature}: ${i.what} (${i.state})`).join(" | ")}`);
  // A side moves on when it went live or had nothing to reload; a failed or deferred side is retried next run.
  const next: ReloadState = { ...readState(), cutover: st.cutover ?? at };
  if (client?.done || !clientCommits.length) next.client = { sha: target, at };
  if (server?.done || !serverCommits.length) next.server = { sha: target, at };
  writeState(next);
  say(ensureWatcher());
  return true;
}

// ---------- watch ----------

function readFrom(path: string, from: number, maxBytes = 4 << 20): { text: string; end: number } {
  if (!existsSync(path)) return { text: "", end: 0 };
  const size = statSync(path).size;
  const start = from > size ? 0 : from; // the log was rotated (game restarted)
  const len = Math.min(size - start, maxBytes);
  if (len <= 0) return { text: "", end: size };
  const buf = Buffer.alloc(len);
  const fd = openSync(path, "r");
  try {
    readSync(fd, buf, 0, len, start);
  } finally {
    closeSync(fd);
  }
  return { text: buf.toString("utf8"), end: start + len };
}

async function watchUse() {
  const lock = takeLock(files.watchLock, { pid: process.pid, run: "watch", at: new Date().toISOString() });
  if (!lock.ok) {
    console.log(`reload watch: ${lock.why}`);
    return;
  }
  process.on("exit", () => releaseLock(files.watchLock));
  const win64 = tinyWin64();
  const clientLog = join(win64, "ark-render.log");
  let off = existsSync(clientLog) ? statSync(clientLog).size : 0;
  const seenServer = new Set<string>();
  const errorsSaid = new Set<string>();
  let lastServerPoll = 0;
  let idleSince = Date.now();
  say(`reload watch: following ${clientLog} and the server logs for real use and errors`);
  for (;;) {
    const events = readEvents();
    const pending = pendingUse(events, Date.now(), 24 * 3600_000);
    const recentLive = events.filter((e) => (e.event === "live") && Date.now() - Date.parse(e.at) < 3600_000) as Extract<ReloadEvent, { subject: string }>[];
    if (!pending.length && !recentLive.length) {
      if (Date.now() - idleSince > 30 * 60_000) return say("reload watch: nothing pending for 30 min; exiting");
    } else idleSince = Date.now();
    const run = recentLive.at(-1)?.run ?? "watch";

    const { text, end } = readFrom(clientLog, off);
    off = end;
    const clientLines = text.split(/\r?\n/).filter(Boolean);
    for (const p of pending.filter((x) => x.side === "client")) {
      const hit = clientLines.find((l) => p.re.test(l));
      if (hit) {
        record({ event: "used", run, sha: p.sha, side: "client", at: new Date().toISOString(), line: hit.slice(0, 300) });
        say(`USED in game: ${p.sha.slice(0, 10)} (client): ${hit.slice(0, 160)}`);
      }
    }
    const liveClient = recentLive.filter((e) => e.side === "client");
    for (const l of clientLines.filter((x) => CLIENT_ERROR.test(x)).slice(0, 3)) {
      if (!liveClient.length || errorsSaid.has(l)) continue;
      errorsSaid.add(l);
      record({ event: "error", run, side: "client", at: new Date().toISOString(), line: l.slice(0, 300), shas: [...new Set(liveClient.map((e) => e.sha))] });
      say(`ERROR after reload (client): ${l.slice(0, 200)}`);
    }

    const serverPending = pending.filter((x) => x.side === "server");
    const liveServer = recentLive.filter((e) => e.side === "server");
    if ((serverPending.length || liveServer.length) && Date.now() - lastServerPoll > 30_000) {
      lastServerPoll = Date.now();
      const p = Bun.spawnSync([bun, "tools/openark.ts", "server", "logs", "--lines", "400"], { cwd: root, stdout: "pipe", stderr: "pipe", timeout: 90_000 });
      const lines = p.stdout.toString().split(/\r?\n/).filter((l) => l.trim() && !seenServer.has(l));
      const first = seenServer.size === 0;
      for (const l of lines) seenServer.add(l);
      // The first poll only sets the baseline: lines from before the reload are not use.
      if (!first) {
        for (const sp of serverPending) {
          const hit = lines.find((l) => sp.re.test(l));
          if (hit) {
            record({ event: "used", run, sha: sp.sha, side: "server", at: new Date().toISOString(), line: hit.slice(0, 300) });
            say(`USED in game: ${sp.sha.slice(0, 10)} (server): ${hit.slice(0, 160)}`);
          }
        }
        for (const l of lines.filter((x) => SERVER_ERROR.test(x)).slice(0, 3)) {
          if (!liveServer.length || errorsSaid.has(l)) continue;
          errorsSaid.add(l);
          record({ event: "error", run, side: "server", at: new Date().toISOString(), line: l.slice(0, 300), shas: [...new Set(liveServer.map((e) => e.sha))] });
          say(`ERROR after reload (server): ${l.slice(0, 200)}`);
        }
      }
    }
    // New game log lines or a new reload event wake this at once; otherwise the next map-log read is the deadline.
    await changeOrDeadline([clientLog, files.events], Math.max(1000, 30_000 - (Date.now() - lastServerPoll)));
  }
}

// ---------- status / audit ----------

function status(shas: string[], json: boolean) {
  const events = readEvents();
  const list = shas.length ? shas : [...new Set(events.filter((e) => "sha" in e).map((e) => (e as { sha: string }).sha))].slice(-15);
  const out = list.map((s) => {
    const full = (() => {
      try {
        return git(["rev-parse", s]);
      } catch {
        return s;
      }
    })();
    const subject = (events.find((e) => "sha" in e && e.sha === full && "subject" in e) as { subject?: string } | undefined)?.subject ?? "";
    return { sha: full, subject, ...commitStatus(events, full) };
  });
  if (json) return console.log(JSON.stringify(out, null, 2));
  if (!out.length) console.log(`no reloads recorded yet (${files.events}); land starts openark reload after each push`);
  for (const c of out) {
    console.log(`${c.sha.slice(0, 10)} ${c.subject}`);
    if (!c.reloads.length) console.log("    not reloaded yet (lands -> openark reload puts it in Jon's game)");
    for (const r of c.reloads) console.log(`    ${r.side.padEnd(6)} ${r.event.padEnd(8)} ${r.at}${"why" in r ? `  ${r.why}` : ""}`);
    for (const u of c.used) console.log(`    ${u.side.padEnd(6)} USED     ${u.at}  ${u.line.slice(0, 140)}`);
    for (const e of c.errors) console.log(`    ${e.side.padEnd(6)} ERROR    ${e.at}  ${e.line.slice(0, 140)}`);
    const st = c.reloads.at(-1);
    if (st?.event === "live" && !c.used.length) console.log("    not seen used in play yet" + (events.some((e) => e.event === "live" && e.sha === c.sha && e.signals?.length) ? " (watching)" : " (no `In-game:` trailer, so only errors are watched)"));
  }
}

function audit(json: boolean): number {
  const st = readState();
  if (!st.cutover) {
    console.log("reload audit: no pipeline reload has run yet (no cutover); nothing to audit");
    return 0;
  }
  const cutoverMs = Date.parse(st.cutover);
  const pdir = join(tinyWin64(), "ark-payload");
  const manifests = existsSync(pdir)
    ? readdirSync(pdir).filter((f) => /^payload-v\d+\.manifest\.json$/.test(f)).flatMap((f) => {
        try {
          const note = String((JSON.parse(readFileSync(join(pdir, f), "utf8")) as { note?: string }).note ?? "");
          return [{ file: join(pdir, f), note, mtimeMs: statSync(join(pdir, f)).mtimeMs }];
        } catch {
          return [];
        }
      })
    : [];
  const g = Bun.spawnSync([bun, "tools/openark.ts", "server", "gate", "log", "60"], { cwd: root, stdout: "pipe", stderr: "pipe", timeout: 90_000 });
  const promotes = g.exitCode === 0 ? parseGateLog(g.stdout.toString()) : [];
  const v = auditViolations({ cutoverMs, manifests, promotes });
  if (json) console.log(JSON.stringify({ cutover: st.cutover, violations: v, serverChecked: g.exitCode === 0 }));
  else {
    console.log(`reload audit since ${st.cutover}: ${v.length ? `${v.length} reload(s) outside the pipeline` : "every reload into Jon's game and the maps came from openark reload"}${g.exitCode === 0 ? "" : " (server gate log unreadable: client only)"}`);
    for (const x of v) console.log(`  ${x}`);
  }
  return v.length ? 1 : 0;
}

// ---------- main ----------

async function main() {
  const args = process.argv.slice(2);
  const opt = (f: string) => (args.indexOf(f) >= 0 ? args[args.indexOf(f) + 1] : undefined);
  const json = args.includes("--json");
  if (args.includes("-h") || args.includes("--help")) {
    console.log("usage: openark reload [--since <sha>] [--quiet-s <s>] [--dry-run] | status [<sha>...] [--json] | watch | audit [--json]");
    return;
  }
  if (args[0] === "status") return status(args.slice(1).filter((a) => !a.startsWith("--")), json);
  if (args[0] === "audit") process.exit(audit(json));
  if (args[0] === "watch") return watchUse();

  const dryRun = args.includes("--dry-run");
  const quietS = Number(opt("--quiet-s") ?? 60);
  const lock = takeLock(files.lock, { pid: process.pid, run: "reload", at: new Date().toISOString() });
  if (!lock.ok) {
    // One reload at a time: the running one goes again when it ends and sees this marker.
    writeFileSync(files.again, new Date().toISOString());
    console.log(`openark reload: one is running (${lock.why.replace(/another openark land/, "another reload")}); it takes what landed after it when it ends`);
    return;
  }
  process.on("exit", () => releaseLock(files.lock));
  let since = opt("--since");
  for (let round = 0; round < 5; round++) {
    rmSync(files.again, { force: true });
    git(["fetch", "-q", "origin", "main"]);
    const before = git(["rev-parse", "origin/main"]);
    await reloadOnce({ since, quietS, dryRun });
    since = undefined;
    if (dryRun) return;
    git(["fetch", "-q", "origin", "main"]);
    if (git(["rev-parse", "origin/main"]) === before && !existsSync(files.again)) return;
    say("more landed during this reload: reloading again");
  }
}

if (import.meta.main) {
  try {
    await main();
  } catch (e) {
    console.error(`openark reload: ${(e as Error).message}`);
    process.exit(1);
  }
}

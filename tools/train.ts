#!/usr/bin/env bun
// The release train: what has landed waits here until Jon says ship.
//
//   bun tools/openark.ts train status      what waits to ship: hotfixes first, then player-facing commits, then the rest
//   bun tools/openark.ts train --dry-run   what `train` would ship, in which order, and why
//   bun tools/openark.ts train             ship it (the Lead runs this on Jon's word)
//
// Jon, Dec 14: "i dont think we should be updating people and servers 100 a day" and "let me control that".
// Landing stays continuous (tools/land.ts, land queue) and never touches players; nothing ships on its own,
// not even a `Hotfix: <why>` commit (it is listed first in `train status`).
// What ships: a lane ships only when files it is built from changed since that lane last shipped
// (tools/ship-inputs.ts: server = arkfix + livemods and their path deps, panel = panel + arkswarm, client =
// payload + exe inputs; tools, docs and tests alone never ship). The client's last ship is app-release's latest
// vX.Y.Z tag; the server and panel have no tag, so theirs is the train ledger (the tag until the first train).
// Order: server (`vps live --maps all`: hot swap or seamless handover, never a restart), panel (`vps panel`),
// every enabled map online again, then the client (`app-release --bump patch`, players take it live). The first
// failed step stops the train. The train holds target/land.lock while it ships, so main never moves under its
// builds; lands queued meanwhile wait in the queue and the train starts one when it ends.
// Ledger: target/train.jsonl, one line per step and one ship or skip line per run (a skip names why); each run's
// output in target/train/<run>.log.
import { appendFileSync, existsSync, mkdirSync, readFileSync, watch } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { pidAlive, readLock, releaseLock, takeLock } from "./land-lock.ts";
import { hotfixWhy, queued, spawnDetached } from "./land-queue.ts";
import { httpClient } from "./server-mcp.ts";
import { type Lane, LANES, lanePaths, under } from "./ship-inputs.ts";

// ---------- ledger and what waits (pure) ----------

export type Step = Lane | "health";
export type TrainLine =
  | { run: string; at: string; event: "step"; step: Step; sha: string; ok: boolean; ms: number; why?: string }
  | { run: string; at: string; event: "ship"; sha: string; lanes: Lane[]; ok: boolean; why: string }
  | { run: string; at: string; event: "skip"; sha: string; kind: "nothing" | "busy" | "main"; why: string };

export function readLedger(file: string): TrainLine[] {
  if (!existsSync(file)) return [];
  return readFileSync(file, "utf8").split("\n").filter(Boolean).flatMap((l) => {
    try {
      return [JSON.parse(l) as TrainLine];
    } catch {
      return [];
    }
  });
}

/** The SHA a lane last shipped from (a train step that passed), or null. */
export function lastShipped(lines: TrainLine[], lane: Lane): string | null {
  for (let i = lines.length - 1; i >= 0; i--) {
    const l = lines[i]!;
    if (l.event === "step" && l.step === lane && l.ok) return l.sha;
  }
  return null;
}

/** One landed commit not yet shipped everywhere it matters. */
export interface WaitingCommit {
  sha: string;
  subject: string;
  files: string[];
  hotfix: string | null;
  /** Lanes this commit changes that have not shipped it yet (empty: not player-facing, or already out). */
  lanes: Lane[];
}

/**
 * Sorts the commits no lane has shipped into what waits. `unshipped[lane]` is the set of commits that lane has
 * not shipped (`git rev-list <lane base>..<sha>`).
 */
export function classify(commits: { sha: string; subject: string; body: string; files: string[] }[], paths: Record<Lane, string[]>, unshipped: Record<Lane, Set<string>>): WaitingCommit[] {
  return commits.map((c) => ({
    sha: c.sha,
    subject: c.subject,
    files: c.files,
    hotfix: hotfixWhy(c.body),
    lanes: LANES.filter((l) => unshipped[l].has(c.sha) && c.files.some((f) => paths[l].some((p) => under(f, p)))),
  }));
}

export interface Waiting {
  sha: string;
  bases: Record<Lane, string>;
  lanes: Lane[];
  hotfixes: WaitingCommit[];
  playerFacing: WaitingCommit[];
  other: WaitingCommit[];
}

export function summarize(sha: string, bases: Record<Lane, string>, all: WaitingCommit[]): Waiting {
  const playerFacing = all.filter((c) => c.lanes.length);
  return {
    sha,
    bases,
    lanes: LANES.filter((l) => playerFacing.some((c) => c.lanes.includes(l))),
    hotfixes: playerFacing.filter((c) => c.hotfix),
    playerFacing: playerFacing.filter((c) => !c.hotfix),
    other: all.filter((c) => !c.lanes.length),
  };
}

/** The status text: hotfixes first, then player-facing commits with their lanes, then everything else. */
export function formatWaiting(w: Waiting, max = 15): string {
  const short = (s: string) => (/^[0-9a-f]{40}$/.test(s) ? s.slice(0, 10) : s);
  const row = (c: WaitingCommit) => `  ${c.sha.slice(0, 10)} ${c.lanes.length ? `[${c.lanes.join(", ")}] ` : ""}${c.subject.slice(0, 110)}`;
  const list = (cs: WaitingCommit[]) => [...cs.slice(0, max).map(row), ...(cs.length > max ? [`  ... ${cs.length - max} more`] : [])];
  const out = [`last shipped: ${LANES.map((l) => `${l} ${short(w.bases[l])}`).join(", ")}`];
  if (w.hotfixes.length) {
    out.push(`HOTFIX waiting (${w.hotfixes.length}):`);
    for (const c of w.hotfixes) out.push(`${row(c)}\n      Hotfix: ${c.hotfix}`);
  }
  out.push(w.lanes.length ? `player-facing waiting (${w.playerFacing.length + w.hotfixes.length} commit(s); ships ${w.lanes.join(", ")}):` : "player-facing waiting: nothing");
  out.push(...list(w.playerFacing));
  out.push(`not player-facing (${w.other.length} commit(s): tools, docs, tests, or already shipped; never ship):`);
  out.push(...list(w.other));
  return out.join("\n");
}

/** The ship steps for these lanes, in order: server, panel, maps healthy, client. */
export function plan(lanes: Lane[]): string[] {
  const s: string[] = [];
  if (lanes.includes("server")) s.push("server: openark vps live --maps all (hot swap / handover, players stay on)");
  if (lanes.includes("panel")) s.push("panel: openark vps panel (website/API restart ~1 s, maps keep running)");
  if (lanes.includes("server") || lanes.includes("panel")) s.push("health: every enabled map online");
  if (lanes.includes("client")) s.push("client: openark app-release --bump patch (players take it live)");
  return s;
}

// ---------- CLI ----------

const root = resolve(import.meta.dir, "..");
const target = join(root, "target");
const ledgerFile = join(target, "train.jsonl");
const landLock = join(target, "land.lock");
const landQueue = join(target, "land-queue.jsonl");

function git(args: string[], ok = false): string {
  const p = Bun.spawnSync(["git", ...args], { cwd: root, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) {
    if (ok) return "";
    throw new Error(`git ${args.join(" ")} failed (${p.exitCode}): ${p.stderr.toString().trim()}`);
  }
  return p.stdout.toString().trim();
}

/** What waits to ship from `sha`, read from git and the ledger. */
function waiting(sha: string, lines: TrainLine[]): Waiting {
  const tag = git(["describe", "--tags", "--abbrev=0", "--match", "v[0-9]*", sha], true);
  const fallback = tag || git(["rev-list", "--max-parents=0", sha]).split("\n")[0]!;
  const bases = {} as Record<Lane, string>;
  const unshipped = {} as Record<Lane, Set<string>>;
  for (const lane of LANES) {
    const base = lane === "client" ? fallback : lastShipped(lines, lane) ?? fallback;
    bases[lane] = base;
    unshipped[lane] = new Set(git(["rev-list", `${base}..${sha}`]).split("\n").filter(Boolean));
  }
  // Every commit some lane has not shipped (one git log per distinct base, newest first): sha, subject, body, files.
  const seen = new Map<string, { sha: string; subject: string; body: string; files: string[] }>();
  for (const base of new Set(Object.values(bases))) {
    for (const chunk of git(["log", "--name-only", "--format=%x01%H%x00%s%x00%B%x00", `${base}..${sha}`]).split("\x01")) {
      const [h, subject, body, files] = chunk.split("\x00");
      if (h && !seen.has(h)) seen.set(h, { sha: h, subject: subject ?? "", body: body ?? "", files: (files ?? "").split("\n").map((f) => f.trim()).filter(Boolean) });
    }
  }
  const commits = [...seen.values()];
  return summarize(sha, bases, classify(commits, lanePaths(root), unshipped));
}

/** Resolves once target/land.lock is free and taken by this train, or rejects after `timeoutMs`. */
async function holdLandLock(run: string, timeoutMs: number, say: (s: string) => void): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  mkdirSync(target, { recursive: true });
  for (;;) {
    const r = takeLock(landLock, { pid: process.pid, run: `train-${run}`, at: new Date().toISOString() });
    if (r.ok) return;
    if (Date.now() > deadline) throw new Error(`a land held target/land.lock for ${Math.round(timeoutMs / 60000)} min: ${r.why}`);
    say(`waiting for the running land to end (${r.why.split(" (")[0]})`);
    const holder = readLock(landLock)?.pid;
    await new Promise<void>((done) => {
      const w = watch(dirname(landLock), (_e, f) => {
        if (f === basename(landLock) && !existsSync(landLock)) finish();
      });
      // A land killed without releasing never fires the watcher; its pid going away ends the wait too.
      const t = setInterval(() => {
        if (!existsSync(landLock) || (holder && !pidAlive(holder)) || Date.now() > deadline) finish();
      }, 15_000); // watch-run: ok (fallback for a holder that dies without an fs event)
      function finish() {
        w.close();
        clearInterval(t);
        done();
      }
    });
  }
}

async function runStep(name: Step, sha: string, run: string, cmd: string[] | (() => Promise<void>), say: (s: string) => void, log: (s: string) => void): Promise<boolean> {
  const t = performance.now();
  say(`${name}: ${typeof cmd === "function" ? "every enabled map online" : `openark ${cmd.slice(2).join(" ")}`}`);
  let ok = true;
  let why: string | undefined;
  if (typeof cmd === "function") {
    try {
      await cmd();
    } catch (e) {
      ok = false;
      why = (e as Error).message;
    }
  } else {
    const p = Bun.spawn(cmd, { cwd: root, stdout: "pipe", stderr: "pipe" });
    const pump = async (s: ReadableStream<Uint8Array>) => {
      const dec = new TextDecoder();
      for await (const c of s) log(dec.decode(c, { stream: true }));
    };
    await Promise.all([pump(p.stdout), pump(p.stderr)]);
    ok = (await p.exited) === 0;
    if (!ok) why = `exit ${p.exitCode} (target/train/${run}.log)`;
  }
  const ms = Math.round(performance.now() - t);
  appendFileSync(ledgerFile, JSON.stringify({ run, at: new Date().toISOString(), event: "step", step: name, sha, ok, ms, ...(why ? { why: why.slice(0, 300) } : {}) } satisfies TrainLine) + "\n");
  say(`${name} ${ok ? "ok" : "FAILED"} in ${(ms / 1000).toFixed(1)}s${why ? `: ${why}` : ""}`);
  return ok;
}

/** Every enabled map is online; maps that are not get `ark wait <map> ready` (log events, no sleeps). */
async function mapsHealthy(say: (s: string) => void): Promise<void> {
  const client = httpClient();
  type Status = { maps: { map: string; state: string; enabled?: boolean }[] };
  const down = async () => ((await client.call("/api/v1/status", {})) as Status).maps.filter((m) => m.enabled !== false && m.state !== "online");
  for (const m of await down()) {
    say(`  ${m.map} is ${m.state}; waiting for it to be ready`);
    await client.call("/api/v1/wait", { map: m.map, until: "ready" });
  }
  const still = await down();
  if (still.length) throw new Error(`not online: ${still.map((m) => `${m.map} (${m.state})`).join(", ")}`);
}

async function status(): Promise<number> {
  git(["fetch", "-q", "origin", "main"], true);
  const sha = git(["rev-parse", "origin/main"]);
  const lines = readLedger(ledgerFile);
  console.log(`origin/main ${sha.slice(0, 10)} ${git(["log", "-1", "--format=%s", sha]).slice(0, 100)}`);
  const w = waiting(sha, lines);
  console.log(formatWaiting(w));
  const last = [...lines].reverse().find((l) => l.event === "ship");
  console.log(`last train: ${last && last.event === "ship" ? `${last.at} ${last.ok ? "shipped" : "FAILED"} ${last.lanes.join(", ")} at ${last.sha.slice(0, 10)}${last.ok ? "" : ` (${last.why})`}` : "none yet"}`);
  const q = queued(landQueue);
  console.log(`land queue: ${q.length ? `${q.length} waiting to land (${q.map((e) => e.sha.slice(0, 10)).join(", ")})` : "empty"}`);
  console.log(w.lanes.length ? `ship: Jon's word, then openark train (${plan(w.lanes).map((s) => s.split(":")[0]).join(" -> ")})` : "nothing player-facing to ship");
  return 0;
}

async function train(args: string[]): Promise<number> {
  const dryRun = args.includes("--dry-run");
  const run = new Date().toISOString().replace(/[:.]/g, "-");
  const t0 = performance.now();
  mkdirSync(join(target, "train"), { recursive: true });
  const logFile = join(target, "train", `${run}.log`);
  const log = (s: string) => {
    if (!dryRun) appendFileSync(logFile, s);
  };
  const say = (s: string) => {
    const line = `[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`;
    console.log(line);
    log(line + "\n");
  };
  const ledger = (l: TrainLine) => appendFileSync(ledgerFile, JSON.stringify(l) + "\n");
  say(dryRun ? "train dry run: nothing ships, nothing is written" : `train run ${run} (log ${logFile})`);

  if (!dryRun) {
    try {
      await holdLandLock(run, 45 * 60_000, say);
    } catch (e) {
      ledger({ run, at: new Date().toISOString(), event: "skip", sha: "", kind: "busy", why: (e as Error).message });
      say(`not shipped: ${(e as Error).message}`);
      return 1;
    }
    process.on("exit", () => {
      if (readLock(landLock)?.pid === process.pid) releaseLock(landLock);
      // Lands queued while the train held the lock start now.
      const n = queued(landQueue).length;
      if (n) {
        const lg = join(target, "land", `bg-${new Date().toISOString().replace(/[:.]/g, "-")}.log`);
        spawnDetached([process.execPath, join(root, "tools", "land.ts")], root, lg);
        console.log(`started the land for ${n} SHA(s) queued during the train (${lg})`);
      }
    });
    for (const sig of ["SIGINT", "SIGTERM"] as const) process.on(sig, () => process.exit(130));
  }

  git(["fetch", "-q", "origin", "main"]);
  if (!dryRun) {
    const why = (() => {
      if (git(["branch", "--show-current"]) !== "main") return "this checkout is not on main";
      if (git(["status", "--porcelain"])) return "this checkout has uncommitted changes";
      const [ahead, behind] = git(["rev-list", "--left-right", "--count", "main...origin/main"]).split(/\s+/).map(Number);
      if (ahead) return `main has ${ahead} commit(s) not on origin/main (the train ships origin/main only; land them first)`;
      if (behind) {
        git(["merge", "--ff-only", "-q", "origin/main"]);
        say(`main fast-forwarded ${behind} commit(s) to origin/main`);
      }
      return null;
    })();
    if (why) {
      ledger({ run, at: new Date().toISOString(), event: "skip", sha: git(["rev-parse", "origin/main"]), kind: "main", why });
      say(`not shipped: ${why}`);
      return 1;
    }
  }
  const sha = git(["rev-parse", "origin/main"]);
  const w = waiting(sha, readLedger(ledgerFile));
  say(`origin/main ${sha.slice(0, 10)} ${git(["log", "-1", "--format=%s", sha]).slice(0, 80)}`);
  console.log(formatWaiting(w));
  log(formatWaiting(w) + "\n");
  if (!w.lanes.length) {
    const why = "nothing player-facing waits (tools, docs and tests never ship)";
    if (!dryRun) ledger({ run, at: new Date().toISOString(), event: "skip", sha, kind: "nothing", why });
    say(`nothing shipped: ${why}`);
    return 0;
  }
  const why = `${w.playerFacing.length + w.hotfixes.length} player-facing commit(s)${w.hotfixes.length ? `, ${w.hotfixes.length} hotfix` : ""}`;
  if (dryRun) {
    say(`would ship ${w.lanes.join(", ")} at ${sha.slice(0, 10)} (${why}), in order:`);
    for (const s of plan(w.lanes)) say(`  ${s}`);
    return 0;
  }
  say(`shipping ${w.lanes.join(", ")} (${why})`);
  const bun = process.execPath;
  const openark = join(root, "tools", "openark.ts");
  const cmds: [Step, string[] | (() => Promise<void>)][] = [];
  if (w.lanes.includes("server")) cmds.push(["server", [bun, openark, "vps", "live", "--maps", "all"]]);
  if (w.lanes.includes("panel")) cmds.push(["panel", [bun, openark, "vps", "panel"]]);
  if (w.lanes.includes("server") || w.lanes.includes("panel")) cmds.push(["health", () => mapsHealthy(say)]);
  if (w.lanes.includes("client")) cmds.push(["client", [bun, openark, "app-release", "--bump", "patch"]]);
  for (const [name, cmd] of cmds) {
    if (!(await runStep(name, sha, run, cmd, say, log))) {
      ledger({ run, at: new Date().toISOString(), event: "ship", sha, lanes: w.lanes, ok: false, why: `${name} failed; nothing after it shipped` });
      return 1;
    }
  }
  ledger({ run, at: new Date().toISOString(), event: "ship", sha, lanes: w.lanes, ok: true, why });
  say(`shipped ${w.lanes.join(", ")} at ${sha.slice(0, 10)} in ${((performance.now() - t0) / 1000).toFixed(0)}s`);
  return 0;
}

async function main(args: string[]): Promise<number> {
  const sub = args[0];
  if (sub === "-h" || sub === "--help" || sub === "help") {
    console.log(readFileSync(import.meta.path, "utf8").split("\n").slice(1, 7).map((l) => l.replace(/^\/\/ ?/, "")).join("\n"));
    return 0;
  }
  if (sub === "status") return status();
  if (sub && !sub.startsWith("--")) {
    console.error(`unknown train command "${sub}" (openark train status | openark train [--dry-run])`);
    return 2;
  }
  return train(args);
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));

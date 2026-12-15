#!/usr/bin/env bun
// The release train: what has landed waits here until Jon says ship.
//
//   bun tools/openark.ts train status                      what waits to ship + off-box / GitHub prebuild readiness
//   bun tools/openark.ts train prepare [--rehearse]        prebuild on Boat (0% game-box load) + GitHub Actions clean exe
//   bun tools/openark.ts train --dry-run                   what `train` would ship, in which order, and why
//   bun tools/openark.ts train --rehearse                  full ship rehearsal (prod-gate testmap + GitHub drafts, never players)
//   bun tools/openark.ts train                             ship it (the Lead runs this on Jon's word; runs from any checkout)
//
// Jon, Dec 14: "i dont think we should be updating people and servers 100 a day" and "let me control that",
// and Stage 110.1: under 60 s from Jon's word to everything live, with ZERO local-PC installer builds and
// ZERO game-box load on `openark land`.
//   - Server prebuilds (`train prepare` / `--from-land`) compile strictly off-box on Boat (`offbox.ts`) into
//     the shared local cache `<git-common-dir>/openark-prebuild/server/` (0% CPU/disk/staging on 147.135.6.166).
//   - Client installer (`OpenARK.exe`) is ALWAYS built cleanly on GitHub Actions (`.github/workflows/release.yml`),
//     never compiled locally on Jon's PC: `train prepare` signs the payload bundle on this PC and dispatches
//     `release.yml` (`prebuild=true`) into a SHA-keyed draft release that `openark train` verifies and promotes
//     in-place in ~1 s (or joins/dispatches GitHub Actions on a miss).
//   - At ship time, `train` syncs its own detached worktree (`target/train-worktree`) to origin/main — never
//     moving local `main` — and runs Server (vps live -> vps panel -> health) || Client (app-release) in parallel.
import { appendFileSync, createWriteStream, existsSync, mkdirSync, readFileSync, rmSync, watch } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { probeClientPrebuild } from "./app-release.ts";
import { pidAlive, readLock, releaseLock, takeLock } from "./land-lock.ts";
import { hotfixWhy, queued, spawnDetached } from "./land-queue.ts";
import { httpClient } from "./server-mcp.ts";
import { type Lane, LANES, lanePaths, under } from "./ship-inputs.ts";
import { liveBuildFiles, liveSourceHash, probeLocalServerPrebuild, probeServerPrebuild } from "../ark-render/tools/vps/live.ts";
import { shQuote, sshRun } from "../ark-render/tools/lib/ssh.ts";

// ---------- ledger and what waits (pure) ----------

export type Step = Lane | "health";
export type TrainLine =
  | { run: string; at: string; event: "step"; step: Step; sha: string; ok: boolean; ms: number; why?: string }
  | { run: string; at: string; event: "ship"; sha: string; lanes: Lane[]; ok: boolean; why: string; ms?: number }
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

/** The ship steps for these lanes: server -> panel -> health runs in parallel with client. */
export function plan(lanes: Lane[]): string[] {
  const s: string[] = [];
  if (lanes.includes("server")) s.push("server: openark vps live --maps all (Boat prebuild + hot swap / handover, players stay on)");
  if (lanes.includes("panel")) s.push("panel: openark vps panel (website/API restart ~1 s, maps keep running)");
  if (lanes.includes("server") || lanes.includes("panel")) s.push("health: every enabled map online");
  if (lanes.includes("client")) s.push("client: openark app-release --bump patch (parallel with server lane; GitHub clean exe + live swap)");
  return s;
}

export interface StageTiming {
  name: string;
  lane: "prep" | "server" | "client";
  ms: number;
  ok: boolean;
  detail?: string;
}

/** Formats a clean per-stage timing summary table. */
export function formatTimingTable(stages: StageTiming[], totalMs: number): string {
  const rows = [
    ["stage", "lane", "seconds", "status", "detail"],
    ...stages.map((s) => [s.name, s.lane, `${(s.ms / 1000).toFixed(1)}s`, s.ok ? "ok" : "FAILED", s.detail ?? ""]),
    ["TOTAL", "wall", `${(totalMs / 1000).toFixed(1)}s`, stages.every((s) => s.ok) ? "ok" : "FAILED", ""],
  ];
  const widths = [0, 1, 2, 3].map((i) => Math.max(...rows.map((r) => r[i]!.length)));
  return rows.map((r) => `  ${r.slice(0, 4).map((x, i) => x.padEnd(widths[i]!)).join(" | ")}${r[4] ? ` | ${r[4]}` : ""}`).join("\n");
}

/**
 * Pure plan for `train prepare` so land-triggered prebuilds are provably zero-game-box:
 *   - `fromLand: true` ALWAYS disables VPS staging (`stageServer: false`) and dispatches GitHub
 *     Actions asynchronously (`waitForGitHub: false`).
 *   - Only lanes actually touched/waiting run (unless `rehearse` or `all`).
 */
export function preparePlan(opts: {
  waitingLanes: Lane[];
  explicitLanes?: Lane[];
  fromLand: boolean;
  stageFlag: boolean;
  rehearse: boolean;
  allFlag: boolean;
  fullFlag: boolean;
  noWaitFlag: boolean;
}): { doServer: boolean; stageServer: boolean; doClient: boolean; forceFull: boolean; waitForGitHub: boolean } {
  const active = opts.explicitLanes?.length ? opts.explicitLanes : opts.waitingLanes;
  const doServer = opts.rehearse || opts.allFlag || active.includes("server") || active.includes("panel");
  const doClient = opts.rehearse || opts.allFlag || active.includes("client") || opts.fullFlag;
  const stageServer = !opts.fromLand && (opts.stageFlag || opts.rehearse);
  const waitForGitHub = !opts.fromLand && !opts.noWaitFlag;
  return {
    doServer,
    stageServer,
    doClient,
    forceFull: opts.fullFlag || opts.rehearse,
    waitForGitHub,
  };
}

// ---------- git & canonical repo paths ----------

const callerRoot = resolve(import.meta.dir, "..");

function gitIn(cwd: string, args: string[], ok = false): string {
  const p = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) {
    if (ok) return "";
    throw new Error(`git ${args.join(" ")} failed (${p.exitCode}): ${p.stderr.toString().trim()}`);
  }
  return p.stdout.toString().trim();
}

/** The primary repo root shared by main and every linked worktree (holds canonical target/train.jsonl and target/land.lock). */
function canonicalRepoRoot(): string {
  const common = gitIn(callerRoot, ["rev-parse", "--path-format=absolute", "--git-common-dir"], true);
  if (common && basename(common) === ".git") return dirname(common);
  return callerRoot;
}

const mainRoot = canonicalRepoRoot();
const target = join(mainRoot, "target");
const ledgerFile = join(target, "train.jsonl");
const landLock = join(target, "land.lock");
const landQueue = join(target, "land-queue.jsonl");
const prebuildLock = join(target, "train-prebuild.lock");
const trainWorktreeDir = join(target, "train-worktree");

const git = (args: string[], ok = false) => gitIn(callerRoot, args, ok);

/**
 * Syncs `<mainRoot>/target/train-worktree` to detached `sha` so `train` and `train prepare`
 * run from ANY checkout without touching the caller's branch or moving local `main`.
 */
function ensureTrainWorktree(sha: string, say: (s: string) => void): string {
  mkdirSync(target, { recursive: true });
  const gitFile = join(trainWorktreeDir, ".git");
  if (existsSync(gitFile)) {
    const cur = gitIn(trainWorktreeDir, ["rev-parse", "HEAD"], true);
    if (cur) {
      gitIn(trainWorktreeDir, ["reset", "--hard", "-q", sha]);
      gitIn(trainWorktreeDir, ["clean", "-fdq", "-e", "target/", "-e", "site/target/"], true);
      if (cur !== sha) gitIn(trainWorktreeDir, ["checkout", "--detach", "-q", sha]);
      return trainWorktreeDir;
    }
    rmSync(trainWorktreeDir, { recursive: true, force: true });
  }
  gitIn(mainRoot, ["worktree", "prune"], true);
  say(`creating detached train worktree at ${trainWorktreeDir}`);
  gitIn(mainRoot, ["worktree", "add", "--detach", "-q", trainWorktreeDir, sha]);
  return trainWorktreeDir;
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
  const seen = new Map<string, { sha: string; subject: string; body: string; files: string[] }>();
  for (const base of new Set(Object.values(bases))) {
    for (const chunk of git(["log", "--name-only", "--format=%x01%H%x00%s%x00%B%x00", `${base}..${sha}`]).split("\x01")) {
      const [h, subject, body, files] = chunk.split("\x00");
      if (h && !seen.has(h)) seen.set(h, { sha: h, subject: subject ?? "", body: body ?? "", files: (files ?? "").split("\n").map((f) => f.trim()).filter(Boolean) });
    }
  }
  const commits = [...seen.values()];
  return summarize(sha, bases, classify(commits, lanePaths(callerRoot), unshipped));
}

/** Resolves once `lockPath` is free (or holder dies), or throws after `timeoutMs`. */
async function waitForLockFree(lockPath: string, timeoutMs: number, label: string, say: (s: string) => void): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (existsSync(lockPath)) {
    const holder = readLock(lockPath);
    if (!holder || !pidAlive(holder.pid)) {
      releaseLock(lockPath);
      return;
    }
    if (Date.now() > deadline) throw new Error(`${label} held ${basename(lockPath)} for ${Math.round(timeoutMs / 60000)} min`);
    say(`waiting for ${label} (pid ${holder.pid}, ${holder.run}) to finish`);
    await new Promise<void>((done) => {
      const w = watch(dirname(lockPath), (_e, f) => {
        if (f === basename(lockPath) && !existsSync(lockPath)) finish();
      });
      const t = setInterval(() => {
        if (!existsSync(lockPath) || !pidAlive(holder.pid) || Date.now() > deadline) finish();
      }, 2_000); // watch-run: ok (fallback when a lock holder exits without an fs event)
      function finish() {
        w.close();
        clearInterval(t);
        done();
      }
    });
  }
}

/** Resolves once target/land.lock is free and taken by this train, or rejects after `timeoutMs`. */
async function holdLandLock(run: string, timeoutMs: number, say: (s: string) => void): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  mkdirSync(target, { recursive: true });
  for (;;) {
    const r = takeLock(landLock, { pid: process.pid, run: `train-${run}`, at: new Date().toISOString() });
    if (r.ok) return;
    if (Date.now() > deadline) throw new Error(`a land held target/land.lock for ${Math.round(timeoutMs / 60000)} min: ${r.why}`);
    await waitForLockFree(landLock, Math.max(1000, deadline - Date.now()), "running land", say);
  }
}

/** Runs one train step, streaming every child line to console and logFile with lane tags and timestamps. */
async function runStep(opts: {
  name: Step;
  lane: "server" | "client";
  sha: string;
  run: string;
  cwd: string;
  cmd: string[] | (() => Promise<void>);
  env?: Record<string, string>;
  recordLedger: boolean;
  say: (s: string) => void;
  log: (s: string) => void;
  timings: StageTiming[];
}): Promise<boolean> {
  const { name, lane, sha, run, cwd, cmd, env, recordLedger, say, log, timings } = opts;
  const t = performance.now();
  say(`[${name}] start: ${typeof cmd === "function" ? "health check" : `openark ${cmd.slice(2).join(" ")}`}`);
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
    const p = Bun.spawn(cmd, { cwd, stdout: "pipe", stderr: "pipe", env: env ? { ...process.env, ...env } : undefined });
    const pump = async (s: ReadableStream<Uint8Array>) => {
      const dec = new TextDecoder();
      let buf = "";
      for await (const c of s) {
        const text = dec.decode(c, { stream: true });
        log(text);
        buf += text;
        let i: number;
        while ((i = buf.indexOf("\n")) >= 0) {
          const line = buf.slice(0, i).replace(/\r/g, "").trimEnd();
          buf = buf.slice(i + 1);
          if (line.trim()) say(`  [${name}] ${line}`);
        }
      }
      if (buf.trim()) say(`  [${name}] ${buf.trim()}`);
    };
    await Promise.all([pump(p.stdout), pump(p.stderr)]);
    ok = (await p.exited) === 0;
    if (!ok) why = `exit ${p.exitCode} (target/train/${run}.log)`;
  }
  const ms = Math.round(performance.now() - t);
  timings.push({ name, lane, ms, ok, detail: why });
  if (recordLedger) {
    appendFileSync(ledgerFile, JSON.stringify({ run, at: new Date().toISOString(), event: "step", step: name, sha, ok, ms, ...(why ? { why: why.slice(0, 300) } : {}) } satisfies TrainLine) + "\n");
  }
  say(`[${name}] ${ok ? "ok" : "FAILED"} in ${(ms / 1000).toFixed(1)}s${why ? `: ${why}` : ""}`);
  return ok;
}

/** Every enabled map is online; maps that are not get `ark wait <map> ready` (log events, no sleeps). */
async function mapsHealthy(say: (s: string) => void): Promise<void> {
  const client = httpClient();
  type Status = { maps: { map: string; state: string; enabled?: boolean }[] };
  const down = async () => ((await client.call("/api/v1/status", {})) as Status).maps.filter((m) => m.enabled !== false && m.state !== "online");
  for (const m of await down()) {
    say(`  [health] ${m.map} is ${m.state}; waiting for it to be ready`);
    await client.call("/api/v1/wait", { map: m.map, until: "ready" });
  }
  const still = await down();
  if (still.length) throw new Error(`not online: ${still.map((m) => `${m.map} (${m.state})`).join(", ")}`);
}

/** Rehearsal health check: verifies the prod-gate testmap is online + read-only panel status responds. */
async function rehearseHealth(testmap: string, say: (s: string) => void): Promise<void> {
  const [tmRes, status] = await Promise.all([
    sshRun(`/srv/ark/bin/ark testmap status ${shQuote(testmap)} --json`, { capture: true }),
    httpClient().call("/api/v1/status", {}).catch((e) => ({ error: (e as Error).message })),
  ]);
  const info = JSON.parse(String(tmRes.stdout || "{}").trim()) as { state?: string; running?: boolean; pid?: number; child_pid?: number };
  if (tmRes.status !== 0 || (info.state !== "online" && info.running !== true)) {
    throw new Error(`testmap ${testmap} not online (${String(tmRes.stdout || tmRes.stderr).trim().slice(0, 200)})`);
  }
  if ("error" in (status as Record<string, unknown>)) {
    throw new Error(`panel status check failed: ${(status as { error: string }).error}`);
  }
  const pid = info.pid ?? info.child_pid;
  say(`  [health] testmap:${testmap} online${pid ? ` (pid ${pid})` : ""} + panel /api/v1/status ok`);
}

/**
 * Ensures a `--prod-gate --supervised` rehearsal testmap is up and running a hot-swap-capable `.so`
 * pair that differs from the current checkout's build (so `ark promote --testmap` performs a real
 * hot-swap + canary window instead of saying "already current").
 */
async function ensureRehearseTestmap(testmap: string, worktree: string, say: (s: string) => void): Promise<void> {
  const files = liveBuildFiles(join(worktree, "ark-render"));
  const sourceHash = liveSourceHash(files, join(worktree, "ark-render"));
  const script = `set -euo pipefail
TM=${shQuote(testmap)}
CUR_H=""
RF=${shQuote(`/srv/ark/dev-build-live/prebuild/${sourceHash}.json`)}
if [ -f "$RF" ]; then
  CUR_H=$(bun -e 'const r=JSON.parse(require("fs").readFileSync(process.argv[1],"utf8")); console.log((r.arkfixHash||"").slice(0,12)+"-"+(r.livemodsHash||"").slice(0,12));' "$RF" 2>/dev/null || true)
fi
# Check if testmap is already running with --prod-gate --supervised AND different libraries from CUR_H
if st=$(/srv/ark/bin/ark testmap status "$TM" --json 2>/dev/null); then
  ok=$(bun -e 'const s=JSON.parse(process.argv[1]); console.log((s.running||s.state==="online") && s.prod_gate && s.supervised ? "1" : "0");' "$st" 2>/dev/null || echo 0)
  if [ "$ok" = "1" ]; then
    af=$(bun -e 'try{console.log(JSON.parse(require("fs").readFileSync(process.argv[1],"utf8")).sha256.slice(0,12))}catch{}' "/srv/ark/testmaps/$TM/state/arkfix-loaded.json")
    lm=$(bun -e 'try{console.log(JSON.parse(require("fs").readFileSync(process.argv[1],"utf8")).sha256.slice(0,12))}catch{}' "/srv/ark/testmaps/$TM/state/livemods-loaded.json")
    if [ -n "$af" ] && [ -n "$lm" ] && [ "$af-$lm" != "$CUR_H" ]; then
      echo "REHEARSE_TM_READY $TM ($af-$lm)"
      exit 0
    fi
  fi
fi
# Pick a recent hot-swap-capable live build dir different from CUR_H so promote does a real hot-swap.
BASE_DIR=""
for d in $(ls -dt /srv/ark/dev-build-live/ark-render/live/*-* 2>/dev/null || true); do
  name=$(basename "$d")
  case "$name" in gate-*) continue ;; esac
  [ "$name" = "$CUR_H" ] && continue
  if [ -f "$d/libarkfix.so" ] && [ -f "$d/liblivemods.so" ]; then
    BASE_DIR="$d"
    break
  fi
done
EXTRA=""
if [ -n "$BASE_DIR" ]; then
  EXTRA="--arkfix $BASE_DIR/libarkfix.so --livemods $BASE_DIR/liblivemods.so"
  echo "booting $TM with baseline $(basename "$BASE_DIR") (target is \${CUR_H:-fresh})"
else
  echo "booting $TM with default /srv/ark/bin libraries"
fi
/srv/ark/bin/ark testmap down "$TM" --purge --force >/dev/null 2>&1 || true
/srv/ark/bin/ark testmap up "$TM" --owner train-rehearse --from-save TheIsland --prod-gate --supervised --force --wait $EXTRA
echo "REHEARSE_TM_BOOTED $TM"`;
  let pending = "";
  const r = await sshRun(`bash -c ${shQuote(script)} 2>&1`, {
    capture: true,
    onOutput: (chunk) => {
      pending += chunk.toString("utf8");
      const lines = pending.split(/\r?\n/);
      pending = lines.pop() ?? "";
      for (const l of lines) if (l.trim() && !l.startsWith("REHEARSE_TM_")) say(`  [rehearse-tm] ${l.trim()}`);
    },
  });
  if (r.status !== 0) {
    throw new Error(`failed to prepare rehearsal testmap '${testmap}' (exit ${r.status}):\n${(String(r.stdout) + String(r.stderr)).trim().slice(-800)}`);
  }
  const hit = String(r.stdout).match(/REHEARSE_TM_(READY|BOOTED) (.*)/);
  if (hit) say(`rehearsal testmap ${hit[1] === "READY" ? "already ready" : "booted"}: ${hit[2]}`);
}

// ---------- subcommands ----------

async function status(): Promise<number> {
  git(["fetch", "-q", "origin", "main", "--tags"], true);
  const sha = git(["rev-parse", "origin/main"]);
  const lines = readLedger(ledgerFile);
  console.log(`origin/main ${sha.slice(0, 10)} ${git(["log", "-1", "--format=%s", sha]).slice(0, 100)}`);
  const w = waiting(sha, lines);
  console.log(formatWaiting(w));
  const last = [...lines].reverse().find((l) => l.event === "ship");
  console.log(`last train: ${last && last.event === "ship" ? `${last.at} ${last.ok ? "shipped" : "FAILED"} ${last.lanes.join(", ")} at ${last.sha.slice(0, 10)}${last.ok ? "" : ` (${last.why})`}` : "none yet"}`);
  const q = queued(landQueue);
  console.log(`land queue: ${q.length ? `${q.length} waiting to land (${q.map((e) => e.sha.slice(0, 10)).join(", ")})` : "empty"}`);

  // Prebuild readiness for origin/main
  const pbLock = readLock(prebuildLock);
  if (pbLock && pidAlive(pbLock.pid)) {
    console.log(`prebuild: running now (${pbLock.run}, pid ${pbLock.pid})`);
  } else {
    try {
      const clientPb = probeClientPrebuild(callerRoot, sha);
      const wt = existsSync(join(trainWorktreeDir, ".git")) && gitIn(trainWorktreeDir, ["rev-parse", "HEAD"], true) === sha ? trainWorktreeDir : null;
      const localSrv = wt ? probeLocalServerPrebuild(join(wt, "ark-render")) : null;
      const srvPb = wt ? await probeServerPrebuild(join(wt, "ark-render")).catch(() => null) : null;
      const srvText = srvPb
        ? srvPb.vpsBuilt && srvPb.staged
          ? "ready (built+staged)"
          : srvPb.localBuilt
            ? `Boat-built (${srvPb.place ?? "offbox"}, not staged on box yet)`
            : srvPb.vpsBuilt
              ? "on VPS (not staged)"
              : "miss"
        : localSrv?.built
          ? `Boat-built (${localSrv.place ?? "offbox"})`
          : "unknown (run train prepare)";
      console.log(
        `prebuild (${sha.slice(0, 10)}): server ${srvText} | client ${clientPb.tag} (${clientPb.mode}) payload=${clientPb.payloadReady ? "ready" : "miss"} github-exe=${clientPb.githubState}${clientPb.why ? ` (${clientPb.why})` : ""}`,
      );
    } catch {}
  }

  console.log(w.lanes.length ? `ship: Jon's word, then openark train (${plan(w.lanes).map((s) => s.split(":")[0]).join(" | ")})` : "nothing player-facing to ship");
  return 0;
}

/**
 * Prebuilds off-box on Boat (0% game-box load by default) + signs payload locally and dispatches
 * GitHub Actions clean `OpenARK.exe` prebuild ahead of Jon's word.
 */
async function prepare(args: string[]): Promise<number> {
  const opt = (f: string) => {
    const i = args.indexOf(f);
    return i >= 0 && i + 1 < args.length ? args[i + 1] : undefined;
  };
  const fromLand = args.includes("--from-land");
  const rehearse = args.includes("--rehearse");
  const testmap = opt("--testmap") ?? "train-rehearse";
  const ciRef = opt("--ci-ref");
  const explicitLanes = opt("--lanes")
    ?.split(",")
    .map((s) => s.trim())
    .filter((s): s is Lane => LANES.includes(s as Lane));
  const run = new Date().toISOString().replace(/[:.]/g, "-");
  const t0 = performance.now();
  mkdirSync(join(target, "train"), { recursive: true });
  const logFile = join(target, "train", `prepare-${run}.log`);
  const logStream = createWriteStream(logFile, { flags: "a" });
  const log = (s: string) => {
    try {
      logStream.write(s);
    } catch {}
  };
  const say = (s: string) => {
    const line = `[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`;
    console.log(line);
    log(line + "\n");
  };

  git(["fetch", "-q", "origin", "main", "--tags"], true);
  const refArg = opt("--sha") ?? opt("--ref") ?? (rehearse && git(["branch", "--show-current"]) !== "main" ? "HEAD" : "origin/main");
  const sha = git(["rev-parse", refArg]);
  say(`train prepare ${sha.slice(0, 10)} (${refArg})${fromLand ? " [from-land: 0% game-box load]" : ""}${rehearse ? ` + rehearse testmap ${testmap}` : ""} (log ${logFile})`);

  const lock = takeLock(prebuildLock, { pid: process.pid, run: `prebuild-${sha.slice(0, 10)}`, at: new Date().toISOString() });
  if (!lock.ok) {
    const holder = readLock(prebuildLock);
    if (holder?.run === `prebuild-${sha.slice(0, 10)}` && pidAlive(holder.pid)) {
      say(`prebuild for ${sha.slice(0, 10)} already running (pid ${holder.pid}); waiting for it`);
      await waitForLockFree(prebuildLock, 20 * 60_000, `prebuild ${sha.slice(0, 10)}`, say);
      return 0;
    }
    say(`another prebuild is running (${lock.why}); waiting for it to finish`);
    await waitForLockFree(prebuildLock, 20 * 60_000, "previous prebuild", say);
    const retry = takeLock(prebuildLock, { pid: process.pid, run: `prebuild-${sha.slice(0, 10)}`, at: new Date().toISOString() });
    if (!retry.ok) throw new Error(`could not acquire prebuild lock: ${retry.why}`);
  }
  const release = () => {
    if (readLock(prebuildLock)?.pid === process.pid) releaseLock(prebuildLock);
  };
  process.on("exit", release);
  for (const sig of ["SIGINT", "SIGTERM"] as const) process.on(sig, () => process.exit(130));

  const wt = ensureTrainWorktree(sha, say);
  const bun = process.execPath;
  const openark = join(wt, "tools", "openark.ts");
  const w = waiting(sha, readLedger(ledgerFile));
  const prep = preparePlan({
    waitingLanes: w.lanes,
    explicitLanes,
    fromLand,
    stageFlag: args.includes("--stage"),
    rehearse,
    allFlag: args.includes("--all"),
    fullFlag: args.includes("--full"),
    noWaitFlag: args.includes("--no-wait"),
  });
  if (!prep.doServer && !prep.doClient) {
    say("nothing player-facing waits to prebuild");
    return 0;
  }

  const timings: StageTiming[] = [];
  const jobs: Promise<boolean>[] = [];
  if (prep.doServer) {
    jobs.push(
      runStep({
        name: "server",
        lane: "server",
        sha,
        run: `prepare-${run}`,
        cwd: wt,
        cmd: [bun, openark, "vps", "live", "--prebuild", ...(prep.stageServer ? ["--stage"] : [])],
        env: { ARK_LIVE_MAIN_WS: "1" },
        recordLedger: false,
        say,
        log,
        timings,
      }),
    );
  }
  if (prep.doClient) {
    jobs.push(
      runStep({
        name: "client",
        lane: "client",
        sha,
        run: `prepare-${run}`,
        cwd: wt,
        cmd: [
          bun, openark, "app-release", "--prebuild",
          ...(prep.forceFull ? ["--full"] : []),
          ...(prep.waitForGitHub ? [] : ["--no-wait"]),
          ...(ciRef ? ["--ci-ref", ciRef] : []),
        ],
        env: { CARGO_TARGET_DIR: join(mainRoot, "target") },
        recordLedger: false,
        say,
        log,
        timings,
      }),
    );
  }
  const results = await Promise.all(jobs);
  if (!results.every(Boolean)) {
    say("prebuild FAILED");
    console.log(formatTimingTable(timings, performance.now() - t0));
    return 1;
  }
  if (rehearse && !fromLand) {
    const tmStart = performance.now();
    await ensureRehearseTestmap(testmap, wt, say);
    timings.push({ name: "rehearse-tm", lane: "prep", ms: Math.round(performance.now() - tmStart), ok: true });
  }
  const totalMs = Math.round(performance.now() - t0);
  console.log(formatTimingTable(timings, totalMs));
  say(`prebuild ${prep.waitForGitHub ? "ready" : "dispatched"} for ${sha.slice(0, 10)} in ${(totalMs / 1000).toFixed(1)}s`);
  return 0;
}

async function train(args: string[]): Promise<number> {
  const opt = (f: string) => {
    const i = args.indexOf(f);
    return i >= 0 && i + 1 < args.length ? args[i + 1] : undefined;
  };
  const dryRun = args.includes("--dry-run");
  const rehearse = args.includes("--rehearse");
  const testmap = opt("--testmap") ?? "train-rehearse";
  const bump = opt("--bump") ?? "patch";
  const ciRef = opt("--ci-ref");
  const run = new Date().toISOString().replace(/[:.]/g, "-");
  const t0 = performance.now();
  mkdirSync(join(target, "train"), { recursive: true });
  const logFile = join(target, "train", `${rehearse ? "rehearse-" : ""}${run}.log`);
  const logStream = dryRun ? null : createWriteStream(logFile, { flags: "a" });
  const log = (s: string) => {
    if (!logStream) return;
    try {
      logStream.write(s);
    } catch {}
  };
  const say = (s: string) => {
    const line = `[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`;
    console.log(line);
    log(line + "\n");
  };
  const ledger = (l: TrainLine) => {
    if (!rehearse && !dryRun) appendFileSync(ledgerFile, JSON.stringify(l) + "\n");
  };
  say(dryRun ? "train dry run: nothing ships, nothing is written" : rehearse ? `train REHEARSAL ${run} (testmap ${testmap}, draft releases only; log ${logFile})` : `train run ${run} (log ${logFile})`);

  const timings: StageTiming[] = [];
  if (!dryRun && !rehearse) {
    try {
      await holdLandLock(run, 45 * 60_000, say);
    } catch (e) {
      ledger({ run, at: new Date().toISOString(), event: "skip", sha: "", kind: "busy", why: (e as Error).message });
      say(`not shipped: ${(e as Error).message}`);
      return 1;
    }
    process.on("exit", () => {
      if (readLock(landLock)?.pid === process.pid) releaseLock(landLock);
      const n = queued(landQueue).length;
      if (n) {
        const lg = join(target, "land", `bg-${new Date().toISOString().replace(/[:.]/g, "-")}.log`);
        spawnDetached([process.execPath, join(mainRoot, "tools", "land.ts")], mainRoot, lg);
        console.log(`started the land for ${n} SHA(s) queued during the train (${lg})`);
      }
    });
    for (const sig of ["SIGINT", "SIGTERM"] as const) process.on(sig, () => process.exit(130));
  }

  const prepStart = performance.now();
  git(["fetch", "-q", "origin", "main", "--tags"]);
  const refArg = rehearse ? (opt("--ref") ?? (git(["branch", "--show-current"]) !== "main" ? "HEAD" : "origin/main")) : "origin/main";
  const sha = git(["rev-parse", refArg]);
  const w = waiting(sha, readLedger(ledgerFile));
  say(`${refArg} ${sha.slice(0, 10)} ${git(["log", "-1", "--format=%s", sha]).slice(0, 80)}`);
  console.log(formatWaiting(w));
  log(formatWaiting(w) + "\n");

  const lanes: Lane[] = rehearse ? ["server", "panel", "client"] : w.lanes;
  if (!lanes.length) {
    const why = "nothing player-facing waits (tools, docs and tests never ship)";
    ledger({ run, at: new Date().toISOString(), event: "skip", sha, kind: "nothing", why });
    say(`nothing shipped: ${why}`);
    return 0;
  }
  const why = rehearse
    ? `rehearsal against testmap:${testmap} + draft GitHub releases`
    : `${w.playerFacing.length + w.hotfixes.length} player-facing commit(s)${w.hotfixes.length ? `, ${w.hotfixes.length} hotfix` : ""}`;
  if (dryRun) {
    say(`would ship ${lanes.join(", ")} at ${sha.slice(0, 10)} (${why}), server+panel+health || client:`);
    for (const s of plan(lanes)) say(`  ${s}`);
    return 0;
  }

  // If a land-triggered prebuild for this exact SHA is already in flight, join it instead of duplicating work.
  const pbLock = readLock(prebuildLock);
  if (pbLock && pbLock.run === `prebuild-${sha.slice(0, 10)}` && pidAlive(pbLock.pid)) {
    await waitForLockFree(prebuildLock, 20 * 60_000, `in-flight prebuild for ${sha.slice(0, 10)}`, say);
  }

  // Always ship from our own detached worktree on `sha` — works from any checkout, never moves local main.
  const wt = ensureTrainWorktree(sha, say);
  if (rehearse) await ensureRehearseTestmap(testmap, wt, say);
  timings.push({ name: "prep", lane: "prep", ms: Math.round(performance.now() - prepStart), ok: true });

  say(`shipping ${lanes.join(", ")} (${why}) — server+panel+health || client`);
  const bun = process.execPath;
  const openark = join(wt, "tools", "openark.ts");
  const childEnv = { ARK_LIVE_MAIN_WS: "1", CARGO_TARGET_DIR: join(mainRoot, "target") };

  const serverLane = async (): Promise<boolean> => {
    if (lanes.includes("server")) {
      const serverArgs = rehearse ? ["vps", "live", "--testmap", testmap] : ["vps", "live", "--maps", "all"];
      const ok = await runStep({
        name: "server",
        lane: "server",
        sha,
        run,
        cwd: wt,
        cmd: [bun, openark, ...serverArgs],
        env: childEnv,
        recordLedger: !rehearse,
        say,
        log,
        timings,
      });
      if (!ok) return false;
    }
    if (lanes.includes("panel")) {
      const panelArgs = rehearse ? ["vps", "panel", "--dry-run"] : ["vps", "panel"];
      const ok = await runStep({
        name: "panel",
        lane: "server",
        sha,
        run,
        cwd: wt,
        cmd: [bun, openark, ...panelArgs],
        env: childEnv,
        recordLedger: !rehearse,
        say,
        log,
        timings,
      });
      if (!ok) return false;
    }
    if (lanes.includes("server") || lanes.includes("panel")) {
      const ok = await runStep({
        name: "health",
        lane: "server",
        sha,
        run,
        cwd: wt,
        cmd: rehearse ? () => rehearseHealth(testmap, say) : () => mapsHealthy(say),
        recordLedger: !rehearse,
        say,
        log,
        timings,
      });
      if (!ok) return false;
    }
    return true;
  };

  const clientLane = async (): Promise<boolean> => {
    if (!lanes.includes("client")) return true;
    const clientArgs = rehearse
      ? ["app-release", "--bump", bump, "--full", "--rehearse", ...(ciRef ? ["--ci-ref", ciRef] : [])]
      : ["app-release", "--bump", bump];
    return runStep({
      name: "client",
      lane: "client",
      sha,
      run,
      cwd: wt,
      cmd: [bun, openark, ...clientArgs],
      env: childEnv,
      recordLedger: !rehearse,
      say,
      log,
      timings,
    });
  };

  const [serverOk, clientOk] = await Promise.all([serverLane(), clientLane()]);
  const allOk = serverOk && clientOk;
  const totalMs = Math.round(performance.now() - t0);

  console.log("\n" + formatTimingTable(timings, totalMs));
  log("\n" + formatTimingTable(timings, totalMs) + "\n");

  if (!allOk) {
    const failed = timings.filter((s) => !s.ok).map((s) => s.name).join(", ");
    ledger({ run, at: new Date().toISOString(), event: "ship", sha, lanes, ok: false, why: `${failed} failed`, ms: totalMs });
    say(`${rehearse ? "rehearsal" : "train"} FAILED (${failed}) in ${(totalMs / 1000).toFixed(1)}s`);
    return 1;
  }
  ledger({ run, at: new Date().toISOString(), event: "ship", sha, lanes, ok: true, why, ms: totalMs });
  say(`${rehearse ? "rehearsed" : "shipped"} ${lanes.join(", ")} at ${sha.slice(0, 10)} in ${(totalMs / 1000).toFixed(1)}s`);
  return 0;
}

async function main(args: string[]): Promise<number> {
  const sub = args[0];
  if (sub === "-h" || sub === "--help" || sub === "help") {
    console.log(readFileSync(import.meta.path, "utf8").split("\n").slice(1, 9).map((l) => l.replace(/^\/\/ ?/, "")).join("\n"));
    return 0;
  }
  if (sub === "status") return status();
  if (sub === "prepare") return prepare(args.slice(1));
  if (sub && !sub.startsWith("--")) {
    console.error(`unknown train command "${sub}" (openark train status | prepare | [--dry-run] [--rehearse])`);
    return 2;
  }
  return train(args);
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));

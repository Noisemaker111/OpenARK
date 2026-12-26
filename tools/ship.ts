#!/usr/bin/env bun
// The one command that puts what is on trunk in front of players. Jon's word starts it; it runs from any checkout.
//
//   openark ship --dry-run          what would ship and why (reads git and the live box; changes nothing)
//   openark ship [--skip-client]    ship it: only what differs from what is live, everything independent at once
//   openark ship --app              also publish a new OpenARK.exe (without it an app change waits, and the plan says so)
//
// What is live is read from the box, the release tags and the site, never from a record on this PC. Each lane:
//   mods     built-in mod files that differ from the server's       -> vps panel (~1 s)
//   panel    blood/panel, or `ark` + `arkswarm`                     -> vps panel (builds only the one that changed)
//   server   arkfix + livemods                                      -> vps live (offline verify, hot swap or handover)
//   client   the signed payload, built-in mods included             -> app-release --payload-only, then `ark client-feed`
//   app      OpenARK.exe and the site                               -> app-release --full (GitHub builds it)
// Then, once players can get the client: running maps that loaded older mod files are handed over (`ark restart <map>`,
// players stay on). A stopped map is never started, and no step starts ARK to test anything.
import { appendFileSync, createWriteStream, existsSync, mkdirSync, readFileSync, rmSync, symlinkSync, watch } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { changedFiles, libsCommit, type LiveBuild, panelCommit, readLiveBuild } from "../ark-render/tools/vps/live-build.ts";
import { pidAlive, readLock, releaseLock, takeLock } from "./lock.ts";
import { lockedOutBy, MANIFEST_FILE, parseManifest } from "./mod-infra.ts";
import { versionCode } from "./release-version.ts";
import { httpClient } from "./server-mcp.ts";
import { type Lane, LANES, lanePaths } from "./ship-inputs.ts";

export type Step = Lane | "client-feed" | "reload" | "health";

/** Why a lane ships: the commit that is live (null: unknown, so it ships) and the files that differ from it. */
export interface Due { lane: Lane; base: string | null; files: string[] }

export interface Facts {
  live: LiveBuild;
  /** Files that differ between what a lane has live and trunk; null when what is live is unknown. */
  changed: Record<Exclude<Lane, "mods">, string[] | null>;
  bases: Record<Exclude<Lane, "mods">, string | null>;
  /** Trunk's built-in mod files: path under Content/Mods -> git blob. */
  mods: Record<string, string>;
  /** Version code of the newest published payload. */
  published: number;
}

export interface Plan { due: Due[]; waits: Due | null; feed: boolean; reload: string[] }

/** Mod files the box lacks, has in another version, or has too many of. */
export function modsDiffer(want: Record<string, string>, have: LiveBuild["mods"]): string[] {
  return [...new Set([...Object.keys(want), ...Object.keys(have)])].filter((f) => want[f] !== have[f]?.blob).sort();
}

/** Running maps that started before the box got the mod files they load. */
export function staleMaps(live: LiveBuild): string[] {
  const got = Object.entries(live.mods).filter(([f]) => live.listed.includes(f.split(/[./]/)[0]!)).map(([, m]) => m.ms);
  return live.maps.filter((m) => got.some((ms) => ms > m.startedMs)).map((m) => m.map);
}

export function planShip(f: Facts, opts: { app?: boolean; skipClient?: boolean } = {}): Plan {
  const mods = modsDiffer(f.mods, f.live.mods);
  const all = LANES.map((lane): Due => (lane === "mods" ? { lane, base: "the box", files: mods } : { lane, base: f.bases[lane], files: f.changed[lane] ?? [] }));
  const isDue = (d: Due) => d.files.length > 0 || d.base === null || (d.lane !== "mods" && f.changed[d.lane] === null);
  const wanted = all.filter(isDue).filter((d) => !(opts.skipClient && (d.lane === "client" || d.lane === "app")));
  const due = wanted.filter((d) => d.lane !== "app" || opts.app);
  const client = due.some((d) => d.lane === "client" || d.lane === "app");
  const loads = Object.keys(f.mods).some((p) => f.live.listed.includes(p.split(/[./]/)[0]!));
  return {
    due,
    waits: opts.app ? null : wanted.find((d) => d.lane === "app") ?? null,
    feed: client || (!opts.skipClient && f.live.payload < f.published),
    reload: mods.length && loads ? f.live.maps.map((m) => m.map) : staleMaps(f.live),
  };
}

const HOW: Record<Lane, string> = {
  mods: "sync the files to the server",
  server: "build arkfix + livemods off the box, verify offline, hot swap",
  panel: "build only the binary that changed, restart the website (~1 s)",
  client: "build and sign the payload, publish it",
  app: "GitHub builds OpenARK.exe, publish it and the site",
};

export function formatPlan(p: Plan): string {
  const row = (d: Due) => `  ${d.lane.padEnd(7)} ${d.files.length ? `${d.files.length} file(s) differ from ${d.base?.slice(0, 12)}, e.g. ${d.files.slice(0, 2).join(", ")}` : "what is live matches no commit here"}`;
  const out = p.due.map((d) => `${row(d)}\n          ${HOW[d.lane]}`);
  if (p.feed) out.push("  feed    the maps ask for the newest payload");
  if (p.reload.length) out.push(`  reload  ${p.reload.join(", ")}: loaded older mod files; handover, players stay on`);
  if (!out.length) out.push("  nothing: trunk is live");
  if (p.waits) out.push(`  WAITS   the app: ${p.waits.files.length} file(s) differ from ${p.waits.base}. Players get a new OpenARK.exe only with --app`);
  return out.join("\n");
}

/** `vps panel` syncs the mods too. Reuses the `ark` this run's `vps live` just built. */
export const panelArgs = (panelBin: string | null) => ["vps", "panel", ...(panelBin ? ["--bin", panelBin] : [])];
/** The payload alone unless the app was asked for: a full release replaces every player's OpenARK.exe. The app, the loader
 *  and the maps all read GitHub's latest release, so a payload needs no site deploy. */
export const clientArgs = (app: boolean, bump: string) => ["app-release", ...(app ? ["--full"] : ["--payload-only", "--no-site"]), "--bump", bump];

/** The host `ark` path from a `vps live` line `panel_bin: <path>`. */
export function parsePanelBin(line: string): string | null {
  return line.match(/(?:^|\s)panel_bin:\s*(\S+)/)?.[1] ?? null;
}

/** Per-map health-wait cap: a wedged map fails loudly instead of hanging the ship. */
export const HEALTH_WAIT_TIMEOUT_MS = 60_000;

/** Rejects with `label` after `ms`; clears the timer when `p` settles first. */
export async function withTimeout<T>(p: Promise<T>, ms: number, label: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      p,
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error(`${label} timed out after ${Math.round(ms / 1000)}s`)), ms);
      }),
    ]);
  } finally {
    if (timer) clearTimeout(timer);
  }
}

/**
 * Env for train children. A Windows `CARGO_TARGET_DIR` (`C:\Users\<name>\...`) must never leak into the
 * Linux compute spawn (offbox strips it too, belt and braces): omit it when it is a Windows path.
 */
export function trainChildEnv(root: string): Record<string, string> {
  const env: Record<string, string> = { ARK_LIVE_MAIN_WS: "1" };
  if (!/^[a-zA-Z]:[\\/]/.test(root) && !root.includes("\\")) {
    env.CARGO_TARGET_DIR = `${root.replace(/\/+$/, "")}/target`;
  }
  return env;
}

/**
 * Links the train worktree's `node_modules` to the main checkout's (junction on Windows) so
 * `wrangler` resolves from local `node_modules/.bin` instead of a cold `bunx` download (~30 s).
 * No-op when the main checkout has none or the worktree already has one. `git clean` excludes it.
 */
export function linkTrainNodeModules(main: string, wt: string, say?: (s: string) => void): boolean {
  const src = join(main, "node_modules");
  const dest = join(wt, "node_modules");
  if (!existsSync(src) || existsSync(dest)) return false;
  try {
    symlinkSync(src, dest, "junction");
    say?.(`linked train worktree node_modules -> ${src}`);
    return true;
  } catch (e) {
    say?.(`could not link node_modules (${(e as Error).message}); site deploy falls back to bunx wrangler`);
    return false;
  }
}

export interface StageTiming {
  name: string;
  lane: "prep" | "server" | "client" | "maps";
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

// ---------- git ----------

const callerRoot = resolve(import.meta.dir, "..");

function gitIn(cwd: string, args: string[], ok = false): string {
  const p = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) {
    if (ok) return "";
    throw new Error(`git ${args.join(" ")} failed (${p.exitCode}): ${p.stderr.toString().trim()}`);
  }
  return p.stdout.toString().trim();
}

/** The primary repo root shared by main and every linked worktree (holds canonical target/train.jsonl and target/train.lock). */
function canonicalRepoRoot(): string {
  const common = gitIn(callerRoot, ["rev-parse", "--path-format=absolute", "--git-common-dir"], true);
  if (common && basename(common) === ".git") return dirname(common);
  return callerRoot;
}

const mainRoot = canonicalRepoRoot();
const target = join(mainRoot, "target");
const ledgerFile = join(target, "train.jsonl");
const trainLock = join(target, "train.lock");
const trainWorktreeDir = join(target, "train-worktree");

const git = (args: string[], ok = false) => gitIn(callerRoot, args, ok);

/**
 * Syncs `<mainRoot>/target/train-worktree` to detached `sha` so `train`
 * runs from ANY checkout without touching the caller's branch or moving local `main`.
 */
function ensureTrainWorktree(sha: string, say: (s: string) => void): string {
  mkdirSync(target, { recursive: true });
  const gitFile = join(trainWorktreeDir, ".git");
  if (existsSync(gitFile)) {
    const cur = gitIn(trainWorktreeDir, ["rev-parse", "HEAD"], true);
    if (cur) {
      gitIn(trainWorktreeDir, ["reset", "--hard", "-q", sha]);
      gitIn(trainWorktreeDir, ["clean", "-fdq", "-e", "target/", "-e", "site/target/", "-e", "node_modules"], true);
      if (cur !== sha) gitIn(trainWorktreeDir, ["checkout", "--detach", "-q", sha]);
      linkTrainNodeModules(mainRoot, trainWorktreeDir, say);
      return trainWorktreeDir;
    }
    rmSync(trainWorktreeDir, { recursive: true, force: true });
  }
  gitIn(mainRoot, ["worktree", "prune"], true);
  say(`creating detached train worktree at ${trainWorktreeDir}`);
  gitIn(mainRoot, ["worktree", "add", "--detach", "-q", trainWorktreeDir, sha]);
  linkTrainNodeModules(mainRoot, trainWorktreeDir, say);
  return trainWorktreeDir;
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

/** Resolves once target/train.lock is free and taken by this train (one train ships at a time), or rejects after `timeoutMs`. */
async function holdTrainLock(run: string, timeoutMs: number, say: (s: string) => void): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  mkdirSync(target, { recursive: true });
  for (;;) {
    const r = takeLock(trainLock, { pid: process.pid, run: `train-${run}`, at: new Date().toISOString() });
    if (r.ok) return;
    if (Date.now() > deadline) throw new Error(`another train held target/train.lock for ${Math.round(timeoutMs / 60000)} min: ${r.why}`);
    await waitForLockFree(trainLock, Math.max(1000, deadline - Date.now()), "running train", say);
  }
}

/** Runs one train step, streaming every child line to console and logFile with lane tags and timestamps. */
async function runStep(opts: {
  name: Step;
  lane: "server" | "client" | "maps";
  sha: string;
  run: string;
  cwd: string;
  cmd: string[] | (() => Promise<void>);
  env?: Record<string, string>;
  recordLedger: boolean;
  say: (s: string) => void;
  log: (s: string) => void;
  timings: StageTiming[];
  /** Called with every streamed output line (e.g. to capture `panel_bin:` from `vps live`). */
  onLine?: (line: string) => void;
  /** Wall-clock cap: the child is killed and the step fails loudly instead of hanging forever. */
  timeoutMs?: number;
}): Promise<boolean> {
  const { name, lane, sha, run, cwd, cmd, env, recordLedger, say, log, timings, onLine, timeoutMs } = opts;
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
          if (line.trim()) {
            say(`  [${name}] ${line}`);
            onLine?.(line);
          }
        }
      }
      if (buf.trim()) {
        say(`  [${name}] ${buf.trim()}`);
        onLine?.(buf.trim());
      }
    };
    let timer: ReturnType<typeof setTimeout> | undefined;
    if (timeoutMs) {
      timer = setTimeout(() => {
        try {
          p.kill();
        } catch {}
      }, timeoutMs);
    }
    await Promise.all([pump(p.stdout), pump(p.stderr)]);
    if (timer) clearTimeout(timer);
    ok = (await p.exited) === 0;
    if (!ok) why = timer && timeoutMs && performance.now() - t >= timeoutMs ? `timed out after ${Math.round(timeoutMs / 1000)}s (target/train/${run}.log)` : `exit ${p.exitCode} (target/train/${run}.log)`;
  }
  const ms = Math.round(performance.now() - t);
  timings.push({ name, lane, ms, ok, detail: why });
  if (recordLedger) {
    appendFileSync(ledgerFile, JSON.stringify({ run, at: new Date().toISOString(), event: "step", step: name, sha, ok, ms, ...(why ? { why: why.slice(0, 300) } : {}) }) + "\n");
  }
  say(`[${name}] ${ok ? "ok" : "FAILED"} in ${(ms / 1000).toFixed(1)}s${why ? `: ${why}` : ""}`);
  return ok;
}

/** Every enabled map is online; maps that are not get `ark wait <map> ready` (log events, no sleeps). */
async function mapsHealthy(say: (s: string) => void): Promise<void> {
  const client = httpClient();
  type Status = { maps: { map: string; state: string; enabled?: boolean }[] };
  const down = async () => ((await client.call("/api/v1/status", {})) as Status).maps.filter((m) => m.enabled !== false && m.state !== "online");
  const waiting = await down();
  // Parallel waits with a per-map cap: serial awaits stacked every map's boot time.
  const settled = await Promise.allSettled(
    waiting.map(async (m) => {
      say(`  [health] ${m.map} is ${m.state}; waiting for it to be ready`);
      await withTimeout(client.call("/api/v1/wait", { map: m.map, until: "ready" }) as Promise<unknown>, HEALTH_WAIT_TIMEOUT_MS, `health wait for ${m.map}`);
    }),
  );
  const failed = settled.flatMap((r, i) => (r.status === "rejected" ? [`${waiting[i]!.map}: ${(r.reason as Error).message}`] : []));
  if (failed.length) throw new Error(`health waits failed: ${failed.join("; ")}`);
  const still = await down();
  if (still.length) throw new Error(`not online: ${still.map((m) => `${m.map} (${m.state})`).join(", ")}`);
}

// ---------- what is live ----------

async function readFacts(root: string, sha: string): Promise<Facts> {
  const paths = lanePaths(root);
  const dist = (p: string) => p.slice(p.indexOf("/dist/") + 6);
  const newest = git(["tag", "--list", "payload-v*"]).split("\n").filter((t) => /^payload-v\d+\.\d+\.\d+$/.test(t))
    .map((tag) => ({ tag, code: versionCode(tag.slice("payload-".length)) })).sort((a, b) => b.code - a.code)[0];
  const [live, site] = await Promise.all([
    readLiveBuild(paths.mods.map(dist)),
    fetch("https://openark.noisemakerjon.com/version.json", { cache: "no-store" }).then((r) => r.json() as Promise<{ tag: string }>),
  ]);
  const bases = { server: libsCommit(live), panel: panelCommit(live), client: newest?.tag ?? null, app: site.tag };
  const [server, panel, client, app] = await Promise.all((["server", "panel", "client", "app"] as const).map((l) => changedFiles(root, bases[l], paths[l], sha)));
  const mods = Object.fromEntries(git(["ls-tree", "-r", sha, "--", ...paths.mods]).split("\n").filter(Boolean).map((l) => {
    const [meta, file] = l.split("\t");
    return [dist(file!), meta!.split(" ")[2]!];
  }));
  return { live, bases, mods, published: newest?.code ?? 0, changed: { server: server!, panel: panel!, client: client!, app: app! } };
}

// ---------- the command ----------

async function ship(args: string[]): Promise<number> {
  const dryRun = args.includes("--dry-run");
  const app = args.includes("--app");
  const skipClient = args.includes("--skip-client");
  const bump = args.includes("--bump") ? args[args.indexOf("--bump") + 1]! : "patch";
  const run = new Date().toISOString().replace(/[:.]/g, "-");
  const t0 = performance.now();
  mkdirSync(join(target, "train"), { recursive: true });
  const logStream = dryRun ? null : createWriteStream(join(target, "train", `${run}.log`), { flags: "a" });
  const log = (s: string) => void logStream?.write(s);
  const say = (s: string) => {
    const line = `[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`;
    console.log(line);
    log(line + "\n");
  };
  if (!dryRun) {
    await holdTrainLock(run, 45 * 60_000, say);
    process.on("exit", () => {
      if (readLock(trainLock)?.pid === process.pid) releaseLock(trainLock);
    });
    for (const sig of ["SIGINT", "SIGTERM"] as const) process.on(sig, () => process.exit(130));
  }

  git(["fetch", "-q", "origin", "main", "--tags"]);
  const sha = git(["rev-parse", "origin/main"]);
  // A real ship runs from its own clean checkout of trunk; a dry run only reads, and must not move that one under a ship.
  const root = dryRun ? callerRoot : ensureTrainWorktree(sha, say);
  const facts = await readFacts(root, sha);
  const plan = planShip(facts, { app, skipClient });
  say(`trunk ${sha.slice(0, 10)} ${git(["log", "-1", "--format=%s", sha]).slice(0, 80)}\n${formatPlan(plan)}`);
  const has = (l: Lane) => plan.due.some((d) => d.lane === l);
  const client = has("client") || has("app");
  if (!client) {
    const locked = lockedOutBy(parseManifest(readFileSync(join(root, MANIFEST_FILE), "utf8")), facts.live.listed, facts.published);
    if (locked.length) throw new Error(`players would be locked out of the maps: ${locked.join("; ")}`);
  }
  if (dryRun || (!plan.due.length && !plan.feed && !plan.reload.length)) {
    say(dryRun ? "dry run: nothing changed" : "nothing to ship");
    return 0;
  }

  const timings: StageTiming[] = [{ name: "plan", lane: "prep", ms: Math.round(performance.now() - t0), ok: true }];
  const step = (name: Step, lane: "server" | "client" | "maps", cmd: string[] | (() => Promise<void>), more: { onLine?: (l: string) => void; timeoutMs?: number } = {}) =>
    runStep({ name, lane, sha, run, cwd: root, cmd: Array.isArray(cmd) ? [process.execPath, join(root, "tools", "openark.ts"), ...cmd] : cmd, env: trainChildEnv(mainRoot), recordLedger: true, say, log, timings, ...more });

  const box = async () => {
    let panelBin: string | null = null;
    if (has("server") && !(await step("server", "server", ["vps", "live", "--maps", "all"], { onLine: (l) => void (panelBin = parsePanelBin(l) ?? panelBin) }))) return false;
    return !(has("panel") || has("mods")) || step(has("panel") ? "panel" : "mods", "server", panelArgs(panelBin));
  };
  const players = async () => (!client || (await step(has("app") ? "app" : "client", "client", clientArgs(has("app"), bump)))) && (!plan.feed || step("client-feed", "client", ["vps", "sh", "--cmd", "ark client-feed"], { timeoutMs: 120_000 }));
  let ok = (await Promise.all([box(), players()])).every(Boolean);
  // Last, and only when both passed: a map with new mod files turns away players who cannot get the matching client yet.
  if (ok && plan.reload.length) {
    ok = await step("reload", "maps", async () => {
      const stale = staleMaps(await readLiveBuild(lanePaths(root).mods.map((p) => p.slice(p.indexOf("/dist/") + 6))));
      for (const map of stale) {
        const p = Bun.spawn([process.execPath, join(root, "tools", "openark.ts"), "vps", "sh", "--cmd", `ark restart ${map}`], { cwd: root, stdout: "inherit", stderr: "inherit" });
        if ((await p.exited) !== 0) throw new Error(`ark restart ${map} exited ${p.exitCode}`);
      }
      say(`  [reload] ${stale.join(", ") || "every running map already has the new files"}`);
    });
  }
  if (ok) ok = await step("health", "maps", () => mapsHealthy(say));

  const totalMs = Math.round(performance.now() - t0);
  const table = formatTimingTable(timings, totalMs);
  console.log(`\n${table}`);
  log(`\n${table}\n`);
  const why = ok ? "" : `${timings.filter((s) => !s.ok).map((s) => s.name).join(", ")} failed`;
  appendFileSync(ledgerFile, JSON.stringify({ run, at: new Date().toISOString(), event: "ship", sha, lanes: plan.due.map((d) => d.lane), ok, why, ms: totalMs }) + "\n");
  say(ok ? `live at ${sha.slice(0, 10)} in ${(totalMs / 1000).toFixed(1)}s` : `ship FAILED: ${why}`);
  return ok ? 0 : 1;
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const known = ["--dry-run", "--app", "--skip-client", "--bump", "patch", "minor"];
  const odd = args.find((a) => !known.includes(a));
  if (odd) {
    console.log(readFileSync(import.meta.path, "utf8").split("\n").slice(1, 18).map((l) => l.replace(/^\/\/ ?/, "")).join("\n"));
    process.exit(/^(-h|--help|help)$/.test(odd) ? 0 : 2);
  }
  try {
    process.exit(await ship(args));
  } catch (e) {
    console.error(`ship: ${(e as Error).message}`);
    process.exit(1);
  }
}

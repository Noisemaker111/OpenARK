#!/usr/bin/env bun
// The Windows ARK client on the VPS (Wine, headless): setup, millisecond preflight, phase-progress watchdog, warm-client lifecycle, and slot management.
import { cleanWin64Artifacts, keepArtifacts, stagePayload } from "./winclient-payload.ts";
import {
  closeSync,
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  readSync,
  renameSync,
  rmSync,
  statSync,
  symlinkSync,
  unlinkSync,
  watch,
  writeFileSync,
} from "node:fs";
import { basename, dirname, join, relative } from "node:path";
import { extractSteamInterfaces, goldbergModsDir, installServerMods, linkWorkshopMods, parseModIds, symlinkForce, wineSteamcmdDir, withholdMods } from "./goldberg.ts";

// ---------------------------------------------------------------------------
// Configuration & constants
// ---------------------------------------------------------------------------

export const DEFAULT_ROOT = "/srv/ark/winclient";
export const DEFAULT_SRV = "/srv/ark/server";
export const DEFAULT_WORKSHOP = "/srv/ark/Steam/steamapps/workshop/content/346110";
export const DEFAULT_DLL = "/srv/ark/dev-build-dll/target/x86_64-pc-windows-msvc/release/d3d11.dll";
export const DEFAULT_MEMINFO = "/proc/meminfo";
export const DEFAULT_SLOTS = 4;
export const DEFAULT_MIN_AVAIL_MB = 4096;
// With the cluster's 7 mods loaded the client was OOM-killed at 5G (anon RSS 5.04 GB in map
// load) and joined with 8G (Dec 13 2026). WINCLIENT_RAM overrides.
export const DEFAULT_CLIENT_RAM = "8G";

/** Deterministic failures that must stop the run immediately (exit 2) and never be retried. */
export const DETERMINISTIC_FAILURE_RE =
  /TravelFailure|PendingConnectionFailure|Failed to load package|Missing map|Invalid authentication token|There is already a player|ConnectionTimeout|ModDLCNotInstalled|PackageMissing|LoadMapFailure|Bad password|Invalid password|Wrong password|Password mismatch/i;

/** Additional deterministic `net_failure` reasons that must exit 2 immediately. */
export const NET_FAILURE_DETERMINISTIC_RE =
  /BuildIdMismatch|OutdatedClient|OutdatedServer|TotalConversionIDMismatch|ModMisMatch|PGTerrainMismatch|FailureReceived|NetDriver/i;

const IGNORED_MAP_DIR_RE = /^(TestMaps|PGARK|.*_sharedassets)$/i;
const IGNORED_MAP_STEM_RE =
  /^(staging|grid|perimeter|obelisks|masteribl|landscape|persistent|riversandlakes|bossarena|mainmenu|shooterentry)/i;

interface RuntimeConfig {
  root: string;
  srv: string;
  game: string;
  upload: string;
  workshop: string;
  dll: string;
  meminfo: string;
  slots: number;
  minAvailMb: number;
  ramLimit: string;
  arkBin: string;
  payload: string; // WINCLIENT_PAYLOAD: a signed folder (publish-client-dll.ts --sign-local) `run` stages into its slot only
  tinyMods: string[]; // WINCLIENT_TINY_MODS: mods this slot lacks and must download itself (SteamCMD, own folder), as Tiny does
  liveAdd: string[]; // WINCLIENT_LIVE_ADD: mods `run` adds to the testmap's live-mods.txt once the script waits on livemods_mounted
}

function loadConfig(env: NodeJS.ProcessEnv = process.env): RuntimeConfig {
  const root = env.WINCLIENT_ROOT || DEFAULT_ROOT;
  const srv = env.WINCLIENT_SRV || DEFAULT_SRV;
  const game = env.WINCLIENT_GAME || join(root, "game");
  return {
    root,
    srv,
    game,
    upload: join(root, "upload"),
    workshop: DEFAULT_WORKSHOP,
    dll: env.WINCLIENT_DLL || DEFAULT_DLL,
    meminfo: env.WINCLIENT_MEMINFO || DEFAULT_MEMINFO,
    slots: Math.max(1, Number(env.WINCLIENT_SLOTS || DEFAULT_SLOTS) || DEFAULT_SLOTS),
    minAvailMb: Math.max(0, Number(env.WINCLIENT_MIN_AVAIL_MB ?? DEFAULT_MIN_AVAIL_MB)),
    ramLimit: env.WINCLIENT_RAM || DEFAULT_CLIENT_RAM,
    arkBin: env.ARK_BIN || "/srv/ark/bin/ark",
    payload: env.WINCLIENT_PAYLOAD || "",
    tinyMods: parseModIds(env.WINCLIENT_TINY_MODS),
    liveAdd: parseModIds(env.WINCLIENT_LIVE_ADD),
  };
}

function asciiSort(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

function safeIsDir(p: string): boolean {
  try {
    return statSync(p).isDirectory();
  } catch {
    return false;
  }
}

function safeIsFile(p: string): boolean {
  try {
    return statSync(p).isFile();
  } catch {
    return false;
  }
}

function safeReaddir(p: string): string[] {
  try {
    return readdirSync(p).sort(asciiSort);
  } catch {
    return [];
  }
}

function atomicWriteText(targetPath: string, content: string): void {
  mkdirSync(dirname(targetPath), { recursive: true });
  const tmp = `${targetPath}.${process.pid}.tmp`;
  writeFileSync(tmp, content, "utf8");
  renameSync(tmp, targetPath);
}

// ---------------------------------------------------------------------------
// Pure exported functions (used by runtime AND imported directly by tests)
// ---------------------------------------------------------------------------

/**
 * Dynamically discovers installed maps under `Content/Maps`, `Content/Mods`, and
 * `SeekFreeContent/Maps` without hardcoding map names.
 */
export function listInstalledMaps(gameDir: string = loadConfig().game): string[] {
  const roots: Array<{ path: string; isMods: boolean }> = [
    { path: join(gameDir, "ShooterGame", "Content", "Maps"), isMods: false },
    { path: join(gameDir, "ShooterGame", "Content", "Mods"), isMods: true },
    { path: join(gameDir, "ShooterGame", "SeekFreeContent", "Maps"), isMods: false },
  ];
  const found = new Set<string>();

  for (const { path: root, isMods } of roots) {
    if (!safeIsDir(root)) continue;
    for (const name of safeReaddir(root)) {
      const sub = join(root, name);
      if (!safeIsDir(sub) || IGNORED_MAP_DIR_RE.test(name)) continue;
      const umaps = safeReaddir(sub).filter((f) => f.toLowerCase().endsWith(".umap") && safeIsFile(join(sub, f)));
      if (umaps.length === 0) continue;
      // Gameplay mods under Content/Mods/<numeric-id> ship a single tiny entrypoint .umap;
      // actual Workshop map mods have multiple sublevel .umap files or a named DLC folder.
      if (isMods && /^\d+$/.test(name) && umaps.length <= 1) continue;

      const base = name.replace(/(SubMaps|Official)$/i, "");
      const nameLow = name.toLowerCase();
      const baseLow = base.toLowerCase();
      let exact = "";
      let cand = "";
      for (const fname of umaps) {
        const stem = fname.slice(0, -5);
        const stemLow = stem.toLowerCase();
        if (stemLow === nameLow || stemLow === `${nameLow}_p` || stemLow === baseLow || stemLow === `${baseLow}_p`) {
          exact = stem;
          break;
        }
        if (!cand && !stem.includes("_") && !IGNORED_MAP_STEM_RE.test(stemLow)) {
          cand = stem;
        }
      }
      found.add(exact || cand || base);
    }
  }
  return [...found].sort(asciiSort);
}

/**
 * Finds the matched `.umap` path if `rawMap` is installed under `gameDir`, or `null` if absent.
 * Works dynamically for any base, DLC, SeekFree, or Workshop map.
 */
export function findInstalledMap(rawMap: string, gameDir: string = loadConfig().game): string | null {
  const req = (rawMap || "").trim().replace(/\.umap$/i, "");
  if (!req) return null;
  const low = req.toLowerCase();
  if (low === "mainmenu" || low === "shooterentry") return null;
  const stem = low.endsWith("_p") ? req.slice(0, -2) : req;
  const stemLow = stem.toLowerCase();
  const want1 = `${low}.umap`;
  const want2 = `${stemLow}_p.umap`;

  const roots = [
    join(gameDir, "ShooterGame", "Content", "Maps"),
    join(gameDir, "ShooterGame", "Content", "Mods"),
    join(gameDir, "ShooterGame", "SeekFreeContent", "Maps"),
  ];

  for (const root of roots) {
    if (!safeIsDir(root)) continue;
    const entries = safeReaddir(root);

    // 1. Top-level .umap files in root.
    for (const fname of entries) {
      if (!fname.toLowerCase().endsWith(".umap")) continue;
      const full = join(root, fname);
      if (!safeIsFile(full)) continue;
      const fl = fname.toLowerCase();
      if (fl === want1 || fl === want2) return full;
    }

    // 2. Immediate map/mod subdirectory .umap files.
    for (const name of entries) {
      const sub = join(root, name);
      if (!safeIsDir(sub)) continue;
      for (const fname of safeReaddir(sub)) {
        if (!fname.toLowerCase().endsWith(".umap")) continue;
        const full = join(sub, fname);
        if (!safeIsFile(full)) continue;
        const fl = fname.toLowerCase();
        if (fl === want1 || fl === want2) return full;
      }
    }

    // 3. Subdirectory name match (e.g. Genesis2, Aberration, TheIslandSubMaps, FjordurOfficial)
    //    containing at least one .umap file directly or one level deeper.
    for (const name of entries) {
      const sub = join(root, name);
      if (!safeIsDir(sub)) continue;
      if (/^(TestMaps|.*_sharedassets)$/i.test(name)) continue;
      const nameLow = name.toLowerCase();
      const base = name.replace(/(SubMaps|Official)$/i, "");
      const baseLow = base.toLowerCase();
      if (nameLow === low || nameLow === stemLow || baseLow === low || baseLow === stemLow) {
        const subEntries = safeReaddir(sub);
        for (const fname of subEntries) {
          if (fname.toLowerCase().endsWith(".umap") && safeIsFile(join(sub, fname))) {
            return join(sub, fname);
          }
        }
        for (const child of subEntries) {
          const nested = join(sub, child);
          if (!safeIsDir(nested)) continue;
          for (const fname of safeReaddir(nested)) {
            if (fname.toLowerCase().endsWith(".umap") && safeIsFile(join(nested, fname))) {
              return join(nested, fname);
            }
          }
        }
      }
    }
  }
  return null;
}

/** Parses `MemAvailable` (in MiB) from `/proc/meminfo` text. */
export function parseMemAvailableMb(meminfoText: string): number | null {
  const m = /^MemAvailable:\s+(\d+)/m.exec(meminfoText);
  return m ? Math.floor(Number(m[1]) / 1024) : null;
}

export interface PreflightOptions {
  map: string;
  testmap?: string;
  gameDir: string;
  dllPath: string;
  slots: number;
  minAvailMb: number;
  meminfoPath?: string;
  isWarmHealthy?: (tm: string) => boolean;
  findFreeSlot?: () => number | null;
}

export type PreflightResult =
  | {
      ok: true;
      elapsedMs: number;
      map: string;
      matchedRel: string;
      warmReuse?: string;
      freeSlot?: number;
      availRamMb?: number | null;
      dllName: string;
      summary: string;
    }
  | {
      ok: false;
      exitCode: 2;
      error: string;
    };

/**
 * Pure millisecond preflight check: installed map, non-empty DLL, warm reuse or free slot,
 * and `MemAvailable >= minAvailMb`. Returns exit code 2 (`PREFLIGHT_FAIL:`) on any failure.
 */
export function runPreflightChecks(opts: PreflightOptions): PreflightResult {
  const t0 = performance.now();
  if (!opts.map || !opts.map.trim()) {
    return { ok: false, exitCode: 2, error: "PREFLIGHT_FAIL: usage: winclient.ts preflight <map> [testmap]" };
  }

  // 1. Dynamic installed-map check.
  const matched = findInstalledMap(opts.map, opts.gameDir);
  if (!matched) {
    const installed = listInstalledMaps(opts.gameDir);
    const listStr = installed.length > 0 ? installed.join(", ") : `(none found under ${join(opts.gameDir, "ShooterGame", "Content")})`;
    return {
      ok: false,
      exitCode: 2,
      error: `PREFLIGHT_FAIL: map '${opts.map}' is not installed on VPS client (installed: ${listStr})`,
    };
  }

  // 2. Client DLL present and non-empty.
  let dllSize = 0;
  try {
    dllSize = statSync(opts.dllPath).size;
  } catch {
    dllSize = 0;
  }
  if (dllSize <= 0) {
    return {
      ok: false,
      exitCode: 2,
      error: `PREFLIGHT_FAIL: client DLL missing or empty at ${opts.dllPath} (run 'bun tools/vps.ts build dll')`,
    };
  }

  const matchedRel = relative(opts.gameDir, matched).replace(/\\/g, "/");
  const dllName = basename(opts.dllPath);

  // If reusing an already-warm healthy client for this testmap, no new slot or RAM is needed.
  if (opts.testmap && opts.isWarmHealthy?.(opts.testmap)) {
    const elapsedMs = Math.round(performance.now() - t0);
    return {
      ok: true,
      elapsedMs,
      map: opts.map,
      matchedRel,
      warmReuse: opts.testmap,
      dllName,
      summary: `[preflight] ok (${elapsedMs} ms): map=${opts.map} (${matchedRel}) warm_reuse=${opts.testmap} dll=${dllName}`,
    };
  }

  // 3. Free client slot check.
  const freeSlot = opts.findFreeSlot ? opts.findFreeSlot() : 1;
  if (freeSlot === null) {
    return {
      ok: false,
      exitCode: 2,
      error: `PREFLIGHT_FAIL: all ${opts.slots} client slots are busy (WINCLIENT_SLOTS raises it)`,
    };
  }

  // 4. Free RAM check (MemAvailable >= WINCLIENT_MIN_AVAIL_MB, default 4096 MiB).
  let availRamMb: number | null = null;
  if (opts.meminfoPath && existsSync(opts.meminfoPath)) {
    try {
      availRamMb = parseMemAvailableMb(readFileSync(opts.meminfoPath, "utf8"));
    } catch {
      availRamMb = null;
    }
    if (availRamMb !== null && availRamMb < opts.minAvailMb) {
      return {
        ok: false,
        exitCode: 2,
        error: `PREFLIGHT_FAIL: insufficient free RAM (${availRamMb} MiB available < ${opts.minAvailMb} MiB required; override WINCLIENT_MIN_AVAIL_MB)`,
      };
    }
  }

  const elapsedMs = Math.round(performance.now() - t0);
  const ramLabel = availRamMb !== null ? `${availRamMb}MiB` : "0MiB";
  return {
    ok: true,
    elapsedMs,
    map: opts.map,
    matchedRel,
    freeSlot,
    availRamMb,
    dllName,
    summary: `[preflight] ok (${elapsedMs} ms): map=${opts.map} (${matchedRel}) free_slot=${freeSlot} avail_ram=${ramLabel} dll=${dllName}`,
  };
}

/** Redacts `Password=...` query parameters before printing diagnostics. */
export function redactPassword(msg: string): string {
  return msg.replace(/(Password=)[^? ]+/g, "$1***");
}

export interface DiagEvent {
  kind: string;
  msg: string;
  safeMsg: string;
}

/** Parses one JSONL diagnostic line from `ark-render-diag.jsonl`. */
export function parseDiagLine(line: string): DiagEvent | null {
  const trimmed = line.trim();
  if (!trimmed) return null;
  try {
    const obj = JSON.parse(trimmed) as { kind?: unknown; msg?: unknown };
    if (!obj || typeof obj !== "object") return null;
    const kind = obj.kind == null ? "" : String(obj.kind);
    if (!kind) return null;
    const msg = (obj.msg == null ? "" : String(obj.msg)).replace(/[\r\n\t]+/g, " ");
    return { kind, msg, safeMsg: redactPassword(msg) };
  } catch {
    return null;
  }
}

export interface FailureClassification {
  deterministic: boolean;
  exitCode: 1 | 2;
  verdict: string;
}

/**
 * Classifies an immediate diagnostic failure event.
 * Returns `null` if the event is not a failure.
 */
export function classifyFailure(
  kind: string,
  msg: string,
  opts?: { joinSent?: boolean },
): FailureClassification | null {
  const safeMsg = redactPassword(msg);

  if (kind === "travel_failure") {
    return { deterministic: true, exitCode: 2, verdict: `DETERMINISTIC_FAIL: travel_failure: ${safeMsg}` };
  }
  if (kind === "net_failure") {
    if (DETERMINISTIC_FAILURE_RE.test(msg) || NET_FAILURE_DETERMINISTIC_RE.test(msg)) {
      return { deterministic: true, exitCode: 2, verdict: `DETERMINISTIC_FAIL: net_failure: ${safeMsg}` };
    }
    return { deterministic: false, exitCode: 1, verdict: `net_failure: ${safeMsg}` };
  }
  if (kind === "failed") {
    if (DETERMINISTIC_FAILURE_RE.test(msg) || /unknown step/i.test(msg)) {
      return { deterministic: true, exitCode: 2, verdict: `DETERMINISTIC_FAIL: ${safeMsg}` };
    }
    return { deterministic: false, exitCode: 1, verdict: safeMsg };
  }
  if (kind === "exception") {
    return { deterministic: false, exitCode: 1, verdict: `exception: ${safeMsg}` };
  }

  if (DETERMINISTIC_FAILURE_RE.test(msg)) {
    return { deterministic: true, exitCode: 2, verdict: `DETERMINISTIC_FAIL: ${kind}: ${safeMsg}` };
  }
  if (kind === "bench" && msg.includes("unknown step")) {
    return { deterministic: true, exitCode: 2, verdict: `DETERMINISTIC_FAIL: ${safeMsg}` };
  }

  // Bounce back to MainMenu after join_sent = travel failed / missing map / kicked.
  // Stale alive/hitch/heartbeat/busy snapshots repeat cached MainMenu during handshake/load,
  // so only non-heartbeat events trigger bounce detection.
  if (opts?.joinSent && kind !== "alive" && kind !== "hitch" && kind !== "heartbeat" && kind !== "busy") {
    if (kind === "bench_at_menu" || /MainMenu/i.test(msg)) {
      return {
        deterministic: true,
        exitCode: 2,
        verdict: `DETERMINISTIC_FAIL: bounced back to MainMenu after join_sent (${safeMsg})`,
      };
    }
  }

  return null;
}

/** Extracts the real last error line from diag JSONL, ShooterGame.log, or ark-render.log. */
export function extractLastClientError(win64Dir: string): string | null {
  const diagPath = join(win64Dir, "ark-render-diag.jsonl");
  if (existsSync(diagPath)) {
    try {
      let last = "";
      for (const line of readFileSync(diagPath, "utf8").split(/\r?\n/)) {
        const ev = parseDiagLine(line);
        if (!ev) continue;
        if (
          ev.kind === "exit_requested" ||
          ev.kind === "exception" ||
          ev.kind === "failed" ||
          ev.kind === "travel_failure" ||
          ev.kind === "net_failure"
        ) {
          last = `${ev.kind}: ${ev.safeMsg}`;
        }
      }
      if (last) return last;
    } catch {}
  }

  const sgLog = join(win64Dir, "..", "..", "Saved", "Logs", "ShooterGame.log");
  if (existsSync(sgLog)) {
    try {
      const lines = readFileSync(sgLog, "utf8").split(/\r?\n/).filter((l) => l.trim().length > 0);
      const errRe = /error|fatal|assert|travel|failure|missing|failed to load|exception/i;
      const hit = [...lines].reverse().find((l) => errRe.test(l)) ?? lines[lines.length - 1];
      if (hit) return `ShooterGame.log: ${hit}`;
    } catch {}
  }

  const arLog = join(win64Dir, "ark-render.log");
  if (existsSync(arLog)) {
    try {
      const lines = readFileSync(arLog, "utf8").split(/\r?\n/).filter((l) => l.trim().length > 0);
      const errRe = /error|fatal|fail|exception|crash|timeout/i;
      const hit = [...lines].reverse().find((l) => errRe.test(l)) ?? lines[lines.length - 1];
      if (hit) return `ark-render.log: ${hit}`;
    } catch {}
  }

  return null;
}

export type WatchMode = "warm" | "run";
export type ClientPhase = "boot" | "menu" | "join_sent" | "map_loading" | "in_world";

export interface WatchdogBudgets {
  bootS?: number;
  menuS?: number;
  joinS?: number;
  loadS?: number;
  silenceS?: number;
  runS?: number;
}

export interface WatchdogOptions {
  mode: WatchMode;
  startMs?: number;
  budgets?: WatchdogBudgets;
}

export interface WatchVerdict {
  done: true;
  ok: boolean;
  exitCode: 0 | 1 | 2;
  verdict: string;
  phase: ClientPhase;
  logLine?: string;
}

export interface WatchProgress {
  done: false;
  phase: ClientPhase;
  nextDeadlineMs: number;
  logLine?: string;
}

export type WatchOutcome = WatchVerdict | WatchProgress;

export interface PhaseWatchdog {
  phase(): ClientPhase;
  verdict(): WatchVerdict | null;
  nextDeadlineMs(): number;
  checkDeadlines(nowMs?: number): WatchOutcome;
  onLine(rawLine: string, nowMs?: number): WatchOutcome;
  onEof(win64Dir?: string): WatchVerdict;
}

/**
 * Pure monotonic phase-progress watchdog state machine.
 * Heartbeats (`alive|hitch|heartbeat|busy`) NEVER reset wall-clock phase deadlines.
 * `map_loading` is anchored once to `join_t + loadS` so repeated `busy` events cannot extend it.
 */
export function createPhaseWatchdog(opts: WatchdogOptions): PhaseWatchdog {
  const mode = opts.mode;
  const startMs = opts.startMs ?? Date.now();
  const bootS = opts.budgets?.bootS ?? (Number(process.env.WINCLIENT_BOOT_BUDGET_S) || 60);
  const menuS = opts.budgets?.menuS ?? (Number(process.env.WINCLIENT_MENU_BUDGET_S) || 60);
  const joinS = opts.budgets?.joinS ?? (Number(process.env.WINCLIENT_JOIN_BUDGET_S) || 60);
  const loadS = opts.budgets?.loadS ?? (Number(process.env.WINCLIENT_LOAD_BUDGET_S) || 600);
  const silenceS = opts.budgets?.silenceS ?? (Number(process.env.WINCLIENT_SILENCE_BUDGET_S) || 90);
  const runS = opts.budgets?.runS ?? (Number(process.env.WINCLIENT_RUN_BUDGET_S) || 0);

  let phase: ClientPhase = "boot";
  let phaseStartMs = startMs;
  let phaseBudgetMs = bootS * 1000;
  let phaseDeadlineMs = startMs + phaseBudgetMs;
  let joinMs: number | null = null;
  let lastEventMs = startMs;
  let finalVerdict: WatchVerdict | null = null;

  const finish = (v: WatchVerdict): WatchVerdict => {
    finalVerdict = v;
    return v;
  };

  const computeNextDeadline = (): number => {
    let next = lastEventMs + silenceS * 1000;
    if (phase !== "in_world") {
      if (phaseDeadlineMs < next) next = phaseDeadlineMs;
    } else if (runS > 0) {
      const runDl = startMs + runS * 1000;
      if (runDl < next) next = runDl;
    }
    return next;
  };

  const formatLine = (nowMs: number, p: ClientPhase, kind: string, safeMsg: string): string => {
    const dtS = Math.max(0, Math.floor((nowMs - startMs) / 1000));
    return `[${String(dtS).padStart(5)}s] [${p}] ${kind}: ${safeMsg}`;
  };

  const checkPhaseAndRunDeadlines = (nowMs: number): WatchVerdict | null => {
    if (phase !== "in_world" && nowMs >= phaseDeadlineMs) {
      const verdict =
        phase === "map_loading" && joinMs !== null
          ? `phase 'map_loading' timed out after ${Math.floor((nowMs - joinMs) / 1000)} s from join_sent (budget ${loadS} s)`
          : `phase '${phase}' timed out after ${Math.floor((nowMs - phaseStartMs) / 1000)} s (budget ${Math.floor(phaseBudgetMs / 1000)} s)`;
      return finish({ done: true, ok: false, exitCode: 1, verdict, phase });
    }
    if (phase === "in_world" && runS > 0 && nowMs - startMs >= runS * 1000) {
      return finish({
        done: true,
        ok: false,
        exitCode: 1,
        verdict: `run exceeded WINCLIENT_RUN_BUDGET_S (${runS} s)`,
        phase,
      });
    }
    return null;
  };

  const checkDeadlines = (nowMs = Date.now()): WatchOutcome => {
    if (finalVerdict) return finalVerdict;
    const dlHit = checkPhaseAndRunDeadlines(nowMs);
    if (dlHit) return dlHit;
    if (nowMs - lastEventMs >= silenceS * 1000) {
      return finish({
        done: true,
        ok: false,
        exitCode: 1,
        verdict: `no event from the game for ${silenceS} s (phase '${phase}'): hung`,
        phase,
      });
    }
    return { done: false, phase, nextDeadlineMs: computeNextDeadline() };
  };

  const onLine = (rawLine: string, nowMs = Date.now()): WatchOutcome => {
    if (finalVerdict) return finalVerdict;

    // Enforce phase/run wall-clock deadlines BEFORE accepting heartbeats so continuous
    // hitch/alive spam can never slip past a phase deadline.
    const dlHit = checkPhaseAndRunDeadlines(nowMs);
    if (dlHit) return dlHit;
    lastEventMs = nowMs;

    const ev = parseDiagLine(rawLine);
    if (!ev) return { done: false, phase, nextDeadlineMs: computeNextDeadline() };

    // 1. Immediate (<1 s) failure checks in every phase.
    const fail = classifyFailure(ev.kind, ev.msg, { joinSent: joinMs !== null });
    if (fail) {
      return finish({
        done: true,
        ok: false,
        exitCode: fail.exitCode,
        verdict: fail.verdict,
        phase,
        logLine: formatLine(nowMs, phase, ev.kind, ev.safeMsg),
      });
    }

    // 2. Terminal success events.
    if (mode === "warm" && ev.kind === "serve_ready") {
      return finish({
        done: true,
        ok: true,
        exitCode: 0,
        verdict: "ok",
        phase,
        logLine: formatLine(nowMs, phase, ev.kind, ev.safeMsg),
      });
    }
    if (mode === "run" && ev.kind === "done") {
      return finish({
        done: true,
        ok: true,
        exitCode: 0,
        verdict: "ok",
        phase,
        logLine: formatLine(nowMs, phase, ev.kind, ev.safeMsg),
      });
    }

    // 3. Noisy heartbeat events: NEVER reset phase deadlines.
    if (ev.kind === "alive" || ev.kind === "hitch" || ev.kind === "heartbeat") {
      return { done: false, phase, nextDeadlineMs: computeNextDeadline() };
    }
    if (ev.kind === "busy") {
      // Under Wine, LoadMap blocks the game thread synchronously after join_sent and emits
      // only `busy: game thread busy for N s`. Transition join_sent -> map_loading once,
      // anchored to joinMs + loadS (subsequent busy events NEVER extend the deadline).
      if (phase === "join_sent" && joinMs !== null && /game thread busy/i.test(ev.msg)) {
        phase = "map_loading";
        phaseStartMs = nowMs;
        phaseBudgetMs = loadS * 1000;
        phaseDeadlineMs = joinMs + loadS * 1000;
        const dtS = Math.max(0, Math.floor((nowMs - startMs) / 1000));
        return {
          done: false,
          phase,
          nextDeadlineMs: computeNextDeadline(),
          logLine: `[${String(dtS).padStart(5)}s] [map_loading] map load started (${ev.safeMsg}; budget ${loadS}s from join_sent)`,
        };
      }
      return { done: false, phase, nextDeadlineMs: computeNextDeadline() };
    }

    // 4. Forward monotonic phase transitions (never reset deadlines on repeated states).
    if (phase === "boot") {
      if (ev.kind === "join" || (ev.kind === "bench" && ev.msg.startsWith("joining "))) {
        phase = "join_sent";
        phaseStartMs = nowMs;
        joinMs = nowMs;
        phaseBudgetMs = joinS * 1000;
        phaseDeadlineMs = nowMs + phaseBudgetMs;
      } else if (
        ev.kind === "bench_at_menu" ||
        (ev.kind === "bench" && /the game shows |at MainMenu|waiting on step 1: Join/i.test(ev.msg))
      ) {
        phase = "menu";
        phaseStartMs = nowMs;
        phaseBudgetMs = menuS * 1000;
        phaseDeadlineMs = nowMs + phaseBudgetMs;
      }
    } else if (phase === "menu") {
      if (ev.kind === "join" || (ev.kind === "bench" && ev.msg.startsWith("joining "))) {
        phase = "join_sent";
        phaseStartMs = nowMs;
        joinMs = nowMs;
        phaseBudgetMs = joinS * 1000;
        phaseDeadlineMs = nowMs + phaseBudgetMs;
      }
    } else if (phase === "join_sent") {
      if (ev.kind === "bench") {
        if (/the game shows /i.test(ev.msg) && !/the game shows (MainMenu|no map)/i.test(ev.msg)) {
          if (mode === "run" && /joined to a server/i.test(ev.msg)) {
            phase = "in_world";
            phaseStartMs = nowMs;
          } else {
            phase = "map_loading";
            phaseStartMs = nowMs;
            phaseBudgetMs = loadS * 1000;
            phaseDeadlineMs = (joinMs ?? nowMs) + phaseBudgetMs;
          }
        } else if (/loading starts/i.test(ev.msg)) {
          phase = "map_loading";
          phaseStartMs = nowMs;
          phaseBudgetMs = loadS * 1000;
          phaseDeadlineMs = (joinMs ?? nowMs) + phaseBudgetMs;
        }
      }
    } else if (phase === "map_loading") {
      if (
        mode === "run" &&
        ev.kind === "bench" &&
        /the game shows /i.test(ev.msg) &&
        !/the game shows (MainMenu|no map)/i.test(ev.msg)
      ) {
        phase = "in_world";
        phaseStartMs = nowMs;
      }
    }

    return {
      done: false,
      phase,
      nextDeadlineMs: computeNextDeadline(),
      logLine: formatLine(nowMs, phase, ev.kind, ev.safeMsg),
    };
  };

  const onEof = (win64Dir?: string): WatchVerdict => {
    if (finalVerdict) return finalVerdict;
    const errHint = win64Dir ? extractLastClientError(win64Dir) : null;
    if (errHint) {
      const base = `the game exited early in phase '${phase}' (${errHint})`;
      if (DETERMINISTIC_FAILURE_RE.test(errHint)) {
        return finish({ done: true, ok: false, exitCode: 2, verdict: `DETERMINISTIC_FAIL: ${base}`, phase });
      }
      return finish({ done: true, ok: false, exitCode: 1, verdict: base, phase });
    }
    return finish({ done: true, ok: false, exitCode: 1, verdict: `the game exited early in phase '${phase}'`, phase });
  };

  return {
    phase: () => phase,
    verdict: () => finalVerdict,
    nextDeadlineMs: computeNextDeadline,
    checkDeadlines,
    onLine,
    onEof,
  };
}

/** Ensures `InitialConnectTimeout=1800.0` and `ConnectionTimeout=1800.0` under `[/Script/OnlineSubsystemUtils.IpNetDriver]`. */
export function patchEngineIniTimeouts(content: string): string {
  const section = "[/Script/OnlineSubsystemUtils.IpNetDriver]";
  const lines = content.replace(/\r\n/g, "\n").split("\n");
  const out: string[] = [];
  let inserted = false;
  for (const raw of lines) {
    const line = raw.replace(/\r$/, "");
    if (/^(InitialConnectTimeout|ConnectionTimeout)=/.test(line)) continue;
    out.push(line);
    if (line === section) {
      out.push("InitialConnectTimeout=1800.0", "ConnectionTimeout=1800.0");
      inserted = true;
    }
  }
  if (!inserted) {
    if (out.length > 0 && out[out.length - 1] !== "") out.push("");
    out.push(section, "InitialConnectTimeout=1800.0", "ConnectionTimeout=1800.0");
  }
  return out.join("\n").replace(/\n*$/, "\n");
}

export function slotOf(unit: string): string {
  const rest = unit.startsWith("winclient-") ? unit.slice("winclient-".length) : unit;
  const dash = rest.indexOf("-");
  return dash >= 0 ? rest.slice(0, dash) : rest;
}

// ---------------------------------------------------------------------------
// VPS runtime helpers (systemd-run, Wine, flock, fs.watch + watch-run)
// ---------------------------------------------------------------------------

function slotDir(cfg: RuntimeConfig, slot: string | number): string {
  return join(cfg.root, "slots", String(slot));
}

function warmMetaPath(cfg: RuntimeConfig, tm: string): string {
  return join(cfg.root, "warm", `${tm}.json`);
}

function wineEnv(cfg: RuntimeConfig, extra?: Record<string, string>): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(process.env)) {
    if (v !== undefined) env[k] = v;
  }
  const wineBin = join(cfg.root, "wine", "bin");
  if (existsSync(join(wineBin, "wine"))) {
    env.PATH = `${wineBin}:${env.PATH || "/usr/local/bin:/usr/bin:/bin"}`;
    if (!env.WINEFSYNC) env.WINEFSYNC = "1";
  }
  return { ...env, ...extra };
}

function execSyncChecked(
  cmd: string[],
  opts?: { env?: Record<string, string>; quiet?: boolean; allowFail?: boolean },
): { exitCode: number; stdout: string; stderr: string } {
  const proc = Bun.spawnSync(cmd, {
    env: opts?.env ?? (process.env as Record<string, string>),
    stdout: "pipe",
    stderr: "pipe",
  });
  const stdout = proc.stdout.toString();
  const stderr = proc.stderr.toString();
  if (proc.exitCode !== 0 && !opts?.allowFail) {
    throw new Error(`${cmd.join(" ")} exited ${proc.exitCode}: ${stderr.trim() || stdout.trim()}`);
  }
  return { exitCode: proc.exitCode, stdout, stderr };
}

function isUnitActive(unit: string): boolean {
  if (!unit) return false;
  const r = execSyncChecked(["systemctl", "--user", "is-active", "--quiet", unit], { allowFail: true });
  return r.exitCode === 0;
}

function activeUnitsForPattern(pattern: string): string[] {
  const r = execSyncChecked(
    ["systemctl", "--user", "list-units", "--state=active,activating,deactivating", "--no-legend", "--plain", pattern],
    { allowFail: true },
  );
  if (r.exitCode !== 0) return [];
  return r.stdout
    .split(/\r?\n/)
    .map((l) => l.trim().split(/\s+/)[0])
    .filter(Boolean);
}

function unitMainPid(unit: string): number {
  const r = execSyncChecked(["systemctl", "--user", "show", "-p", "MainPID", "--value", unit], { allowFail: true });
  const pid = Number(r.stdout.trim());
  return Number.isFinite(pid) && pid > 0 ? pid : 0;
}

function isSlotLockFree(lockPath: string): boolean {
  mkdirSync(dirname(lockPath), { recursive: true });
  const r = execSyncChecked(["flock", "-n", lockPath, "true"], { allowFail: true });
  return r.exitCode === 0;
}

interface SlotLease {
  slot: number;
  release: () => void;
}

/**
 * Acquires a non-blocking OS `flock` lease on the first free slot (`1..SLOTS`)
 * using a zero-CPU `flock -n <lock> sh -c 'printf OK; exec cat'` holder whose
 * lock is automatically released by the kernel if this process dies.
 */
async function acquireFreeSlot(cfg: RuntimeConfig): Promise<SlotLease | null> {
  mkdirSync(join(cfg.root, "slots"), { recursive: true });
  for (let n = 1; n <= cfg.slots; n++) {
    if (activeUnitsForPattern(`winclient-${n}-*`).length > 0) continue;
    const lockPath = join(cfg.root, "slots", `${n}.lock`);
    const holder = Bun.spawn(["flock", "-n", lockPath, "/bin/sh", "-c", "printf OK; exec cat"], {
      stdin: "pipe",
      stdout: "pipe",
      stderr: "ignore",
    });
    const reader = holder.stdout.getReader();
    let gotOk = false;
    try {
      const { value } = await reader.read();
      if (value && Buffer.from(value).toString("utf8").includes("OK")) gotOk = true;
    } catch {
      gotOk = false;
    } finally {
      reader.releaseLock();
    }
    if (gotOk) {
      // Re-check unit state after holding flock to eliminate race with concurrent launcher.
      if (activeUnitsForPattern(`winclient-${n}-*`).length === 0) {
        let released = false;
        const release = () => {
          if (released) return;
          released = true;
          try {
            holder.stdin.end();
          } catch {}
          try {
            holder.kill();
          } catch {}
        };
        return { slot: n, release };
      }
      try {
        holder.stdin.end();
      } catch {}
      try {
        holder.kill();
      } catch {}
    } else {
      await holder.exited.catch(() => {});
    }
  }
  return null;
}

function findFirstFreeSlotSync(cfg: RuntimeConfig): number | null {
  mkdirSync(join(cfg.root, "slots"), { recursive: true });
  for (let n = 1; n <= cfg.slots; n++) {
    if (activeUnitsForPattern(`winclient-${n}-*`).length > 0) continue;
    if (isSlotLockFree(join(cfg.root, "slots", `${n}.lock`))) return n;
  }
  return null;
}

interface WarmMeta {
  unit: string;
  slot: number;
  win64: string;
  testmap: string;
}

function readWarmMeta(cfg: RuntimeConfig, tm: string): WarmMeta | null {
  const p = warmMetaPath(cfg, tm);
  if (!existsSync(p)) return null;
  try {
    return JSON.parse(readFileSync(p, "utf8")) as WarmMeta;
  } catch {
    return null;
  }
}

interface BenchStatusJson {
  serving?: boolean;
  in_body?: boolean;
  connected?: boolean;
  map?: string;
  ticks?: number;
  unix_s?: number;
  [key: string]: unknown;
}

function readBenchStatus(win64: string): BenchStatusJson | null {
  const p = join(win64, "ark-bench-status.json");
  if (!existsSync(p)) return null;
  try {
    return JSON.parse(readFileSync(p, "utf8")) as BenchStatusJson;
  } catch {
    return null;
  }
}

function warmIsHealthy(cfg: RuntimeConfig, tm: string): boolean {
  if (!tm) return false;
  const meta = readWarmMeta(cfg, tm);
  if (!meta?.unit || !meta?.win64) return false;
  if (!isUnitActive(meta.unit)) return false;
  const st = readBenchStatus(meta.win64);
  if (!st || st.serving !== true || st.in_body !== true) return false;
  const nowS = Math.floor(Date.now() / 1000);
  return nowS - Number(st.unix_s || 0) <= 20;
}

function basePrefix(cfg: RuntimeConfig): void {
  const prefix = join(cfg.root, "prefix");
  if (existsSync(join(prefix, "system.reg"))) return;
  const env = wineEnv(cfg, { WINEPREFIX: prefix, WINEDEBUG: "-all" });
  execSyncChecked(["wineboot", "-i"], { env, allowFail: true });
  execSyncChecked(["wine", "reg", "add", "HKCU\\Software\\Wine\\Drivers", "/v", "Graphics", "/d", "null", "/f"], {
    env,
    allowFail: true,
  });
  execSyncChecked(["wine", "reg", "add", "HKCU\\Software\\Wine\\Drivers", "/v", "Audio", "/d", "", "/f"], {
    env,
    allowFail: true,
  });
  execSyncChecked(["wineserver", "-w"], { env, allowFail: true });
}

function slotReady(cfg: RuntimeConfig, slot: string | number): void {
  const d = slotDir(cfg, slot);
  const p = join(d, "prefix");
  const g = join(d, "game");
  basePrefix(cfg);
  if (!existsSync(join(p, "system.reg"))) {
    rmSync(p, { recursive: true, force: true });
    mkdirSync(p, { recursive: true });
    execSyncChecked(["cp", "-al", join(cfg.root, "prefix", "drive_c"), join(p, "drive_c")]);
    rmSync(join(p, "drive_c", "users"), { recursive: true, force: true });
    execSyncChecked(["cp", "-a", join(cfg.root, "prefix", "drive_c", "users"), join(p, "drive_c", "users")]);
    const regFiles = safeReaddir(join(cfg.root, "prefix"))
      .filter((f) => f.endsWith(".reg"))
      .map((f) => join(cfg.root, "prefix", f));
    execSyncChecked(["cp", "-a", join(cfg.root, "prefix", "dosdevices"), ...regFiles, p]);
    const stamp = join(cfg.root, "prefix", ".update-timestamp");
    if (existsSync(stamp)) execSyncChecked(["cp", "-a", stamp, p], { allowFail: true });
  }
  rmSync(g, { recursive: true, force: true });
  execSyncChecked(["cp", "-a", cfg.game, g]);
  const linked = linkWorkshopMods(goldbergModsDir(g), cfg.workshop);
  const installed = installServerMods(join(g, "ShooterGame", "Content", "Mods"), join(cfg.srv, "ShooterGame", "Content", "Mods"));
  console.log(`[slot ${slot}] ${installed.length} server mod(s) installed, ${linked.length} Workshop item(s) linked`);
  const logsDir = join(g, "ShooterGame", "Saved", "Logs");
  rmSync(logsDir, { recursive: true, force: true });
  mkdirSync(logsDir, { recursive: true });

  // The map load blocks for ~6 minutes, and the client's own connection then times out
  // (300 s in DefaultEngine.ini) the moment the load ends: PendingConnectionFailure on
  // every first join (2026-12-07). Off-PC testmaps wait as long on the server side.
  const iniPath = join(g, "ShooterGame", "Saved", "Config", "WindowsNoEditor", "Engine.ini");
  const currentIni = existsSync(iniPath) ? readFileSync(iniPath, "utf8") : "";
  atomicWriteText(iniPath, patchEngineIniTimeouts(currentIni));
}

function startUnit(cfg: RuntimeConfig, unit: string, gameArgs: string[]): void {
  const slot = slotOf(unit);
  const d = slotDir(cfg, slot);
  if (!existsSync(join(d, "game"))) slotReady(cfg, slot);
  // Tiny mode: the withheld mods are gone from the slot, so a live add runs the payload's own
  // anonymous-SteamCMD job and unpacks into the slot's empty Content/Mods before mounting.
  // DEAD-END: a fresh per-slot SteamCMD folder: 32-bit steamcmd.exe crashes at start in the
  // slots' wow64 Wine (unimplemented advapi32.SystemFunction036, exit 0x80000100, Dec 14 2026),
  // so the job reads the shared SteamCMD tree; the network half is proven on Windows
  // (modsync::anon live_steamcmd_job_installs_structures_plus).
  const steamcmdDir = wineSteamcmdDir(cfg.workshop);
  if (cfg.tinyMods.length) {
    const gone = withholdMods(join(d, "game"), cfg.tinyMods);
    console.log(`[slot ${slot}] Tiny mode: withheld [${cfg.tinyMods.join(",")}] (removed ${gone.length}); the payload downloads and unpacks them itself`);
  }
  const env = wineEnv(cfg, { WINEPREFIX: join(d, "prefix") });
  execSyncChecked(["wineserver", "-k"], { env, allowFail: true });
  const win64 = join(d, "game", "ShooterGame", "Binaries", "Win64");
  const fsync = env.WINEFSYNC || "0";
  const winedebug = env.WINEDEBUG || "-all";
  execSyncChecked(
    [
      "systemd-run",
      "--user",
      "--quiet",
      `--unit=${unit}`,
      "--collect",
      "-p",
      `MemoryMax=${cfg.ramLimit}`,
      "-p",
      "MemorySwapMax=0",
      "-p",
      "OOMScoreAdjust=1000",
      "-p",
      "Nice=10",
      "-p",
      "TimeoutStopSec=10",
      `--working-directory=${win64}`,
      "-E",
      `WINEPREFIX=${join(d, "prefix")}`,
      "-E",
      `PATH=${env.PATH}`,
      "-E",
      `WINEFSYNC=${fsync}`,
      "-E",
      `WINEDEBUG=${winedebug}`,
      "-E",
      "WINEDLLOVERRIDES=d3d11=n,b",
      "-E",
      `OPENARK_STEAMCMD_DIR=${steamcmdDir}`,
      "/bin/sh",
      "-c",
      'wine ShooterGame.exe "$@"; s=$?; wineserver -k; exit $s',
      "sh",
      ...gameArgs,
    ],
    { env },
  );
}

function stopUnit(cfg: RuntimeConfig, unit: string): void {
  if (!unit) return;
  execSyncChecked(["systemctl", "--user", "stop", unit], { allowFail: true });
  const slot = slotOf(unit);
  const prefix = join(slotDir(cfg, slot), "prefix");
  if (existsSync(prefix)) {
    execSyncChecked(["wineserver", "-k"], { env: wineEnv(cfg, { WINEPREFIX: prefix }), allowFail: true });
  }
}

/**
 * Streams `ark-render-diag.jsonl` via OS `fs.watch` (inotify on Linux) and detects unit exit
 * via kernel `watch-run wait --pid` (zero sleep loops, zero bare `tail -f`).
 */
async function streamUnitDiag(
  unit: string,
  win64Dir: string,
  opts: {
    onLine: (line: string) => boolean; // return true to stop streaming early
    onDeadlineCheck?: () => { done: boolean; nextDeadlineMs: number };
    onUnitExit?: () => void;
  },
): Promise<void> {
  const diagPath = join(win64Dir, "ark-render-diag.jsonl");
  let offset = 0;
  let partial = "";
  let settled = false;
  let deadlineTimer: ReturnType<typeof setTimeout> | null = null;
  let pidWatcher: ReturnType<typeof Bun.spawn> | null = null;
  let watcher: ReturnType<typeof watch> | null = null;

  await new Promise<void>((resolveDone) => {
    const cleanup = () => {
      if (settled) return;
      settled = true;
      if (deadlineTimer) clearTimeout(deadlineTimer);
      try {
        watcher?.close();
      } catch {}
      try {
        pidWatcher?.kill();
      } catch {}
      resolveDone();
    };

    const armDeadline = () => {
      if (settled || !opts.onDeadlineCheck) return;
      if (deadlineTimer) clearTimeout(deadlineTimer);
      const st = opts.onDeadlineCheck();
      if (st.done) {
        cleanup();
        return;
      }
      const waitMs = Math.max(10, Math.min(st.nextDeadlineMs - Date.now(), 60_000));
      deadlineTimer = setTimeout(() => {
        drain();
        armDeadline();
      }, waitMs);
    };

    const drain = () => {
      if (settled || !existsSync(diagPath)) return;
      try {
        const size = statSync(diagPath).size;
        if (size < offset) {
          offset = 0;
          partial = "";
        }
        if (size <= offset) return;
        const len = size - offset;
        const buf = Buffer.allocUnsafe(len);
        const fd = openSync(diagPath, "r");
        try {
          readSync(fd, buf, 0, len, offset);
        } finally {
          closeSync(fd);
        }
        offset = size;
        partial += buf.toString("utf8");
        const lines = partial.split("\n");
        partial = lines.pop() ?? "";
        for (const raw of lines) {
          if (opts.onLine(raw)) {
            cleanup();
            return;
          }
        }
      } catch {}
    };

    watcher = watch(win64Dir, (_, filename) => {
      if (settled) return;
      if (!filename || filename === "ark-render-diag.jsonl") {
        drain();
        armDeadline();
      }
    });

    const pid = unitMainPid(unit);
    if (pid > 0) {
      pidWatcher = Bun.spawn(["watch-run", "wait", "--pid", String(pid), "--stall", "0", "--quiet"], {
        stdin: "ignore",
        stdout: "ignore",
        stderr: "ignore",
      });
      pidWatcher.exited.then(() => {
        if (settled) return;
        drain();
        if (partial.trim()) {
          const stopped = opts.onLine(partial);
          partial = "";
          if (stopped) {
            cleanup();
            return;
          }
        }
        opts.onUnitExit?.();
        cleanup();
      });
    } else {
      drain();
      if (!settled && !isUnitActive(unit)) {
        opts.onUnitExit?.();
        cleanup();
        return;
      }
    }

    drain();
    armDeadline();
  });
}

/** The client is in-world and its script now waits for a live mount: time to add the mods. */
export function waitsForLiveMount(line: string): boolean {
  // The runner sees raw ark-render-diag.jsonl lines, where the quotes are escaped.
  return /waiting on step \d+: WaitEvent \{ ok: \\?"livemods_mounted/.test(line);
}

/** `live-mods.txt` after a live add: the current list (load order kept) plus `ids` at the end. */
export function withLiveAdds(current: string, ids: string[]): string {
  const have = parseModIds(current);
  return [...have, ...ids.filter((id) => !have.includes(id))].map((id) => `${id}\n`).join("");
}

async function watchClientUnit(
  mode: WatchMode,
  unit: string,
  win64Dir: string,
  startMs = Date.now(),
  onClientLine?: (line: string) => void,
): Promise<WatchVerdict> {
  const wd = createPhaseWatchdog({ mode, startMs });

  await streamUnitDiag(unit, win64Dir, {
    onLine: (line) => {
      onClientLine?.(line);
      const out = wd.onLine(line, Date.now());
      if (out.logLine) console.log(out.logLine);
      return out.done;
    },
    onDeadlineCheck: () => {
      const out = wd.checkDeadlines(Date.now());
      if (out.done) return { done: true, nextDeadlineMs: Date.now() };
      return { done: false, nextDeadlineMs: out.nextDeadlineMs };
    },
    onUnitExit: () => {
      wd.onEof(win64Dir);
    },
  });

  return wd.verdict() ?? wd.onEof(win64Dir);
}

interface TestmapStatusJson {
  state?: string;
  state_dir?: string;
  offpc_client?: boolean;
  map?: string;
  game_port?: number;
  query_port?: number;
  server_password?: string;
  admin_password?: string;
}

function queryTestmapStatus(cfg: RuntimeConfig, tm: string): TestmapStatusJson {
  const r = execSyncChecked([cfg.arkBin, "testmap", "status", tm, "--json"], { allowFail: true });
  if (r.exitCode !== 0 || !r.stdout.trim()) {
    console.error(`no testmap ${tm} (ark testmap up ${tm} --offpc-client --wait)`);
    process.exit(1);
  }
  let st = JSON.parse(r.stdout.trim()) as TestmapStatusJson;
  // "starting" also means an idle copy's RCON took over 2 s (memory paged out while empty):
  // wait on the server's own ready event once instead of refusing the run.
  if (st.state === "starting" && execSyncChecked([cfg.arkBin, "wait", tm, "ready"], { allowFail: true }).exitCode === 0) {
    st = JSON.parse(execSyncChecked([cfg.arkBin, "testmap", "status", tm, "--json"]).stdout.trim()) as TestmapStatusJson;
  }
  if (st.state !== "online") {
    console.error(`testmap ${tm} is ${st.state ?? "unknown"}, not online`);
    process.exit(1);
  }
  if (st.offpc_client !== true) {
    console.error(`testmap ${tm} turns the off-PC client away: make it with --offpc-client`);
    process.exit(1);
  }
  return st;
}

// ---------------------------------------------------------------------------
// Subcommands
// ---------------------------------------------------------------------------

function cmdSetup(cfg: RuntimeConfig): number {
  const exe = join(cfg.upload, "ShooterGame.exe");
  const pdb = join(cfg.upload, "ShooterGame.pdb");
  if (!existsSync(exe) || !existsSync(pdb)) {
    console.error(`no client exe/PDB in ${cfg.upload}: run 'bun tools/vps.ts client-sync' from the PC`);
    return 1;
  }

  mkdirSync(join(cfg.game, "Engine"), { recursive: true });
  mkdirSync(join(cfg.game, "ShooterGame", "Binaries", "Win64"), { recursive: true });
  mkdirSync(join(cfg.game, "ShooterGame", "Saved"), { recursive: true });

  const engBin = join(cfg.game, "Engine", "Binaries");
  if (!existsSync(engBin)) {
    execSyncChecked(["cp", "-as", join(cfg.srv, "Engine", "Binaries"), engBin]);
  }

  const steamDir = join(cfg.game, "Engine", "Binaries", "ThirdParty", "Steamworks", "Steamv132", "Win64");
  rmSync(join(steamDir, "steam_api64.dll"), { force: true });
  copyFileSync(join(cfg.root, "goldberg", "release", "steam_api64.dll"), join(steamDir, "steam_api64.dll"));
  mkdirSync(join(steamDir, "steam_settings"), { recursive: true });
  writeFileSync(join(steamDir, "steam_appid.txt"), "346110\n", "utf8");
  writeFileSync(join(cfg.game, "ShooterGame", "Binaries", "Win64", "steam_appid.txt"), "346110\n", "utf8");
  writeFileSync(join(steamDir, "steam_settings", "force_account_name.txt"), "arkbench\n", "utf8");

  // Extract Steamworks 1.32 interface versions directly from the original server DLL.
  const origSteamDll = join(cfg.srv, "Engine", "Binaries", "ThirdParty", "Steamworks", "Steamv132", "Win64", "steam_api64.dll");
  const ifaces = extractSteamInterfaces(readFileSync(origSteamDll));
  writeFileSync(join(steamDir, "steam_interfaces.txt"), `${ifaces.join("\n")}\n`, "utf8");

  for (const d of [
    "Content",
    "Config",
    "Plugins",
    "GlobalShaderCache-PCD3D_SM4.bin",
    "GlobalShaderCache-PCD3D_SM5.bin",
  ]) {
    symlinkForce(join(cfg.upload, "tree", "Engine", d), join(cfg.game, "Engine", d));
  }
  symlinkForce(join(cfg.upload, "tree", "ShooterGame", "Config"), join(cfg.game, "ShooterGame", "Config"));
  for (const f of ["AssetRegistry.bin", "ShooterGame.uproject"]) {
    symlinkForce(join(cfg.upload, "tree", "ShooterGame", f), join(cfg.game, "ShooterGame", f));
  }

  // Content: link everything from server except Mods, which belongs to the client only.
  const clientMods = join(cfg.game, "ShooterGame", "Content", "Mods");
  mkdirSync(clientMods, { recursive: true });
  const srvContent = join(cfg.srv, "ShooterGame", "Content");
  for (const name of safeReaddir(srvContent)) {
    if (name === "Mods") continue;
    const dst = join(cfg.game, "ShooterGame", "Content", name);
    if (!existsSync(dst)) symlinkSync(join(srvContent, name), dst);
  }
  for (const name of safeReaddir(clientMods)) {
    const p = join(clientMods, name);
    try {
      if (lstatSync(p).isSymbolicLink()) unlinkSync(p);
    } catch {}
  }
  linkWorkshopMods(goldbergModsDir(cfg.game), cfg.workshop);

  // Win64: server DLLs + client exe & PDB.
  const win64 = join(cfg.game, "ShooterGame", "Binaries", "Win64");
  const srvWin64 = join(cfg.srv, "ShooterGame", "Binaries", "Win64");
  for (const name of safeReaddir(srvWin64)) {
    if (name.startsWith("ShooterGameServer.")) continue;
    const dst = join(win64, name);
    if (!existsSync(dst)) symlinkSync(join(srvWin64, name), dst);
  }
  symlinkForce(exe, join(win64, "ShooterGame.exe"));
  symlinkForce(pdb, join(win64, "ShooterGame.pdb"));
  console.log(`client game folder ready: ${cfg.game}`);
  return 0;
}

function cmdPreflight(cfg: RuntimeConfig, args: string[]): number {
  const [map = "", tm = ""] = args;
  const res = runPreflightChecks({
    map,
    testmap: tm || undefined,
    gameDir: cfg.game,
    dllPath: cfg.dll,
    slots: cfg.slots,
    minAvailMb: cfg.minAvailMb,
    meminfoPath: cfg.meminfo,
    isWarmHealthy: (t) => warmIsHealthy(cfg, t),
    findFreeSlot: () => findFirstFreeSlotSync(cfg),
  });
  if (!res.ok) {
    console.error(res.error);
    return res.exitCode;
  }
  console.log(res.summary);
  return 0;
}

async function cmdRun(cfg: RuntimeConfig, args: string[]): Promise<number> {
  const [scriptPath, tm, ...extraArgs] = args;
  if (!scriptPath || !tm) {
    console.error("Usage: winclient.ts run <script.txt> <testmap> [switches...]");
    return 1;
  }
  const st = queryTestmapStatus(cfg, tm);
  if (st.map) {
    const pfCode = cmdPreflight(cfg, [st.map]);
    if (pfCode !== 0) return pfCode;
  }

  const lease = await acquireFreeSlot(cfg);
  if (!lease) {
    console.error(`PREFLIGHT_FAIL: all ${cfg.slots} client slots are busy (WINCLIENT_SLOTS raises it)`);
    return 2;
  }

  let unit = "";
  let win64 = "";
  let outDir = "";
  let unstage = () => {};
  const onSignal = () => {
    if (unit) stopUnit(cfg, unit);
    if (win64 && outDir) keepArtifacts(win64, outDir);
    unstage();
    lease.release();
    process.exit(130);
  };
  process.on("SIGHUP", onSignal);
  process.on("SIGINT", onSignal);
  process.on("SIGTERM", onSignal);

  try {
    slotReady(cfg, lease.slot);
    win64 = join(slotDir(cfg, lease.slot), "game", "ShooterGame", "Binaries", "Win64");
    const stamp = new Date()
      .toISOString()
      .replace("T", "-")
      .replace(/:/g, "")
      .slice(0, 17);
    outDir = join(cfg.root, "runs", `${stamp}-${basename(scriptPath, ".txt")}`);
    mkdirSync(outDir, { recursive: true });

    cleanWin64Artifacts(win64);
    copyFileSync(cfg.dll, join(win64, "d3d11.dll"));
    unstage = stagePayload(win64, cfg.payload);
    const adminPw = String(st.admin_password ?? "");
    const scriptBody = readFileSync(scriptPath, "utf8").replaceAll("{admin-password}", adminPw);
    const fullBench = [
      `join 127.0.0.1:${st.game_port}?Password=${st.server_password ?? ""}`,
      `cmd EnableCheats ${adminPw}`,
      scriptBody.replace(/\r\n/g, "\n"),
    ].join("\n");
    writeFileSync(join(win64, "ark-bench.txt"), fullBench, "utf8");

    unit = `winclient-${lease.slot}-${Math.floor(Date.now() / 1000)}`;
    const t0 = Date.now();
    startUnit(cfg, unit, [
      "-arkbench",
      "-arkoffpc",
      `-arkqport=${st.query_port}`,
      "-nosplash",
      "-NoBattlEye",
      "-noepic",
      "-arkheadless",
      "-unattended",
      "-nosound",
      "-ResX=320",
      "-ResY=180",
      "-windowed",
      "-arknosample",
      ...extraArgs,
    ]);

    // --live-add: the mod goes into the testmap's list the moment the in-world client waits for it.
    let added = false;
    const liveAdd = (line: string) => {
      if (added || !cfg.liveAdd.length || !st.state_dir || !waitsForLiveMount(line)) return;
      added = true;
      const path = join(st.state_dir, "live-mods.txt");
      atomicWriteText(path, withLiveAdds(existsSync(path) ? readFileSync(path, "utf8") : "", cfg.liveAdd));
      console.log(`[live-add] ${new Date().toISOString()} added [${cfg.liveAdd.join(",")}] to ${path}`);
    };
    const verdict = await watchClientUnit("run", unit, win64, t0, liveAdd);
    stopUnit(cfg, unit);
    keepArtifacts(win64, outDir);

    const resTxt = join(outDir, "ark-bench-results.txt");
    if (existsSync(resTxt)) {
      for (const line of readFileSync(resTxt, "utf8").split(/\r?\n/)) {
        if (line.startsWith("result ")) console.log(line);
      }
    }
    console.log(`results: ${outDir}`);
    if (!verdict.ok) {
      console.error(`FAILED: ${verdict.verdict}`);
      return verdict.exitCode;
    }
    return 0;
  } finally {
    unstage();
    process.off("SIGHUP", onSignal);
    process.off("SIGINT", onSignal);
    process.off("SIGTERM", onSignal);
    lease.release();
  }
}

async function cmdWarmUp(cfg: RuntimeConfig, args: string[]): Promise<number> {
  const [tm, ...rawExtra] = args;
  if (!tm) {
    console.error("Usage: winclient.ts warm-up <testmap> [switches...]");
    return 1;
  }
  mkdirSync(join(cfg.root, "warm"), { recursive: true });
  mkdirSync(join(cfg.root, "slots"), { recursive: true });

  const metaFile = warmMetaPath(cfg, tm);
  const existing = readWarmMeta(cfg, tm);
  if (existing) {
    if (warmIsHealthy(cfg, tm)) {
      console.log(`[warm] client already in a body on ${tm} (${existing.unit}, ${existing.win64})`);
      const stPath = join(existing.win64, "ark-bench-status.json");
      if (existsSync(stPath)) process.stdout.write(readFileSync(stPath, "utf8"));
      return 0;
    }
    if (existing.unit) stopUnit(cfg, existing.unit);
    rmSync(metaFile, { force: true });
  }

  const st = queryTestmapStatus(cfg, tm);
  if (st.map) {
    const pfCode = cmdPreflight(cfg, [st.map, tm]);
    if (pfCode !== 0) return pfCode;
  }

  const lease = await acquireFreeSlot(cfg);
  if (!lease) {
    console.error(`PREFLIGHT_FAIL: all ${cfg.slots} client slots are busy (WINCLIENT_SLOTS raises it)`);
    return 2;
  }

  try {
    slotReady(cfg, lease.slot);
    const win64 = join(slotDir(cfg, lease.slot), "game", "ShooterGame", "Binaries", "Win64");
    cleanWin64Artifacts(win64);
    copyFileSync(cfg.dll, join(win64, "d3d11.dll"));
    const benchScript = [
      `join 127.0.0.1:${st.game_port}?Password=${st.server_password ?? ""}`,
      `cmd EnableCheats ${st.admin_password ?? ""}`,
      "spawn",
      "serve",
      "",
    ].join("\n");
    writeFileSync(join(win64, "ark-bench.txt"), benchScript, "utf8");

    const unit = `winclient-${lease.slot}-warm-${tm}`;
    // Under Wine, -onethread cuts cold map load from ~699 s to ~414 s by stopping 28 threads
    // from serializing on wineserver; opt out with -noonethread.
    const extraArgs = rawExtra.some((a) => a === "-onethread" || a === "-noonethread")
      ? rawExtra
      : ["-onethread", ...rawExtra];

    const t0 = Date.now();
    startUnit(cfg, unit, [
      "-arkbench",
      "-arkoffpc",
      `-arkqport=${st.query_port}`,
      "-nosplash",
      "-NoBattlEye",
      "-noepic",
      "-arkheadless",
      "-unattended",
      "-nosound",
      "-ResX=320",
      "-ResY=180",
      "-windowed",
      "-arknosample",
      ...extraArgs,
    ]);

    const meta: WarmMeta = { unit, slot: lease.slot, win64, testmap: tm };
    atomicWriteText(metaFile, `${JSON.stringify(meta)}\n`);

    const verdict = await watchClientUnit("warm", unit, win64, t0);
    if (!verdict.ok) {
      stopUnit(cfg, unit);
      rmSync(metaFile, { force: true });
      rmSync(join(win64, "d3d11.dll"), { force: true });
      rmSync(join(win64, "ark-bench.txt"), { force: true });
      console.error(`FAILED starting warm client on ${tm}: ${verdict.verdict}`);
      return verdict.exitCode;
    }
    const elapsedS = Math.floor((Date.now() - t0) / 1000);
    console.log(`[warm] warm client ready on ${tm} in ${elapsedS} s (unit ${unit}, dir ${win64})`);
    return 0;
  } finally {
    lease.release();
  }
}

function cmdWarmStatus(cfg: RuntimeConfig, args: string[]): number {
  const tm = args[0];
  if (!tm) {
    console.error("Usage: winclient.ts warm-status <testmap>");
    return 1;
  }
  const meta = readWarmMeta(cfg, tm);
  if (!meta) {
    console.log(JSON.stringify({ active: false }));
    return 0;
  }
  const active = isUnitActive(meta.unit);
  const status = readBenchStatus(meta.win64);
  console.log(JSON.stringify({ active, unit: meta.unit, win64: meta.win64, testmap: tm, status }));
  return 0;
}

function cmdWarmDown(cfg: RuntimeConfig, args: string[]): number {
  const tm = args[0];
  if (!tm) {
    console.error("Usage: winclient.ts warm-down <testmap>");
    return 1;
  }
  const metaFile = warmMetaPath(cfg, tm);
  const meta = readWarmMeta(cfg, tm);
  if (!meta) {
    console.log(`[warm] no warm client recorded for ${tm}`);
    return 0;
  }
  if (isUnitActive(meta.unit) && existsSync(meta.win64)) {
    const pid = unitMainPid(meta.unit);
    atomicWriteText(join(meta.win64, "ark-bench-req.txt"), "#id=shutdown\nquit\n");
    if (pid > 0) {
      execSyncChecked(["watch-run", "wait", "--pid", String(pid), "--stall", "5", "--quiet"], { allowFail: true });
    }
  }
  stopUnit(cfg, meta.unit);
  rmSync(join(meta.win64, "d3d11.dll"), { force: true });
  rmSync(join(meta.win64, "ark-bench.txt"), { force: true });
  rmSync(join(meta.win64, "ark-bench-req.txt"), { force: true });
  rmSync(join(meta.win64, "ark-bench-status.json"), { force: true });
  rmSync(metaFile, { force: true });
  console.log(`[warm] stopped warm client on ${tm} (${meta.unit})`);
  return 0;
}

async function cmdFollow(cfg: RuntimeConfig, args: string[]): Promise<number> {
  const unit = args[0];
  if (!unit) {
    console.error("Usage: winclient.ts follow <unit>");
    return 1;
  }
  const pid = unitMainPid(unit);
  if (pid <= 0) {
    console.error(`${unit} is not running`);
    return 1;
  }
  const win64 = join(slotDir(cfg, slotOf(unit)), "game", "ShooterGame", "Binaries", "Win64");
  await streamUnitDiag(unit, win64, {
    onLine: (line) => {
      console.log(line);
      return false;
    },
  });
  return 0;
}

function cmdStatus(cfg: RuntimeConfig, args: string[]): number {
  const asJson = args.includes("--json");
  const activeUnits = activeUnitsForPattern("winclient-*");
  const availMb = existsSync(cfg.meminfo) ? parseMemAvailableMb(readFileSync(cfg.meminfo, "utf8")) : null;
  const nowS = Math.floor(Date.now() / 1000);

  const slots = [];
  for (let n = 1; n <= cfg.slots; n++) {
    const units = activeUnits.filter((u) => slotOf(u) === String(n));
    const lockFree = isSlotLockFree(join(cfg.root, "slots", `${n}.lock`));
    slots.push({ slot: n, busy: units.length > 0 || !lockFree, units, lock_held: !lockFree });
  }

  const warmDir = join(cfg.root, "warm");
  const warm: Array<Record<string, unknown>> = [];
  if (safeIsDir(warmDir)) {
    for (const fn of safeReaddir(warmDir)) {
      if (!fn.endsWith(".json")) continue;
      const tm = fn.slice(0, -5);
      const meta = readWarmMeta(cfg, tm);
      if (!meta) continue;
      const active = isUnitActive(meta.unit);
      const st = readBenchStatus(meta.win64);
      const ageS = st?.unix_s ? nowS - Number(st.unix_s) : null;
      warm.push({
        testmap: tm,
        unit: meta.unit,
        slot: meta.slot,
        active,
        serving: Boolean(st?.serving),
        in_body: Boolean(st?.in_body),
        map: st?.map ?? null,
        age_s: ageS,
        healthy: active && Boolean(st?.serving) && Boolean(st?.in_body) && ageS !== null && ageS <= 20,
      });
    }
  }

  const snapshot = {
    avail_ram_mb: availMb,
    min_avail_mb: cfg.minAvailMb,
    dll_present: safeIsFile(cfg.dll),
    installed_maps: listInstalledMaps(cfg.game),
    active_units: activeUnits,
    slots,
    warm,
  };

  if (asJson) {
    console.log(JSON.stringify(snapshot, null, 2));
    return 0;
  }

  console.log(
    `[winclient] RAM=${availMb ?? "?"} MiB (min ${cfg.minAvailMb} MiB) dll=${snapshot.dll_present ? "ok" : "MISSING"} active_units=${activeUnits.length}`,
  );
  console.log(`  maps: ${snapshot.installed_maps.join(", ") || "(none)"}`);
  for (const s of slots) {
    console.log(`  slot ${s.slot}: ${s.busy ? `busy (${s.units.join(", ") || "locked"})` : "free"}`);
  }
  for (const w of warm) {
    console.log(
      `  warm ${w.testmap}: unit=${w.unit} active=${w.active} healthy=${w.healthy} map=${w.map ?? "?"} age=${w.age_s ?? "?"}s`,
    );
  }
  return 0;
}

function cmdClean(cfg: RuntimeConfig, args: string[]): number {
  const stopAll = args.includes("--all");
  let stoppedUnits = 0;
  let removedMeta = 0;
  let cleanedSlots = 0;

  if (stopAll) {
    for (const u of activeUnitsForPattern("winclient-*")) {
      stopUnit(cfg, u);
      stoppedUnits++;
    }
  }

  const warmDir = join(cfg.root, "warm");
  if (safeIsDir(warmDir)) {
    for (const fn of safeReaddir(warmDir)) {
      if (!fn.endsWith(".json")) continue;
      const tm = fn.slice(0, -5);
      const meta = readWarmMeta(cfg, tm);
      if (!meta || stopAll || !isUnitActive(meta.unit)) {
        if (meta?.unit && stopAll) stopUnit(cfg, meta.unit);
        rmSync(join(warmDir, fn), { force: true });
        removedMeta++;
      }
    }
  }

  for (let n = 1; n <= cfg.slots; n++) {
    if (activeUnitsForPattern(`winclient-${n}-*`).length > 0) continue;
    const d = slotDir(cfg, n);
    const prefix = join(d, "prefix");
    if (existsSync(prefix)) {
      execSyncChecked(["wineserver", "-k"], { env: wineEnv(cfg, { WINEPREFIX: prefix }), allowFail: true });
    }
    const win64 = join(d, "game", "ShooterGame", "Binaries", "Win64");
    if (existsSync(win64)) {
      cleanWin64Artifacts(win64);
      cleanedSlots++;
    }
  }

  console.log(`[winclient] clean ok: stopped_units=${stoppedUnits} removed_warm_meta=${removedMeta} cleaned_slots=${cleanedSlots}`);
  return 0;
}

async function cmdLogs(cfg: RuntimeConfig, args: string[]): Promise<number> {
  const target = args.find((a) => !a.startsWith("-"));
  if (!target) {
    console.error("Usage: winclient.ts logs <unit|testmap> [--follow] [--diag] [-n <lines>]");
    return 1;
  }
  const nIdx = args.indexOf("-n");
  const lines = nIdx >= 0 && args[nIdx + 1] ? Math.max(1, Number(args[nIdx + 1]) || 80) : 80;
  const followMode = args.includes("--follow") || args.includes("-f");
  const diagOnly = args.includes("--diag");

  let unit = target;
  let win64 = "";
  if (!target.startsWith("winclient-")) {
    const meta = readWarmMeta(cfg, target);
    if (meta) {
      unit = meta.unit;
      win64 = meta.win64;
    }
  }
  if (!win64 && unit.startsWith("winclient-")) {
    win64 = join(slotDir(cfg, slotOf(unit)), "game", "ShooterGame", "Binaries", "Win64");
  }

  if (followMode) {
    return await cmdFollow(cfg, [unit]);
  }

  if (!diagOnly) {
    const j = execSyncChecked(["journalctl", "--user", "-u", unit, "--no-pager", "-n", String(lines)], { allowFail: true });
    if (j.stdout.trim()) console.log(j.stdout.trimEnd());
  }

  const diagPath = win64 ? join(win64, "ark-render-diag.jsonl") : "";
  if (diagPath && existsSync(diagPath)) {
    const all = readFileSync(diagPath, "utf8").split(/\r?\n/).filter(Boolean);
    const tail = all.slice(-lines);
    if (!diagOnly) console.log(`=== ${diagPath} (last ${tail.length} of ${all.length}) ===`);
    for (const l of tail) console.log(l);
  } else if (diagOnly) {
    console.error(`no diag file found for ${unit} (${diagPath || "unknown slot"})`);
    return 1;
  }
  return 0;
}

function usage(): void {
  console.log(`Usage: bun winclient.ts <subcommand> [args...]
  setup                                 build /srv/ark/winclient/game from server + upload
  preflight <map> [testmap]             millisecond preflight (exit 2 with PREFLIGHT_FAIL on failure)
  run <script.txt> <testmap> [switches] run bench script against an online --offpc-client testmap
  warm-up <testmap> [switches]          start/reuse a serving warm client on <testmap>
  warm-status <testmap>                 print JSON status of warm client on <testmap>
  warm-down <testmap>                   gracefully stop and clean up warm client on <testmap>
  status [--json]                       show RAM, installed maps, slots, and warm clients
  clean [--all]                         clean stale warm metadata/slots (--all stops active units)
  logs <unit|testmap> [--diag|--follow] show journalctl + ark-render-diag.jsonl logs
  env                                   print WINEPREFIX and ARK_DIR
  start <unit> <args...>                start a systemd-run Wine unit in unit's slot
  follow <unit>                         stream ark-render-diag.jsonl until unit exits
  stop <unit>                           stop a winclient systemd unit and its wineserver`);
}

async function main(): Promise<void> {
  const cfg = loadConfig();
  const [sub, ...rest] = process.argv.slice(2);
  let code = 0;

  switch (sub) {
    case "setup":
      code = cmdSetup(cfg);
      break;
    case "preflight":
      code = cmdPreflight(cfg, rest);
      break;
    case "env":
      console.log(`WINEPREFIX=${join(cfg.root, "prefix")} ARK_DIR=${cfg.game}`);
      break;
    case "start": {
      const [unit, ...gameArgs] = rest;
      if (!unit) {
        console.error("Usage: winclient.ts start <unit> <args...>");
        code = 1;
        break;
      }
      startUnit(cfg, unit, gameArgs);
      console.log(unit);
      break;
    }
    case "run":
      code = await cmdRun(cfg, rest);
      break;
    case "warm-up":
      code = await cmdWarmUp(cfg, rest);
      break;
    case "warm-status":
      code = cmdWarmStatus(cfg, rest);
      break;
    case "warm-down":
      code = cmdWarmDown(cfg, rest);
      break;
    case "follow":
      code = await cmdFollow(cfg, rest);
      break;
    case "stop": {
      const unit = rest[0];
      if (!unit) {
        console.error("Usage: winclient.ts stop <unit>");
        code = 1;
        break;
      }
      stopUnit(cfg, unit);
      break;
    }
    case "status":
      code = cmdStatus(cfg, rest);
      break;
    case "clean":
      code = cmdClean(cfg, rest);
      break;
    case "logs":
      code = await cmdLogs(cfg, rest);
      break;
    default:
      usage();
      code = 1;
      break;
  }
  process.exit(code);
}

if (import.meta.main) {
  await main();
}

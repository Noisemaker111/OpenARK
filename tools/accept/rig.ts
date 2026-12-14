#!/usr/bin/env bun
// The accept rig: two leased ARK slots (`rig-1`, `rig-2`) only agents use, safe to start and kill while Jon plays his own.
//
//   bun tools/accept/rig.ts prepare [--refresh] [--slot rig-1|rig-2]
//   bun tools/accept/rig.ts install [--owner <who>] [--ttl <sec>] [--slot <slot>] [--wait]
//   bun tools/accept/rig.ts up [--owner <who>] [--ttl <sec>] [--slot <slot>] [--wait] [--timeout <sec>]
//   bun tools/accept/rig.ts down [--slot <slot>] [--owner <who>]
//   bun tools/accept/rig.ts acquire [--owner <who>] [--ttl <sec>] [--slot <slot>] [--wait] [--json]
//   bun tools/accept/rig.ts release [--slot <slot>] [--owner <who>]
//   bun tools/accept/rig.ts openark [--slot <slot>] <args...>
//   bun tools/accept/rig.ts status [--json]
//
// Isolation & lease rules (Stage 73):
// - Slots: %LOCALAPPDATA%\OpenARK-accept\rig-1 and rig-2 (OPENARK_ACCEPT_RIG moves it). Each slot has its own
//   ARK (Stream) copy, appdata, saves, logs, payload, loader, rig.json and lease.json. Both slots share the
//   read-only stream cache copy (%LOCALAPPDATA%\OpenARK-accept\stream-cache) by directory junction (or hardlink);
//   Jon's Tiny is only ever read.
// - Lease: every launch (`up`), stage (`install`/`stagePair`) and stop (`down`) requires an active, unexpired
//   RigLease from `acquire(owner, ttl)` (default 30 min, max 2 h — no forever-hold API exists). A dead pid or
//   expired lease is taken over and logged. A second caller gets `held by <owner> (<branch>) since <t>, free at <t>`
//   and takes slot 2 (when free RAM allows) or waits by event (`--wait`).
// - Staging: always writes loader (d3d11.dll) + signed payload + manifest as one matched pair from one build,
//   stamped into lease.json (lone loader or lone payload is refused).
// - Screen: slot 1 uses hidden desktop `openark-accept`, slot 2 uses `openark-accept-2`.
// - GPU/RAM: refuses to start under RIG_MIN_VRAM_MIB free VRAM or RIG_MIN_RAM_GIB free RAM; slot 2 only opens
//   when free RAM and VRAM cover both slots (~6-8 GiB per ARK).
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import {
  acquireRigLease,
  acquireRigLeaseOrWait,
  allSlotPaths,
  checkSlot2Ram,
  currentBranch,
  DEFAULT_LEASE_TTL_S,
  defaultRigHome,
  detectRigSlot,
  formatDuration,
  formatHeldMessage,
  isPidAlive,
  isRigExe,
  LEASE_ENV_VAR,
  leaseEnvToken,
  LeaseHeldError,
  LeaseInvalidError,
  leaseStatus,
  linkStreamCache,
  listSlotLeases,
  MAX_LEASE_TTL_S,
  readLease,
  RIG_MIN_RAM_GIB,
  RIG_MIN_VRAM_MIB,
  RIG_SLOTS,
  sharedStreamCache,
  slotPaths,
  StageMismatchError,
  stageRigPair,
  validateTtl,
  verifyStageLease,
  type AcquireOpts,
  type AcquireWaitOpts,
  type BuildStamp,
  type LeaseRecord,
  type RigLease,
  type RigSlotName,
  type SlotPaths,
  type StagePairInput,
} from "./lease.ts";
import { assertJoinable, ensureSlotIdentity, goldbergSteamId } from "./identity.ts";
import { clearSession, readSession } from "./session.ts";

export {
  allSlotPaths,
  checkSlot2Ram,
  currentBranch,
  DEFAULT_LEASE_TTL_S,
  detectRigSlot,
  formatDuration,
  formatHeldMessage,
  isPidAlive,
  isRigExe,
  LEASE_ENV_VAR,
  leaseEnvToken,
  LeaseHeldError,
  LeaseInvalidError,
  leaseStatus,
  linkStreamCache,
  listSlotLeases,
  MAX_LEASE_TTL_S,
  readLease,
  RIG_MIN_RAM_GIB,
  RIG_MIN_VRAM_MIB,
  RIG_SLOTS,
  sharedStreamCache,
  slotPaths,
  StageMismatchError,
  stageRigPair,
  validateTtl,
  verifyStageLease,
  type AcquireOpts,
  type AcquireWaitOpts,
  type BuildStamp,
  type LeaseRecord,
  type RigLease,
  type RigSlotName,
  type SlotPaths,
  type StagePairInput,
};

export const root = resolve(import.meta.dir, "../..");
const LOCAL = process.env.LOCALAPPDATA ?? "";
export const rigHome = defaultRigHome();
const slot1 = slotPaths("rig-1", rigHome);
export const rigDir = slot1.dir;
export const rigWin64 = slot1.win64;
export const rigAppData = slot1.appData;
export const DESKTOP = slot1.desktop;
/** OpenARK.exe built from this checkout (`cargo build --profile fast --bin ark-patcher` in installer/). */
/** Its own cargo target dir: check.ts builds the same workspace's fast profile at the same time during a land, and a
 *  shared dir made one wait on the other's build lock and relink ark-patcher.exe under the rig (Dec 14). Cold: 33 s. */
const ACCEPT_TARGET = join(root, "target", "accept", "cargo");
const builtExe = join(ACCEPT_TARGET, "fast", "ark-patcher.exe");
/** Each slot runs its own copy: check.ts relinks target/fast/ark-patcher.exe while a rig uses it (Access is denied). */
export const slotExe = (slot: RigSlotName) => join(root, "target", "accept", "bin", `ark-patcher-${slot}.exe`);

const t0 = performance.now();
export const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`);

/** Default limit for one rig command: every step fails with its name and output instead of hanging the land. */
export const SH_TIMEOUT_S = 360; // above the longest bounded game wait (300 s)

export function sh(cmd: string[], opts: { cwd?: string; env?: Record<string, string>; ok?: number[]; stdin?: string; timeoutS?: number } = {}): string {
  const stdin = opts.stdin === undefined ? "ignore" : Buffer.from(opts.stdin);
  const timeoutS = opts.timeoutS ?? SH_TIMEOUT_S;
  const t = performance.now();
  const p = Bun.spawnSync(cmd, { cwd: opts.cwd ?? root, env: { ...process.env, ...opts.env }, stdin, stdout: "pipe", stderr: "pipe", timeout: timeoutS * 1000, killSignal: "SIGKILL" });
  const out = p.stdout.toString() + p.stderr.toString();
  if (p.exitCode === null && performance.now() - t >= timeoutS * 1000 - 50) {
    throw new Error(`${cmd.join(" ")} did not finish in ${timeoutS} s (killed); last output:\n${out.trim().slice(-2000) || "(none)"}`);
  }
  if (!(opts.ok ?? [0]).includes(p.exitCode ?? -1)) throw new Error(`${cmd.join(" ")} failed (${p.exitCode}):\n${out.trim().slice(-2000)}`);
  return p.stdout.toString();
}

/** Jon's Tiny folder, from the app's own remembered setting. Read, never written. */
export function jonTiny(): string {
  const dir = JSON.parse(readFileSync(join(LOCAL, "OpenARK", "tiny-folder.json"), "utf8")) as string;
  if (!existsSync(join(dir, "ShooterGame", "Binaries", "Win64", "ShooterGame.exe"))) throw new Error(`no Tiny ARK in ${dir}`);
  return dir;
}

/** Files in Jon's Tiny that are his session, not the install: never copied. */
const SKIP_DIRS = ["Logs", "SavedArksLocal", "ark-stream-cache", "Crashes", "Webcache"];
const SKIP_FILES = ["ark-render.log", "ark-render-diag.jsonl", "crash-breadcrumb.txt", "swap-now.txt", "ark-join-now.txt", "run-v*.dll", "*.dmp", "*.crashstack"];

/** Settings that keep the rig light and silent next to Jon's game. */
export const RIG_SETTINGS: Record<string, string> = {
  MasterAudioVolume: "0.000000",
  MusicAudioVolume: "0.000000",
  SFXAudioVolume: "0.000000",
  VoiceAudioVolume: "0.000000",
  CharacterAudioVolume: "0.000000",
  AmbientSoundVolume: "0.000000",
  ResolutionSizeX: "960",
  ResolutionSizeY: "540",
  LastUserConfirmedResolutionSizeX: "960",
  LastUserConfirmedResolutionSizeY: "540",
  FullscreenMode: "2",
  LastConfirmedFullscreenMode: "2",
  FrameRateLimit: "30.000000",
  bUseVSync: "False",
  "sg.ResolutionQuality": "50",
  "sg.ViewDistanceQuality": "0",
  "sg.AntiAliasingQuality": "0",
  "sg.ShadowQuality": "0",
  "sg.PostProcessQuality": "0",
  "sg.TextureQuality": "0",
  "sg.EffectsQuality": "0",
};

/** Set `key=value` lines in an ini text: replace where the key exists, else append under its section. */
export function setIni(text: string, values: Record<string, string>): string {
  const lines = text.split(/\r?\n/);
  const left = new Map(Object.entries(values));
  for (let i = 0; i < lines.length; i++) {
    const m = lines[i]!.match(/^([^=;\[]+)=/);
    if (m && left.has(m[1]!)) {
      lines[i] = `${m[1]}=${left.get(m[1]!)}`;
      left.delete(m[1]!);
    }
  }
  const add = (section: string, keys: string[]) => {
    if (!keys.length) return;
    let at = lines.findIndex((l) => l.trim() === section);
    if (at < 0) {
      lines.push(section);
      at = lines.length - 1;
    }
    lines.splice(at + 1, 0, ...keys.map((k) => `${k}=${left.get(k)}`));
  };
  const keys = [...left.keys()];
  add("[ScalabilityGroups]", keys.filter((k) => k.startsWith("sg.")));
  add("[/Script/ShooterGame.ShooterGameUserSettings]", keys.filter((k) => !k.startsWith("sg.")));
  return lines.join("\r\n");
}

function robocopy(src: string, dst: string, extra: string[]): void {
  const p = Bun.spawnSync(["robocopy", src, dst, "/E", "/NFL", "/NDL", "/NJH", "/NP", "/R:1", "/W:1", ...extra], { stdout: "pipe", stderr: "pipe" });
  // robocopy: 0-7 = success (bits: copied, extra, mismatched); 8+ = a copy failed.
  if ((p.exitCode ?? 16) >= 8) throw new Error(`robocopy ${src} -> ${dst} failed (${p.exitCode}):\n${p.stdout.toString().slice(-1500)}`);
}

/** Populate `<rigHome>/stream-cache` once from Jon's Tiny (or legacy rig cache), index first then `.bin`. */
function ensureSharedStreamCache(srcTiny: string, home: string, refresh: boolean): string | null {
  const dst = sharedStreamCache(home);
  const legacyCache = join(home, "ARK (Stream)", "ShooterGame", "Binaries", "Win64", "ark-stream-cache");
  const jonCache = join(srcTiny, "ShooterGame", "Binaries", "Win64", "ark-stream-cache");
  const src = !refresh && existsSync(legacyCache) && existsSync(join(legacyCache, "ark-stream-l2.idx"))
    ? legacyCache
    : jonCache;
  if (!existsSync(src)) return null;
  if (refresh || !existsSync(dst) || !readdirSync(dst).length) {
    mkdirSync(dst, { recursive: true });
    // Index first, data after: the data file only grows, so every block the copied index names is in the copied data.
    const names = readdirSync(src).sort((a, b) => Number(a.endsWith(".bin")) - Number(b.endsWith(".bin")));
    for (const n of names) {
      const from = join(src, n);
      if (statSync(from).isDirectory()) robocopy(from, join(dst, n), []);
      else copyFileSync(from, join(dst, n));
    }
    say(`shared stream cache ready (${names.length} entries -> ${dst})`);
  }
  return dst;
}

/** Prepare one rig slot (`rig-1` or `rig-2`), linking the shared read-only stream cache by junction/hardlink. */
export function prepareSlot(slot: RigSlotName, refresh = false, opts: { srcTiny?: string; home?: string } = {}): SlotPaths {
  const home = opts.home ?? rigHome;
  const src = opts.srcTiny ?? jonTiny();
  if (src.toLowerCase().startsWith(home.toLowerCase())) throw new Error("Jon's Tiny folder points into the rig; refusing to copy onto itself");
  const sp = slotPaths(slot, home);
  mkdirSync(sp.home, { recursive: true });
  if (refresh || !existsSync(join(sp.win64, "ShooterGame.exe"))) {
    say(`[${slot}] copy install ${src} -> ${sp.dir}`);
    robocopy(src, sp.dir, ["/XD", ...SKIP_DIRS, "/XF", ...SKIP_FILES]);
  }
  const shared = ensureSharedStreamCache(src, home, refresh);
  if (shared) {
    const linked = linkStreamCache(shared, join(sp.win64, "ark-stream-cache"));
    say(`[${slot}] stream cache linked (${linked.mode} -> ${shared})`);
  }
  ensureSlotIdentity(slot, { home, srcTiny: src, log: say });
  const cfg = join(sp.dir, "ShooterGame", "Saved", "Config", "WindowsNoEditor", "GameUserSettings.ini");
  mkdirSync(join(cfg, ".."), { recursive: true });
  writeFileSync(cfg, setIni(existsSync(cfg) ? readFileSync(cfg, "utf8") : "", RIG_SETTINGS));
  const app = join(sp.appData, "OpenARK");
  mkdirSync(app, { recursive: true });
  writeFileSync(join(app, "tiny-folder.json"), JSON.stringify(sp.dir));
  writeFileSync(join(app, "launcher.json"), JSON.stringify({ tiny_install: true, skip_intro: true }));
  // Saved server passwords (DPAPI, this Windows user): the rig joins Jon's passworded cluster like his app does. Copied, never written back.
  const pw = join(LOCAL, "OpenARK", "server-passwords.dpapi");
  if (existsSync(pw)) copyFileSync(pw, join(app, "server-passwords.dpapi"));
  say(`[${slot}] rig ready: ${sp.dir}`);
  return sp;
}

/** Prepare one slot (when specified) or both rig slots (`rig-1` and `rig-2`). */
export function prepare(refresh = false, slot?: RigSlotName): void {
  const src = jonTiny();
  const targets = slot ? [slot] : RIG_SLOTS;
  for (const s of targets) prepareSlot(s, refresh, { srcTiny: src });
}

function resolveSlotPaths(slotOrLease: RigSlotName | RigLease = "rig-1"): SlotPaths {
  return typeof slotOrLease === "string" ? slotPaths(slotOrLease, rigHome) : slotOrLease.paths;
}

/** The rig's OpenARK.exe call: this checkout's build, the slot's settings, the slot's Tiny folder. */
export function openarkArgs(args: string[], slotOrLease: RigSlotName | RigLease = "rig-1"): { cmd: string[]; env: Record<string, string> } {
  const sp = resolveSlotPaths(slotOrLease);
  const exe = slotExe(typeof slotOrLease === "string" ? slotOrLease : slotOrLease.slot);
  if (!existsSync(exe)) {
    if (!existsSync(builtExe)) throw new Error(`${builtExe} missing: run \`bun tools/accept/rig.ts install\``);
    mkdirSync(dirname(exe), { recursive: true });
    copyFileSync(builtExe, exe);
  }
  return { cmd: [exe, "--stream-dir", sp.dir, ...args], env: { LOCALAPPDATA: sp.appData } };
}

export function openark(args: string[], ok: number[] = [0], stdin?: string, slotOrLease: RigSlotName | RigLease = "rig-1"): string {
  const { cmd, env } = openarkArgs(args, slotOrLease);
  return sh(cmd, { env, ok, stdin });
}

/** The cluster join password agents use (~/.openark/secrets/ase-join-password), or null. Never printed. */
export function joinPassword(): string | null {
  const f = join(process.env.USERPROFILE ?? "", ".openark", "secrets", "ase-join-password");
  return existsSync(f) ? readFileSync(f, "utf8").trim() : null;
}

export function openarkJson<T>(args: string[], slotOrLease: RigSlotName | RigLease = "rig-1"): T {
  return JSON.parse(openark([...args, "--json"], [0], undefined, slotOrLease)) as T;
}

/** What `install` put into the rig: the matched payload + loader pair and build stamp. */
export type Built = { version: string; sha12: string; loaderSha12?: string; buildId?: string };

/** Build this checkout into the leased rig slot: OpenARK.exe, then matched payload + loader + symbols through `openark dev --loader`. */
export function install(lease: RigLease): Built {
  lease.assertValid();
  if (rigPid(lease.slot)) down(lease);
  ensureSlotIdentity(lease.slot, { home: rigHome, log: say });
  say(`[${lease.slot}] build OpenARK.exe (installer, fast)`);
  sh(["cargo.exe", "build", "-q", "--profile", "fast", "--bin", "ark-patcher", "--target-dir", ACCEPT_TARGET], { cwd: join(root, "installer"), timeoutS: 600 });
  mkdirSync(dirname(slotExe(lease.slot)), { recursive: true });
  copyFileSync(builtExe, slotExe(lease.slot));
  say(`[${lease.slot}] build + sign + stage matched payload + loader + ark_symbols.bin (openark dev --loader)`);
  lease.assertValid();
  const out = sh(["bun", "tools/openark.ts", "dev", "--tiny", lease.paths.dir, "--loader", "--settle", "0"], {
    ok: [0, 1],
    timeoutS: 900,
    env: { [LEASE_ENV_VAR]: leaseEnvToken(lease), OPENARK_ACCEPT_RIG: dirname(lease.paths.home) },
  });
  const row = out.split("\n").find((l) => /^\s*client tiny\s*\|/.test(l.replace(/^\[[^\]]*\]\s*/, "")));
  const m = row?.match(/\|\s*(v\d+\.\d+\.\d+)\s+([0-9a-f]{12})\s*\|\s*(restart-needed|live)/);
  if (!m) throw new Error(`openark dev did not stage into ${lease.slot}:\n${out.slice(-2000)}`);
  const updated = readLease(lease.slot, dirname(lease.paths.home));
  say(`[${lease.slot}] rig has ${m[1]} ${m[2]}${updated?.build ? ` (loader ${updated.build.loaderSha12})` : ""}`);
  return {
    version: m[1]!,
    sha12: m[2]!,
    loaderSha12: updated?.build?.loaderSha12,
    buildId: updated?.build?.buildId,
  };
}

type RigState = { pid: number; startedAt: string; slot?: RigSlotName };

function readState(slot: RigSlotName = "rig-1"): RigState | null {
  try {
    return JSON.parse(readFileSync(slotPaths(slot, rigHome).stateFile, "utf8")) as RigState;
  } catch {
    return null;
  }
}

/** Full paths of running ShooterGame.exe by pid. */
export function runningArk(): Map<number, string> {
  const out = sh(["powershell", "-NoProfile", "-Command", "Get-Process ShooterGame -ErrorAction SilentlyContinue | ForEach-Object { \"$($_.Id)|$($_.Path)\" }"], { ok: [0, 1] });
  return new Map(out.split(/\r?\n/).filter(Boolean).map((l) => {
    const [pid, path] = l.split("|");
    return [Number(pid), (path ?? "").toLowerCase()];
  }));
}

/** The rig slot's ARK pid when it runs (matched by exe path, so Jon's game and other slots are never mistaken for it). */
export function rigPid(slot: RigSlotName = "rig-1"): number | null {
  const exe = join(slotPaths(slot, rigHome).win64, "ShooterGame.exe").toLowerCase();
  for (const [pid, path] of runningArk()) if (path === exe) return pid;
  return null;
}

/** All running rig ARK pids keyed by slot. */
export function rigPids(): Map<RigSlotName, number> {
  const out = new Map<RigSlotName, number>();
  const running = runningArk();
  for (const slot of RIG_SLOTS) {
    const exe = join(slotPaths(slot, rigHome).win64, "ShooterGame.exe").toLowerCase();
    for (const [pid, path] of running) {
      if (path === exe) {
        out.set(slot, pid);
        break;
      }
    }
  }
  return out;
}

/** Every running ShooterGame.exe outside `rigHome` (Jon's ARK, never any rig slot). */
export function jonPids(): number[] {
  return [...runningArk()].filter(([, p]) => !isRigExe(p, rigHome)).map(([pid]) => pid);
}

export function freeVramMiB(): number | null {
  try {
    const out = sh(["nvidia-smi", "--query-gpu=memory.free", "--format=csv,noheader,nounits"]);
    return Number(out.trim().split(/\r?\n/)[0]);
  } catch {
    return null;
  }
}

export function freeRamGiB(): number {
  const out = sh(["powershell", "-NoProfile", "-Command", "(Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory"]);
  return Number(out.trim()) / 1024 / 1024;
}

function stopSlotPidDirect(slot: RigSlotName, pid: number): void {
  try {
    openark(["game", "console", "exit", "--pid", String(pid), "--timeout", "5"], [0, 1], undefined, slot);
  } catch {}
  try {
    openark(["stop", "--pid", String(pid), "--timeout", "20", "--force"], [0, 1], undefined, slot);
  } catch {}
}

/**
 * Acquire a rig slot lease with a bounded TTL (default 30 min, max 2 h).
 * Picks `rig-1` first, then `rig-2` when free RAM allows. No forever-hold API exists.
 */
export function acquire(owner: string, ttlS: number = DEFAULT_LEASE_TTL_S, opts: AcquireOpts = {}): RigLease {
  return acquireRigLease(owner, ttlS, {
    home: rigHome,
    freeRamGiB,
    freeVramMiB,
    slotRunning: (s) => rigPid(s) !== null,
    log: say,
    onExpire: (l) => {
      const pid = rigPid(l.slot);
      if (pid) stopSlotPidDirect(l.slot, pid);
    },
    ...opts,
  });
}

/** Acquire a rig slot lease, optionally waiting by event (`wait: true`) until a slot frees up. */
export async function acquireOrWait(owner: string, ttlS: number = DEFAULT_LEASE_TTL_S, opts: AcquireWaitOpts = {}): Promise<RigLease> {
  return await acquireRigLeaseOrWait(owner, ttlS, {
    home: rigHome,
    freeRamGiB,
    freeVramMiB,
    slotRunning: (s) => rigPid(s) !== null,
    log: say,
    onExpire: (l) => {
      const pid = rigPid(l.slot);
      if (pid) stopSlotPidDirect(l.slot, pid);
    },
    ...opts,
  });
}

/**
 * Start the leased slot's ARK through OpenARK.exe on its hidden desktop; wait for the main menu.
 * Requires a valid, unexpired RigLease (forever-holds without a lease are impossible).
 */
export function up(
  lease: RigLease,
  timeoutS = 300,
  extraLaunchArgs: string[] = [],
  desktop: string | null = lease.paths.desktop,
  waitForMenu = true,
): number {
  lease.assertValid();
  if (!existsSync(join(lease.paths.win64, "ShooterGame.exe"))) {
    throw new Error(`${lease.slot} is not prepared (${lease.paths.dir} missing ShooterGame.exe): run \`bun tools/accept/rig.ts prepare\``);
  }
  const already = rigPid(lease.slot);
  const idle = already ? readSession(lease.paths.dir) : null;
  if (already && idle?.pid === already) {
    // An accept run's idle session game (tools/accept/session.ts): never hand it to another caller with its payload.
    say(`[${lease.slot}] closing the accept run's idle rig ARK pid ${already} (built ${idle.built.version} ${idle.built.sha12}) before this launch`);
    stopSlotPidDirect(lease.slot, already);
    clearSession(lease.paths.dir);
    if (rigPid(lease.slot) === already) throw new Error(`[${lease.slot}] idle accept session ARK pid ${already} did not close`);
  } else if (already) {
    say(`[${lease.slot}] rig ARK already running (pid ${already})`);
    return already;
  }
  const vram = freeVramMiB();
  if (vram !== null && vram < RIG_MIN_VRAM_MIB) throw new Error(`only ${vram} MiB VRAM free (< ${RIG_MIN_VRAM_MIB}); not starting a second ARK next to Jon's`);
  const ram = freeRamGiB();
  if (ram < RIG_MIN_RAM_GIB) throw new Error(`only ${ram.toFixed(1)} GiB RAM free (< ${RIG_MIN_RAM_GIB}); not starting ${lease.slot}`);
  say(`[${lease.slot}] guards ok: VRAM free ${vram ?? "?"} MiB, RAM free ${ram.toFixed(1)} GiB, Jon's ARK pids [${jonPids().join(", ")}] untouched, lease remaining ${formatDuration(lease.remainingS())}`);
  const started = openarkJson<{ pid: number; args: string[] }>(
    ["launch", "--tiny", ...(desktop ? ["--desktop", desktop] : []), ...extraLaunchArgs],
    lease,
  );
  writeFileSync(lease.paths.stateFile, JSON.stringify({ pid: started.pid, startedAt: new Date().toISOString(), slot: lease.slot } satisfies RigState));
  say(`[${lease.slot}] launched rig ARK pid ${started.pid}: ${started.args.join(" ")}`);
  const gb = goldbergSteamId(lease.paths.dir);
  if (gb) say(`[${lease.slot}] Steam: Goldberg identity ${gb}; joins only offpc_client testmaps (every testmap unless --no-offpc-client)`);
  if (!waitForMenu) return started.pid;
  const boundedWait = Math.max(1, Math.min(timeoutS, lease.remainingS()));
  const ev = openarkJson<{ matched?: { kind: string; value?: string }; stopped: string }>(
    ["game", "events", "--until", "screen:main_menu", "--pid", String(started.pid), "--timeout", String(boundedWait)],
    lease,
  );
  if (!ev.matched) throw new Error(`[${lease.slot}] rig ARK never reached the main menu (${ev.stopped})`);
  say(`[${lease.slot}] main menu (pid ${started.pid})`);
  return started.pid;
}

/** Close the leased slot's ARK: the game's own `exit` console command, then terminate after 20 s. Only its pid. */
export function down(lease: RigLease): void {
  lease.assertValid();
  const pid = rigPid(lease.slot);
  if (!pid) return say(`[${lease.slot}] rig ARK not running`);
  stopSlotPidDirect(lease.slot, pid);
  if (rigPid(lease.slot) === pid) throw new Error(`[${lease.slot}] rig ARK pid ${pid} is still running after stop`);
  say(`[${lease.slot}] rig ARK pid ${pid} closed`);
}

export function rigLog(slot: RigSlotName = "rig-1"): string {
  return slotPaths(slot, rigHome).logFile;
}

// ---------- CLI ----------

function parseCliOpts(rest: string[]) {
  const get = (flag: string): string | undefined => {
    const i = rest.indexOf(flag);
    if (i >= 0) return rest[i + 1];
    const eq = rest.find((a) => a.startsWith(`${flag}=`));
    return eq?.slice(flag.length + 1);
  };
  const slotRaw = get("--slot");
  let slot: RigSlotName | undefined;
  if (slotRaw !== undefined) {
    if (!RIG_SLOTS.includes(slotRaw as RigSlotName)) throw new Error(`--slot must be one of ${RIG_SLOTS.join(", ")} (got ${slotRaw})`);
    slot = slotRaw as RigSlotName;
  }
  const ttlRaw = get("--ttl");
  const ttlS = ttlRaw !== undefined ? validateTtl(Number(ttlRaw)) : DEFAULT_LEASE_TTL_S;
  const owner = get("--owner") ?? process.env.OPENARK_OWNER ?? currentBranch();
  const timeoutRaw = get("--timeout");
  const timeoutS = timeoutRaw !== undefined ? Number(timeoutRaw) : 300;
  const holderPidRaw = get("--holder-pid");
  const holderPid = holderPidRaw !== undefined ? Number(holderPidRaw) : undefined;
  return { slot, ttlS, owner, timeoutS, holderPid, wait: rest.includes("--wait"), json: rest.includes("--json"), refresh: rest.includes("--refresh") };
}

function dirname(p: string): string {
  return resolve(p, "..");
}

async function main(argv: string[]): Promise<number> {
  const [verb, ...rest] = argv;
  switch (verb) {
    case "prepare": {
      const o = parseCliOpts(rest);
      prepare(o.refresh, o.slot);
      return 0;
    }
    case "install": {
      const o = parseCliOpts(rest);
      const lease = await acquireOrWait(o.owner, o.ttlS, { slot: o.slot, wait: o.wait });
      try {
        install(lease);
      } finally {
        lease.release();
      }
      return 0;
    }
    case "up": {
      const o = parseCliOpts(rest);
      const lease = await acquireOrWait(o.owner, o.ttlS, { slot: o.slot, wait: o.wait });
      try {
        const pid = up(lease, o.timeoutS);
        // Bind the on-disk lease to the live ARK pid (or caller's --holder-pid) so the slot stays
        // protected after this CLI exits, while still freeing immediately when ARK dies or TTL expires.
        lease.bindPid(o.holderPid ?? pid);
        if (o.json) console.log(JSON.stringify({ slot: lease.slot, pid, lease: lease.record }, null, 2));
        else console.log(pid);
      } catch (e) {
        lease.release();
        throw e;
      }
      return 0;
    }
    case "down": {
      const o = parseCliOpts(rest);
      const slot = o.slot ?? "rig-1";
      const existing = readLease(slot, rigHome);
      const slotArk = rigPid(slot);
      const st = leaseStatus(existing);
      // Allow CLI `down` when: slot is free/stale, OR lease is bound to this slot's ARK pid and owner matches.
      if (st === "active" && existing && !(slotArk !== null && existing.pid === slotArk && existing.owner === o.owner)) {
        throw new LeaseHeldError(formatHeldMessage(existing), [existing]);
      }
      const lease = acquire(o.owner, 60, {
        slot,
        isPidAlive: (pid) => (slotArk !== null && pid === slotArk && existing?.owner === o.owner ? false : isPidAlive(pid)),
      });
      try {
        down(lease);
      } finally {
        lease.release();
      }
      return 0;
    }
    case "acquire": {
      const o = parseCliOpts(rest);
      const lease = await acquireOrWait(o.owner, o.ttlS, { slot: o.slot, wait: o.wait, pid: o.holderPid ?? process.pid });
      if (o.json) console.log(JSON.stringify(lease.record, null, 2));
      else console.log(`${lease.slot} acquired by ${lease.record.owner} (${lease.record.branch}) until ${lease.record.expires}`);
      return 0;
    }
    case "release": {
      const o = parseCliOpts(rest);
      const slot = o.slot ?? "rig-1";
      const existing = readLease(slot, rigHome);
      if (!existing) {
        say(`[${slot}] already free`);
        return 0;
      }
      const st = leaseStatus(existing);
      if (st === "active" && existing.owner !== o.owner) {
        throw new LeaseHeldError(formatHeldMessage(existing), [existing]);
      }
      const lease = acquire(o.owner, 10, { slot, isPidAlive: () => false });
      lease.release();
      say(`[${slot}] released`);
      return 0;
    }
    case "openark": {
      let slot: RigSlotName = "rig-1";
      const pass = [...rest];
      const idx = pass.indexOf("--slot");
      if (idx >= 0 && pass[idx + 1]) {
        const s = pass[idx + 1] as RigSlotName;
        if (!RIG_SLOTS.includes(s)) throw new Error(`--slot must be one of ${RIG_SLOTS.join(", ")}`);
        slot = s;
        pass.splice(idx, 2);
      }
      try {
        assertJoinable(slotPaths(slot, rigHome).dir, pass);
      } catch (e) {
        console.error(`[${slot}] ${(e as Error).message}`);
        return 2;
      }
      const { cmd, env } = openarkArgs(pass, slot);
      const p = Bun.spawnSync(cmd, { env: { ...process.env, ...env }, stdout: "inherit", stderr: "inherit", stdin: "inherit" });
      return p.exitCode ?? 1;
    }
    case "status": {
      const pids = rigPids();
      const leases = listSlotLeases(rigHome);
      const slots = leases.map((l) => {
        const sp = slotPaths(l.slot, rigHome);
        return {
          slot: l.slot,
          rig: sp.dir,
          ready: existsSync(join(sp.win64, "ShooterGame.exe")),
          pid: pids.get(l.slot) ?? null,
          leaseState: l.state,
          lease: l.record,
          ageS: l.ageS,
          expiresInS: l.expiresInS,
          last: readState(l.slot),
        };
      });
      console.log(JSON.stringify({ rigHome, slots, jon: jonPids() }, null, 2));
      return 0;
    }
    default:
      console.error("usage: bun tools/accept/rig.ts prepare [--refresh] [--slot rig-1|rig-2] | install | up | down | acquire | release | openark [--slot <slot>] <args...> | status");
      return 2;
  }
}

if (import.meta.main) {
  try {
    process.exit(await main(process.argv.slice(2)));
  } catch (e) {
    console.error(e instanceof Error ? e.message : String(e));
    process.exit(1);
  }
}

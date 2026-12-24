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
//   bun tools/accept/rig.ts drive [--slot <slot>] tree|state|ui|act <step>...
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
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import {
  acquireRigLease,
  acquireRigLeaseOrWait,
  allSlotPaths,
  checkSlot2Ram,
  currentBranch,
  DEFAULT_LEASE_TTL_S,
  defaultRigHome,
  describeHolders,
  spawnSessionHolder,
  detectRigSlot,
  IDLE_LEASE_S,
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
import { assertJoinable, ensureSlotIdentity, goldbergSteamId, testmapJoin } from "./identity.ts";
import { clearSession, readSession } from "./session.ts";
import {
  acquireGpuBrokerLease,
  gpuBrokerUrl as defaultGpuBrokerUrl,
  releaseGpuBrokerLease,
  repointGpuBrokerLease,
} from "../kit/gpu-broker.ts";
import {
  PlayStepError,
  executePlaySteps,
  formatPlayJson,
  formatPlayTable,
  parsePlayArgs,
  type OpenArkRunner,
  type PlayReport,
} from "./rig-play.ts";
import { DRIVE_USAGE, drive } from "./drive.ts";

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

/**
 * A detached checkout of `ref` for before/after builds (`install --ref <sha>`), kept under target/accept/ref/<sha12>
 * so a second install of the same ref reuses its build. Only the payload + loader come from it; OpenARK.exe stays
 * this checkout's (the game agent commands the rig is driven with).
 */
export function refCheckout(ref: string): { dir: string; sha: string } {
  const sha = sh(["git", "rev-parse", "--verify", `${ref}^{commit}`]).trim();
  const dir = join(root, "target", "accept", "ref", sha.slice(0, 12));
  if (!existsSync(join(dir, ".git"))) {
    say(`checkout ${sha.slice(0, 12)} for the ref build -> ${dir}`);
    sh(["git", "worktree", "add", "--detach", dir, sha], { timeoutS: 300 });
  }
  for (const d of [dir, join(dir, "ark-render")]) {
    if (existsSync(join(d, "package.json")) && !existsSync(join(d, "node_modules"))) sh(["bun", "install"], { cwd: d, timeoutS: 300 });
  }
  return { dir, sha };
}

/** Build this checkout into the leased rig slot: OpenARK.exe, then matched payload + loader + symbols through `openark dev --loader`. */
export function install(lease: RigLease, opts: { ref?: string } = {}): Built {
  lease.assertValid();
  if (rigPid(lease.slot)) down(lease);
  ensureSlotIdentity(lease.slot, { home: rigHome, log: say });
  say(`[${lease.slot}] build OpenARK.exe (installer, fast)`);
  sh(["cargo.exe", "build", "-q", "--profile", "fast", "--bin", "ark-patcher", "--target-dir", ACCEPT_TARGET], { cwd: join(root, "installer"), timeoutS: 600 });
  mkdirSync(dirname(slotExe(lease.slot)), { recursive: true });
  copyFileSync(builtExe, slotExe(lease.slot));
  const src = opts.ref ? refCheckout(opts.ref) : null;
  say(`[${lease.slot}] build + sign + stage matched payload + loader + ark_symbols.bin (openark dev --loader${src ? ` from ${src.sha.slice(0, 12)}` : ""})`);
  lease.assertValid();
  // A session lease outlives the call that wrote it; bind it to this process while `openark dev` checks it
  // (an older ref's dev.ts only knows pid-held leases).
  if (lease.record.session && !isPidAlive(lease.record.pid)) lease.bindPid(process.pid);
  const out = sh(["bun", "tools/openark.ts", "dev", "--tiny", lease.paths.dir, "--loader", "--settle", "0"], {
    cwd: src?.dir ?? root,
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

/** `rig.json`: the last ARK this slot launched (pid recorded so nothing ever guesses whose game a pid is). */
type RigState = { pid: number; startedAt: string; slot?: RigSlotName; owner?: string; args?: string[]; env?: Record<string, string> };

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
    // The frame recorder gives the rig's exe a second name (tools/frame-replay's recorder.rs); Windows reports either.
    return [Number(pid), (path ?? "").toLowerCase().replace(/shootergam_\.exe$/, "shootergame.exe")];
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
    slotPid: rigPid,
    log: say,
    onExpire: (l) => {
      const pid = rigPid(l.slot);
      if (pid) stopSlotPidDirect(l.slot, pid);
    },
    ...opts,
  });
}

export interface RigAcquireWaitOpts extends AcquireWaitOpts {
  /** Coordinate with compute's local gpu-broker (default true). Pass false for cleanup/stop helpers. */
  gpuBroker?: boolean;
  gpuBrokerUrl?: string;
  gpuBrokerLabel?: string;
  gpuBrokerSummary?: string;
  gpuBrokerInheritedJobId?: string | null;
}

interface BrokerHandleState {
  jobId: string;
  url: string;
  released: boolean;
}

const brokerHandles = new WeakMap<RigLease, BrokerHandleState>();

function findOwnActiveLease(owner: string, opts: RigAcquireWaitOpts): LeaseRecord | null {
  const who = owner.trim();
  const home = opts.home ?? rigHome;
  const now = opts.now ?? (() => Date.now());
  const alive = opts.isPidAlive ?? isPidAlive;
  const slots = opts.only && opts.slot ? [opts.slot] : RIG_SLOTS;
  for (const s of slots) {
    const rec = readLease(s, home);
    if (rec?.owner === who && leaseStatus(rec, now(), alive) === "active") return rec;
  }
  return null;
}

function attachBrokerRelease(lease: RigLease, state: BrokerHandleState | null): RigLease {
  if (!state) return lease;
  brokerHandles.set(lease, state);
  const origRelease = lease.release.bind(lease);
  lease.release = () => {
    if (!state.released) {
      state.released = true;
      void releaseGpuBrokerLease(state.jobId, { url: state.url });
    }
    origRelease();
  };
  return lease;
}

async function releaseBrokerForLease(lease: RigLease, fallbackUrl?: string): Promise<void> {
  const state = brokerHandles.get(lease);
  const jobId = state?.jobId ?? lease.record.gpuBrokerJobId;
  const url = state?.url ?? fallbackUrl ?? defaultGpuBrokerUrl();
  if (!jobId) return;
  if (state) {
    if (state.released) return;
    state.released = true;
  }
  const rel = await releaseGpuBrokerLease(jobId, { url });
  if (rel?.revoked) say(`[${lease.slot}] gpu-broker lease revoked while running: ${rel.revoked}`);
  if (lease.record.gpuBrokerJobId) {
    try {
      lease.setGpuBrokerJobId(undefined);
    } catch {}
  }
}

async function syncGpuBrokerHolder(lease: RigLease, newPid: number): Promise<void> {
  const state = brokerHandles.get(lease);
  const jobId = state?.jobId ?? lease.record.gpuBrokerJobId;
  if (!jobId) return;
  const url = state?.url ?? defaultGpuBrokerUrl();
  const ok = await repointGpuBrokerLease(jobId, newPid, { url });
  if (!ok) {
    say(`[${lease.slot}] warning: could not repoint gpu-broker lease ${jobId} to pid ${newPid}; clearing stale ticket`);
    if (state) state.released = true;
    try {
      lease.setGpuBrokerJobId(undefined);
    } catch {}
  }
}

/** Acquire a rig slot lease, coordinating with compute's gpu-broker (FIFO wait) before claiming the slot. */
export async function acquireOrWait(owner: string, ttlS: number = DEFAULT_LEASE_TTL_S, opts: RigAcquireWaitOpts = {}): Promise<RigLease> {
  const log = opts.log ?? say;
  const wantBroker = opts.gpuBroker !== false;
  const alive = opts.isPidAlive ?? isPidAlive;
  const ownActive = wantBroker ? findOwnActiveLease(owner, opts) : null;
  const ownBrokerJobId = ownActive?.gpuBrokerJobId;
  const ownBrokerLive = !!ownBrokerJobId && !!ownActive && alive(ownActive.pid);

  // Global lock order: gpu-broker -> rig slot lease.json.
  // Skip acquiring when disabled, inheriting a parent ticket, or re-entering our own live brokered session.
  const baseOpts: AcquireWaitOpts = {
    home: rigHome,
    freeRamGiB,
    freeVramMiB,
    slotRunning: (s) => rigPid(s) !== null,
    slotPid: rigPid,
    log,
    onExpire: (l) => {
      const pid = rigPid(l.slot);
      if (pid) stopSlotPidDirect(l.slot, pid);
    },
    ...opts,
  };

  if (!wantBroker || ownBrokerLive) {
    const lease = await acquireRigLeaseOrWait(owner, ttlS, baseOpts);
    return attachBrokerRelease(
      lease,
      ownBrokerLive && ownBrokerJobId ? { jobId: ownBrokerJobId, url: opts.gpuBrokerUrl ?? defaultGpuBrokerUrl(), released: false } : null,
    );
  }

  const broker = await acquireGpuBrokerLease({
    label: opts.gpuBrokerLabel ?? `openark-rig-${owner}`,
    pid: opts.pid ?? process.pid,
    summary: opts.gpuBrokerSummary ?? `rig ${owner}`,
    wait: true,
    timeoutMs: (opts.waitTimeoutS ?? 600) * 1000,
    url: opts.gpuBrokerUrl,
    inheritedJobId: opts.gpuBrokerInheritedJobId,
    log,
  });

  const userOnExpire = baseOpts.onExpire;
  const mergedOpts: AcquireWaitOpts = broker.state === "granted"
    ? {
        ...baseOpts,
        onExpire: (l) => {
          void releaseGpuBrokerLease(broker.jobId, { url: broker.url });
          userOnExpire?.(l);
        },
      }
    : baseOpts;

  try {
    const lease = await acquireRigLeaseOrWait(owner, ttlS, mergedOpts);
    if (broker.state === "granted") {
      lease.setGpuBrokerJobId(broker.jobId);
      return attachBrokerRelease(lease, { jobId: broker.jobId, url: broker.url, released: false });
    }
    if (ownBrokerJobId && !ownBrokerLive && lease.record.gpuBrokerJobId === ownBrokerJobId) {
      lease.setGpuBrokerJobId(undefined);
    }
    return lease;
  } catch (e) {
    if (broker.state === "granted") {
      await releaseGpuBrokerLease(broker.jobId, { url: broker.url });
    }
    throw e;
  }
}

/** Ends a CLI step: a session lease stays with its owner for the next rig.ts call; a one-shot lease is released. */
export function finish(lease: RigLease): void {
  if (!lease.record.session) lease.release();
}

async function finishLease(lease: RigLease): Promise<void> {
  if (!lease.record.session) {
    await releaseBrokerForLease(lease);
    lease.release();
  }
}

/** WerFault.exe processes reporting `pid` (a crash Windows Error Reporting holds open: the game never exits on its own). */
export function werFaultFor(pid: number): number[] {
  const out = sh(["powershell", "-NoProfile", "-Command", "Get-CimInstance Win32_Process -Filter \"Name='WerFault.exe'\" | ForEach-Object { \"$($_.ProcessId)|$($_.CommandLine)\" }"], { ok: [0, 1] });
  return werFaultPids(out, pid);
}

/** Pure: WerFault pids from `pid|commandline` rows whose `-p <pid>` names the game. */
export function werFaultPids(rows: string, pid: number): number[] {
  return rows.split(/\r?\n/).filter(Boolean).flatMap((l) => {
    const [p, cmd] = [l.slice(0, l.indexOf("|")), l.slice(l.indexOf("|") + 1)];
    return new RegExp(`(^|\\s)-p\\s+${pid}(\\s|$)`).test(cmd) ? [Number(p)] : [];
  });
}

/** Crash files UE4 wrote into the slot since `sinceMs` (newest first). */
export function slotCrashFiles(slot: RigSlotName, sinceMs: number): string[] {
  const logs = join(slotPaths(slot, rigHome).dir, "ShooterGame", "Saved", "Logs");
  try {
    return readdirSync(logs)
      .filter((n) => /\.(dmp|crashstack)$/i.test(n))
      .map((n) => ({ p: join(logs, n), t: statSync(join(logs, n)).mtimeMs }))
      .filter((f) => f.t >= sinceMs - 1000)
      .sort((a, b) => b.t - a.t)
      .map((f) => f.p);
  } catch {
    return [];
  }
}

/** Why the slot's game stopped answering, when it crashed: dump paths and any WerFault holding it. Null: no crash seen. */
export function crashOf(slot: RigSlotName, pid: number, sinceMs: number): string | null {
  const files = slotCrashFiles(slot, sinceMs);
  const wer = werFaultFor(pid);
  if (!files.length && !wer.length) return null;
  return `[${slot}] ARK pid ${pid} crashed${files.length ? `: ${files.join(", ")}` : ""}${wer.length ? ` (WerFault pid ${wer.join(", ")} holds it)` : ""}; \`OpenARK.exe game crash --win64 "${slotPaths(slot, rigHome).win64}"\` names the frames`;
}

/** One launch at a time per slot (Dec 14: a worker's overlapping drivers started two ARKs into one slot). */
function withLaunchLock<T>(lease: RigLease, fn: () => T): T {
  const lock = join(lease.paths.home, "launch.lock");
  try {
    const held = JSON.parse(readFileSync(lock, "utf8")) as { pid: number; owner: string; at: string };
    if (held.pid !== process.pid && isPidAlive(held.pid)) {
      throw new Error(`[${lease.slot}] another launch is in progress: pid ${held.pid} (${held.owner}) since ${held.at}; wait for it, or \`bun tools/accept/rig.ts status\``);
    }
  } catch (e) {
    if (!(e instanceof SyntaxError) && (e as { code?: string }).code !== "ENOENT") throw e;
  }
  writeFileSync(lock, JSON.stringify({ pid: process.pid, owner: lease.record.owner, at: new Date().toISOString() }));
  try {
    return fn();
  } finally {
    rmSync(lock, { force: true });
  }
}

/** What a rig launch starts: a local listen world (`--map`, no Steam session) or the main menu, plus payload env switches. */
export interface UpOpts {
  /** Local listen world (`TheIsland`): the default proof route; waits for the world (character creation or spawned), not the menu. */
  map?: string;
  /** With map: installed Workshop ids (comma-separated). */
  mods?: string;
  /** Env for the game process (payload switches such as ARK_*=0 for an A/B; never a code edit). */
  env?: Record<string, string>;
}

/** `launch` args for UpOpts. `--unattended` is always present: stock
 * `FMessageDialog::Open` then logs and auto-answers instead of modal-blocking the
 * game thread on the hidden desktop (a transient load error wedged a join for
 * 13+ min inside MessageBoxExt and only a client restart recovered it, Dec 18). */
export function launchArgsOf(o: UpOpts): string[] {
  if (o.mods && !o.map) throw new Error("--mods needs --map (a local listen world)");
  return ["--unattended", ...(o.map ? ["--map", o.map] : []), ...(o.mods ? ["--mods", o.mods] : [])];
}

/** `K=V` pairs from repeated `--opt K=V` flags. */
export function parseOpts(pairs: string[]): Record<string, string> {
  const env: Record<string, string> = {};
  for (const p of pairs) {
    const i = p.indexOf("=");
    if (i <= 0 || !/^[A-Za-z_][A-Za-z0-9_]*$/.test(p.slice(0, i))) throw new Error(`--opt needs NAME=value (got '${p}')`);
    env[p.slice(0, i)] = p.slice(i + 1);
  }
  return env;
}

/**
 * Start the leased slot's ARK through OpenARK.exe on its hidden desktop; wait for the main menu, or with `--map`
 * (in `extraLaunchArgs` or `opts.map`) for the world. A crash (new dump or WerFault) ends the wait with the dump path.
 * Requires a valid, unexpired RigLease (forever-holds without a lease are impossible).
 */
export function up(
  lease: RigLease,
  timeoutS = 300,
  extraLaunchArgs: string[] = [],
  desktop: string | null = lease.paths.desktop,
  waitForMenu = true,
  opts: UpOpts = {},
): number {
  lease.assertValid();
  if (!existsSync(join(lease.paths.win64, "ShooterGame.exe"))) {
    throw new Error(`${lease.slot} is not prepared (${lease.paths.dir} missing ShooterGame.exe): run \`bun tools/accept/rig.ts prepare\``);
  }
  return withLaunchLock(lease, () => upLocked(lease, timeoutS, [...launchArgsOf(opts), ...extraLaunchArgs], desktop, waitForMenu, opts.env ?? {}));
}

function upLocked(lease: RigLease, timeoutS: number, extraLaunchArgs: string[], desktop: string | null, waitForMenu: boolean, env: Record<string, string>): number {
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
  // Every rig launch runs the slot's own Goldberg identity, never Jon's Steam session.
  ensureSlotIdentity(lease.slot, { home: rigHome, log: say });
  const launchedAt = Date.now();
  const { cmd, env: slotEnv } = openarkArgs(["launch", "--tiny", ...(desktop ? ["--desktop", desktop] : []), ...extraLaunchArgs, "--json"], lease);
  const started = JSON.parse(sh(cmd, { env: { ...env, ...slotEnv } })) as { pid: number; args: string[] };
  writeFileSync(lease.paths.stateFile, JSON.stringify({ pid: started.pid, startedAt: new Date(launchedAt).toISOString(), slot: lease.slot, owner: lease.record.owner, args: started.args, env } satisfies RigState));
  say(`[${lease.slot}] launched rig ARK pid ${started.pid}: ${started.args.join(" ")}${Object.keys(env).length ? ` (env ${Object.entries(env).map(([k, v]) => `${k}=${v}`).join(" ")})` : ""}`);
  const gb = goldbergSteamId(lease.paths.dir);
  if (gb) say(`[${lease.slot}] Steam: Goldberg identity ${gb}; joins only offpc_client testmaps (every testmap unless --no-offpc-client)`);
  if (!waitForMenu) return started.pid;
  const boundedWait = Math.max(1, Math.min(timeoutS, lease.remainingS()));
  // A `--map` launch never shows the main menu (Dec 14: a 600 s menu wait on a map launch): wait for the world.
  const world = extraLaunchArgs.includes("--map");
  const waited = world
    ? sh(openarkArgs(["game", "wait", "world", "--pid", String(started.pid), "--timeout", String(boundedWait), "--json"], lease).cmd, { env: slotEnv, ok: [0, 1], timeoutS: boundedWait + 60 })
    : sh(openarkArgs(["game", "events", "--until", "screen:main_menu", "--pid", String(started.pid), "--timeout", String(boundedWait), "--json"], lease).cmd, { env: slotEnv, ok: [0, 1], timeoutS: boundedWait + 60 });
  let reached = false;
  try {
    const v = JSON.parse(waited) as { ok?: boolean; matched?: unknown };
    reached = world ? v.ok === true : !!v.matched;
  } catch {}
  if (!reached) {
    const crash = crashOf(lease.slot, started.pid, launchedAt);
    if (crash) throw new Error(`${crash}; \`bun tools/accept/rig.ts down --slot ${lease.slot}\` closes it`);
    throw new Error(`[${lease.slot}] rig ARK pid ${started.pid} never reached ${world ? "the world" : "the main menu"} in ${boundedWait} s: ${waited.trim().slice(-600) || "(no output)"}`);
  }
  say(`[${lease.slot}] ${world ? "in the world" : "main menu"} (pid ${started.pid}, ${((Date.now() - launchedAt) / 1000).toFixed(0)} s)`);
  return started.pid;
}

/**
 * Close the leased slot's ARK: the game's own `exit` console command, then terminate after 20 s. Only its pid.
 * A crashed ARK (behind WerFault or a UE4 crash window) is terminated at once, WerFault with it.
 */
export function down(lease: RigLease): void {
  lease.assertValid();
  const pid = rigPid(lease.slot);
  if (!pid) return say(`[${lease.slot}] rig ARK not running`);
  const wer = werFaultFor(pid);
  if (wer.length) {
    say(`[${lease.slot}] ARK pid ${pid} crashed (WerFault pid ${wer.join(", ")}): terminating both`);
    for (const w of wer) sh(["taskkill", "/F", "/PID", String(w)], { ok: [0, 1, 128] });
    try {
      openark(["stop", "--pid", String(pid), "--timeout", "1", "--force"], [0, 1], undefined, lease.slot);
    } catch {}
  } else {
    stopSlotPidDirect(lease.slot, pid);
  }
  if (rigPid(lease.slot) === pid) throw new Error(`[${lease.slot}] rig ARK pid ${pid} is still running after stop`);
  say(`[${lease.slot}] rig ARK pid ${pid} closed`);
}

export function rigLog(slot: RigSlotName = "rig-1"): string {
  return slotPaths(slot, rigHome).logFile;
}

// ---------- CLI ----------

const USAGE = `usage: bun tools/accept/rig.ts <verb> [flags]
  session <rig-1|rig-2|any> --owner <who> [--only] [--ttl <s>] [--wait-timeout <s>]
                       one lease for <who> across every later rig.ts call until \`down\`/\`release\` (waits, printing the holder each minute)
  install [--owner <who>] [--ref <sha>]          build + stage OpenARK.exe, loader + payload (--ref: payload + loader from that commit)
  up [--owner <who>] [--map <Map>] [--mods <ids>] [--opt K=V]... [--timeout <s>]
                       start the slot's ARK (--map: a local listen world, no Steam session; waits for the world, not the menu)
  dev [--owner <who>] [--settle <s>]             live payload swap into the running rig ARK (openark dev into the slot; stays in world)
  ab --map <Map> [--runs <n>] [--a-opt K=V]... [--b-opt K=V]... [--a-ref <sha>] [--b-ref <sha>] [--mods <ids>]
                       A then B launches on one lease: seconds to world, or the crash, per run
  down [--owner <who>] [--keep]                  close the slot's ARK (a crashed one too) and end the lease (--keep holds a session)
  release [--owner <who>]                        close the slot's ARK and end the lease
  openark [--owner <who>] <OpenARK.exe args...>  run OpenARK.exe against the slot (game commands get the slot's own --pid;
                       \`game join --testmap <name>\` reads host:query_port + password from the game host's testmap registry)
  ${DRIVE_USAGE}
  play [--slot <slot>] [--owner <who>] [--fps <N>] [--password <pw>] [--dry-run] [--json] <step...>
                       composable event-driven script against the running slot ARK (join:<host:qport>, spawn,
                       walk:<sec>[:<dir>], look:<yaw>[:<pitch>], say:<text>, console:<cmd>, pos|state, shot:<path>,
                       wait-reconnect[:<sec>]); fail-fast with a per-step timing table (never launches the game)
  acquire [--owner <who>] [--wait] [--json]      one-shot lease held by --holder-pid (prefer \`session\`)
  status [--json] | paths | prepare [--refresh]
  common: --slot <rig-1|rig-2> is a preference (falls back to the free slot unless --only); --owner defaults to $OPENARK_OWNER or the branch`;

function parseCliOpts(rest: string[]) {
  const get = (flag: string): string | undefined => {
    const i = rest.indexOf(flag);
    if (i >= 0) return rest[i + 1];
    const eq = rest.find((a) => a.startsWith(`${flag}=`));
    return eq?.slice(flag.length + 1);
  };
  const getAll = (flag: string): string[] => rest.flatMap((a, i) => (a === flag && rest[i + 1] !== undefined ? [rest[i + 1]!] : a.startsWith(`${flag}=`) ? [a.slice(flag.length + 1)] : []));
  const slotRaw = get("--slot");
  let slot: RigSlotName | undefined;
  if (slotRaw !== undefined) {
    if (!RIG_SLOTS.includes(slotRaw as RigSlotName)) throw new Error(`--slot must be one of ${RIG_SLOTS.join(", ")} (got ${slotRaw})`);
    slot = slotRaw as RigSlotName;
  }
  const num = (flag: string, d: number) => {
    const v = get(flag);
    if (v === undefined) return d;
    const n = Number(v);
    if (!Number.isFinite(n) || n <= 0) throw new Error(`${flag} needs a number of seconds (got '${v}')`);
    return n;
  };
  const ttlRaw = get("--ttl");
  const ttlS = ttlRaw !== undefined ? validateTtl(Number(ttlRaw)) : DEFAULT_LEASE_TTL_S;
  const owner = get("--owner") ?? process.env.OPENARK_OWNER ?? currentBranch();
  const holderPidRaw = get("--holder-pid");
  return {
    slot,
    ttlS,
    owner,
    timeoutS: num("--timeout", 300),
    waitTimeoutS: num("--wait-timeout", 600),
    settleS: get("--settle") !== undefined ? Number(get("--settle")) : 15,
    holderPid: holderPidRaw !== undefined ? Number(holderPidRaw) : undefined,
    ref: get("--ref"),
    map: get("--map"),
    mods: get("--mods"),
    env: parseOpts(getAll("--opt")),
    runs: num("--runs", 1),
    a: { ref: get("--a-ref"), env: parseOpts(getAll("--a-opt")) },
    b: { ref: get("--b-ref"), env: parseOpts(getAll("--b-opt")) },
    only: rest.includes("--only"),
    keep: rest.includes("--keep"),
    wait: rest.includes("--wait"),
    json: rest.includes("--json"),
    refresh: rest.includes("--refresh"),
  };
}

type Cli = ReturnType<typeof parseCliOpts>;

function dirname(p: string): string {
  return resolve(p, "..");
}

/** The slot `owner` holds right now (its session), or null. */
export function ownSlot(owner: string, home: string = rigHome): RigSlotName | null {
  return listSlotLeases(home).find((l) => l.state === "active" && l.record?.owner === owner)?.slot ?? null;
}

/** The lease for one CLI step: the owner's own (re-entered) or a fresh one, waiting when asked. */
async function stepLease(o: Cli): Promise<RigLease> {
  return ensureHolderAsync(await acquireOrWait(o.owner, o.ttlS, { slot: o.slot, only: o.only, wait: o.wait, waitTimeoutS: o.waitTimeoutS }));
}

/** A session lease whose recorded pid is gone (its game closed, its holder ended) gets a fresh stand-in holder. */
export function ensureHolder(lease: RigLease): RigLease {
  const pid = lease.record.pid;
  if (lease.record.session && (pid === process.pid || !isPidAlive(pid))) lease.bindPid(spawnSessionHolder(lease.paths));
  return lease;
}

async function ensureHolderAsync(lease: RigLease): Promise<RigLease> {
  const pid = lease.record.pid;
  if (lease.record.session && (pid === process.pid || !isPidAlive(pid))) {
    const holderPid = spawnSessionHolder(lease.paths);
    // Repoint before rebinding so gpu-broker never sees a gap if an old holder exits.
    await syncGpuBrokerHolder(lease, holderPid);
    lease.bindPid(holderPid);
  }
  return lease;
}

/** A lease to stop a slot: no RAM/VRAM guard (stopping needs none), only that slot, re-entering the owner's own. */
function stopLease(owner: string, slot: RigSlotName): RigLease {
  const existing = readLease(slot, rigHome);
  if (existing && existing.owner !== owner && leaseStatus(existing) === "active") {
    throw new LeaseHeldError(`${formatHeldMessage(existing)}: not yours to stop (add --owner ${existing.owner} if it is)`, [existing]);
  }
  return acquireRigLease(owner, 60, { home: rigHome, slot, only: true, slotRunning: (s) => rigPid(s) !== null, slotPid: rigPid, log: say });
}

/** Live payload swap into the slot's running ARK: `openark dev --tiny <slot>` (payload-only when the slot's loader is this build's). */
export function devSwap(lease: RigLease, settleS = 15): number {
  lease.assertValid();
  const pid = rigPid(lease.slot);
  say(`[${lease.slot}] ${pid ? `live swap into rig ARK pid ${pid}` : "no rig ARK running: the payload loads at the next `up`"}`);
  const p = Bun.spawnSync(["bun", "tools/openark.ts", "dev", "--tiny", lease.paths.dir, "--settle", String(settleS)], {
    cwd: root,
    env: { ...process.env, [LEASE_ENV_VAR]: leaseEnvToken(lease), OPENARK_ACCEPT_RIG: dirname(lease.paths.home) },
    stdout: "inherit",
    stderr: "inherit",
    stdin: "ignore",
  });
  return p.exitCode ?? 1;
}

/** Game agent verbs that talk to one game over its pipe: the rig wrapper scopes them to the slot's own pid. */
const PID_VERBS = new Set(["hello", "state", "console", "settings", "browser", "join", "spawn", "disconnect", "move", "look", "level-up", "engrams", "learn", "action", "wait", "screenshot", "ui", "click", "fill", "close", "goto", "events"]);

/** `openark` args for a slot: the slot's own ARK pid on game commands (Dec 14: `game` refused with two ARKs up, and once named Jon's pid). */
export function scopeToSlot(args: string[], slotPid: number | null): string[] {
  if (args[0] !== "game" || !PID_VERBS.has(args[1] ?? "") || args.includes("--pid")) return args;
  if (slotPid === null) throw new Error("no rig ARK runs in this slot: `bun tools/accept/rig.ts up --owner <who> --map TheIsland` first");
  return [...args, "--pid", String(slotPid)];
}

async function main(argv: string[]): Promise<number> {
  const [verb, ...rest] = argv;
  switch (verb) {
    case "prepare": {
      const o = parseCliOpts(rest);
      prepare(o.refresh, o.slot);
      return 0;
    }
    case "session": {
      const want = rest[0] && !rest[0].startsWith("--") ? rest[0] : "any";
      const o = parseCliOpts(want === rest[0] ? rest.slice(1) : rest);
      if (want !== "any" && !RIG_SLOTS.includes(want as RigSlotName)) throw new Error(`session takes rig-1, rig-2 or any (got ${want})`);
      const slot = want === "any" ? o.slot : (want as RigSlotName);
      const lease = await ensureHolderAsync(await acquireOrWait(o.owner, o.ttlS, { slot, only: o.only, session: true, wait: true, waitTimeoutS: o.waitTimeoutS }));
      const ready = existsSync(join(lease.paths.win64, "ShooterGame.exe"));
      if (o.json) {
        console.log(JSON.stringify({ slot: lease.slot, owner: lease.record.owner, expires: lease.record.expires, ready, pid: rigPid(lease.slot) }, null, 2));
        return 0;
      }
      const R = `bun tools/accept/rig.ts`;
      const w = `--owner ${lease.record.owner}`;
      console.log(`${lease.slot} session for ${lease.record.owner} until ${lease.record.expires}: one lease across rig.ts calls (renewed by each call; taken over only after ${IDLE_LEASE_S / 60} min with no rig ARK and no activity)`);
      if (!ready) console.log(`  ${lease.slot} is not prepared: ${R} prepare --slot ${lease.slot}`);
      console.log(`  export OPENARK_OWNER=${lease.record.owner}   # or pass ${w} to each call`);
      console.log(`  next: ${R} up ${w} --map TheIsland          (local listen world, no Steam session)`);
      console.log(`        ${R} dev ${w}                         (live payload swap, stays in the world)`);
      console.log(`        ${R} openark ${w} game wait world`);
      console.log(`        ${R} down ${w}                        (closes its ARK and ends the session; --keep holds it)`);
      return 0;
    }
    case "install": {
      const o = parseCliOpts(rest);
      const lease = await stepLease(o);
      try {
        install(lease, { ref: o.ref });
      } finally {
        await finishLease(lease);
      }
      return 0;
    }
    case "up": {
      const o = parseCliOpts(rest);
      const lease = await stepLease(o);
      try {
        const pid = up(lease, o.timeoutS, [], lease.paths.desktop, true, { map: o.map, mods: o.mods, env: o.env });
        // The lease follows the live ARK pid (or the caller's --holder-pid) after this CLI exits. A session lease
        // keeps its session flag too, so it stays its owner's after the game closes; the live pid also makes
        // rig code from before sessions (other checkouts) see it as held.
        const targetPid = o.holderPid ?? pid;
        // Move gpu-broker's watch before lease.bindPid so an exiting session holder never drops the GPU lease.
        await syncGpuBrokerHolder(lease, targetPid);
        lease.bindPid(targetPid);
        if (o.json) console.log(JSON.stringify({ slot: lease.slot, pid, lease: lease.record }, null, 2));
        else console.log(pid);
      } catch (e) {
        await finishLease(lease);
        throw e;
      }
      return 0;
    }
    case "dev": {
      const o = parseCliOpts(rest);
      const lease = await stepLease(o);
      try {
        return devSwap(lease, o.settleS);
      } finally {
        await finishLease(lease);
      }
    }
    case "ab": {
      const o = parseCliOpts(rest);
      if (!o.map) throw new Error("ab needs --map <Map> (a local listen world on the rig)");
      const lease = await stepLease(o);
      try {
        const rows = runAb(lease, o);
        console.log(formatAb(rows));
        return rows.some((r) => !r.ok) ? 1 : 0;
      } finally {
        await finishLease(lease);
      }
    }
    case "down":
    case "release": {
      const o = parseCliOpts(rest);
      const slot = o.slot ?? ownSlot(o.owner) ?? "rig-1";
      const lease = stopLease(o.owner, slot);
      try {
        down(lease);
      } finally {
        await releaseBrokerForLease(lease);
        if (verb === "down" && o.keep && lease.record.session) {
          ensureHolder(lease);
          say(`[${slot}] session kept for ${o.owner}`);
        }
        else {
          lease.release();
          say(`[${slot}] released`);
        }
      }
      return 0;
    }
    case "acquire": {
      const o = parseCliOpts(rest);
      const lease = await acquireOrWait(o.owner, o.ttlS, { slot: o.slot, only: o.only, wait: o.wait, waitTimeoutS: o.waitTimeoutS, pid: o.holderPid ?? process.pid });
      if (o.json) console.log(JSON.stringify(lease.record, null, 2));
      else console.log(`${lease.slot} acquired by ${lease.record.owner} (${lease.record.branch}) until ${lease.record.expires}, held by pid ${lease.record.pid}${o.holderPid ? "" : " (this process: it ends when this command does; use `session` to hold across calls)"}`);
      return 0;
    }
    case "openark": {
      const pass = [...rest];
      const take = (flag: string): string | undefined => {
        const i = pass.indexOf(flag);
        if (i < 0 || pass[i + 1] === undefined) return undefined;
        const v = pass[i + 1];
        pass.splice(i, 2);
        return v;
      };
      const slotArg = take("--slot");
      const owner = take("--owner") ?? process.env.OPENARK_OWNER;
      if (slotArg && !RIG_SLOTS.includes(slotArg as RigSlotName)) throw new Error(`--slot must be one of ${RIG_SLOTS.join(", ")}`);
      const slot = (slotArg as RigSlotName | undefined) ?? (owner ? ownSlot(owner) : null) ?? "rig-1";
      let stdin: string | undefined;
      const testmap = pass[0] === "game" && pass[1] === "join" ? take("--testmap") : undefined;
      if (testmap) {
        const t = testmapJoin(testmap);
        pass.splice(2, 0, t.target, ...(t.password ? ["--password-stdin"] : []));
        stdin = t.password ? `${t.password}\n` : undefined;
        say(`[${slot}] testmap ${testmap}: joining ${t.target}${t.password ? " (password from the registry)" : ""}`);
      }
      let args: string[];
      try {
        args = scopeToSlot(pass, rigPid(slot));
        assertJoinable(slotPaths(slot, rigHome).dir, args);
      } catch (e) {
        console.error(`[${slot}] ${(e as Error).message}`);
        return 2;
      }
      const { cmd, env } = openarkArgs(args, slot);
      const p = Bun.spawnSync(cmd, { env: { ...process.env, ...env }, stdout: "inherit", stderr: "inherit", stdin: stdin === undefined ? "inherit" : Buffer.from(stdin) });
      return p.exitCode ?? 1;
    }
    case "drive": {
      const pass = [...rest];
      const take = (flag: string): string | undefined => {
        const i = pass.indexOf(flag);
        return i < 0 || pass[i + 1] === undefined ? undefined : pass.splice(i, 2)[1];
      };
      const slotArg = take("--slot");
      const owner = take("--owner") ?? process.env.OPENARK_OWNER;
      if (slotArg && !RIG_SLOTS.includes(slotArg as RigSlotName)) throw new Error(`--slot must be one of ${RIG_SLOTS.join(", ")}`);
      const slot = (slotArg as RigSlotName | undefined) ?? (owner ? ownSlot(owner) : null) ?? "rig-1";
      // The pid this slot launched (rig.json): looking it up in the process list costs more than the whole drive.
      const pid = readState(slot)?.pid;
      if (!pid) throw new Error(`[${slot}] no rig ARK was launched here: \`bun tools/accept/rig.ts up --owner <who> --map TheIsland\` first`);
      return await drive(pass, pid);
    }
    case "play": {
      const cli = parsePlayArgs(rest);
      const owner = cli.owner ?? process.env.OPENARK_OWNER;
      const slot = cli.slot ?? (owner ? ownSlot(owner) : null) ?? "rig-1";
      // Dry-run never resolves a pid, stages an exe, or touches the slot: it only prints the resolved commands.
      const runner: OpenArkRunner = (args, o) => {
        const scoped = scopeToSlot(args, rigPid(slot));
        assertJoinable(slotPaths(slot, rigHome).dir, scoped);
        return openark(scoped, [0], o?.stdin, slot);
      };
      try {
        const report = await executePlaySteps(cli.steps, { runner, fps: cli.fps, password: cli.password, dryRun: cli.dryRun, slot });
        console.log(cli.json ? formatPlayJson(report) : formatPlayTable(report));
        return 0;
      } catch (e) {
        if (!(e instanceof PlayStepError)) throw e;
        const report: PlayReport = { ok: false, dryRun: cli.dryRun, slot, fps: cli.fps, steps: e.results, error: e.message };
        if (cli.json) console.log(formatPlayJson(report));
        else console.error(`${formatPlayTable(report)}\n${e.message}`);
        return 1;
      }
    }
    case "paths": {
      const o = parseCliOpts(rest);
      const slots = o.slot ? [o.slot] : RIG_SLOTS;
      const out = slots.map((s) => {
        const sp = slotPaths(s, rigHome);
        return { slot: s, dir: sp.dir, win64: sp.win64, payload: join(sp.win64, "ark-payload"), loaderState: join(sp.win64, "ark-payload", "state.json"), log: sp.logFile, diag: join(sp.win64, "ark-render-diag.jsonl"), crashes: join(sp.dir, "ShooterGame", "Saved", "Logs"), lease: sp.leaseFile, rigJson: sp.stateFile, exe: slotExe(s) };
      });
      console.log(JSON.stringify(out, null, 2));
      return 0;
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
          holder: l.record && l.state === "active" ? describeHolders(rigHome, [l.record], Date.now(), (s) => pids.has(s)) : null,
          ageS: l.ageS,
          expiresInS: l.expiresInS,
          last: readState(l.slot),
        };
      });
      console.log(JSON.stringify({ rigHome, slots, jon: jonPids() }, null, 2));
      return 0;
    }
    default:
      console.error(USAGE);
      return 2;
  }
}

// ---------- A/B launches ----------

export interface AbRow { run: number; side: "A" | "B"; ok: boolean; seconds: number; pid: number | null; detail: string }

/** A then B, `runs` times, on one lease: install a side's ref when it differs from what the slot has, launch, time the world, close. */
function runAb(lease: RigLease, o: Cli): AbRow[] {
  const sides = [{ side: "A" as const, ...o.a }, { side: "B" as const, ...o.b }];
  const refs = sides.some((s) => s.ref);
  let installed: string | undefined | null = null; // null: whatever the slot has
  const rows: AbRow[] = [];
  const log = join(root, "target", "accept", `ab-${new Date().toISOString().replace(/[:.]/g, "-")}.jsonl`);
  mkdirSync(dirname(log), { recursive: true });
  for (let run = 1; run <= o.runs; run++) {
    for (const s of sides) {
      if (refs && installed !== (s.ref ?? "")) {
        install(lease, { ref: s.ref });
        installed = s.ref ?? "";
      }
      const t = Date.now();
      let row: AbRow;
      try {
        const pid = up(lease, o.timeoutS, [], lease.paths.desktop, true, { map: o.map, mods: o.mods, env: s.env });
        row = { run, side: s.side, ok: true, seconds: (Date.now() - t) / 1000, pid, detail: "in the world" };
      } catch (e) {
        row = { run, side: s.side, ok: false, seconds: (Date.now() - t) / 1000, pid: rigPid(lease.slot), detail: (e as Error).message.split("\n")[0]! };
      }
      say(`[${lease.slot}] run ${run} ${s.side}: ${row.ok ? `world in ${row.seconds.toFixed(1)} s` : `FAILED after ${row.seconds.toFixed(1)} s: ${row.detail}`}`);
      writeFileSync(log, `${JSON.stringify({ ...row, env: s.env, ref: s.ref ?? null })}\n`, { flag: "a" });
      rows.push(row);
      down(lease);
    }
  }
  say(`rows: ${log}`);
  return rows;
}

export function formatAb(rows: AbRow[]): string {
  const lines = ["run | side | result | seconds | detail", ...rows.map((r) => `${r.run} | ${r.side} | ${r.ok ? "world" : "FAILED"} | ${r.seconds.toFixed(1)} | ${r.detail}`)];
  for (const side of ["A", "B"] as const) {
    const ok = rows.filter((r) => r.side === side && r.ok).map((r) => r.seconds).sort((a, b) => a - b);
    if (ok.length) lines.push(`${side}: median ${ok[Math.floor(ok.length / 2)]!.toFixed(1)} s over ${ok.length} run(s)`);
  }
  return lines.join("\n");
}

if (import.meta.main) {
  try {
    process.exit(await main(process.argv.slice(2)));
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    console.error(e instanceof LeaseHeldError
      ? `${msg}\n  holders: ${describeHolders(rigHome, e.holders, Date.now(), (s) => rigPid(s) !== null) || "-"}\n  next: add --wait (prints the holder each minute), take the other slot (drop --only), or \`bun tools/accept/rig.ts status\``
      : msg);
    process.exit(1);
  }
}

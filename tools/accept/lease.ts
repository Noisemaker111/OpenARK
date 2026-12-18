// Rig slot leases, matched loader+payload staging, shared stream-cache linking, and testmap leases.
//
// Invariants (Stage 73):
// - Every rig launch, stage and stop requires an active, unexpired RigLease (default 30 min, max 2 h).
//   No API returns the rig without a TTL; an unref'd expiry timer stops the slot's ARK if a holder hangs.
// - Lease state lives in <rigHome>/<slot>/lease.json ({slot, owner, pid, branch, since, expires, build?}).
//   A lease is held while `isPidAlive(pid)` AND `now < expires`; dead pids or expired leases are taken over (logged).
// - Second callers get `"held by <owner> (<branch>) since <t>, free at <t>"`, and either take the next free slot
//   (when RAM/VRAM allow, see checkSlotRoom) or wait by event (fs.watch on lease dir + OS Wait-Process handle on
//   holder pids + expiry timer; zero polling).
// - Staging into a rig slot ALWAYS writes loader (d3d11.dll) + signed payload + manifest as one matched pair
//   from one build directory, and stamps the pair into lease.json (lone loader or lone payload is refused).
// - Testmap leases live in <rigHome>/testmaps/<name>.json with the same owner/branch/since/expires model.
import {
  closeSync, existsSync, mkdirSync, openSync, readFileSync, renameSync, rmSync,
  statSync, watch, writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";

export {
  linkStreamCache,
  StageMismatchError,
  stageRigPair,
  type CacheLinkResult,
  type StagePairInput,
} from "./stage.ts";
export {
  findReapableTestmaps,
  listTestmapLeases,
  planTestmapUp,
  readTestmapLease,
  recordTestmapLease,
  releaseTestmapLease,
  TESTMAP_DEFAULT_TTL_S,
  TESTMAP_MAX_TTL_S,
  testmapLeaseDir,
  testmapLeaseFile,
  testmapLeaseState,
  type TestmapLeaseRecord,
  type TestmapUpPlan,
} from "./testmap-lease.ts";

export const RIG_SLOTS = ["rig-1", "rig-2", "rig-3"] as const;
export type RigSlotName = (typeof RIG_SLOTS)[number];

/** Default rig lease TTL: 30 minutes. */
export const DEFAULT_LEASE_TTL_S = 30 * 60;
/** Hard maximum rig lease TTL: 2 hours. Forever-holds are impossible. */
export const MAX_LEASE_TTL_S = 2 * 60 * 60;
/** Minimum free RAM (GiB) per ARK instance (~6-8 GB each). */
export const RIG_MIN_RAM_GIB = 8;
/** Free VRAM a rig ARK needs to start beside Jon's game (Zero-TDR guard). */
export const RIG_MIN_VRAM_MIB = 2560;

const CLAIM_STALE_MS = 15_000;

export interface BuildStamp {
  buildId: string;
  version: string;
  loaderSha12: string;
  payloadSha12: string;
  symbolsSha12?: string;
  stagedAt: string;
}

export interface LeaseRecord {
  slot: RigSlotName;
  owner: string;
  pid: number;
  branch: string;
  since: string;
  expires: string;
  /**
   * A session lease (`rig.ts session`) is held by its owner, not by a process: it lives from `session` to
   * `down`/`release` across separate rig.ts calls, bounded by its TTL and the idle takeover (no rig ARK and no
   * activity for IDLE_LEASE_S). Dec 14: leases bound to the short-lived acquiring pid read `dead_pid` the moment
   * the CLI exited, so workers hand-built holder processes and still lost slots between install and proof.
   */
  session?: boolean;
  build?: BuildStamp;
}

export interface SlotPaths {
  slot: RigSlotName;
  home: string;
  dir: string;
  win64: string;
  appData: string;
  leaseFile: string;
  claimFile: string;
  stateFile: string;
  logFile: string;
  desktop: string;
}

export type LeaseStateKind = "free" | "active" | "dead_pid" | "expired";

export interface SlotLeaseInfo {
  slot: RigSlotName;
  state: LeaseStateKind;
  record: LeaseRecord | null;
  ageS: number | null;
  expiresInS: number | null;
}

export class LeaseHeldError extends Error {
  readonly holders: LeaseRecord[];
  /** Why an extra slot was refused for lack of room (kept name from the two-slot era). */
  readonly slot2BlockedReason?: string;
  constructor(message: string, holders: LeaseRecord[], slot2BlockedReason?: string) {
    super(message);
    this.name = "LeaseHeldError";
    this.holders = holders;
    this.slot2BlockedReason = slot2BlockedReason;
  }
}

export class LeaseInvalidError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "LeaseInvalidError";
  }
}

export interface RigLease {
  readonly slot: RigSlotName;
  readonly paths: SlotPaths;
  readonly record: LeaseRecord;
  /** Throws LeaseInvalidError if expired, released, or taken over by another holder. */
  assertValid(): void;
  /** Remaining whole seconds until expiry (0 when expired). */
  remainingS(): number;
  /** Stamp a matched loader+payload build pair into lease.json (must hold a valid lease). */
  stampBuild(stamp: BuildStamp): LeaseRecord;
  /** Rebind the lease's holder pid (e.g. CLI `rig up` binding to the launched ARK pid). */
  bindPid(newPid: number): LeaseRecord;
  /** Release the lease (only deletes lease.json if still owned by this exact lease). */
  release(): void;
}

export function defaultRigHome(): string {
  return process.env.OPENARK_ACCEPT_RIG || join(process.env.LOCALAPPDATA ?? "", "OpenARK-accept");
}

export function slotPaths(slot: RigSlotName, home: string = defaultRigHome()): SlotPaths {
  const slotHome = join(home, slot);
  const dir = join(slotHome, "ARK (Stream)");
  const win64 = join(dir, "ShooterGame", "Binaries", "Win64");
  return {
    slot,
    home: slotHome,
    dir,
    win64,
    appData: join(slotHome, "appdata"),
    leaseFile: join(slotHome, "lease.json"),
    claimFile: join(slotHome, "lease.claim"),
    stateFile: join(slotHome, "rig.json"),
    logFile: join(win64, "ark-render.log"),
    desktop: slot === "rig-1" ? "openark-accept" : `openark-accept-${RIG_SLOTS.indexOf(slot) + 1}`,
  };
}

export function allSlotPaths(home: string = defaultRigHome()): SlotPaths[] {
  return RIG_SLOTS.map((s) => slotPaths(s, home));
}

export function sharedStreamCache(home: string = defaultRigHome()): string {
  return join(home, "stream-cache");
}

const normPath = (p: string) => resolve(p).toLowerCase().replace(/\//g, "\\").replace(/\\+$/, "");

/** True when `exePath` lives anywhere inside `rigHome` (any slot or legacy rig copy). */
export function isRigExe(exePath: string, home: string = defaultRigHome()): boolean {
  if (!exePath || !home) return false;
  const p = normPath(exePath);
  const h = normPath(home);
  return p === h || p.startsWith(`${h}\\`);
}

/** Which rig slot a path belongs to (or "rig-1" for legacy `<rigHome>\ARK (Stream)`), else null. */
export function detectRigSlot(targetPath: string, home: string = defaultRigHome()): RigSlotName | null {
  if (!targetPath || !home) return null;
  const p = normPath(targetPath);
  for (const slot of RIG_SLOTS) {
    const sh = normPath(slotPaths(slot, home).home);
    if (p === sh || p.startsWith(`${sh}\\`)) return slot;
  }
  const legacyDir = normPath(join(home, "ARK (Stream)"));
  if (p === legacyDir || p.startsWith(`${legacyDir}\\`)) return "rig-1";
  return null;
}

/** Validate a lease TTL in seconds. Default 30 min, max 2 h; refuses <= 0, NaN, Infinity, or > 2 h. */
export function validateTtl(ttlS: number = DEFAULT_LEASE_TTL_S): number {
  if (typeof ttlS !== "number" || !Number.isFinite(ttlS) || ttlS <= 0) {
    throw new Error(`lease ttl must be a finite number of seconds in (0, ${MAX_LEASE_TTL_S}] (got ${String(ttlS)}); forever-holds are forbidden`);
  }
  if (ttlS > MAX_LEASE_TTL_S) {
    throw new Error(`lease ttl ${ttlS}s exceeds max ${MAX_LEASE_TTL_S}s (2 h); forever-holds are forbidden`);
  }
  return Math.ceil(ttlS);
}

/** True while OS process `pid` exists. */
export function isPidAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (e: unknown) {
    // EPERM means the process exists under another user/elevation; ESRCH means dead.
    const code = (e as { code?: string })?.code;
    return code === "EPERM";
  }
}

/** Current git branch name (or HEAD short SHA / "unknown"). */
export function currentBranch(cwd: string = process.cwd()): string {
  try {
    const p = Bun.spawnSync(["git", "branch", "--show-current"], { cwd, stdout: "pipe", stderr: "ignore" });
    const b = p.stdout.toString().trim();
    if (p.exitCode === 0 && b) return b;
    const h = Bun.spawnSync(["git", "rev-parse", "--short", "HEAD"], { cwd, stdout: "pipe", stderr: "ignore" });
    const sha = h.stdout.toString().trim();
    return h.exitCode === 0 && sha ? `detached:${sha}` : "unknown";
  } catch {
    return "unknown";
  }
}

/** Canonical human message when another holder owns a slot or testmap. */
export function formatHeldMessage(rec: { slot?: string; name?: string; owner: string; branch: string; since: string; expires: string }): string {
  const prefix = rec.slot ? `${rec.slot}: ` : rec.name ? `testmap ${rec.name}: ` : "";
  return `${prefix}held by ${rec.owner} (${rec.branch}) since ${rec.since}, free at ${rec.expires}`;
}

export function formatDuration(seconds: number): string {
  const s = Math.max(0, Math.round(seconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const rem = s % 60;
  if (h > 0) return `${h}h${String(m).padStart(2, "0")}m`;
  if (m > 0) return `${m}m${String(rem).padStart(2, "0")}s`;
  return `${rem}s`;
}

/** Classify a lease record at `nowMs` given a pid liveness probe. */
export function leaseStatus(
  rec: LeaseRecord | null,
  nowMs: number = Date.now(),
  alive: (pid: number) => boolean = isPidAlive,
): LeaseStateKind {
  if (!rec) return "free";
  const expMs = Date.parse(rec.expires);
  if (!Number.isFinite(expMs) || expMs <= nowMs) return "expired";
  if (!rec.session && !alive(rec.pid)) return "dead_pid";
  return "active";
}

/** Another slot's claim on future room when deciding whether `target` may also start. */
export interface SlotRoomOther {
  slot: RigSlotName;
  /** Its ARK is running: already subtracted from the free RAM/VRAM numbers, so it reserves nothing more. */
  running: boolean;
  /** It holds an active lease: a not-yet-started ARK there still needs one ARK's worth reserved. */
  leased: boolean;
}

function reservedSuffix(others: readonly SlotRoomOther[]): string {
  const names = others.filter((o) => o.leased && !o.running).map((o) => o.slot);
  if (!names.length) return "";
  return names.length === 1 ? ` while ${names[0]} is leased` : ` while ${names.join(", ")} are leased`;
}

/** How many ARKs the free numbers must still cover: the candidate plus every leased-not-running other slot. */
export function slotRoomArkCount(others: readonly SlotRoomOther[]): number {
  return 1 + others.filter((o) => o.leased && !o.running).length;
}

/**
 * RAM guard for taking `target` beside the other slots: each ARK uses ~6-8 GiB.
 * A running other slot is already subtracted from `freeRamGiB`, so it reserves nothing; a leased
 * other slot whose ARK has not started yet reserves one ARK's worth each, on top of the candidate.
 * Fails closed on non-finite free RAM.
 */
export function checkSlotRam(
  freeRamGiB: number,
  target: RigSlotName,
  others: readonly SlotRoomOther[],
  minPerArkGiB: number = RIG_MIN_RAM_GIB,
): { ok: boolean; requiredGiB: number; reason?: string } {
  const requiredGiB = minPerArkGiB * slotRoomArkCount(others);
  if (!Number.isFinite(freeRamGiB) || freeRamGiB < requiredGiB) {
    return {
      ok: false,
      requiredGiB,
      reason: `only ${Number.isFinite(freeRamGiB) ? freeRamGiB.toFixed(1) : "?"} GiB RAM free (need >= ${requiredGiB} GiB for ${target}${reservedSuffix(others)})`,
    };
  }
  return { ok: true, requiredGiB };
}

/**
 * Room (RAM + VRAM) for `target` next to the other slots, Jon's ARK included in the free numbers.
 * Dec 14: rig-2 checked RAM only, then started into 2.5 GB free VRAM and failed 4 of 5 scenarios instead of waiting.
 * A null VRAM reading (no nvidia-smi answer) skips only the VRAM leg; RAM still fails closed.
 */
export function checkSlotRoom(
  freeRamGiB: number,
  freeVramMiB: number | null,
  target: RigSlotName,
  others: readonly SlotRoomOther[],
): { ok: boolean; reason?: string } {
  const ram = checkSlotRam(freeRamGiB, target, others);
  if (!ram.ok) return ram;
  const needVram = RIG_MIN_VRAM_MIB * slotRoomArkCount(others);
  if (freeVramMiB !== null && !(freeVramMiB >= needVram)) {
    return { ok: false, reason: `only ${freeVramMiB} MiB VRAM free (need >= ${needVram} MiB for ${target}${reservedSuffix(others)})` };
  }
  return { ok: true };
}

/** Slot-2 RAM guard (kept for existing callers): rig-2 beside a leased rig-1. */
export function checkSlot2Ram(
  freeRamGiB: number,
  slot1Running: boolean,
  minPerArkGiB: number = RIG_MIN_RAM_GIB,
): { ok: boolean; requiredGiB: number; reason?: string } {
  return checkSlotRam(freeRamGiB, "rig-2", [{ slot: "rig-1", running: slot1Running, leased: true }], minPerArkGiB);
}

/** Slot-2 room guard (kept for existing callers): rig-2 beside a leased rig-1. */
export function checkSlot2Room(freeRamGiB: number, freeVramMiB: number | null, slot1Running: boolean): { ok: boolean; reason?: string } {
  return checkSlotRoom(freeRamGiB, freeVramMiB, "rig-2", [{ slot: "rig-1", running: slot1Running, leased: true }]);
}

function writeJsonAtomic(filePath: string, data: unknown): void {
  mkdirSync(dirname(filePath), { recursive: true });
  const tmp = `${filePath}.${process.pid}.${Date.now()}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(data, null, 2)}\n`);
  renameSync(tmp, filePath);
}

export function readLease(slot: RigSlotName, home: string = defaultRigHome()): LeaseRecord | null {
  const file = slotPaths(slot, home).leaseFile;
  if (!existsSync(file)) return null;
  try {
    const raw = JSON.parse(readFileSync(file, "utf8")) as Partial<LeaseRecord>;
    if (!raw || typeof raw.owner !== "string" || typeof raw.pid !== "number" || typeof raw.expires !== "string") return null;
    return {
      slot: raw.slot ?? slot,
      owner: raw.owner,
      pid: raw.pid,
      branch: typeof raw.branch === "string" ? raw.branch : "unknown",
      since: typeof raw.since === "string" ? raw.since : new Date(0).toISOString(),
      expires: raw.expires,
      ...(raw.session ? { session: true } : {}),
      ...(raw.build ? { build: raw.build } : {}),
    };
  } catch {
    return null;
  }
}

export function listSlotLeases(
  home: string = defaultRigHome(),
  nowMs: number = Date.now(),
  alive: (pid: number) => boolean = isPidAlive,
): SlotLeaseInfo[] {
  return RIG_SLOTS.map((slot) => {
    const rec = readLease(slot, home);
    const state = leaseStatus(rec, nowMs, alive);
    const sinceMs = rec ? Date.parse(rec.since) : NaN;
    const expMs = rec ? Date.parse(rec.expires) : NaN;
    return {
      slot,
      state,
      record: rec,
      ageS: Number.isFinite(sinceMs) ? Math.max(0, Math.floor((nowMs - sinceMs) / 1000)) : null,
      expiresInS: Number.isFinite(expMs) ? Math.floor((expMs - nowMs) / 1000) : null,
    };
  });
}

/** Short critical section around lease.json read-check-write using O_CREAT|O_EXCL. */
function withClaimLock<T>(claimFile: string, fn: () => T): T {
  mkdirSync(dirname(claimFile), { recursive: true });
  const deadline = Date.now() + 5_000;
  let fd: number | null = null;
  while (fd === null) {
    try {
      fd = openSync(claimFile, "wx");
    } catch (e: unknown) {
      const code = (e as { code?: string })?.code;
      if (code !== "EEXIST") throw e;
      try {
        const st = statSync(claimFile);
        if (Date.now() - st.mtimeMs > CLAIM_STALE_MS) {
          rmSync(claimFile, { force: true });
          continue;
        }
      } catch {
        continue;
      }
      if (Date.now() >= deadline) throw new Error(`timed out acquiring claim mutex ${claimFile}`);
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 15);
    }
  }
  try {
    return fn();
  } finally {
    try { closeSync(fd); } catch {}
    rmSync(claimFile, { force: true });
  }
}

export interface AcquireOpts {
  home?: string;
  /** Preferred slot: falls back to the other free slot unless `only` (Dec 14: a proof pinned to a VRAM-gated rig-2 waited 22 min while rig-1 sat free). */
  slot?: RigSlotName;
  /** Take `slot` or nothing. */
  only?: boolean;
  /** Write a session lease (held by owner until down/release/TTL/idle, not by a pid). */
  session?: boolean;
  pid?: number;
  branch?: string;
  now?: () => number;
  isPidAlive?: (pid: number) => boolean;
  freeRamGiB?: () => number;
  freeVramMiB?: () => number | null;
  slotRunning?: (slot: RigSlotName) => boolean;
  /** The slot's running rig ARK pid (protects a game launched under a lease whose holder process exited). */
  slotPid?: (slot: RigSlotName) => number | null;
  onExpire?: (lease: RigLease) => void;
  log?: (msg: string) => void;
}

export interface AcquireWaitOpts extends AcquireOpts {
  wait?: boolean;
  /** Max seconds to wait for a held slot before failing (default 600). */
  waitTimeoutS?: number;
  /** Checked before each wait and after each wakeup: false ends the wait with LeaseNoLongerWantedError. */
  stillWanted?: () => boolean;
  /** More pids whose exit wakes the wait (e.g. the game a closer was started for), so stillWanted is rechecked then. */
  wakePids?: number[];
}

/** The waiter's reason to hold the slot went away while it waited (its game exited or was replaced). */
export class LeaseNoLongerWantedError extends Error {}

function makeLeaseHandle(
  initial: LeaseRecord,
  paths: SlotPaths,
  opts: {
    now: () => number;
    isPidAlive: (pid: number) => boolean;
    onExpire?: (lease: RigLease) => void;
    log: (msg: string) => void;
  },
): RigLease {
  let current: LeaseRecord = { ...initial };
  let released = false;

  const sameLease = (r: LeaseRecord | null): r is LeaseRecord => !!r && r.pid === current.pid && r.since === current.since;
  const isStillMine = (): { ok: boolean; why?: string } => {
    if (released) return { ok: false, why: `lease on ${current.slot} was already released` };
    const onDisk = readLease(current.slot, dirname(paths.home));
    // The owner re-entering from another rig.ts call renews the same lease (same pid + since, later expiry).
    if (sameLease(onDisk) && Date.parse(onDisk.expires) > Date.parse(current.expires)) current = onDisk;
    const nowMs = opts.now();
    if (Date.parse(current.expires) <= nowMs) {
      return { ok: false, why: `lease on ${current.slot} expired at ${current.expires}` };
    }
    if (!onDisk) return { ok: false, why: `lease on ${current.slot} was removed from disk` };
    if (!sameLease(onDisk)) {
      return { ok: false, why: `lease on ${current.slot} was taken over (${formatHeldMessage(onDisk)})` };
    }
    return { ok: true };
  };

  let timer: ReturnType<typeof setTimeout> | null = null;
  const lease: RigLease = {
    get slot() { return current.slot; },
    get paths() { return paths; },
    get record() { return current; },
    assertValid() {
      const check = isStillMine();
      if (!check.ok) throw new LeaseInvalidError(check.why!);
    },
    remainingS() {
      const ms = Date.parse(current.expires) - opts.now();
      return ms > 0 ? Math.ceil(ms / 1000) : 0;
    },
    stampBuild(stamp: BuildStamp) {
      lease.assertValid();
      return withClaimLock(paths.claimFile, () => {
        lease.assertValid();
        current = { ...current, build: stamp };
        writeJsonAtomic(paths.leaseFile, current);
        return current;
      });
    },
    bindPid(newPid: number) {
      if (!Number.isInteger(newPid) || newPid <= 0) throw new Error(`bad pid: ${newPid}`);
      lease.assertValid();
      return withClaimLock(paths.claimFile, () => {
        lease.assertValid();
        current = { ...current, pid: newPid };
        writeJsonAtomic(paths.leaseFile, current);
        return current;
      });
    },
    release() {
      if (released) return;
      released = true;
      if (timer) {
        clearTimeout(timer);
        timer = null;
      }
      try {
        withClaimLock(paths.claimFile, () => {
          const onDisk = readLease(current.slot, dirname(paths.home));
          if (onDisk && onDisk.pid === current.pid && onDisk.since === current.since) {
            rmSync(paths.leaseFile, { force: true });
          }
        });
      } catch {}
    },
  };

  // Unref'd expiry guard: never keeps a clean process alive, but if a caller hangs forever
  // (like pid-probe's `await new Promise(()=>{})`), stops its slot's ARK and releases the lease at TTL.
  const arm = () => {
    const delayMs = Math.max(1, Date.parse(current.expires) - opts.now());
    timer = setTimeout(() => {
      if (released) return;
      const onDisk = readLease(current.slot, dirname(paths.home));
      if (sameLease(onDisk) && Date.parse(onDisk.expires) > opts.now()) {
        current = onDisk; // renewed by its owner from another call: not expired
        return arm();
      }
      opts.log(`lease expired on ${current.slot} (owner ${current.owner}, ttl reached at ${current.expires}); releasing`);
      try { opts.onExpire?.(lease); } catch {}
      lease.release();
    }, delayMs);
    if (typeof (timer as { unref?: () => void }).unref === "function") (timer as { unref: () => void }).unref();
  };
  arm();

  return lease;
}

type TrySlotResult =
  | { ok: true; lease: RigLease }
  | { ok: false; holder: LeaseRecord };

/**
 * A lease whose slot runs no rig ARK and saw no activity (lease written, game started, game log written) for this
 * long is idle: a waiter takes it over. Dec 14: workers held a slot for up to 2 h while building or reading, and
 * accept and other workers waited on it with no game running.
 */
export const IDLE_LEASE_S = 15 * 60;

/** The last time the holder did anything on its slot. */
export function slotLastActivityMs(paths: SlotPaths, rec: LeaseRecord): number {
  const t = [Date.parse(rec.since)];
  for (const f of [paths.leaseFile, paths.stateFile, paths.logFile]) {
    try {
      t.push(statSync(f).mtimeMs);
    } catch {}
  }
  return Math.max(...t.filter(Number.isFinite));
}

function readJson<T>(file: string): T | null {
  try {
    return JSON.parse(readFileSync(file, "utf8")) as T;
  } catch {
    return null;
  }
}

/** True when the slot's running ARK `arkPid` was launched under lease `rec` (rig.json names it, started after the lease). */
export function launchedUnder(paths: SlotPaths, rec: LeaseRecord, arkPid: number): boolean {
  const st = readJson<{ pid?: number; startedAt?: string }>(paths.stateFile);
  return st?.pid === arkPid && Date.parse(st.startedAt ?? "") >= Date.parse(rec.since) - 5_000;
}

/** True when `arkPid` is an accept run's idle session game (tools/accept/session.ts): left for the next scenario or its closer. */
export function idleAcceptGame(paths: SlotPaths, arkPid: number): boolean {
  const s = readJson<{ pid?: number; idleSince?: string }>(join(paths.dir, "accept-session.json"));
  return s?.pid === arkPid && !!s.idleSince;
}

function tryAcquireSlot(
  slot: RigSlotName,
  owner: string,
  ttlS: number,
  opts: Required<Pick<AcquireOpts, "home" | "pid" | "branch" | "now" | "isPidAlive" | "log">> & { onExpire?: (l: RigLease) => void; slotRunning?: (slot: RigSlotName) => boolean; slotPid?: (slot: RigSlotName) => number | null; session?: boolean },
): TrySlotResult {
  const paths = slotPaths(slot, opts.home);
  return withClaimLock(paths.claimFile, () => {
    const existing = readLease(slot, opts.home);
    const nowMs = opts.now();
    const st = leaseStatus(existing, nowMs, opts.isPidAlive);
    if (st === "dead_pid" && existing && existing.owner !== owner && opts.slotPid) {
      const arkPid = opts.slotPid(slot);
      if (arkPid !== null && launchedUnder(paths, existing, arkPid) && !idleAcceptGame(paths, arkPid)) {
        // Its holder process exited but the game it launched still runs: still theirs until the lease expires.
        // Dec 14: another worker took rig-2 over while the first worker's ARK was running in it.
        return { ok: false, holder: existing };
      }
    }
    if (st === "active" && existing && existing.owner === owner) {
      // Re-entry: the owner's own lease (a session from an earlier rig.ts call, or its `up` bound to the ARK pid).
      // Same pid + since, so every handle of it stays valid; the expiry moves out to now + ttl, never in.
      // Dec 14: `install` refused its owner's own lease and workers did release -> install -> re-acquire (a race).
      const expires = new Date(Math.max(Date.parse(existing.expires), nowMs + ttlS * 1000)).toISOString();
      const rec: LeaseRecord = { ...existing, expires, ...(opts.session ? { session: true } : {}) };
      writeJsonAtomic(paths.leaseFile, rec);
      opts.log(`${slot}: re-entered ${owner}'s own ${rec.session ? "session " : ""}lease (since ${rec.since}, until ${rec.expires})`);
      return { ok: true, lease: makeLeaseHandle(rec, paths, opts) };
    }
    if (st === "active" && existing) {
      const idleS = (nowMs - slotLastActivityMs(paths, existing)) / 1000;
      if (!opts.slotRunning || opts.slotRunning(slot) || idleS < IDLE_LEASE_S) return { ok: false, holder: existing };
      opts.log(`takeover ${slot}: holder ${existing.owner} (${existing.branch}, pid ${existing.pid}) runs no rig ARK and was idle ${Math.round(idleS / 60)} min (>= ${IDLE_LEASE_S / 60})`);
    }
    if (existing && (st === "dead_pid" || st === "expired")) {
      const why = st === "dead_pid"
        ? `previous holder ${existing.owner} (${existing.branch}, pid ${existing.pid}) is dead`
        : `previous holder ${existing.owner} (${existing.branch}, pid ${existing.pid}) expired at ${existing.expires}`;
      opts.log(`takeover ${slot}: ${why}`);
    }
    const rec: LeaseRecord = {
      slot,
      owner,
      pid: opts.pid,
      branch: opts.branch,
      since: new Date(nowMs).toISOString(),
      expires: new Date(nowMs + ttlS * 1000).toISOString(),
      ...(opts.session ? { session: true } : {}),
      ...(existing?.build ? { build: existing.build } : {}),
    };
    writeJsonAtomic(paths.leaseFile, rec);
    return { ok: true, lease: makeLeaseHandle(rec, paths, opts) };
  });
}

/**
 * Acquire a rig slot lease with a mandatory bounded TTL (default 30 min, max 2 h).
 * Picks the first free slot with room: `rig-1`, then `rig-2`, then `rig-3` (a preferred `--slot`
 * goes first, then the rest in order, unless `--only`). An extra slot is taken only when free RAM
 * and VRAM cover it plus every leased-not-running slot beside it (fail closed, see `checkSlotRoom`).
 * Throws LeaseHeldError if every slot is busy or roomless.
 */
export function acquireRigLease(owner: string, ttlS: number = DEFAULT_LEASE_TTL_S, opts: AcquireOpts = {}): RigLease {
  if (!owner || !owner.trim()) throw new Error("lease owner must be non-empty");
  const validTtl = validateTtl(ttlS);
  const home = opts.home ?? defaultRigHome();
  const pid = opts.pid ?? process.pid;
  const branch = opts.branch ?? currentBranch();
  const now = opts.now ?? (() => Date.now());
  const alive = opts.isPidAlive ?? isPidAlive;
  const log = opts.log ?? ((m: string) => console.log(`[rig-lease] ${m}`));
  const common = { home, pid, branch, now, isPidAlive: alive, log, onExpire: opts.onExpire, slotRunning: opts.slotRunning, slotPid: opts.slotPid, session: opts.session };
  const who = owner.trim();

  // The owner's own live lease on any slot comes back first (re-entry), wherever it is.
  for (const s of opts.only && opts.slot ? [opts.slot] : RIG_SLOTS) {
    const rec = readLease(s, home);
    if (rec?.owner === who && leaseStatus(rec, now(), alive) === "active") {
      const r = tryAcquireSlot(s, who, validTtl, common);
      if (r.ok) return r.lease;
    }
  }

  const order: RigSlotName[] = opts.only && opts.slot
    ? [opts.slot]
    : opts.slot
      ? [opts.slot, ...RIG_SLOTS.filter((s) => s !== opts.slot)]
      : [...RIG_SLOTS];

  const holders: LeaseRecord[] = [];
  const blocked: { slot: RigSlotName; reason: string }[] = [];
  for (const slot of order) {
    if (opts.freeRamGiB) {
      const others: SlotRoomOther[] = RIG_SLOTS.filter((s) => s !== slot).map((s) => ({
        slot: s,
        leased: leaseStatus(readLease(s, home), now(), alive) === "active",
        running: opts.slotRunning?.(s) ?? false,
      }));
      const room = checkSlotRoom(opts.freeRamGiB(), opts.freeVramMiB?.() ?? null, slot, others);
      if (!room.ok) {
        const reason = room.reason!;
        blocked.push({ slot, reason });
        const held = readLease(slot, home);
        if (held && leaseStatus(held, now(), alive) === "active" && !holders.includes(held)) holders.push(held);
        if (opts.only) throw new LeaseHeldError(`cannot use ${slot}: ${reason}`, holders, reason);
        log(`${slot} unavailable (${reason}); trying next slot for ${who}`);
        continue;
      }
    }
    const r = tryAcquireSlot(slot, who, validTtl, common);
    if (r.ok) {
      if (holders.length) log(`${holders.map((h) => `${h.slot} busy (${h.owner})`).join("; ")}; acquired ${slot} for ${who}`);
      return r.lease;
    }
    holders.push(r.holder);
  }

  if (blocked.length) {
    const heldText = holders.map(formatHeldMessage).join("; ");
    throw new LeaseHeldError(
      `${heldText ? `${heldText} ` : ""}(${blocked.map((b) => `${b.slot} unavailable: ${b.reason}`).join("; ")})`,
      holders,
      blocked[0]!.reason,
    );
  }
  throw new LeaseHeldError(`all rig slots busy: ${holders.map(formatHeldMessage).join("; ")}`, holders);
}

/** Wait until a lease file changes, any holder pid exits (OS Wait-Process handle), or earliest expiry arrives. */
async function waitForLeaseEvent(
  home: string,
  slots: readonly RigSlotName[],
  holders: LeaseRecord[],
  deadlineMs: number,
  wakePids: number[] = [],
): Promise<void> {
  const cleanups: (() => void)[] = [];
  await new Promise<void>((resolveP) => {
    let settled = false;
    const done = () => {
      if (settled) return;
      settled = true;
      for (const fn of cleanups) {
        try { fn(); } catch {}
      }
      resolveP();
    };

    // 1. fs.watch on each candidate slot home (fires immediately when lease.json is deleted or rewritten).
    for (const slot of slots) {
      const dir = slotPaths(slot, home).home;
      mkdirSync(dir, { recursive: true });
      try {
        const w = watch(dir, (_ev, fname) => {
          if (!fname || String(fname).includes("lease.json")) done();
        });
        cleanups.push(() => w.close());
      } catch {}
    }

    // 2. OS process-exit wait on every active holder pid: Wait-Process on Windows, `tail --pid` elsewhere
    // (CI runs Linux); one waiter per pid, raced, so ANY holder exiting wakes us. Only live pids: a session lease or
    // a game kept by a dead holder names a pid that is already gone, and waiting on it returned at once (a spin).
    // The slots' running games and the caller's wakePids count too: one exiting frees a slot held for it.
    const pids = [...new Set([...holders.map((h) => h.pid), ...wakePids].filter((p) => Number.isInteger(p) && p > 0 && isPidAlive(p)))];
    if (pids.length) {
      for (const pid of pids) {
        try {
          const cmd = process.platform === "win32"
            ? ["powershell", "-NoProfile", "-NonInteractive", "-Command", `Wait-Process -Id ${pid} -ErrorAction SilentlyContinue`]
            : ["tail", `--pid=${pid}`, "-f", "/dev/null"];
          const proc = Bun.spawn(cmd, { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
          cleanups.push(() => { try { proc.kill(); } catch {} });
          void proc.exited.then(() => done());
        } catch {}
      }
    }

    // 3. Single wakeup timer at the earliest lease expiry or outer wait deadline.
    // A holder that goes idle (IDLE_LEASE_S with no game and no activity) can be taken over then too.
    const expiries = holders.flatMap((h) => [Date.parse(h.expires), slotLastActivityMs(slotPaths(h.slot, home), h) + IDLE_LEASE_S * 1000]).filter(Number.isFinite);
    const earliest = expiries.length ? Math.min(...expiries, deadlineMs) : deadlineMs;
    const waitMs = Math.max(50, earliest - Date.now() + 50);
    const t = setTimeout(done, waitMs);
    cleanups.push(() => clearTimeout(t));
  });
}

/**
 * Acquire a rig lease, optionally waiting by event (`wait: true`) until a slot frees up
 * (via lease release, holder pid death, or lease expiry).
 */
export async function acquireRigLeaseOrWait(
  owner: string,
  ttlS: number = DEFAULT_LEASE_TTL_S,
  opts: AcquireWaitOpts = {},
): Promise<RigLease> {
  const validTtl = validateTtl(ttlS);
  const home = opts.home ?? defaultRigHome();
  const log = opts.log ?? ((m: string) => console.log(`[rig-lease] ${m}`));
  const waitTimeoutS = opts.waitTimeoutS ?? 600;
  const startMs = Date.now();
  const deadlineMs = startMs + waitTimeoutS * 1000;
  let loggedAt = 0;

  for (;;) {
    if (opts.stillWanted && !opts.stillWanted()) throw new LeaseNoLongerWantedError(`${owner}: no longer needs a rig slot`);
    try {
      return acquireRigLease(owner, validTtl, opts);
    } catch (e) {
      if (!(e instanceof LeaseHeldError) || !opts.wait) throw e;
      if (Date.now() >= deadlineMs) {
        throw new LeaseHeldError(`timed out after ${waitTimeoutS}s waiting for a rig slot: ${e.message}`, e.holders, e.slot2BlockedReason);
      }
      // Who holds it and why, at once and then every minute (Dec 14: a silent 600 s wait read as a hang).
      if (!loggedAt || Date.now() - loggedAt >= WAIT_LOG_EVERY_MS) {
        const held = describeHolders(home, e.holders, Date.now(), opts.slotRunning);
        log(`${loggedAt ? `still waiting (${formatDuration((Date.now() - startMs) / 1000)})` : "waiting for rig slot"}: ${e.message}${held ? `; ${held}` : ""}`);
        loggedAt = Date.now();
      }
      const watchSlots = opts.slot && opts.only ? [opts.slot] : RIG_SLOTS;
      const gamePids = e.holders.flatMap((h) => opts.slotPid?.(h.slot) ?? []);
      await waitForLeaseEvent(home, watchSlots, e.holders, Math.min(deadlineMs, Date.now() + WAIT_LOG_EVERY_MS), [...(opts.wakePids ?? []), ...gamePids]);
    }
  }
}

const WAIT_LOG_EVERY_MS = 60_000;

/**
 * A session lease's stand-in holder: a detached idle process whose pid the lease records, so rig code that only knows
 * pid-held leases (checkouts from before sessions) sees the slot as held too (Dec 14: an accept run on main took a
 * session over twice in 30 s). It exits on its own once lease.json stops naming it (released, rebound to the ARK,
 * taken over) or expires; it never touches the slot. Returns its pid.
 */
export function spawnSessionHolder(paths: SlotPaths): number {
  const script = `
const { readFileSync, watch } = require("node:fs");
const [file, dir] = process.argv.slice(-2), t0 = Date.now(); // bun -e: no script path in argv
let seen = false;
const check = () => {
  let r = null;
  try { r = JSON.parse(readFileSync(file, "utf8")); } catch {}
  if (r && r.pid === process.pid) seen = true;
  const mine = r && r.pid === process.pid && Date.parse(r.expires) > Date.now();
  if (!mine && (seen || Date.now() - t0 > 15000)) process.exit(0);
};
try { watch(dir, () => check()); } catch {}
check();
setTimeout(check, 15500);
setInterval(check, 30000);`;
  const p = Bun.spawn([process.execPath, "-e", script, paths.leaseFile, paths.home], { stdin: "ignore", stdout: "ignore", stderr: "ignore", detached: true } as Parameters<typeof Bun.spawn>[1]);
  p.unref();
  return p.pid;
}

/** Why each holder still holds: its game, its kind of lease, when it goes idle or expires. */
export function describeHolders(
  home: string,
  holders: LeaseRecord[],
  nowMs: number = Date.now(),
  slotRunning?: (slot: RigSlotName) => boolean,
): string {
  return holders.map((h) => {
    const running = slotRunning?.(h.slot);
    const idleAtMs = slotLastActivityMs(slotPaths(h.slot, home), h) + IDLE_LEASE_S * 1000;
    const game = running === undefined ? "" : running ? "its rig ARK runs" : `no rig ARK; idle takeover in ${formatDuration(Math.max(0, idleAtMs - nowMs) / 1000)}`;
    const kind = h.session ? "session lease" : `held by pid ${h.pid}`;
    return `${h.slot} ${h.owner}: ${[kind, game, `expires in ${formatDuration((Date.parse(h.expires) - nowMs) / 1000)}`].filter(Boolean).join(", ")}`;
  }).join("; ");
}

/** End `owner`'s lease on `slot` (the `release` verb / `down` of a session). Refuses another owner's active lease. */
export function releaseSlot(slot: RigSlotName, owner: string, home: string = defaultRigHome(), alive: (pid: number) => boolean = isPidAlive): "released" | "free" {
  const paths = slotPaths(slot, home);
  return withClaimLock(paths.claimFile, () => {
    const rec = readLease(slot, home);
    if (!rec) return "free";
    if (rec.owner !== owner && leaseStatus(rec, Date.now(), alive) === "active") {
      throw new LeaseHeldError(`${formatHeldMessage(rec)}: add --owner ${rec.owner} if that is you`, [rec]);
    }
    rmSync(paths.leaseFile, { force: true });
    return "released";
  });
}

// ---------- Lease token for subprocesses (`rig.install` -> `openark dev`) ----------

export const LEASE_ENV_VAR = "OPENARK_RIG_LEASE";

export function leaseEnvToken(lease: RigLease): string {
  return `${lease.slot}:${lease.record.pid}:${lease.record.since}`;
}

export function parseLeaseEnvToken(token: string | undefined): { slot: RigSlotName; pid: number; since: string } | null {
  if (!token) return null;
  const i1 = token.indexOf(":");
  if (i1 < 0) return null;
  const slot = token.slice(0, i1) as RigSlotName;
  if (!RIG_SLOTS.includes(slot)) return null;
  const rest = token.slice(i1 + 1);
  const i2 = rest.indexOf(":");
  if (i2 < 0) return null;
  const pid = Number(rest.slice(0, i2));
  const since = rest.slice(i2 + 1);
  if (!Number.isInteger(pid) || pid <= 0 || !since) return null;
  return { slot, pid, since };
}

/**
 * Verify that staging into `slot` is authorized by an active, unexpired lease on disk
 * matching either `envToken` (from parent `rig.install(lease)`) or `callerPid`.
 */
export function verifyStageLease(
  slot: RigSlotName,
  envToken: string | undefined = process.env[LEASE_ENV_VAR],
  home: string = defaultRigHome(),
  nowMs: number = Date.now(),
  alive: (pid: number) => boolean = isPidAlive,
  callerPid: number = process.pid,
): LeaseRecord {
  const onDisk = readLease(slot, home);
  const st = leaseStatus(onDisk, nowMs, alive);
  if (st !== "active" || !onDisk) {
    throw new LeaseInvalidError(
      `cannot stage into ${slot}: no active lease (${st === "free" ? "unleased" : st}); acquire one via rig.acquire(owner, ttl) or \`bun tools/accept/rig.ts install\``,
    );
  }
  const parsed = parseLeaseEnvToken(envToken);
  const tokenMatches = parsed !== null && parsed.slot === slot && parsed.pid === onDisk.pid && parsed.since === onDisk.since;
  const pidMatches = onDisk.pid === callerPid;
  if (!tokenMatches && !pidMatches) {
    throw new LeaseHeldError(`cannot stage into ${formatHeldMessage(onDisk)}`, [onDisk]);
  }
  return onDisk;
}

/** Stamp a matched build pair onto an active lease verified by envToken or callerPid. */
export function stampVerifiedLeaseBuild(
  slot: RigSlotName,
  stamp: BuildStamp,
  envToken: string | undefined = process.env[LEASE_ENV_VAR],
  home: string = defaultRigHome(),
): LeaseRecord {
  const paths = slotPaths(slot, home);
  return withClaimLock(paths.claimFile, () => {
    const onDisk = verifyStageLease(slot, envToken, home);
    const next: LeaseRecord = { ...onDisk, build: stamp };
    writeJsonAtomic(paths.leaseFile, next);
    return next;
  });
}

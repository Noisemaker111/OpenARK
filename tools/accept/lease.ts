// Rig slot leases, matched loader+payload staging, shared stream-cache linking, and testmap leases.
//
// Invariants (Stage 73):
// - Every rig launch, stage and stop requires an active, unexpired RigLease (default 30 min, max 2 h).
//   No API returns the rig without a TTL; an unref'd expiry timer stops the slot's ARK if a holder hangs.
// - Lease state lives in <rigHome>/<slot>/lease.json ({slot, owner, pid, branch, since, expires, build?}).
//   A lease is held while `isPidAlive(pid)` AND `now < expires`; dead pids or expired leases are taken over (logged).
// - Second callers get `"held by <owner> (<branch>) since <t>, free at <t>"`, and either take slot 2 (when RAM allows)
//   or wait by event (fs.watch on lease dir + OS Wait-Process handle on holder pids + expiry timer; zero polling).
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

export const RIG_SLOTS = ["rig-1", "rig-2"] as const;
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
    desktop: slot === "rig-1" ? "openark-accept" : "openark-accept-2",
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
  if (!alive(rec.pid)) return "dead_pid";
  return "active";
}

/**
 * Room for slot 2 next to Jon's ARK and rig-1. RAM and VRAM: a running rig-1 ARK is already subtracted from the
 * free numbers, so slot 2 needs one ARK's worth; a leased rig-1 that has not started yet reserves room for both.
 * Dec 14: rig-2 checked RAM only, then started into 2.5 GB free VRAM and failed 4 of 5 scenarios instead of waiting.
 */
export function checkSlot2Room(freeRamGiB: number, freeVramMiB: number | null, slot1Running: boolean): { ok: boolean; reason?: string } {
  const ram = checkSlot2Ram(freeRamGiB, slot1Running);
  if (!ram.ok) return ram;
  const needVram = slot1Running ? RIG_MIN_VRAM_MIB : RIG_MIN_VRAM_MIB * 2;
  if (freeVramMiB !== null && freeVramMiB < needVram) {
    return { ok: false, reason: `only ${freeVramMiB} MiB VRAM free (need >= ${needVram} MiB for rig-2${slot1Running ? "" : " while rig-1 is leased"})` };
  }
  return { ok: true };
}

/**
 * RAM guard for slot 2: each ARK uses ~6-8 GiB.
 * - If slot 1's ARK is already running, its RAM is already subtracted from `freeRamGiB`, so slot 2 needs >= 8 GiB.
 * - If slot 1 is leased but its ARK has not started yet, reserve room for both ARKs (>= 16 GiB).
 */
export function checkSlot2Ram(
  freeRamGiB: number,
  slot1Running: boolean,
  minPerArkGiB: number = RIG_MIN_RAM_GIB,
): { ok: boolean; requiredGiB: number; reason?: string } {
  const requiredGiB = slot1Running ? minPerArkGiB : minPerArkGiB * 2;
  if (!Number.isFinite(freeRamGiB) || freeRamGiB < requiredGiB) {
    return {
      ok: false,
      requiredGiB,
      reason: `only ${Number.isFinite(freeRamGiB) ? freeRamGiB.toFixed(1) : "?"} GiB RAM free (need >= ${requiredGiB} GiB for rig-2${slot1Running ? "" : " while rig-1 is leased"})`,
    };
  }
  return { ok: true, requiredGiB };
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
  slot?: RigSlotName;
  pid?: number;
  branch?: string;
  now?: () => number;
  isPidAlive?: (pid: number) => boolean;
  freeRamGiB?: () => number;
  freeVramMiB?: () => number | null;
  slotRunning?: (slot: RigSlotName) => boolean;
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

  const isStillMine = (): { ok: boolean; why?: string } => {
    if (released) return { ok: false, why: `lease on ${current.slot} was already released` };
    const nowMs = opts.now();
    if (Date.parse(current.expires) <= nowMs) {
      return { ok: false, why: `lease on ${current.slot} expired at ${current.expires}` };
    }
    const onDisk = readLease(current.slot, dirname(paths.home));
    if (!onDisk) return { ok: false, why: `lease on ${current.slot} was removed from disk` };
    if (onDisk.pid !== current.pid || onDisk.since !== current.since) {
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
  const delayMs = Math.max(1, Date.parse(current.expires) - opts.now());
  timer = setTimeout(() => {
    if (released) return;
    opts.log(`lease expired on ${current.slot} (owner ${current.owner}, ttl reached at ${current.expires}); releasing`);
    try { opts.onExpire?.(lease); } catch {}
    lease.release();
  }, delayMs);
  if (typeof (timer as { unref?: () => void }).unref === "function") (timer as { unref: () => void }).unref();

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

function tryAcquireSlot(
  slot: RigSlotName,
  owner: string,
  ttlS: number,
  opts: Required<Pick<AcquireOpts, "home" | "pid" | "branch" | "now" | "isPidAlive" | "log">> & { onExpire?: (l: RigLease) => void; slotRunning?: (slot: RigSlotName) => boolean },
): TrySlotResult {
  const paths = slotPaths(slot, opts.home);
  return withClaimLock(paths.claimFile, () => {
    const existing = readLease(slot, opts.home);
    const nowMs = opts.now();
    const st = leaseStatus(existing, nowMs, opts.isPidAlive);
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
      ...(existing?.build ? { build: existing.build } : {}),
    };
    writeJsonAtomic(paths.leaseFile, rec);
    return { ok: true, lease: makeLeaseHandle(rec, paths, opts) };
  });
}

/**
 * Acquire a rig slot lease with a mandatory bounded TTL (default 30 min, max 2 h).
 * Picks `rig-1` first, then `rig-2` when free RAM allows. Throws LeaseHeldError if busy.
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
  const common = { home, pid, branch, now, isPidAlive: alive, log, onExpire: opts.onExpire, slotRunning: opts.slotRunning };

  if (opts.slot) {
    if (opts.slot === "rig-2" && opts.freeRamGiB) {
      const slot1State = leaseStatus(readLease("rig-1", home), now(), alive);
      if (slot1State === "active") {
        const ram = checkSlot2Room(opts.freeRamGiB(), opts.freeVramMiB?.() ?? null, opts.slotRunning?.("rig-1") ?? false);
        if (!ram.ok) throw new LeaseHeldError(`cannot use rig-2: ${ram.reason}`, [], ram.reason);
      }
    }
    const r = tryAcquireSlot(opts.slot, owner.trim(), validTtl, common);
    if (r.ok) return r.lease;
    throw new LeaseHeldError(formatHeldMessage(r.holder), [r.holder]);
  }

  // Try rig-1 first.
  const r1 = tryAcquireSlot("rig-1", owner.trim(), validTtl, common);
  if (r1.ok) return r1.lease;

  // rig-1 is actively held: check RAM and VRAM before touching rig-2.
  let slot2BlockedReason: string | undefined;
  if (opts.freeRamGiB) {
    const ram = checkSlot2Room(opts.freeRamGiB(), opts.freeVramMiB?.() ?? null, opts.slotRunning?.("rig-1") ?? false);
    if (!ram.ok) {
      slot2BlockedReason = ram.reason;
      throw new LeaseHeldError(
        `${formatHeldMessage(r1.holder)} (rig-2 unavailable: ${ram.reason})`,
        [r1.holder],
        slot2BlockedReason,
      );
    }
  }

  const r2 = tryAcquireSlot("rig-2", owner.trim(), validTtl, common);
  if (r2.ok) {
    log(`rig-1 busy (${r1.holder.owner}); acquired rig-2 for ${owner.trim()}`);
    return r2.lease;
  }

  throw new LeaseHeldError(
    `all rig slots busy: ${formatHeldMessage(r1.holder)}; ${formatHeldMessage(r2.holder)}`,
    [r1.holder, r2.holder],
  );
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
    // (CI runs Linux); one waiter per pid, raced, so ANY holder exiting wakes us.
    const pids = [...new Set([...holders.map((h) => h.pid), ...wakePids].filter((p) => Number.isInteger(p) && p > 0))];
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
  const deadlineMs = Date.now() + waitTimeoutS * 1000;
  let logged = false;

  for (;;) {
    if (opts.stillWanted && !opts.stillWanted()) throw new LeaseNoLongerWantedError(`${owner}: no longer needs a rig slot`);
    try {
      return acquireRigLease(owner, validTtl, opts);
    } catch (e) {
      if (!(e instanceof LeaseHeldError) || !opts.wait) throw e;
      if (Date.now() >= deadlineMs) {
        throw new LeaseHeldError(`timed out after ${waitTimeoutS}s waiting for a rig slot: ${e.message}`, e.holders, e.slot2BlockedReason);
      }
      if (!logged) {
        log(`waiting for rig slot: ${e.message}`);
        logged = true;
      }
      const watchSlots = opts.slot ? [opts.slot] : RIG_SLOTS;
      await waitForLeaseEvent(home, watchSlots, e.holders, deadlineMs, opts.wakePids);
    }
  }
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

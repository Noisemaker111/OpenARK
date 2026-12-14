// Local testmap lease state (`%LOCALAPPDATA%\OpenARK-accept\testmaps\<name>.json`) and argument planning.
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import {
  currentBranch,
  defaultRigHome,
  formatHeldMessage,
  isPidAlive,
  LeaseHeldError,
  validateTtl,
  type LeaseStateKind,
} from "./lease.ts";

/** Default testmap lease TTL: 2 hours (also the hard maximum). */
export const TESTMAP_DEFAULT_TTL_S = 2 * 60 * 60;
export const TESTMAP_MAX_TTL_S = 2 * 60 * 60;

export interface TestmapLeaseRecord {
  name: string;
  owner: string;
  pid: number | null;
  branch: string;
  since: string;
  expires: string;
  map?: string;
}

export interface TestmapUpPlan {
  name: string;
  owner: string;
  branch: string;
  ttlS: number;
  map?: string;
  holderPid: number | null;
  force: boolean;
  /** Args to forward to the remote `ark testmap ...` binary (with `--ttl` / `--holder-pid` stripped). */
  forwardedArgs: string[];
  takeoverNote?: string;
}

export function testmapLeaseDir(home: string = defaultRigHome()): string {
  return join(home, "testmaps");
}

export function testmapLeaseFile(name: string, home: string = defaultRigHome()): string {
  const safe = name.replace(/[^A-Za-z0-9._-]/g, "_");
  return join(testmapLeaseDir(home), `${safe}.json`);
}

function writeJsonAtomic(filePath: string, data: unknown): void {
  mkdirSync(dirname(filePath), { recursive: true });
  const tmp = `${filePath}.${process.pid}.${Date.now()}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(data, null, 2)}\n`);
  renameSync(tmp, filePath);
}

export function readTestmapLease(name: string, home: string = defaultRigHome()): TestmapLeaseRecord | null {
  const file = testmapLeaseFile(name, home);
  if (!existsSync(file)) return null;
  try {
    const raw = JSON.parse(readFileSync(file, "utf8")) as Partial<TestmapLeaseRecord>;
    if (!raw || typeof raw.owner !== "string" || typeof raw.expires !== "string") return null;
    return {
      name: raw.name ?? name,
      owner: raw.owner,
      pid: typeof raw.pid === "number" ? raw.pid : null,
      branch: typeof raw.branch === "string" ? raw.branch : "unknown",
      since: typeof raw.since === "string" ? raw.since : new Date(0).toISOString(),
      expires: raw.expires,
      ...(typeof raw.map === "string" ? { map: raw.map } : {}),
    };
  } catch {
    return null;
  }
}

export function testmapLeaseState(
  rec: TestmapLeaseRecord | null,
  nowMs: number = Date.now(),
  alive: (pid: number) => boolean = isPidAlive,
): LeaseStateKind {
  if (!rec) return "free";
  const expMs = Date.parse(rec.expires);
  if (!Number.isFinite(expMs) || expMs <= nowMs) return "expired";
  // Detached CLI testmap leases have pid: null (bound by TTL until `down` or expiry).
  if (rec.pid !== null && !alive(rec.pid)) return "dead_pid";
  return "active";
}

export function listTestmapLeases(home: string = defaultRigHome()): TestmapLeaseRecord[] {
  const dir = testmapLeaseDir(home);
  if (!existsSync(dir)) return [];
  const out: TestmapLeaseRecord[] = [];
  for (const f of readdirSync(dir)) {
    if (!f.endsWith(".json")) continue;
    const rec = readTestmapLease(f.slice(0, -5), home);
    if (rec) out.push(rec);
  }
  return out.sort((a, b) => a.name.localeCompare(b.name));
}

/**
 * Parse `openark vps testmap up <name> ...` args:
 * - REQUIRES `--owner <who>` (no anonymous testmaps)
 * - Validates `--ttl <sec>` (default 2 h = 7200 s, max 2 h = 7200 s; no forever-holds)
 * - Enforces existing lease ownership unless `--force` or dead/expired
 * - Strips `--ttl` / `--holder-pid` before forwarding to the remote `ark` binary.
 */
export function planTestmapUp(
  args: string[],
  opts: { home?: string; branch?: string; nowMs?: number; isPidAlive?: (pid: number) => boolean } = {},
): TestmapUpPlan {
  const name = args[1];
  if (!name || name.startsWith("-")) throw new Error("testmap up requires a testmap name");
  const home = opts.home ?? defaultRigHome();
  const branch = opts.branch ?? currentBranch();
  const nowMs = opts.nowMs ?? Date.now();
  const alive = opts.isPidAlive ?? isPidAlive;

  let owner: string | undefined;
  let ttlRaw: string | undefined;
  let map: string | undefined;
  let holderPidRaw: string | undefined;
  let force = false;
  const forwarded: string[] = [args[0]!, name];

  for (let i = 2; i < args.length; i++) {
    const a = args[i]!;
    if (a === "--ttl") { ttlRaw = args[++i]; continue; }
    if (a.startsWith("--ttl=")) { ttlRaw = a.slice("--ttl=".length); continue; }
    if (a === "--holder-pid") { holderPidRaw = args[++i]; continue; }
    if (a.startsWith("--holder-pid=")) { holderPidRaw = a.slice("--holder-pid=".length); continue; }
    if (a === "--owner") { owner = args[++i]; forwarded.push("--owner", owner ?? ""); continue; }
    if (a.startsWith("--owner=")) { owner = a.slice("--owner=".length); forwarded.push(a); continue; }
    if (a === "--map") { map = args[++i]; forwarded.push("--map", map ?? ""); continue; }
    if (a.startsWith("--map=")) { map = a.slice("--map=".length); forwarded.push(a); continue; }
    if (a === "--force") force = true;
    forwarded.push(a);
  }

  const resolvedOwner = owner?.trim() ?? "";
  if (!resolvedOwner || resolvedOwner.startsWith("-")) {
    throw new Error(
      `testmap up requires --owner <who> (example: openark vps testmap up ${name} --owner <your-task> --ttl ${TESTMAP_DEFAULT_TTL_S})`,
    );
  }
  const ttlS = validateTtl(ttlRaw === undefined ? TESTMAP_DEFAULT_TTL_S : Number(ttlRaw));
  const holderPid = holderPidRaw !== undefined ? Number(holderPidRaw) : null;
  if (holderPid !== null && (!Number.isInteger(holderPid) || holderPid <= 0)) {
    throw new Error(`--holder-pid needs a positive integer (got ${holderPidRaw})`);
  }

  let takeoverNote: string | undefined;
  const existing = readTestmapLease(name, home);
  const st = testmapLeaseState(existing, nowMs, alive);
  if (existing && st === "active" && !force && existing.owner !== resolvedOwner) {
    throw new LeaseHeldError(formatHeldMessage(existing), []);
  }
  if (existing && (st === "dead_pid" || st === "expired")) {
    takeoverNote = `takeover testmap ${name}: previous holder ${existing.owner} (${existing.branch}) ${st === "dead_pid" ? `pid ${existing.pid} is dead` : `expired at ${existing.expires}`}`;
  }

  return { name, owner: resolvedOwner, branch, ttlS, map, holderPid, force, forwardedArgs: forwarded, takeoverNote };
}

/** Return every testmap lease that is expired or whose recorded holder pid is dead. */
export function findReapableTestmaps(
  leases: TestmapLeaseRecord[],
  nowMs: number = Date.now(),
  alive: (pid: number) => boolean = isPidAlive,
): { name: string; reason: "expired" | "dead_pid"; lease: TestmapLeaseRecord }[] {
  const out: { name: string; reason: "expired" | "dead_pid"; lease: TestmapLeaseRecord }[] = [];
  for (const lease of leases) {
    const st = testmapLeaseState(lease, nowMs, alive);
    if (st === "expired" || st === "dead_pid") out.push({ name: lease.name, reason: st, lease });
  }
  return out;
}

export function recordTestmapLease(
  plan: Pick<TestmapUpPlan, "name" | "owner" | "branch" | "ttlS" | "map" | "holderPid">,
  home: string = defaultRigHome(),
  nowMs: number = Date.now(),
): TestmapLeaseRecord {
  const validTtl = validateTtl(plan.ttlS);
  const rec: TestmapLeaseRecord = {
    name: plan.name,
    owner: plan.owner,
    pid: plan.holderPid,
    branch: plan.branch,
    since: new Date(nowMs).toISOString(),
    expires: new Date(nowMs + validTtl * 1000).toISOString(),
    ...(plan.map ? { map: plan.map } : {}),
  };
  writeJsonAtomic(testmapLeaseFile(plan.name, home), rec);
  return rec;
}

export function releaseTestmapLease(name: string, home: string = defaultRigHome()): void {
  rmSync(testmapLeaseFile(name, home), { force: true });
}

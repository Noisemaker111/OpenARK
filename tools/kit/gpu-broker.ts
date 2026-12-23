// Client for compute's local GPU broker (http://127.0.0.1:3778, `pc:gpu`).
// Uses event-driven FIFO waiting (`POST /acquire` with `wait: true`, zero polling timers),
// keys leases to a live PID so crashes auto-release, and releases via `POST /release` in `finally`.
// Fails open ONLY when the broker daemon itself is unreachable (or /status is non-OK).
import { randomUUID } from "node:crypto";

export const DEFAULT_GPU_BROKER_PORT = 3778;
export const GPU_BROKER_RESOURCE = "pc:gpu";
export const GPU_BROKER_JOB_ENV = "OPENARK_GPU_BROKER_JOB_ID";
const CONNECT_MS = 1_500;
const RELEASE_MS = 5_000;

export function gpuBrokerUrl(): string {
  const raw = process.env.COMPUTE_GPU_BROKER_URL?.trim();
  if (raw) return raw.replace(/\/+$/, "");
  const port = Number(process.env.COMPUTE_GPU_BROKER_PORT) || DEFAULT_GPU_BROKER_PORT;
  return `http://127.0.0.1:${port}`;
}

export class GpuBrokerError extends Error {
  readonly status: number;
  readonly reason: string;
  readonly waitedMs?: number;

  constructor(status: number, reason: string, message: string, waitedMs?: number) {
    super(message);
    this.name = "GpuBrokerError";
    this.status = status;
    this.reason = reason;
    this.waitedMs = waitedMs;
  }
}

export type GpuBrokerFetch = (input: string | URL | Request, init?: RequestInit) => Promise<Response>;

export interface GpuBrokerAcquireOptions {
  jobId?: string;
  label: string;
  pid?: number;
  summary?: string;
  graceMs?: number;
  /** Event-driven FIFO waiting on the broker (default true). */
  wait?: boolean;
  /** Optional bounded wait duration sent to the broker (returns 408 on expiry). */
  timeoutMs?: number;
  url?: string;
  connectTimeoutMs?: number;
  releaseTimeoutMs?: number;
  /** Pass null to ignore process.env[OPENARK_GPU_BROKER_JOB_ID]. */
  inheritedJobId?: string | null;
  fetchImpl?: GpuBrokerFetch;
  log?: (msg: string) => void;
}

export interface GpuBrokerAcquireResult {
  state: "granted" | "inherited" | "absent";
  jobId: string;
  url: string;
  inherited: boolean;
  ms: number | null;
  yielded: string[];
  error?: string;
  env: Record<string, string>;
}

export interface GpuBrokerLeaseHandle extends GpuBrokerAcquireResult {
  /** Move the broker's watched PID (e.g. from a short-lived CLI to the spawned game PID). */
  repoint: (newPid: number) => Promise<boolean>;
  /** Opt out of automatic `/release` in `finally` after handing the lease to a live child PID. */
  keep: () => void;
}

export interface GpuBrokerReleaseResult {
  revoked: string | null;
  cut: boolean;
  resumed: string[];
}

interface BrokerStatusResponse {
  ok?: boolean;
  holder?: { tier?: number; id?: string; label?: string; pid?: number } | null;
  queueDepth?: number;
  ownerGame?: Array<{ name?: string; pid?: number }> | null;
}

interface BrokerErrorBody {
  ok?: boolean;
  reason?: string;
  error?: string;
  waitedMs?: number;
  game?: { name?: string };
  holder?: { label?: string };
  queueDepth?: number;
  tenants?: Array<{ id?: string; error?: string }>;
}

function makeJobId(label: string, pid: number): string {
  const slug = label.toLowerCase().replace(/[^a-z0-9-]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 32) || "job";
  return `openark-${slug}-${pid}-${randomUUID().slice(0, 8)}`;
}

function formatBrokerError(status: number, body: BrokerErrorBody): GpuBrokerError {
  const reason = body.reason ?? (status === 408 ? "wait-timeout" : status === 499 ? "client-disconnected" : "error");
  if (reason === "wait-timeout" || status === 408) {
    const waited = typeof body.waitedMs === "number" ? body.waitedMs : undefined;
    return new GpuBrokerError(
      status,
      reason,
      waited !== undefined ? `timed out waiting for local GPU after ${waited} ms` : (body.error ?? "timed out waiting for local GPU"),
      waited,
    );
  }
  if (reason === "client-disconnected" || status === 499) {
    return new GpuBrokerError(status, reason, body.error ?? "local GPU wait cancelled (client disconnected)");
  }
  if (reason === "holder-exited" || status === 410) {
    return new GpuBrokerError(status, reason, body.error ?? "local GPU waiter exited before lease was granted");
  }
  if (reason === "yield-failed") {
    const tenants = (body.tenants ?? []).map((t) => `${t.id ?? "tenant"}: ${t.error ?? "refused"}`).join(", ");
    return new GpuBrokerError(status, reason, `resident GPU tenant would not unload${tenants ? ` (${tenants})` : ""}`);
  }
  if (reason === "broker-stopping") {
    return new GpuBrokerError(status, reason, body.error ?? "gpu-broker stopped while waiting");
  }
  if (reason === "owner-game") {
    return new GpuBrokerError(status, reason, `owner game is active (${body.game?.name ?? body.error ?? "game"})`);
  }
  if (reason === "held") {
    return new GpuBrokerError(status, reason, `${body.holder?.label ?? "another job"} holds the local GPU`);
  }
  if (reason === "queued") {
    return new GpuBrokerError(status, reason, `local GPU has ${body.queueDepth ?? 1} queued waiter(s)`);
  }
  return new GpuBrokerError(status, reason, body.error ?? `gpu-broker answered ${status}`);
}

/**
 * Acquire a `pc:gpu` lease from compute's local gpu-broker.
 * - Inherits `OPENARK_GPU_BROKER_JOB_ID` when already held by a parent process (prevents self-deadlock).
 * - Fails open (`state: "absent"`) ONLY when the broker daemon is unreachable or `/status` is non-OK.
 * - Throws `GpuBrokerError` on broker refusals/cancellations (`408`, `409`, `410`, `499`, `503`, etc.).
 */
export async function acquireGpuBrokerLease(opts: GpuBrokerAcquireOptions): Promise<GpuBrokerAcquireResult> {
  const pid = opts.pid ?? process.pid;
  const url = (opts.url ?? gpuBrokerUrl()).replace(/\/+$/, "");
  const inherited = opts.inheritedJobId === undefined
    ? (process.env[GPU_BROKER_JOB_ENV]?.trim() || null)
    : opts.inheritedJobId;
  if (inherited) {
    return {
      state: "inherited",
      jobId: inherited,
      url,
      inherited: true,
      ms: null,
      yielded: [],
      env: { [GPU_BROKER_JOB_ENV]: inherited },
    };
  }

  const jobId = opts.jobId ?? makeJobId(opts.label, pid);
  const fetchImpl = opts.fetchImpl ?? fetch;
  const connectTimeoutMs = opts.connectTimeoutMs ?? CONNECT_MS;

  let statusBody: BrokerStatusResponse | null = null;
  try {
    const statusRes = await fetchImpl(`${url}/status`, { signal: AbortSignal.timeout(connectTimeoutMs) });
    if (!statusRes.ok) {
      return {
        state: "absent",
        jobId,
        url,
        inherited: false,
        ms: null,
        yielded: [],
        error: `gpu-broker /status answered ${statusRes.status}`,
        env: {},
      };
    }
    statusBody = (await statusRes.json().catch(() => null)) as BrokerStatusResponse | null;
  } catch (e) {
    return {
      state: "absent",
      jobId,
      url,
      inherited: false,
      ms: null,
      yielded: [],
      error: e instanceof Error ? e.message : String(e),
      env: {},
    };
  }

  const wait = opts.wait !== false;
  if (wait && statusBody) {
    const busyHolder = statusBody.holder?.label ?? statusBody.ownerGame?.[0]?.name ?? null;
    const depth = statusBody.queueDepth ?? 0;
    if (busyHolder || depth > 0) {
      const behind = busyHolder ? ` behind ${busyHolder}` : "";
      const queued = depth > 0 ? ` (${depth} ahead)` : "";
      opts.log?.(`[gpu-broker] waiting in FIFO queue${behind}${queued}`);
    }
  }

  const payload: Record<string, unknown> = {
    jobId,
    label: opts.label,
    pid,
    resource: GPU_BROKER_RESOURCE,
    wait,
  };
  if (opts.summary !== undefined) payload.summary = opts.summary;
  if (opts.graceMs !== undefined) payload.graceMs = opts.graceMs;
  if (opts.timeoutMs !== undefined) payload.timeoutMs = opts.timeoutMs;

  // No client timeout once the broker answered /status: event-driven waiters park until woken or broker timeoutMs.
  let res: Response;
  try {
    res = await fetchImpl(`${url}/acquire`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(payload),
    });
  } catch (e) {
    return {
      state: "absent",
      jobId,
      url,
      inherited: false,
      ms: null,
      yielded: [],
      error: e instanceof Error ? e.message : String(e),
      env: {},
    };
  }

  const body = (await res.json().catch(() => ({}))) as BrokerErrorBody & { ms?: number; yielded?: string[] };
  if (res.status === 200 && body.ok) {
    return {
      state: "granted",
      jobId,
      url,
      inherited: false,
      ms: typeof body.ms === "number" ? body.ms : null,
      yielded: Array.isArray(body.yielded) ? body.yielded : [],
      env: { [GPU_BROKER_JOB_ENV]: jobId },
    };
  }

  throw formatBrokerError(res.status, body);
}

/** Repoint an active broker lease to a new watched PID (same jobId). Returns false if unreachable or refused. */
export async function repointGpuBrokerLease(
  jobId: string,
  pid: number,
  opts: { url?: string; timeoutMs?: number; fetchImpl?: GpuBrokerFetch } = {},
): Promise<boolean> {
  const url = (opts.url ?? gpuBrokerUrl()).replace(/\/+$/, "");
  const fetchImpl = opts.fetchImpl ?? fetch;
  try {
    const res = await fetchImpl(`${url}/acquire`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ jobId, pid, resource: GPU_BROKER_RESOURCE }),
      signal: AbortSignal.timeout(opts.timeoutMs ?? CONNECT_MS),
    });
    if (!res.ok) return false;
    const body = (await res.json().catch(() => ({}))) as { ok?: boolean };
    return body.ok === true;
  } catch {
    return false;
  }
}

/** Release a broker lease (best-effort; never throws so caller errors are never masked). */
export async function releaseGpuBrokerLease(
  jobId: string,
  opts: { url?: string; timeoutMs?: number; fetchImpl?: GpuBrokerFetch } = {},
): Promise<GpuBrokerReleaseResult | null> {
  const url = (opts.url ?? gpuBrokerUrl()).replace(/\/+$/, "");
  const fetchImpl = opts.fetchImpl ?? fetch;
  try {
    const res = await fetchImpl(`${url}/release`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ jobId }),
      signal: AbortSignal.timeout(opts.timeoutMs ?? RELEASE_MS),
    });
    const body = (await res.json().catch(() => ({}))) as { revoked?: string | null; cut?: boolean; resumed?: string[] };
    if (!res.ok) return null;
    return {
      revoked: body.revoked ?? null,
      cut: body.cut === true,
      resumed: Array.isArray(body.resumed) ? body.resumed : [],
    };
  } catch {
    return null;
  }
}

/** Run `fn` under a `gpu-broker` lease (`wait: true` by default), releasing cleanly in `finally` unless `keep()` is called. */
export async function withGpuBrokerLease<T>(
  opts: GpuBrokerAcquireOptions,
  fn: (lease: GpuBrokerLeaseHandle) => Promise<T> | T,
): Promise<T> {
  const acquired = await acquireGpuBrokerLease(opts);
  let kept = false;
  const handle: GpuBrokerLeaseHandle = {
    ...acquired,
    repoint: async (newPid: number) => {
      if (acquired.state !== "granted") return false;
      return repointGpuBrokerLease(acquired.jobId, newPid, {
        url: acquired.url,
        timeoutMs: opts.connectTimeoutMs,
        fetchImpl: opts.fetchImpl,
      });
    },
    keep: () => {
      kept = true;
    },
  };
  try {
    return await fn(handle);
  } finally {
    if (acquired.state === "granted" && !kept) {
      const rel = await releaseGpuBrokerLease(acquired.jobId, {
        url: acquired.url,
        timeoutMs: opts.releaseTimeoutMs,
        fetchImpl: opts.fetchImpl,
      });
      if (rel?.revoked) {
        opts.log?.(`[gpu-broker] lease revoked while running: ${rel.revoked}`);
      }
    }
  }
}

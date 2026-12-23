import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { GPU_BROKER_JOB_ENV, GpuBrokerError } from "../kit/gpu-broker.ts";
import { acquireRigLease, readLease } from "./lease.ts";
import { acquireOrWait } from "./rig.ts";

function startMockBroker(opts: {
  initialHolder?: string | null;
  acquireStatus?: number;
  acquireBody?: Record<string, unknown>;
} = {}) {
  let holder: string | null = opts.initialHolder ?? null;
  const queue: Array<() => void> = [];
  const calls: Array<{ method: string; path: string; body: Record<string, unknown> | null }> = [];
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      const u = new URL(req.url);
      if (req.method === "GET" && u.pathname === "/status") {
        calls.push({ method: "GET", path: "/status", body: null });
        return Response.json({ ok: true, holder: holder ? { tier: 1, id: holder, label: holder } : null, queueDepth: queue.length });
      }
      const body = (await req.json().catch(() => ({}))) as Record<string, unknown>;
      calls.push({ method: req.method, path: u.pathname, body });
      if (req.method === "POST" && u.pathname === "/acquire") {
        if (opts.acquireStatus && opts.acquireStatus !== 200) {
          return Response.json(opts.acquireBody ?? { ok: false, reason: "wait-timeout", waitedMs: 10 }, { status: opts.acquireStatus });
        }
        const id = String(body.jobId);
        if (holder !== null && holder !== id) {
          if (body.wait !== true) return Response.json({ ok: false, reason: "held", holder: { label: holder } }, { status: 409 });
          await new Promise<void>((resolve) => queue.push(resolve));
        }
        holder = id;
        return Response.json({ ok: true, lease: { id, pid: body.pid, granted: true }, yielded: [], ms: 1 });
      }
      if (req.method === "POST" && u.pathname === "/release") {
        if (holder === body.jobId) {
          holder = null;
          queue.shift()?.();
        }
        return Response.json({ ok: true, revoked: null, cut: false, resumed: [] });
      }
      return Response.json({ ok: false }, { status: 404 });
    },
  });
  return {
    url: `http://127.0.0.1:${server.port}`,
    calls,
    releaseExternal(id: string) {
      if (holder === id) {
        holder = null;
        queue.shift()?.();
      }
    },
    close: () => server.stop(true),
  };
}

describe("rig.acquireOrWait with gpu-broker", () => {
  test("queues with wait:true, records gpuBrokerJobId, re-enters without deadlocking, and releases cleanly", async () => {
    const home = mkdtempSync(join(tmpdir(), "rig-gpu-broker-"));
    const broker = startMockBroker({ initialHolder: "other-job" });
    try {
      const pending = acquireOrWait("worker-a", 120, {
        home,
        branch: "t3/test",
        log: () => {},
        gpuBrokerUrl: broker.url,
        gpuBrokerInheritedJobId: null,
        wait: true,
        waitTimeoutS: 5,
        slotRunning: () => false,
        slotPid: () => null,
        freeRamGiB: () => 32,
        freeVramMiB: () => 6000,
      });
      await Bun.sleep(20);
      expect(readLease("rig-1", home)).toBeNull();
      broker.releaseExternal("other-job");
      const lease = await pending;
      const jobId = lease.record.gpuBrokerJobId;
      expect(typeof jobId).toBe("string");
      expect(jobId).toBeTruthy();

      // Re-entering the same owner's active session lease must not acquire a second broker ticket.
      const acqCountBefore = broker.calls.filter((c) => c.path === "/acquire").length;
      const again = await acquireOrWait("worker-a", 120, {
        home,
        branch: "t3/test",
        log: () => {},
        gpuBrokerUrl: broker.url,
        gpuBrokerInheritedJobId: null,
        slotRunning: () => false,
        slotPid: () => null,
      });
      expect(again.record.gpuBrokerJobId).toBe(jobId);
      expect(broker.calls.filter((c) => c.path === "/acquire").length).toBe(acqCountBefore);

      lease.release();
      await Bun.sleep(30);
      expect(broker.calls.some((c) => c.path === "/release" && c.body?.jobId === jobId)).toBe(true);
    } finally {
      broker.close();
      rmSync(home, { recursive: true, force: true });
    }
  });

  test("releases broker lease if rig slot acquisition fails", async () => {
    const home = mkdtempSync(join(tmpdir(), "rig-gpu-broker-fail-"));
    const broker = startMockBroker();
    try {
      const existing = acquireRigLease("other-owner", 600, { home, slot: "rig-1", only: true, pid: process.pid, log: () => {}, branch: "t3/x" });
      await expect(
        acquireOrWait("worker-b", 120, {
          home,
          slot: "rig-1",
          only: true,
          wait: false,
          log: () => {},
          gpuBrokerUrl: broker.url,
          gpuBrokerInheritedJobId: null,
          slotRunning: () => false,
          slotPid: () => null,
          freeRamGiB: () => 32,
          freeVramMiB: () => 6000,
        }),
      ).rejects.toThrow(/held by other-owner/);
      const acq = broker.calls.find((c) => c.path === "/acquire");
      const rel = broker.calls.find((c) => c.path === "/release");
      expect(acq?.body?.jobId).toBeTruthy();
      expect(rel?.body?.jobId).toBe(acq?.body?.jobId);
      existing.release();
    } finally {
      broker.close();
      rmSync(home, { recursive: true, force: true });
    }
  });

  test("skips broker when gpuBroker:false or inherited via env, and propagates 408 timeout", async () => {
    const home = mkdtempSync(join(tmpdir(), "rig-gpu-broker-skip-"));
    const broker = startMockBroker({ acquireStatus: 408, acquireBody: { ok: false, reason: "wait-timeout", waitedMs: 250 } });
    try {
      const l1 = await acquireOrWait("closer", 60, {
        home,
        log: () => {},
        gpuBroker: false,
        gpuBrokerUrl: broker.url,
        slotRunning: () => false,
        slotPid: () => null,
        freeRamGiB: () => 32,
        freeVramMiB: () => 6000,
      });
      l1.release();
      expect(broker.calls).toEqual([]);

      const prev = process.env[GPU_BROKER_JOB_ENV];
      process.env[GPU_BROKER_JOB_ENV] = "parent-ticket";
      try {
        const l2 = await acquireOrWait("child", 60, {
          home,
          log: () => {},
          gpuBrokerUrl: broker.url,
          slotRunning: () => false,
          slotPid: () => null,
          freeRamGiB: () => 32,
          freeVramMiB: () => 6000,
        });
        expect(l2.record.gpuBrokerJobId).toBeUndefined();
        l2.release();
      } finally {
        if (prev === undefined) delete process.env[GPU_BROKER_JOB_ENV];
        else process.env[GPU_BROKER_JOB_ENV] = prev;
      }
      expect(broker.calls).toEqual([]);

      await expect(
        acquireOrWait("waiter", 60, { home, log: () => {}, gpuBrokerUrl: broker.url, gpuBrokerInheritedJobId: null }),
      ).rejects.toThrow(GpuBrokerError);
    } finally {
      broker.close();
      rmSync(home, { recursive: true, force: true });
    }
  });

  test("re-acquires a fresh broker ticket when re-entering a session whose recorded holder PID exited", async () => {
    const home = mkdtempSync(join(tmpdir(), "rig-gpu-broker-dead-"));
    const broker = startMockBroker();
    const DEAD = 999_888;
    const alive = (p: number) => p !== DEAD;
    try {
      const s = acquireRigLease("dead-session", 600, { home, pid: DEAD, session: true, isPidAlive: alive, log: () => {}, branch: "t3/x" });
      s.setGpuBrokerJobId("stale-job-id");
      const again = await acquireOrWait("dead-session", 600, {
        home,
        pid: process.pid,
        isPidAlive: alive,
        log: () => {},
        gpuBrokerUrl: broker.url,
        gpuBrokerInheritedJobId: null,
        slotRunning: () => false,
        slotPid: () => null,
        freeRamGiB: () => 32,
        freeVramMiB: () => 6000,
      });
      expect(again.record.gpuBrokerJobId).toBeTruthy();
      expect(again.record.gpuBrokerJobId).not.toBe("stale-job-id");
      expect(broker.calls.filter((c) => c.path === "/acquire").length).toBe(1);
      again.release();
      await Bun.sleep(20);
      expect(broker.calls.some((c) => c.path === "/release" && c.body?.jobId === again.record.gpuBrokerJobId)).toBe(true);
    } finally {
      broker.close();
      rmSync(home, { recursive: true, force: true });
    }
  });
});

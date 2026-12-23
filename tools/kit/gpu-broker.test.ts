import { describe, expect, test } from "bun:test";
import {
  acquireGpuBrokerLease,
  GPU_BROKER_JOB_ENV,
  GpuBrokerError,
  gpuBrokerUrl,
  releaseGpuBrokerLease,
  repointGpuBrokerLease,
  withGpuBrokerLease,
} from "./gpu-broker.ts";

interface RecordedCall {
  method: string;
  path: string;
  body: Record<string, unknown> | null;
  at: number;
}

interface MockBroker {
  url: string;
  calls: RecordedCall[];
  close: () => void;
}

function startMockBroker(handlers: {
  status?: (req: Request) => Response | Promise<Response>;
  acquire?: (body: Record<string, unknown>, req: Request, calls: RecordedCall[]) => Response | Promise<Response>;
  release?: (body: Record<string, unknown>, req: Request, calls: RecordedCall[]) => Response | Promise<Response>;
}): MockBroker {
  const calls: RecordedCall[] = [];
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      const u = new URL(req.url);
      if (req.method === "GET" && u.pathname === "/status") {
        calls.push({ method: "GET", path: "/status", body: null, at: performance.now() });
        if (handlers.status) return handlers.status(req);
        return Response.json({ ok: true, holder: null, queueDepth: 0, waiters: [], tenants: [], ownerGame: null });
      }
      const body = (await req.json().catch(() => ({}))) as Record<string, unknown>;
      calls.push({ method: req.method, path: u.pathname, body, at: performance.now() });
      if (req.method === "POST" && u.pathname === "/acquire") {
        if (handlers.acquire) return handlers.acquire(body, req, calls);
        return Response.json({ ok: true, lease: { id: body.jobId, pid: body.pid, granted: true }, yielded: [], ms: 1 });
      }
      if (req.method === "POST" && u.pathname === "/release") {
        if (handlers.release) return handlers.release(body, req, calls);
        return Response.json({ ok: true, revoked: null, cut: false, resumed: [] });
      }
      return Response.json({ ok: false, error: "not found" }, { status: 404 });
    },
  });
  return {
    url: `http://127.0.0.1:${server.port}`,
    calls,
    close: () => server.stop(true),
  };
}

function closedPortUrl(): string {
  const s = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response("ok") });
  const port = s.port;
  s.stop(true);
  return `http://127.0.0.1:${port}`;
}

describe("gpuBrokerUrl", () => {
  test("prefers COMPUTE_GPU_BROKER_URL, then COMPUTE_GPU_BROKER_PORT, then 3778", () => {
    const prevUrl = process.env.COMPUTE_GPU_BROKER_URL;
    const prevPort = process.env.COMPUTE_GPU_BROKER_PORT;
    try {
      delete process.env.COMPUTE_GPU_BROKER_URL;
      delete process.env.COMPUTE_GPU_BROKER_PORT;
      expect(gpuBrokerUrl()).toBe("http://127.0.0.1:3778");

      process.env.COMPUTE_GPU_BROKER_PORT = "4888";
      expect(gpuBrokerUrl()).toBe("http://127.0.0.1:4888");

      process.env.COMPUTE_GPU_BROKER_URL = "http://127.0.0.1:5999";
      expect(gpuBrokerUrl()).toBe("http://127.0.0.1:5999");
    } finally {
      if (prevUrl === undefined) delete process.env.COMPUTE_GPU_BROKER_URL;
      else process.env.COMPUTE_GPU_BROKER_URL = prevUrl;
      if (prevPort === undefined) delete process.env.COMPUTE_GPU_BROKER_PORT;
      else process.env.COMPUTE_GPU_BROKER_PORT = prevPort;
    }
  });
});

describe("withGpuBrokerLease", () => {
  test("sends wait:true keyed to caller PID and auto-releases on normal exit", async () => {
    const broker = startMockBroker({});
    try {
      let seenJobId = "";
      const result = await withGpuBrokerLease(
        {
          url: broker.url,
          label: "openark-pc-smoke",
          summary: "smoke run",
          inheritedJobId: null,
        },
        async (lease) => {
          expect(lease.state).toBe("granted");
          expect(lease.inherited).toBe(false);
          expect(lease.env).toEqual({ [GPU_BROKER_JOB_ENV]: lease.jobId });
          seenJobId = lease.jobId;
          // Release must not have happened while the callback is still running.
          expect(broker.calls.some((c) => c.path === "/release")).toBe(false);
          return 42;
        },
      );
      expect(result).toBe(42);
      const acq = broker.calls.find((c) => c.path === "/acquire");
      const rel = broker.calls.find((c) => c.path === "/release");
      expect(acq?.body).toMatchObject({
        jobId: seenJobId,
        label: "openark-pc-smoke",
        pid: process.pid,
        summary: "smoke run",
        resource: "pc:gpu",
        wait: true,
      });
      expect(rel?.body).toEqual({ jobId: seenJobId });
    } finally {
      broker.close();
    }
  });

  test("auto-releases on thrown error and preserves original error even if /release fails", async () => {
    const broker = startMockBroker({
      release: () => Response.json({ ok: false, error: "boom" }, { status: 500 }),
    });
    try {
      const boom = new Error("callback exploded");
      let seenJobId = "";
      await expect(
        withGpuBrokerLease(
          { url: broker.url, label: "throw-case", inheritedJobId: null },
          async (lease) => {
            seenJobId = lease.jobId;
            throw boom;
          },
        ),
      ).rejects.toBe(boom);
      const rel = broker.calls.find((c) => c.path === "/release");
      expect(rel?.body).toEqual({ jobId: seenJobId });
    } finally {
      broker.close();
    }
  });

  test("waits in event-driven FIFO order (wait:true) until broker grants the card", async () => {
    let holder: string | null = null;
    const queue: Array<() => void> = [];
    const order: string[] = [];
    let active = 0;
    let maxActive = 0;
    const logs: string[] = [];

    const broker = startMockBroker({
      status: () =>
        Response.json({
          ok: true,
          holder: holder ? { tier: 1, id: holder, label: holder, pid: 100 } : null,
          queueDepth: queue.length,
          waiters: [],
          tenants: [],
          ownerGame: null,
        }),
      acquire: async (body) => {
        expect(body.wait).toBe(true);
        const jobId = String(body.jobId);
        if (holder !== null) {
          await new Promise<void>((resolve) => queue.push(resolve));
        }
        holder = jobId;
        return Response.json({ ok: true, lease: { id: jobId, pid: body.pid, granted: true }, yielded: ["ollama"], ms: 12 });
      },
      release: (body) => {
        if (holder === body.jobId) {
          holder = null;
          const next = queue.shift();
          if (next) next();
        }
        return Response.json({ ok: true, revoked: null, cut: false, resumed: [] });
      },
    });
    try {
      const p1 = withGpuBrokerLease(
        { url: broker.url, jobId: "job-1", label: "job-1", inheritedJobId: null, log: (m) => logs.push(m) },
        async () => {
          active++;
          maxActive = Math.max(maxActive, active);
          order.push("start:1");
          await Bun.sleep(40);
          order.push("end:1");
          active--;
        },
      );
      await Bun.sleep(10);
      const p2 = withGpuBrokerLease(
        { url: broker.url, jobId: "job-2", label: "job-2", inheritedJobId: null, log: (m) => logs.push(m) },
        async () => {
          active++;
          maxActive = Math.max(maxActive, active);
          order.push("start:2");
          await Bun.sleep(20);
          order.push("end:2");
          active--;
        },
      );
      await Promise.all([p1, p2]);
      expect(maxActive).toBe(1);
      expect(order).toEqual(["start:1", "end:1", "start:2", "end:2"]);
      expect(logs.some((l) => /waiting/i.test(l) && /first|job-1/.test(l))).toBe(true);
      expect(broker.calls.filter((c) => c.path === "/release").map((c) => c.body?.jobId)).toEqual(["job-1", "job-2"]);
    } finally {
      broker.close();
    }
  });

  test("surfaces 408, 499, and 503 clearly without running fn or calling /release", async () => {
    const cases: Array<{ status: number; body: Record<string, unknown>; reason: string; re: RegExp }> = [
      {
        status: 408,
        body: { ok: false, reason: "wait-timeout", waitedMs: 500, error: "timed out waiting for GPU after 500 ms" },
        reason: "wait-timeout",
        re: /timed out waiting for local GPU.*500 ms/i,
      },
      {
        status: 499,
        body: { ok: false, reason: "client-disconnected", error: "client disconnected while waiting" },
        reason: "client-disconnected",
        re: /disconnected|cancelled/i,
      },
      {
        status: 503,
        body: { ok: false, reason: "yield-failed", tenants: [{ id: "ollama", error: "still draining" }] },
        reason: "yield-failed",
        re: /ollama.*still draining/i,
      },
      {
        status: 503,
        body: { ok: false, reason: "broker-stopping", error: "gpu-broker stopped" },
        reason: "broker-stopping",
        re: /stopped/i,
      },
      {
        status: 410,
        body: { ok: false, reason: "holder-exited", error: "pid 123 exited while waiting" },
        reason: "holder-exited",
        re: /exited/i,
      },
    ];
    for (const c of cases) {
      const broker = startMockBroker({
        acquire: () => Response.json(c.body, { status: c.status }),
      });
      try {
        let ran = false;
        let caught: unknown;
        try {
          await withGpuBrokerLease(
            { url: broker.url, label: "err-case", timeoutMs: 500, inheritedJobId: null },
            () => {
              ran = true;
            },
          );
        } catch (e) {
          caught = e;
        }
        expect(ran).toBe(false);
        expect(caught).toBeInstanceOf(GpuBrokerError);
        const err = caught as GpuBrokerError;
        expect(err.status).toBe(c.status);
        expect(err.reason).toBe(c.reason);
        expect(err.message).toMatch(c.re);
        expect(broker.calls.some((call) => call.path === "/release")).toBe(false);
      } finally {
        broker.close();
      }
    }
  });

  test("fails open only when the broker daemon is unreachable or /status is not OK", async () => {
    const downUrl = closedPortUrl();
    const ran = await withGpuBrokerLease(
      { url: downUrl, label: "offline", connectTimeoutMs: 500, inheritedJobId: null },
      (lease) => {
        expect(lease.state).toBe("absent");
        expect(lease.inherited).toBe(false);
        expect(lease.env).toEqual({});
        return "ok-offline";
      },
    );
    expect(ran).toBe("ok-offline");

    const badStatusBroker = startMockBroker({
      status: () => new Response("nope", { status: 404 }),
    });
    try {
      const ran2 = await withGpuBrokerLease(
        { url: badStatusBroker.url, label: "bad-status", inheritedJobId: null },
        (lease) => lease.state,
      );
      expect(ran2).toBe("absent");
      expect(badStatusBroker.calls.some((c) => c.path === "/acquire")).toBe(false);
    } finally {
      badStatusBroker.close();
    }
  });

  test("inherits parent OPENARK_GPU_BROKER_JOB_ID without acquiring or releasing a second ticket", async () => {
    const broker = startMockBroker({});
    try {
      const out = await withGpuBrokerLease(
        { url: broker.url, label: "child", inheritedJobId: "parent-job-9" },
        (lease) => {
          expect(lease.state).toBe("inherited");
          expect(lease.inherited).toBe(true);
          expect(lease.jobId).toBe("parent-job-9");
          expect(lease.env).toEqual({ [GPU_BROKER_JOB_ENV]: "parent-job-9" });
          return "child-done";
        },
      );
      expect(out).toBe("child-done");
      expect(broker.calls).toEqual([]);
    } finally {
      broker.close();
    }
  });

  test("repoint moves watched PID and keep() prevents release in finally", async () => {
    const broker = startMockBroker({
      acquire: (body) =>
        Response.json({
          ok: true,
          lease: { id: body.jobId, pid: body.pid, granted: true },
          repointed: body.wait === undefined,
          yielded: [],
          ms: 1,
        }),
    });
    try {
      const jobId = await withGpuBrokerLease(
        { url: broker.url, jobId: "rig-handoff", label: "rig", inheritedJobId: null },
        async (lease) => {
          const moved = await lease.repoint(4242);
          expect(moved).toBe(true);
          lease.keep();
          return lease.jobId;
        },
      );
      expect(jobId).toBe("rig-handoff");
      const acqs = broker.calls.filter((c) => c.path === "/acquire");
      expect(acqs.length).toBe(2);
      expect(acqs[1]?.body).toEqual({ jobId: "rig-handoff", pid: 4242, resource: "pc:gpu" });
      expect(broker.calls.some((c) => c.path === "/release")).toBe(false);

      expect(await repointGpuBrokerLease("rig-handoff", 5151, { url: broker.url })).toBe(true);
      expect(await releaseGpuBrokerLease("rig-handoff", { url: broker.url })).toEqual({ revoked: null, cut: false, resumed: [] });
    } finally {
      broker.close();
    }
  });

  test("acquireGpuBrokerLease passes wait:false when requested and fails open on unreachable POST /acquire", async () => {
    let calls = 0;
    const broker = startMockBroker({
      acquire: (body) => {
        calls++;
        expect(body.wait).toBe(false);
        return Response.json({ ok: false, reason: "held", holder: { label: "other" } }, { status: 409 });
      },
    });
    try {
      await expect(acquireGpuBrokerLease({ url: broker.url, label: "no-wait", wait: false, inheritedJobId: null })).rejects.toThrow(GpuBrokerError);
      expect(calls).toBe(1);
    } finally {
      broker.close();
    }

    const res = await acquireGpuBrokerLease({
      url: "http://127.0.0.1:1",
      label: "offline",
      inheritedJobId: null,
      fetchImpl: async (input) => {
        if (String(input).endsWith("/status")) return Response.json({ ok: true, holder: null });
        throw new Error("connection reset");
      },
    });
    expect(res.state).toBe("absent");
  });
});

import { describe, expect, test } from "bun:test";
import { GPU_BROKER_JOB_ENV } from "../kit/gpu-broker.ts";
import { ABORT_RAM_GIB, ABORT_VRAM_MIB, canStartPcSmoke, MAX_START_CPU_PCT, MIN_RAM_GIB, MIN_VRAM_MIB, pcSmokeStep, shouldAbortPcSmoke, verifySmokeBoot } from "./pc-smoke.ts";

describe("PC smoke room guard (no idle waiting)", () => {
  test("starts alongside Jon whenever measured CPU, RAM, and VRAM room hold", () => {
    expect(canStartPcSmoke(null).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: MIN_RAM_GIB, freeVramMiB: MIN_VRAM_MIB, cpuPct: 45, raw: "" })).toEqual({ ok: true });
    // Even under higher CPU load, allowed up to MAX_START_CPU_PCT regardless of PC idle time.
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: 5500, cpuPct: MAX_START_CPU_PCT, raw: "" })).toEqual({ ok: true });
    expect(canStartPcSmoke({ freeRamGiB: MIN_RAM_GIB - 0.1, freeVramMiB: 5500, cpuPct: 20, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: MIN_VRAM_MIB - 1, cpuPct: 20, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: 5500, cpuPct: MAX_START_CPU_PCT + 1, raw: "" }).ok).toBe(false);
    // Dec 12 rule: refuse if Jon's own ARK is open, even when RAM/VRAM/CPU have room.
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: 5500, cpuPct: 20, jonArkPids: [1234], raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: 5500, cpuPct: 20, jonArkPids: [], raw: "" })).toEqual({ ok: true });
    // Unmeasurable VRAM or CPU must fail closed (refuse to start).
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: null, cpuPct: 20, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: Number.NaN, cpuPct: 20, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: 5500, cpuPct: null, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: 5500, cpuPct: Number.NaN, raw: "" }).ok).toBe(false);
  });

  test("aborts when memory or VRAM drops below the safety floor or measurement fails (never on input/focus)", () => {
    expect(shouldAbortPcSmoke({ freeRamGiB: 16, freeVramMiB: 3000, cpuPct: 95, raw: "" })).toEqual({ abort: false });
    expect(shouldAbortPcSmoke(null).abort).toBe(true);
    expect(shouldAbortPcSmoke({ freeRamGiB: Number.NaN, freeVramMiB: 3000, cpuPct: 50, raw: "" }).abort).toBe(true);
    expect(shouldAbortPcSmoke({ freeRamGiB: 16, freeVramMiB: null, cpuPct: 50, raw: "" }).abort).toBe(true);
    expect(shouldAbortPcSmoke({ freeRamGiB: 16, freeVramMiB: Number.NaN, cpuPct: 50, raw: "" }).abort).toBe(true);
    expect(shouldAbortPcSmoke({ freeRamGiB: ABORT_RAM_GIB - 0.1, freeVramMiB: 3000, cpuPct: 50, raw: "" }).abort).toBe(true);
    expect(shouldAbortPcSmoke({ freeRamGiB: 16, freeVramMiB: ABORT_VRAM_MIB - 1, cpuPct: 50, raw: "" }).abort).toBe(true);
  });

  test("verifies the real boot ran the staged payload SHA with hooks and zero failures", () => {
    const okBoot = "[+1ms] mode: full (perf_hooks=true)\nloader: payload v1020 active (sha256 abcdef123456, 102 hooks)\nloadfix: a active";
    expect(verifySmokeBoot(okBoot, "abcdef123456").ok).toBe(true);
    expect(verifySmokeBoot(okBoot, "999999999999").ok).toBe(false);
    expect(verifySmokeBoot(`${okBoot}\nchat: hook failed (prologue differs)`, "abcdef123456").ok).toBe(false);
    expect(verifySmokeBoot("", "abcdef123456").ok).toBe(false);
  });
});

function startMockSmokeBroker(opts: { initialHolder?: string | null; acquireStatus?: number; acquireBody?: Record<string, unknown> } = {}) {
  let holder: string | null = opts.initialHolder ?? null;
  const queue: Array<() => void> = [];
  const calls: Array<{ path: string; body: Record<string, unknown> | null }> = [];
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      const u = new URL(req.url);
      if (req.method === "GET" && u.pathname === "/status") {
        calls.push({ path: "/status", body: null });
        return Response.json({ ok: true, holder: holder ? { tier: 1, id: holder, label: holder } : null, queueDepth: queue.length });
      }
      const body = (await req.json().catch(() => ({}))) as Record<string, unknown>;
      calls.push({ path: u.pathname, body });
      if (req.method === "POST" && u.pathname === "/acquire") {
        if (opts.acquireStatus && opts.acquireStatus !== 200) {
          return Response.json(opts.acquireBody ?? { ok: false, reason: "yield-failed", tenants: [{ id: "ollama", error: "busy" }] }, { status: opts.acquireStatus });
        }
        const id = String(body.jobId);
        if (holder !== null && holder !== id) {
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

describe("pcSmokeStep gpu-broker integration", () => {
  test("waits in FIFO when VRAM is busy before grant, re-measures room after grant, passes jobId to children, and releases", async () => {
    const broker = startMockSmokeBroker({ initialHolder: "dxvk-bench" });
    let roomReads = 0;
    const childEnvs: Array<Record<string, string>> = [];
    let cleaned = false;
    try {
      const pending = pcSmokeStep(["client-join"], {
        brokerUrl: broker.url,
        inheritedJobId: null,
        readRoom: () => {
          roomReads++;
          // Busy before grant (only 500 MiB free), free once the broker grants the card.
          const vram = roomReads === 1 ? 500 : 5000;
          return { freeRamGiB: 24, freeVramMiB: vram, cpuPct: 25, jonArkPids: [], raw: `vram=${vram}` };
        },
        runChild: async (_exe, argv, _onAbort, log, extraEnv) => {
          childEnvs.push(extraEnv ?? {});
          if (argv.includes("install")) log("[rig-1] rig has v1.0.20 abcdef123456");
          return 0;
        },
        cleanup: () => {
          cleaned = true;
        },
        readLog: () => "[+1ms] mode: full (perf_hooks=true)\nloader: payload v1020 active (sha256 abcdef123456, 102 hooks)\nloadfix: a active",
        writeArtifacts: false,
      });
      await Bun.sleep(20);
      expect(childEnvs.length).toBe(0);
      broker.releaseExternal("dxvk-bench");
      const code = await pending;
      expect(code).toBe(0);
      expect(cleaned).toBe(true);
      expect(roomReads).toBeGreaterThanOrEqual(2);
      const acq = broker.calls.find((c) => c.path === "/acquire");
      const rel = broker.calls.find((c) => c.path === "/release");
      expect(acq?.body?.wait).toBe(true);
      expect(acq?.body?.pid).toBe(process.pid);
      expect(rel?.body?.jobId).toBe(acq?.body?.jobId);
      expect(childEnvs.length).toBe(2);
      expect(childEnvs[0]?.[GPU_BROKER_JOB_ENV]).toBe(String(acq?.body?.jobId));
      expect(childEnvs[1]?.[GPU_BROKER_JOB_ENV]).toBe(String(acq?.body?.jobId));
    } finally {
      broker.close();
    }
  });

  test("refuses immediately without queuing when Jon's ARK is open or on --dry-run, and releases on post-grant refusal or child failure", async () => {
    const broker = startMockSmokeBroker();
    try {
      const jonCode = await pcSmokeStep(["client-join"], {
        brokerUrl: broker.url,
        inheritedJobId: null,
        readRoom: () => ({ freeRamGiB: 24, freeVramMiB: 5000, cpuPct: 20, jonArkPids: [9999], raw: "jon" }),
        writeArtifacts: false,
      });
      expect(jonCode).toBe(3);
      const dryCode = await pcSmokeStep(["client-join", "--dry-run"], {
        brokerUrl: broker.url,
        inheritedJobId: null,
        readRoom: () => ({ freeRamGiB: 24, freeVramMiB: 5000, cpuPct: 20, jonArkPids: [], raw: "ok" }),
        writeArtifacts: false,
      });
      expect(dryCode).toBe(0);
      expect(broker.calls).toEqual([]);

      // Still low VRAM after acquiring -> refuses and releases ticket cleanly.
      const lowCode = await pcSmokeStep(["client-join"], {
        brokerUrl: broker.url,
        inheritedJobId: null,
        readRoom: () => ({ freeRamGiB: 24, freeVramMiB: 400, cpuPct: 20, jonArkPids: [], raw: "low" }),
        writeArtifacts: false,
      });
      expect(lowCode).toBe(3);
      expect(broker.calls.filter((c) => c.path === "/acquire").length).toBe(1);
      expect(broker.calls.filter((c) => c.path === "/release").length).toBe(1);

      // Child throws -> broker lease still released.
      await expect(
        pcSmokeStep(["client-join"], {
          brokerUrl: broker.url,
          inheritedJobId: null,
          readRoom: () => ({ freeRamGiB: 24, freeVramMiB: 5000, cpuPct: 20, jonArkPids: [], raw: "ok" }),
          runChild: async () => {
            throw new Error("install crashed");
          },
          cleanup: () => {},
          writeArtifacts: false,
        }),
      ).rejects.toThrow("install crashed");
      expect(broker.calls.filter((c) => c.path === "/acquire").length).toBe(2);
      expect(broker.calls.filter((c) => c.path === "/release").length).toBe(2);
    } finally {
      broker.close();
    }
  });

  test("returns clean non-zero exit when broker responds 408 or 503", async () => {
    const b408 = startMockSmokeBroker({ acquireStatus: 408, acquireBody: { ok: false, reason: "wait-timeout", waitedMs: 100 } });
    const b503 = startMockSmokeBroker({ acquireStatus: 503, acquireBody: { ok: false, reason: "yield-failed", tenants: [{ id: "ollama", error: "busy" }] } });
    try {
      const c408 = await pcSmokeStep(["client-join"], {
        brokerUrl: b408.url,
        inheritedJobId: null,
        readRoom: () => ({ freeRamGiB: 24, freeVramMiB: 5000, cpuPct: 20, jonArkPids: [], raw: "ok" }),
        writeArtifacts: false,
      });
      const c503 = await pcSmokeStep(["client-join"], {
        brokerUrl: b503.url,
        inheritedJobId: null,
        readRoom: () => ({ freeRamGiB: 24, freeVramMiB: 5000, cpuPct: 20, jonArkPids: [], raw: "ok" }),
        writeArtifacts: false,
      });
      expect(c408).toBe(3);
      expect(c503).toBe(1);
    } finally {
      b408.close();
      b503.close();
    }
  });
});

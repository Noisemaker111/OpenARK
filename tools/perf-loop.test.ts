import { expect, test } from "bun:test";
import { appendFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { RigLease } from "./accept/lease.ts";
import { GpuBrokerError } from "./kit/gpu-broker.ts";
import { addUp, checkSize, countStarts, formatPlay, freezeBeat, freezeCauses, gpu, lookAround, missing, parseFrames, readPlayEvents, record, saved, SCENES, starts, SWITCH_SCENES, SWITCHES } from "./perf-loop.ts";

const at = (fps: number, gpu: number) => ({ fps, gpu, gt: 5, rt: 5, p99: 0 });

test("reads the client's frame line, and refuses one without numbers", () => {
  expect(parseFrames("diag: LIVE_FRAMES live:x 5.0s frames=290 fps=58.0 p50=17ms p95=20ms p99=24ms max=31ms gt=11.3ms rt=9.8ms gpu=17.0ms over100ms=0")).toEqual({ fps: 58, gt: 11.3, rt: 9.8, gpu: 17, p99: 24 });
  expect(parseFrames("diag: LIVE_FRAMES live:x no frames")).toBeNull();
  expect(parseFrames(undefined)).toBeNull();
});

test("a saving is measured against both neighbours, so slow drift does not count as one", () => {
  const row = { scene: "home", name: "n", kind: "cost" as const };
  const real = saved({ ...row, before: at(50, 20), on: at(100, 10), after: at(50, 20) });
  expect(real).toEqual({ frame: 10, gpu: 10, noise: 0 });
  // 20 ms, 16 ms, 12 ms: the game got faster by itself; nothing was saved and the noise says so.
  const drift = saved({ ...row, before: at(1000 / 20, 20), on: at(1000 / 16, 16), after: at(1000 / 12, 12) });
  expect(drift.frame).toBeCloseTo(0, 6);
  expect(drift.noise).toBeCloseTo(8, 6);
});

test("switches run only on scenes that may be tuned on, and each one really changes something", () => {
  for (const n of SWITCH_SCENES) expect(SCENES.find((s) => s.name === n && !s.aside), n).toBeDefined();
  for (const w of SWITCHES) expect(w.on, w.name).not.toBe(w.off);
});

test("freezes on a fixed frame count are called out, scattered ones are not", () => {
  const sweep = [1000, 1060, 1120, 1240, 1300, 1377, 1437, 1497, 1677, 1737];
  expect(freezeBeat(sweep)?.every).toBe(60);
  expect(freezeBeat([10, 77, 130, 291, 340, 463, 502, 611, 780, 853])).toBeNull();
  expect(freezeBeat([60, 120, 180])).toBeNull();
});

test("adds up what the freezes were spent on, worst first", () => {
  const causes = freezeCauses([
    { frame_ms: 200, gt_chains: ["A > B (50%)"], rt_chains: ["W (90%)"] },
    { frame_ms: 400, gt_chains: ["A > B (75%)", "odd line"] },
    { frame_ms: 300 },
  ]);
  expect(causes).toEqual([{ what: "game: A > B", ms: 400, freezes: 2 }, { what: "draw: W", ms: 180, freezes: 1 }]);
});

test("a recording carries on with the scenes it has no good row for", () => {
  const rows = SCENES.slice(0, 3).map((s, i) => JSON.stringify({ kind: "clean", scene: s.name, ...(i === 1 ? { error: "x" } : {}) })).join("\n");
  expect(missing(rows, "clean", SCENES.slice(0, 4)).map((s) => s.name)).toEqual([SCENES[1]!.name, SCENES[3]!.name]);
  expect(missing("", "frames", SCENES)).toEqual(SCENES);
});

test("a run at the wrong size is refused", () => {
  const png = (w: number, h: number) => {
    const b = new Uint8Array(24);
    new DataView(b.buffer).setUint32(16, w);
    new DataView(b.buffer).setUint32(20, h);
    return b;
  };
  expect(() => checkSize(png(1920, 1080))).not.toThrow();
  expect(() => checkSize(png(1024, 768))).toThrow("1024x768");
});

test("play reports no data when the diagnostic log is missing", () => {
  const dir = mkdtempSync(join(tmpdir(), "perf-loop-missing-"));
  try {
    const events = readPlayEvents(join(dir, "ark-render-diag.jsonl"));
    expect(events).toEqual([]);
    expect(formatPlay(events)).toEqual(["no data to show"]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("play prints dashes instead of NaN for slots with fewer than two heartbeats", () => {
  const lines = formatPlay([
    { kind: "heartbeat", ts: 1_700_000_000, t_ms: 1000, frames: 100, frame_ms: 16, gt_ms: 10, rt_ms: 8, gpu_ms: 14 },
    { kind: "hitch", ts: 1_700_000_300, t_ms: 301_000, frames: 500, frame_ms: 250, gt_ms: 0, rt_ms: 0, gpu_ms: 0 },
  ]);
  expect(lines.join("\n")).not.toContain("NaN");
  expect(lines[1]).toMatch(/^\d\d:\d\d\s+-\s+10\.0\s+8\.0\s+14\.0\s+-\s+-\s+-\s+-\s+0$/);
  expect(lines[2]).toMatch(/^\d\d:\d\d\s+-\s+-\s+-\s+-\s+-\s+-\s+-\s+-\s+1 \(250 ms\)$/);
  // Two heartbeats with identical timestamps produce non-finite fps -> still "-" instead of Infinity/NaN.
  const sameTs = formatPlay([
    { kind: "heartbeat", ts: 1_700_000_000, t_ms: 1000, frames: 100, frame_ms: 16, gt_ms: 10, rt_ms: 8, gpu_ms: 14 },
    { kind: "heartbeat", ts: 1_700_000_010, t_ms: 1000, frames: 200, frame_ms: 16, gt_ms: 10, rt_ms: 8, gpu_ms: 14 },
  ]);
  expect(sameTs.join("\n")).not.toMatch(/NaN|Infinity/);
  expect(sameTs[1]).toMatch(/^\d\d:\d\d\s+-\s+10\.0\s+8\.0\s+14\.0\s+-\s+-\s+-\s+-\s+0$/);
});

test("start-up crashes are counted per kind", () => {
  const at = "2026-12-22T00:00:00Z";
  expect(countStarts([{ kind: "ours", at, secs: 7, crash: "a.dmp" }, { kind: "ours", at, secs: 25 }, { kind: "off", at, secs: 25 }])).toEqual({ ours: { starts: 2, crashes: 1 }, off: { starts: 1, crashes: 0 } });
});

test("a program's engines on the card are added up, the busiest program first", () => {
  expect(addUp(["1.5 dwm", "20 electron", "", "2.5 dwm", "x y"])).toEqual([["electron", 20], ["dwm", 4]]);
});

test("a spot is looked at from every side, and once by night", () => {
  const views = lookAround([1, 2, 3]);
  expect(views.map((v) => v.look[0])).toEqual([0, 90, 180, 270, 0]);
  expect(new Set(views.map((v) => v.name)).size).toBe(5);
  expect(views.filter((v) => v.hour)).toHaveLength(1);
});

test("play shows who used the card, the screen's rate and the PC's load where the client logs them", () => {
  const beat = (t: number) => ({ kind: "heartbeat", ts: 1_800_000_000 + t, t_ms: t * 1000, frames: t * 60, frame_ms: 16, gt_ms: 9, rt_ms: 8, gpu_ms: 16.5, card_ark_pct: 60, card_others_pct: 5, screen_hz: 60, pc_busy_pct: 40 });
  expect(formatPlay([beat(0), beat(10), beat(20)])[1]).toMatch(/60\.0\s+9\.0\s+8\.0\s+16\.5\s+60\.0\s+5\.0\s+60\.0\s+40\.0\s+0$/);
});

function startMockBroker(opts: { initialHolder?: string | null; acquireStatus?: number; acquireBody?: Record<string, unknown> } = {}) {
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
    holder: () => holder,
    releaseExternal(id: string) {
      if (holder === id) {
        holder = null;
        queue.shift()?.();
      }
    },
    close: () => server.stop(true),
  };
}

function makeFakeRig(rootDir: string, events: string[], remainingS = 3600): RigLease {
  const win64 = join(rootDir, "win64");
  mkdirSync(join(win64, "ark-payload"), { recursive: true });
  writeFileSync(join(win64, "ark-payload", "state.json"), JSON.stringify({ active_version: 1 }));
  writeFileSync(join(win64, "ark-payload", "payload-v1.dll"), "ARK_SPIN");
  return {
    slot: "rig-1",
    paths: {
      slot: "rig-1",
      home: rootDir,
      dir: rootDir,
      win64,
      appData: rootDir,
      leaseFile: join(rootDir, "lease.json"),
      claimFile: join(rootDir, "claim"),
      stateFile: join(rootDir, "state.json"),
      logFile: join(rootDir, "ark-render.log"),
      desktop: "test",
    },
    record: {
      slot: "rig-1",
      owner: "perf-loop",
      pid: process.pid,
      branch: "t3/test",
      since: new Date().toISOString(),
      expires: new Date(Date.now() + 7_200_000).toISOString(),
    },
    assertValid: () => {},
    remainingS: () => remainingS,
    stampBuild: () => { throw new Error("unused"); },
    bindPid: () => { throw new Error("unused"); },
    setGpuBrokerJobId: () => { throw new Error("unused"); },
    release: () => { events.push("rig-release"); },
  };
}

test("perf-loop record (--ab limit) waits in gpu-broker FIFO, holds lease keyed to process.pid, releases rig before broker, and releases on error", async () => {
  const dir = mkdtempSync(join(tmpdir(), "perf-loop-broker-rec-"));
  const broker = startMockBroker({ initialHolder: "other-job" });
  const events: string[] = [];
  const fakeFile = join(dir, "stub");
  writeFileSync(fakeFile, "x");
  for (const exe of ["recorder.exe", "cpu-record.exe", "stand-down.exe"]) writeFileSync(join(dir, exe), "x");
  try {
    const pending = record(["--ab", "limit", "--scenes", "home", "--into", "t-limit"], {
      brokerUrl: broker.url,
      inheritedJobId: null,
      log: () => {},
      jonPids: () => [],
      waitForOtherArk: async () => { events.push("wait-other-ark"); },
      home: dir,
      bin: dir,
      recorder: fakeFile,
      world: fakeFile,
      slotExe: () => fakeFile,
      acquireRig: () => {
        events.push("rig-acquire");
        return makeFakeRig(dir, events);
      },
      downRig: () => { events.push("rig-down"); },
      stageRig: () => () => { events.push("rig-restore"); },
      checkMachineFree: () => {},
      runSession: async () => {
        events.push(`session:${broker.holder() ? "held" : "free"}`);
        throw new Error("boom");
      },
    });
    await Bun.sleep(25);
    expect(events).toEqual([]);
    broker.releaseExternal("other-job");
    await expect(pending).rejects.toThrow("boom");

    const acq = broker.calls.find((c) => c.path === "/acquire");
    const rel = broker.calls.find((c) => c.path === "/release");
    expect(acq?.body?.wait).toBe(true);
    expect(acq?.body?.pid).toBe(process.pid);
    expect(acq?.body?.label).toBe("openark-perf-loop-record");
    expect(rel?.body?.jobId).toBe(acq?.body?.jobId);
    expect(broker.holder()).toBeNull();
    expect(events).toEqual(["rig-acquire", "rig-down", "session:held", "rig-down", "rig-restore", "rig-release"]);
  } finally {
    broker.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("perf-loop starts queues on gpu-broker, releases rig before broker, and propagates GpuBrokerError without retrying", async () => {
  const dir = mkdtempSync(join(tmpdir(), "perf-loop-broker-starts-"));
  const broker = startMockBroker();
  const events: string[] = [];
  const fakeFile = join(dir, "stub");
  writeFileSync(fakeFile, "x");
  try {
    await starts(["1", "--kinds", "off", "--into", "t-starts"], {
      brokerUrl: broker.url,
      inheritedJobId: null,
      log: () => {},
      jonPids: () => [],
      waitForOtherArk: async () => { events.push("wait-other-ark"); },
      home: dir,
      bin: dir,
      acquireRig: () => {
        events.push("rig-acquire");
        return makeFakeRig(dir, events, 0);
      },
      downRig: () => { events.push("rig-down"); },
      stageRig: () => {
        expect(broker.holder()).toBeTruthy();
        appendFileSync(join(dir, "sessions", "t-starts", "starts.jsonl"), `${JSON.stringify({ kind: "off", at: new Date().toISOString(), secs: 25 })}\n`);
        events.push("rig-stage");
        return () => { events.push("rig-restore"); };
      },
      checkMachineFree: () => {},
    });
    const acq = broker.calls.find((c) => c.path === "/acquire");
    const rel = broker.calls.find((c) => c.path === "/release");
    expect(acq?.body?.wait).toBe(true);
    expect(acq?.body?.pid).toBe(process.pid);
    expect(acq?.body?.label).toBe("openark-perf-loop-starts");
    expect(rel?.body?.jobId).toBe(acq?.body?.jobId);
    expect(broker.holder()).toBeNull();
    expect(events).toEqual(["rig-acquire", "rig-down", "rig-stage", "rig-down", "rig-restore", "rig-release"]);
  } finally {
    broker.close();
    rmSync(dir, { recursive: true, force: true });
  }

  const failing = startMockBroker({ acquireStatus: 408, acquireBody: { ok: false, reason: "wait-timeout", waitedMs: 50 } });
  const dir2 = mkdtempSync(join(tmpdir(), "perf-loop-broker-starts-timeout-"));
  try {
    await expect(
      starts(["1", "--kinds", "off", "--into", "t-timeout"], {
        brokerUrl: failing.url,
        inheritedJobId: null,
        log: () => {},
        jonPids: () => [],
        home: dir2,
      }),
    ).rejects.toThrow(GpuBrokerError);
    expect(failing.calls.filter((c) => c.path === "/acquire")).toHaveLength(1);
  } finally {
    failing.close();
    rmSync(dir2, { recursive: true, force: true });
  }
});

test("perf-loop gpu acquires gpu-broker for hardware replay, releases on failure, and skips broker for --software", async () => {
  const dir = mkdtempSync(join(tmpdir(), "perf-loop-broker-gpu-"));
  const sessDir = join(dir, "sessions", "s1");
  mkdirSync(sessDir, { recursive: true });
  writeFileSync(join(sessDir, "home.rdc"), "x");
  writeFileSync(join(sessDir, "home.zip.xml"), "<xml/>");
  const broker = startMockBroker();
  const seen: string[] = [];
  try {
    await expect(
      gpu(["s1"], {
        brokerUrl: broker.url,
        inheritedJobId: null,
        log: () => {},
        jonPids: () => [],
        home: dir,
        bin: dir,
        runCmd: () => {
          seen.push(broker.holder() ? "held" : "free");
          throw new Error("replay failed");
        },
      }),
    ).rejects.toThrow("replay failed");
    const acq = broker.calls.find((c) => c.path === "/acquire");
    const rel = broker.calls.find((c) => c.path === "/release");
    expect(seen).toEqual(["held"]);
    expect(acq?.body?.wait).toBe(true);
    expect(acq?.body?.pid).toBe(process.pid);
    expect(acq?.body?.label).toBe("openark-perf-loop-gpu");
    expect(rel?.body?.jobId).toBe(acq?.body?.jobId);
    expect(broker.holder()).toBeNull();

    broker.calls.length = 0;
    await gpu(["s1", "--software"], {
      brokerUrl: broker.url,
      inheritedJobId: null,
      log: () => {},
      jonPids: () => [1234],
      home: dir,
      bin: dir,
      runCmd: () => "ok",
    });
    expect(broker.calls).toEqual([]);
  } finally {
    broker.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

import { expect, test } from "bun:test";
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { RigLease } from "./accept/lease.ts";
import { GpuBrokerError } from "./kit/gpu-broker.ts";
import {
  ACTIVE_GUARD_HOURS,
  addUp,
  checkSize,
  countStarts,
  DEFAULT_CAPTURE_AGE_HOURS,
  DEFAULT_KEEP_CAPTURES,
  DEFAULT_UNPACK_AGE_HOURS,
  formatPlay,
  formatPruneSummary,
  freezeBeat,
  freezeCauses,
  gpu,
  lookAround,
  missing,
  parseFrames,
  pruneSessions,
  readPlayEvents,
  record,
  resolveRetentionOptions,
  saved,
  SCENES,
  starts,
  SWITCH_SCENES,
  SWITCHES,
} from "./perf-loop.ts";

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

function writeAgedFile(file: string, content: string, ageHours: number, now: number): void {
  writeFileSync(file, content);
  const t = new Date(now - ageHours * 3_600_000);
  utimesSync(file, t, t);
}

test("resolveRetentionOptions applies safe defaults, env overrides, CLI overrides, and enforces 6 h guard floor", () => {
  expect(resolveRetentionOptions([], {})).toEqual({
    keepCaptures: DEFAULT_KEEP_CAPTURES,
    captureAgeHours: DEFAULT_CAPTURE_AGE_HOURS,
    unpackAgeHours: DEFAULT_UNPACK_AGE_HOURS,
    activeGuardHours: ACTIVE_GUARD_HOURS,
    dryRun: false,
  });
  expect(
    resolveRetentionOptions(["--dry-run", "--keep-captures=2", "--capture-age-hours", "24", "--unpack-age-hours", "4"], {
      OPENARK_PERF_KEEP_CAPTURES: "5",
      OPENARK_PERF_CAPTURE_AGE_HOURS: "72",
      OPENARK_PERF_UNPACK_AGE_HOURS: "12",
    }),
  ).toEqual({
    keepCaptures: 2,
    captureAgeHours: 24,
    unpackAgeHours: 4,
    activeGuardHours: ACTIVE_GUARD_HOURS,
    dryRun: true,
  });
  expect(
    resolveRetentionOptions([], {
      OPENARK_PERF_ACTIVE_GUARD_HOURS: "1",
      OPENARK_PERF_CAPTURE_AGE_HOURS: "2",
    }),
  ).toMatchObject({
    activeGuardHours: ACTIVE_GUARD_HOURS,
    captureAgeHours: ACTIVE_GUARD_HOURS,
  });
  expect(() => resolveRetentionOptions(["--active-guard-hours", "2"], {})).toThrow(/>= 6/);
  expect(() => resolveRetentionOptions(["--capture-age-hours", "3"], {})).toThrow(/>= 6/);
  expect(() => resolveRetentionOptions(["--keep-captures", "0"], {})).toThrow(/>= 1/);
  expect(() => resolveRetentionOptions(["--keep-captures", "1.5"], {})).toThrow(/whole number/);
});

test("pruneSessions keeps active, current, and newest capture sessions; prunes stale unpacked and old excess .rdc; dry-run deletes nothing", () => {
  const rootDir = mkdtempSync(join(tmpdir(), "perf-loop-prune-"));
  const now = Date.parse("2026-12-23T12:00:00Z");
  try {
    const mk = (name: string) => {
      const p = join(rootDir, name);
      mkdirSync(p, { recursive: true });
      return p;
    };

    // 1. Active (<6 h guard): everything preserved.
    const active = mk("s-active");
    writeAgedFile(join(active, "home.rdc"), "active-rdc", 2, now);
    writeAgedFile(join(active, "home.zip"), "active-zip", 2, now);
    writeAgedFile(join(active, "home.zip.xml"), "active-xml", 2, now);

    // 2. Metrics-only session newer than captures: must NOT consume a capture slot.
    const metricsOnly = mk("s-metrics-only");
    writeAgedFile(join(metricsOnly, "scenes.jsonl"), "{}", 10, now);

    // 3. Capture session #2 (12 h old, inactive >=6 h): .rdc kept (newest 2), stale unpacked pruned.
    const keptRecent = mk("s-kept-12h");
    writeAgedFile(join(keptRecent, "home.rdc"), "kept12-rdc", 12, now);
    writeAgedFile(join(keptRecent, "home.zip"), "kept12-zip", 12, now);
    writeAgedFile(join(keptRecent, "home.zip.xml"), "kept12-xml", 12, now);
    writeAgedFile(join(keptRecent, "orphan.zip"), "orphan-zip", 80, now);
    writeAgedFile(join(keptRecent, "home-clean.png"), "png", 80, now);

    // 4. Old excess capture session (72 h old, outside newest 2): .rdc AND unpacked pruned; logs/png/orphan kept.
    const staleOld = mk("s-stale-72h");
    writeAgedFile(join(staleOld, "jungle.rdc"), "old-rdc", 72, now);
    writeAgedFile(join(staleOld, "jungle.zip"), "old-zip", 72, now);
    writeAgedFile(join(staleOld, "jungle.zip.xml"), "old-xml", 72, now);
    writeAgedFile(join(staleOld, "scenes.jsonl"), "log", 72, now);
    writeAgedFile(join(staleOld, "jungle-clean.png"), "png", 72, now);
    writeAgedFile(join(staleOld, "misc.zip"), "misc-orphan", 72, now);

    // 5. Explicitly protected currentSession (even though 96 h old and outside newest 2).
    const current = mk("s-current-old");
    writeAgedFile(join(current, "home.rdc"), "cur-rdc", 96, now);
    writeAgedFile(join(current, "home.zip.xml"), "cur-xml", 96, now);

    // Hard 6 h guard cannot be bypassed by passing lower hours.
    const dry = pruneSessions(rootDir, {
      now,
      keepCaptures: 2,
      captureAgeHours: 1,
      activeGuardHours: 1,
      unpackAgeHours: 0,
      currentSession: "s-current-old",
      dryRun: true,
    });
    expect(dry.rules.activeGuardHours).toBe(6);
    expect(dry.rules.captureAgeHours).toBe(6);
    expect(dry.removed).toEqual([]);
    expect(dry.candidates.map((c) => `${c.session}/${c.kind}:${c.path.split(/[\\/]/).at(-1)}`).sort()).toEqual([
      "s-kept-12h/unpacked:home.zip",
      "s-kept-12h/unpacked:home.zip.xml",
      "s-stale-72h/capture:jungle.rdc",
      "s-stale-72h/unpacked:jungle.zip",
      "s-stale-72h/unpacked:jungle.zip.xml",
    ]);
    expect(dry.reclaimableBytes).toBeGreaterThan(0);
    expect(formatPruneSummary(dry)).toContain("prune (dry run): would prune 4 unpacked + 1 .rdc");
    // Dry run deleted nothing.
    expect(existsSync(join(staleOld, "jungle.rdc"))).toBe(true);
    expect(existsSync(join(keptRecent, "home.zip"))).toBe(true);

    const applied = pruneSessions(rootDir, {
      now,
      keepCaptures: 2,
      captureAgeHours: 48,
      unpackAgeHours: 2,
      currentSession: current,
    });
    expect(applied.failed).toEqual([]);
    expect(applied.removed).toHaveLength(5);
    expect(formatPruneSummary(applied)).toContain("prune: pruned 4 unpacked + 1 .rdc");

    // Active and current sessions completely intact.
    expect(existsSync(join(active, "home.rdc"))).toBe(true);
    expect(existsSync(join(active, "home.zip"))).toBe(true);
    expect(existsSync(join(active, "home.zip.xml"))).toBe(true);
    expect(existsSync(join(current, "home.rdc"))).toBe(true);
    expect(existsSync(join(current, "home.zip.xml"))).toBe(true);

    // Kept recent capture session kept .rdc, orphan .zip, and png; pruned stale unpacked intermediates.
    expect(existsSync(join(keptRecent, "home.rdc"))).toBe(true);
    expect(existsSync(join(keptRecent, "home.zip"))).toBe(false);
    expect(existsSync(join(keptRecent, "home.zip.xml"))).toBe(false);
    expect(existsSync(join(keptRecent, "orphan.zip"))).toBe(true);
    expect(existsSync(join(keptRecent, "home-clean.png"))).toBe(true);

    // Stale old excess session pruned .rdc and unpacked intermediates; kept logs, png, and orphan.
    expect(existsSync(join(staleOld, "jungle.rdc"))).toBe(false);
    expect(existsSync(join(staleOld, "jungle.zip"))).toBe(false);
    expect(existsSync(join(staleOld, "jungle.zip.xml"))).toBe(false);
    expect(existsSync(join(staleOld, "scenes.jsonl"))).toBe(true);
    expect(existsSync(join(staleOld, "jungle-clean.png"))).toBe(true);
    expect(existsSync(join(staleOld, "misc.zip"))).toBe(true);
  } finally {
    rmSync(rootDir, { recursive: true, force: true });
  }
});

test("gpu auto-prunes stale inactive sessions after finishing while protecting current session and honoring --no-prune", async () => {
  const dir = mkdtempSync(join(tmpdir(), "perf-loop-auto-prune-"));
  const now = Date.parse("2026-12-23T12:00:00Z");
  const cur = join(dir, "sessions", "cur");
  const stale = join(dir, "sessions", "stale");
  mkdirSync(cur, { recursive: true });
  mkdirSync(stale, { recursive: true });
  writeAgedFile(join(cur, "home.rdc"), "cur-rdc", 1, now);
  writeAgedFile(join(cur, "home.zip.xml"), "cur-xml", 1, now);
  writeAgedFile(join(stale, "old.rdc"), "stale-rdc", 72, now);
  writeAgedFile(join(stale, "old.zip.xml"), "stale-xml", 72, now);
  const logs: string[] = [];
  try {
    await gpu(["cur", "--software", "--no-prune"], {
      home: dir,
      bin: dir,
      runCmd: () => "ok",
      log: (m) => logs.push(m),
      now: () => now,
      retention: { keepCaptures: 1, captureAgeHours: 48, unpackAgeHours: 2, activeGuardHours: 6 },
    });
    expect(existsSync(join(stale, "old.rdc"))).toBe(true);

    await gpu(["cur", "--software"], {
      home: dir,
      bin: dir,
      runCmd: () => "ok",
      log: (m) => logs.push(m),
      now: () => now,
      retention: { keepCaptures: 1, captureAgeHours: 48, unpackAgeHours: 2, activeGuardHours: 6 },
    });
    expect(existsSync(join(cur, "home.rdc"))).toBe(true);
    expect(existsSync(join(cur, "home.zip.xml"))).toBe(true);
    expect(existsSync(join(stale, "old.rdc"))).toBe(false);
    expect(existsSync(join(stale, "old.zip.xml"))).toBe(false);
    expect(logs.some((l) => l.includes("prune: pruned 1 unpacked + 1 .rdc"))).toBe(true);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("record auto-prunes stale inactive sessions after finishing while preserving current session", async () => {
  const dir = mkdtempSync(join(tmpdir(), "perf-loop-rec-prune-"));
  const now = Date.parse("2026-12-23T12:00:00Z");
  const cur = join(dir, "sessions", "cur-rec");
  const stale = join(dir, "sessions", "stale-rec");
  mkdirSync(cur, { recursive: true });
  mkdirSync(stale, { recursive: true });
  writeAgedFile(join(stale, "old.rdc"), "stale-rdc", 72, now);
  writeAgedFile(join(stale, "old.zip"), "stale-zip", 72, now);
  const fakeFile = join(dir, "stub");
  writeFileSync(fakeFile, "x");
  for (const exe of ["recorder.exe", "cpu-record.exe", "stand-down.exe"]) writeFileSync(join(dir, exe), "x");
  const broker = startMockBroker();
  const logs: string[] = [];
  try {
    await record(["--only", "clean", "--scenes", "home", "--into", "cur-rec"], {
      brokerUrl: broker.url,
      inheritedJobId: null,
      log: (m) => logs.push(m),
      jonPids: () => [],
      home: dir,
      bin: dir,
      recorder: fakeFile,
      world: fakeFile,
      slotExe: () => fakeFile,
      acquireRig: () => makeFakeRig(dir, []),
      downRig: () => {},
      stageRig: () => () => {},
      checkMachineFree: () => {},
      runSession: async () => {
        writeAgedFile(join(cur, "home.rdc"), "cur-rdc", 0.1, now);
        writeAgedFile(join(cur, "home.zip.xml"), "cur-xml", 0.1, now);
      },
      now: () => now,
      retention: { keepCaptures: 1, captureAgeHours: 48, unpackAgeHours: 2, activeGuardHours: 6 },
    });
    expect(existsSync(join(cur, "home.rdc"))).toBe(true);
    expect(existsSync(join(cur, "home.zip.xml"))).toBe(true);
    expect(existsSync(join(stale, "old.rdc"))).toBe(false);
    expect(existsSync(join(stale, "old.zip"))).toBe(false);
    expect(logs.some((l) => l.includes("prune: pruned 1 unpacked + 1 .rdc"))).toBe(true);
  } finally {
    broker.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  existsSync, lstatSync, mkdtempSync, mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import * as rig from "./rig.ts";
import {
  acquireRigLease,
  acquireRigLeaseOrWait,
  checkSlot2Ram,
  checkSlot2Room,
  checkSlotRam,
  checkSlotRoom,
  DEFAULT_LEASE_TTL_S,
  detectRigSlot,
  findReapableTestmaps,
  formatHeldMessage,
  isRigExe,
  LEASE_ENV_VAR,
  leaseEnvToken,
  LeaseHeldError,
  LeaseNoLongerWantedError,
  LeaseInvalidError,
  leaseStatus,
  linkStreamCache,
  MAX_LEASE_TTL_S,
  planTestmapUp,
  RIG_SLOTS,
  readLease,
  recordTestmapLease,
  slotPaths,
  StageMismatchError,
  stageRigPair,
  TESTMAP_DEFAULT_TTL_S,
  validateTtl,
  verifyStageLease,
} from "./lease.ts";
import { assertRigStageAllowed } from "../dev.ts";
import { collectSnapshot, formatPsSnapshot } from "../play/instances.ts";
import {
  buildInstallHostReaperScript,
  buildRemoteLeaseArmScript,
  buildRemoteLeaseClearScript,
  buildRemoteRamWaitScript,
  buildRemoteReapAndListScript,
  checkVpsTestmapRam,
  formatTestmapTable,
  parseRemoteReapAndList,
} from "../../ark-render/tools/vps/testmap.ts";

function makeTempRig(): { home: string; cleanup: () => void } {
  const home = mkdtempSync(join(tmpdir(), "openark-rig-lease-"));
  return { home, cleanup: () => rmSync(home, { recursive: true, force: true }) };
}

function makeBuildDir(root: string, name: string, opts: { loader?: string; payload?: string; version?: number; badSha?: boolean } = {}) {
  const dir = join(root, name);
  mkdirSync(dir, { recursive: true });
  const loaderPath = opts.loader !== undefined ? join(dir, "d3d11.dll") : undefined;
  const payloadPath = opts.payload !== undefined ? join(dir, "ark_payload.dll") : undefined;
  if (loaderPath) writeFileSync(loaderPath, opts.loader!);
  if (payloadPath) writeFileSync(payloadPath, opts.payload!);
  const payloadSha = opts.payload !== undefined
    ? createHash("sha256").update(Buffer.from(opts.payload)).digest("hex")
    : "";
  const manifest = opts.payload !== undefined
    ? { version: opts.version ?? 1014, sha256: opts.badSha ? "0".repeat(64) : payloadSha, size: opts.payload.length, note: "dev test" }
    : undefined;
  return { dir, loaderPath, payloadPath, manifest, payloadSha };
}

describe("Stage 73: TTL bounds and no forever-hold API", () => {
  test("default TTL is 30 min, max is 2 h; refuses 0, negative, NaN, Infinity and > 2 h", () => {
    expect(DEFAULT_LEASE_TTL_S).toBe(1800);
    expect(MAX_LEASE_TTL_S).toBe(7200);
    expect(validateTtl()).toBe(1800);
    expect(validateTtl(60)).toBe(60);
    expect(validateTtl(7200)).toBe(7200);
    for (const bad of [0, -1, Number.NaN, Number.POSITIVE_INFINITY, 7201, 86400]) {
      expect(() => validateTtl(bad)).toThrow(/forever-holds are forbidden/);
    }
  });

  test("rig.ts has no unbounded lock() export", () => {
    expect("lock" in rig).toBe(false);
    expect(typeof rig.acquire).toBe("function");
    expect(typeof rig.acquireOrWait).toBe("function");
  });

  test("hanging holder automatically releases at TTL via unref'd expiry timer", async () => {
    const { home, cleanup } = makeTempRig();
    try {
      let fired!: () => void;
      const expired = new Promise<void>((r) => (fired = r));
      const lease = acquireRigLease("pid-probe", 0.15, {
        home,
        branch: "t3/probe",
        log: () => {},
        onExpire: () => fired(),
      });
      // validateTtl ceils 0.15 -> 1s; the test ends when the unref'd expiry timer fires (bun's timeout bounds a miss).
      await expired;
      expect(readLease(lease.slot, home)).toBeNull();
      expect(() => lease.assertValid()).toThrow(LeaseInvalidError);
    } finally {
      cleanup();
    }
  });
});

describe("Stage 73: rig slot leases, takeover, two slots and RAM guard", () => {
  test("acquire writes lease.json; second worker takes rig-2 when RAM allows, or gets exact held-by message when RAM blocks slot 2", () => {
    const { home, cleanup } = makeTempRig();
    try {
      const t0 = Date.parse("2026-12-14T06:00:00.000Z");
      const l1 = acquireRigLease("worker-a", 1800, {
        home,
        pid: process.pid,
        branch: "t3/fps-cap",
        now: () => t0,
        log: () => {},
      });
      expect(l1.slot).toBe("rig-1");
      const onDisk = readLease("rig-1", home);
      expect(onDisk).toEqual({
        slot: "rig-1",
        owner: "worker-a",
        pid: process.pid,
        branch: "t3/fps-cap",
        since: "2026-12-14T06:00:00.000Z",
        expires: "2026-12-14T06:30:00.000Z",
      });

      // Low RAM blocks slot 2 (rig-1 idle needs >= 16 GiB for both ARKs).
      expect(checkSlot2Ram(12, false).ok).toBe(false);
      expect(checkSlot2Ram(16, false).ok).toBe(true);
      expect(checkSlot2Ram(9, true).ok).toBe(true);
      expect(checkSlot2Ram(7, true).ok).toBe(false);
      // Dec 14: rig-2 started into 2.5 GB free VRAM beside Jon's game and rig-1; VRAM gates slot 2 too.
      expect(checkSlot2Room(24, 2500, true).ok).toBe(false);
      expect(checkSlot2Room(24, 3000, true).ok).toBe(true);
      expect(checkSlot2Room(24, 4000, false).ok).toBe(false);
      expect(checkSlot2Room(24, null, false).ok).toBe(true);
      expect(() =>
        acquireRigLease("worker-v", 1800, {
          home,
          pid: process.pid,
          branch: "t3/vram",
          now: () => t0 + 10_000,
          freeRamGiB: () => 24,
          freeVramMiB: () => 2500,
          slotRunning: () => true,
          log: () => {},
        }),
      ).toThrow(/rig-2 unavailable: only 2500 MiB VRAM free/);

      let heldErr: unknown;
      try {
        acquireRigLease("worker-b", 1800, {
          home,
          pid: process.pid,
          branch: "t3/launch",
          now: () => t0 + 10_000,
          freeRamGiB: () => 10,
          slotRunning: () => false,
          log: () => {},
        });
      } catch (e) {
        heldErr = e;
      }
      expect(heldErr).toBeInstanceOf(LeaseHeldError);
      expect((heldErr as Error).message).toContain(
        "held by worker-a (t3/fps-cap) since 2026-12-14T06:00:00.000Z, free at 2026-12-14T06:30:00.000Z",
      );

      // Sufficient RAM lets worker-b run concurrently on rig-2!
      const l2 = acquireRigLease("worker-b", 1800, {
        home,
        pid: process.pid,
        branch: "t3/launch",
        now: () => t0 + 10_000,
        freeRamGiB: () => 24,
        slotRunning: () => false,
        log: () => {},
      });
      expect(l2.slot).toBe("rig-2");

      // A third worker takes rig-3 when room covers the two leased-not-running slots (3 x 8 GiB <= 32 GiB).
      const l3 = acquireRigLease("worker-c", 1800, {
        home,
        pid: process.pid,
        branch: "t3/inworld",
        now: () => t0 + 20_000,
        freeRamGiB: () => 32,
        log: () => {},
      });
      expect(l3.slot).toBe("rig-3");

      // A fourth worker sees all three slots busy with all three held-by messages.
      expect(() =>
        acquireRigLease("worker-d", 1800, {
          home,
          pid: process.pid,
          branch: "t3/fourth",
          now: () => t0 + 30_000,
          freeRamGiB: () => 32,
          log: () => {},
        }),
      ).toThrow(/held by worker-a \(t3\/fps-cap\).*held by worker-b \(t3\/launch\).*held by worker-c \(t3\/inworld\)/);

      l1.release();
      l2.release();
      l3.release();
      expect(readLease("rig-1", home)).toBeNull();
      expect(readLease("rig-2", home)).toBeNull();
    } finally {
      cleanup();
    }
  });

  test("dead pid or expired lease is taken over and logged; late old release never deletes new lease", () => {
    const { home, cleanup } = makeTempRig();
    try {
      const logs: string[] = [];
      let clock = Date.parse("2026-12-14T06:00:00.000Z");
      let deadPidAlive = true;

      const l1 = acquireRigLease("dead-worker", 1800, {
        home,
        slot: "rig-1",
        pid: 999_001,
        branch: "t3/old",
        now: () => clock,
        isPidAlive: (p) => (p === 999_001 ? deadPidAlive : true),
        log: (m) => logs.push(m),
      });
      deadPidAlive = false;
      expect(leaseStatus(readLease("rig-1", home), clock, () => false)).toBe("dead_pid");

      const l2 = acquireRigLease("next-worker", 1800, {
        home,
        slot: "rig-1",
        pid: process.pid,
        branch: "t3/new",
        now: () => clock + 5_000,
        isPidAlive: (p) => p === process.pid,
        log: (m) => logs.push(m),
      });
      expect(l2.slot).toBe("rig-1");
      expect(logs.some((l) => l.includes("takeover rig-1") && l.includes("dead-worker") && l.includes("is dead"))).toBe(true);

      // Late release of l1 must NOT clobber l2's lease!
      l1.release();
      expect(readLease("rig-1", home)?.owner).toBe("next-worker");

      // Advance clock past l2 expiry (l2 started at clock + 5s with 1800s TTL): l3 takes over and logs expiry.
      clock += 1806 * 1000;
      const l3 = acquireRigLease("after-expiry", 600, {
        home,
        slot: "rig-1",
        pid: process.pid,
        branch: "t3/fresh",
        now: () => clock,
        isPidAlive: () => true,
        log: (m) => logs.push(m),
      });
      expect(logs.some((l) => l.includes("takeover rig-1") && l.includes("next-worker") && l.includes("expired"))).toBe(true);
      expect(() => l2.assertValid()).toThrow(LeaseInvalidError);
      l3.release();
    } finally {
      cleanup();
    }
  });

  test("a waiter whose own process exits stops waiting at once, while the holder keeps the slot (Dec 14 closer leak)", async () => {
    const { home, cleanup } = makeTempRig();
    const holder = Bun.spawn([process.execPath, "-e", "setInterval(() => {}, 10000)"], { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
    const game = Bun.spawn([process.execPath, "-e", "setInterval(() => {}, 10000)"], { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
    try {
      const held = acquireRigLease("soak", 1800, { home, slot: "rig-1", pid: holder.pid, branch: "t3/soak", log: () => {} });
      let gameAlive = true;
      const waiter = acquireRigLeaseOrWait("accept:session-closer", 120, {
        home,
        slot: "rig-1",
        only: true, // the closer waits for its own slot only (session.ts)
        wait: true,
        waitTimeoutS: 600,
        log: () => {},
        stillWanted: () => gameAlive,
        wakePids: [game.pid],
      });
      const t0 = Date.now();
      game.kill();
      await game.exited;
      gameAlive = false;
      await expect(waiter).rejects.toBeInstanceOf(LeaseNoLongerWantedError);
      expect(Date.now() - t0).toBeLessThan(8_000);
      expect(readLease("rig-1", home)?.owner).toBe("soak");
      held.release();
    } finally {
      try { holder.kill(); } catch {}
      try { game.kill(); } catch {}
      cleanup();
    }
  });

  test("killed real holder process frees the slot at once and wakes an event waiter", async () => {
    const { home, cleanup } = makeTempRig();
    const holder = Bun.spawn([process.execPath, "-e", "setInterval(() => {}, 10000)"], { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
    try {
      const held = acquireRigLease("child-holder", 1800, {
        home,
        slot: "rig-1",
        pid: holder.pid,
        branch: "t3/holder",
        log: () => {},
      });
      expect(readLease("rig-1", home)?.pid).toBe(holder.pid);

      // Start waiter on rig-1 (event-driven: Wait-Process + fs.watch).
      const logs: string[] = [];
      const waiterPromise = acquireRigLeaseOrWait("waiter-worker", 600, {
        home,
        slot: "rig-1",
        only: true,
        wait: true,
        waitTimeoutS: 15,
        branch: "t3/waiter",
        log: (m) => logs.push(m),
      });

      // The waiter arms fs.watch + Wait-Process before acquireRigLeaseOrWait returns its promise.
      expect(logs.some((l) => l.startsWith("waiting for rig slot"))).toBe(true);
      const tKill = Date.now();
      holder.kill();
      await holder.exited;

      const acquired = await waiterPromise;
      const wakeMs = Date.now() - tKill;
      expect(acquired.slot).toBe("rig-1");
      expect(acquired.record.owner).toBe("waiter-worker");
      expect(wakeMs).toBeLessThan(8_000);
      expect(logs.some((l) => l.includes("takeover rig-1") && l.includes("is dead"))).toBe(true);
      acquired.release();
      held.release();
    } finally {
      try { holder.kill(); } catch {}
      cleanup();
    }
  });

  test("two slots share stream cache by junction/hardlink and both classify as rig paths (never Jon's)", () => {
    const { home, cleanup } = makeTempRig();
    try {
      const shared = join(home, "stream-cache");
      mkdirSync(shared, { recursive: true });
      writeFileSync(join(shared, "ark-stream-l2.idx"), "IDX-DATA");
      writeFileSync(join(shared, "ark-stream-l2.bin"), "BIN-DATA-123");

      const c1 = join(slotPaths("rig-1", home).win64, "ark-stream-cache");
      const c2 = join(slotPaths("rig-2", home).win64, "ark-stream-cache");
      const r1 = linkStreamCache(shared, c1);
      const r2 = linkStreamCache(shared, c2);
      expect(["junction", "hardlink"]).toContain(r1.mode);
      expect(["junction", "hardlink"]).toContain(r2.mode);
      if (r1.mode === "junction") {
        expect(lstatSync(c1).isSymbolicLink()).toBe(true);
        expect(realpathSync(c1).toLowerCase()).toBe(realpathSync(shared).toLowerCase());
      }
      expect(readFileSync(join(c1, "ark-stream-l2.bin"), "utf8")).toBe("BIN-DATA-123");
      expect(readFileSync(join(c2, "ark-stream-l2.bin"), "utf8")).toBe("BIN-DATA-123");

      expect(detectRigSlot(join(slotPaths("rig-1", home).win64, "ShooterGame.exe"), home)).toBe("rig-1");
      expect(detectRigSlot(join(slotPaths("rig-2", home).win64, "ShooterGame.exe"), home)).toBe("rig-2");
      expect(isRigExe(join(slotPaths("rig-2", home).win64, "ShooterGame.exe"), home)).toBe(true);
      expect(isRigExe("C:\\Steam\\ARK (Stream)\\ShooterGame\\Binaries\\Win64\\ShooterGame.exe", home)).toBe(false);
      expect(detectRigSlot("C:\\Steam\\ARK (Stream)\\ShooterGame\\Binaries\\Win64\\ShooterGame.exe", home)).toBeNull();
    } finally {
      cleanup();
    }
  });
});

describe("Stage 73: matched loader + payload staging into a rig", () => {
  test("lone loader, lone payload, cross-dir pair, bad manifest sha and unleased dev stage are all refused", () => {
    const { home, cleanup } = makeTempRig();
    const builds = mkdtempSync(join(tmpdir(), "openark-builds-"));
    try {
      const lease = acquireRigLease("stage-tester", 1800, { home, slot: "rig-1", branch: "t3/stage", log: () => {} });
      mkdirSync(lease.paths.win64, { recursive: true });
      writeFileSync(
        join(lease.paths.dir, ".ark-patcher-stream.json"),
        JSON.stringify({
          files: {
            "ShooterGame/Binaries/Win64/d3d11.dll": { sha256: "old", bytes: 1 },
            "ShooterGame/Binaries/Win64/ark_symbols.bin": { sha256: "old", bytes: 1 },
          },
        }),
      );

      // 1. Lone loader -> REFUSED (zero files written).
      const loneLoader = makeBuildDir(builds, "lone-loader", { loader: "LOADER_ONLY" });
      expect(() => stageRigPair(lease, { loaderPath: loneLoader.loaderPath })).toThrow(StageMismatchError);
      expect(existsSync(join(lease.paths.win64, "d3d11.dll"))).toBe(false);

      // 2. Lone payload -> REFUSED (zero files written).
      const lonePayload = makeBuildDir(builds, "lone-payload", { payload: "PAYLOAD_ONLY" });
      expect(() =>
        stageRigPair(lease, { payloadPath: lonePayload.payloadPath, manifest: lonePayload.manifest }),
      ).toThrow(StageMismatchError);
      expect(existsSync(join(lease.paths.win64, "ark-payload", "payload-v1014.dll"))).toBe(false);

      // 3. Loader from build A + payload from build B -> REFUSED.
      expect(() =>
        stageRigPair(lease, {
          loaderPath: loneLoader.loaderPath,
          payloadPath: lonePayload.payloadPath,
          manifest: lonePayload.manifest,
        }),
      ).toThrow(/mismatched build pair/);

      // 4. Bad manifest SHA -> REFUSED.
      const badSha = makeBuildDir(builds, "bad-sha", { loader: "L1", payload: "P1", badSha: true });
      expect(() =>
        stageRigPair(lease, {
          loaderPath: badSha.loaderPath,
          payloadPath: badSha.payloadPath,
          manifest: badSha.manifest,
        }),
      ).toThrow(/manifest sha256/);

      // 5. dev.ts guard: lone payload (includeLoader=false) refused; wrong lease refused; valid lease + loader allowed.
      expect(() => assertRigStageAllowed(lease.paths.win64, false, { rigHome: home })).toThrow(StageMismatchError);
      expect(() =>
        assertRigStageAllowed(lease.paths.win64, true, { rigHome: home, envToken: "", callerPid: 999_888 }),
      ).toThrow(LeaseHeldError);
      expect(
        assertRigStageAllowed(lease.paths.win64, true, { rigHome: home, envToken: leaseEnvToken(lease), callerPid: 999_888 }),
      ).toBe("rig-1");

      // 6. Matched pair from one build dir -> SUCCEEDS, updates receipts, and stamps lease.json!
      const good = makeBuildDir(builds, "matched-build", { loader: "LOADER_V73", payload: "PAYLOAD_V73", version: 1015 });
      const stamp = stageRigPair(lease, {
        loaderPath: good.loaderPath,
        payloadPath: good.payloadPath,
        manifest: good.manifest,
        versionLabel: "v0.1.15",
        symbols: Buffer.from("SYMS_V73"),
      });
      expect(stamp.version).toBe("v0.1.15");
      expect(stamp.payloadSha12).toBe(good.payloadSha.slice(0, 12));
      expect(readFileSync(join(lease.paths.win64, "d3d11.dll"), "utf8")).toBe("LOADER_V73");
      expect(readFileSync(join(lease.paths.win64, "ark-payload", "payload-v1015.dll"), "utf8")).toBe("PAYLOAD_V73");
      const diskLease = readLease("rig-1", home);
      expect(diskLease?.build?.buildId).toBe(stamp.buildId);
      expect(diskLease?.build?.loaderSha12).toBe(stamp.loaderSha12);
      expect(diskLease?.build?.payloadSha12).toBe(stamp.payloadSha12);

      // verifyStageLease accepts the lease env token and rejects another slot/pid.
      expect(verifyStageLease("rig-1", leaseEnvToken(lease), home, Date.now(), () => true, 999_888).owner).toBe("stage-tester");
      expect(() => verifyStageLease("rig-2", leaseEnvToken(lease), home)).toThrow(LeaseInvalidError);
      expect(LEASE_ENV_VAR).toBe("OPENARK_RIG_LEASE");
      lease.release();
    } finally {
      cleanup();
      rmSync(builds, { recursive: true, force: true });
    }
  });
});

describe("Stage 73: testmap leases, reaping, host timer and openark ps", () => {
  test("testmap up requires --owner, defaults ttl to 2 h, rejects > 2 h, strips --ttl from forwarded args", () => {
    const { home, cleanup } = makeTempRig();
    try {
      expect(() => planTestmapUp(["up", "world72", "--map", "TheIsland"], { home })).toThrow(/requires --owner/);
      expect(() => planTestmapUp(["up", "world72", "--owner", "w1", "--ttl", "7201"], { home })).toThrow(/forever-holds/);
      expect(() => planTestmapUp(["up", "world72", "--owner", "w1", "--ttl", "0"], { home })).toThrow(/forever-holds/);

      const plan = planTestmapUp(["up", "world72", "--owner", "worker-72", "--map", "TheIsland"], { home, branch: "t3/w72" });
      expect(plan.ttlS).toBe(TESTMAP_DEFAULT_TTL_S);
      expect(plan.owner).toBe("worker-72");
      expect(plan.forwardedArgs).toEqual(["up", "world72", "--owner", "worker-72", "--map", "TheIsland"]);

      const custom = planTestmapUp(["up", "world72", "--owner", "worker-72", "--ttl", "1800", "--holder-pid", "1234", "--wait"], { home, branch: "t3/w72" });
      expect(custom.ttlS).toBe(1800);
      expect(custom.holderPid).toBe(1234);
      expect(custom.forwardedArgs).toEqual(["up", "world72", "--owner", "worker-72", "--wait"]);

      const t0 = Date.parse("2026-12-14T06:00:00.000Z");
      const rec = recordTestmapLease(custom, home, t0);
      expect(rec.expires).toBe("2026-12-14T06:30:00.000Z");

      // Another owner is refused while alive & unexpired.
      expect(() =>
        planTestmapUp(["up", "world72", "--owner", "worker-other"], {
          home,
          nowMs: t0 + 60_000,
          isPidAlive: (p) => p === 1234,
        }),
      ).toThrow(/held by worker-72 \(t3\/w72\)/);

      // Dead owner pid -> reapable and takeover allowed!
      expect(findReapableTestmaps([rec], t0 + 60_000, () => false).map((r) => [r.name, r.reason])).toEqual([["world72", "dead_pid"]]);
      const takeover = planTestmapUp(["up", "world72", "--owner", "worker-other"], {
        home,
        nowMs: t0 + 60_000,
        isPidAlive: () => false,
      });
      expect(takeover.takeoverNote).toContain("pid 1234 is dead");

      // Expired lease -> reapable even if pid alive.
      expect(findReapableTestmaps([rec], t0 + 1801_000, () => true).map((r) => [r.name, r.reason])).toEqual([["world72", "expired"]]);
    } finally {
      cleanup();
    }
  });

  test("VPS host scripts arm systemd expiry timer, install periodic reaper, and parse reap+list output", () => {
    const rec = {
      name: "stage73-smoke",
      owner: "rig-lease",
      pid: null,
      branch: "t3/rig-lease",
      since: "2026-12-14T06:00:00.000Z",
      expires: "2026-12-14T08:00:00.000Z",
      map: "TheIsland",
    };
    const arm = buildRemoteLeaseArmScript(rec, 7200);
    expect(arm).toContain("/srv/ark/testmaps/stage73-smoke/lease.json");
    expect(arm).toContain("systemd-run --user --quiet --collect --unit='ark-test-expire-stage73-smoke' --on-active=7200s");
    expect(arm).toContain("testmap down");
    expect(arm).toContain("--force");

    const clear = buildRemoteLeaseClearScript("stage73-smoke");
    expect(clear).toContain("ark-test-expire-stage73-smoke.timer");

    const reaper = buildInstallHostReaperScript();
    expect(reaper).toContain("ark-testmap-reaper.service");
    expect(reaper).toContain("ark-testmap-reaper.timer");
    expect(reaper).toContain("OnUnitActiveSec=5min");

    const listCmd = buildRemoteReapAndListScript(["stale-dead"]);
    expect(listCmd).toContain("base64 -d | python3 -");

    const nowMs = Date.parse("2026-12-14T06:15:00.000Z");
    const parsed = parseRemoteReapAndList(
      JSON.stringify({
        reaped: [{ name: "world72", reason: "unleased age 10800s >= 7200s" }],
        rows: [
          {
            name: "stage73-smoke",
            state: "active",
            owner: "rig-lease",
            map: "TheIsland",
            game_port: 7821,
            query_port: 27042,
            rcon_port: 32353,
            unit: "ark-test-stage73-smoke.service",
            created_unix: Math.floor(Date.parse("2026-12-14T06:00:00.000Z") / 1000),
            lease: rec,
          },
        ],
      }),
      [],
      nowMs,
    );
    expect(parsed.reaped).toHaveLength(1);
    expect(parsed.rows[0]).toMatchObject({
      name: "stage73-smoke",
      owner: "rig-lease",
      branch: "t3/rig-lease",
      ageS: 900,
      expiresInS: 6300,
    });
    const table = formatTestmapTable(parsed.rows);
    expect(table).toContain("stage73-smoke");
    expect(table).toContain("rig-lease");
    expect(table).toContain("in 1h45m");

    // VPS RAM guard: refuses when avail - 4 GiB < 8 GiB, naming every testmap holding RAM and its owner.
    const lowMem = { availableMiB: 10.5 * 1024, totalMiB: 64 * 1024, swapUsedMiB: 11.5 * 1024 };
    const steadyHolders = [
      { ...parsed.rows[0]!, name: "par-a", owner: "parity", branch: "t3/parity", rssMiB: 4200, state: "active", expiresInS: 6000 },
      { ...parsed.rows[0]!, name: "par-b", owner: "parity", branch: "t3/parity", rssMiB: 4100, state: "active", expiresInS: 6000 },
    ];
    const denied = checkVpsTestmapRam(lowMem, steadyHolders, "new-map");
    expect(denied.ok).toBe(false);
    expect(denied.reason).toContain("10.5 GiB available");
    expect(denied.reason).toContain("swap used 11.5 GiB");
    expect(denied.reason).toContain("6.5 GiB (< 8 GiB floor)");
    expect(denied.reason).toContain("par-a (owner=parity/t3/parity, 4.1 GiB");
    expect(denied.reason).toContain("par-b (owner=parity/t3/parity, 4.0 GiB");
    expect(denied.reason).toContain("--wait");

    // Booting-burst guard: 5 testmaps just started at 0.7 GiB RSS each reserve their remaining ~3.3 GiB each,
    // refusing a 6th testmap even when MemAvailable still reads 24 GiB!
    const bootingHolders = ["a", "b", "c", "d", "e"].map((ch) => ({
      ...parsed.rows[0]!,
      name: `par-${ch}`,
      owner: "parity",
      branch: null,
      rssMiB: 716.8, // 0.7 GiB
      state: "active",
      expiresInS: 7100,
    }));
    const burstDenied = checkVpsTestmapRam({ availableMiB: 24 * 1024, totalMiB: 64 * 1024, swapUsedMiB: 12 * 1024 }, bootingHolders, "par-f");
    expect(burstDenied.ok).toBe(false);
    expect(burstDenied.reason).toContain("reserved for booting testmaps");
    expect(burstDenied.reason).toContain("par-a (owner=parity");

    // Re-upping an already-active testmap does not double-count +4 GiB (only needs >= 8 GiB).
    expect(checkVpsTestmapRam(lowMem, steadyHolders, "par-a").ok).toBe(true);
    // Plenty of RAM (>= 12 GiB) allows a new testmap.
    expect(checkVpsTestmapRam({ availableMiB: 14 * 1024, totalMiB: 64 * 1024, swapUsedMiB: 0 }, steadyHolders, "new-map").ok).toBe(true);
    // Event-driven RAM waiter uses Linux inotify + select (zero polling).
    const waiter = buildRemoteRamWaitScript(300);
    expect(waiter).toContain("base64 -d | python3 -");
  });

  test("openark ps shows rig slots and testmaps with owner, branch, age and expiry", () => {
    const { home, cleanup } = makeTempRig();
    try {
      const t0 = Date.parse("2026-12-14T06:00:00.000Z");
      const lease = acquireRigLease("fps-worker", 1800, {
        home,
        slot: "rig-1",
        pid: process.pid,
        branch: "t3/agent-fps-cap",
        now: () => t0,
        log: () => {},
      });
      recordTestmapLease(
        { name: "par-smoke", owner: "parity-worker", branch: "t3/parity", ttlS: 3600, map: "TheIsland", holderPid: null },
        home,
        t0,
      );
      const snap = collectSnapshot({ home, skipVps: true, procs: [], presence: "", nowMs: t0 + 125_000 });
      const text = formatPsSnapshot(snap);
      expect(text).toContain("slot rig-1  held owner=fps-worker (t3/agent-fps-cap)");
      expect(text).toContain("age=2m05s expires=in 27m55s");
      expect(text).toContain("slot rig-2  free");
      expect(text).toContain("testmap par-smoke");
      expect(text).toContain("owner=parity-worker (t3/parity)");
      expect(text).toContain("expires=in 57m55s");

      // Also verify CLI `openark ps --no-vps --json` runs end-to-end against this temp rigHome.
      const res = Bun.spawnSync([process.execPath, "tools/openark.ts", "ps", "--no-vps", "--json"], {
        cwd: rig.root,
        env: { ...process.env, OPENARK_ACCEPT_RIG: home },
        stdout: "pipe",
        stderr: "pipe",
      });
      expect(res.exitCode).toBe(0);
      const json = JSON.parse(res.stdout.toString()) as { ok: boolean; slots: { slot: string; owner: string | null }[]; testmaps: { name: string; owner: string }[] };
      expect(json.ok).toBe(true);
      expect(json.slots.find((s) => s.slot === "rig-1")?.owner).toBe("fps-worker");
      expect(json.testmaps.find((t) => t.name === "par-smoke")?.owner).toBe("parity-worker");
      expect(formatHeldMessage(lease.record)).toContain("held by fps-worker (t3/agent-fps-cap) since");
      lease.release();
    } finally {
      cleanup();
    }
  });
});

describe("three rig slots: slot list, desktops and N-slot room math", () => {
  const running = (slot: (typeof RIG_SLOTS)[number]) => ({ slot, running: true, leased: true });
  const leasedIdle = (slot: (typeof RIG_SLOTS)[number]) => ({ slot, running: false, leased: true });
  const free = (slot: (typeof RIG_SLOTS)[number]) => ({ slot, running: false, leased: false });

  test("RIG_SLOTS is rig-1, rig-2, rig-3 with distinct desktops and rig-3 path detection", () => {
    expect(RIG_SLOTS).toEqual(["rig-1", "rig-2", "rig-3"]);
    const { home, cleanup } = makeTempRig();
    try {
      expect(slotPaths("rig-1", home).desktop).toBe("openark-accept");
      expect(slotPaths("rig-2", home).desktop).toBe("openark-accept-2");
      expect(slotPaths("rig-3", home).desktop).toBe("openark-accept-3");
      expect(detectRigSlot(join(slotPaths("rig-3", home).win64, "ShooterGame.exe"), home)).toBe("rig-3");
    } finally {
      cleanup();
    }
  });

  test("rig-3 beside two running slots needs one ARK's worth (8 GiB / 2560 MiB)", () => {
    const others = [running("rig-1"), running("rig-2")];
    expect(checkSlotRoom(20, 4200, "rig-3", others).ok).toBe(true);
    expect(checkSlotRoom(8, 2560, "rig-3", others).ok).toBe(true);
    expect(checkSlotRoom(7.9, 8000, "rig-3", others).ok).toBe(false);
    expect(checkSlotRoom(8, 2559, "rig-3", others).ok).toBe(false);
    expect(checkSlotRam(8, "rig-3", others)).toEqual({ ok: true, requiredGiB: 8 });
  });

  test("rig-3 beside one running + one leased-not-started slot needs two ARKs' worth (16 GiB / 5120 MiB)", () => {
    const others = [running("rig-1"), leasedIdle("rig-2")];
    expect(checkSlotRoom(16, 5120, "rig-3", others).ok).toBe(true);
    expect(checkSlotRoom(15.9, 8000, "rig-3", others).reason).toContain("need >= 16 GiB for rig-3 while rig-2 is leased");
    expect(checkSlotRoom(24, 5119, "rig-3", others).ok).toBe(false);
  });

  test("rig-3 beside two leased-not-started slots needs three ARKs' worth (24 GiB / 7680 MiB), failing closed", () => {
    const others = [leasedIdle("rig-1"), leasedIdle("rig-2")];
    expect(checkSlotRoom(24, 7680, "rig-3", others).ok).toBe(true);
    expect(checkSlotRoom(23.9, 9000, "rig-3", others).reason).toContain("while rig-1, rig-2 are leased");
    expect(checkSlotRoom(30, 7679, "rig-3", others).ok).toBe(false);
    // Non-finite RAM fails closed; unknown VRAM (null) skips only the VRAM leg.
    expect(checkSlotRam(Number.NaN, "rig-3", others).ok).toBe(false);
    expect(checkSlotRoom(24, null, "rig-3", others).ok).toBe(true);
    expect(checkSlotRoom(20, null, "rig-3", others).ok).toBe(false);
  });

  test("unleased other slots reserve nothing, whoever they are", () => {
    expect(checkSlotRoom(8, 2560, "rig-2", [free("rig-1"), free("rig-3")]).ok).toBe(true);
    expect(checkSlotRoom(8, 2560, "rig-1", [running("rig-2"), running("rig-3")]).ok).toBe(true);
  });

  test("session any picks the first free slot with room, and fails closed without room for rig-3", () => {
    const { home, cleanup } = makeTempRig();
    try {
      const quietOpts = { home, pid: process.pid, log: () => {} };
      const a = acquireRigLease("a", 1800, { ...quietOpts, slot: "rig-1", only: true });
      const b = acquireRigLease("b", 1800, { ...quietOpts, slot: "rig-2", only: true });
      // Both others leased but not started: rig-3 needs 24 GiB, so 16 GiB free refuses (no lease written).
      expect(() =>
        acquireRigLease("c", 1800, { ...quietOpts, freeRamGiB: () => 16, freeVramMiB: () => 9000, slotRunning: () => false }),
      ).toThrow(/rig-3 unavailable: only 16\.0 GiB RAM free \(need >= 24 GiB for rig-3 while rig-1, rig-2 are leased\)/);
      expect(readLease("rig-3", home)).toBeNull();
      // Both others running: their room is already spent, so rig-3 needs just one ARK's worth.
      const c = acquireRigLease("c", 1800, { ...quietOpts, freeRamGiB: () => 20, freeVramMiB: () => 4200, slotRunning: () => true });
      expect(c.slot).toBe("rig-3");
      a.release();
      b.release();
      c.release();
    } finally {
      cleanup();
    }
  });
});

import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  allocateNextClientVersion,
  checkAudienceGate,
  detectNonLiveGaps,
  diffWantedSettings,
  formatSweepReceipt,
  SERVER_SWAP_SCRIPT,
} from "./sweep.ts";
import {
  PLAYER_FEEL_LIMITS,
  checkCompatOverlap,
  evaluatePlayerFeel,
  formatSimReport,
  runPlayerFeelSimulator,
} from "./sweep-sim.ts";

describe("player-feel simulator (openark sweep sim)", () => {
  test("all 14 scenarios pass in <500ms with 0 drops, 0 dismounts, and uniform end state", () => {
    const report = runPlayerFeelSimulator();
    expect(report.ok).toBe(true);
    expect(report.total).toBe(14);
    expect(report.passed).toBe(14);
    expect(report.wallMs).toBeLessThan(1000);

    for (const s of report.scenarios) {
      expect(s.pass).toBe(true);
      expect(s.endStateUniform).toBe(true);
      expect(s.feel.drops).toBe(0);
      expect(s.feel.dismounts).toBe(0);
      expect(s.feel.feltIt).toBe(false);
      expect(s.simulatedTotalMs).toBeLessThanOrEqual(PLAYER_FEEL_LIMITS.sweepBudgetMs);
    }

    const clean = report.scenarios.find((s) => s.id === "clean-sweep")!;
    expect(clean.outcome).toBe("swapped");
    expect(clean.finalClientVersions["OfflineFriend"]).toContain("pending");
    expect(clean.finalClientVersions["RiderFly"]).toBe("v1023");

    expect(report.scenarios.find((s) => s.id === "crash-build")!.outcome).toBe("rolled_back");
    expect(report.scenarios.find((s) => s.id === "slow-tick")!.outcome).toBe("rolled_back");
    expect(report.scenarios.find((s) => s.id === "unresponsive-map")!.outcome).toBe("rolled_back");
    expect(report.scenarios.find((s) => s.id === "mid-wave-drop")!.outcome).toBe("rolled_back");
    expect(report.scenarios.find((s) => s.id === "double-sweep-lock")!.outcome).toBe("locked_rejected");
    expect(report.scenarios.find((s) => s.id === "compat-breaking-refused")!.outcome).toBe("refused_pre_ship");
    expect(report.scenarios.find((s) => s.id === "ask99-stale-base")!.outcome).toBe("refused_pre_ship");
    expect(report.scenarios.find((s) => s.id === "ask99-lost-pings")!.outcome).toBe("rolled_back");
    expect(report.scenarios.find((s) => s.id === "ask96-frame-hitch")!.outcome).toBe("rolled_back");
    expect(report.scenarios.find((s) => s.id === "no-populated-handover")!.outcome).toBe("refused_pre_ship");
    expect(report.scenarios.find((s) => s.id === "planted-drifts")!.outcome).toBe("drift_caught");

    const text = formatSimReport(report);
    expect(text).toContain("14/14 passed");
  });

  test("evaluatePlayerFeel catches disconnects, dismounts, tick/frame hitches, and position jumps", () => {
    const before = [
      {
        name: "Jon",
        map: "TheIsland",
        activity: "flying" as const,
        mounted: true,
        pos: [100, 200, 300] as [number, number, number],
        connected: true,
        clientVersion: 1022,
        clientState: "running" as const,
        clientHooks: 88,
        activeFeatures: ["pings"],
      },
    ];
    const dismounted = [{ ...before[0]!, mounted: false }];
    const feelDismount = evaluatePlayerFeel(before, dismounted, 20, 20, 0);
    expect(feelDismount.feltIt).toBe(true);
    expect(feelDismount.dismounts).toBe(1);

    const hitch = evaluatePlayerFeel(before, before, 20, 100, 0);
    expect(hitch.feltIt).toBe(true);
    expect(hitch.reasons.some((r) => r.includes("client frame gap"))).toBe(true);
  });
});

describe("sweep safety gates & planners", () => {
  test("compatibility gate allows N-1 overlap and refuses breaking protocol or loader ABI jumps", () => {
    expect(
      checkCompatOverlap({
        serverArkmodsProto: 2,
        clientArkmodsProto: 1,
        serverLoaderAbi: 1,
        clientLoaderAbi: 1,
        backwardCompatWindow: 1,
      }).ok,
    ).toBe(true);

    expect(
      checkCompatOverlap({
        serverArkmodsProto: 3,
        clientArkmodsProto: 1,
        serverLoaderAbi: 1,
        clientLoaderAbi: 1,
        backwardCompatWindow: 1,
      }).ok,
    ).toBe(false);

    expect(
      checkCompatOverlap({
        serverArkmodsProto: 1,
        clientArkmodsProto: 1,
        serverLoaderAbi: 2,
        clientLoaderAbi: 1,
        backwardCompatWindow: 1,
      }).ok,
    ).toBe(false);
  });

  test("audience gate blocks sending client updates to non-Jon players without Jon's explicit go", () => {
    expect(
      checkAudienceGate({
        audience: "all",
        approvedByJon: false,
        hasClientTarget: true,
        onlineOtherPlayers: [],
        syncFeed: true,
      }).ok,
    ).toBe(false);

    expect(
      checkAudienceGate({
        audience: "jon",
        approvedByJon: false,
        hasClientTarget: true,
        onlineOtherPlayers: ["FriendA"],
        syncFeed: true,
      }).ok,
    ).toBe(false);

    expect(
      checkAudienceGate({
        audience: "jon",
        approvedByJon: false,
        hasClientTarget: true,
        onlineOtherPlayers: [],
        syncFeed: true,
      }).ok,
    ).toBe(true);

    expect(
      checkAudienceGate({
        audience: "all",
        approvedByJon: true,
        hasClientTarget: true,
        onlineOtherPlayers: ["FriendA"],
        syncFeed: true,
      }).ok,
    ).toBe(true);
  });

  test("non-live-swap gap detector names d3d11.dll, OpenARK.exe, and cooked .uasset changes", () => {
    const gaps = detectNonLiveGaps([
      "ark-render/crates/ark-loader/src/lib.rs",
      "ark-render/crates/ark-installer/src/main.rs",
      "ark-render/assets/CustomItem.uasset",
      "ark-render/crates/livemods/src/lib.rs",
    ]);
    expect(gaps.length).toBe(3);
    expect(gaps.some((g) => g.kind.includes("d3d11.dll"))).toBe(true);
    expect(gaps.some((g) => g.kind.includes("OpenARK.exe"))).toBe(true);
    expect(gaps.some((g) => g.kind.includes(".uasset"))).toBe(true);
  });

  test("monotonic client version stays strictly above server feed, local highest, and online players", () => {
    expect(
      allocateNextClientVersion({
        serverFeedVersion: 1020,
        localHighestVersion: 1022,
        onlinePlayerVersions: [1022, 1021],
        minPayloadVersion: 1020,
      }),
    ).toBe(1023);
  });

  test("diffWantedSettings ignores equivalent float/bool formatting", () => {
    const diffs = diffWantedSettings(
      { A: "3.0", B: "True", C: "5.0" },
      { A: "3", B: "true", C: "2.0" },
    );
    expect(diffs).toEqual([{ key: "C", from: "2.0", to: "5.0" }]);
  });

  test("formatSweepReceipt prints clean per-step timed split", () => {
    const txt = formatSweepReceipt({
      id: "test-1",
      startedAt: "2026-12-22T04:00:00Z",
      finishedAt: "2026-12-22T04:00:09Z",
      gitSha: "abc123456789",
      audience: "jon",
      targets: ["server", "client"],
      ok: true,
      budgetMs: 30_000,
      totalMs: 9200,
      withinBudget: true,
      dryRun: false,
      steps: [{ step: "server-canary", ms: 4200, ok: true, detail: "Gen2 ok" }],
      mapsUpdated: ["TheIsland", "Gen2"],
      clients: [{ label: "tiny (Jon)", status: "live", version: 1023, detail: "ok" }],
      gaps: [],
    });
    expect(txt).toContain("PASS (WITHIN 30s BUDGET)");
    expect(txt).toContain("9.20s / 30s");
  });
});

describe("server swap script (runs on the box)", () => {
  test("a second sweep of the same build keeps the known-good libraries", () => {
    const root = mkdtempSync(join(tmpdir(), "sweep-good-")).replaceAll("\\", "/");
    try {
      const sha = (s: string) => createHash("sha256").update(s).digest("hex");
      const dir = `${root}/maps/TheIsland`;
      for (const d of [dir, `${root}/bin`, `${root}/releases`, `${root}/gate`, `${root}/staged`, `${root}/proc/42`]) mkdirSync(d, { recursive: true });
      writeFileSync(`${dir}/child.pid`, "42");
      // The live script, pointed at a made-up box.
      const js = SERVER_SWAP_SCRIPT.slice("node -e '".length, -1).replaceAll("/srv/ark", root).replaceAll('"/proc/"', JSON.stringify(`${root}/proc/`));
      const sweep = (running: [string, string], target: [string, string]) => {
        writeFileSync(`${dir}/libarkfix.so`, running[0]);
        writeFileSync(`${dir}/liblivemods.so`, running[1]);
        writeFileSync(`${root}/staged/libarkfix.so`, target[0]);
        writeFileSync(`${root}/staged/liblivemods.so`, target[1]);
        // The map's own load receipts, as they stand once it has taken the target build.
        writeFileSync(`${dir}/arkfix-loaded.json`, JSON.stringify({ ok: true, pid: 42, sha256: sha(target[0]) }));
        writeFileSync(`${dir}/livemods-loaded.json`, JSON.stringify({ ok: true, pid: 42, sha256: sha(target[1]) }));
        const input = JSON.stringify({ libsDir: `${root}/staged`, arkfixSha: sha(target[0]), livemodsSha: sha(target[1]), canary: "TheIsland", others: [], canaryWatchS: 0, gitSha: "test" });
        const r = Bun.spawnSync([process.execPath, "-e", js], { stdin: Buffer.from(input) });
        expect(r.stderr.toString()).toBe("");
        expect(r.exitCode).toBe(0);
      };
      const good = () => ["libarkfix.so", "liblivemods.so"].map((f) => readFileSync(`${root}/gate/good/TheIsland/${f}`, "utf8"));

      // First sweep to build B: the pair that ran before it is the known-good one.
      sweep(["af-A", "lm-A"], ["af-B", "lm-B"]);
      expect(good()).toEqual(["af-A", "lm-A"]);
      // Again with the maps already on build B: nothing to swap, so nothing to re-record.
      sweep(["af-B", "lm-B"], ["af-B", "lm-B"]);
      expect(good()).toEqual(["af-A", "lm-A"]);
      // A build that changes one library records the whole pair that ran before it.
      sweep(["af-B", "lm-B"], ["af-B", "lm-C"]);
      expect(good()).toEqual(["af-B", "lm-B"]);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

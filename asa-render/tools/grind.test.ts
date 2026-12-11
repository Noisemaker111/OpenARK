// grind.test.ts — Offline unit + CLI dry-run tests for tools/grind.ts (schema, ledger dedup, diff math, tier plans, worst-cell ranking).
import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  aggregateGpuPasses,
  analyzeGpuProbe,
  ALL_BIOME_SCENARIOS,
  appendLedgerRecords,
  BIOME_MAP_PROFILES,
  buildAbGrindPlan,
  buildAtlasExtremeRegimes,
  buildBiomeScenarios,
  buildBiomeVerificationPlan,
  buildClientRecordFromJsonl,
  buildClientTierPlan,
  buildMatrixReport,
  buildServerRecordFromBenchSummary,
  buildServerRconScenario,
  buildServerTierPlan,
  computeAbPairedComparison,
  computeRecordDiff,
  countServerTickStallsFromLog,
  DEFAULT_BIOME_INVARIANTS,
  evaluateBiomeInvariants,
  evaluateCellGaps,
  evaluatePreLaunchLocks,
  evaluateAbSafetyGates,
  expandTiers,
  formatMatrixReport,
  formatOptOverrideEnv,
  isInWorldWindow,
  loadLedger,
  loadWorldAtlas,
  matchCommitForTimestamp,
  OPT_OVERRIDE_ENV_FILENAME,
  parseGrindArgs,
  parseRemoteProofRecords,
  PAYLOAD_RELOAD_TRIGGER_FILENAME,
  resolveHiddenExecCommand,
  scanSqliteLockFiles,
  triggerClientHotReload,
  validateGrindRecord,
  validateSaveDirName,
  verifyServerActiveLoad,
  CELL_TARGETS,
  REPO_ROOT,
  type GrindRecord,
} from "./grind";
import { evaluateParityGate } from "./parity-oracle";
import { DEFAULT_JON_PLAYER_ID } from "./play";
import { evaluateGpuAccess, type GpuBrokerStatus } from "../client-seed/launch-mp-thin";

const tmpDirs: string[] = [];
function makeTmpDir(): string {
  const d = mkdtempSync(path.join(os.tmpdir(), "asa-grind-test-"));
  tmpDirs.push(d);
  return d;
}

afterEach(() => {
  while (tmpDirs.length > 0) {
    const d = tmpDirs.pop()!;
    try {
      rmSync(d, { recursive: true, force: true });
    } catch {}
  }
});

function sampleClientRecord(overrides: Partial<GrindRecord> = {}): GrindRecord {
  return {
    ts: "2026-12-09T18:00:00.000Z",
    commit: "58657c2",
    side: "client",
    tier: "idle",
    tag: "sample-client",
    source: ".runs/client-proof/sample.jsonl",
    gpu: { ms: 16.29, vramMb: 5642.1, vramBudgetMb: 7116.2, spillMb: 274.3 },
    ram: { wsMb: 4754.1, privMb: 10363.0, peakWsMb: 5035.3 },
    cpu: { pct: 17.91, cores: 4.3, gtMs: 8.03, rtMs: 3.98, rhiMs: 3.31 },
    fps: { mean: 57.13, p50Ms: 17.53, p95Ms: 18.86, low1Pct: 48.08, maxMs: 22.1, hitches25: 0, stalls: null },
    latency: {
      frameP50Ms: 17.53,
      streamP50Us: null,
      streamP95Us: null,
      streamMbS: null,
      wanRttMs: null,
      saveWorldMs: null,
      rconMs: null,
    },
    ...overrides,
  };
}

function sampleServerRecord(overrides: Partial<GrindRecord> = {}): GrindRecord {
  return {
    ts: "2026-12-09T16:03:00.000Z",
    commit: "b69d927",
    side: "server",
    tier: "idle",
    tag: "wave9-warm",
    source: ".runs/bench/2026-12-09T16-03-06-775Z/summary.json",
    gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
    ram: { wsMb: 1305.6, privMb: 1244.2, peakWsMb: 1353.7 },
    cpu: { pct: 4.37, cores: 0.044, gtMs: null, rtMs: null, rhiMs: null },
    fps: { mean: 29.91, p50Ms: 33.43, p95Ms: 33.63, low1Pct: null, maxMs: 33.63, hitches25: null, stalls: 0 },
    latency: {
      frameP50Ms: 33.43,
      streamP50Us: null,
      streamP95Us: null,
      streamMbS: null,
      wanRttMs: null,
      saveWorldMs: 14.5,
      rconMs: 2.25,
    },
    ...overrides,
  };
}

describe("schema validation & ledger I/O", () => {
  test("validates well-formed client and server records including gpu.passes", () => {
    const c = sampleClientRecord({
      gpu: {
        ms: 14.2,
        vramMb: 4200,
        vramBudgetMb: 7100,
        spillMb: 200,
        passes: { active: true, frames: 300, baseNaniteMs: 4.1, shadowsMs: 2.8, cloudsMs: 1.9 },
      },
    });
    expect(validateGrindRecord(c).ok).toBe(true);
    expect(validateGrindRecord(sampleServerRecord()).ok).toBe(true);
  });

  test("rejects malformed records (bad side, tier, NaN, missing section)", () => {
    expect(validateGrindRecord(null).ok).toBe(false);
    expect(validateGrindRecord({ ...sampleClientRecord(), side: "gpu" }).ok).toBe(false);
    expect(validateGrindRecord({ ...sampleClientRecord(), tier: "ultra" }).ok).toBe(false);
    expect(
      validateGrindRecord({
        ...sampleClientRecord(),
        fps: { ...sampleClientRecord().fps, mean: Number.NaN },
      }).ok,
    ).toBe(false);
    const noCpu = { ...sampleClientRecord() } as Record<string, unknown>;
    delete noCpu.cpu;
    expect(validateGrindRecord(noCpu).ok).toBe(false);
  });

  test("appendLedgerRecords deduplicates idempotently across path slash variants", () => {
    const dir = makeTmpDir();
    const ledger = path.join(dir, "grind-ledger.jsonl");
    const rec1 = sampleClientRecord({ source: ".runs\\client-proof\\run1.jsonl" });
    const rec1Dup = sampleClientRecord({ source: ".runs/client-proof/run1.jsonl" });
    const rec2 = sampleServerRecord();

    const first = appendLedgerRecords(ledger, [rec1, rec2], { dedup: true });
    expect(first).toEqual({ added: 2, skipped: 0, total: 2 });

    const second = appendLedgerRecords(ledger, [rec1Dup, rec2], { dedup: true });
    expect(second).toEqual({ added: 0, skipped: 2, total: 2 });

    const loaded = loadLedger(ledger);
    expect(loaded).toHaveLength(2);
    expect(loaded[0].source).toBe(".runs/client-proof/run1.jsonl");
  });

  test("loadLedger skips corrupt JSON lines gracefully", () => {
    const dir = makeTmpDir();
    const ledger = path.join(dir, "corrupt.jsonl");
    writeFileSync(ledger, `${JSON.stringify(sampleServerRecord())}\n{bad json\n{"side":"bogus"}\n`, "utf8");
    const loaded = loadLedger(ledger);
    expect(loaded).toHaveLength(1);
    expect(loaded[0].side).toBe("server");
  });
});

describe("diff math, gap evaluation & worst-cell ranking", () => {
  test("computes signed client & server metric deltas and improvement flags", () => {
    const baseC = sampleClientRecord({
      fps: { mean: 46.85, p50Ms: 21.35, p95Ms: 22.75, low1Pct: 42.06, maxMs: 27, hitches25: 2, stalls: null },
      gpu: { ms: 20.37, vramMb: 5899.4, vramBudgetMb: 7048.9, spillMb: 301.4 },
      ram: { wsMb: 5183.3, privMb: 10819.8, peakWsMb: 5388.8 },
    });
    const nextC = sampleClientRecord();
    const diffs = computeRecordDiff(baseC, nextC);
    const fpsDelta = diffs.find((d) => d.key === "fps")!;
    const gpuDelta = diffs.find((d) => d.key === "gpuMs")!;
    const vramDelta = diffs.find((d) => d.key === "vramMb")!;
    expect(fpsDelta.diff).toBeCloseTo(10.28, 2);
    expect(fpsDelta.improved).toBe(true);
    expect(gpuDelta.diff).toBeCloseTo(-4.08, 2);
    expect(gpuDelta.improved).toBe(true);
    expect(vramDelta.diff).toBeCloseTo(-257.3, 1);
    expect(vramDelta.improved).toBe(true);

    const baseS = sampleServerRecord({
      ram: { wsMb: 10215.4, privMb: 10463.2, peakWsMb: 10715.1 },
      cpu: { pct: 35.73, cores: 0.357, gtMs: null, rtMs: null, rhiMs: null },
      latency: { frameP50Ms: 36.25, streamP50Us: null, streamP95Us: null, streamMbS: null, wanRttMs: null, saveWorldMs: 320.8, rconMs: 30.54 },
    });
    const srvDiffs = computeRecordDiff(baseS, sampleServerRecord());
    expect(srvDiffs.find((d) => d.key === "saveWorldMs")?.improved).toBe(true);
    expect(srvDiffs.find((d) => d.key === "cpuPct")?.improved).toBe(true);
  });

  test("ranks worst measured cell by gap score and keeps unmeasured cells pending", () => {
    const passServerIdle = sampleServerRecord(); // 29.91 FPS, 1.27G WS, 4.37% CPU, 14.5ms save -> PASS
    const gapClientIdle = sampleClientRecord(); // 57.13 FPS vs 100/200, 5.51G VRAM vs 4G -> GAP
    const worseClientLoad = sampleClientRecord({
      tier: "load",
      tag: "heavy-thrash-load",
      fps: { mean: 40.0, p50Ms: 25.0, p95Ms: 31.0, low1Pct: 28.0, maxMs: 55.0, hitches25: 50, stalls: null },
      latency: {
        frameP50Ms: 25.0,
        streamP50Us: 800,
        streamP95Us: 4000,
        streamMbS: 45.0,
        wanRttMs: 60,
        saveWorldMs: null,
        rconMs: null,
      },
    });

    expect(evaluateCellGaps(passServerIdle, CELL_TARGETS["server:idle"])).toHaveLength(0);
    const report = buildMatrixReport([passServerIdle, gapClientIdle, worseClientLoad]);
    expect(report.measuredCells).toBe(3);
    expect(report.pendingCells).toEqual(["client:heavy", "server:load", "server:heavy"]);
    expect(report.cells.find((c) => c.key === "server:idle")?.status).toBe("pass");
    expect(report.cells.find((c) => c.key === "client:heavy")?.status).toBe("pending");
    expect(report.priorityCell).toBe("client:load");

    const rendered = formatMatrixReport(report, { diff: true });
    expect(rendered).toContain("PENDING");
    expect(rendered).toContain("server:idle");
    expect(rendered).toContain("Biggest Gap / Next Priority: client:load");
  });
});

describe("telemetry & log parsers", () => {
  test("parses client JSONL including gpu_passes and streaming rates", () => {
    const lines = [
      JSON.stringify({ event: "prof_init", run: "grind_client_load" }),
      JSON.stringify({
        event: "window",
        win: 2,
        t_sec: 10,
        run: "grind_client_load",
        frames: 300,
        mean_fps: 60,
        mean_ms: 16.6,
        p50_ms: 16.5,
        p95_ms: 18.2,
        low_1pct_fps: 52,
        gt_ms: 7.2,
        rt_ms: 4.1,
        rhi_ms: 2.5,
        gpu_ms: 15.1,
        gpu_passes: {
          active: true,
          frames: 300,
          base_nanite_ms: 4.2,
          shadows_ms: 3.1,
          lumen_gi_ms: 2.0,
          lumen_refl_ms: 1.1,
          clouds_ms: 1.8,
          fog_water_ms: 0.9,
          dlss_post_ms: 1.4,
          other_ms: 0.6,
          async_ms: 2.2,
          sum_gfx_ms: 15.1,
        },
        hitches_25ms: 0,
        hitches_50ms: 0,
        hitches_100ms: 0,
        limiter: "GPU",
        ws_mb: 4400,
        priv_mb: 9200,
        peak_ws_mb: 4600,
        cpu_pct: 15,
        cpu_cores: 3.6,
        vram_local_mb: 4900,
        vram_budget_mb: 7100,
        vram_spill_mb: 220,
        vucas_reads: 100,
        vucas_bytes: 10 * 1024 * 1024,
        vucas_p50_us: 12,
        vucas_p95_us: 45,
        vucas_errors: 0,
      }),
      JSON.stringify({
        event: "window",
        win: 3,
        t_sec: 15,
        run: "grind_client_load",
        frames: 310,
        mean_fps: 62,
        mean_ms: 16.1,
        p50_ms: 16.0,
        p95_ms: 17.8,
        low_1pct_fps: 54,
        gt_ms: 7.0,
        rt_ms: 4.0,
        rhi_ms: 2.4,
        gpu_ms: 14.5,
        gpu_passes: {
          active: true,
          frames: 310,
          base_nanite_ms: 4.0,
          shadows_ms: 2.9,
          lumen_gi_ms: 1.8,
          lumen_refl_ms: 1.0,
          clouds_ms: 1.6,
          fog_water_ms: 0.9,
          dlss_post_ms: 1.4,
          other_ms: 0.9,
          async_ms: 2.0,
          sum_gfx_ms: 14.5,
        },
        hitches_25ms: 1,
        hitches_50ms: 0,
        hitches_100ms: 0,
        limiter: "GPU",
        ws_mb: 4500,
        priv_mb: 9300,
        peak_ws_mb: 4700,
        cpu_pct: 16,
        cpu_cores: 3.8,
        vram_local_mb: 5000,
        vram_budget_mb: 7100,
        vram_spill_mb: 230,
        vucas_reads: 140,
        vucas_bytes: 20 * 1024 * 1024,
        vucas_p50_us: 14,
        vucas_p95_us: 55,
        vucas_errors: 0,
      }),
    ].join("\n");

    const rec = buildClientRecordFromJsonl({
      text: lines,
      tier: "load",
      tag: "test-load",
      source: ".runs/test.jsonl",
      commit: "abc1234",
      ts: "2026-12-09T20:00:00.000Z",
    });
    expect(rec).not.toBeNull();
    expect(rec!.fps.mean).toBe(61);
    expect(rec!.gpu.passes?.active).toBe(true);
    expect(rec!.gpu.passes?.frames).toBe(610);
    expect(rec!.gpu.passes?.shadowsMs).toBe(3);
    expect(rec!.latency.streamMbS).toBe(2);
    expect(rec!.latency.streamP50Us).toBe(13);
    expect(aggregateGpuPasses([])).toBeNull();
  });

  test("counts server tick stalls from UE log and parses server summary + remote proof", () => {
    const log = [
      "[2026.12.09-16.00.01:000][100]SERVER: grind_probe_1",
      "[2026.12.09-16.00.02:000][130]SERVER: grind_probe_2", // 1000ms / 30 = 33.3ms (ok)
      "[2026.12.09-16.00.03:000][140]SERVER: grind_probe_3", // 1000ms / 10 = 100ms (stall!)
    ].join("\n");
    expect(countServerTickStallsFromLog(log)).toBe(1);

    const srvRec = buildServerRecordFromBenchSummary({
      summary: {
        working_set_gb: 1.25,
        peak_working_set_gb: 1.3,
        private_bytes_gb: 1.2,
        cpu_pct_1core: 4.5,
        tick_stats: { avgFps: 30.0, p50Ms: 33.3, p95Ms: 33.6, maxMs: 34.0 },
        rcon_rtt_ms: { p50: 2.1 },
        save_world_log_ms: 14.2,
      },
      tier: "idle",
      tag: "unit-srv",
      source: ".runs/bench/unit/summary.json",
      commit: "b69d927",
      ts: "2026-12-09T16:00:00.000Z",
      stallsOverride: 0,
    });
    expect(srvRec.ram.wsMb).toBe(1280);
    expect(srvRec.latency.saveWorldMs).toBe(14.2);

    const remoteRecs = parseRemoteProofRecords({
      raw: {
        listPlayers: JSON.stringify({ ms: 210.4 }),
        remoteDump: [
          "[+ 100ms] LOCAL_MP_STATS srv_fps=27.5 pawn=0x1234",
          "[+ 200ms] LOCAL_MP_STATS srv_fps=30.2 pawn=0x1234",
          "[+ 300ms] LOCAL_MP_STATS srv_fps=30.4 pawn=0x1234",
          "[+ 400ms] SAVE_TIMING save_to_file #3: 75.50 ms",
          "=== RSS ===",
          "  839 2048000 22.5 35 GameThread",
        ].join("\n"),
      },
      source: ".runs/remote-proof-result.json",
      commit: "cdb1d73",
      ts: "2026-12-09T22:36:00.000Z",
    });
    expect(remoteRecs).toHaveLength(1);
    expect(remoteRecs[0].side).toBe("server");
    expect(remoteRecs[0].tier).toBe("load");
    expect(remoteRecs[0].ram.wsMb).toBe(2000);
    expect(remoteRecs[0].fps.mean).toBe(30.3);
    expect(remoteRecs[0].latency.saveWorldMs).toBe(75.5);
    expect(remoteRecs[0].latency.rconMs).toBe(210.4);
  });

  test("matchCommitForTimestamp selects earliest commit inside forward proof grace window", () => {
    const commits = [
      { sha: "later99", tsMs: Date.parse("2026-12-09T16:12:00Z"), subject: "later" },
      { sha: "wave9aa", tsMs: Date.parse("2026-12-09T16:06:00Z"), subject: "wave9" },
      { sha: "wave8bb", tsMs: Date.parse("2026-12-09T14:36:00Z"), subject: "wave8" },
    ];
    expect(matchCommitForTimestamp(Date.parse("2026-12-09T16:03:00Z"), commits)).toBe("wave9aa");
    expect(matchCommitForTimestamp(Date.parse("2026-12-09T15:00:00Z"), commits)).toBe("wave8bb");
  });
});

describe("tier command builders & safety gates", () => {
  test("validates isolated save directories and rejects live save folders", () => {
    expect(validateSaveDirName("ArkGrind").ok).toBe(true);
    expect(validateSaveDirName("SavedArks").ok).toBe(false);
    expect(validateSaveDirName("TheIsland_WP").ok).toBe(false);
    expect(validateSaveDirName("../escape").ok).toBe(false);
  });

  test("builds deterministic server tier scenarios (0-player world respawn vs player SpawnDino) with password last in URL", () => {
    expect(expandTiers("all")).toEqual(["idle", "load", "heavy"]);
    expect(buildServerRconScenario("idle").expectedActiveDinos).toBe(0);
    expect(buildServerRconScenario("idle").loadMechanism).toBe("idle");

    // At 0 players, load/heavy MUST NOT emit silent no-op SpawnDino commands; use -PreventHibernation + DestroyWildDinos.
    const load0 = buildServerRconScenario("load");
    expect(load0.loadMechanism).toBe("rcon-world-respawn");
    expect(load0.extraLaunchArgs).toContain("-PreventHibernation");
    expect(load0.commands).toContain("DestroyWildDinos");
    expect(load0.commands.some((c) => /^\s*SpawnDino\b/i.test(c))).toBe(false);

    const heavy0 = buildServerRconScenario("heavy");
    expect(heavy0.loadMechanism).toBe("rcon-world-respawn");
    expect(heavy0.extraLaunchArgs).toContain("-PreventHibernation");
    expect(heavy0.commands).toContain("DestroyWildDinos");
    expect(heavy0.commands).toContain("SaveWorld");
    expect(heavy0.commands.some((c) => /^\s*SpawnDino\b/i.test(c))).toBe(false);
    expect(heavy0.minVerifiedActiveNpcs).toBeGreaterThan(0);

    // With a connected player, player-relative SpawnDino across 4 sectors IS valid.
    const load1 = buildServerRconScenario("load", { playersConnected: 1 });
    expect(load1.loadMechanism).toBe("player-spawndino");
    expect(load1.expectedActiveDinos).toBe(30);
    expect(load1.commands).toHaveLength(30);
    const heavy1 = buildServerRconScenario("heavy", { playersConnected: 1 });
    expect(heavy1.loadMechanism).toBe("player-spawndino");
    expect(heavy1.expectedActiveDinos).toBe(120);
    expect(heavy1.commands.length).toBeGreaterThanOrEqual(120);

    const plan = buildServerTierPlan({ tier: "heavy", saveDir: "ArkGrind", rconPassword: "secret" });
    expect(plan.launchArgs[0].endsWith("ServerAdminPassword=secret")).toBe(true);
    expect(plan.launchArgs).toContain("-AltSaveDirectoryName=ArkGrind");
    expect(plan.launchArgs).toContain("-NoBattlEye");
    expect(plan.launchArgs).toContain("-PreventHibernation");
    expect(plan.loadMechanism).toBe("rcon-world-respawn");
  });

  test("verifyServerActiveLoad flags empty-idle server:heavy (active=0) and passes verified active/un-hibernated load", () => {
    // Reproduce Wave 10's empty-idle bug: SpawnDino with 0 players -> FAIL loudly!
    const badSpawn = verifyServerActiveLoad({
      tier: "heavy",
      loadMechanism: "player-spawndino",
      rconSetupCommands: ['SpawnDino "Blueprint..." 500 0 100 60'],
      launchArgs: ["TheIsland_WP", "-NoBattlEye"],
      playersConnected: 0,
      loaderLogText: "NPC_CENSUS total=15175 (12830 hiber + 2345 stasised), active=0",
    });
    expect(badSpawn.ok).toBe(false);
    expect(badSpawn.usedSpawnDinoWithoutPlayers).toBe(true);
    expect(badSpawn.reason).toContain("SpawnDino");

    // Empty idle census with active=0 and hibernation still on -> FAIL loudly!
    const badIdle = verifyServerActiveLoad({
      tier: "heavy",
      loadMechanism: "rcon-world-respawn",
      rconSetupCommands: ["DestroyWildDinos"],
      launchArgs: ["TheIsland_WP", "-NoBattlEye"],
      playersConnected: 0,
      loaderLogText: "NPC_CENSUS total=15175 (12830 hiber + 2345 stasised), active=0",
    });
    expect(badIdle.ok).toBe(false);
    expect(badIdle.observedActiveNpcs).toBe(0);
    expect(badIdle.reason).toContain("empty idle");

    // Genuine active AI/dinos (e.g., active=74 woken dinos) -> PASS!
    const okActive = verifyServerActiveLoad({
      tier: "heavy",
      loadMechanism: "rcon-world-respawn",
      rconSetupCommands: ["DestroyWildDinos"],
      launchArgs: ["TheIsland_WP", "-NoBattlEye", "-PreventHibernation"],
      playersConnected: 0,
      loaderLogText: "NPC_CENSUS total=15382 (0 hiber + 15308 stasised), active=74",
    });
    expect(okActive.ok).toBe(true);
    expect(okActive.observedActiveNpcs).toBe(74);

    // Un-hibernated -PreventHibernation + DestroyWildDinos world load (0 hibernated, 15k stasised) -> PASS!
    const okUnHiber = verifyServerActiveLoad({
      tier: "heavy",
      loadMechanism: "rcon-world-respawn",
      rconSetupCommands: ["DestroyWildDinos", "SaveWorld"],
      launchArgs: ["TheIsland_WP", "-NoBattlEye", "-PreventHibernation"],
      playersConnected: 0,
      loaderLogText: "NPC_CENSUS total=15100 (0 hiber + 15100 stasised), active=0",
    });
    expect(okUnHiber.ok).toBe(true);
    expect(okUnHiber.observedStasisedNpcs).toBe(15100);
  });

  test("builds deterministic client tier plans with GPU broker wrapping and Jon-gaming block", () => {
    const freeBroker: GpuBrokerStatus = {
      reachable: true,
      url: "http://127.0.0.1:3778",
      holder: null,
      jonGame: null,
      tenants: [{ id: "qwen4" }],
    };
    const freeAccess = evaluateGpuAccess(freeBroker, null);
    expect(freeAccess.allowed).toBe(true);
    expect(freeAccess.strategy).toBe("compute-run-rtx3070");

    const heavyPlan = buildClientTierPlan({
      tier: "heavy",
      gpuAccess: freeAccess,
      brokerStatus: freeBroker,
    });
    expect(heavyPlan.execCommand.slice(1, 5)).toEqual(["run", "--here", "--need", "rtx3070"]);
    expect(heavyPlan.virtualUcas).toBe(true);
    expect(heavyPlan.env.ASA_GPU_PROF).toBe("1");
    expect(heavyPlan.env.ASA_BENCH_SECONDS).toBe("25");
    expect(heavyPlan.expectedDinosInView).toBe(60);
    expect(heavyPlan.consoleScript).toContain("fly");
    expect(heavyPlan.waypoints.length).toBe(4);

    const jonGamingBroker: GpuBrokerStatus = {
      reachable: true,
      url: "http://127.0.0.1:3778",
      holder: null,
      jonGame: [{ pid: 9999, name: "ArkAscended.exe" }],
      tenants: [],
    };
    const blocked = evaluateGpuAccess(jonGamingBroker, null);
    expect(blocked.allowed).toBe(false);
    expect(blocked.reason).toContain("Jon is playing");
  });

  test("parseGrindArgs parses all subcommands and rejects invalid flags", () => {
    expect(parseGrindArgs(["report", "--diff", "--json"]).command).toBe("report");
    expect(parseGrindArgs(["seed-ledger", "--dry-run"]).dryRun).toBe(true);
    const srv = parseGrindArgs(["server", "--tier", "heavy", "--save-dir", "ArkGrind2", "--dry-run"]);
    expect(srv.command).toBe("server");
    expect(srv.tier).toBe("heavy");
    expect(srv.saveDir).toBe("ArkGrind2");
    const cli = parseGrindArgs(["client", "--tier", "load", "--host", "35.212.87.112:7777", "--dry-run"]);
    expect(cli.command).toBe("client");
    expect(cli.host).toBe("35.212.87.112:7777");
    expect(() => parseGrindArgs(["bogus"])).toThrow();
    expect(() => parseGrindArgs(["server", "--tier", "extreme"])).toThrow();
  });
});

describe("CLI end-to-end offline & dry-run verification", () => {
  test("bun tools/grind.ts report --diff --json returns valid 6-cell matrix", () => {
    const res = Bun.spawnSync(["bun", "tools/grind.ts", "report", "--diff", "--json"], {
      cwd: REPO_ROOT,
      env: { ...process.env, ASA_NO_ISSUE_LOG: "1" },
    });
    expect(res.exitCode).toBe(0);
    const parsed = JSON.parse(res.stdout.toString());
    expect(parsed.cells).toHaveLength(6);
    expect(parsed.measuredCells).toBe(6);
    expect(parsed.pendingCells).toEqual([]);
  });

  test("bun tools/grind.ts server --tier all --dry-run succeeds without launching server", () => {
    const res = Bun.spawnSync(["bun", "tools/grind.ts", "server", "--tier", "all", "--dry-run"], {
      cwd: REPO_ROOT,
      env: { ...process.env, ASA_NO_ISSUE_LOG: "1" },
    });
    expect(res.exitCode).toBe(0);
    const parsed = JSON.parse(res.stdout.toString());
    expect(parsed.event).toBe("grind_server_dry_run");
    expect(parsed.tiers).toHaveLength(3);
    expect(parsed.tiers.map((t: { tier: string }) => t.tier)).toEqual(["idle", "load", "heavy"]);
  });

  test("bun tools/grind.ts client --tier all --dry-run succeeds without launching client", () => {
    const res = Bun.spawnSync(["bun", "tools/grind.ts", "client", "--tier", "all", "--dry-run"], {
      cwd: REPO_ROOT,
      env: { ...process.env, ASA_NO_ISSUE_LOG: "1" },
    });
    expect(res.exitCode).toBe(0);
    const parsed = JSON.parse(res.stdout.toString());
    expect(parsed.event).toBe("grind_client_dry_run");
    expect(parsed.tiers).toHaveLength(3);
    expect(parsed.tiers.map((t: { tier: string }) => t.tier)).toEqual(["idle", "load", "heavy"]);
  });

  test("bun tools/grind.ts biomes --dry-run validates all 6 extreme biome scenarios & invariant gates", () => {
    const res = Bun.spawnSync(["bun", "tools/grind.ts", "biomes", "--dry-run"], {
      cwd: REPO_ROOT,
      env: { ...process.env, ASA_NO_ISSUE_LOG: "1" },
    });
    expect(res.exitCode).toBe(0);
    const parsed = JSON.parse(res.stdout.toString());
    expect(parsed.event).toBe("grind_biomes_dry_run");
    expect(parsed.map).toBe("TheIsland_WP");
    expect(parsed.scenarioCount).toBe(6);
    expect(parsed.extensibleMaps).toEqual(
      expect.arrayContaining(["TheIsland_WP", "Aberration_WP", "Gen2_WP", "Aquatica_WP"]),
    );
    expect(parsed.scenarios.map((s: { id: string }) => s.id)).toEqual([
      "daylight-beach",
      "midnight-lights",
      "underground-cave",
      "deep-ocean",
      "skybox-fast-flight",
      "dense-base-dinos",
    ]);
    for (const s of parsed.scenarios) {
      expect(s.invariants).toEqual(DEFAULT_BIOME_INVARIANTS);
      expect(s.visualChecks.length).toBeGreaterThanOrEqual(2);
      expect(s.waypoints.length).toBeGreaterThanOrEqual(1);
    }
  });
});

describe("6-scenario extreme-biome verification gate", () => {
  test("builds 6 deterministic biome scenarios on TheIsland_WP and supports Aberration/Gen2/Aquatica map hooks", () => {
    const island = buildBiomeScenarios("TheIsland_WP");
    expect(island.map((s) => s.id)).toEqual([...ALL_BIOME_SCENARIOS]);
    expect(island.find((s) => s.id === "midnight-lights")?.consoleScript).toContain("SetTimeOfDay 00:00");
    expect(island.find((s) => s.id === "skybox-fast-flight")?.consoleScript).toContain("fly");
    expect(island.find((s) => s.id === "dense-base-dinos")?.expectedDinosInView).toBe(60);

    expect(Object.keys(BIOME_MAP_PROFILES)).toEqual(
      expect.arrayContaining(["TheIsland_WP", "Aberration_WP", "Gen2_WP", "Aquatica_WP"]),
    );
    const gen2 = buildBiomeScenarios("Gen2_WP");
    expect(gen2).toHaveLength(6);
    expect(gen2.find((s) => s.id === "skybox-fast-flight")?.waypoints.some((w) => w.name.includes("space"))).toBe(true);

    const freeBroker: GpuBrokerStatus = {
      reachable: true,
      url: "http://127.0.0.1:3778",
      holder: null,
      jonGame: null,
      tenants: [],
    };
    const plan = buildBiomeVerificationPlan({
      map: "Aberration_WP",
      scenarioFilter: "underground-cave",
      gpuAccess: evaluateGpuAccess(freeBroker, null),
      brokerStatus: freeBroker,
    });
    expect(plan.map).toBe("Aberration_WP");
    expect(plan.scenarios).toHaveLength(1);
    expect(plan.scenarios[0].id).toBe("underground-cave");
    expect(plan.scenarios[0].launchArgs).toContain("-NoBattlEye");
    expect(plan.scenarios[0].env.ASA_GPU_PROF).toBe("1");
  });

  test("evaluateBiomeInvariants passes healthy telemetry and rejects every single invariant violation", () => {
    const clean = {
      vucas_errors: 0,
      vucas_mb_s: 4.2,
      z_fallthrough_cm: 0,
      vram_spill_mb: 180,
      crashes: 0,
      hitches_50ms: 0,
      tsr_passes: 0,
    };
    expect(evaluateBiomeInvariants(clean)).toEqual({ ok: true, failures: [] });

    const violations: Array<[string, Partial<typeof clean>]> = [
      ["vucas_errors", { vucas_errors: 1 }],
      ["vucas_mb_s", { vucas_mb_s: 15.0 }],
      ["z_fallthrough_cm", { z_fallthrough_cm: 25 }],
      ["vram_spill_mb", { vram_spill_mb: 400 }],
      ["crashes", { crashes: 1 }],
      ["hitches_50ms", { hitches_50ms: 2 }],
      ["tsr_passes", { tsr_passes: 10 }],
    ];
    for (const [label, patch] of violations) {
      const res = evaluateBiomeInvariants({ ...clean, ...patch });
      expect(res.ok).toBe(false);
      expect(res.failures.some((f) => f.includes(label))).toBe(true);
    }
  });

  test("parseGrindArgs parses biomes subcommand and rejects invalid --scenario", () => {
    const b = parseGrindArgs(["biomes", "--map", "Gen2_WP", "--scenario", "skybox-fast-flight", "--dry-run"]);
    expect(b.command).toBe("biomes");
    expect(b.map).toBe("Gen2_WP");
    expect(b.scenario).toBe("skybox-fast-flight");
    expect(b.dryRun).toBe(true);
    expect(() => parseGrindArgs(["biomes", "--scenario", "volcano-bogus"])).toThrow();
  });
});

describe("Layer 3+4 hot-reload --ab grind, pre-launch lock check, and world-atlas.json wiring", () => {
  test("world-atlas.json wires real DataLayers, submaps, and all 6 extreme regimes into biomes", () => {
    const loaded = loadWorldAtlas();
    expect(loaded.atlas).not.toBeNull();
    expect(loaded.source).toContain("world-atlas.json");

    const regimes = buildAtlasExtremeRegimes(loaded.atlas, "TheIsland_WP");
    expect(regimes.map((r) => r.regimeLabel)).toEqual([
      "Zero-G Space",
      "Underground/Rad Cave",
      "Deep Ocean",
      "Cloud Flight/Horizon",
      "Night Tek Megabase",
      "360° Foliage/Fluid/Dino Wake",
    ]);
    expect(regimes.find((r) => r.regimeLabel === "Zero-G Space")?.primaryMap).toBe("Genesis_WP");
    expect(regimes.find((r) => r.regimeLabel === "Underground/Rad Cave")?.dataLayers.some((l) => l.startsWith("Cave_"))).toBe(true);
    expect(regimes.find((r) => r.regimeLabel === "Deep Ocean")?.submaps.some((s) => s.includes("Underwater"))).toBe(true);

    const islandScenarios = buildBiomeScenarios("TheIsland_WP", 15, loaded);
    const cave = islandScenarios.find((s) => s.id === "underground-cave")!;
    const ocean = islandScenarios.find((s) => s.id === "deep-ocean")!;
    expect(cave.atlas?.mapInstalled).toBe(true);
    expect(cave.atlas?.worldPartitionCells).toBeGreaterThan(2000);
    expect(cave.atlas?.dataLayers.some((l) => l.startsWith("Cave_"))).toBe(true);
    expect(ocean.atlas?.dataLayers).toContain("Ocean");
    expect(ocean.atlas?.submaps.some((s) => s.includes("Underwater"))).toBe(true);
  });

  test("pre-launch lock check catches stray processes, ga.sqlite3 locks/sidecars, and stale RCON ghost sessions", () => {
    const dir = makeTmpDir();
    writeFileSync(path.join(dir, "ga.sqlite3"), "sqlite-header", "utf8");
    writeFileSync(path.join(dir, "ga.sqlite3-wal"), "wal", "utf8");
    const findings = scanSqliteLockFiles([dir]);
    expect(findings.some((f) => f.kind === "wal-or-journal" && f.path.endsWith("ga.sqlite3-wal"))).toBe(true);

    // Clean state passes
    expect(
      evaluatePreLaunchLocks({
        strayProcesses: [],
        sqliteLocks: [],
        playersOnline: [],
      }).ok,
    ).toBe(true);

    // Stray ArkAscended.exe blocks launch
    const strayBlock = evaluatePreLaunchLocks({
      strayProcesses: ["ArkAscended (PID 4242)"],
      sqliteLocks: [],
    });
    expect(strayBlock.ok).toBe(false);
    expect(strayBlock.blockers[0]).toContain("ArkAscended (PID 4242)");

    // Exclusive ga.sqlite3 lock blocks launch
    const sqliteBlock = evaluatePreLaunchLocks({
      strayProcesses: [],
      sqliteLocks: [{ path: "Saved/ga.sqlite3", kind: "exclusive-lock", detail: "EBUSY" }],
    });
    expect(sqliteBlock.ok).toBe(false);
    expect(sqliteBlock.blockers[0]).toContain("ga.sqlite3");

    // Stale RCON player session blocks if un-kicked, passes once kicked
    const ghost = { index: 0, name: "Jon", playerId: DEFAULT_JON_PLAYER_ID };
    const ghostBlock = evaluatePreLaunchLocks({
      strayProcesses: [],
      sqliteLocks: [],
      playersOnline: [ghost],
      kickedPlayers: [],
    });
    expect(ghostBlock.ok).toBe(false);
    expect(ghostBlock.blockers[0]).toContain("PlayerId is already logged in");

    const ghostKicked = evaluatePreLaunchLocks({
      strayProcesses: [],
      sqliteLocks: [],
      playersOnline: [ghost],
      kickedPlayers: [ghost],
    });
    expect(ghostKicked.ok).toBe(true);
    expect(ghostKicked.stalePlayersKicked).toHaveLength(1);
  });

  test("hot-reload trigger writer & paired A/B comparison compute full FPS/GPU-pass/VRAM/CPU deltas", () => {
    const dir = makeTmpDir();
    const res = triggerClientHotReload(dir, { ASA_ALL_OPTS: "1", ASA_OPT_BISECT_LO: "0", ASA_OPT_BISECT_HI: "8" });
    expect(res.dryRun).toBe(false);
    expect(res.overrideEnvPath).toBe(path.join(dir, OPT_OVERRIDE_ENV_FILENAME));
    expect(res.reloadTriggerPath).toBe(path.join(dir, PAYLOAD_RELOAD_TRIGGER_FILENAME));
    expect(formatOptOverrideEnv({ ASA_ALL_OPTS: "0" })).toContain("ASA_ALL_OPTS=0");

    const stock = sampleClientRecord({
      tag: "ab-stock",
      fps: { mean: 50.0, p50Ms: 20.0, p95Ms: 23.0, low1Pct: 41.0, maxMs: 28.0, hitches25: 1, stalls: null },
      gpu: {
        ms: 19.5,
        vramMb: 6100,
        vramBudgetMb: 7100,
        spillMb: 350,
        passes: { active: true, frames: 300, baseNaniteMs: 5.0, shadowsMs: 4.0, cloudsMs: 2.5 },
      },
      cpu: { pct: 20.0, cores: 4.8, gtMs: 9.0, rtMs: 4.5, rhiMs: 3.5 },
    });
    const patched = sampleClientRecord({
      tag: "ab-patched",
      fps: { mean: 64.0, p50Ms: 15.6, p95Ms: 17.2, low1Pct: 55.0, maxMs: 20.5, hitches25: 0, stalls: null },
      gpu: {
        ms: 15.1,
        vramMb: 5400,
        vramBudgetMb: 7100,
        spillMb: 190,
        passes: { active: true, frames: 300, baseNaniteMs: 4.4, shadowsMs: 2.9, cloudsMs: 1.7 },
      },
      cpu: { pct: 16.5, cores: 3.9, gtMs: 7.4, rtMs: 3.8, rhiMs: 2.9 },
    });

    const paired = computeAbPairedComparison(stock, patched, evaluateParityGate({}));
    expect(paired.ok).toBe(true);
    expect(paired.deltas.find((d) => d.key === "fps")?.diff).toBeCloseTo(14.0, 2);
    expect(paired.deltas.find((d) => d.key === "p95Ms")?.diff).toBeCloseTo(-5.8, 2);
    expect(paired.deltas.find((d) => d.key === "low1")?.diff).toBeCloseTo(14.0, 2);
    expect(paired.deltas.find((d) => d.key === "vramMb")?.diff).toBeCloseTo(-700, 1);
    expect(paired.deltas.find((d) => d.key === "gtMs")?.diff).toBeCloseTo(-1.6, 2);
    expect(paired.gpuPassDeltas.shadowsMs.diff).toBeCloseTo(-1.1, 3);
    expect(paired.gpuPassDeltas.cloudsMs.diff).toBeCloseTo(-0.8, 3);
    expect(paired.summary).toContain("A/B PASS");
  });

  test("parseGrindArgs & CLI `bun tools/grind.ts --ab --biomes --bisect --dry-run --json` validate single-session A/B", () => {
    const parsed = parseGrindArgs(["--ab", "--biomes", "--bisect", "--dry-run", "--json"]);
    expect(parsed.command).toBe("ab");
    expect(parsed.ab).toBe(true);
    expect(parsed.biomes).toBe(true);
    expect(parsed.bisect).toBe(true);
    expect(parsed.dryRun).toBe(true);
    expect(parsed.json).toBe(true);

    const freeBroker: GpuBrokerStatus = {
      reachable: true,
      url: "http://127.0.0.1:3778",
      holder: null,
      jonGame: null,
      tenants: [],
    };
    const plan = buildAbGrindPlan({
      biomes: true,
      bisect: true,
      gpuAccess: evaluateGpuAccess(freeBroker, null),
      brokerStatus: freeBroker,
    });
    expect(plan.sessionReuse).toBe(true);
    expect(plan.coldReboots).toBe(1);
    expect(plan.phases[0].env.ASA_ALL_OPTS).toBe("0");
    // Stock arm holds the player's Tier 2 opt-ins (DLSS lock) so A and B render at the same resolution.
    expect(plan.phases[0].env.ASA_OPT_ENABLE).toBe("hook.dlss_quality_lock,hooks.root");
    expect(plan.phases[1].env.ASA_ALL_OPTS).toBe("1");
    expect(plan.probePhase.env.ASA_GPU_PASS_PROBE).toBe("1");
    expect(plan.probePhase.env.ASA_GPU_PASS_PROBE_OUT).toBe(plan.probeOutPath);
    expect(plan.optRegistryCount).toBe(19);
    expect(plan.bisectMaxSteps).toBeLessThanOrEqual(5);
    expect(plan.biomeScenarios).toHaveLength(6);

    const res = Bun.spawnSync(
      ["bun", "tools/grind.ts", "--ab", "--biomes", "--bisect", "--dry-run", "--json"],
      {
        cwd: REPO_ROOT,
        env: { ...process.env, ASA_NO_ISSUE_LOG: "1" },
      },
    );
    expect(res.exitCode).toBe(0);
    const out = JSON.parse(res.stdout.toString());
    expect(out.event).toBe("grind_ab_dry_run");
    expect(out.sessionReuse).toBe(true);
    expect(out.coldReboots).toBe(1);
    expect(out.biomesEnabled).toBe(true);
    expect(out.bisectEnabled).toBe(true);
    expect(out.biomeScenarioCount).toBe(6);
    expect(out.optRegistryCount).toBe(19);
    expect(out.atlasSource).toContain("world-atlas.json");
    expect(out.atlasExtremeRegimes).toHaveLength(6);
    expect(out.preLaunchLockCheck).toBeDefined();
  });
});

describe("Wave 9 Tier 0 scheduling probe analysis", () => {
  const line = (idx: number, label: string, gpu: number, cvar = "", orig = "none") =>
    JSON.stringify({
      event: "gpu_probe",
      idx,
      label,
      cvar,
      orig,
      frames: 150,
      gpu_ms: gpu,
      gt_ms: 11,
      rt_ms: 5,
      rhi_ms: 4,
      vram_local_mb: 5800,
      vram_spill_mb: 280,
    });

  test("pairs each candidate with its neighbouring BASE steps and flags only consistent wins", () => {
    // Slow upward drift (+0.1 ms per BASE) must cancel out; the real win is -0.6 ms in both rounds.
    const text = [
      line(0, "BASE", 16.0),
      line(1, "RDG_Async_0", 15.5, "r.RDG.AsyncCompute", "1"),
      line(2, "BASE", 16.2),
      line(3, "StochLight_Async_2", 16.3, "r.StochasticLighting.AsyncCompute", "1"),
      line(4, "BASE", 16.2),
      line(5, "RDG_Async_0", 15.7, "r.RDG.AsyncCompute", "1"),
      line(6, "BASE", 16.4),
      line(7, "StochLight_Async_2", 16.0, "r.StochasticLighting.AsyncCompute", "1"),
      line(8, "BASE", 16.4),
      "not json",
    ].join("\n");
    const res = analyzeGpuProbe(text);
    expect(res.baseNoiseMs).toBe(0.2);
    const rdg = res.candidates.find((c) => c.label === "RDG_Async_0")!;
    expect(rdg.rounds).toBe(2);
    expect(rdg.liveOrig).toBe("1");
    expect(rdg.gpuDeltaMs).toBe(-0.6);
    expect(rdg.consistentWin).toBe(true);
    const stoch = res.candidates.find((c) => c.label === "StochLight_Async_2")!;
    expect(stoch.consistentWin).toBe(false); // +0.1 then -0.4: not consistent
    expect(res.candidates[0].label).toBe("RDG_Async_0"); // sorted fastest first
  });
});

describe("slim-install streaming rule", () => {
  test("live runs stream pakchunk99 when the .ucas is absent; explicit flags and dry-runs win", async () => {
    const { needsVirtualUcas } = await import("./grind");
    const absent = path.join(makeTmpDir(), "pakchunk99-Windows.ucas");
    expect(needsVirtualUcas(undefined, false, absent)).toBe(true);
    expect(needsVirtualUcas(undefined, true, absent)).toBeUndefined();
    expect(needsVirtualUcas(false, false, absent)).toBe(false);
    const present = path.join(makeTmpDir(), "pakchunk99-Windows.ucas");
    writeFileSync(present, "x");
    expect(needsVirtualUcas(undefined, false, present)).toBeUndefined();
  });
});

describe("A/B segment steadiness gate", () => {
  test("waits out the post-reload VRAM re-settle seen live (34 ms -> 22.7 ms) and accepts steady GPU time", async () => {
    const { isGpuSteady } = await import("./grind");
    const w = (ms: number[]) => ms.map((gpu_ms) => ({ gpu_ms }));
    expect(isGpuSteady(w([34.4, 34.9, 34.1, 28.8, 23.3]))).toBe(false); // still recovering
    expect(isGpuSteady(w([22.8, 22.7, 22.3]))).toBe(true);
    expect(isGpuSteady(w([22.7, 22.3]))).toBe(false); // not enough evidence
  });
});

describe("hidden-desktop default wiring in grind.ts", () => {
  test("parseGrindArgs defaults to hidden ArkHiddenBench desktop unless --visible is passed", () => {
    const def = parseGrindArgs(["--ab", "--dry-run"]);
    expect(def.visibility.hidden).toBe(true);
    expect(def.visibility.desktopName).toBe("ArkHiddenBench");

    const vis = parseGrindArgs(["--ab", "--visible", "--dry-run"]);
    expect(vis.visibility.hidden).toBe(false);
    expect(vis.visibility.reason).toBe("cli-flag");

    const hid = parseGrindArgs(["client", "--tier", "idle", "--hidden", "--dry-run"]);
    expect(hid.visibility.hidden).toBe(true);
    expect(hid.visibility.reason).toBe("cli-hidden");
  });

  test("resolveHiddenExecCommand unwraps .cmd batch shims for Win32 CreateProcessW and classifies console apps", () => {
    const bat = resolveHiddenExecCommand(["foo.cmd", "--bar"], "win32");
    expect(bat.argv).toEqual(["cmd.exe", "/c", "foo.cmd", "--bar"]);
    expect(bat.consoleApp).toBe(true);

    const game = resolveHiddenExecCommand(["C:\\Steam\\ArkAscended.exe", "-NoBattlEye", "-Windowed"], "win32");
    expect(game.argv[0]).toBe("C:\\Steam\\ArkAscended.exe");
    expect(game.consoleApp).toBe(false);

    const srv = resolveHiddenExecCommand(["C:\\asa\\ArkAscendedServer.exe", "TheIsland_WP"], "win32");
    expect(srv.consoleApp).toBe(true);
  });

  test("evaluateAbSafetyGates fails visible launches, default-desktop windows and the Wave 9 93.7% VRAM cliff", () => {
    const ok = evaluateAbSafetyGates({
      hidden: true,
      isolationChecks: 12,
      defaultDesktopWindows: 0,
      patchedWindows: [
        { vram_local_mb: 5700, vram_budget_mb: 6913 },
        { vram_local_mb: 5950, vram_budget_mb: 6913 },
      ],
    });
    expect(ok.ok).toBe(true);
    expect(ok.maxPatchedVramPct).toBe(86.1);

    // Wave 9 Run 3 B2: 6,478 / 6,913 MB = 93.7% -> WDDM paging cliff.
    const cliff = evaluateAbSafetyGates({
      hidden: true,
      isolationChecks: 12,
      defaultDesktopWindows: 0,
      patchedWindows: [{ vram_local_mb: 6478, vram_budget_mb: 6913 }],
    });
    expect(cliff.ok).toBe(false);
    expect(cliff.failures.join(" ")).toContain("93.7%");

    const popup = evaluateAbSafetyGates({
      hidden: true,
      isolationChecks: 3,
      defaultDesktopWindows: 1,
      patchedWindows: [{ vram_local_mb: 5000, vram_budget_mb: 6913 }],
    });
    expect(popup.ok).toBe(false);
    expect(evaluateAbSafetyGates({ hidden: false, isolationChecks: 0, defaultDesktopWindows: 0, patchedWindows: [{ vram_local_mb: 5000, vram_budget_mb: 6913 }] }).ok).toBe(false);
    expect(evaluateAbSafetyGates({ hidden: true, isolationChecks: 2, defaultDesktopWindows: 0, patchedWindows: [] }).ok).toBe(false);
  });

  test("isInWorldWindow rejects loading transitions and Character Creation portrait while accepting open world & caves", () => {
    const mk = (nan: number, lgi: number, cld: number, frames = 200) =>
      ({
        frames,
        gpu_ms: 14,
        vram_local_mb: 5200,
        gpu_passes: { active: true, frames: 20, base_nanite_ms: nan, lumen_gi_ms: lgi, clouds_ms: cld },
      }) as Parameters<typeof isInWorldWindow>[0];
    // Loading transition (clouds=0.45ms, nanite=1.5ms, lumenGi=0.04ms) must NOT trick CharacterCreationClicker!
    expect(isInWorldWindow(mk(1.498, 0.044, 0.449, 14))).toBe(false);
    // Character Creation portrait (clouds=0, nanite=0.72ms, lumenGi=1.62ms) must NOT false-pass!
    expect(isInWorldWindow(mk(0.724, 1.616, 0.0, 342))).toBe(false);
    // Real TheIsland_WP beach open world -> true
    expect(isInWorldWindow(mk(4.47, 4.2, 1.83, 190))).toBe(true);
    // Underground cave open world (clouds=0, high nanite + lumenGi) -> true
    expect(isInWorldWindow(mk(3.2, 2.1, 0.0, 220))).toBe(true);
  });
});

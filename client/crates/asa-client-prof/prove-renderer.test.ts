import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { parseProveRendererReceipt } from "../../../asa-render/tools/bench-real-shader";
import os from "node:os";
import path from "node:path";
import {
  assertCameraPoseDriftPassed,
  assertPassLadderPassed,
  assertRequiredArtifactsExist,
  buildLaunchPlan,
  missingArtifactMessage,
  PROVE_RENDERER_USAGE,
  resolveRequiredArtifacts,
  summarizeChildLogForDiagnosis,
  buildBenchReceipt,
  copyRendererOffToSnapshotRef,
  buildCrashBreadcrumbDiagnosis,
  DEFAULT_MIN_VRAM_MB,
  DEFAULT_PASS_LADDER_SPEC,
  DEFAULT_SNAPSHOT_PATH,
  SNAPSHOT_DUMP_ENV,
  snapshotRefPngPath,
  formatCrashBreadcrumbDiagnosis,
  parseCrashBreadcrumb,
  readCrashBreadcrumb,
  assertD3d12CapturePassed,
  assertParityLintPassed,
  assertRealShaderCutoverPassed,
  buildClientEnv,
  buildDxilVkTranslateArgs,
  buildParityLintArgs,
  buildRealShaderCutoverSummary,
  deriveMaxShadowPassesFromAllowlist,
  buildRealShaderLintArgs,
  CLIENT_CAMERA_OFFSETS,
  computeCameraDrift,
  createCameraSettlementState,
  extractCameraPoseFromWindow,
  filterManifestPasses,
  formatParityLintHuman,
  getRequiredSettlementWindows,
  harvestBenchSave,
  PROVE_TELEMETRY_WINDOW_MS,
  PROVE_WINDOWS_PER_LEGACY_WINDOW,
  resolveBenchSaveCacheDir,
  seedBenchSave,
  isCutoverTransitionWindow,
  isSteadyCutoverWindow,
  MAX_CAMERA_ROTATION_DRIFT_DEG,
  MAX_CAMERA_TRANSLATION_DRIFT_CM,
  parseCliArgs,
  parseDxilVkBatchSummary,
  parsePassLadderSpec,
  runPassLadder,
  parseRealShaderReceiptsFile,
  readCameraPoseFromMemory,
  findShadowPassPairs,
  resolveDxilVkCommand,
  resolveRendererHostDll,
  resolveRealShaderLintPngs,
  resolveFpsCapArgs,
  resolveVkPipelineDll,
  runDxilVkBatchTranslate,
  writeBenchReceiptAtomic,
  runRealShaderPixelLint,
  shortestAngleDeltaDeg,
  shouldRecaptureOffAfterRollback,
  stepCameraSettlement,
  validateCameraPoseDrift,
  type BenchTelemetryWindow,
  type CameraPose,
  type D3d12CaptureManifest,
  type MemoryReader,
  type ParityLintSummary,
  type RealShaderPassReceiptsFile,
} from "./prove-renderer";
import {
  backfillHistoricalRuns, buildProgressRecord, countDataPoints, detectRegressions,
  emptyProgressRecord, formatTestImageName, isActiveCutoverWindow, nextRunNumber, parseClientLog,
  readProgressHistory, recordProgressSnapshot, resolveProgressDir,
  type ProgressRecord,
} from "./prove-renderer/progress";

function mkPose(overrides: Partial<CameraPose> = {}): CameraPose {
  return {
    x: -142500,
    y: 231800,
    z: -13850,
    pitch: -6.5,
    yaw: 112.25,
    roll: 0.0,
    fov: 90,
    spawned: true,
    source: "process_memory",
    ...overrides,
  };
}

function createVirtualMemory(chunks: Array<{ addr: bigint; buf: Buffer }>): MemoryReader {
  return (address: bigint, size: number): Buffer | undefined => {
    for (const c of chunks) {
      const end = c.addr + BigInt(c.buf.length);
      if (address >= c.addr && address + BigInt(size) <= end) {
        const off = Number(address - c.addr);
        return c.buf.subarray(off, off + size);
      }
    }
    return undefined;
  };
}

describe("prove-renderer camera settlement detection", () => {
  test("skips pre-world menu and pre-spawn cove camera (island-iMUaXo regression) until pawn spawns and settles", () => {
    let state = createCameraSettlementState();
    const covePreSpawn = mkPose({ x: -180000, y: 260000, z: 4500, pitch: -24, yaw: 42, spawned: false });
    const beachWakeup1 = mkPose({ x: -142500, y: 231800, z: -13850, pitch: -22.0, yaw: 112.0, spawned: true });
    const beachSettled1 = mkPose({ x: -142500, y: 231800, z: -13850, pitch: -6.5, yaw: 112.25, spawned: true });
    const beachSettled2 = mkPose({ x: -142504, y: 231802, z: -13850, pitch: -6.4, yaw: 112.35, spawned: true });

    // 1. Loading / character creation menu (not in world)
    let res = stepCameraSettlement(state, { inWorld: false, camera: null, windowIndex: 5 });
    expect(res.action).toBe("wait_in_world");
    expect(res.state.settled).toBe(false);
    state = res.state;

    // 2. Pre-spawn cove camera where isInWorldWindow() fires true, but AcknowledgedPawn == 0
    for (const win of [8, 9, 10]) {
      res = stepCameraSettlement(state, { inWorld: true, camera: covePreSpawn, windowIndex: win });
      expect(res.action).toBe("wait_spawn");
      expect(res.state.settled).toBe(false);
      state = res.state;
    }
    expect(state.preSpawnSkipped).toBe(3);

    // 3. Player spawns onto beach (first spawned window -> not settled yet)
    res = stepCameraSettlement(state, { inWorld: true, camera: beachWakeup1, windowIndex: 11 });
    expect(res.action).toBe("wait_settle");
    expect(res.state.settled).toBe(false);
    expect(res.state.stableWindows).toBe(1);
    state = res.state;

    // 4. Wake-up animation rotates pitch by 15.5 deg (> 1.0 deg) -> resets stability counter
    res = stepCameraSettlement(state, { inWorld: true, camera: beachSettled1, windowIndex: 12 });
    expect(res.action).toBe("wait_settle");
    expect(res.state.settled).toBe(false);
    expect(res.state.unsettledSkipped).toBe(1);
    expect(res.state.stableWindows).toBe(1);
    state = res.state;

    // 5. Next consecutive window stays within <= 50 cm and <= 1.0 deg -> settled!
    res = stepCameraSettlement(state, { inWorld: true, camera: beachSettled2, windowIndex: 13 });
    expect(res.action).toBe("settled");
    expect(res.state.settled).toBe(true);
    expect(res.state.stableWindows).toBe(2);
    expect(res.state.settledAtWindow).toBe(13);
    expect(res.state.settledCamera).toEqual(beachSettled2);
  });

  test("handles missing/zero camera poses and yaw 360->0 wraparound cleanly during settlement", () => {
    let state = createCameraSettlementState();
    const zeroPose = mkPose({ x: 0, y: 0, z: 0 });
    let res = stepCameraSettlement(state, { inWorld: true, camera: zeroPose, windowIndex: 1 });
    expect(res.action).toBe("wait_camera");
    expect(res.state.preSpawnSkipped).toBe(1);
    state = res.state;

    const p1 = mkPose({ yaw: 359.7 });
    const p2 = mkPose({ yaw: 0.1 }); // 0.4 deg delta across 360 wrap
    res = stepCameraSettlement(state, { inWorld: true, camera: p1, windowIndex: 2 });
    expect(res.action).toBe("wait_settle");
    state = res.state;

    res = stepCameraSettlement(state, { inWorld: true, camera: p2, windowIndex: 3 });
    expect(res.action).toBe("settled");
    expect(res.state.settled).toBe(true);
    expect(res.driftFromPrev?.rotationDeg).toBeCloseTo(0.4, 5);
  });

  test("smoke mode settles on first valid spawned window when requiredStableWindows=1", () => {
    const state = createCameraSettlementState();
    const res = stepCameraSettlement(
      state,
      { inWorld: true, camera: mkPose(), windowIndex: 7 },
      { requiredStableWindows: 1 },
    );
    expect(res.action).toBe("settled");
    expect(res.state.settled).toBe(true);
    expect(res.state.settledAtWindow).toBe(7);
  });
});

describe("prove-renderer UE 5.8.3 memory chain & telemetry camera extraction", () => {
  function buildCameraMemoryFixture(opts: {
    acknowledgedPawn: bigint;
    useViewTargetFallback?: boolean;
  }): { exeBase: bigint; reader: MemoryReader } {
    const exeBase = 0x7ff6_0000_0000n;
    const engine = 0x1_0000_0000n;
    const worldListData = 0x1_0001_0000n;
    const nonGameCtx = 0x1_0002_0000n;
    const gameCtx = 0x1_0003_0000n;
    const world = 0x1_0004_0000n;
    const gameInstance = 0x1_0005_0000n;
    const localPlayersData = 0x1_0006_0000n;
    const localPlayer = 0x1_0007_0000n;
    const pc = 0x1_0008_0000n;
    const camMgr = 0x1_0009_0000n;
    const viewTarget = 0x1_000a_0000n;

    const gEngineSlot = Buffer.alloc(8);
    gEngineSlot.writeBigUInt64LE(engine, 0);

    const engineBuf = Buffer.alloc(0x1300);
    engineBuf.writeBigUInt64LE(worldListData, Number(CLIENT_CAMERA_OFFSETS.ENGINE_WORLD_LIST));
    engineBuf.writeUInt32LE(2, Number(CLIENT_CAMERA_OFFSETS.ENGINE_WORLD_LIST) + 8);
    engineBuf.writeUInt32LE(4, Number(CLIENT_CAMERA_OFFSETS.ENGINE_WORLD_LIST) + 12);

    const worldListBuf = Buffer.alloc(16);
    worldListBuf.writeBigUInt64LE(nonGameCtx, 0);
    worldListBuf.writeBigUInt64LE(gameCtx, 8);

    const nonGameCtxBuf = Buffer.alloc(0x300);
    nonGameCtxBuf[0] = 0; // EWorldType::None

    const gameCtxBuf = Buffer.alloc(0x300);
    gameCtxBuf[0] = 1; // EWorldType::Game
    gameCtxBuf.writeBigUInt64LE(world, Number(CLIENT_CAMERA_OFFSETS.WORLD_CONTEXT_CURRENT_WORLD));

    const worldBuf = Buffer.alloc(0x600);
    worldBuf.writeBigUInt64LE(gameInstance, Number(CLIENT_CAMERA_OFFSETS.WORLD_OWNING_GAME_INSTANCE));

    const giBuf = Buffer.alloc(0x100);
    giBuf.writeBigUInt64LE(localPlayersData, Number(CLIENT_CAMERA_OFFSETS.GAME_INSTANCE_LOCAL_PLAYERS));
    giBuf.writeUInt32LE(1, Number(CLIENT_CAMERA_OFFSETS.GAME_INSTANCE_LOCAL_PLAYERS) + 8);
    giBuf.writeUInt32LE(1, Number(CLIENT_CAMERA_OFFSETS.GAME_INSTANCE_LOCAL_PLAYERS) + 12);

    const lpArrayBuf = Buffer.alloc(8);
    lpArrayBuf.writeBigUInt64LE(localPlayer, 0);

    const lpBuf = Buffer.alloc(0x100);
    lpBuf.writeBigUInt64LE(pc, Number(CLIENT_CAMERA_OFFSETS.PLAYER_CONTROLLER));

    const pcBuf = Buffer.alloc(0x600);
    pcBuf.writeBigUInt64LE(opts.acknowledgedPawn, Number(CLIENT_CAMERA_OFFSETS.PC_ACKNOWLEDGED_PAWN));
    pcBuf.writeBigUInt64LE(camMgr, Number(CLIENT_CAMERA_OFFSETS.PC_PLAYER_CAMERA_MANAGER));

    const camMgrBuf = Buffer.alloc(0x2000);
    camMgrBuf.writeBigUInt64LE(viewTarget, Number(CLIENT_CAMERA_OFFSETS.PCM_VIEW_TARGET_TARGET));
    const povOffset = Number(
      opts.useViewTargetFallback ? CLIENT_CAMERA_OFFSETS.PCM_VIEW_TARGET_POV : CLIENT_CAMERA_OFFSETS.PCM_CAMERA_CACHE_POV,
    );
    camMgrBuf.writeDoubleLE(-142512.5, povOffset);
    camMgrBuf.writeDoubleLE(231845.25, povOffset + 8);
    camMgrBuf.writeDoubleLE(-13840.75, povOffset + 16);
    camMgrBuf.writeDoubleLE(-5.25, povOffset + 24);
    camMgrBuf.writeDoubleLE(114.5, povOffset + 32);
    camMgrBuf.writeDoubleLE(0.0, povOffset + 40);
    camMgrBuf.writeFloatLE(90.0, povOffset + 48);

    const reader = createVirtualMemory([
      { addr: exeBase + CLIENT_CAMERA_OFFSETS.GENGINE_RVA, buf: gEngineSlot },
      { addr: engine, buf: engineBuf },
      { addr: worldListData, buf: worldListBuf },
      { addr: nonGameCtx, buf: nonGameCtxBuf },
      { addr: gameCtx, buf: gameCtxBuf },
      { addr: world, buf: worldBuf },
      { addr: gameInstance, buf: giBuf },
      { addr: localPlayersData, buf: lpArrayBuf },
      { addr: localPlayer, buf: lpBuf },
      { addr: pc, buf: pcBuf },
      { addr: camMgr, buf: camMgrBuf },
    ]);
    return { exeBase, reader };
  }

  test("reads spawned camera POV and AcknowledgedPawn from UE 5.8.3 memory chain", () => {
    const pawnPtr = 0x2_0000_1234n;
    const { exeBase, reader } = buildCameraMemoryFixture({ acknowledgedPawn: pawnPtr });
    const pose = readCameraPoseFromMemory(reader, exeBase, 14);
    expect(pose).not.toBeNull();
    expect(pose?.spawned).toBe(true);
    expect(pose?.acknowledgedPawn).toBe("0x200001234");
    expect(pose?.x).toBeCloseTo(-142512.5, 5);
    expect(pose?.y).toBeCloseTo(231845.25, 5);
    expect(pose?.z).toBeCloseTo(-13840.75, 5);
    expect(pose?.pitch).toBeCloseTo(-5.25, 5);
    expect(pose?.yaw).toBeCloseTo(114.5, 5);
    expect(pose?.fov).toBeCloseTo(90.0, 5);
    expect(pose?.window).toBe(14);
  });

  test("marks pre-spawn camera as spawned=false when AcknowledgedPawn is null and supports ViewTarget.POV fallback", () => {
    const { exeBase, reader } = buildCameraMemoryFixture({
      acknowledgedPawn: 0n,
      useViewTargetFallback: true,
    });
    const pose = readCameraPoseFromMemory(reader, exeBase, 8);
    expect(pose).not.toBeNull();
    expect(pose?.spawned).toBe(false);
    expect(pose?.acknowledgedPawn).toBe("0x0");
    expect(pose?.x).toBeCloseTo(-142512.5, 5);
  });

  test("extracts telemetry camera pose from flat or tuple fields", () => {
    const rec = {
      event: "window" as const,
      win: 12,
      frames: 120,
      gpu_ms: 15,
      vram_local_mb: 5000,
      camera: { location: [-1000, 2000, -300] as [number, number, number], rotation: [-3, 95, 0] as [number, number, number], spawned: true },
    } as Parameters<typeof extractCameraPoseFromWindow>[0];
    const pose = extractCameraPoseFromWindow(rec);
    expect(pose).not.toBeNull();
    expect(pose?.source).toBe("telemetry");
    expect(pose?.x).toBe(-1000);
    expect(pose?.yaw).toBe(95);
    expect(pose?.spawned).toBe(true);
  });
});

describe("prove-renderer camera pose drift validation (<=50 cm / <=1.0 deg)", () => {
  test("passes when translation drift <= 50 cm and rotation drift <= 1.0 deg including wraparound", () => {
    const off = mkPose({ x: 1000, y: 2000, z: 300, pitch: -5.0, yaw: 359.6, roll: 0.0 });
    const on = mkPose({ x: 1030, y: 2040, z: 300, pitch: -5.6, yaw: 0.4, roll: 0.0 }); // 50.0 cm, sqrt(0.6^2 + 0.8^2)=1.0 deg
    const report = validateCameraPoseDrift(off, on);
    expect(report.passed).toBe(true);
    expect(report.translationCm).toBeCloseTo(MAX_CAMERA_TRANSLATION_DRIFT_CM, 6);
    expect(report.rotationDeg).toBeCloseTo(MAX_CAMERA_ROTATION_DRIFT_DEG, 6);
    expect(shortestAngleDeltaDeg(359.6, 0.4)).toBeCloseTo(0.8, 6);
    expect(shouldRecaptureOffAfterRollback(off, on)).toBe(false);
    expect(() => assertCameraPoseDriftPassed(report)).not.toThrow();
  });

  test("fails when translation drift exceeds 50 cm", () => {
    const off = mkPose({ x: 1000, y: 2000, z: 300 });
    const on = mkPose({ x: 1050.5, y: 2000, z: 300 });
    const report = validateCameraPoseDrift(off, on);
    expect(report.passed).toBe(false);
    expect(report.translationCm).toBeCloseTo(50.5, 4);
    expect(report.reason).toContain("translation drift 50.50 cm > 50.00 cm");
    expect(shouldRecaptureOffAfterRollback(off, on)).toBe(true);
    expect(() => assertCameraPoseDriftPassed(report)).toThrow(/translation drift 50\.50 cm/);
  });

  test("fails when rotation drift exceeds 1.0 deg (single axis or combined 3D)", () => {
    const off = mkPose({ pitch: -5.0, yaw: 112.0, roll: 0.0 });
    const onYaw = mkPose({ pitch: -5.0, yaw: 113.1, roll: 0.0 });
    const rYaw = validateCameraPoseDrift(off, onYaw);
    expect(rYaw.passed).toBe(false);
    expect(rYaw.rotationDeg).toBeCloseTo(1.1, 4);
    expect(() => assertCameraPoseDriftPassed(rYaw)).toThrow(/rotation drift/);

    const onCombined = mkPose({ pitch: -5.8, yaw: 112.8, roll: 0.0 }); // hypot(0.8, 0.8) = 1.131 deg
    const rComb = validateCameraPoseDrift(off, onCombined);
    expect(rComb.passed).toBe(false);
    expect(computeCameraDrift(off, onCombined).rotationDeg).toBeGreaterThan(1.0);
  });

  test("fails when offCamera is pre-spawn (island-iMUaXo cove vs beach) or missing", () => {
    const preSpawn = mkPose({ spawned: false });
    const spawned = mkPose({ spawned: true });
    const rPre = validateCameraPoseDrift(preSpawn, spawned);
    expect(rPre.passed).toBe(false);
    expect(rPre.reason).toContain("pre-spawn camera");
    expect(shouldRecaptureOffAfterRollback(preSpawn, spawned)).toBe(true);

    const rMissing = validateCameraPoseDrift(null, spawned);
    expect(rMissing.passed).toBe(false);
    expect(rMissing.reason).toContain("missing or invalid offCamera");
  });
});

describe("prove-renderer --capture-d3d12 CLI, env wiring & ark-dxil-vk summary", () => {
  test("parses --capture-d3d12 with --pass-filter and --rt-readback and rejects --cutover conflict", () => {
    const parsed = parseCliArgs(
      ["--capture-d3d12", "--pass-filter", "BasePass", "--rt-readback", "--capture-frame-index", "120"],
      { ASA_RUST_RENDERER_CUTOVER: "1" },
    );
    expect(parsed.captureD3d12).toBe(true);
    expect(parsed.cutoverMode).toBe(false);
    expect(parsed.passFilter).toBe("BasePass");
    expect(parsed.rtReadback).toBe(true);
    expect(parsed.captureFrameIndex).toBe(120);

    const eqForm = parseCliArgs(["--capture-d3d12", "--pass-filter=LumenGI"], {});
    expect(eqForm.passFilter).toBe("LumenGI");

    expect(() => parseCliArgs(["--capture-d3d12", "--cutover"], {})).toThrow(/PresentChecked/);
    expect(() => parseCliArgs(["--capture-d3d12", "--pass-filter"], {})).toThrow(/requires a value/);
  });

  test("wires ASA_CAPTURE_D3D12_FRAME=1 and ASA_CAPTURE_D3D12_OUT cleanly without cutover hooks", () => {
    const runDir = path.join("C:", "runs", "island-test");
    const env = buildClientEnv({
      outputDir: runDir,
      hostDll: "C:/host.dll",
      sidecarPath: path.join(runDir, "asa_opt_override.env"),
      telemetryPath: path.join(runDir, "asa_client_prof.jsonl"),
      parityAuditPath: path.join(runDir, "parity-audit.json"),
      cli: {
        cutoverMode: false,
        captureD3d12: true,
        passFilter: "BasePass",
        rtReadback: true,
        captureFrameIndex: 75,
      },
      parentEnv: { ASA_CAPTURE_D3D12_MIN_WORLD_FRAMES: "180" },
    });

    expect(env.ASA_CAPTURE_D3D12_FRAME).toBe("1");
    expect(env.ASA_CAPTURE_D3D12_OUT).toBe(path.join(runDir, "d3d12-capture"));
    expect(env.ASA_CAPTURE_PASS_FILTER).toBe("BasePass");
    expect(env.ASA_CAPTURE_RT_READBACK).toBe("1");
    expect(env.ASA_CAPTURE_D3D12_PASS_FILTER).toBeUndefined();
    expect(env.ASA_CAPTURE_D3D12_RT_READBACK).toBeUndefined();
    expect(env.ASA_CAPTURE_D3D12_FRAME_INDEX).toBe("75");
    expect(env.ASA_CAPTURE_D3D12_MIN_WORLD_FRAMES).toBe("180");
    expect(env.ASA_RUST_RENDERER).toBe("0");
    expect(env.ASA_RUST_RENDERER_CUTOVER).toBe("0");
    expect(env.ASA_PROF_RUN).toBe("d3d12_capture");
  });

  test("builds ark-dxil-vk translate args without invalid --json flag and parses summary JSON", () => {
    const args = buildDxilVkTranslateArgs("C:/run/d3d12-capture/shaders", "C:/run/spirv", "C:/run/spirv/summary.json");
    expect(args).toEqual([
      "translate",
      "C:/run/d3d12-capture/shaders",
      "--out",
      "C:/run/spirv",
      "--validate",
      "--summary-out",
      "C:/run/spirv/summary.json",
    ]);
    expect(args).not.toContain("--json");

    const parsed = parseDxilVkBatchSummary(`info: translating...\n${JSON.stringify({
      backend: "vkd3d-proton/dxil-spirv-c",
      dxil_spirv_version: "2.80.0",
      validate_requested: true,
      total: 42,
      translated: 42,
      failed: 0,
      validated: 42,
      validation_failed: 0,
      by_stage: { compute: 20, vertex: 11, pixel: 11 },
      by_shader_model: { "6.6": 30, "6.0": 12 },
    })}`);
    expect(parsed.total).toBe(42);
    expect(parsed.validated).toBe(42);
    expect(parsed.by_stage.compute).toBe(20);
    expect(parsed.by_shader_model["6.6"]).toBe(30);
    expect(() => parseDxilVkBatchSummary("not json")).toThrow(/no JSON summary/);
  });

  test("filters manifest RDG passes and runs batch translation end-to-end against temp capture dir", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-d3d12-"));
    try {
      const captureDir = path.join(tmp, "d3d12-capture");
      const shadersDir = path.join(captureDir, "shaders");
      const passesDir = path.join(captureDir, "passes");
      const spirvDir = path.join(tmp, "spirv");
      mkdirSync(shadersDir, { recursive: true });
      mkdirSync(passesDir, { recursive: true });
      writeFileSync(path.join(shadersDir, "aa11.dxil"), Buffer.from("DXBC"));
      writeFileSync(path.join(shadersDir, "bb22.dxil"), Buffer.from("DXBC"));
      writeFileSync(path.join(captureDir, "rt_basepass.png"), Buffer.from("PNG"));
      writeFileSync(path.join(passesDir, "0_rt_R16G16B16A16_FLOAT_1.png"), Buffer.from("PNG"));

      const manifest: D3d12CaptureManifest = {
        schema_version: 1,
        frame_index: 305,
        world_active: true,
        summary: {
          total_passes: 3,
          total_draws: 140,
          total_dispatches: 28,
          total_dispatch_mesh: 12,
          total_execute_indirect: 4,
          unique_shaders: 2,
          unique_root_signatures: 1,
          unique_psos: 2,
        },
        psos: [
          { pso_hash: "pso1", kind: "graphics", shaders: { vs: "aa11", ps: "bb22" } },
          { pso_hash: "pso2", kind: "compute", shaders: { cs: "cc33" } },
        ],
        passes: [
          { pass_index: 0, name: "BasePass", path: "Scene/BasePass", depth: 2, pso_hashes: ["pso1"] },
          { pass_index: 1, name: "LumenGI", path: "Scene/LumenGI", depth: 2, pso_hashes: ["pso2"] },
          { pass_index: 2, name: "BasePassVelocity", path: "Scene/BasePassVelocity", depth: 2, pso_hashes: ["pso1"] },
        ],
      };
      writeFileSync(path.join(captureDir, "manifest.json"), JSON.stringify(manifest, null, 2));

      const filtered = filterManifestPasses(manifest, "basepass");
      expect(filtered.totalRdgPasses).toBe(3);
      expect(filtered.matchedPasses.map((p) => p.name)).toEqual(["BasePass", "BasePassVelocity"]);
      expect(filtered.matchedShaderHashes).toEqual(["aa11", "bb22"]);

      const mockScript = path.join(tmp, "mock-dxil-vk.ts");
      writeFileSync(
        mockScript,
        `import { writeFileSync } from "node:fs";
const idx = process.argv.indexOf("--summary-out");
const payload = {
  backend: "vkd3d-proton/dxil-spirv-c",
  dxil_spirv_version: "2.80.0",
  validate_requested: process.argv.includes("--validate"),
  total: 2, translated: 2, failed: 0, validated: 2, validation_failed: 0,
  by_stage: { vertex: 1, pixel: 1 }, by_shader_model: { "6.6": 2 },
};
const json = JSON.stringify(payload);
if (idx >= 0) writeFileSync(process.argv[idx + 1]!, json);
console.log(json);
`,
      );

      const summary = runDxilVkBatchTranslate({
        captureDir,
        spirvOutDir: spirvDir,
        passFilter: "BasePass",
        rtReadback: true,
        command: [process.execPath, mockScript],
      });

      expect(summary.frameIndex).toBe(305);
      expect(summary.worldActive).toBe(true);
      expect(summary.rdgPassCount).toBe(3);
      expect(summary.matchedRdgPassCount).toBe(2);
      expect(summary.matchedPassNames).toEqual(["Scene/BasePass", "Scene/BasePassVelocity"]);
      expect(summary.matchedShaderCount).toBe(2);
      expect(summary.rtReadbackFiles).toEqual([
        path.join(captureDir, "rt_basepass.png"),
        path.join(passesDir, "0_rt_R16G16B16A16_FLOAT_1.png"),
      ]);
      expect(summary.translation.total).toBe(2);
      expect(summary.translation.translated).toBe(2);
      expect(summary.translation.failed).toBe(0);
      expect(summary.translation.validated).toBe(2);
      expect(summary.translation.byStage).toEqual({ vertex: 1, pixel: 1 });
      expect(summary.translation.byShaderModel).toEqual({ "6.6": 2 });
      expect(() => assertD3d12CapturePassed(summary, false)).not.toThrow();

      const failedSummary = {
        ...summary,
        translation: { ...summary.translation, failed: 1, translated: 1, validated: 1, exitCode: 1 },
      };
      expect(() => assertD3d12CapturePassed(failedSummary, false)).toThrow(/1\/2 shaders failed/);
      expect(() => assertD3d12CapturePassed(failedSummary, true)).not.toThrow();

      const valFailedSummary = {
        ...summary,
        translation: { ...summary.translation, validationFailed: 1, validated: 1, exitCode: 1 },
      };
      expect(() => assertD3d12CapturePassed(valFailedSummary, false)).toThrow(/1\/2 SPIR-V modules failed validation/);

      const emptySummary = {
        ...summary,
        translation: { ...summary.translation, total: 0, translated: 0, validated: 0 },
      };
      expect(() => assertD3d12CapturePassed(emptySummary, false)).toThrow(/0 captured \.dxil shaders/);

      // Verify resolveDxilVkCommand prefers compiled crate binary over cargo run fallback.
      const fakeRepo = path.join(tmp, "repo");
      const fakeBinDir = path.join(fakeRepo, "crates", "ark-dxil-vk", "target", "release");
      expect(resolveDxilVkCommand(fakeRepo)[0]).toBe("cargo");
      mkdirSync(fakeBinDir, { recursive: true });
      const fakeBin = path.join(fakeBinDir, "ark-dxil-vk.exe");
      writeFileSync(fakeBin, "");
      expect(resolveDxilVkCommand(fakeRepo)).toEqual([fakeBin]);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

describe("prove-renderer strict E009/E010 lint gate & cutover state assertions", () => {
  test("builds --strict parity lint args with native/vulkan/baseline PNGs", () => {
    const args = buildParityLintArgs("C:/run/parity-audit.json", {
      nativePngPath: "C:/run/renderer-off.png",
      vulkanPngPath: "C:/run/renderer-cutover-on.png",
      baselinePngPath: "C:/baseline/renderer-cutover-on.png",
      json: true,
    });
    expect(args).toEqual([
      "check",
      "C:/run/parity-audit.json",
      "--strict",
      "--native-png",
      "C:/run/renderer-off.png",
      "--vulkan-png",
      "C:/run/renderer-cutover-on.png",
      "--baseline-png",
      "C:/baseline/renderer-cutover-on.png",
      "--json",
    ]);
  });

  test("enforces E009 missing-evidence and E010 pixel diff strict failures unless --allow-lint-fail", () => {
    const passSummary: ParityLintSummary = {
      auditPath: "C:/run/parity-audit.json",
      exitCode: 0,
      strictFailed: false,
      errorCount: 0,
      warningCount: 0,
      errorCodes: [],
    };
    expect(() => assertParityLintPassed(passSummary, false)).not.toThrow();

    const e009Summary: ParityLintSummary = {
      auditPath: "C:/run/parity-audit.json",
      missing: true,
      strictFailed: true,
      errorCount: 1,
      errorCodes: ["E009"],
    };
    expect(() => assertParityLintPassed(e009Summary, false)).toThrow(/E009/);
    expect(() => assertParityLintPassed(e009Summary, true)).not.toThrow();

    const e010Summary: ParityLintSummary = {
      auditPath: "C:/run/parity-audit.json",
      exitCode: 1,
      strictFailed: true,
      errorCount: 1,
      errorCodes: ["E010"],
      pixelDiff: {
        width: 1920,
        height: 1080,
        failing_tile_count: 64,
        whole_frame: {
          delta_e_mean: 31.13,
          delta_e_p95: 66.59,
          delta_e_max: 175.75,
          ssim: 0.2828,
          luma_hist_jsd: 0.1404,
          chroma_hist_jsd: 0.1558,
          hf_ratio: 1.939,
          luma_mean_delta: -11.36,
          highlight_clip_delta_pct: 2.38,
        },
      },
    };
    expect(() => assertParityLintPassed(e010Summary, false)).toThrow(/E010/);
    expect(() => assertParityLintPassed(e010Summary, true)).not.toThrow();
  });

  test("distinguishes transition cutover window from steady Vulkan cutover window", () => {
    const mkWin = (cutoverFrames: number, gpuMs: number) => ({
      event: "window" as const,
      win: 21,
      frames: 100,
      gpu_ms: gpuMs,
      vram_local_mb: 5000,
      rust_renderer: {
        stage: "cutover_active",
        enabled: true,
        cutover: {
          desired: true,
          bound: true,
          active_mode: 2,
          cutover_frames: cutoverFrames,
          skip_cleanup_acks: cutoverFrames,
          fallback_events: 0,
          last_fallback_reason: 0,
          resize_epoch: 0,
          slate_draws: 40,
          direct_swapchain_share: true,
          gpu_ms: gpuMs,
          cull_ms: 0.2,
          submit_ms: 0.1,
          total_presents: 200,
          stock_bypasses: 0,
          last_error: null,
        },
      },
    }) as Parameters<typeof isCutoverTransitionWindow>[0];

    expect(isCutoverTransitionWindow(mkWin(1, 0))).toBe(true);
    expect(isSteadyCutoverWindow(mkWin(1, 0))).toBe(false);
    expect(isSteadyCutoverWindow(mkWin(25, 1.8))).toBe(true);
  });
});

describe("prove-renderer --real-shader-cutover CLI, env wiring, receipts & E010 lint", () => {
  test("parses --real-shader-cutover with --shadow-verify, --max-shadow-passes and --pass-filter and rejects conflicts", () => {
    const parsed = parseCliArgs(
      [
        "--real-shader-cutover",
        "--shadow-verify",
        "--max-shadow-passes",
        "12",
        "--pass-filter",
        "rt_R11G11B10_FLOAT,compute_",
        "--vk-pipeline-dll",
        "C:/dlls/ark_vk_pipeline.dll",
      ],
      { ASA_RUST_RENDERER_CUTOVER: "1" },
    );
    expect(parsed.realShaderCutover).toBe(true);
    expect(parsed.shadowVerify).toBe(true);
    expect(parsed.maxShadowPasses).toBe(12);
    expect(parsed.cutoverMode).toBe(false);
    expect(parsed.captureD3d12).toBe(false);
    expect(parsed.passFilter).toBe("rt_R11G11B10_FLOAT,compute_");
    expect(parsed.vkPipelineDllPath).toBe("C:/dlls/ark_vk_pipeline.dll");

    // --shadow-verify implies --real-shader-cutover and supports --max-shadow-passes=N syntax.
    const implied = parseCliArgs(["--shadow-verify", "--max-shadow-passes=6"], {});
    expect(implied.realShaderCutover).toBe(true);
    expect(implied.shadowVerify).toBe(true);
    expect(implied.maxShadowPasses).toBe(6);

    const fromEnv = parseCliArgs([], {
      ASA_REAL_SHADER_CUTOVER: "1",
      ASA_REAL_SHADER_SHADOW_MODE: "1",
      ASA_REAL_SHADER_MAX_SHADOW_PASSES: "4",
    });
    expect(fromEnv.realShaderCutover).toBe(true);
    expect(fromEnv.shadowVerify).toBe(true);
    expect(fromEnv.maxShadowPasses).toBe(4);
    expect(fromEnv.cutoverMode).toBe(false);

    // Real-shader cutover always requires full 2-window camera settlement even with --smoke.
    expect(getRequiredSettlementWindows({ smoke: true, realShaderCutover: true })).toBe(2);
    expect(getRequiredSettlementWindows({ smoke: false, realShaderCutover: true })).toBe(2);
    expect(getRequiredSettlementWindows({ smoke: true, realShaderCutover: false })).toBe(1);

    expect(() => parseCliArgs(["--real-shader-cutover", "--cutover"], {})).toThrow(/legacy --cutover/);
    expect(() => parseCliArgs(["--real-shader-cutover", "--capture-d3d12"], {})).toThrow(/--capture-d3d12/);
    expect(() => parseCliArgs(["--shadow-verify", "--cutover"], {})).toThrow(/--shadow-verify requires/);
    expect(() => parseCliArgs(["--real-shader-cutover", "--max-shadow-passes", "-1"], {})).toThrow(/invalid --max-shadow-passes/);
  });

  test("scales ASA_REAL_SHADER_MAX_SHADOW_PASSES from a seq= allowlist (Phase 2 Track 3e)", () => {
    expect(deriveMaxShadowPassesFromAllowlist("seq=0..60")).toBe(61);
    expect(deriveMaxShadowPassesFromAllowlist("seq=5")).toBe(1);
    expect(deriveMaxShadowPassesFromAllowlist("seq=0..4,10..19")).toBe(15);
    expect(deriveMaxShadowPassesFromAllowlist("seq=0..999")).toBe(64);
    expect(deriveMaxShadowPassesFromAllowlist("class=sky")).toBeUndefined();
    expect(deriveMaxShadowPassesFromAllowlist("seq=9..2")).toBeUndefined();

    const derived = parseCliArgs(
      ["--real-shader-cutover", "--shadow-verify", "--pass-allowlist", "seq=0..60"],
      {},
    );
    expect(derived.maxShadowPasses).toBe(61);

    // Explicit env / CLI values always win over the derivation.
    const fromEnv = parseCliArgs(
      ["--real-shader-cutover", "--shadow-verify", "--pass-allowlist", "seq=0..60"],
      { ASA_REAL_SHADER_MAX_SHADOW_PASSES: "4" },
    );
    expect(fromEnv.maxShadowPasses).toBe(4);
    const fromCli = parseCliArgs(
      ["--real-shader-cutover", "--shadow-verify", "--pass-allowlist", "seq=0..60", "--max-shadow-passes=3"],
      {},
    );
    expect(fromCli.maxShadowPasses).toBe(3);
  });

  test("wires ASA_REAL_SHADER_CUTOVER=1, ASA_REAL_SHADER_SHADOW_MODE=1, ASA_REAL_SHADER_MAX_SHADOW_PASSES and --pass-filter cleanly", () => {
    const runDir = path.join("C:", "runs", "island-real-vk");
    const deployedDll = path.join(runDir, "game", "ShooterGame", "Binaries", "Win64", "ark_vk_pipeline.dll");
    const receiptsPath = path.join(runDir, "pass_receipts.json");
    const env = buildClientEnv({
      outputDir: runDir,
      hostDll: "C:/legacy-host.dll",
      sidecarPath: path.join(runDir, "asa_opt_override.env"),
      telemetryPath: path.join(runDir, "asa_client_prof.jsonl"),
      parityAuditPath: path.join(runDir, "parity-audit.json"),
      vkPipelineDll: deployedDll,
      receiptsOutPath: receiptsPath,
      cli: {
        cutoverMode: false,
        captureD3d12: false,
        realShaderCutover: true,
        shadowVerify: true,
        maxShadowPasses: 8,
        passFilter: "rt_R11G11B10_FLOAT,compute_",
        rtReadback: false,
      },
      parentEnv: {
        ASA_VK_PIPELINE_CACHE_DIR: "C:/vk-cache",
      },
    });

    expect(env.ASA_REAL_SHADER_CUTOVER).toBe("1");
    expect(env.ASA_REAL_SHADER_SHADOW_MODE).toBe("1");
    // --shadow-verify opts into shared-heap promotion and same-frame shadow PNG capture.
    expect(env.ASA_REAL_SHADER_PROMOTE_SHARED_HEAPS).toBe("1");
    expect(env.ASA_REAL_SHADER_SHADOW_OUT).toBe(path.join(runDir, "passes"));
    expect(env.ASA_REAL_SHADER_MAX_SHADOW_PASSES).toBe("8");
    expect(env.ASA_VK_PIPELINE_DLL).toBe(deployedDll);
    expect(env.ASA_REAL_SHADER_RECEIPTS_OUT).toBe(receiptsPath);
    expect(env.ASA_REAL_SHADER_PASS_FILTER).toBe("rt_R11G11B10_FLOAT,compute_");
    expect(env.ASA_VK_PIPELINE_CACHE_DIR).toBe("C:/vk-cache");
    expect(env.ASA_RUST_RENDERER).toBe("0");
    expect(env.ASA_RUST_RENDERER_CUTOVER).toBe("0");
    expect(env.ASA_RENDERER_HOST_PATH).toBe("");
    expect(env.ASA_PROF_RUN).toBe("real_shader_cutover");

    // Without --shadow-verify there is no promotion/capture wiring.
    const plain = buildClientEnv({
      outputDir: runDir,
      hostDll: "C:/legacy-host.dll",
      sidecarPath: path.join(runDir, "asa_opt_override.env"),
      telemetryPath: path.join(runDir, "asa_client_prof.jsonl"),
      parityAuditPath: path.join(runDir, "parity-audit.json"),
      cli: { cutoverMode: false, captureD3d12: false, realShaderCutover: true, shadowVerify: false, rtReadback: false },
      parentEnv: {},
    });
    expect(plain.ASA_REAL_SHADER_PROMOTE_SHARED_HEAPS).toBeUndefined();
    expect(plain.ASA_REAL_SHADER_SHADOW_OUT).toBeUndefined();
  });

  test("discovers same-frame shadow PNG pairs and prefers them for E010 lint", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-shadow-pairs-"));
    try {
      const passes = path.join(tmp, "passes");
      mkdirSync(passes, { recursive: true });
      writeFileSync(path.join(passes, "shadow_2_vulkan.png"), Buffer.from("PNG"));
      writeFileSync(path.join(passes, "shadow_2_native.png"), Buffer.from("PNG"));
      writeFileSync(path.join(passes, "shadow_10_vulkan.png"), Buffer.from("PNG")); // unpaired
      writeFileSync(path.join(passes, "shadow_1_native.png"), Buffer.from("PNG")); // unpaired
      writeFileSync(path.join(tmp, "shadow_0_vulkan.png"), Buffer.from("PNG"));
      writeFileSync(path.join(tmp, "shadow_0_native.png"), Buffer.from("PNG"));

      const pairs = findShadowPassPairs(tmp);
      expect(pairs.map((p) => p.index)).toEqual([0, 2]);
      expect(pairs[0]!.vulkanPngPath).toBe(path.join(tmp, "shadow_0_vulkan.png"));

      const resolved = resolveRealShaderLintPngs({
        outputDir: tmp,
        nativePngPath: path.join(tmp, "real-shader-native.png"),
        vulkanPngPath: path.join(tmp, "real-shader-cutover.png"),
      });
      expect(resolved.shadowPair?.index).toBe(0);
      expect(resolved.nativePngPath).toBe(path.join(tmp, "shadow_0_native.png"));

      // No pairs -> whole-screen fallback pair.
      const empty = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-no-pairs-"));
      try {
        const fallback = resolveRealShaderLintPngs({
          outputDir: empty,
          nativePngPath: path.join(empty, "real-shader-native.png"),
          vulkanPngPath: path.join(empty, "real-shader-cutover.png"),
        });
        expect(fallback.shadowPair).toBeNull();
        expect(fallback.nativePngPath).toContain("real-shader-native.png");
      } finally {
        rmSync(empty, { recursive: true, force: true });
      }
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("resolves compiled ark_vk_pipeline.dll and validates pass_receipts.json + telemetry summary", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-real-vk-"));
    try {
      const fakeRepo = path.join(tmp, "repo");
      const dllDir = path.join(fakeRepo, "crates", "ark-vk-pipeline", "target", "x86_64-pc-windows-msvc", "release");
      mkdirSync(dllDir, { recursive: true });
      const expectedDll = path.join(dllDir, "ark_vk_pipeline.dll");
      writeFileSync(expectedDll, "MZ");
      expect(resolveVkPipelineDll(fakeRepo)).toBe(expectedDll);

      const receiptsPayload: RealShaderPassReceiptsFile = {
        schema_version: 1,
        telemetry: {
          active: true,
          registered_psos: 4,
          skipped_mesh_psos: 80,
          cutover_passes: 1,
          shadow_passes: 2,
          native_fallback_passes: 1,
          total_vulkan_gpu_ms: 1.75,
          last_error: null,
        },
        imported_resources_active: 3,
        timeline_fence: 6,
        receipts: [
          {
            frame_index: 10,
            pass_name: "Tonemap",
            pass_signature: "PostProcess/Tonemap#aabbccdd11223344",
            pso_hash: "pso_tonemap",
            spirv_hash: "a".repeat(64),
            e010_receipt_hash: "e010_hash_1",
            decision: "PixelExactCutover",
            fallback_reason: "none",
            executed_on_vulkan: true,
            replaced_native: true,
            vulkan_gpu_ms: 0.75,
            acquire_fence_value: 1,
            signal_fence_value: 2,
            imported_resource_count: 2,
          },
          {
            frame_index: 10,
            pass_name: "SkyAtmosphere",
            pass_signature: "Scene/SkyAtmosphere#1122334455667788",
            pso_hash: "pso_sky",
            spirv_hash: "b".repeat(64),
            e010_receipt_hash: null,
            decision: "ShadowVerify",
            fallback_reason: "none",
            executed_on_vulkan: true,
            replaced_native: false,
            vulkan_gpu_ms: 0.5,
            acquire_fence_value: 3,
            signal_fence_value: 4,
            imported_resource_count: 1,
          },
          {
            frame_index: 10,
            pass_name: "Slate::DrawWindows",
            pass_signature: "Slate::DrawWindows",
            pso_hash: "pso_slate",
            spirv_hash: "",
            e010_receipt_hash: null,
            decision: "NativeOnly",
            fallback_reason: "pass_policy_native_only",
            executed_on_vulkan: false,
            replaced_native: false,
            vulkan_gpu_ms: 0,
            acquire_fence_value: 0,
            signal_fence_value: 0,
            imported_resource_count: 0,
          },
        ],
      };

      const parsed = parseRealShaderReceiptsFile(JSON.stringify(receiptsPayload));
      const summary = buildRealShaderCutoverSummary({
        receiptsPath: path.join(tmp, "pass_receipts.json"),
        pipelineDllPath: expectedDll,
        passFilter: "Tonemap,Sky",
        receiptsFile: parsed,
        telemetryWindows: [
          {
            event: "window",
            win: 15,
            frames: 60,
            gpu_ms: 8.2,
            vram_local_mb: 4800,
            real_shader_cutover: receiptsPayload.telemetry,
          } as Parameters<typeof buildRealShaderCutoverSummary>[0]["telemetryWindows"] extends Array<infer T> | undefined ? T : never,
        ],
      });

      expect(summary.active).toBe(true);
      expect(summary.registeredPsos).toBe(4);
      expect(summary.skippedMeshPsos).toBe(80);
      expect(summary.cutoverPasses).toBe(1);
      expect(summary.shadowPasses).toBe(2);
      expect(summary.nativeFallbackPasses).toBe(1);
      expect(summary.totalReceipts).toBe(3);
      expect(summary.matchedReceipts).toBe(2);
      expect(summary.vulkanExecutedReceipts).toBe(2);
      expect(summary.replacedNativeReceipts).toBe(1);
      expect(summary.fallbackReasons).toEqual({ pass_policy_native_only: 1 });
      expect(summary.uniquePassNames).toEqual(["SkyAtmosphere", "Slate::DrawWindows", "Tonemap"]);
      expect(summary.telemetryWindows).toBe(1);
      expect(() => assertRealShaderCutoverPassed(summary, false, { shadowVerify: true })).not.toThrow();

      expect(() => assertRealShaderCutoverPassed({ ...summary, active: false }, false)).toThrow(/not active/);
      expect(() => assertRealShaderCutoverPassed({ ...summary, registeredPsos: 0 }, false)).toThrow(/0 real DXIL PSOs/);
      expect(() => assertRealShaderCutoverPassed({ ...summary, lastError: "ABI mismatch" }, false)).toThrow(/ABI mismatch/);
      expect(() => assertRealShaderCutoverPassed({ ...summary, shadowPasses: 0 }, false, { shadowVerify: true })).toThrow(/0 ShadowVerify passes/);
      expect(() => assertRealShaderCutoverPassed({ ...summary, active: false }, true)).not.toThrow();
      expect(() => parseRealShaderReceiptsFile("not json")).toThrow(/no JSON object/);

      // Verify strict E009 + E010 real-shader lint args (--real-shader-receipts) and runner.
      const receiptsPath = path.join(tmp, "pass_receipts.json");
      writeFileSync(receiptsPath, JSON.stringify(receiptsPayload));
      const lintArgs = buildRealShaderLintArgs({
        receiptsPath,
        nativePngPath: path.join(tmp, "native.png"),
        vulkanPngPath: path.join(tmp, "vulkan.png"),
        json: true,
      });
      expect(lintArgs).toEqual([
        "check",
        "--strict",
        "--real-shader-receipts",
        receiptsPath,
        "--native-png",
        path.join(tmp, "native.png"),
        "--vulkan-png",
        path.join(tmp, "vulkan.png"),
        "--json",
      ]);

      const nativePng = path.join(tmp, "native.png");
      const vulkanPng = path.join(tmp, "vulkan.png");
      writeFileSync(nativePng, Buffer.from("PNG"));
      writeFileSync(vulkanPng, Buffer.from("PNG"));

      const mockLintPass = path.join(tmp, "mock-lint-pass.ts");
      writeFileSync(
        mockLintPass,
        `if (!process.argv.includes("--real-shader-receipts")) process.exit(2);
if (process.argv.includes("--json")) {
  console.log(JSON.stringify({
    capture_id: "real-vk", map_name: "TheIsland_WP", engine_version: "UE 5.8.3", frame_index: 10,
    error_count: 0, warning_count: 0,
    diagnostics: [],
    pillar_summary: [
      { pillar: "AuditEvidence", errors: 0, warnings: 0, status: "PASS" },
      { pillar: "VisualPixelDiff", errors: 0, warnings: 0, status: "PASS" }
    ],
    pixel_diff: { width: 1920, height: 1080, failing_tile_count: 0, whole_frame: { delta_e_mean: 0, delta_e_p95: 0, delta_e_max: 0, ssim: 1, luma_hist_jsd: 0, chroma_hist_jsd: 0, hf_ratio: 1, luma_mean_delta: 0, highlight_clip_delta_pct: 0 } }
  }));
  process.exit(0);
}`,
      );
      const passLint = runRealShaderPixelLint(tmp, {
        receiptsPath,
        nativePngPath: nativePng,
        vulkanPngPath: vulkanPng,
        command: [process.execPath, mockLintPass],
      });
      expect(passLint.strictFailed).toBe(false);
      expect(passLint.errorCount).toBe(0);
      expect(passLint.pixelDiff?.failing_tile_count).toBe(0);
      expect(() => assertParityLintPassed(passLint, false)).not.toThrow();

      // Real-shader E009 receipt failure must now fail strict lint (no longer silently ignored).
      const mockLintE009Fail = path.join(tmp, "mock-lint-e009-fail.ts");
      writeFileSync(
        mockLintE009Fail,
        `if (process.argv.includes("--json")) {
  console.log(JSON.stringify({
    capture_id: "real-vk", map_name: "TheIsland_WP", engine_version: "UE 5.8.3", frame_index: 10,
    error_count: 1, warning_count: 0,
    diagnostics: [{ code: "E009", slug: "missing-evidence", severity: "Error", pillar: "AuditEvidence", impact_score: 100, title: "pass_receipts.json last_error non-null" }],
    pillar_summary: [{ pillar: "AuditEvidence", errors: 1, warnings: 0, status: "FAIL" }],
    pixel_diff: { width: 1920, height: 1080, failing_tile_count: 0, whole_frame: { delta_e_mean: 0, delta_e_p95: 0, delta_e_max: 0, ssim: 1, luma_hist_jsd: 0, chroma_hist_jsd: 0, hf_ratio: 1, luma_mean_delta: 0, highlight_clip_delta_pct: 0 } }
  }));
  process.exit(1);
}`,
      );
      const failE009 = runRealShaderPixelLint(tmp, {
        receiptsPath,
        nativePngPath: nativePng,
        vulkanPngPath: vulkanPng,
        command: [process.execPath, mockLintE009Fail],
      });
      expect(failE009.strictFailed).toBe(true);
      expect(failE009.errorCodes).toContain("E009");
      expect(() => assertParityLintPassed(failE009, false)).toThrow(/E009/);

      const mockLintFail = path.join(tmp, "mock-lint-fail.ts");
      writeFileSync(
        mockLintFail,
        `if (process.argv.includes("--json")) {
  console.log(JSON.stringify({
    capture_id: "real-vk", map_name: "TheIsland_WP", engine_version: "UE 5.8.3", frame_index: 1,
    error_count: 1, warning_count: 0,
    diagnostics: [{ code: "E010", slug: "visual-pixel-diff", severity: "Error", pillar: "VisualPixelDiff", impact_score: 100, title: "pixel diff exceeded" }],
    pillar_summary: [{ pillar: "VisualPixelDiff", errors: 1, warnings: 0, status: "FAIL" }],
    pixel_diff: { width: 1920, height: 1080, failing_tile_count: 12, whole_frame: { delta_e_mean: 8.5, delta_e_p95: 20.1, delta_e_max: 54.0, ssim: 0.72, luma_hist_jsd: 0.08, chroma_hist_jsd: 0.05, hf_ratio: 1.1, luma_mean_delta: 2.0, highlight_clip_delta_pct: 0.5 } }
  }));
  process.exit(1);
}`,
      );
      const failLint = runRealShaderPixelLint(tmp, {
        receiptsPath,
        nativePngPath: nativePng,
        vulkanPngPath: vulkanPng,
        command: [process.execPath, mockLintFail],
      });
      expect(failLint.strictFailed).toBe(true);
      expect(failLint.errorCodes).toContain("E010");
      expect(() => assertParityLintPassed(failLint, false)).toThrow(/E010/);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

describe("prove-renderer crash breadcrumb, VRAM guard & pass allowlist wiring", () => {
  const breadcrumbText = [
    "phase=submit_pass",
    "phase_id=4",
    "pass_seq=42",
    "pso_hash_prefix=0xab12cd34ef567890",
    "binding_count=7",
    "resource_ptr=0x0000000020000001",
    "free_vram_mb=300",
    "submits_so_far=9",
    "exception_code=0xc0000005",
    "exception_rip=0x00007ff612345678",
    "",
  ].join("\n");

  test("parses --pass-allowlist / --min-vram-mb / --crash-breadcrumb-path (flags, = forms, env) and rejects invalid values", () => {
    const parsed = parseCliArgs(
      [
        "--real-shader-cutover",
        "--pass-allowlist", "seq=0..4;class=sky",
        "--min-vram-mb", "768",
        "--crash-breadcrumb-path", "C:/runs/crash-breadcrumb.txt",
      ],
      {},
    );
    expect(parsed.passAllowlist).toBe("seq=0..4;class=sky");
    expect(parsed.minVramMb).toBe(768);
    expect(parsed.crashBreadcrumbPath).toBe("C:/runs/crash-breadcrumb.txt");

    const eqForm = parseCliArgs(
      [
        "--real-shader-cutover",
        "--pass-allowlist=pso=ab12cd",
        "--min-vram-mb=0",
      ],
      {},
    );
    expect(eqForm.passAllowlist).toBe("pso=ab12cd");
    expect(eqForm.minVramMb).toBe(0);

    const fromEnv = parseCliArgs([], {
      ASA_REAL_SHADER_CUTOVER: "1",
      ASA_REAL_SHADER_PASS_ALLOWLIST: "seq=2,5,10",
      ASA_REAL_SHADER_MIN_VRAM_MB: "1024",
      ASA_CRASH_BREADCRUMB_PATH: "C:/env/crash-breadcrumb.txt",
    });
    expect(fromEnv.passAllowlist).toBe("seq=2,5,10");
    expect(fromEnv.minVramMb).toBe(1024);
    expect(fromEnv.crashBreadcrumbPath).toBe("C:/env/crash-breadcrumb.txt");
    expect(DEFAULT_MIN_VRAM_MB).toBe(512);

    expect(() => parseCliArgs(["--real-shader-cutover", "--min-vram-mb", "-1"], {})).toThrow(/invalid --min-vram-mb/);
    expect(() => parseCliArgs(["--real-shader-cutover", "--min-vram-mb=abc"], {})).toThrow(/invalid --min-vram-mb/);
    expect(() => parseCliArgs(["--real-shader-cutover", "--pass-allowlist="], {})).toThrow(/non-empty/);
    expect(() => parseCliArgs(["--real-shader-cutover", "--pass-allowlist"], {})).toThrow(/requires a value/);
    expect(() => parseCliArgs([], { ASA_REAL_SHADER_CUTOVER: "1", ASA_REAL_SHADER_MIN_VRAM_MB: "junk" })).toThrow(/ASA_REAL_SHADER_MIN_VRAM_MB/);
  });

  test("wires ASA_CRASH_BREADCRUMB_PATH, ASA_REAL_SHADER_PASS_ALLOWLIST and ASA_REAL_SHADER_MIN_VRAM_MB into the client env", () => {
    const runDir = path.join("C:", "runs", "guard-test");
    const env = buildClientEnv({
      outputDir: runDir,
      sidecarPath: path.join(runDir, "asa_opt_override.env"),
      telemetryPath: path.join(runDir, "asa_client_prof.jsonl"),
      cli: {
        captureD3d12: false,
        realShaderCutover: true,
        shadowVerify: true,
        passAllowlist: "seq=0..4",
        minVramMb: 768,
        crashBreadcrumbPath: path.join(runDir, "crash-breadcrumb.txt"),
        rtReadback: false,
      },
      parentEnv: {},
    });
    expect(env.ASA_CRASH_BREADCRUMB_PATH).toBe(path.join(runDir, "crash-breadcrumb.txt"));
    expect(env.ASA_REAL_SHADER_PASS_ALLOWLIST).toBe("seq=0..4");
    expect(env.ASA_REAL_SHADER_MIN_VRAM_MB).toBe("768");

    // Defaults: breadcrumb lands in the output dir; no allowlist/min-vram invented.
    const plain = buildClientEnv({
      outputDir: runDir,
      sidecarPath: path.join(runDir, "asa_opt_override.env"),
      telemetryPath: path.join(runDir, "asa_client_prof.jsonl"),
      cli: { captureD3d12: false, realShaderCutover: true, shadowVerify: false, rtReadback: false },
      parentEnv: {},
    });
    expect(plain.ASA_CRASH_BREADCRUMB_PATH).toBe(path.join(runDir, "crash-breadcrumb.txt"));
    expect(plain.ASA_REAL_SHADER_PASS_ALLOWLIST).toBeUndefined();
    expect(plain.ASA_REAL_SHADER_MIN_VRAM_MB).toBeUndefined();

    // Parent env passes through when the CLI does not override.
    const inherited = buildClientEnv({
      outputDir: runDir,
      sidecarPath: path.join(runDir, "asa_opt_override.env"),
      telemetryPath: path.join(runDir, "asa_client_prof.jsonl"),
      cli: { captureD3d12: false, realShaderCutover: true, shadowVerify: false, rtReadback: false },
      parentEnv: {
        ASA_REAL_SHADER_PASS_ALLOWLIST: "class=post_process,sky",
        ASA_REAL_SHADER_MIN_VRAM_MB: "512",
      },
    });
    expect(inherited.ASA_REAL_SHADER_PASS_ALLOWLIST).toBe("class=post_process,sky");
    expect(inherited.ASA_REAL_SHADER_MIN_VRAM_MB).toBe("512");
  });

  test("parses crash-breadcrumb.txt, formats the one-line diagnosis, and reads it back from disk", () => {
    const parsed = parseCrashBreadcrumb(breadcrumbText);
    expect(parsed.phase).toBe("submit_pass");
    expect(parsed.phase_id).toBe(4);
    expect(parsed.pass_seq).toBe(42);
    expect(parsed.pso_hash_prefix).toBe("0xab12cd34ef567890");
    expect(parsed.binding_count).toBe(7);
    expect(parsed.free_vram_mb).toBe(300);
    expect(parsed.submits_so_far).toBe(9);
    expect(parsed.exception_code).toBe("0xc0000005");

    const diagnosis = formatCrashBreadcrumbDiagnosis(parsed, 3);
    expect(diagnosis.split("\n")).toHaveLength(1);
    expect(diagnosis).toContain("phase=submit_pass");
    expect(diagnosis).toContain("pass_seq=42");
    expect(diagnosis).toContain("pso_hash=0xab12cd34ef567890");
    expect(diagnosis).toContain("free_vram_mb=300");
    expect(diagnosis).toContain("exception_code=0xc0000005");
    expect(diagnosis).toContain("exit=3");
    expect(buildCrashBreadcrumbDiagnosis(parsed, 3)).toBe(diagnosis);
    expect(formatCrashBreadcrumbDiagnosis(null, 153)).toContain("missing");
    expect(formatCrashBreadcrumbDiagnosis(null, 153)).toContain("exit=153");

    const tmp = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-breadcrumb-"));
    try {
      const breadcrumbPath = path.join(tmp, "crash-breadcrumb.txt");
      expect(readCrashBreadcrumb(breadcrumbPath)).toBeNull();
      writeFileSync(breadcrumbPath, breadcrumbText);
      const readBack = readCrashBreadcrumb(breadcrumbPath);
      expect(readBack?.phase).toBe("submit_pass");
      expect(readBack?.pass_seq).toBe(42);
      expect(formatCrashBreadcrumbDiagnosis(readBack, 3)).toBe(diagnosis);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("surfaces vram_guard_skips / pass_allowlist_filtered counters and the breadcrumb in the cutover summary", () => {
    const parsed = parseCrashBreadcrumb(breadcrumbText);
    const receiptsFile = parseRealShaderReceiptsFile(JSON.stringify({
      schema_version: 1,
      telemetry: {
        active: true,
        registered_psos: 2,
        cutover_passes: 0,
        shadow_passes: 1,
        native_fallback_passes: 3,
        total_vulkan_gpu_ms: 0.5,
        last_error: null,
        vram_guard_skips: 2,
        pass_allowlist_filtered: 3,
      },
      imported_resources_active: 0,
      timeline_fence: 1,
      receipts: [
        {
          frame_index: 1, pass_name: "SkyAtmosphere", pass_signature: "Scene/Sky#aa",
          pso_hash: "ab12cd34", spirv_hash: "s", e010_receipt_hash: null,
          decision: "NativeOnly", fallback_reason: "pass_allowlist_filtered",
          executed_on_vulkan: false, replaced_native: false, vulkan_gpu_ms: 0,
          acquire_fence_value: 0, signal_fence_value: 0, imported_resource_count: 0,
        },
      ],
    }));
    const summary = buildRealShaderCutoverSummary({
      receiptsPath: "C:/runs/pass_receipts.json",
      pipelineDllPath: "C:/dlls/ark_vk_pipeline.dll",
      passAllowlist: "class=sky",
      minVramMb: 512,
      crashBreadcrumb: parsed,
      receiptsFile,
    });
    expect(summary.vramGuardSkips).toBe(2);
    expect(summary.passAllowlistFiltered).toBe(3);
    expect(summary.passAllowlist).toBe("class=sky");
    expect(summary.minVramMb).toBe(512);
    expect(summary.crashBreadcrumb?.phase).toBe("submit_pass");
    expect(summary.crashBreadcrumbDiagnosis).toContain("phase=submit_pass");
    expect(summary.fallbackReasons).toEqual({ pass_allowlist_filtered: 1 });
  });
});

describe("prove-renderer --pass-ladder progressive ShadowVerify rungs", () => {
  const ladderBreadcrumb = [
    "phase=vk_submit",
    "phase_id=5",
    "pass_seq=7",
    "pso_hash_prefix=0xab12cd34ef567890",
    "binding_count=3",
    "free_vram_mb=4096",
    "submits_so_far=8",
    "exception_code=0xc0000005",
    "exception_rip=0x00007ff612345678",
    "",
  ].join("\n");

  test("parses default and custom ladder specs into seq=0..N rungs ending in all", () => {
    expect(DEFAULT_PASS_LADDER_SPEC).toBe("1,5,20,all");
    expect(parsePassLadderSpec()).toEqual([
      { label: "seq=0..1", maxSeq: 1, allowlist: "seq=0..1", fps: 60 },
      { label: "seq=0..5", maxSeq: 5, allowlist: "seq=0..5", fps: 60 },
      { label: "seq=0..20", maxSeq: 20, allowlist: "seq=0..20", fps: 60 },
      { label: "all", maxSeq: null, allowlist: undefined, fps: 60 },
    ]);
    expect(parsePassLadderSpec("2,all").map((r) => r.label)).toEqual(["seq=0..2", "all"]);
    expect(parsePassLadderSpec("3").map((r) => r.label)).toEqual(["seq=0..3"]);
    expect(parsePassLadderSpec("all")[0]!.maxSeq).toBeNull();

    // Non-increasing, misplaced `all`, junk, and malformed tokens all fail closed.
    for (const bad of ["5,1", "1,1", "all,5", "1,all,5", "abc", "1,,5", "-1", "1.5", "seq=0..5"]) {
      expect(() => parsePassLadderSpec(bad)).toThrow(/--pass-ladder/);
    }
  });

  test("CLI parses bare and valued --pass-ladder (space + = forms), implies ShadowVerify, and wires --out", () => {
    const bare = parseCliArgs(["--pass-ladder"], {});
    expect(bare.passLadder?.map((r) => r.label)).toEqual(["seq=0..1", "seq=0..5", "seq=0..20", "all"]);
    expect(bare.shadowVerify).toBe(true);
    expect(bare.realShaderCutover).toBe(true);
    expect(bare.passLadderSpec).toBe("");

    const valued = parseCliArgs(["--shadow-verify", "--pass-ladder", "2,all", "--out", "C:/runs/ladder.json"], {});
    expect(valued.passLadder?.map((r) => r.label)).toEqual(["seq=0..2", "all"]);
    expect(valued.outPath).toBe("C:/runs/ladder.json");

    const eqForm = parseCliArgs(["--pass-ladder=10,all", "--out=C:/runs/l2.json"], {});
    expect(eqForm.passLadder?.map((r) => r.label)).toEqual(["seq=0..10", "all"]);
    expect(eqForm.outPath).toBe("C:/runs/l2.json");

    // Ladder conflicts: capture mode, plan mode, and explicit allowlist override.
    expect(() => parseCliArgs(["--capture-d3d12", "--pass-ladder"], {})).toThrow(/--pass-ladder/);
    expect(() => parseCliArgs(["--plan", "--pass-ladder"], {})).toThrow(/--plan/);
    expect(() => parseCliArgs(["--pass-ladder", "--pass-allowlist", "seq=9"], {})).toThrow(/--pass-allowlist/);
    expect(() => parseCliArgs(["--pass-ladder=abc"], {})).toThrow(/--pass-ladder/);
    expect(() => parseCliArgs(["--pass-ladder="], {})).toThrow(/--pass-ladder/);
  });

  test("runPassLadder runs rungs in order at -FPS=60 and writes the ladder.json receipt", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-ladder-"));
    try {
      const outPath = path.join(tmp, "ladder.json");
      const seen: string[] = [];
      const receipt = runPassLadder({
        rungs: parsePassLadderSpec("1,5,all"),
        outPath,
        runRung: (rung) => {
          expect(rung.fps).toBe(60);
          seen.push(rung.label);
          return { passed: true, exitCode: 0 };
        },
      });
      expect(seen).toEqual(["seq=0..1", "seq=0..5", "all"]);
      expect(receipt).toMatchObject({
        schema_version: 1,
        mode: "pass-ladder",
        fps: 60,
        passed: true,
        failedRung: null,
        totalRungs: 3,
        completedRungs: 3,
      });
      expect(receipt.rungs[0]?.allowlist).toBe("seq=0..1");
      expect(receipt.rungs.at(-1)?.allowlist).toBeUndefined();
      const onDisk = JSON.parse(require("node:fs").readFileSync(outPath, "utf8"));
      expect(onDisk.passed).toBe(true);
      expect(onDisk.rungs).toHaveLength(3);
      expect(() => assertPassLadderPassed(receipt)).not.toThrow();
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("runPassLadder stops on the first failing rung with the 1-line breadcrumb diagnosis", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-ladder-fail-"));
    try {
      const outPath = path.join(tmp, "nested", "ladder.json");
      const seen: string[] = [];
      const receipt = runPassLadder({
        rungs: parsePassLadderSpec("1,5,20,all"),
        outPath,
        runRung: (rung) => {
          seen.push(rung.label);
          if (rung.label === "seq=0..5") {
            return { passed: false, exitCode: 3, crashBreadcrumb: ladderBreadcrumb };
          }
          return { passed: true, exitCode: 0 };
        },
      });
      expect(seen).toEqual(["seq=0..1", "seq=0..5"]);
      expect(receipt.passed).toBe(false);
      expect(receipt.failedRung).toBe("seq=0..5");
      expect(receipt.completedRungs).toBe(2);
      const diagnosis = receipt.rungs[1]!.diagnosis;
      expect(diagnosis.split("\n")).toHaveLength(1);
      expect(diagnosis).toContain("crash breadcrumb:");
      expect(diagnosis).toContain("phase=vk_submit");
      expect(diagnosis).toContain("pass_seq=7");
      expect(diagnosis).toContain("exit=3");
      expect(() => assertPassLadderPassed(receipt)).toThrow(/seq=0\.\.5/);
      expect(() => assertPassLadderPassed(receipt, true)).not.toThrow();
      const onDisk = JSON.parse(require("node:fs").readFileSync(outPath, "utf8"));
      expect(onDisk.failedRung).toBe("seq=0..5");

      // A throwing executor fails that rung in place instead of aborting the receipt.
      const threw = runPassLadder({
        rungs: parsePassLadderSpec("all"),
        runRung: () => { throw new Error("spawn failed\nboom"); },
      });
      expect(threw.passed).toBe(false);
      expect(threw.rungs[0]!.diagnosis).toBe("spawn failed boom");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

describe("prove-renderer --native-baseline / --uncapped / --out bench receipt (Phase 3 · Track 4)", () => {
  const benchWindows: BenchTelemetryWindow[] = [
    {
      frames: 100, mean_fps: 60, low_1pct_fps: 50, p50_ms: 16, p95_ms: 20, p99_ms: 25,
      hitches_25ms: 2, vram_local_mb: 4000, peak_ws_mb: 6000,
      real_shader_cutover: { vis_culled_passes: 3, vis_culled_draws: 7 },
    },
    {
      frames: 300, mean_fps: 80, low_1pct_fps: 70, p50_ms: 12, p95_ms: 16, p99_ms: 20,
      hitches_25ms: 5, vram_local_mb: 4500, peak_ws_mb: 6500,
      real_shader_cutover: { vis_culled_passes: 4, vis_culled_draws: 9 },
    },
  ];

  const passingLint: ParityLintSummary = {
    auditPath: "C:/run/parity-audit.json",
    exitCode: 0,
    strictFailed: false,
    errorCount: 0,
    warningCount: 0,
    errorCodes: [],
    pixelDiff: {
      width: 1920,
      height: 1080,
      failing_tile_count: 0,
      whole_frame: {
        delta_e_mean: 0.5, delta_e_p95: 1.2, delta_e_max: 2.0, ssim: 0.99,
        luma_hist_jsd: 0.01, chroma_hist_jsd: 0.01, hf_ratio: 1.0,
        luma_mean_delta: 0.1, highlight_clip_delta_pct: 0.0,
      },
    },
  };

  test("parses --native-baseline alone and with --uncapped/--out; defaults stay uncapped=false", () => {
    const plain = parseCliArgs(["--native-baseline"], {});
    expect(plain.nativeBaseline).toBe(true);
    expect(plain.realShaderCutover).toBe(false);
    expect(plain.captureD3d12).toBe(false);
    expect(plain.shadowVerify).toBe(false);
    expect(plain.uncapped).toBe(false);
    expect(plain.outPath).toBeUndefined();

    const full = parseCliArgs(["--native-baseline", "--uncapped", "--out", "C:/runs/native-receipt.json"], {});
    expect(full.nativeBaseline).toBe(true);
    expect(full.uncapped).toBe(true);
    expect(full.outPath).toBe("C:/runs/native-receipt.json");

    const eqForm = parseCliArgs(["--real-shader-cutover", "--uncapped", "--out=C:/runs/cutover-receipt.json"], {});
    expect(eqForm.realShaderCutover).toBe(true);
    expect(eqForm.uncapped).toBe(true);
    expect(eqForm.outPath).toBe("C:/runs/cutover-receipt.json");

    // --uncapped alone is not a run mode; --out= with no path fails closed.
    expect(() => parseCliArgs(["--uncapped"], {})).toThrow(/requires --capture-d3d12, --real-shader-cutover, --cutover, or --native-baseline/);
    expect(() => parseCliArgs(["--native-baseline", "--out="], {})).toThrow(/--out requires a non-empty path/);
    expect(() => parseCliArgs(["--native-baseline", "--out"], {})).toThrow(/--out requires a value/);
  });

  test("rejects --native-baseline combined with cutover/shadow/capture/ladder or an armed env", () => {
    expect(() => parseCliArgs(["--native-baseline", "--real-shader-cutover"], {})).toThrow(/--real-shader-cutover/);
    expect(() => parseCliArgs(["--native-baseline", "--shadow-verify"], {})).toThrow(/--shadow-verify/);
    expect(() => parseCliArgs(["--native-baseline", "--capture-d3d12"], {})).toThrow(/--capture-d3d12/);
    expect(() => parseCliArgs(["--native-baseline", "--pass-ladder"], {})).toThrow(/--pass-ladder/);
    expect(() => parseCliArgs(["--native-baseline"], { ASA_REAL_SHADER_CUTOVER: "1" })).toThrow(/ASA_REAL_SHADER_CUTOVER=1/);
  });

  test("defaults to -FPS=60 for cutover/baseline clarity proofs; --uncapped omits the cap; capture never capped", () => {
    expect(resolveFpsCapArgs({ captureD3d12: false, realShaderCutover: false, nativeBaseline: false, cutoverMode: true, uncapped: false })).toEqual(["-FPS=60"]);
    expect(resolveFpsCapArgs({ captureD3d12: false, realShaderCutover: false, nativeBaseline: false, cutoverMode: true, uncapped: true })).toEqual([]);
    expect(resolveFpsCapArgs(parseCliArgs(["--cutover"], {}))).toEqual(["-FPS=60"]);
    expect(resolveFpsCapArgs(parseCliArgs(["--cutover", "--uncapped"], {}))).toEqual([]);
    expect(resolveFpsCapArgs({ captureD3d12: false, realShaderCutover: true, nativeBaseline: false, uncapped: false })).toEqual(["-FPS=60"]);
    expect(resolveFpsCapArgs({ captureD3d12: false, realShaderCutover: true, nativeBaseline: false, uncapped: true })).toEqual([]);
    expect(resolveFpsCapArgs({ captureD3d12: false, realShaderCutover: false, nativeBaseline: true, uncapped: false })).toEqual(["-FPS=60"]);
    expect(resolveFpsCapArgs({ captureD3d12: false, realShaderCutover: false, nativeBaseline: true, uncapped: true })).toEqual([]);
    expect(resolveFpsCapArgs({ captureD3d12: true, realShaderCutover: false, nativeBaseline: false, uncapped: false })).toEqual([]);
    expect(resolveFpsCapArgs({ captureD3d12: true, realShaderCutover: false, nativeBaseline: false, uncapped: true })).toEqual([]);
  });

  test("wires stock native env: CUTOVER=0, VIS_CULL=0, no Vulkan DLL/receipts/capture vars even from an armed parent", () => {
    const runDir = path.join("C:", "runs", "native-baseline");
    const env = buildClientEnv({
      outputDir: runDir,
      sidecarPath: path.join(runDir, "asa_opt_override.env"),
      telemetryPath: path.join(runDir, "asa_client_prof.jsonl"),
      cli: { captureD3d12: false, nativeBaseline: true, rtReadback: false },
      parentEnv: {
        ASA_REAL_SHADER_CUTOVER: "1",
        ASA_REAL_SHADER_VIS_CULL: "1",
        ASA_VK_PIPELINE_DLL: "C:/armed/ark_vk_pipeline.dll",
        ASA_REAL_SHADER_RECEIPTS_OUT: "C:/armed/pass_receipts.json",
      },
    });
    expect(env.ASA_REAL_SHADER_CUTOVER).toBe("0");
    expect(env.ASA_REAL_SHADER_VIS_CULL).toBe("0");
    expect(env.ASA_PROF_RUN).toBe("native_baseline");
    expect(env.ASA_CLIENT_HOOKS).toBe("1");
    expect(env.ASA_GPU_PROF).toBe("1");
    expect(env.ASA_VK_PIPELINE_DLL).toBe("");
    expect(env.ASA_REAL_SHADER_RECEIPTS_OUT).toBe("");
    expect(env.ASA_REAL_SHADER_SHADOW_MODE).toBe("0");
    expect(env.ASA_CAPTURE_D3D12_FRAME).toBe("0");
  });

  test("builds the canonical receipt: frames-weighted FPS/frametimes, summed hitches, peak VRAM/RAM, latest vis-cull counters", () => {
    const receipt = buildBenchReceipt({
      mode: "real-shader-cutover",
      uncapped: true,
      windows: benchWindows,
      parityLint: passingLint,
      vkPipelineCacheHitPct: 42.5,
    });
    expect(receipt).toMatchObject({ schema_version: 1, mode: "real-shader-cutover", fps_capped: false, crashed: false, tdr: false });
    expect(receipt.metrics).toEqual({
      fps_avg: 75,
      fps_1pct_low: 65,
      frame_ms_p50: 13,
      frame_ms_p95: 17,
      frame_ms_p99: 21.25,
      hitch_count_gt25ms: 7,
      peak_vram_mb: 4500,
      peak_ram_mb: 6500,
      vk_pipeline_cache_hit_pct: 42.5,
      vis_culled_passes: 4,
      vis_culled_draws: 9,
    });
    expect(receipt.e010).toEqual({ passed: true, delta_e_mean: 0.5, ssim: 0.99, failed_tiles: 0 });
  });

  test("native baseline receipt uses the identity E010 verdict and zero vis-cull/cache counters", () => {
    const receipt = buildBenchReceipt({ mode: "native-baseline", windows: benchWindows.map(({ real_shader_cutover, ...w }) => w) });
    expect(receipt.mode).toBe("native-baseline");
    expect(receipt.fps_capped).toBe(true);
    expect(receipt.e010).toEqual({ passed: true, delta_e_mean: 0, ssim: 1, failed_tiles: 0 });
    expect(receipt.metrics.vis_culled_passes).toBe(0);
    expect(receipt.metrics.vis_culled_draws).toBe(0);
    expect(receipt.metrics.vk_pipeline_cache_hit_pct).toBe(0);
  });

  test("receipt fails closed: cutover without lint, no windows, unreported percentiles, non-finite cache pct", () => {
    expect(() => buildBenchReceipt({ mode: "real-shader-cutover", windows: benchWindows })).toThrow(/parityLint E010/);
    expect(() => buildBenchReceipt({ mode: "native-baseline", windows: [] })).toThrow(/mean_fps/);
    expect(() => buildBenchReceipt({
      mode: "native-baseline",
      windows: benchWindows.map(({ p99_ms, ...w }) => w),
    })).toThrow(/p99_ms/);
    expect(() => buildBenchReceipt({
      mode: "native-baseline",
      windows: benchWindows,
      vkPipelineCacheHitPct: Number.NaN,
    })).toThrow(/vkPipelineCacheHitPct/);
    expect(() => buildBenchReceipt({
      mode: "real-shader-cutover",
      windows: benchWindows,
      parityLint: { ...passingLint, strictFailed: true, errorCount: 1, errorCodes: ["E010"] },
    })).not.toThrow();
    const failed = buildBenchReceipt({
      mode: "real-shader-cutover",
      windows: benchWindows,
      parityLint: { ...passingLint, strictFailed: true, errorCount: 1, errorCodes: ["E010"] },
    });
    expect(failed.e010.passed).toBe(false);
  });

  test("--out receipt written atomically parses 1:1 through bench-real-shader's parseProveRendererReceipt", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-bench-receipt-"));
    try {
      const outPath = path.join(tmp, "nested", "step-0-native.json");
      const receipt = buildBenchReceipt({ mode: "real-shader-cutover", uncapped: true, windows: benchWindows, parityLint: passingLint });
      writeBenchReceiptAtomic(outPath, receipt);

      const raw = readFileSync(outPath, "utf8");
      const parsed = parseProveRendererReceipt(raw);
      expect(parsed.metrics).toEqual(receipt.metrics);
      expect(parsed.e010).toEqual(receipt.e010);

      // Atomic write leaves no temp siblings behind, and overwrites cleanly.
      expect(readdirSync(path.dirname(outPath))).toEqual(["step-0-native.json"]);
      writeBenchReceiptAtomic(outPath, receipt);
      expect(readdirSync(path.dirname(outPath))).toEqual(["step-0-native.json"]);
      expect(parseProveRendererReceipt(readFileSync(outPath, "utf8")).metrics.fps_avg).toBe(75);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

describe("prove-renderer pre-launch & ladder diagnostics potholes", () => {
  test("missing asa-client-stream.exe is caught in pre with the build-live-dlls hint", () => {
    const streamExe = path.join("C:", "artifacts", "asa-client-stream.exe");
    const files = resolveRequiredArtifacts({
      realShaderCutover: true,
      vkPipelineDll: path.join("C:", "artifacts", "ark_vk_pipeline.dll"),
      loaderDll: path.join("C:", "artifacts", "asa_client_loader.dll"),
      profDll: path.join("C:", "artifacts", "asa_client_prof.dll"),
      streamExe,
    });
    expect(files.map((f) => path.basename(f))).toEqual([
      "asa_client_loader.dll",
      "asa_client_prof.dll",
      "asa-client-stream.exe",
      "ark_vk_pipeline.dll",
    ]);
    // Default (non-cutover) list still includes the stream exe.
    expect(resolveRequiredArtifacts().some((f) => f.endsWith("asa-client-stream.exe"))).toBe(true);

    expect(missingArtifactMessage(streamExe)).toBe(
      `missing ${streamExe} — run: bun tools/openark.ts build-live-dlls`,
    );
    // Only the stream exe missing -> actionable Failure naming it.
    expect(() => assertRequiredArtifactsExist(files, (f) => f !== streamExe))
      .toThrow(/missing .*asa-client-stream\.exe — run: bun tools\/openark\.ts build-live-dlls/);
    // Any other missing artifact gets the same actionable hint (not a bare name).
    expect(() => assertRequiredArtifactsExist(files, (f) => !f.endsWith("ark_vk_pipeline.dll")))
      .toThrow(/missing .*ark_vk_pipeline\.dll — run: bun tools\/openark\.ts build-live-dlls/);
    expect(() => assertRequiredArtifactsExist(files, () => true)).not.toThrow();
  });

  test("resolveRendererHostDll prefers asa-render/target/release (build-live-dlls --cutover) and falls back to the crate path", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-host-dll-"));
    try {
      const workspaceDll = path.join(tmp, "target", "release", "ark_renderer_host.dll");
      const crateDll = path.join(tmp, "crates", "ark-renderer-host", "target", "release", "ark_renderer_host.dll");

      // Neither built -> workspace-root candidate (the build-live-dlls path), so the hint names it.
      expect(resolveRendererHostDll(tmp)).toBe(workspaceDll);

      // Only the crate-local build exists -> fall back to it (the Stage 2.1 island-rD4fDj pothole).
      mkdirSync(path.dirname(crateDll), { recursive: true });
      writeFileSync(crateDll, "MZ");
      expect(resolveRendererHostDll(tmp)).toBe(crateDll);

      // Both exist -> workspace-root build wins.
      mkdirSync(path.dirname(workspaceDll), { recursive: true });
      writeFileSync(workspaceDll, "MZ");
      expect(resolveRendererHostDll(tmp)).toBe(workspaceDll);

      // Explicit path always wins (resolved absolute).
      expect(resolveRendererHostDll(tmp, "C:/custom/ark_renderer_host.dll")).toBe(path.resolve("C:/custom/ark_renderer_host.dll"));

      // Cutover pre-check flows through the same dual lookup; an explicit hostDll still wins.
      const onlyCrate = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-host-dll-crate-"));
      try {
        const crateOnly = path.join(onlyCrate, "crates", "ark-renderer-host", "target", "release", "ark_renderer_host.dll");
        mkdirSync(path.dirname(crateOnly), { recursive: true });
        writeFileSync(crateOnly, "MZ");
        const files = resolveRequiredArtifacts({ cutoverMode: true, repoRoot: onlyCrate });
        expect(files).toContain(crateOnly);
        const explicit = resolveRequiredArtifacts({ cutoverMode: true, repoRoot: onlyCrate, hostDll: "C:/custom/ark_renderer_host.dll" });
        expect(explicit).toContain("C:/custom/ark_renderer_host.dll");
        expect(explicit).not.toContain(crateOnly);
      } finally {
        rmSync(onlyCrate, { recursive: true, force: true });
      }
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("missing breadcrumb on a failed ladder rung surfaces child.log FAIL lines in diagnosis", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-ladder-childlog-"));
    try {
      const childLogPath = path.join(tmp, "child.log");
      const noise = Array.from({ length: 12 }, (_, i) => `noise line ${i}`);
      writeFileSync(childLogPath, [
        ...noise,
        "FAIL pre failed: built asa-client-stream.exe (missing C:/x/asa-client-stream.exe — run: bun tools/openark.ts build-live-dlls)",
        "Error: Win32 error 3 launching child",
        "",
      ].join("\n"));

      // Tail helper prefers FAIL/Error/missing/Win32 lines over the last noise lines.
      const tail = summarizeChildLogForDiagnosis(readFileSync(childLogPath, "utf8"));
      expect(tail).toContain("FAIL pre failed");
      expect(tail).toContain("Win32 error 3");
      expect(tail).not.toContain("noise line 0");

      const receipt = runPassLadder({
        rungs: parsePassLadderSpec("all"),
        runRung: () => ({ passed: false, exitCode: 2, crashBreadcrumb: null, childLogPath }),
      });
      expect(receipt.passed).toBe(false);
      const diagnosis = receipt.rungs[0]!.diagnosis;
      expect(diagnosis.split("\n")).toHaveLength(1);
      expect(diagnosis).toContain("crash breadcrumb: missing (exit=2)");
      expect(diagnosis).toContain("child.log:");
      expect(diagnosis).toContain("FAIL pre failed");
      expect(diagnosis).toContain("asa-client-stream.exe");
      expect(diagnosis).toContain("Win32 error 3");
      expect(() => assertPassLadderPassed(receipt)).toThrow(/FAIL pre failed/);

      // Inline childLog text works the same way; a present breadcrumb suppresses the tail.
      const inline = runPassLadder({
        rungs: parsePassLadderSpec("all"),
        runRung: () => ({ passed: false, exitCode: 1, childLog: "ok start\nFAIL boom missing thing\n" }),
      });
      expect(inline.rungs[0]!.diagnosis).toContain("FAIL boom missing thing");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("--help/-h parses without a run mode and usage lists every documented flag", () => {
    const long = parseCliArgs(["--help"], {});
    expect(long.help).toBe(true);
    const short = parseCliArgs(["-h"], {});
    expect(short.help).toBe(true);
    for (const flag of [
      "--real-shader-cutover", "--shadow-verify", "--native-baseline", "--uncapped",
      "--pass-allowlist", "--pass-ladder", "--capture-d3d12", "--out", "--dry-run",
    ]) {
      expect(PROVE_RENDERER_USAGE).toContain(flag);
    }
    // Bare invocation still fails closed (help is the only no-mode exemption besides plan/dry-run).
    expect(() => parseCliArgs([], {})).toThrow(/requires --capture-d3d12, --real-shader-cutover, --cutover, or --native-baseline/);
  });

  test("--dry-run/--plan resolves a launch plan without requiring compiled artifacts", () => {
    const dry = parseCliArgs(["--real-shader-cutover", "--dry-run"], {});
    expect(dry.dryRun).toBe(true);
    expect(dry.onlyPlan).toBe(true);
    const planOnly = parseCliArgs(["--plan"], {});
    expect(planOnly.dryRun).toBe(true);
    expect(planOnly.onlyPlan).toBe(true);

    const missingVk = path.join("C:", "nope", "ark_vk_pipeline.dll");
    const plan = buildLaunchPlan(dry, { vkPipelineDll: missingVk });
    expect(plan.dryRun).toBe(true);
    expect(plan.mode).toBe("real-shader-cutover");
    expect(plan.fpsCapArgs).toEqual(["-FPS=60"]);
    expect((plan.requiredArtifacts as string[]).some((f) => f.endsWith("asa-client-stream.exe"))).toBe(true);
    expect((plan.requiredArtifacts as string[])).toContain(missingVk);
  });
});

describe("prove-renderer --save-snapshot ARKVKSP2 dump wiring (Stage 3E.3)", () => {
  test("bare, spaced, and = forms resolve; bare = %USERPROFILE%\\.cache\\openark default", () => {
    // The only env var the Rust host (`ark-renderer-host` live/mod.rs) honours
    // for the ARKVKSP2 dump — no ASA_RENDERER_SNAPSHOT_OUT exists.
    expect(SNAPSHOT_DUMP_ENV).toBe("ASA_RENDERER_DUMP_SCENE");
    expect(DEFAULT_SNAPSHOT_PATH).toBe(path.join(os.homedir(), ".cache", "openark", "island-snapshot.arkvksp2"));
    expect(snapshotRefPngPath(DEFAULT_SNAPSHOT_PATH))
      .toBe(path.join(os.homedir(), ".cache", "openark", "island-ref.png"));

    const bare = parseCliArgs(["--cutover", "--save-snapshot"], {});
    expect(bare.saveSnapshot).toBe(DEFAULT_SNAPSHOT_PATH);
    expect(bare.cutoverMode).toBe(true);

    const spaced = parseCliArgs(["--cutover", "--save-snapshot", "C:/cache/custom.arkvksp2"], {});
    expect(spaced.saveSnapshot).toBe(path.resolve("C:/cache/custom.arkvksp2"));

    const eq = parseCliArgs(["--cutover", "--save-snapshot=C:/cache/eq.arkvksp2"], {});
    expect(eq.saveSnapshot).toBe(path.resolve("C:/cache/eq.arkvksp2"));

    // No flag -> no snapshot wiring at all.
    expect(parseCliArgs(["--cutover"], {}).saveSnapshot).toBeUndefined();
    expect(() => parseCliArgs(["--cutover", "--save-snapshot="], {})).toThrow(/--save-snapshot requires a non-empty path/);
  });

  test("rejects --save-snapshot in real-shader, capture, and native-baseline modes (fail closed)", () => {
    expect(() => parseCliArgs(["--real-shader-cutover", "--save-snapshot"], {})).toThrow(/legacy Rust host/);
    expect(() => parseCliArgs(["--capture-d3d12", "--save-snapshot"], {})).toThrow(/--capture-d3d12/);
    expect(() => parseCliArgs(["--native-baseline", "--save-snapshot"], {})).toThrow(/--native-baseline/);
    expect(() => parseCliArgs(["--pass-ladder", "--save-snapshot"], {})).toThrow(/legacy Rust host/);
  });

  test("wires ASA_RENDERER_DUMP_SCENE into the legacy host env; explicit path wins over parent env", () => {
    const runDir = path.join("C:", "runs", "snapshot-test");
    const base = {
      outputDir: runDir,
      hostDll: "C:/host.dll",
      sidecarPath: path.join(runDir, "asa_opt_override.env"),
      telemetryPath: path.join(runDir, "asa_client_prof.jsonl"),
      parityAuditPath: path.join(runDir, "parity-audit.json"),
    };
    const cliBase = { cutoverMode: true, captureD3d12: false, rtReadback: false };

    const fromCli = buildClientEnv({
      ...base,
      cli: { ...cliBase, saveSnapshot: "C:/cache/island-snapshot.arkvksp2" },
      parentEnv: {},
    });
    expect(fromCli[SNAPSHOT_DUMP_ENV]).toBe("C:/cache/island-snapshot.arkvksp2");
    expect(fromCli.ASA_RUST_RENDERER).toBe("1");
    expect(fromCli.ASA_RUST_RENDERER_CUTOVER).toBe("1");

    const fromOpts = buildClientEnv({
      ...base,
      snapshotPath: "C:/cache/opts.arkvksp2",
      cli: { ...cliBase, saveSnapshot: "C:/cache/cli.arkvksp2" },
      parentEnv: { ASA_RENDERER_DUMP_SCENE: "C:/cache/parent.arkvksp2" },
    });
    expect(fromOpts[SNAPSHOT_DUMP_ENV]).toBe("C:/cache/opts.arkvksp2");

    const fromParent = buildClientEnv({
      ...base,
      cli: cliBase,
      parentEnv: { ASA_RENDERER_DUMP_SCENE: "C:/cache/parent.arkvksp2" },
    });
    expect(fromParent[SNAPSHOT_DUMP_ENV]).toBe("C:/cache/parent.arkvksp2");

    const none = buildClientEnv({ ...base, cli: cliBase, parentEnv: {} });
    expect(none[SNAPSHOT_DUMP_ENV]).toBeUndefined();
    expect(none.ASA_RENDERER_SNAPSHOT_OUT).toBeUndefined();
  });

  test("--dry-run plan exposes saveSnapshotPath + snapshotRefPngPath; usage documents --save-snapshot", () => {
    const plan = buildLaunchPlan(parseCliArgs(["--cutover", "--save-snapshot"], {}));
    expect(plan.saveSnapshotPath).toBe(DEFAULT_SNAPSHOT_PATH);
    expect(plan.snapshotRefPngPath).toBe(snapshotRefPngPath(DEFAULT_SNAPSHOT_PATH));
    expect(PROVE_RENDERER_USAGE).toContain("--save-snapshot");
    expect(PROVE_RENDERER_USAGE).toContain(SNAPSHOT_DUMP_ENV);
  });

  test("copyRendererOffToSnapshotRef copies renderer-off.png beside the snapshot; no-op without it", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-snapshot-ref-"));
    try {
      const outputDir = path.join(tmp, "island-run");
      mkdirSync(outputDir, { recursive: true });
      const snapshotPath = path.join(tmp, "cache", "island-snapshot.arkvksp2");
      const dst = path.join(tmp, "cache", "island-ref.png");

      // No renderer-off.png yet (dry-run / failed run): no copy, no throw.
      expect(copyRendererOffToSnapshotRef(outputDir, snapshotPath)).toBeUndefined();

      writeFileSync(path.join(outputDir, "renderer-off.png"), Buffer.from("NATIVE"));
      expect(copyRendererOffToSnapshotRef(outputDir, snapshotPath)).toBe(dst);
      expect(readFileSync(dst, "utf8")).toBe("NATIVE");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

describe("prove-renderer Stage P1.3 harness speed (500ms cadence, cached seed, single-spawn lint)", () => {
  test("legacy/cutover host proofs set ASA_PROF_WINDOW_MS=500, parent override wins, other modes untouched", () => {
    expect(PROVE_TELEMETRY_WINDOW_MS).toBe(500);
    expect(PROVE_WINDOWS_PER_LEGACY_WINDOW).toBe(10);
    const runDir = path.join("C:", "runs", "island-p13");
    const legacy = buildClientEnv({
      outputDir: runDir,
      hostDll: "C:/host.dll",
      sidecarPath: path.join(runDir, "asa_opt_override.env"),
      telemetryPath: path.join(runDir, "asa_client_prof.jsonl"),
      parityAuditPath: path.join(runDir, "parity-audit.json"),
      cli: { cutoverMode: true, captureD3d12: false, rtReadback: false },
      parentEnv: {},
    });
    expect(legacy.ASA_PROF_WINDOW_MS).toBe("500");

    const overridden = buildClientEnv({
      outputDir: runDir,
      hostDll: "C:/host.dll",
      sidecarPath: path.join(runDir, "asa_opt_override.env"),
      telemetryPath: path.join(runDir, "asa_client_prof.jsonl"),
      parityAuditPath: path.join(runDir, "parity-audit.json"),
      cli: { cutoverMode: false, captureD3d12: false, rtReadback: false },
      parentEnv: { ASA_PROF_WINDOW_MS: "250" },
    });
    // Parent env wins by omission: spawnHidden merges this map over
    // process.env, so leaving the key unset lets the parent value flow.
    expect(overridden.ASA_PROF_WINDOW_MS).toBeUndefined();

    const realShader = buildClientEnv({
      outputDir: runDir,
      hostDll: "C:/host.dll",
      sidecarPath: path.join(runDir, "asa_opt_override.env"),
      telemetryPath: path.join(runDir, "asa_client_prof.jsonl"),
      parityAuditPath: path.join(runDir, "parity-audit.json"),
      cli: { cutoverMode: false, captureD3d12: false, realShaderCutover: true, rtReadback: false },
      parentEnv: {},
    });
    expect(realShader.ASA_PROF_WINDOW_MS).toBeUndefined();
  });

  test("seeds by default (seedSave true) with --fresh-save opting out and --seed-save as explicit alias, and resolveBenchSaveCacheDir honours OPENARK_BENCH_SAVE_DIR", () => {
    // Default (no seed flags): seeded. Bare [] args fail closed for lack of
    // a run mode, so the default is observed via mode/plan forms.
    expect(parseCliArgs(["--cutover"], {}).seedSave).toBe(true);
    expect(parseCliArgs(["--cutover"], {}).freshSave).toBe(false);
    expect(parseCliArgs(["--plan"], {}).seedSave).toBe(true);
    expect(parseCliArgs(["--plan"], {}).freshSave).toBe(false);
    expect(parseCliArgs(["--cutover", "--seed-save"], {}).seedSave).toBe(true);
    expect(parseCliArgs(["--cutover", "--seed-save"], {}).freshSave).toBe(false);
    expect(parseCliArgs(["--cutover", "--fresh-save"], {}).seedSave).toBe(false);
    expect(parseCliArgs(["--cutover", "--fresh-save"], {}).freshSave).toBe(true);
    // Last of the two flags wins.
    expect(parseCliArgs(["--cutover", "--seed-save", "--fresh-save"], {}).seedSave).toBe(false);
    expect(parseCliArgs(["--cutover", "--fresh-save", "--seed-save"], {}).seedSave).toBe(true);
    expect(parseCliArgs(["--cutover", "--fresh-save", "--seed-save"], {}).freshSave).toBe(false);
    expect(PROVE_RENDERER_USAGE).toContain("--seed-save");
    expect(PROVE_RENDERER_USAGE).toContain("--fresh-save");
    const plan = buildLaunchPlan(parseCliArgs(["--cutover", "--fresh-save"], {}));
    expect(plan.freshSave).toBe(true);
    expect(plan.seedSave).toBe(false);
    expect(buildLaunchPlan(parseCliArgs(["--cutover", "--seed-save"], {})).seedSave).toBe(true);
    expect(buildLaunchPlan(parseCliArgs(["--cutover"], {})).seedSave).toBe(true);
    expect(buildLaunchPlan(parseCliArgs(["--cutover"], {})).freshSave).toBe(false);
    expect(resolveBenchSaveCacheDir({ OPENARK_BENCH_SAVE_DIR: "C:/cache/bench" })).toBe(path.resolve("C:/cache/bench"));
    expect(resolveBenchSaveCacheDir({})).toContain(path.join(".cache", "openark", "bench-save-AsaBenchRenderer"));
  });

  test("seedBenchSave/harvestBenchSave round-trip in a temp dir (incl. negative cases)", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "prove-renderer-bench-save-"));
    try {
      const gameDir = path.join(tmp, "game");
      const cacheDir = path.join(tmp, "cache", "bench-save-AsaBenchRenderer");
      const saveDir = path.join(gameDir, "ShooterGame", "Saved", "AsaBenchRendererLocal", "TheIsland_WP");

      // No cache yet: seeding is a no-op and must not invent a save dir.
      expect(seedBenchSave(gameDir, cacheDir)).toBe(false);
      expect(existsSync(saveDir)).toBe(false);

      // Empty seed file: not a usable seed.
      mkdirSync(cacheDir, { recursive: true });
      writeFileSync(path.join(cacheDir, "TheIsland_WP.ark"), Buffer.alloc(0));
      expect(seedBenchSave(gameDir, cacheDir)).toBe(false);

      // Populated cache seeds into the isolated install (all files copied).
      writeFileSync(path.join(cacheDir, "TheIsland_WP.ark"), Buffer.from("ARK"));
      writeFileSync(path.join(cacheDir, "extra.txt"), Buffer.from("EXTRA"));
      expect(seedBenchSave(gameDir, cacheDir)).toBe(true);
      expect(readFileSync(path.join(saveDir, "TheIsland_WP.ark"), "utf8")).toBe("ARK");
      expect(readFileSync(path.join(saveDir, "extra.txt"), "utf8")).toBe("EXTRA");

      // Simulate a run updating the save, then harvest atomically into a fresh cache.
      writeFileSync(path.join(saveDir, "TheIsland_WP.ark"), Buffer.from("ARK2"));
      const freshCache = path.join(tmp, "cache2");
      expect(harvestBenchSave(gameDir, freshCache)).toBe(true);
      expect(readFileSync(path.join(freshCache, "TheIsland_WP.ark"), "utf8")).toBe("ARK2");
      expect(readdirSync(freshCache).some((f) => f.includes(".harvest-"))).toBe(false);
      expect(statSync(path.join(freshCache, "TheIsland_WP.ark")).size).toBe(4);

      // Harvest from a game dir without a save: no-op.
      expect(harvestBenchSave(path.join(tmp, "no-game"), path.join(tmp, "cache3"))).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("runner seeds only opt-in and gives WM_CLOSE 3x4s graceful shutdown before taskkill (no snappy 2.5s kill)", () => {
    const src = readFileSync(path.join(import.meta.dir, "prove-renderer", "runner.ts"), "utf8");
    expect(src).toContain("if (seedSave)");
    expect(src).not.toContain("2_500");
    expect(src).toContain("attempt < 3");
    expect(src).toContain("waitExit(4_000)");
    expect(src).toContain("taskkillAndWait(4_000)");
  });

  test("formatParityLintHuman renders Fix these / How to do that from JSON action items, pixel_diff and pillars", () => {
    const text = formatParityLintHuman({
      capture_id: "c1",
      map_name: "TheIsland_WP",
      engine_version: "UE 5.8.3",
      frame_index: 9,
      error_count: 1,
      warning_count: 0,
      diagnostics: [{
        code: "E010", slug: "visual-pixel-diff", severity: "Error", pillar: "VisualPixelDiff",
        impact_score: 100, title: "pixel diff exceeded",
        fix: "fix exposure in fs_post", how_to_do_that: "edit eval_post_mapped and re-run prove-renderer",
      }],
      pillar_summary: [{ pillar: "VisualPixelDiff", errors: 1, warnings: 0, status: "FAIL" }],
      pixel_diff: {
        width: 1920, height: 1080, failing_tile_count: 12,
        whole_frame: {
          delta_e_mean: 8.5, delta_e_p95: 20.1, delta_e_max: 54, ssim: 0.72,
          luma_hist_jsd: 0.08, chroma_hist_jsd: 0.05, hf_ratio: 1.1, luma_mean_delta: 2, highlight_clip_delta_pct: 0.5,
        },
      },
    } as Parameters<typeof formatParityLintHuman>[0]);
    expect(text).toContain("Fix these:");
    expect(text).toContain("1. [E010] pixel diff exceeded — fix exposure in fs_post");
    expect(text).toContain("How to do that:");
    expect(text).toContain("1. edit eval_post_mapped and re-run prove-renderer");
    expect(text).toContain("error[E010]: pixel diff exceeded (VisualPixelDiff)");
    expect(text).toContain("pixel_diff: 12 failing tile(s), dE mean 8.50 / p95 20.10 / max 54.00, SSIM 0.720");
    expect(text).toContain("pillar VisualPixelDiff: 1 error(s), 0 warning(s) [FAIL]");

    const clean = formatParityLintHuman({
      capture_id: "c2", map_name: "TheIsland_WP", engine_version: "UE 5.8.3", frame_index: 9,
      error_count: 0, warning_count: 0, diagnostics: [],
      pillar_summary: [{ pillar: "VisualPixelDiff", errors: 0, warnings: 0, status: "PASS" }],
    });
    expect(clean).toContain("ALL GATES PASS");
    expect(clean).not.toContain("Fix these:");
  });

  test("runParityLint spawns ark-render-lint exactly once (single --json spawn in lint.ts)", () => {
    const src = readFileSync(path.join(import.meta.dir, "prove-renderer", "lint.ts"), "utf8");
    expect(src.match(/Bun\.spawnSync/g)).toHaveLength(1);
    expect(src).toContain("formatParityLintHuman(parsed)");
    expect(src).toContain("json: true");
  });
});

// ---------- Stage P1.5 progress ledger ----------

const SYNTH_EIGHT_PILLAR = "ark_renderer_host 8-pillar[2E[steady]]: nanite(meshes=42 clusters=1000 tris=3191018 fallback=7 root_pages=55 streamable_pages=900) pbr(universal_mats=31 albedo=28 normal=27 orm=26 emissive=3 vt_decoded=44) landscape(weightmap_real=60 weightmap_synth=4 clutter_batches=80 clutter_cached=90000 clutter_drawn=12345) clutter_rej(tile_frustum=11 tile_dist=22 underwater=33 inst_dist=44 proj=55 frustum=66) clutter_gen_skip(no_var=1 no_rules=2 no_mesh=3 zero_inst=4 no_groups=5) clouds(pass3b_active=true)";

function syntheticRunDir(parent: string, name: string, pngBytes: string): string {
  const dir = path.join(parent, name);
  mkdirSync(dir, { recursive: true });
  const win = (over: Record<string, unknown>) => ({
    event: "window", win: 1, frames: 300, mean_fps: 60, gpu_ms: 4.2, draws: 500,
    priv_mb: 4000, ws_mb: 3800, peak_ws_mb: 4200, cpu_pct: 55, cpu_cores: 12.5,
    vram_local_mb: 3000, vram_budget_mb: 8192, vram_spill_mb: 10,
    vucas_reads: 1000, vucas_bytes: 5_000_000, vucas_p50_us: 20, vucas_p95_us: 80, vucas_errors: 0,
    rust_renderer: {
      stage: "cutover_active", enabled: true, static: 100, ism: 50, ism_instances: 2000,
      skeletal: 10, lights: 3, landscapes: 2, drawn_landscapes: 2, extract_ms: 1.5, cull_ms: 0.5,
      steady_frames: 300, discovery_frames: 5, discovery_max_ms: 12, warmup_ms: 30, discovery_cpu_ms: 9,
      submit_ms: 2.5, skinned_skeletal_draws: 4, total_instances: 5000, drawn_instances: 4000,
      cached_meshes: 300, cached_textures: 900, vt_textures_decoded: 12, draws: 500,
      pass_gpu_ms: { shadow_ms: 0.5, opaque_ms: 2, sky_clouds_ms: 0.3, water_ms: 0.1, lighting_ms: 0.8, post_slate_ms: 0.2 },
      cutover: { cutover_frames: 120, fallback_events: 1, slate_redirect_hits: 900, gpu_ms: 3.8, cull_ms: 0.5, submit_ms: 2.5, total_presents: 1000, stock_bypasses: 2 },
    },
    ...over,
  });
  const offWin = win({ gpu_ms: 8, mean_fps: 45 });
  (offWin.rust_renderer as Record<string, unknown>).stage = "hot_toggle_off";
  writeFileSync(path.join(dir, "asa_client_prof.jsonl"), `${JSON.stringify(win({}))}\n${JSON.stringify(offWin)}\n`, "utf8");
  writeFileSync(path.join(dir, "renderer-cutover-on.png"), pngBytes);
  writeFileSync(path.join(dir, "renderer-off.png"), `${pngBytes}-vanilla`);
  writeFileSync(path.join(dir, "result.json"), JSON.stringify({
    mode: "cutover",
    watcherLatencyMs: [1, 2, 3, 4, 100],
    cameraDrift: { translationCm: 12.5, rotationDeg: 0.4 },
    cameraSettlement: { stableWindows: 2, unsettledSkipped: 3, settledAtWindow: 9 },
    parityLint: {
      errorCount: 1, warningCount: 2,
      pixelDiff: { failing_tile_count: 3, whole_frame: { delta_e_mean: 5.5, delta_e_p95: 11, delta_e_max: 40, ssim: 0.91 } },
      pillarSummary: Array.from({ length: 8 }, (_, i) => ({ pillar: `P${i + 1}`, errors: i, warnings: i + 10, status: "PASS" })),
    },
  }), "utf8");
  writeFileSync(path.join(dir, "client.log"), [
    "ark_renderer_host 2E cutover[cold]: gpu=9.500ms upload=1234.5ms cull=1.0ms submit=2.0ms drawn=10/20 meshes=3 tex=4 vt=5",
    SYNTH_EIGHT_PILLAR,
    "first-sync meshes_extract_ms=111 mats_extract_ms=222 meshes_upload_ms=333 skel_ms=44 landscape_extract_ms=555 landscape_upload_ms=666 snapshot_save_ms=77 sync_threads=8",
  ].join("\n"), "utf8");
  return dir;
}

function progressRecord(over: Partial<ProgressRecord>): ProgressRecord {
  return { ...emptyProgressRecord(), ...over };
}

describe("prove-renderer progress ledger (Stage P1.5)", () => {
  test("buildProgressRecord captures >=100 data points from a full synthetic run dir", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-progress-"));
    try {
      const runDir = syntheticRunDir(tmp, "island-full", "PNG");
      const rec = buildProgressRecord({
        runDir, runNumber: 1, git: { sha: "abc123", branch: "main", dirty: false }, seededSave: true,
        telemetryWindowMs: 500,
        phases: { runStartMs: 0, cloneDoneMs: 1000, streamDoneMs: 2000, firstWindowMs: 5000, spawnedMs: 9000, settledMs: 11000, offCaptureMs: 12000, cutoverToggleMs: 12500, onCaptureMs: 14000, rollbackMs: 16000, lintDoneMs: 16500 },
        nowMs: 20_000,
      });
      expect(countDataPoints(rec)).toBeGreaterThanOrEqual(100);
      expect(rec.total_wall_ms).toBe(20_000);
      expect(rec.clone_install_ms).toBe(1000);
      expect(rec.cold_upload_ms).toBe(1234.5);
      expect(rec.meshes_extract_ms).toBe(111);
      expect(rec.sync_threads).toBe(8);
      // P1.6: only the active cutover window counts, preferring its Vulkan
      // cutover.gpu_ms (3.8) over the raw D3D12 window gpu_ms (4.2) and the
      // trailing hot_toggle_off window (8).
      expect(rec.gpu_ms_best).toBe(3.8);
      expect(rec.gpu_ms_mean).toBeCloseTo(3.8, 5);
      expect(rec.pass_shadow_ms).toBe(0.5);
      expect(rec.fps_on_mean).toBe(60);
      expect(rec.fps_off_mean).toBe(45);
      expect(rec.vram_local_mb).toBe(3000);
      expect(rec.static_count).toBe(100);
      expect(rec.nanite_tris).toBe(3_191_018);
      expect(rec.nanite_fallbacks).toBe(7);
      expect(rec.pbr_universal_mats).toBe(31);
      expect(rec.weightmap_real).toBe(60);
      expect(rec.clutter_drawn).toBe(12345);
      expect(rec.clutter_rej_tile_frustum).toBe(11);
      expect(rec.clutter_skip_zero_inst).toBe(4);
      expect(rec.clouds_pass3b_active).toBe(1);
      expect(rec.ssim).toBe(0.91);
      expect(rec.delta_e_mean).toBe(5.5);
      expect(rec.failing_tile_count).toBe(3);
      expect(rec.lint_errors).toBe(1);
      expect(rec.pillar_1_errors).toBe(0);
      expect(rec.pillar_3_warnings).toBe(12);
      expect(rec.pillar_8_errors).toBe(7);
      expect(rec.camera_pos_drift_cm).toBe(12.5);
      expect(rec.camera_unsettled_skipped).toBe(3);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("buildProgressRecord reads GPU/pass/scene/VRAM from active cutover_active windows, not the zeroed trailing rollback window (P1.6)", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-progress-"));
    try {
      const active = {
        event: "window", win: 40, frames: 300, mean_fps: 120, gpu_ms: 16.4, draws: 999,
        vram_local_mb: 3600, vram_budget_mb: 8192, vram_spill_mb: 3,
        rust_renderer: {
          stage: "cutover_active", enabled: true, static: 2152, ism: 400, ism_instances: 17268,
          skeletal: 12, lights: 7, landscapes: 2, drawn_landscapes: 2, drawn_instances: 17268,
          cached_meshes: 1113, cached_textures: 563, draws: 777, steady_frames: 300,
          cull_ms: 9.9, submit_ms: 8.8, extract_ms: 1.1,
          cutover: {
            cutover_frames: 120, fallback_events: 0, slate_redirect_hits: 10, total_presents: 500, stock_bypasses: 0,
            gpu_ms: 8.1, cull_ms: 0.42, submit_ms: 0.31,
            pass_gpu_ms: { shadow_ms: 0.57, opaque_ms: 5.46, sky_clouds_ms: 0.35, water_ms: 0.01, lighting_ms: 1.2, post_slate_ms: 0.24 },
          },
        },
      };
      const rollback = {
        event: "window", win: 41, frames: 10, mean_fps: 45, gpu_ms: 0, draws: 0,
        vram_local_mb: 9999, vram_budget_mb: 8192, vram_spill_mb: 99,
        rust_renderer: {
          stage: "hot_toggle_off", enabled: true, static: 0, ism: 0, ism_instances: 0,
          skeletal: 0, lights: 0, landscapes: 0, drawn_instances: 0, cached_meshes: 0, cached_textures: 0,
          draws: 0, cull_ms: 0, submit_ms: 0, pass_gpu_ms: { shadow_ms: 0, opaque_ms: 0 },
          cutover: { cutover_frames: 0, gpu_ms: 0, cull_ms: 0, submit_ms: 0, pass_gpu_ms: { shadow_ms: 0, opaque_ms: 0 } },
        },
      };
      const rec = buildProgressRecord({
        runDir: tmp, runNumber: 7, git: null, windows: [active, rollback], result: null,
        parityAudit: null, parityLint: null, clientLogText: "",
      });
      expect(rec.gpu_ms_mean).toBeCloseTo(8.1, 5);
      expect(rec.gpu_ms_best).toBeCloseTo(8.1, 5);
      expect(rec.pass_shadow_ms).toBeCloseTo(0.57, 5);
      expect(rec.pass_opaque_ms).toBeCloseTo(5.46, 5);
      expect(rec.cull_ms).toBeCloseTo(0.42, 5);
      expect(rec.submit_ms).toBeCloseTo(0.31, 5);
      expect(rec.vram_local_mb).toBe(3600);
      expect(rec.static_count).toBe(2152);
      expect(rec.ism_instances).toBe(17268);
      expect(rec.drawn_instances).toBe(17268);
      expect(rec.cached_meshes).toBe(1113);
      expect(rec.cached_textures).toBe(563);
      expect(rec.draws).toBe(777);
      expect(rec.cutover_frames).toBe(120);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("buildProgressRecord extracts scene counts from the last active cutover window (enabled && !stock_present), not the zeroed post-toggle-off windows (island-zmQmnh)", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-progress-"));
    try {
      const zeroRust = {
        static: 0, ism: 0, ism_instances: 0, skeletal: 0, lights: 0, landscapes: 0,
        drawn_landscapes: 0, total_instances: 0, drawn_instances: 0,
        cached_meshes: 0, cached_textures: 0, vt_textures_decoded: 0, draws: 0,
      };
      // Win 69 shape: last genuinely active cutover window.
      const active69 = {
        event: "window", win: 69, frames: 300, mean_fps: 60, gpu_ms: 7.6, draws: 392,
        vram_local_mb: 3600, vram_budget_mb: 8192, vram_spill_mb: 3,
        rust_renderer: {
          stage: "cutover_active", enabled: true, stock_present: false,
          static: 2152, ism: 400, ism_instances: 611101, skeletal: 113, lights: 6,
          landscapes: 108, drawn_landscapes: 52, drawn_instances: 10448, total_instances: 607222,
          cached_meshes: 1112, cached_textures: 563, vt_textures_decoded: 174, draws: 392,
          steady_frames: 300, cull_ms: 0.42, submit_ms: 0.31, extract_ms: 1.1,
          cutover: { cutover_frames: 131, fallback_events: 0, gpu_ms: 7.603, cull_ms: 0.42, submit_ms: 0.31 },
        },
      };
      // Win 70 shape: transitional cutover_active with stock presents back,
      // scene zeroed, but cumulative cutover_frames still > 0 (the trap).
      const transitional70 = {
        event: "window", win: 70, frames: 300, mean_fps: 60, gpu_ms: 7.598, draws: 0,
        vram_local_mb: 3600, vram_budget_mb: 8192, vram_spill_mb: 3,
        rust_renderer: {
          stage: "cutover_active", enabled: true, stock_present: true, ...zeroRust,
          steady_frames: 300,
          cutover: { cutover_frames: 175, fallback_events: 0, gpu_ms: 7.598, cull_ms: 0, submit_ms: 0 },
        },
      };
      const rolledBack71 = {
        event: "window", win: 71, frames: 300, mean_fps: 60, gpu_ms: 7.807, draws: 0,
        rust_renderer: {
          stage: "hot_toggle_off", enabled: false, stock_present: true, ...zeroRust,
          cutover: { cutover_frames: 175, fallback_events: 0, gpu_ms: 7.807, cull_ms: 0, submit_ms: 0 },
        },
      };
      expect(isActiveCutoverWindow(active69)).toBe(true);
      expect(isActiveCutoverWindow(transitional70)).toBe(false);
      expect(isActiveCutoverWindow(rolledBack71)).toBe(false);

      const rec = buildProgressRecord({
        runDir: tmp, runNumber: 8, git: null, windows: [active69, transitional70, rolledBack71], result: null,
        parityAudit: null, parityLint: null, clientLogText: "",
      });
      expect(rec.static_count).toBe(2152);
      expect(rec.ism_count).toBe(400);
      expect(rec.ism_instances).toBe(611101);
      expect(rec.skeletal_count).toBe(113);
      expect(rec.lights_count).toBe(6);
      expect(rec.landscapes_count).toBe(108);
      expect(rec.drawn_landscapes).toBe(52);
      expect(rec.draws).toBe(392);
      expect(rec.cached_meshes).toBe(1112);
      expect(rec.cached_textures).toBe(563);
      expect(rec.vt_textures_decoded).toBe(174);
      expect(rec.cutover_frames).toBe(131);
      expect(rec.gpu_ms_best).toBeCloseTo(7.603, 5);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("parseClientLog extracts 2E[cold] upload and the last 8-pillar line", () => {
    const parsed = parseClientLog(`ark_renderer_host 8-pillar[2E[cold]]: nanite(meshes=1 clusters=2 tris=3 fallback=0 root_pages=0 streamable_pages=0)\n${SYNTH_EIGHT_PILLAR}`);
    expect(parsed.coldUploadMs).toBeNull();
    expect(parsed.eightPillar.nanite_tris).toBe(3_191_018);
    expect(parsed.eightPillar.clutter_drawn).toBe(12345);
  });

  test("recordProgressSnapshot auto-increments test-image-001 -> 002 with zero overwrite", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-progress-"));
    try {
      const progressDir = path.join(tmp, "progress");
      const runA = syntheticRunDir(tmp, "island-a", "PNG-A");
      const runB = syntheticRunDir(tmp, "island-b", "PNG-B");
      const base = { progressDir, git: null, backfillRunsRoot: null, phases: { runStartMs: 0, cloneDoneMs: 10 } };
      const first = recordProgressSnapshot({ ...base, runDir: runA });
      expect(first).not.toBeNull();
      expect(first!.record.run_number).toBe(1);
      expect(path.basename(first!.imagePath)).toBe("test-image-001.png");
      expect(path.basename(first!.vanillaImagePath!)).toBe("test-image-001-vanilla.png");
      expect(readFileSync(first!.imagePath, "utf8")).toBe("PNG-A");
      expect(existsSync(path.join(progressDir, "test-image-001.json"))).toBe(true);

      const second = recordProgressSnapshot({ ...base, runDir: runB });
      expect(second!.record.run_number).toBe(2);
      expect(path.basename(second!.imagePath)).toBe("test-image-002.png");
      expect(readFileSync(second!.imagePath, "utf8")).toBe("PNG-B");
      // First archive untouched by the second run.
      expect(readFileSync(path.join(progressDir, "test-image-001.png"), "utf8")).toBe("PNG-A");
      expect(nextRunNumber(progressDir)).toBe(3);
      expect(formatTestImageName(100)).toBe("test-image-100.png");
      const history = readProgressHistory(progressDir);
      expect(history.map((r) => r.run_number)).toEqual([1, 2]);
      expect(history[0]!.image_path).toContain("test-image-001.png");
      expect(second!.report).toContain("test-image-002.png");
      expect(second!.report).toContain("progress-history.jsonl");
      expect(second!.report).toContain("REGRESSION CHECK:");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("recordProgressSnapshot returns null without a cutover/on screenshot", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-progress-"));
    try {
      const empty = path.join(tmp, "island-empty");
      mkdirSync(empty, { recursive: true });
      expect(recordProgressSnapshot({ progressDir: path.join(tmp, "p"), runDir: empty, git: null, backfillRunsRoot: null })).toBeNull();
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("detectRegressions flags wall/GPU/VRAM/SSIM/dE/Nanite/clutter regressions vs prev", () => {
    const prev = progressRecord({
      run_number: 1, total_wall_ms: 10_000, cold_upload_ms: 1000, gpu_ms_best: 4, vram_local_mb: 3000,
      ssim: 0.9, delta_e_mean: 5, nanite_fallbacks: 2, clutter_drawn: 1000,
    });
    const current = progressRecord({
      run_number: 2, total_wall_ms: 20_000, cold_upload_ms: 2100, gpu_ms_best: 6, vram_local_mb: 3300,
      ssim: 0.8, delta_e_mean: 8, nanite_fallbacks: 5, clutter_drawn: 100,
    });
    const det = detectRegressions(current, [prev]);
    expect(det.passed).toBe(false);
    expect(det.regressions.map((r) => r.metric).sort()).toEqual(
      ["clutter_drawn", "cold_upload_ms", "delta_e_mean", "gpu_ms_best", "nanite_fallbacks", "ssim", "total_wall_ms", "vram_local_mb"].sort(),
    );
    const wall = det.regressions.find((r) => r.metric === "total_wall_ms")!;
    expect(wall.prev_value).toBe(10_000);
    expect(wall.current_value).toBe(20_000);
    expect(wall.delta).toBe(10_000);
  });

  test("detectRegressions ignores sub-margin noise and passes when metrics improve", () => {
    const prev = progressRecord({
      run_number: 1, total_wall_ms: 10_000, cold_upload_ms: 1000, gpu_ms_best: 4, vram_local_mb: 3000,
      ssim: 0.9, delta_e_mean: 5, nanite_fallbacks: 2, clutter_drawn: 1000,
    });
    const noisy = progressRecord({
      run_number: 2, total_wall_ms: 11_000, cold_upload_ms: 1200, gpu_ms_best: 4.5, vram_local_mb: 3100,
      ssim: 0.895, delta_e_mean: 6, nanite_fallbacks: 2, clutter_drawn: 900,
    });
    expect(detectRegressions(noisy, [prev]).passed).toBe(true);
    const better = progressRecord({
      run_number: 2, total_wall_ms: 9000, cold_upload_ms: 900, gpu_ms_best: 3.5, vram_local_mb: 2900,
      ssim: 0.95, delta_e_mean: 4, nanite_fallbacks: 0, clutter_drawn: 2000,
    });
    const det = detectRegressions(better, [prev]);
    expect(det.passed).toBe(true);
    expect(det.regressions).toEqual([]);
    expect(det.prev?.run_number).toBe(1);
  });

  test("detectRegressions alarms vs best-ever even when improving on prev", () => {
    const best = progressRecord({ run_number: 1, gpu_ms_best: 3, total_wall_ms: 8000 });
    const prev = progressRecord({ run_number: 2, gpu_ms_best: 10, total_wall_ms: 9000 });
    const current = progressRecord({ run_number: 3, gpu_ms_best: 4, total_wall_ms: 8500 });
    const det = detectRegressions(current, [best, prev]);
    expect(det.best?.run_number).toBe(1);
    expect(det.passed).toBe(false);
    const gpu = det.regressions.find((r) => r.metric === "gpu_ms_best")!;
    expect(gpu.baseline).toBe("best");
    expect(gpu.best_value).toBe(3);
  });

  test("backfillHistoricalRuns archives synthetic .runs oldest-first and snapshot continues at K+1", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-progress-"));
    try {
      const runsRoot = path.join(tmp, ".runs", "renderer");
      mkdirSync(runsRoot, { recursive: true });
      const older = syntheticRunDir(runsRoot, "island-older", "PNG-OLD");
      const newer = syntheticRunDir(runsRoot, "island-newer", "PNG-NEW");
      const current = syntheticRunDir(runsRoot, "island-current", "PNG-CUR");
      utimesSync(older, new Date("2026-01-01T00:00:00Z"), new Date("2026-01-01T00:00:00Z"));
      utimesSync(newer, new Date("2026-01-02T00:00:00Z"), new Date("2026-01-02T00:00:00Z"));
      utimesSync(current, new Date("2026-01-03T00:00:00Z"), new Date("2026-01-03T00:00:00Z"));
      const progressDir = path.join(tmp, "progress");

      const archived = backfillHistoricalRuns({ progressDir, runsRoot, excludeRunDir: current });
      expect(archived.map((a) => a.record.run_number)).toEqual([1, 2]);
      expect(readFileSync(path.join(progressDir, "test-image-001.png"), "utf8")).toBe("PNG-OLD");
      expect(readFileSync(path.join(progressDir, "test-image-002.png"), "utf8")).toBe("PNG-NEW");
      // Idempotent: already-ledgered run dirs are not re-archived.
      expect(backfillHistoricalRuns({ progressDir, runsRoot, excludeRunDir: current })).toEqual([]);

      const snap = recordProgressSnapshot({
        progressDir, runDir: current, git: null, backfillRunsRoot: runsRoot,
      });
      expect(snap!.record.run_number).toBe(3);
      expect(readFileSync(path.join(progressDir, "test-image-003.png"), "utf8")).toBe("PNG-CUR");
      expect(readProgressHistory(progressDir).map((r) => r.run_number)).toEqual([1, 2, 3]);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("recordProgressSnapshot triggers backfill automatically when the ledger is empty", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-progress-"));
    try {
      const runsRoot = path.join(tmp, ".runs", "renderer");
      mkdirSync(runsRoot, { recursive: true });
      const historical = syntheticRunDir(runsRoot, "island-hist", "PNG-HIST");
      utimesSync(historical, new Date("2026-02-01T00:00:00Z"), new Date("2026-02-01T00:00:00Z"));
      const current = syntheticRunDir(runsRoot, "island-cur", "PNG-CUR2");
      const progressDir = path.join(tmp, "progress");
      const snap = recordProgressSnapshot({ progressDir, runDir: current, git: null, backfillRunsRoot: runsRoot });
      expect(snap!.record.run_number).toBe(2);
      expect(readFileSync(path.join(progressDir, "test-image-001.png"), "utf8")).toBe("PNG-HIST");
      expect(readProgressHistory(progressDir)).toHaveLength(2);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("resolveProgressDir honours explicit path, env override, then the durable default; CLI parses --progress-dir", () => {
    expect(resolveProgressDir("C:/custom/progress", {})).toBe(path.resolve("C:/custom/progress"));
    expect(resolveProgressDir(undefined, { OPENARK_PROGRESS_DIR: "C:/env/progress" })).toBe(path.resolve("C:/env/progress"));
    expect(resolveProgressDir(undefined, {})).toContain(path.join(".cache", "openark", "progress"));
    const cli = parseCliArgs(["--cutover", "--progress-dir", "C:/cli/progress"], {});
    expect(cli.progressDir).toBe(path.resolve("C:/cli/progress"));
    const cliEq = parseCliArgs(["--cutover", "--progress-dir=C:/cli/eq"], {});
    expect(cliEq.progressDir).toBe(path.resolve("C:/cli/eq"));
    const cliEnv = parseCliArgs(["--cutover"], { OPENARK_PROGRESS_DIR: "C:/env/progress" });
    expect(cliEnv.progressDir).toBe(path.resolve("C:/env/progress"));
    expect(PROVE_RENDERER_USAGE).toContain("--progress-dir");
  });
});

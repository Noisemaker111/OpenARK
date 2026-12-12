// prove-renderer camera: telemetry/memory pose extraction, drift validation, settlement (Stage U2.4 untangle).
import { dlopen, FFIType, ptr } from "bun:ffi";
import { Failure } from "../../../../asa-render/lib/run";
import {
  CLIENT_CAMERA_OFFSETS, DEFAULT_SETTLEMENT_STABLE_WINDOWS, MAX_CAMERA_ROTATION_DRIFT_DEG,
  MAX_CAMERA_TRANSLATION_DRIFT_CM,
  type CameraDriftLimits, type CameraDriftReport, type CameraPose, type CameraSettlementState,
  type CameraSettlementStepResult, type MemoryReader, type Window,
} from "./types";

export function isValidCameraPose(pose: CameraPose | null | undefined): pose is CameraPose {
  if (!pose) return false;
  const nums = [pose.x, pose.y, pose.z, pose.pitch, pose.yaw, pose.roll];
  return nums.every((n) => typeof n === "number" && Number.isFinite(n)) && Math.hypot(pose.x, pose.y, pose.z) > 1.0;
}

export function extractCameraPoseFromWindow(rec: Window): CameraPose | null {
  const raw = rec.camera ?? rec.rust_renderer?.camera;
  if (!raw) return null;
  const x = raw.location?.[0] ?? raw.x, y = raw.location?.[1] ?? raw.y, z = raw.location?.[2] ?? raw.z;
  const pitch = raw.rotation?.[0] ?? raw.pitch, yaw = raw.rotation?.[1] ?? raw.yaw, roll = raw.rotation?.[2] ?? raw.roll;
  if (x === undefined || y === undefined || z === undefined || pitch === undefined || yaw === undefined || roll === undefined) {
    return null;
  }
  const pose: CameraPose = {
    x, y, z, pitch, yaw, roll, fov: raw.fov,
    spawned: raw.spawned ?? true, source: "telemetry", window: rec.win, capturedAtUnixMs: Date.now(),
  };
  return isValidCameraPose(pose) ? pose : null;
}

export function readCameraPoseFromMemory(
  read: MemoryReader,
  exeBase: bigint,
  windowIndex?: number,
  onStage?: (stage: string) => void,
): CameraPose | null {
  const stage = (s: string) => { try { onStage?.(s); } catch { /* diagnostic only */ } };
  const readPtr = (addr: bigint): bigint => {
    const b = read(addr, 8);
    return b && b.length >= 8 ? b.readBigUInt64LE(0) : 0n;
  };
  const readTArray = (addr: bigint): { data: bigint; count: number } | undefined => {
    const b = read(addr, 16);
    if (!b || b.length < 16) return undefined;
    const data = b.readBigUInt64LE(0), count = b.readUInt32LE(8), capacity = b.readUInt32LE(12);
    return data >= 0x10000n && count > 0 && count <= capacity && capacity < 1_000_000 ? { data, count } : undefined;
  };
  const readPov = (povAddr: bigint) => {
    const b = read(povAddr, 52);
    if (!b || b.length < 52) return null;
    const x = b.readDoubleLE(0), y = b.readDoubleLE(8), z = b.readDoubleLE(16);
    const pitch = b.readDoubleLE(24), yaw = b.readDoubleLE(32), roll = b.readDoubleLE(40);
    const fov = b.readFloatLE(48);
    if (![x, y, z, pitch, yaw, roll, fov].every(Number.isFinite) || Math.hypot(x, y, z) <= 1.0) return null;
    if (fov <= 0 || fov > 179) return null;
    return { x, y, z, pitch, yaw, roll, fov };
  };

  const engine = readPtr(exeBase + CLIENT_CAMERA_OFFSETS.GENGINE_RVA);
  stage(`engine=${engine.toString(16)}`);
  if (engine < 0x10000n) return null;
  const contexts = readTArray(engine + CLIENT_CAMERA_OFFSETS.ENGINE_WORLD_LIST);
  stage(`contexts=${contexts ? contexts.count : "none"}`);
  if (!contexts) return null;
  let gameWorld = 0n;
  // Two-pass: prefer Game-type contexts (type byte == 1 at the verified
  // offset), then fall back to any context whose chain resolves — the
  // strict POV sanity checks below reject false positives. (The type byte
  // gate alone silently rejected every context on this build.)
  for (const requireGameType of [true, false]) {
    for (let i = 0; i < Math.min(contexts.count, 16); i++) {
      const ctx = readPtr(contexts.data + BigInt(i * 8));
      if (ctx < 0x10000n) continue;
      if (requireGameType && read(ctx + CLIENT_CAMERA_OFFSETS.WORLD_CONTEXT_TYPE, 1)?.[0] !== 1) continue;
      const world = readPtr(ctx + CLIENT_CAMERA_OFFSETS.WORLD_CONTEXT_CURRENT_WORLD);
      if (world >= 0x10000n) { gameWorld = world; break; }
    }
    if (gameWorld >= 0x10000n) break;
  }
  stage(`world=${gameWorld.toString(16)}`);
  if (gameWorld < 0x10000n) return null;
  const gameInstance = readPtr(gameWorld + CLIENT_CAMERA_OFFSETS.WORLD_OWNING_GAME_INSTANCE);
  stage(`gi=${gameInstance.toString(16)}`);
  if (gameInstance < 0x10000n) return null;
  const localPlayers = readTArray(gameInstance + CLIENT_CAMERA_OFFSETS.GAME_INSTANCE_LOCAL_PLAYERS);
  const localPlayer = localPlayers ? readPtr(localPlayers.data) : 0n;
  stage(`localPlayer=${localPlayer.toString(16)}`);
  if (localPlayer < 0x10000n) return null;
  const pc = readPtr(localPlayer + CLIENT_CAMERA_OFFSETS.PLAYER_CONTROLLER);
  stage(`pc=${pc.toString(16)}`);
  if (pc < 0x10000n) return null;
  const acknowledgedPawn = readPtr(pc + CLIENT_CAMERA_OFFSETS.PC_ACKNOWLEDGED_PAWN);
  const camMgr = readPtr(pc + CLIENT_CAMERA_OFFSETS.PC_PLAYER_CAMERA_MANAGER);
  stage(`camMgr=${camMgr.toString(16)} pawn=${acknowledgedPawn.toString(16)}`);
  if (camMgr < 0x10000n) return null;
  const viewTarget = readPtr(camMgr + CLIENT_CAMERA_OFFSETS.PCM_VIEW_TARGET_TARGET);
  const pov =
    readPov(camMgr + CLIENT_CAMERA_OFFSETS.PCM_CAMERA_CACHE_POV)
    ?? readPov(camMgr + CLIENT_CAMERA_OFFSETS.PCM_VIEW_TARGET_POV);
  stage(`pov=${pov ? "ok" : "none"}`);
  if (!pov) return null;

  return {
    ...pov,
    spawned: acknowledgedPawn >= 0x10000n,
    acknowledgedPawn: `0x${acknowledgedPawn.toString(16)}`,
    viewTarget: `0x${viewTarget.toString(16)}`,
    source: "process_memory",
    window: windowIndex,
    capturedAtUnixMs: Date.now(),
  };
}

let staticCamDiagCount = 0;

export function readLiveCameraPose(pid: number, exeBase: bigint, windowIndex?: number): CameraPose | null {
  const k32 = dlopen("kernel32.dll", {
    OpenProcess: { args: [FFIType.u32, FFIType.i32, FFIType.u32], returns: FFIType.u64 },
    ReadProcessMemory: { args: [FFIType.u64, FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.u64], returns: FFIType.i32 },
    CloseHandle: { args: [FFIType.u64], returns: FFIType.i32 },
  });
  const handle = k32.symbols.OpenProcess(0x10, 0, pid);
  if (!handle) { k32.close(); return null; }
  try {
    return readCameraPoseFromMemory((address, size) => {
      const buf = Buffer.alloc(size);
      return k32.symbols.ReadProcessMemory(handle, address, ptr(buf), BigInt(size), 0n) ? buf : undefined;
    }, exeBase, windowIndex, (s) => {
      staticCamDiagCount += 1;
      if (staticCamDiagCount <= 60) console.log(`[prove-renderer] camera-chain win=${windowIndex} ${s}`);
    });
  } finally {
    k32.symbols.CloseHandle(handle);
    k32.close();
  }
}

export function shortestAngleDeltaDeg(a: number, b: number): number {
  let d = (((b - a) % 360) + 540) % 360 - 180;
  if (d < -180) d += 360;
  return Math.abs(d);
}

export function computeCameraDrift(offCamera: CameraPose, onCamera: CameraPose) {
  const translationCm = Math.hypot(onCamera.x - offCamera.x, onCamera.y - offCamera.y, onCamera.z - offCamera.z);
  const pitchDeg = shortestAngleDeltaDeg(offCamera.pitch, onCamera.pitch);
  const yawDeg = shortestAngleDeltaDeg(offCamera.yaw, onCamera.yaw);
  const rollDeg = shortestAngleDeltaDeg(offCamera.roll, onCamera.roll);
  return { translationCm, rotationDeg: Math.hypot(pitchDeg, yawDeg, rollDeg), pitchDeg, yawDeg, rollDeg };
}

export function validateCameraPoseDrift(
  offCamera: CameraPose | null | undefined,
  onCamera: CameraPose | null | undefined,
  limits: CameraDriftLimits = {},
): CameraDriftReport {
  const maxTranslationCm = limits.maxTranslationCm ?? MAX_CAMERA_TRANSLATION_DRIFT_CM;
  const maxRotationDeg = limits.maxRotationDeg ?? MAX_CAMERA_ROTATION_DRIFT_DEG;
  if (!isValidCameraPose(offCamera) || !isValidCameraPose(onCamera)) {
    return {
      passed: false, translationCm: null, rotationDeg: null, pitchDeg: null, yawDeg: null, rollDeg: null,
      maxTranslationCm, maxRotationDeg,
      reason: !isValidCameraPose(offCamera)
        ? "missing or invalid offCamera pose for renderer-off.png"
        : "missing or invalid onCamera pose for renderer-cutover-on.png",
    };
  }
  const d = computeCameraDrift(offCamera, onCamera);
  if (!offCamera.spawned || !onCamera.spawned) {
    return {
      passed: false, ...d, maxTranslationCm, maxRotationDeg,
      reason: !offCamera.spawned
        ? "renderer-off.png was captured before player pawn spawned (pre-spawn camera)"
        : "renderer-cutover-on.png was captured before player pawn spawned (pre-spawn camera)",
    };
  }
  const reasons: string[] = [];
  if (d.translationCm > maxTranslationCm) {
    reasons.push(`translation drift ${d.translationCm.toFixed(2)} cm > ${maxTranslationCm.toFixed(2)} cm`);
  }
  if (d.rotationDeg > maxRotationDeg) {
    reasons.push(
      `rotation drift ${d.rotationDeg.toFixed(3)} deg (dP=${d.pitchDeg.toFixed(2)}, dY=${d.yawDeg.toFixed(2)}, dR=${d.rollDeg.toFixed(2)}) > ${maxRotationDeg.toFixed(2)} deg`,
    );
  }
  return {
    passed: reasons.length === 0, ...d, maxTranslationCm, maxRotationDeg,
    reason: reasons.length > 0 ? `camera pose mismatch between renderer-off.png and renderer-cutover-on.png: ${reasons.join("; ")}` : undefined,
  };
}

export function assertCameraPoseDriftPassed(report: CameraDriftReport): void {
  if (!report.passed) throw new Failure(report.reason ?? "camera pose mismatch between renderer-off.png and renderer-cutover-on.png");
}

export function shouldRecaptureOffAfterRollback(
  offCamera: CameraPose | null | undefined,
  onCamera: CameraPose | null | undefined,
  limits: CameraDriftLimits = {},
): boolean {
  return !validateCameraPoseDrift(offCamera, onCamera, limits).passed;
}

export function createCameraSettlementState(): CameraSettlementState {
  return {
    settled: false, stableWindows: 0, preSpawnSkipped: 0, unsettledSkipped: 0,
    lastCamera: null, settledCamera: null, settledAtWindow: null,
  };
}

export function stepCameraSettlement(
  state: CameraSettlementState,
  sample: { inWorld: boolean; camera: CameraPose | null; windowIndex?: number },
  opts: { requiredStableWindows?: number; maxTranslationCm?: number; maxRotationDeg?: number } = {},
): CameraSettlementStepResult {
  const requiredStableWindows = Math.max(1, opts.requiredStableWindows ?? DEFAULT_SETTLEMENT_STABLE_WINDOWS);
  const maxTranslationCm = opts.maxTranslationCm ?? MAX_CAMERA_TRANSLATION_DRIFT_CM;
  const maxRotationDeg = opts.maxRotationDeg ?? MAX_CAMERA_ROTATION_DRIFT_DEG;
  if (!sample.inWorld) {
    return { state: { ...state, settled: false, stableWindows: 0, lastCamera: null }, action: "wait_in_world" };
  }
  if (!isValidCameraPose(sample.camera)) {
    return {
      state: { ...state, settled: false, stableWindows: 0, preSpawnSkipped: state.preSpawnSkipped + 1, lastCamera: null },
      action: "wait_camera",
    };
  }
  if (!sample.camera.spawned) {
    return {
      state: { ...state, settled: false, stableWindows: 0, preSpawnSkipped: state.preSpawnSkipped + 1, lastCamera: null },
      action: "wait_spawn",
    };
  }
  if (!state.lastCamera) {
    const settled = requiredStableWindows <= 1;
    return {
      state: {
        ...state, settled, stableWindows: 1, lastCamera: sample.camera,
        settledCamera: settled ? sample.camera : state.settledCamera,
        settledAtWindow: settled ? (sample.windowIndex ?? null) : state.settledAtWindow,
      },
      action: settled ? "settled" : "wait_settle",
    };
  }
  const d = computeCameraDrift(state.lastCamera, sample.camera);
  if (d.translationCm <= maxTranslationCm && d.rotationDeg <= maxRotationDeg) {
    const stableWindows = state.stableWindows + 1;
    const settled = stableWindows >= requiredStableWindows;
    return {
      state: {
        ...state, settled, stableWindows, lastCamera: sample.camera,
        settledCamera: settled ? sample.camera : state.settledCamera,
        settledAtWindow: settled ? (sample.windowIndex ?? null) : state.settledAtWindow,
      },
      action: settled ? "settled" : "wait_settle",
      driftFromPrev: { translationCm: d.translationCm, rotationDeg: d.rotationDeg },
    };
  }
  return {
    state: { ...state, settled: false, stableWindows: 1, unsettledSkipped: state.unsettledSkipped + 1, lastCamera: sample.camera },
    action: "wait_settle",
    driftFromPrev: { translationCm: d.translationCm, rotationDeg: d.rotationDeg },
  };
}

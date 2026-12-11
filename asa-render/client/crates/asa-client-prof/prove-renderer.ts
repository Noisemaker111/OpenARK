// Hidden TheIsland_WP renderer ingress A/B proof on an isolated ASA install.
import {
  copyFileSync, existsSync, linkSync, mkdirSync, mkdtempSync, readdirSync,
  readFileSync, renameSync, rmSync, symlinkSync, watch, writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import path from "node:path";
import { crc32, deflateSync } from "node:zlib";
import { dlopen, FFIType, ptr, toArrayBuffer } from "bun:ffi";
import { DEFAULT_HIDDEN_DESKTOP, enumDesktopWindows, spawnHidden, type HiddenProcess } from "../../../lib/hidden-launch";
import { Failure, main, need, step, verify, waitFor } from "../../../lib/run";
import { isInWorldWindow } from "../../../tools/grind";
import {
  DEFAULT_CACHE_DIR, DEFAULT_CLIENT_DIR, DEFAULT_CLIENT_LOADER_DLL, DEFAULT_ORIGIN_SCRIPT,
  DEFAULT_PAK99_UCAS, DEFAULT_PAK99_UTOC, DEFAULT_PROF_DLL, DEFAULT_STREAM_EXE, REPO_ROOT,
} from "../../../client-seed/launch-mp-thin";

type TelemetryCameraRaw = {
  x?: number;
  y?: number;
  z?: number;
  pitch?: number;
  yaw?: number;
  roll?: number;
  location?: [number, number, number];
  rotation?: [number, number, number];
  fov?: number;
  spawned?: boolean;
};

export type RealShaderCutoverTelemetry = {
  active: boolean;
  registered_psos: number;
  skipped_mesh_psos?: number;
  unshared_resource_skips?: number;
  promoted_shared_heaps?: number;
  shared_heap_fallbacks?: number;
  cutover_passes: number;
  shadow_passes: number;
  native_fallback_passes: number;
  total_vulkan_gpu_ms: number;
  last_error: string | null;
  vram_guard_skips?: number;
  pass_allowlist_filtered?: number;
  vis_culled_draws?: number;
  vis_culled_passes?: number;
};

export type RealShaderPassReceipt = {
  frame_index: number;
  pass_name: string;
  pass_signature: string;
  pso_hash: string;
  spirv_hash: string;
  e010_receipt_hash: string | null;
  decision: "NativeOnly" | "ShadowVerify" | "PixelExactCutover";
  fallback_reason: string;
  executed_on_vulkan: boolean;
  replaced_native: boolean;
  vulkan_gpu_ms: number;
  acquire_fence_value: number;
  signal_fence_value: number;
  imported_resource_count: number;
};

export type RealShaderPassReceiptsFile = {
  schema_version: number;
  telemetry: RealShaderCutoverTelemetry;
  imported_resources_active: number;
  timeline_fence: number;
  receipts: RealShaderPassReceipt[];
};

export type RealShaderCutoverSummary = {
  receiptsPath: string;
  pipelineDllPath: string;
  passFilter?: string;
  schemaVersion: number;
  active: boolean;
  registeredPsos: number;
  skippedMeshPsos: number;
  cutoverPasses: number;
  shadowPasses: number;
  nativeFallbackPasses: number;
  totalVulkanGpuMs: number;
  importedResourcesActive: number;
  timelineFence: number;
  totalReceipts: number;
  matchedReceipts: number;
  vulkanExecutedReceipts: number;
  replacedNativeReceipts: number;
  fallbackReasons: Record<string, number>;
  uniquePassNames: string[];
  lastError: string | null;
  telemetryWindows: number;
  vramGuardSkips?: number;
  passAllowlistFiltered?: number;
  passAllowlist?: string;
  minVramMb?: number;
  crashBreadcrumb?: CrashBreadcrumb | null;
  crashBreadcrumbDiagnosis?: string;
};

export type CrashBreadcrumb = {
  phase?: string;
  phase_id?: number;
  pass_seq?: number;
  pso_hash_prefix?: string;
  binding_count?: number;
  resource_ptr?: string;
  free_vram_mb?: number;
  submits_so_far?: number;
  exception_code?: string;
  exception_rip?: string;
  raw: string;
  values: Record<string, string>;
};

type Window = Parameters<typeof isInWorldWindow>[0] & {
  event: "window";
  camera?: TelemetryCameraRaw;
  real_shader_cutover?: RealShaderCutoverTelemetry;
  rust_renderer?: {
    stage: string;
    reason?: string;
    enabled: boolean;
    stock_present?: boolean;
    render_frame?: number;
    render_ms?: number | null;
    discovery_frames?: number;
    published_unix_us?: number;
    camera?: TelemetryCameraRaw;
    cutover?: {
      desired: boolean;
      bound: boolean;
      active_mode: number;
      cutover_frames: number;
      skip_cleanup_acks: number;
      fallback_events: number;
      last_fallback_reason: number;
      resize_epoch: number;
      slate_draws: number;
      direct_swapchain_share: boolean;
      gpu_ms: number;
      cull_ms: number;
      submit_ms: number;
      total_presents: number;
      stock_bypasses: number;
      last_error: string | null;
    };
  };
};

type TelemetryRecord =
  | Window
  | { event: "prof_init"; exe_base?: string; rust_renderer?: Window["rust_renderer"] }
  | { event: string; rust_renderer?: Window["rust_renderer"] };

type ParityLintDiagnostic = {
  code: string;
  slug: string;
  severity: "Error" | "Warning";
  pillar: string;
  impact_score: number;
  title: string;
};

type ParityLintResult = {
  capture_id: string;
  map_name: string;
  engine_version: string;
  frame_index: number;
  error_count: number;
  warning_count: number;
  diagnostics: ParityLintDiagnostic[];
  pillar_summary: Array<{
    pillar: string;
    errors: number;
    warnings: number;
    status: string;
  }>;
  pixel_diff?: {
    width: number;
    height: number;
    failing_tile_count: number;
    whole_frame: {
      delta_e_mean: number;
      delta_e_p95: number;
      delta_e_max: number;
      ssim: number;
      luma_hist_jsd: number;
      chroma_hist_jsd: number;
      hf_ratio: number;
      luma_mean_delta: number;
      highlight_clip_delta_pct: number;
    };
  };
};

export type ParityLintOptions = {
  nativePngPath?: string;
  vulkanPngPath?: string;
  baselinePngPath?: string;
};

export type ParityLintSummary = {
  auditPath: string;
  lintReportPath?: string;
  nativePngPath?: string;
  vulkanPngPath?: string;
  baselinePngPath?: string;
  exitCode?: number;
  strictFailed: boolean;
  missing?: boolean;
  error?: string;
  errorCount?: number;
  warningCount?: number;
  errorCodes?: string[];
  warningCodes?: string[];
  pillarSummary?: ParityLintResult["pillar_summary"];
  pixelDiff?: ParityLintResult["pixel_diff"];
};

export type CameraPose = {
  x: number; y: number; z: number;
  pitch: number; yaw: number; roll: number;
  fov?: number; spawned: boolean;
  acknowledgedPawn?: string; viewTarget?: string;
  source: "process_memory" | "telemetry";
  window?: number; capturedAtUnixMs?: number;
};

export type CameraDriftLimits = { maxTranslationCm?: number; maxRotationDeg?: number };

export type CameraDriftReport = {
  passed: boolean;
  translationCm: number | null; rotationDeg: number | null;
  pitchDeg: number | null; yawDeg: number | null; rollDeg: number | null;
  maxTranslationCm: number; maxRotationDeg: number; reason?: string;
};

export type CameraSettlementState = {
  settled: boolean; stableWindows: number;
  preSpawnSkipped: number; unsettledSkipped: number;
  lastCamera: CameraPose | null; settledCamera: CameraPose | null; settledAtWindow: number | null;
};

export type CameraSettlementAction = "wait_in_world" | "wait_camera" | "wait_spawn" | "wait_settle" | "settled";
export type CameraSettlementStepResult = {
  state: CameraSettlementState;
  action: CameraSettlementAction;
  driftFromPrev?: { translationCm: number; rotationDeg: number };
};
export type MemoryReader = (address: bigint, size: number) => Buffer | undefined;

/** Verified UE 5.8.3 (`ArkAscended.exe`, TS `0x8B49AECB`) pointer chain for local player spawn & camera POV. */
export const CLIENT_CAMERA_OFFSETS = {
  GENGINE_RVA: 0x0DEF5260n, ENGINE_WORLD_LIST: 0x12C0n,
  WORLD_CONTEXT_TYPE: 0x0000n, WORLD_CONTEXT_CURRENT_WORLD: 0x02C0n,
  WORLD_OWNING_GAME_INSTANCE: 0x04F8n, GAME_INSTANCE_LOCAL_PLAYERS: 0x0038n,
  PLAYER_CONTROLLER: 0x0030n, PC_ACKNOWLEDGED_PAWN: 0x0550n, PC_PLAYER_CAMERA_MANAGER: 0x0568n,
  PCM_VIEW_TARGET_TARGET: 0x0530n, PCM_VIEW_TARGET_POV: 0x0540n, PCM_CAMERA_CACHE_POV: 0x1A30n,
  MINIMAL_VIEW_INFO_LOCATION: 0x00n, MINIMAL_VIEW_INFO_ROTATION: 0x18n, MINIMAL_VIEW_INFO_FOV: 0x30n,
} as const;

export const MAX_CAMERA_TRANSLATION_DRIFT_CM = 50.0;
export const MAX_CAMERA_ROTATION_DRIFT_DEG = 1.0;
export const DEFAULT_SETTLEMENT_STABLE_WINDOWS = 2;

export type ProveRendererCliOptions = {
  onlyPlan: boolean; smoke: boolean; allowLintFail: boolean; cutoverMode: boolean;
  /** `--help` / `-h`: print usage and exit 0 without requiring a run mode. */
  help: boolean;
  /** `--dry-run` (alias of `--plan`): print the resolved launch plan, skipping artifact pre-checks. */
  dryRun: boolean;
  realShaderCutover: boolean; shadowVerify: boolean; maxShadowPasses?: number;
  /** `--native-baseline`: stock native run (cutover + vis-cull explicitly OFF) measuring baseline FPS/VRAM/RAM. */
  nativeBaseline: boolean;
  /** `--uncapped`: omit the `-FPS=60` clarity cap (Phase 3 · Track 4 speed benchmarks only). */
  uncapped: boolean;
  vkPipelineDllPath?: string;
  baselinePngPath?: string; captureD3d12: boolean; passFilter?: string;
  rtReadback: boolean; captureFrameIndex?: number;
  maxCameraDriftCm: number; maxCameraRotDeg: number;
  passAllowlist?: string;
  minVramMb?: number;
  crashBreadcrumbPath?: string;
  /** Progressive ShadowVerify rungs (`--pass-ladder`); undefined = single-run mode. */
  passLadder?: PassLadderRung[];
  /** Raw `--pass-ladder` spec text (`""` = bare flag, default rungs). */
  passLadderSpec?: string;
  /** Ladder receipt path (`--out`); defaults under `.runs/renderer/` in ladder mode. */
  outPath?: string;
  /**
   * `--save-snapshot [path]`: after a successful legacy host (`--cutover` /
   * phase-2) run, persist the durable `ARKVKSP2` scene snapshot to `path`
   * and copy the native `renderer-off.png` beside it as `island-ref.png`.
   * Bare flag = `DEFAULT_SNAPSHOT_PATH`. The Rust host writes the snapshot
   * only when `ASA_RENDERER_DUMP_SCENE` is set (see `SNAPSHOT_DUMP_ENV`).
   */
  saveSnapshot?: string;
};

export const DEFAULT_MIN_VRAM_MB = 512;

/**
 * Env var the Rust host (`ark-renderer-host` `live/mod.rs`) checks for the
 * ARKVKSP2 scene-snapshot dump: when set, its value is the snapshot output
 * path. This is the ONLY snapshot env var the host honours (there is no
 * `ASA_RENDERER_SNAPSHOT_OUT`); `render-dev.ts live` already uses it.
 */
export const SNAPSHOT_DUMP_ENV = "ASA_RENDERER_DUMP_SCENE";

/** Default `--save-snapshot` path (`%USERPROFILE%\.cache\openark\island-snapshot.arkvksp2`). */
export const DEFAULT_SNAPSHOT_PATH = path.join(homedir(), ".cache", "openark", "island-snapshot.arkvksp2");

/** Reference PNG copied next to the snapshot (`island-ref.png`) for the offline `render-dev.ts once` loop. */
export function snapshotRefPngPath(snapshotPath: string): string {
  return path.join(path.dirname(path.resolve(snapshotPath)), "island-ref.png");
}

/**
 * Copies the successful run's native `renderer-off.png` to `island-ref.png`
 * beside `snapshotPath` (the reference the 84 ms `render-dev.ts once` loop
 * diffs against). Returns the ref path, or `undefined` when no native PNG
 * exists yet (e.g. a `--dry-run` plan). `copy` is injectable for tests.
 */
export function copyRendererOffToSnapshotRef(
  outputDir: string,
  snapshotPath: string,
  copy: (src: string, dst: string) => void = copyFileSync,
  exists: (file: string) => boolean = existsSync,
): string | undefined {
  const src = path.join(outputDir, "renderer-off.png");
  if (!exists(src)) return undefined;
  const dst = snapshotRefPngPath(snapshotPath);
  mkdirSync(path.dirname(dst), { recursive: true });
  copy(src, dst);
  return dst;
}

/** One rung of the progressive live pass ladder (`--pass-ladder`). */
export type PassLadderRung = {
  /** Human label (`seq=0..5` or `all`), also used for the failing-rung report. */
  label: string;
  /** Inclusive max pass_seq for numeric rungs; `null` for the unbounded `all` rung. */
  maxSeq: number | null;
  /** `ASA_REAL_SHADER_PASS_ALLOWLIST` spec for this rung (`undefined` = allow all). */
  allowlist?: string;
  /** Live runs always cap at `-FPS=60` (existing real-shader behaviour). */
  fps: 60;
};

export type PassLadderRungExecutorResult = {
  passed: boolean;
  exitCode?: number | null;
  diagnosis?: string;
  crashBreadcrumb?: CrashBreadcrumb | string | null;
  summary?: RealShaderCutoverSummary | null;
  /** Child stdout+stderr text (or its log path) used to enrich a missing-breadcrumb diagnosis. */
  childLog?: string;
  childLogPath?: string;
};

export type PassLadderRungResult = PassLadderRung & {
  passed: boolean;
  exitCode: number | null;
  /** Single-line diagnosis (breadcrumb-derived on failure). */
  diagnosis: string;
  crashBreadcrumb: CrashBreadcrumb | null;
  summary?: RealShaderCutoverSummary | null;
};

export type PassLadderReceipt = {
  schema_version: 1;
  mode: "pass-ladder";
  fps: 60;
  passed: boolean;
  failedRung: string | null;
  totalRungs: number;
  completedRungs: number;
  rungs: PassLadderRungResult[];
};

/** Default progressive ladder spec when `--pass-ladder` is given without a value. */
export const DEFAULT_PASS_LADDER_SPEC = "1,5,20,all";

/** Largest pass_seq a ladder rung may name; absurd seqs fail closed instead of minting a fake `all`-equivalent rung. */
export const MAX_PASS_LADDER_SEQ = 1_000_000;
/** Largest rung count a ladder spec may mint; unbounded lists fail closed instead of exploding the run. */
export const MAX_PASS_LADDER_RUNGS = 64;

export type D3d12CaptureManifest = {
  schema_version: number; frame_index: number; world_active: boolean;
  summary?: {
    total_passes?: number; total_draws?: number; total_draw_instanced?: number;
    total_draw_indexed_instanced?: number; total_dispatches?: number;
    total_dispatch_mesh?: number; total_execute_indirect?: number;
    unique_shaders?: number; unique_root_signatures?: number; unique_psos?: number;
    shader_dedup_hits?: number; rootsig_dedup_hits?: number; pso_dedup_hits?: number;
    unresolved_pso_binds?: number; events_truncated?: boolean;
  };
  shaders?: Array<{ sha256: string; path: string; format?: string; stage?: string; shader_model?: string; byte_size?: number }>;
  root_signatures?: Array<{ sha256: string; path: string; byte_size?: number }>;
  psos?: Array<{ pso_hash: string; kind?: string; root_signature_sha256?: string | null; shaders?: Record<string, string> }>;
  passes?: Array<{
    pass_index: number; name: string; path: string; depth: number;
    draw_instanced?: number; draw_indexed_instanced?: number; dispatches?: number;
    dispatch_mesh?: number; execute_indirect?: number;
    pso_hashes?: string[]; root_signature_hashes?: string[];
  }>;
};

export type DxilVkBatchSummary = {
  backend: string; dxil_spirv_version: string; binding_model?: string;
  validate_requested: boolean; total: number; translated: number;
  failed: number; validated: number; validation_failed: number;
  cache_hits?: number; cache_misses?: number;
  by_stage: Record<string, number>; by_shader_model: Record<string, number>;
  shaders?: Array<{
    input_path: string; output_spv?: string | null; sha256?: string | null;
    stage?: string | null; shader_model?: string | null; profile?: string | null;
    status: string; validated?: boolean | null; validator?: string | null; error?: string | null;
  }>;
};

export type D3d12CaptureSummary = {
  captureDir: string; manifestPath: string; shadersDir: string; spirvOutDir: string;
  summaryPath?: string; passFilter?: string; rtReadback: boolean;
  frameIndex: number; worldActive: boolean;
  rdgPassCount: number; matchedRdgPassCount: number;
  matchedPassNames?: string[]; matchedShaderCount?: number;
  uniqueShaders: number; uniqueRootSignatures: number; uniquePsos: number;
  totalDraws: number; totalDispatches: number; totalDispatchMesh: number; totalExecuteIndirect: number;
  rtReadbackFiles?: string[];
  translation: {
    command: string[]; exitCode: number; backend?: string; dxilSpirvVersion?: string;
    validateRequested: boolean; total: number; translated: number; failed: number;
    validated: number; validationFailed: number;
    byStage: Record<string, number>; byShaderModel: Record<string, number>; error?: string;
  };
};

export const PROVE_RENDERER_USAGE = `Usage: bun asa-render/client/crates/asa-client-prof/prove-renderer.ts <mode> [options]

Modes (exactly one):
  --real-shader-cutover     Real-shader Vulkan cutover proof
  --capture-d3d12           Capture live UE5 DXIL shaders/pass RTs (offline translation)
  --native-baseline         Stock native run (cutover/vis-cull OFF) measuring baseline FPS/VRAM/RAM
  --cutover                 Legacy Rust Vulkan renderer cutover (ark_renderer_host.dll)

Options:
  --shadow-verify           Shadow-verify mode (implies --real-shader-cutover)
  --pass-ladder [spec]      Progressive ShadowVerify rungs (default: ${DEFAULT_PASS_LADDER_SPEC})
  --pass-allowlist <spec>   ASA_REAL_SHADER_PASS_ALLOWLIST spec
  --uncapped                Omit the -FPS=60 clarity cap
  --out <path>              Receipt/ladder JSON output path
  --save-snapshot [path]    Also persist the ARKVKSP2 scene snapshot to <path>
                            (default: ${DEFAULT_SNAPSHOT_PATH}) and copy
                            renderer-off.png beside it as island-ref.png;
                            sets ASA_RENDERER_DUMP_SCENE for the Rust host.
                            Legacy host mode only (--cutover / phase-2).
  --dry-run                 Print the resolved launch plan and exit 0 (no DLL pre-checks)
  --plan                    Alias for --dry-run
  --help, -h                Print this usage and exit 0

Other flags: --smoke --allow-lint-fail --max-shadow-passes <n> --pass-filter <s>
  --rt-readback --capture-frame-index <n> --vk-pipeline-dll <path> --baseline-png <path>
  --min-vram-mb <n> --crash-breadcrumb-path <path> --max-camera-drift-cm <n> --max-camera-rot-deg <n>`;

export const BUILD_LIVE_DLLS_HINT = "run: bun tools/openark.ts build-live-dlls";

/** Actionable missing-artifact message, e.g. for the stream exe pre-check. */
export function missingArtifactMessage(file: string): string {
  return `missing ${file} — ${BUILD_LIVE_DLLS_HINT}`;
}

/** `ark_renderer_host.dll` locations, workspace-root build first (where `openark build-live-dlls --cutover` lands it), crate-local build second. */
export const RENDERER_HOST_DLL_RELATIVE_CANDIDATES = [
  ["target", "release", "ark_renderer_host.dll"],
  ["crates", "ark-renderer-host", "target", "release", "ark_renderer_host.dll"],
] as const;

/**
 * Resolve `ark_renderer_host.dll`: explicit path wins, else the first existing
 * candidate under `repoRoot` (`target/release/...` before
 * `crates/ark-renderer-host/target/release/...`), else the workspace-root
 * candidate so the missing-artifact hint names the `build-live-dlls` path.
 */
export function resolveRendererHostDll(
  repoRoot: string = REPO_ROOT,
  explicit?: string,
  exists: (file: string) => boolean = existsSync,
): string {
  if (explicit && explicit.trim().length > 0) return path.resolve(explicit);
  const candidates = RENDERER_HOST_DLL_RELATIVE_CANDIDATES.map((rel) => path.join(repoRoot, ...rel));
  return candidates.find((candidate) => exists(candidate)) ?? candidates[0]!;
}

/**
 * Artifacts the pre-launch check must require. Always includes the loader,
 * prof payload, and `asa-client-stream.exe` (forgetting the stream exe used
 * to surface only as a cryptic Win32 error 3 mid-launch); the Vulkan pipeline
 * DLL is added in real-shader cutover mode.
 */
export function resolveRequiredArtifacts(opts: {
  realShaderCutover?: boolean;
  cutoverMode?: boolean;
  hostDll?: string;
  vkPipelineDll?: string;
  loaderDll?: string;
  profDll?: string;
  streamExe?: string;
  repoRoot?: string;
} = {}): string[] {
  const files = [
    opts.loaderDll ?? DEFAULT_CLIENT_LOADER_DLL,
    opts.profDll ?? DEFAULT_PROF_DLL,
    opts.streamExe ?? DEFAULT_STREAM_EXE,
  ];
  if (opts.realShaderCutover) files.push(opts.vkPipelineDll ?? resolveVkPipelineDll());
  if (opts.cutoverMode) files.push(opts.hostDll ?? resolveRendererHostDll(opts.repoRoot));
  return files;
}

/** Fail-closed pre-check: throws with the `build-live-dlls` hint on the first missing artifact. */
export function assertRequiredArtifactsExist(
  files: string[],
  exists: (file: string) => boolean = existsSync,
): void {
  for (const file of files) {
    if (!exists(file)) throw new Failure(missingArtifactMessage(file));
  }
}

/**
 * Derives the per-frame ShadowVerify execution cap from a `seq=` allowlist
 * clause (`seq=0..60` → 61, `seq=5` → 1, `seq=0..4,10..19` → 15), clamped to
 * the Rust hard cap (64). Returns `undefined` when the spec carries no
 * parseable `seq=` clause or a range is inverted, so callers fall back to
 * the Rust default instead of guessing. Explicit `--max-shadow-passes` and
 * `ASA_REAL_SHADER_MAX_SHADOW_PASSES` always win over this derivation.
 */
export function deriveMaxShadowPassesFromAllowlist(spec: string): number | undefined {
  const match = spec.match(/(?:^|[,;]\s*)seq\s*=\s*([0-9]+(?:\.\.[0-9]+)?(?:\s*,\s*[0-9]+(?:\.\.[0-9]+)?)*)/i);
  if (!match) return undefined;
  let count = 0;
  for (const tok of match[1]!.split(",")) {
    const t = tok.trim();
    const range = t.split("..");
    if (range.length === 2) {
      const lo = Number(range[0]), hi = Number(range[1]);
      if (!Number.isSafeInteger(lo) || !Number.isSafeInteger(hi) || hi < lo) return undefined;
      count += hi - lo + 1;
    } else if (/^\d+$/.test(t)) {
      count += 1;
    } else {
      return undefined;
    }
  }
  return count > 0 ? Math.min(count, 64) : undefined;
}
const MIN_STEADY_CUTOVER_FRAMES = 20;

export function parseCliArgs(
  argv: string[],
  env: Record<string, string | undefined> = process.env,
): ProveRendererCliOptions {
  let onlyPlan = false, smoke = false, allowLintFail = false, cutoverFlag = false;
  let help = false, dryRun = false;
  let realShaderFlag = false, shadowVerifyFlag = false;
  let maxShadowPasses: number | undefined;
  let vkPipelineDllPath = env.ASA_VK_PIPELINE_DLL;
  let baselinePngPath = env.ASA_RENDERER_BASELINE_PNG;
  let captureD3d12 = false, passFilter: string | undefined, rtReadback = false;
  let captureFrameIndex: number | undefined;
  let maxCameraDriftCm = MAX_CAMERA_TRANSLATION_DRIFT_CM;
  let maxCameraRotDeg = MAX_CAMERA_ROTATION_DRIFT_DEG;
  let passAllowlist: string | undefined = env.ASA_REAL_SHADER_PASS_ALLOWLIST?.trim() || undefined;
  let passAllowlistFromCli = false;
  let minVramMb: number | undefined;
  let crashBreadcrumbPath: string | undefined = env.ASA_CRASH_BREADCRUMB_PATH?.trim() || undefined;
  let passLadderRequested = false;
  let passLadderRaw = "";
  let outPath: string | undefined;
  let saveSnapshot: string | undefined;
  let saveSnapshotRequested = false;
  let nativeBaseline = false;
  let uncapped = false;

  const takeValue = (flag: string, idx: number): string => {
    const val = argv[idx + 1];
    if (!val || val.startsWith("--")) throw new Failure(`${flag} requires a value`);
    return val;
  };
  const parseNonNegInt = (flag: string, raw: string): number => {
    if (!/^\d+$/.test(raw.trim())) throw new Failure(`invalid ${flag}: ${raw}`);
    const parsed = Number.parseInt(raw.trim(), 10);
    if (!Number.isFinite(parsed) || parsed < 0) throw new Failure(`invalid ${flag}: ${raw}`);
    return parsed;
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!;
    if (arg === "--help" || arg === "-h") help = true;
    else if (arg === "--dry-run") { dryRun = true; onlyPlan = true; }
    else if (arg === "--plan") { onlyPlan = true; dryRun = true; }
    else if (arg === "--smoke") smoke = true;
    else if (arg === "--allow-lint-fail") allowLintFail = true;
    else if (arg === "--cutover") cutoverFlag = true;
    else if (arg === "--real-shader-cutover") realShaderFlag = true;
    else if (arg === "--shadow-verify") shadowVerifyFlag = true;
    else if (arg === "--max-shadow-passes") { maxShadowPasses = parseNonNegInt("--max-shadow-passes", takeValue("--max-shadow-passes", i)); i++; }
    else if (arg.startsWith("--max-shadow-passes=")) maxShadowPasses = parseNonNegInt("--max-shadow-passes", arg.slice("--max-shadow-passes=".length));
    else if (arg === "--capture-d3d12") captureD3d12 = true;
    else if (arg === "--rt-readback") rtReadback = true;
    else if (arg === "--vk-pipeline-dll") { vkPipelineDllPath = takeValue("--vk-pipeline-dll", i); i++; }
    else if (arg.startsWith("--vk-pipeline-dll=")) vkPipelineDllPath = arg.slice("--vk-pipeline-dll=".length) || undefined;
    else if (arg === "--baseline-png") { baselinePngPath = takeValue("--baseline-png", i); i++; }
    else if (arg.startsWith("--baseline-png=")) baselinePngPath = arg.slice("--baseline-png=".length) || undefined;
    else if (arg === "--pass-filter") { passFilter = takeValue("--pass-filter", i); i++; }
    else if (arg.startsWith("--pass-filter=")) {
      const v = arg.slice("--pass-filter=".length);
      if (!v) throw new Failure("--pass-filter requires a non-empty substring");
      passFilter = v;
    } else if (arg === "--capture-frame-index") {
      captureFrameIndex = parseNonNegInt("--capture-frame-index", takeValue("--capture-frame-index", i)); i++;
    } else if (arg === "--max-camera-drift-cm") {
      const raw = takeValue("--max-camera-drift-cm", i);
      const parsed = Number(raw);
      if (!Number.isFinite(parsed) || parsed < 0) throw new Failure(`invalid --max-camera-drift-cm: ${raw}`);
      maxCameraDriftCm = parsed; i++;
    } else if (arg === "--max-camera-rot-deg") {
      const raw = takeValue("--max-camera-rot-deg", i);
      const parsed = Number(raw);
      if (!Number.isFinite(parsed) || parsed < 0) throw new Failure(`invalid --max-camera-rot-deg: ${raw}`);
      maxCameraRotDeg = parsed; i++;
    } else if (arg === "--pass-allowlist") { passAllowlist = takeValue("--pass-allowlist", i); passAllowlistFromCli = true; i++; }
    else if (arg.startsWith("--pass-allowlist=")) {
      const v = arg.slice("--pass-allowlist=".length);
      if (!v.trim()) throw new Failure("--pass-allowlist requires a non-empty spec");
      passAllowlist = v;
      passAllowlistFromCli = true;
    } else if (arg === "--min-vram-mb") { minVramMb = parseNonNegInt("--min-vram-mb", takeValue("--min-vram-mb", i)); i++; }
    else if (arg.startsWith("--min-vram-mb=")) minVramMb = parseNonNegInt("--min-vram-mb", arg.slice("--min-vram-mb=".length));
    else if (arg === "--crash-breadcrumb-path") { crashBreadcrumbPath = takeValue("--crash-breadcrumb-path", i); i++; }
    else if (arg.startsWith("--crash-breadcrumb-path=")) crashBreadcrumbPath = arg.slice("--crash-breadcrumb-path=".length) || undefined;
    else if (arg === "--pass-ladder") {
      // Optional value: consume the next token only when it is not another flag.
      passLadderRequested = true;
      const next = argv[i + 1];
      if (next && !next.startsWith("--")) { passLadderRaw = next; i++; }
    } else if (arg.startsWith("--pass-ladder=")) {
      const v = arg.slice("--pass-ladder=".length);
      if (!v.trim()) throw new Failure("invalid --pass-ladder: (empty spec)");
      passLadderRequested = true;
      passLadderRaw = v;
    } else if (arg === "--native-baseline") nativeBaseline = true;
    else if (arg === "--uncapped") uncapped = true;
    else if (arg === "--out") { outPath = takeValue("--out", i); i++; }
    else if (arg.startsWith("--out=")) {
      const v = arg.slice("--out=".length);
      if (!v.trim()) throw new Failure("--out requires a non-empty path");
      outPath = v;
    } else if (arg === "--save-snapshot") {
      // Optional value: consume the next token only when it is not another flag.
      saveSnapshotRequested = true;
      const next = argv[i + 1];
      if (next && !next.startsWith("--")) { saveSnapshot = next; i++; }
    } else if (arg.startsWith("--save-snapshot=")) {
      const v = arg.slice("--save-snapshot=".length);
      if (!v.trim()) throw new Failure("--save-snapshot requires a non-empty path");
      saveSnapshotRequested = true;
      saveSnapshot = v;
    }
  }

  let passLadder: PassLadderRung[] | undefined;
  if (passLadderRequested) {
    if (captureD3d12) throw new Failure("--pass-ladder requires --shadow-verify (cannot combine with --capture-d3d12)");
    if (onlyPlan) throw new Failure("--pass-ladder cannot be combined with --plan");
    if (passAllowlistFromCli) throw new Failure("--pass-ladder cannot be combined with --pass-allowlist (ladder rungs own the allowlist)");
    passLadder = parsePassLadderSpec(passLadderRaw || undefined);
  }
  const shadowRequested = shadowVerifyFlag || passLadderRequested;

  if (nativeBaseline && captureD3d12) {
    throw new Failure("--native-baseline cannot be combined with --capture-d3d12 (stock baseline run only)");
  }
  if (nativeBaseline && passLadderRequested) {
    throw new Failure("--native-baseline cannot be combined with --pass-ladder (stock baseline run only)");
  }
  if (nativeBaseline && shadowRequested) {
    throw new Failure("--native-baseline cannot be combined with --shadow-verify (stock baseline run only)");
  }
  if (nativeBaseline && realShaderFlag) {
    throw new Failure("--native-baseline cannot be combined with --real-shader-cutover (cutover is strictly OFF in baseline mode)");
  }
  if (nativeBaseline && env.ASA_REAL_SHADER_CUTOVER === "1") {
    throw new Failure("--native-baseline conflicts with ASA_REAL_SHADER_CUTOVER=1 (unset it or drop --native-baseline)");
  }
  if (shadowRequested && captureD3d12) {
    throw new Failure("--shadow-verify requires --real-shader-cutover (cannot combine with --capture-d3d12)");
  }
  if (nativeBaseline && cutoverFlag) {
    throw new Failure("--native-baseline cannot be combined with --cutover (stock baseline run only)");
  }
  if (nativeBaseline && env.ASA_RUST_RENDERER_CUTOVER === "1") {
    throw new Failure("--native-baseline conflicts with ASA_RUST_RENDERER_CUTOVER=1 (unset it or drop --native-baseline)");
  }
  if (shadowVerifyFlag && (cutoverFlag || captureD3d12)) {
    throw new Failure("--shadow-verify requires --real-shader-cutover (cannot combine with --cutover or --capture-d3d12)");
  }
  if (realShaderFlag && cutoverFlag) {
    throw new Failure("--real-shader-cutover cannot be combined with legacy --cutover");
  }
  if (realShaderFlag && captureD3d12) {
    throw new Failure("--real-shader-cutover cannot be combined with --capture-d3d12");
  }
  if (captureD3d12 && cutoverFlag) {
    throw new Failure("--capture-d3d12 cannot be combined with --cutover (both hook FD3D12Viewport::PresentChecked)");
  }
  const realShaderCutover = !captureD3d12 && !nativeBaseline && !cutoverFlag && (realShaderFlag || shadowRequested || env.ASA_REAL_SHADER_CUTOVER === "1");
  const shadowVerify = realShaderCutover && (shadowRequested || env.ASA_REAL_SHADER_SHADOW_MODE === "1");
  if (maxShadowPasses === undefined && realShaderCutover && env.ASA_REAL_SHADER_MAX_SHADOW_PASSES) {
    maxShadowPasses = parseNonNegInt("ASA_REAL_SHADER_MAX_SHADOW_PASSES", env.ASA_REAL_SHADER_MAX_SHADOW_PASSES);
  }
  // Scale the per-frame cap with the requested rung (Phase 2 · Track 3e):
  // `seq=0..60` must not inherit the Rust default of 8 passes/frame.
  // Explicit CLI/env values above always take precedence.
  if (maxShadowPasses === undefined && realShaderCutover && passAllowlist) {
    maxShadowPasses = deriveMaxShadowPassesFromAllowlist(passAllowlist);
  }
  if (minVramMb === undefined && env.ASA_REAL_SHADER_MIN_VRAM_MB?.trim()) {
    minVramMb = parseNonNegInt("ASA_REAL_SHADER_MIN_VRAM_MB", env.ASA_REAL_SHADER_MIN_VRAM_MB);
  }
  const cutoverMode = !captureD3d12 && !nativeBaseline && !realShaderCutover && (cutoverFlag || env.ASA_RUST_RENDERER_CUTOVER === "1");
  if (saveSnapshotRequested) {
    // The ARKVKSP2 dump is written by the legacy Rust host (phase-2/cutover);
    // the real-shader pipeline and D3D12 capture never emit it, so fail closed
    // instead of silently discarding the requested snapshot.
    if (realShaderCutover) {
      throw new Failure("--save-snapshot requires the legacy Rust host (--cutover or phase-2 run); the real-shader cutover path never dumps an ARKVKSP2 snapshot");
    }
    if (captureD3d12) {
      throw new Failure("--save-snapshot cannot be combined with --capture-d3d12 (capture mode records no ARKVKSP2 scene snapshot)");
    }
    if (nativeBaseline) {
      throw new Failure("--save-snapshot cannot be combined with --native-baseline (stock baseline run only)");
    }
    // Bare flag resolves to the durable cache default; an explicit path wins.
    saveSnapshot = saveSnapshot ? path.resolve(saveSnapshot) : DEFAULT_SNAPSHOT_PATH;
  }
  if (!captureD3d12 && !realShaderCutover && !cutoverMode && !nativeBaseline && !help && !onlyPlan && !dryRun) {
    throw new Failure("prove-renderer requires --capture-d3d12, --real-shader-cutover, --cutover, or --native-baseline (use --native-baseline for a stock baseline run)");
  }
  return {
    onlyPlan, smoke, allowLintFail, help, dryRun, cutoverMode, realShaderCutover, shadowVerify, maxShadowPasses, nativeBaseline, uncapped,
    vkPipelineDllPath, baselinePngPath, captureD3d12, passFilter, rtReadback, captureFrameIndex,
    maxCameraDriftCm, maxCameraRotDeg, passAllowlist, minVramMb, crashBreadcrumbPath,
    passLadder,
    passLadderSpec: passLadderRequested ? passLadderRaw : undefined,
    outPath,
    saveSnapshot,
  };
}

/** Real-shader cutover always requires full camera settlement (even with `--smoke`) so wake-up pitch never skews E010. */
export function getRequiredSettlementWindows(
  cli: Pick<ProveRendererCliOptions, "smoke" | "realShaderCutover">,
): number {
  return cli.realShaderCutover ? DEFAULT_SETTLEMENT_STABLE_WINDOWS : (cli.smoke ? 1 : DEFAULT_SETTLEMENT_STABLE_WINDOWS);
}

export function resolveVkPipelineDll(repoRoot: string = REPO_ROOT, explicit?: string): string {
  if (explicit && explicit.trim().length > 0) return path.resolve(explicit);
  for (const rel of [
    ["crates", "ark-vk-pipeline", "target", "x86_64-pc-windows-msvc", "release", "ark_vk_pipeline.dll"],
    ["crates", "ark-vk-pipeline", "target", "release", "ark_vk_pipeline.dll"],
    ["target", "x86_64-pc-windows-msvc", "release", "ark_vk_pipeline.dll"],
    ["target", "release", "ark_vk_pipeline.dll"],
    ["crates", "ark-vk-pipeline", "target", "x86_64-pc-windows-msvc", "debug", "ark_vk_pipeline.dll"],
    ["crates", "ark-vk-pipeline", "target", "debug", "ark_vk_pipeline.dll"],
  ]) {
    const candidate = path.join(repoRoot, ...rel);
    if (existsSync(candidate)) return candidate;
  }
  return path.join(repoRoot, "crates", "ark-vk-pipeline", "target", "x86_64-pc-windows-msvc", "release", "ark_vk_pipeline.dll");
}

export function buildClientEnv(opts: {
  outputDir: string; hostDll: string; sidecarPath: string;
  telemetryPath: string; parityAuditPath: string;
  vkPipelineDll?: string; receiptsOutPath?: string; crashBreadcrumbPath?: string; snapshotPath?: string;
  cli: Pick<ProveRendererCliOptions, "cutoverMode" | "captureD3d12" | "passFilter" | "rtReadback" | "captureFrameIndex"> & {
    realShaderCutover?: boolean;
    nativeBaseline?: boolean;
    shadowVerify?: boolean;
    maxShadowPasses?: number;
    passAllowlist?: string;
    minVramMb?: number;
    crashBreadcrumbPath?: string;
    saveSnapshot?: string;
  };
  parentEnv?: Record<string, string | undefined>;
}): Record<string, string> {
  const parentEnv = opts.parentEnv ?? process.env;
  if (opts.cli.nativeBaseline) {
    // Stock native baseline: same telemetry/capture hooks as the capture mode,
    // but real-shader cutover and vis-cull are explicitly OFF (never inherited
    // from an armed parent env), and no Vulkan pipeline DLL is deployed.
    return {
      ASA_OPT_OVERRIDE_FILE: opts.sidecarPath,
      ASA_PROF_OUT: opts.telemetryPath, ASA_PROF_RUN: "native_baseline",
      ASA_CLIENT_HOOKS: "1", ASA_CLIENT_DLSS: "1", ASA_GPU_PROF: "1", ASA_ALL_OPTS: "1",
      // spawnHidden merges this over process.env, so every arming var from a
      // dirty parent must be explicitly disarmed/cleared here, not just omitted.
      ASA_REAL_SHADER_CUTOVER: "0",
      ASA_REAL_SHADER_VIS_CULL: "0",
      ASA_RUST_RENDERER: "0",
      ASA_RUST_RENDERER_CUTOVER: "0",
      ASA_REAL_SHADER_SHADOW_MODE: "0",
      ASA_REAL_SHADER_PROMOTE_SHARED_HEAPS: "0",
      ASA_CAPTURE_D3D12_FRAME: "0",
      ASA_VK_PIPELINE_DLL: "",
      ASA_REAL_SHADER_RECEIPTS_OUT: "",
      ASA_REAL_SHADER_PASS_ALLOWLIST: "",
      ASA_RENDERER_HOST_PATH: "",
      ASA_REAL_SHADER_SHADOW_OUT: "",
      ASA_CAPTURE_D3D12_OUT: "",
    };
  }
  if (opts.cli.realShaderCutover) {
    const deployedDll = opts.vkPipelineDll
      ?? path.join(opts.outputDir, "game", "ShooterGame", "Binaries", "Win64", "ark_vk_pipeline.dll");
    const receiptsOut = opts.receiptsOutPath ?? path.join(opts.outputDir, "pass_receipts.json");
    const shadowMode = opts.cli.shadowVerify || parentEnv.ASA_REAL_SHADER_SHADOW_MODE === "1";
    const maxShadow = opts.cli.maxShadowPasses !== undefined
      ? String(opts.cli.maxShadowPasses)
      : parentEnv.ASA_REAL_SHADER_MAX_SHADOW_PASSES;
    return {
      ASA_RUST_RENDERER: "0", ASA_RUST_RENDERER_CUTOVER: "0", ASA_CAPTURE_D3D12_FRAME: "0",
      ASA_RENDERER_HOST_PATH: "",
      ASA_OPT_OVERRIDE_FILE: opts.sidecarPath,
      ASA_PROF_OUT: opts.telemetryPath, ASA_PROF_RUN: "real_shader_cutover",
      ASA_CLIENT_HOOKS: "1", ASA_CLIENT_DLSS: "1", ASA_GPU_PROF: "1", ASA_ALL_OPTS: "1",
      ASA_REAL_SHADER_CUTOVER: "1",
      ASA_VK_PIPELINE_DLL: deployedDll,
      ASA_REAL_SHADER_RECEIPTS_OUT: receiptsOut,
      ...(shadowMode ? { ASA_REAL_SHADER_SHADOW_MODE: "1" } : {}),
      // Opt-in shared-heap promotion + same-frame shadow PNG capture go hand in hand
      // with `--shadow-verify` so promoted DEFAULT resources become Vulkan-importable.
      ...(shadowMode || parentEnv.ASA_REAL_SHADER_PROMOTE_SHARED_HEAPS === "1"
        ? { ASA_REAL_SHADER_PROMOTE_SHARED_HEAPS: "1" }
        : {}),
      ...(shadowMode
        ? { ASA_REAL_SHADER_SHADOW_OUT: parentEnv.ASA_REAL_SHADER_SHADOW_OUT?.trim() ? parentEnv.ASA_REAL_SHADER_SHADOW_OUT : path.join(opts.outputDir, "passes") }
        : {}),
      ...(maxShadow !== undefined && maxShadow !== "" ? { ASA_REAL_SHADER_MAX_SHADOW_PASSES: maxShadow } : {}),
      // Delay first shadow attempts until well past the spawn streaming spike
      // (menu presents at ~100fps burn the counter quickly; 1200 ≈ settled gameplay).
      ...(parentEnv.ASA_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES
        ? { ASA_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES: parentEnv.ASA_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES }
        : shadowMode ? { ASA_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES: "1200" } : {}),
      ...(opts.cli.passFilter ? { ASA_REAL_SHADER_PASS_FILTER: opts.cli.passFilter } : {}),
      ...(parentEnv.ASA_VK_PIPELINE_CACHE_DIR ? { ASA_VK_PIPELINE_CACHE_DIR: parentEnv.ASA_VK_PIPELINE_CACHE_DIR } : {}),
      ...(parentEnv.ASA_VK_ICD_PATH ? { ASA_VK_ICD_PATH: parentEnv.ASA_VK_ICD_PATH } : {}),
      ...(parentEnv.ASA_REAL_SHADER_ENABLE_GPU ? { ASA_REAL_SHADER_ENABLE_GPU: parentEnv.ASA_REAL_SHADER_ENABLE_GPU } : {}),
      ...(parentEnv.ASA_REAL_SHADER_VALIDATE_SPIRV ? { ASA_REAL_SHADER_VALIDATE_SPIRV: parentEnv.ASA_REAL_SHADER_VALIDATE_SPIRV } : {}),
      ASA_CRASH_BREADCRUMB_PATH: opts.crashBreadcrumbPath
        ?? opts.cli.crashBreadcrumbPath
        ?? (parentEnv.ASA_CRASH_BREADCRUMB_PATH?.trim() ? parentEnv.ASA_CRASH_BREADCRUMB_PATH : path.join(opts.outputDir, "crash-breadcrumb.txt")),
      ...(opts.cli.passAllowlist?.trim()
        ? { ASA_REAL_SHADER_PASS_ALLOWLIST: opts.cli.passAllowlist }
        : parentEnv.ASA_REAL_SHADER_PASS_ALLOWLIST?.trim()
          ? { ASA_REAL_SHADER_PASS_ALLOWLIST: parentEnv.ASA_REAL_SHADER_PASS_ALLOWLIST }
          : {}),
      ...(opts.cli.minVramMb !== undefined
        ? { ASA_REAL_SHADER_MIN_VRAM_MB: String(opts.cli.minVramMb) }
        : parentEnv.ASA_REAL_SHADER_MIN_VRAM_MB?.trim()
          ? { ASA_REAL_SHADER_MIN_VRAM_MB: parentEnv.ASA_REAL_SHADER_MIN_VRAM_MB }
          : {}),
    };
  }
  if (opts.cli.captureD3d12) {
    return {
      ASA_RUST_RENDERER: "0", ASA_RUST_RENDERER_CUTOVER: "0", ASA_OPT_OVERRIDE_FILE: opts.sidecarPath,
      ASA_PROF_OUT: opts.telemetryPath, ASA_PROF_RUN: "d3d12_capture",
      ASA_CLIENT_HOOKS: "1", ASA_CLIENT_DLSS: "1", ASA_GPU_PROF: "1", ASA_ALL_OPTS: "1",
      ASA_REAL_SHADER_CUTOVER: "0", ASA_REAL_SHADER_VIS_CULL: "0", ASA_REAL_SHADER_SHADOW_MODE: "0",
      ASA_CAPTURE_D3D12_FRAME: "1", ASA_CAPTURE_D3D12_OUT: path.join(opts.outputDir, "d3d12-capture"),
      ...(opts.cli.passFilter ? { ASA_CAPTURE_PASS_FILTER: opts.cli.passFilter } : {}),
      ...(opts.cli.rtReadback ? { ASA_CAPTURE_RT_READBACK: "1" } : {}),
      ...(opts.cli.captureFrameIndex !== undefined ? { ASA_CAPTURE_D3D12_FRAME_INDEX: String(opts.cli.captureFrameIndex) } : {}),
      ...(parentEnv.ASA_CAPTURE_D3D12_MIN_WORLD_FRAMES ? { ASA_CAPTURE_D3D12_MIN_WORLD_FRAMES: parentEnv.ASA_CAPTURE_D3D12_MIN_WORLD_FRAMES } : {}),
    };
  }
  return {
    ASA_RUST_RENDERER: "1", ASA_REAL_SHADER_CUTOVER: "0", ASA_REAL_SHADER_VIS_CULL: "0",
    ASA_CAPTURE_D3D12_FRAME: "0",
    ASA_RENDERER_HOST_PATH: opts.hostDll, ASA_OPT_OVERRIDE_FILE: opts.sidecarPath,
    ASA_RENDERER_FRAME_DIR: opts.outputDir, ASA_RENDERER_RETAIN_MESH_CPU: "1",
    ARK_PARITY_AUDIT_OUT: opts.parityAuditPath,
    ASA_PROF_OUT: opts.telemetryPath, ASA_PROF_RUN: opts.cli.cutoverMode ? "renderer_phase2e_cutover" : "renderer_phase2",
    ASA_CLIENT_HOOKS: "1", ASA_CLIENT_DLSS: "1", ASA_GPU_PROF: "1", ASA_ALL_OPTS: "1",
    ...(opts.cli.cutoverMode ? { ASA_RUST_RENDERER_CUTOVER: "1" } : {}),
    ...(parentEnv.ASA_SLATE_BLEND_MODE ? { ASA_SLATE_BLEND_MODE: parentEnv.ASA_SLATE_BLEND_MODE } : {}),
    // `--save-snapshot` (explicit opts/cli path wins) is the durable ARKVKSP2
    // dump the offline `render-dev.ts once` loop replays; a bare parent-env
    // dump still passes through for `render-dev.ts live`.
    ...((opts.snapshotPath ?? opts.cli.saveSnapshot)?.trim()
      ? { [SNAPSHOT_DUMP_ENV]: (opts.snapshotPath ?? opts.cli.saveSnapshot)!.trim() }
      : parentEnv[SNAPSHOT_DUMP_ENV]?.trim()
        ? { [SNAPSHOT_DUMP_ENV]: parentEnv[SNAPSHOT_DUMP_ENV] }
        : {}),
  };
}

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

function readLiveCameraPose(pid: number, exeBase: bigint, windowIndex?: number): CameraPose | null {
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

export function resolveDxilVkCommand(repoRoot: string = REPO_ROOT): string[] {
  for (const rel of [
    ["crates", "ark-dxil-vk", "target", "release", "ark-dxil-vk.exe"],
    ["crates", "ark-dxil-vk", "target", "debug", "ark-dxil-vk.exe"],
    ["target", "release", "ark-dxil-vk.exe"],
    ["target", "debug", "ark-dxil-vk.exe"],
    ["crates", "ark-dxil-vk", "target", "release", "ark-dxil-vk"],
    ["crates", "ark-dxil-vk", "target", "debug", "ark-dxil-vk"],
    ["target", "release", "ark-dxil-vk"],
    ["target", "debug", "ark-dxil-vk"],
  ]) {
    const bin = path.join(repoRoot, ...rel);
    if (existsSync(bin)) return [bin];
  }
  return ["cargo", "run", "--quiet", "--manifest-path", path.join(repoRoot, "crates", "ark-dxil-vk", "Cargo.toml"), "--"];
}

/** `ark-dxil-vk translate` always emits JSON on stdout + `--summary-out` (never accepts `--json`). */
export function buildDxilVkTranslateArgs(shadersDir: string, spirvOutDir: string, summaryPath?: string): string[] {
  const args = ["translate", shadersDir, "--out", spirvOutDir, "--validate"];
  if (summaryPath) args.push("--summary-out", summaryPath);
  return args;
}

export function filterManifestPasses(manifest: D3d12CaptureManifest, passFilter?: string) {
  const allPasses = manifest.passes ?? [];
  const totalRdgPasses = manifest.summary?.total_passes ?? allPasses.length;
  const needle = passFilter?.trim().toLowerCase();
  const matchedPasses = needle
    ? allPasses.filter((p) => p.path.toLowerCase().includes(needle) || p.name.toLowerCase().includes(needle))
    : allPasses;
  const psoByHash = new Map((manifest.psos ?? []).map((p) => [p.pso_hash, p]));
  const shaderHashes = new Set<string>();
  for (const pass of matchedPasses) {
    for (const psoHash of pass.pso_hashes ?? []) {
      const pso = psoByHash.get(psoHash);
      if (pso?.shaders) for (const sh of Object.values(pso.shaders)) if (sh) shaderHashes.add(sh);
    }
  }
  return { totalRdgPasses, matchedPasses, matchedShaderHashes: [...shaderHashes].sort() };
}

export function parseDxilVkBatchSummary(rawJson: string): DxilVkBatchSummary {
  const trimmed = rawJson.trim();
  const start = trimmed.indexOf("{");
  if (start < 0) throw new Failure("ark-dxil-vk produced no JSON summary payload");
  const parsed = JSON.parse(trimmed.slice(start)) as Partial<DxilVkBatchSummary>;
  if (
    typeof parsed.total !== "number" || typeof parsed.translated !== "number"
    || typeof parsed.failed !== "number" || typeof parsed.validated !== "number"
  ) {
    throw new Failure("ark-dxil-vk summary JSON is missing required numeric counters");
  }
  return {
    backend: parsed.backend ?? "vkd3d-proton/dxil-spirv-c",
    dxil_spirv_version: parsed.dxil_spirv_version ?? "unknown",
    binding_model: parsed.binding_model,
    validate_requested: Boolean(parsed.validate_requested),
    total: parsed.total, translated: parsed.translated, failed: parsed.failed,
    validated: parsed.validated, validation_failed: parsed.validation_failed ?? 0,
    cache_hits: parsed.cache_hits, cache_misses: parsed.cache_misses,
    by_stage: parsed.by_stage ?? {}, by_shader_model: parsed.by_shader_model ?? {},
    shaders: parsed.shaders,
  };
}

export function buildD3d12CaptureSummary(opts: {
  captureDir: string; manifestPath: string; shadersDir: string; spirvOutDir: string;
  summaryPath?: string; passFilter?: string; rtReadback: boolean;
  manifest: D3d12CaptureManifest; command: string[]; exitCode: number;
  dxilVkSummary?: DxilVkBatchSummary; translationError?: string; rtReadbackFiles?: string[];
}): D3d12CaptureSummary {
  const filtered = filterManifestPasses(opts.manifest, opts.passFilter);
  const sum = opts.manifest.summary;
  return {
    captureDir: opts.captureDir, manifestPath: opts.manifestPath,
    shadersDir: opts.shadersDir, spirvOutDir: opts.spirvOutDir,
    summaryPath: opts.summaryPath, passFilter: opts.passFilter, rtReadback: opts.rtReadback,
    frameIndex: opts.manifest.frame_index, worldActive: opts.manifest.world_active,
    rdgPassCount: filtered.totalRdgPasses, matchedRdgPassCount: filtered.matchedPasses.length,
    matchedPassNames: opts.passFilter ? filtered.matchedPasses.map((p) => p.path) : undefined,
    matchedShaderCount: opts.passFilter ? filtered.matchedShaderHashes.length : undefined,
    uniqueShaders: sum?.unique_shaders ?? opts.manifest.shaders?.length ?? 0,
    uniqueRootSignatures: sum?.unique_root_signatures ?? opts.manifest.root_signatures?.length ?? 0,
    uniquePsos: sum?.unique_psos ?? opts.manifest.psos?.length ?? 0,
    totalDraws: sum?.total_draws ?? 0, totalDispatches: sum?.total_dispatches ?? 0,
    totalDispatchMesh: sum?.total_dispatch_mesh ?? 0, totalExecuteIndirect: sum?.total_execute_indirect ?? 0,
    rtReadbackFiles: opts.rtReadbackFiles,
    translation: {
      command: opts.command, exitCode: opts.exitCode,
      backend: opts.dxilVkSummary?.backend, dxilSpirvVersion: opts.dxilVkSummary?.dxil_spirv_version,
      validateRequested: opts.dxilVkSummary?.validate_requested ?? true,
      total: opts.dxilVkSummary?.total ?? 0, translated: opts.dxilVkSummary?.translated ?? 0,
      failed: opts.dxilVkSummary?.failed ?? 0, validated: opts.dxilVkSummary?.validated ?? 0,
      validationFailed: opts.dxilVkSummary?.validation_failed ?? 0,
      byStage: opts.dxilVkSummary?.by_stage ?? {}, byShaderModel: opts.dxilVkSummary?.by_shader_model ?? {},
      error: opts.translationError,
    },
  };
}

export function assertD3d12CapturePassed(summary: D3d12CaptureSummary, allowLintFail: boolean): void {
  const t = summary.translation;
  const reasons: string[] = [];
  if (t.error) reasons.push(t.error);
  if (t.total === 0) reasons.push(`0 captured .dxil shaders translated from ${summary.shadersDir}`);
  if (t.failed > 0) reasons.push(`${t.failed}/${t.total} shaders failed DXIL->SPIR-V translation`);
  if (t.validationFailed > 0) reasons.push(`${t.validationFailed}/${t.total} SPIR-V modules failed validation`);
  if (t.exitCode !== 0 && reasons.length === 0) reasons.push(`ark-dxil-vk exited with code ${t.exitCode}`);
  if (reasons.length === 0) return;
  const message = `D3D12 shader capture/translation failed: ${reasons.join("; ")}`;
  if (allowLintFail) { console.warn(`WARNING (--allow-lint-fail diagnostic override): ${message}`); return; }
  throw new Failure(message);
}

export function runDxilVkBatchTranslate(opts: {
  captureDir: string; spirvOutDir: string; passFilter?: string; rtReadback: boolean; command?: string[];
}): D3d12CaptureSummary {
  const manifestPath = path.join(opts.captureDir, "manifest.json");
  const shadersDir = path.join(opts.captureDir, "shaders");
  const summaryPath = path.join(opts.spirvOutDir, "summary.json");
  if (!existsSync(manifestPath)) throw new Failure(`D3D12 capture manifest missing at ${manifestPath}`);
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8")) as D3d12CaptureManifest;
  mkdirSync(opts.spirvOutDir, { recursive: true });
  const rtReadbackFiles = opts.rtReadback
    ? [
        ...readdirSync(opts.captureDir)
          .filter((f) => /\.(png|bin|raw|dds)$/i.test(f))
          .map((f) => path.join(opts.captureDir, f)),
        ...(existsSync(path.join(opts.captureDir, "passes"))
          ? readdirSync(path.join(opts.captureDir, "passes"))
              .filter((f) => /\.(png|bin|raw|dds)$/i.test(f))
              .map((f) => path.join(opts.captureDir, "passes", f))
          : []),
      ]
    : undefined;
  const fullCommand = [...(opts.command ?? resolveDxilVkCommand()), ...buildDxilVkTranslateArgs(shadersDir, opts.spirvOutDir, summaryPath)];
  const res = Bun.spawnSync(fullCommand, { cwd: REPO_ROOT, stdout: "pipe", stderr: "pipe" });
  let dxilVkSummary: DxilVkBatchSummary | undefined;
  let translationError: string | undefined;
  if (res.exitCode !== 0 && res.exitCode !== 1) {
    translationError = res.stderr.toString().trim() || `ark-dxil-vk exited with code ${res.exitCode}`;
  } else {
    try {
      const rawJson = existsSync(summaryPath) ? readFileSync(summaryPath, "utf8") : res.stdout.toString();
      dxilVkSummary = parseDxilVkBatchSummary(rawJson);
    } catch (err) {
      translationError = `failed to parse ark-dxil-vk summary: ${String(err)}`;
    }
  }
  return buildD3d12CaptureSummary({
    captureDir: opts.captureDir, manifestPath, shadersDir, spirvOutDir: opts.spirvOutDir,
    summaryPath: existsSync(summaryPath) ? summaryPath : undefined,
    passFilter: opts.passFilter, rtReadback: opts.rtReadback, manifest,
    command: fullCommand, exitCode: res.exitCode, dxilVkSummary, translationError, rtReadbackFiles,
  });
}

/** Parses `crash-breadcrumb.txt` (`key=value` lines written by the Rust flight recorder). */
export function parseCrashBreadcrumb(raw: string): CrashBreadcrumb {
  const values: Record<string, string> = {};
  for (const line of raw.split(/\r?\n/)) {
    const eq = line.indexOf("=");
    if (eq <= 0) continue;
    values[line.slice(0, eq).trim()] = line.slice(eq + 1).trim();
  }
  const num = (key: string): number | undefined => {
    const v = values[key];
    if (v === undefined || v === "") return undefined;
    const n = Number(v.startsWith("0x") || v.startsWith("0X") ? Number.parseInt(v, 16) : v);
    return Number.isFinite(n) ? n : undefined;
  };
  return {
    phase: values.phase,
    phase_id: num("phase_id"),
    pass_seq: num("pass_seq"),
    pso_hash_prefix: values.pso_hash_prefix,
    binding_count: num("binding_count"),
    resource_ptr: values.resource_ptr,
    free_vram_mb: num("free_vram_mb"),
    submits_so_far: num("submits_so_far"),
    exception_code: values.exception_code,
    exception_rip: values.exception_rip,
    raw,
    values,
  };
}

/** Reads and parses a breadcrumb file; `null` when missing/unreadable. */
export function readCrashBreadcrumb(breadcrumbPath: string): CrashBreadcrumb | null {
  try {
    if (!existsSync(breadcrumbPath)) return null;
    return parseCrashBreadcrumb(readFileSync(breadcrumbPath, "utf8"));
  } catch {
    return null;
  }
}

/** One-line crash diagnosis from a parsed breadcrumb (or its absence). */
export function formatCrashBreadcrumbDiagnosis(
  breadcrumb: CrashBreadcrumb | null | undefined,
  exitCode?: number | null,
): string {
  if (!breadcrumb || !breadcrumb.raw.trim()) {
    return `crash breadcrumb: missing (exit=${exitCode ?? "unknown"})`;
  }
  return [
    "crash breadcrumb:",
    `phase=${breadcrumb.phase ?? "?"}`,
    `pass_seq=${breadcrumb.pass_seq ?? "?"}`,
    `pso_hash=${breadcrumb.pso_hash_prefix ?? "?"}`,
    `binding_count=${breadcrumb.binding_count ?? "?"}`,
    `free_vram_mb=${breadcrumb.free_vram_mb ?? "?"}`,
    `submits_so_far=${breadcrumb.submits_so_far ?? "?"}`,
    `exception_code=${breadcrumb.exception_code ?? "none"}`,
    `exception_rip=${breadcrumb.exception_rip ?? "none"}`,
    `exit=${exitCode ?? "unknown"}`,
  ].join(" ");
}

/** Alias for `formatCrashBreadcrumbDiagnosis`. */
export function buildCrashBreadcrumbDiagnosis(
  breadcrumb: CrashBreadcrumb | null | undefined,
  exitCode?: number | null,
): string {
  return formatCrashBreadcrumbDiagnosis(breadcrumb, exitCode);
}

/**
 * Parses a `--pass-ladder` spec (`1,5,20,all`) into progressive ShadowVerify rungs.
 * A numeric rung `N` allows pass seqs `0..N` inclusive (`ASA_REAL_SHADER_PASS_ALLOWLIST=seq=0..N`);
 * `all` is the unbounded final rung. Bare/empty spec = `DEFAULT_PASS_LADDER_SPEC`.
 * Numeric rungs must be strictly increasing; `all` may only appear last.
 */
export function parsePassLadderSpec(spec?: string | null): PassLadderRung[] {
  if (spec != null && typeof spec !== "string") {
    throw new Failure(`invalid --pass-ladder: ${String(spec)}`);
  }
  const raw = (spec ?? "").trim() || DEFAULT_PASS_LADDER_SPEC;
  const tokens = raw.split(",").map((t) => t.trim()).filter((t) => t.length > 0);
  if (tokens.length === 0 || tokens.some((t) => t !== t.trim()) || raw.split(",").some((t) => !t.trim())) {
    throw new Failure(`invalid --pass-ladder: ${spec ?? ""}`);
  }
  if (tokens.length > MAX_PASS_LADDER_RUNGS) {
    throw new Failure(`invalid --pass-ladder: ${raw} (at most ${MAX_PASS_LADDER_RUNGS} rungs)`);
  }
  const rungs: PassLadderRung[] = [];
  let prevMaxSeq = -1;
  for (let idx = 0; idx < tokens.length; idx++) {
    const tok = tokens[idx]!;
    if (tok.toLowerCase() === "all") {
      if (idx !== tokens.length - 1) throw new Failure(`invalid --pass-ladder: ${raw} (all must be the final rung)`);
      rungs.push({ label: "all", maxSeq: null, allowlist: undefined, fps: 60 });
      continue;
    }
    if (!/^\d+$/.test(tok)) throw new Failure(`invalid --pass-ladder: ${raw}`);
    const maxSeq = Number.parseInt(tok, 10);
    if (!Number.isSafeInteger(maxSeq) || maxSeq > MAX_PASS_LADDER_SEQ) {
      throw new Failure(`invalid --pass-ladder: ${raw} (seq exceeds maximum ${MAX_PASS_LADDER_SEQ})`);
    }
    if (maxSeq <= prevMaxSeq) {
      throw new Failure(`invalid --pass-ladder: ${raw} (rungs must strictly increase)`);
    }
    prevMaxSeq = maxSeq;
    rungs.push({ label: `seq=0..${maxSeq}`, maxSeq, allowlist: `seq=0..${maxSeq}`, fps: 60 });
  }
  return rungs;
}

function oneLine(text: string): string {
  return text.replace(/\r?\n/g, " ").replace(/\s+/g, " ").trim();
}

/**
 * Runs pass-ladder rungs in order via the injected executor, stopping immediately
 * on the first failing rung (executor throw counts as failure). Always writes the
 * single structured receipt to `outPath` when given; never throws for a rung failure.
 */
export function runPassLadder(opts: {
  rungs: PassLadderRung[];
  runRung: (rung: PassLadderRung) => PassLadderRungExecutorResult;
  outPath?: string;
}): PassLadderReceipt {
  const results: PassLadderRungResult[] = [];
  let failedRung: string | null = null;
  for (const rung of opts.rungs) {
    let outcome: PassLadderRungExecutorResult;
    try {
      outcome = opts.runRung(rung);
    } catch (err) {
      outcome = { passed: false, diagnosis: oneLine(err instanceof Error ? err.message : String(err)) };
    }
    const crashBreadcrumb = typeof outcome.crashBreadcrumb === "string"
      ? (outcome.crashBreadcrumb.trim() ? parseCrashBreadcrumb(outcome.crashBreadcrumb) : null)
      : (outcome.crashBreadcrumb ?? null);
    const exitCode = outcome.exitCode ?? null;
    let diagnosis = oneLine(outcome.diagnosis ?? "");
    if (!diagnosis) {
      diagnosis = outcome.passed
        ? `${rung.label}: passed`
        : formatCrashBreadcrumbDiagnosis(crashBreadcrumb, exitCode);
    }
    // Pre-launch failure (non-zero exit, no breadcrumb): surface the child's
    // FAIL/Error/missing/Win32 log tail directly instead of a bare
    // "crash breadcrumb: missing" line agents must chase through .runs/.
    if (!outcome.passed && !crashBreadcrumb) {
      let childLogText = outcome.childLog;
      if (!childLogText && outcome.childLogPath) {
        try { childLogText = readFileSync(outcome.childLogPath, "utf8"); } catch { childLogText = undefined; }
      }
      if (childLogText) {
        const tail = summarizeChildLogForDiagnosis(childLogText);
        if (tail && !diagnosis.includes(tail)) diagnosis = `${diagnosis} | child.log: ${tail}`;
      }
    }
    diagnosis = oneLine(diagnosis);
    results.push({
      ...rung,
      passed: outcome.passed,
      exitCode,
      diagnosis,
      crashBreadcrumb,
      ...(outcome.summary ? { summary: outcome.summary } : {}),
    });
    if (!outcome.passed) {
      failedRung = rung.label;
      break;
    }
  }
  const receipt: PassLadderReceipt = {
    schema_version: 1,
    mode: "pass-ladder",
    fps: 60,
    passed: failedRung === null && results.length === opts.rungs.length,
    failedRung,
    totalRungs: opts.rungs.length,
    completedRungs: results.length,
    rungs: results,
  };
  if (opts.outPath) {
    mkdirSync(path.dirname(path.resolve(opts.outPath)), { recursive: true });
    writeFileSync(opts.outPath, `${JSON.stringify(receipt, null, 2)}\n`);
  }
  return receipt;
}

/** Throws (unless `allowLintFail`) with the 1-line breadcrumb diagnosis on ladder failure. */
export function assertPassLadderPassed(receipt: PassLadderReceipt, allowLintFail = false): void {
  if (receipt.passed) return;
  const failed = receipt.rungs.find((r) => !r.passed);
  const message = `pass-ladder failed at rung ${receipt.failedRung ?? "?"}: ${failed?.diagnosis ?? "no diagnosis"}`;
  if (allowLintFail) {
    console.warn(`WARNING (--allow-lint-fail diagnostic override): ${message}`);
    return;
  }
  throw new Failure(message);
}

/**
 * `-FPS` game-arg cap for a live run. Visual-clarity proofs (legacy
 * `--cutover`, real-shader cutover and native baseline) default to
 * `-FPS=60` so they never monopolize the GPU (Jon's RTX 3070 stays quiet
 * while per-pass `gpu_ms` timestamps are still measured); `--uncapped`
 * (Phase 3 · Track 4 speed benchmarks) omits the cap entirely. D3D12
 * capture runs were never capped.
 */
export function resolveFpsCapArgs(
  cli: Pick<ProveRendererCliOptions, "captureD3d12" | "realShaderCutover" | "nativeBaseline" | "uncapped">
    & Partial<Pick<ProveRendererCliOptions, "cutoverMode">>,
): string[] {
  if (cli.uncapped) return [];
  // Clarity modes win over capture: a combo naming a clarity mode is capped
  // even if captureD3d12 is also set (parseCliArgs forbids most combos, but
  // this pure resolver must never silently drop the cap).
  return cli.realShaderCutover || cli.nativeBaseline || cli.cutoverMode ? ["-FPS=60"] : [];
}

/**
 * Last non-empty `child.log` lines for a pre-launch ladder failure (no crash
 * breadcrumb). Lines containing FAIL/Error/missing/Win32 are preferred when
 * present; otherwise the final non-empty lines are used. Joined on one line.
 */
export function summarizeChildLogForDiagnosis(logText: string, maxLines = 8): string {
  const lines = logText.split(/\r?\n/).map((l) => l.trim()).filter((l) => l.length > 0);
  if (lines.length === 0) return "";
  const interesting = lines.filter((l) => /FAIL|Error|missing|Win32/.test(l));
  const picked = (interesting.length > 0 ? interesting : lines).slice(-Math.max(1, maxLines));
  return picked.join(" | ");
}

/** Resolved launch plan printed by `--dry-run`/`--plan` before any artifact pre-check. */
export function buildLaunchPlan(
  cli: ProveRendererCliOptions,
  opts: { vkPipelineDll?: string } = {},
): Record<string, unknown> {
  const mode = cli.passLadder ? "pass-ladder"
    : cli.nativeBaseline ? "native-baseline"
    : cli.captureD3d12 ? "capture-d3d12"
    : cli.realShaderCutover ? "real-shader-cutover"
    : cli.cutoverMode ? "cutover" : "none";
  return {
    dryRun: true,
    mode,
    realShaderCutover: cli.realShaderCutover,
    shadowVerify: cli.shadowVerify,
    nativeBaseline: cli.nativeBaseline,
    captureD3d12: cli.captureD3d12,
    uncapped: cli.uncapped,
    fpsCapArgs: resolveFpsCapArgs(cli),
    passLadder: cli.passLadder?.map((r) => r.label) ?? null,
    passAllowlist: cli.passAllowlist ?? null,
    passFilter: cli.passFilter ?? null,
    minVramMb: cli.minVramMb ?? null,
    outPath: cli.outPath ?? null,
    saveSnapshotPath: cli.saveSnapshot ?? null,
    snapshotRefPngPath: cli.saveSnapshot ? snapshotRefPngPath(cli.saveSnapshot) : null,
    cutoverMode: cli.cutoverMode,
    requiredArtifacts: resolveRequiredArtifacts({
      realShaderCutover: cli.realShaderCutover,
      cutoverMode: cli.cutoverMode,
      vkPipelineDll: opts.vkPipelineDll,
    }),
  };
}

// ---------------------------------------------------------------------------
// Canonical bench receipt (`--out`) for `bench-real-shader.ts`
// (Phase 3 · Track 4 paired Native-vs-OpenARK benchmarks). Field names match
// `parseProveRendererReceipt` in `asa-render/tools/bench-real-shader.ts`
// exactly: every metric is a finite number under `metrics`, plus an `e010`
// verdict block. Metrics are aggregated from real telemetry windows only —
// a field no window reported fails closed instead of being invented.
// ---------------------------------------------------------------------------

export type BenchReceiptMetrics = {
  fps_avg: number;
  fps_1pct_low: number;
  frame_ms_p50: number;
  frame_ms_p95: number;
  frame_ms_p99: number;
  hitch_count_gt25ms: number;
  peak_vram_mb: number;
  peak_ram_mb: number;
  vk_pipeline_cache_hit_pct: number;
  vis_culled_passes: number;
  vis_culled_draws: number;
};

export type BenchReceiptE010 = {
  passed: boolean;
  delta_e_mean: number;
  ssim: number;
  failed_tiles: number;
};

export type BenchReceipt = {
  schema_version: 1;
  mode: "native-baseline" | "real-shader-cutover";
  fps_capped: boolean;
  metrics: BenchReceiptMetrics;
  e010: BenchReceiptE010;
  crashed: false;
  tdr: false;
};

/** Structural view of one telemetry `window` record (fields the bench receipt aggregates). */
export type BenchTelemetryWindow = {
  frames?: number;
  mean_fps?: number;
  low_1pct_fps?: number;
  p50_ms?: number;
  p95_ms?: number;
  p99_ms?: number;
  hitches_25ms?: number;
  vram_local_mb?: number;
  peak_ws_mb?: number;
  real_shader_cutover?: {
    vis_culled_passes?: number;
    vis_culled_draws?: number;
  };
};

function benchRound4(v: number): number {
  const scaled = v * 10000;
  // Huge finite magnitudes would overflow the scale-up; rounding to 4dp is
  // meaningless there, so pass them through (callers reject non-finite means).
  return Number.isFinite(scaled) ? Math.round(scaled) / 10000 : v;
}

/**
 * Builds the canonical `--out` bench receipt from telemetry windows.
 * Aggregation: FPS/frametime percentiles are frames-weighted means across
 * windows; hitches sum; VRAM/RAM take the peak; vis-cull counters come from
 * the latest window carrying real-shader telemetry (0 when cutover/vis-cull
 * never armed, e.g. the native baseline). `vk_pipeline_cache_hit_pct` has no
 * client telemetry source yet, so it defaults to 0 (stock native legitimately
 * reports 0: no Vulkan pipeline cache exists on that path) unless the caller
 * supplies a measured value. E010 comes from the parity lint; in native
 * baseline mode there is no Vulkan output to diff, so the verdict is the
 * identity self-comparison (native defines truth). Cutover without a lint
 * fails closed — speed is never reported without a parity verdict.
 */
export function buildBenchReceipt(opts: {
  mode: BenchReceipt["mode"];
  uncapped?: boolean;
  windows: BenchTelemetryWindow[];
  parityLint?: ParityLintSummary;
  vkPipelineCacheHitPct?: number;
}): BenchReceipt {
  if (opts.mode !== "native-baseline" && opts.mode !== "real-shader-cutover") {
    throw new Failure(`bench receipt: unknown mode ${JSON.stringify(opts.mode)} (cannot fabricate benchmark metrics)`);
  }
  const windows = opts.windows ?? [];
  // Fail closed on any present-but-invalid telemetry: absent fields stay
  // skippable (partial windows are legitimate), but NaN/±Inf/zero/negative
  // readings, fractional counts, and non-object windows poison the receipt
  // instead of being silently dropped or averaged into a fake pass.
  const positiveFields = ["frames", "mean_fps", "low_1pct_fps", "p50_ms", "p95_ms", "p99_ms", "vram_local_mb", "peak_ws_mb"] as const;
  const countFields = ["hitches_25ms"] as const;
  for (let i = 0; i < windows.length; i++) {
    const w = windows[i];
    if (!w || typeof w !== "object") {
      throw new Failure(`bench receipt: telemetry window ${i} is not an object`);
    }
    for (const label of positiveFields) {
      const v = w[label];
      if (v !== undefined && (typeof v !== "number" || !Number.isFinite(v) || v <= 0)) {
        throw new Failure(`bench receipt: telemetry ${label} must be a finite positive number (got ${JSON.stringify(v)})`);
      }
    }
    for (const label of countFields) {
      const v = w[label];
      if (v !== undefined && (typeof v !== "number" || !Number.isSafeInteger(v) || v < 0)) {
        throw new Failure(`bench receipt: telemetry ${label} must be a non-negative integer count (got ${JSON.stringify(v)})`);
      }
    }
    const tel = w.real_shader_cutover;
    if (tel !== undefined) {
      if (!tel || typeof tel !== "object") {
        throw new Failure(`bench receipt: telemetry window ${i} real_shader_cutover is not an object`);
      }
      for (const label of ["vis_culled_passes", "vis_culled_draws"] as const) {
        const v = tel[label];
        if (v !== undefined && (typeof v !== "number" || !Number.isSafeInteger(v) || v < 0)) {
          throw new Failure(`bench receipt: telemetry ${label} must be a non-negative integer count (got ${JSON.stringify(v)})`);
        }
      }
    }
  }
  const finiteValues = (pick: (w: BenchTelemetryWindow) => number | undefined): number[] =>
    windows.map(pick).filter((v): v is number => typeof v === "number" && Number.isFinite(v));
  const weightedMean = (label: string, pick: (w: BenchTelemetryWindow) => number | undefined): number => {
    let weightedSum = 0;
    let weightTotal = 0;
    for (const w of windows) {
      const v = pick(w);
      if (typeof v !== "number" || !Number.isFinite(v)) continue;
      const weight = typeof w.frames === "number" && Number.isFinite(w.frames) && w.frames > 0 ? w.frames : 1;
      weightedSum += v * weight;
      weightTotal += weight;
    }
    if (weightTotal === 0) {
      throw new Failure(`bench receipt: no telemetry window reported ${label} (cannot fabricate benchmark metrics)`);
    }
    const mean = weightedSum / weightTotal;
    if (!Number.isFinite(mean)) {
      throw new Failure(`bench receipt: aggregated ${label} is not finite (cannot fabricate benchmark metrics)`);
    }
    return benchRound4(mean);
  };
  const peak = (label: string, pick: (w: BenchTelemetryWindow) => number | undefined): number => {
    const values = finiteValues(pick);
    if (values.length === 0) {
      throw new Failure(`bench receipt: no telemetry window reported ${label} (cannot fabricate benchmark metrics)`);
    }
    return Math.max(...values);
  };

  if (opts.vkPipelineCacheHitPct !== undefined
    && (typeof opts.vkPipelineCacheHitPct !== "number" || !Number.isFinite(opts.vkPipelineCacheHitPct)
      || opts.vkPipelineCacheHitPct < 0 || opts.vkPipelineCacheHitPct > 100)) {
    throw new Failure(`bench receipt: vkPipelineCacheHitPct must be a finite percentage in [0, 100] (got ${JSON.stringify(opts.vkPipelineCacheHitPct)})`);
  }

  let visCulledPasses = 0;
  let visCulledDraws = 0;
  for (let i = windows.length - 1; i >= 0; i--) {
    const tel = windows[i]?.real_shader_cutover;
    if (!tel) continue;
    for (const [label, value] of [["vis_culled_passes", tel.vis_culled_passes], ["vis_culled_draws", tel.vis_culled_draws]] as const) {
      if (value !== undefined && (typeof value !== "number" || !Number.isFinite(value))) {
        throw new Failure(`bench receipt: telemetry ${label} is not a finite number (got ${JSON.stringify(value)})`);
      }
    }
    visCulledPasses = tel.vis_culled_passes ?? 0;
    visCulledDraws = tel.vis_culled_draws ?? 0;
    break;
  }

  let e010: BenchReceiptE010;
  if (opts.parityLint) {
    const lint = opts.parityLint;
    const failedTiles = lint.pixelDiff?.failing_tile_count;
    const whole = lint.pixelDiff?.whole_frame;
    if (failedTiles === undefined || !whole
      || !Number.isSafeInteger(failedTiles) || failedTiles < 0
      || !Number.isFinite(whole.delta_e_mean) || whole.delta_e_mean < 0
      || !Number.isFinite(whole.ssim) || whole.ssim < 0 || whole.ssim > 1
      || (lint.errorCount !== undefined && (!Number.isFinite(lint.errorCount) || lint.errorCount < 0))
      || (lint.warningCount !== undefined && (!Number.isFinite(lint.warningCount) || lint.warningCount < 0))) {
      throw new Failure("bench receipt: parity lint carries no valid pixel-diff E010 verdict (refusing to report speed without parity)");
    }
    const strictFailed = lint.strictFailed || lint.missing === true || lint.error !== undefined || (lint.errorCount ?? 0) > 0;
    e010 = {
      passed: !strictFailed && failedTiles === 0 && !(lint.errorCodes ?? []).includes("E010"),
      delta_e_mean: whole.delta_e_mean,
      ssim: whole.ssim,
      failed_tiles: failedTiles,
    };
  } else if (opts.mode === "native-baseline") {
    // Native baseline is the reference itself: comparing it against itself is
    // the identity diff (0 ΔE, SSIM 1, no failing tiles) by construction.
    e010 = { passed: true, delta_e_mean: 0, ssim: 1, failed_tiles: 0 };
  } else {
    throw new Failure("bench receipt: real-shader-cutover mode requires a parityLint E010 verdict (refusing to report speed without parity)");
  }

  const hitchTotal = finiteValues((w) => w.hitches_25ms).reduce((s, v) => s + v, 0);
  if (!Number.isFinite(hitchTotal)) {
    throw new Failure("bench receipt: aggregated hitches_25ms is not finite (cannot fabricate benchmark metrics)");
  }

  return {
    schema_version: 1,
    mode: opts.mode,
    fps_capped: !opts.uncapped,
    metrics: {
      fps_avg: weightedMean("mean_fps", (w) => w.mean_fps),
      fps_1pct_low: weightedMean("low_1pct_fps", (w) => w.low_1pct_fps),
      frame_ms_p50: weightedMean("p50_ms", (w) => w.p50_ms),
      frame_ms_p95: weightedMean("p95_ms", (w) => w.p95_ms),
      frame_ms_p99: weightedMean("p99_ms", (w) => w.p99_ms),
      hitch_count_gt25ms: hitchTotal,
      peak_vram_mb: peak("vram_local_mb", (w) => w.vram_local_mb),
      peak_ram_mb: peak("peak_ws_mb", (w) => w.peak_ws_mb),
      vk_pipeline_cache_hit_pct: opts.vkPipelineCacheHitPct ?? 0,
      vis_culled_passes: visCulledPasses,
      vis_culled_draws: visCulledDraws,
    },
    e010,
    crashed: false,
    tdr: false,
  };
}

/** Atomic JSON write: temp file in the same directory, then rename over the target. */
export function writeBenchReceiptAtomic(outPath: string, receipt: BenchReceipt): void {
  const resolved = path.resolve(outPath);
  const dir = path.dirname(resolved);
  mkdirSync(dir, { recursive: true });
  const tmpPath = path.join(dir, `.${path.basename(resolved)}.tmp-${process.pid}-${Date.now()}`);
  try {
    writeFileSync(tmpPath, `${JSON.stringify(receipt, null, 2)}\n`, "utf8");
    renameSync(tmpPath, resolved);
  } catch (err) {
    try { rmSync(tmpPath, { force: true }); } catch { /* best effort */ }
    throw err;
  }
}

export function parseRealShaderReceiptsFile(rawJson: string): RealShaderPassReceiptsFile {
  const trimmed = rawJson.trim();
  if (!trimmed.startsWith("{")) throw new Failure("pass_receipts.json contains no JSON object");
  const parsed = JSON.parse(trimmed) as Partial<RealShaderPassReceiptsFile>;
  if (typeof parsed.schema_version !== "number" || !parsed.telemetry || !Array.isArray(parsed.receipts)) {
    throw new Failure("pass_receipts.json is missing required schema_version, telemetry, or receipts fields");
  }
  const t = parsed.telemetry;
  if (
    typeof t.active !== "boolean"
    || typeof t.registered_psos !== "number"
    || typeof t.cutover_passes !== "number"
    || typeof t.shadow_passes !== "number"
    || typeof t.native_fallback_passes !== "number"
    || typeof t.total_vulkan_gpu_ms !== "number"
  ) {
    throw new Failure("pass_receipts.json telemetry is missing required numeric/boolean counters");
  }
  return {
    schema_version: parsed.schema_version,
    telemetry: {
      active: t.active,
      registered_psos: t.registered_psos,
      skipped_mesh_psos: typeof t.skipped_mesh_psos === "number" ? t.skipped_mesh_psos : 0,
      cutover_passes: t.cutover_passes,
      shadow_passes: t.shadow_passes,
      native_fallback_passes: t.native_fallback_passes,
      total_vulkan_gpu_ms: t.total_vulkan_gpu_ms,
      last_error: t.last_error ?? null,
      vram_guard_skips: typeof t.vram_guard_skips === "number" ? t.vram_guard_skips : 0,
      pass_allowlist_filtered: typeof t.pass_allowlist_filtered === "number" ? t.pass_allowlist_filtered : 0,
    },
    imported_resources_active: typeof parsed.imported_resources_active === "number" ? parsed.imported_resources_active : 0,
    timeline_fence: typeof parsed.timeline_fence === "number" ? parsed.timeline_fence : 0,
    receipts: parsed.receipts,
  };
}

export function extractLatestRealShaderTelemetry(windows: Window[]): RealShaderCutoverTelemetry | null {
  for (let i = windows.length - 1; i >= 0; i--) {
    const tel = windows[i]?.real_shader_cutover;
    if (tel) return tel;
  }
  return null;
}

export function buildRealShaderCutoverSummary(opts: {
  receiptsPath: string;
  pipelineDllPath: string;
  passFilter?: string;
  passAllowlist?: string;
  minVramMb?: number;
  crashBreadcrumb?: CrashBreadcrumb | string | null;
  receiptsFile: RealShaderPassReceiptsFile;
  telemetryWindows?: Window[];
}): RealShaderCutoverSummary {
  const crashBreadcrumb = typeof opts.crashBreadcrumb === "string"
    ? (opts.crashBreadcrumb.trim() ? parseCrashBreadcrumb(opts.crashBreadcrumb) : null)
    : (opts.crashBreadcrumb ?? null);
  const { receiptsFile } = opts;
  const latestWinTel = extractLatestRealShaderTelemetry(opts.telemetryWindows ?? []);
  const tel = receiptsFile.telemetry;
  const needles = (opts.passFilter ?? "")
    .split(",")
    .map((s) => s.trim().toLowerCase())
    .filter(Boolean);
  const matchesFilter = (r: RealShaderPassReceipt): boolean =>
    needles.length === 0
    || needles.some((n) => r.pass_name.toLowerCase().includes(n) || r.pass_signature.toLowerCase().includes(n));

  const fallbackReasons: Record<string, number> = {};
  const uniquePasses = new Set<string>();
  let matchedReceipts = 0;
  let vulkanExecutedReceipts = 0;
  let replacedNativeReceipts = 0;
  for (const r of receiptsFile.receipts) {
    if (matchesFilter(r)) matchedReceipts++;
    if (r.executed_on_vulkan) vulkanExecutedReceipts++;
    if (r.replaced_native) replacedNativeReceipts++;
    if (r.pass_name) uniquePasses.add(r.pass_name);
    if (r.fallback_reason && r.fallback_reason !== "none") {
      fallbackReasons[r.fallback_reason] = (fallbackReasons[r.fallback_reason] ?? 0) + 1;
    }
  }
  return {
    receiptsPath: opts.receiptsPath,
    pipelineDllPath: opts.pipelineDllPath,
    passFilter: opts.passFilter,
    schemaVersion: receiptsFile.schema_version,
    active: tel.active || Boolean(latestWinTel?.active),
    registeredPsos: Math.max(tel.registered_psos, latestWinTel?.registered_psos ?? 0),
    skippedMeshPsos: Math.max(tel.skipped_mesh_psos ?? 0, latestWinTel?.skipped_mesh_psos ?? 0),
    cutoverPasses: Math.max(tel.cutover_passes, latestWinTel?.cutover_passes ?? 0),
    shadowPasses: Math.max(tel.shadow_passes, latestWinTel?.shadow_passes ?? 0),
    nativeFallbackPasses: Math.max(tel.native_fallback_passes, latestWinTel?.native_fallback_passes ?? 0),
    totalVulkanGpuMs: Math.max(tel.total_vulkan_gpu_ms, latestWinTel?.total_vulkan_gpu_ms ?? 0),
    importedResourcesActive: receiptsFile.imported_resources_active,
    timelineFence: receiptsFile.timeline_fence,
    totalReceipts: receiptsFile.receipts.length,
    matchedReceipts,
    vulkanExecutedReceipts,
    replacedNativeReceipts,
    fallbackReasons,
    uniquePassNames: [...uniquePasses].sort(),
    lastError: tel.last_error ?? latestWinTel?.last_error ?? null,
    telemetryWindows: (opts.telemetryWindows ?? []).filter((w) => w.real_shader_cutover !== undefined).length,
    vramGuardSkips: Math.max(tel.vram_guard_skips ?? 0, latestWinTel?.vram_guard_skips ?? 0),
    passAllowlistFiltered: Math.max(tel.pass_allowlist_filtered ?? 0, latestWinTel?.pass_allowlist_filtered ?? 0),
    passAllowlist: opts.passAllowlist,
    minVramMb: opts.minVramMb,
    crashBreadcrumb,
    crashBreadcrumbDiagnosis: formatCrashBreadcrumbDiagnosis(crashBreadcrumb),
  };
}

export function assertRealShaderCutoverPassed(
  summary: RealShaderCutoverSummary,
  allowLintFail: boolean,
  opts: { shadowVerify?: boolean } = {},
): void {
  const reasons: string[] = [];
  if (summary.schemaVersion !== 1) {
    reasons.push(`unexpected pass_receipts.json schema_version=${summary.schemaVersion} (expected 1)`);
  }
  if (!summary.active) {
    reasons.push("real_shader_cutover was not active (ark_vk_pipeline.dll failed to arm)");
  }
  if (summary.lastError) {
    reasons.push(`real_shader_cutover error: ${summary.lastError}`);
  }
  if (summary.registeredPsos <= 0) {
    reasons.push("0 real DXIL PSOs registered with ark_vk_pipeline.dll");
  }
  if (summary.totalReceipts <= 0) {
    reasons.push(`0 pass execution receipts emitted in ${summary.receiptsPath}`);
  }
  if (summary.cutoverPasses + summary.shadowPasses + summary.nativeFallbackPasses <= 0) {
    reasons.push("0 passes routed through RealShaderPassCoordinator");
  }
  if (opts.shadowVerify) {
    if (summary.shadowPasses <= 0) {
      reasons.push("--shadow-verify requested but 0 ShadowVerify passes executed on Vulkan 1.3");
    }
    if (summary.vulkanExecutedReceipts <= 0) {
      reasons.push("--shadow-verify requested but pass_receipts.json recorded 0 executed_on_vulkan receipts");
    }
  }
  if (reasons.length === 0) return;
  const message = `Real-shader Vulkan cutover proof failed: ${reasons.join("; ")}`;
  if (allowLintFail) {
    console.warn(`WARNING (--allow-lint-fail diagnostic override): ${message}`);
    return;
  }
  throw new Failure(message);
}

export function buildRealShaderLintArgs(options: {
  receiptsPath: string;
  nativePngPath: string;
  vulkanPngPath: string;
  baselinePngPath?: string;
  json?: boolean;
}): string[] {
  const args = [
    "check",
    "--strict",
    "--real-shader-receipts",
    options.receiptsPath,
    "--native-png",
    options.nativePngPath,
    "--vulkan-png",
    options.vulkanPngPath,
  ];
  if (options.baselinePngPath) {
    args.push("--baseline-png", options.baselinePngPath);
  }
  if (options.json) {
    args.push("--json");
  }
  return args;
}

export function runRealShaderPixelLint(
  outputDir: string,
  options: ParityLintOptions & { receiptsPath?: string; command?: string[] } = {},
): ParityLintSummary {
  const nativePngPath = options.nativePngPath && existsSync(options.nativePngPath)
    ? options.nativePngPath
    : undefined;
  const vulkanPngPath = options.vulkanPngPath && existsSync(options.vulkanPngPath)
    ? options.vulkanPngPath
    : undefined;
  const baselinePngPath = options.baselinePngPath && existsSync(options.baselinePngPath)
    ? options.baselinePngPath
    : undefined;
  const receiptsPath = options.receiptsPath ?? path.join(outputDir, "pass_receipts.json");
  if (!nativePngPath || !vulkanPngPath) {
    return {
      auditPath: receiptsPath,
      nativePngPath,
      vulkanPngPath,
      baselinePngPath,
      strictFailed: true,
      errorCount: 1,
      errorCodes: ["E010"],
      error: !nativePngPath
        ? "missing native reference PNG for E010 pixel diff"
        : "missing real-shader Vulkan PNG for E010 pixel diff",
    };
  }
  const cmd = options.command ?? resolveRenderLintCommand();
  const lintOpts = { receiptsPath, nativePngPath, vulkanPngPath, baselinePngPath };
  const jsonRes = Bun.spawnSync([...cmd, ...buildRealShaderLintArgs({ ...lintOpts, json: true })], {
    cwd: REPO_ROOT,
    stdout: "pipe",
    stderr: "pipe",
  });
  if (jsonRes.exitCode !== 0 && jsonRes.exitCode !== 1) {
    const errText = jsonRes.stderr.toString().trim() || `exit ${jsonRes.exitCode}`;
    return {
      auditPath: receiptsPath,
      nativePngPath,
      vulkanPngPath,
      baselinePngPath,
      exitCode: jsonRes.exitCode,
      strictFailed: true,
      error: errText,
    };
  }
  let parsed: ParityLintResult;
  try {
    parsed = JSON.parse(jsonRes.stdout.toString().trim()) as ParityLintResult;
  } catch (err) {
    return {
      auditPath: receiptsPath,
      nativePngPath,
      vulkanPngPath,
      baselinePngPath,
      exitCode: jsonRes.exitCode,
      strictFailed: true,
      error: `failed to parse ark-render-lint JSON output: ${String(err)}`,
    };
  }
  const lintReportPath = path.join(outputDir, "parity-lint.json");
  writeFileSync(lintReportPath, JSON.stringify(parsed, null, 2));
  const humanRes = Bun.spawnSync([...cmd, ...buildRealShaderLintArgs({ ...lintOpts, json: false })], {
    cwd: REPO_ROOT,
    stdout: "pipe",
    stderr: "pipe",
  });
  const humanText = humanRes.stdout.toString();
  if (humanText.trim().length > 0) console.log(humanText.trimEnd());

  // Enforce both E009 (real pass_receipts.json evidence) and E010 (whole-frame & 8x8 pixel diff).
  const strictErrors = parsed.diagnostics.filter((d) => d.severity === "Error");
  const failingTiles = parsed.pixel_diff?.failing_tile_count ?? 0;
  const strictFailed = jsonRes.exitCode !== 0 || parsed.error_count > 0 || !parsed.pixel_diff || strictErrors.length > 0 || failingTiles > 0;
  const errorCodes = strictErrors.map((d) => d.code);
  if ((!parsed.pixel_diff || failingTiles > 0) && !errorCodes.includes("E010")) errorCodes.push("E010");
  return {
    auditPath: receiptsPath,
    lintReportPath,
    nativePngPath,
    vulkanPngPath,
    baselinePngPath,
    exitCode: jsonRes.exitCode,
    strictFailed,
    errorCount: strictFailed ? Math.max(1, parsed.error_count, strictErrors.length) : 0,
    warningCount: parsed.warning_count,
    errorCodes,
    warningCodes: parsed.diagnostics.filter((d) => d.severity === "Warning").map((d) => d.code),
    pillarSummary: parsed.pillar_summary,
    pixelDiff: parsed.pixel_diff,
  };
}

export type ShadowPassPair = {
  index: number;
  nativePngPath: string;
  vulkanPngPath: string;
};

/**
 * Discovers same-frame ShadowVerify pass PNG pairs emitted under `<output>/passes`
 * (and `<output>` itself): `shadow_<idx>_native.png` (D3D12 RTV0 readback) beside
 * `shadow_<idx>_vulkan.png` (offscreen Vulkan copy readback from the same frame).
 * Sorted by index; unpaired files are ignored.
 */
export function findShadowPassPairs(outputDir: string): ShadowPassPair[] {
  const dirs = [path.join(outputDir, "passes"), outputDir];
  const byIndex = new Map<number, { native?: string; vulkan?: string }>();
  for (const dir of dirs) {
    if (!existsSync(dir)) continue;
    for (const file of readdirSync(dir)) {
      const m = /^shadow_(\d+)_(native|vulkan)\.png$/i.exec(file);
      if (!m) continue;
      const idx = Number.parseInt(m[1]!, 10);
      const entry = byIndex.get(idx) ?? {};
      const full = path.join(dir, file);
      if (m[2]!.toLowerCase() === "native") entry.native = entry.native ?? full;
      else entry.vulkan = entry.vulkan ?? full;
      byIndex.set(idx, entry);
    }
  }
  return [...byIndex.entries()]
    .filter(([, e]) => e.native && e.vulkan)
    .sort(([a], [b]) => a - b)
    .map(([index, e]) => ({ index, nativePngPath: e.native!, vulkanPngPath: e.vulkan! }));
}

/**
 * Picks the PNG pair for the strict E010 lint: the first same-frame shadow pass pair
 * when one was emitted, otherwise the whole-screen native/Vulkan captures.
 */
export function resolveRealShaderLintPngs(opts: {
  outputDir: string;
  nativePngPath: string;
  vulkanPngPath: string;
}): { nativePngPath: string; vulkanPngPath: string; shadowPair: ShadowPassPair | null } {
  const pair = findShadowPassPairs(opts.outputDir)[0] ?? null;
  if (pair) return { nativePngPath: pair.nativePngPath, vulkanPngPath: pair.vulkanPngPath, shadowPair: pair };
  return { nativePngPath: opts.nativePngPath, vulkanPngPath: opts.vulkanPngPath, shadowPair: null };
}

export function isCutoverTransitionWindow(rec: Window): boolean {
  return rec.rust_renderer?.stage === "cutover_active"
    && (rec.rust_renderer.cutover?.cutover_frames ?? 0) > 0
    && (rec.rust_renderer.cutover?.skip_cleanup_acks ?? 0) > 0;
}

export function isSteadyCutoverWindow(rec: Window): boolean {
  return isCutoverTransitionWindow(rec)
    && (rec.rust_renderer?.cutover?.cutover_frames ?? 0) >= MIN_STEADY_CUTOVER_FRAMES
    && (rec.rust_renderer?.cutover?.gpu_ms ?? 0) > 0;
}

function resolveRenderLintCommand(): string[] {
  const candidates = [
    path.join(REPO_ROOT, "target", "release", "ark-render-lint.exe"),
    path.join(REPO_ROOT, "target", "debug", "ark-render-lint.exe"),
    path.join(REPO_ROOT, "target", "release", "ark-render-lint"),
    path.join(REPO_ROOT, "target", "debug", "ark-render-lint"),
  ];
  for (const bin of candidates) {
    if (existsSync(bin)) return [bin];
  }
  return ["cargo", "run", "--quiet", "-p", "ark-render-lint", "--"];
}

export function buildParityLintArgs(
  auditPath: string,
  options: ParityLintOptions & { json?: boolean } = {},
): string[] {
  const args = ["check", auditPath, "--strict"];
  if (options.nativePngPath && options.vulkanPngPath) {
    args.push("--native-png", options.nativePngPath, "--vulkan-png", options.vulkanPngPath);
    if (options.baselinePngPath) {
      args.push("--baseline-png", options.baselinePngPath);
    }
  }
  if (options.json) {
    args.push("--json");
  }
  return args;
}

export function assertParityLintPassed(summary: ParityLintSummary, allowLintFail: boolean): void {
  const failed =
    summary.strictFailed
    || summary.missing === true
    || summary.error !== undefined
    || (summary.errorCount ?? 0) > 0;
  if (!failed) return;

  const codes = (summary.errorCodes ?? []).join(", ");
  const reason = summary.missing
    ? `parity-audit.json missing at ${summary.auditPath}${codes ? ` (codes=[${codes}])` : ""}`
    : summary.error
      ? `ark-render-lint failed: ${summary.error}`
      : `ark-render-lint --strict failed with ${summary.errorCount ?? "unknown"} error(s): [${codes}]`;

  if (allowLintFail) {
    console.warn(`WARNING (--allow-lint-fail diagnostic override): ${reason}`);
    return;
  }
  throw new Failure(reason);
}

function runParityLint(
  auditPath: string,
  outputDir: string,
  options: ParityLintOptions = {},
): ParityLintSummary {
  const auditMissing = !existsSync(auditPath);
  const nativePngPath = options.nativePngPath && existsSync(options.nativePngPath)
    ? options.nativePngPath
    : undefined;
  const vulkanPngPath = options.vulkanPngPath && existsSync(options.vulkanPngPath)
    ? options.vulkanPngPath
    : undefined;
  const baselinePngPath = options.baselinePngPath && existsSync(options.baselinePngPath)
    ? options.baselinePngPath
    : undefined;
  const hasPngPair = nativePngPath !== undefined && vulkanPngPath !== undefined;

  if (auditMissing) {
    console.warn(`ark-render-lint: parity audit file not emitted at ${auditPath}`);
    if (!hasPngPair) {
      return {
        auditPath,
        missing: true,
        strictFailed: true,
        errorCount: 1,
        errorCodes: ["E009"],
      };
    }
  }

  const cmd = resolveRenderLintCommand();
  const lintOpts: ParityLintOptions = hasPngPair
    ? { nativePngPath, vulkanPngPath, baselinePngPath }
    : {};
  const jsonRes = Bun.spawnSync([...cmd, ...buildParityLintArgs(auditPath, { ...lintOpts, json: true })], {
    cwd: REPO_ROOT,
    stdout: "pipe",
    stderr: "pipe",
  });
  if (jsonRes.exitCode !== 0 && jsonRes.exitCode !== 1) {
    const errText = jsonRes.stderr.toString().trim() || `exit ${jsonRes.exitCode}`;
    console.warn(`ark-render-lint --strict --json failed: ${errText}`);
    return {
      auditPath,
      nativePngPath,
      vulkanPngPath,
      baselinePngPath,
      exitCode: jsonRes.exitCode,
      missing: auditMissing || undefined,
      strictFailed: true,
      error: errText,
    };
  }
  const rawJson = jsonRes.stdout.toString().trim();
  let parsed: ParityLintResult | undefined;
  try {
    parsed = JSON.parse(rawJson) as ParityLintResult;
  } catch (err) {
    const msg = `failed to parse ark-render-lint JSON output: ${String(err)}`;
    console.warn(msg);
    return {
      auditPath,
      nativePngPath,
      vulkanPngPath,
      baselinePngPath,
      exitCode: jsonRes.exitCode,
      missing: auditMissing || undefined,
      strictFailed: true,
      error: msg,
    };
  }
  const lintReportPath = path.join(outputDir, "parity-lint.json");
  writeFileSync(lintReportPath, JSON.stringify(parsed, null, 2));

  // Print grouped rustc-style E001-E010 diagnostics + 8x8 pixel diff + pillar summary.
  const humanRes = Bun.spawnSync([...cmd, ...buildParityLintArgs(auditPath, { ...lintOpts, json: false })], {
    cwd: REPO_ROOT,
    stdout: "pipe",
    stderr: "pipe",
  });
  const humanText = humanRes.stdout.toString();
  if (humanText.trim().length > 0) {
    console.log(humanText.trimEnd());
  }

  const strictFailed = auditMissing || jsonRes.exitCode !== 0 || parsed.error_count > 0;
  return {
    auditPath,
    lintReportPath,
    nativePngPath,
    vulkanPngPath,
    baselinePngPath,
    exitCode: jsonRes.exitCode,
    strictFailed,
    missing: auditMissing || undefined,
    errorCount: parsed.error_count,
    warningCount: parsed.warning_count,
    errorCodes: parsed.diagnostics.filter((d) => d.severity === "Error").map((d) => d.code),
    warningCodes: parsed.diagnostics.filter((d) => d.severity === "Warning").map((d) => d.code),
    pillarSummary: parsed.pillar_summary,
    pixelDiff: parsed.pixel_diff,
  };
}

function cloneInstall(output: string): string {
  const game = path.join(output, "game");
  const fromGame = path.join(DEFAULT_CLIENT_DIR, "ShooterGame");
  const toGame = path.join(game, "ShooterGame");
  const relative = path.join("Binaries", "Win64");
  const win64 = path.join(toGame, relative);
  mkdirSync(win64, { recursive: true });
  symlinkSync(path.join(DEFAULT_CLIENT_DIR, "Engine"), path.join(game, "Engine"), "junction");
  for (const dir of ["Content", "Plugins"]) {
    symlinkSync(path.join(fromGame, dir), path.join(toGame, dir), "junction");
  }
  const from = path.join(fromGame, relative);
  for (const file of readdirSync(from, { withFileTypes: true })) {
    if (file.name === "ShooterGame" || file.name === "BattlEye" || /^(version\.dll|asa[-_])/i.test(file.name)) continue;
    const target = path.join(win64, file.name);
    if (file.isDirectory()) symlinkSync(path.join(from, file.name), target, "junction");
    else if (/\.(dll|exe|txt)$/i.test(file.name)) linkSync(path.join(from, file.name), target);
  }
  const config = path.join(toGame, "Saved", "Config", "Windows");
  mkdirSync(config, { recursive: true });
  for (const ini of ["Engine.ini", "Game.ini", "GameUserSettings.ini", "Input.ini"]) {
    copyFileSync(path.join(fromGame, "Saved", "Config", "Windows", ini), path.join(config, ini));
  }
  return win64;
}

let cachedUser32: ReturnType<typeof loadUser32> | undefined;
function loadUser32() {
  return dlopen("user32.dll", {
    GetClientRect: { args: [FFIType.u64, FFIType.ptr], returns: FFIType.i32 },
    PostMessageW: { args: [FFIType.u64, FFIType.u32, FFIType.u64, FFIType.u64], returns: FFIType.i32 },
    PrintWindow: { args: [FFIType.u64, FFIType.u64, FFIType.u32], returns: FFIType.i32 },
  });
}
function getUser32() {
  return (cachedUser32 ??= loadUser32());
}

function hiddenClientWindow(pid: number): bigint | undefined {
  const visible = enumDesktopWindows("Default").filter((win) => win.pid === pid);
  if (visible.length) throw new Failure(`${visible.length} client windows on Default`);
  return enumDesktopWindows(DEFAULT_HIDDEN_DESKTOP)
    .find((win) => win.pid === pid && win.visible && /^ark:/i.test(win.title))?.hwnd;
}

function click(window: bigint, x: number, y: number) {
  const user32 = getUser32();
  const rect = new Int32Array(4);
  if (!user32.symbols.GetClientRect(window, ptr(rect))) throw new Failure("GetClientRect failed");
  const pos = BigInt((Math.round(rect[3]! * y) << 16) | Math.round(rect[2]! * x));
  user32.symbols.PostMessageW(window, 0x0006, 1n, 0n);
  user32.symbols.PostMessageW(window, 0x0200, 0n, pos);
  user32.symbols.PostMessageW(window, 0x0201, 1n, pos);
  user32.symbols.PostMessageW(window, 0x0202, 0n, pos);
}

type ScreenshotCapture = { width: number; height: number; pixels: Uint8Array };

/** Fast PrintWindow pixel grab only (no row conversion / PNG encode) so back-to-back
 * same-moment captures stay within a few ms of each other. */
function captureScreenshotPixels(window: bigint): ScreenshotCapture {
  const user32 = getUser32();
  const rect = new Int32Array(4);
  if (!user32.symbols.GetClientRect(window, ptr(rect))) throw new Failure("GetClientRect failed");
  const width = rect[2]!;
  const height = rect[3]!;
  if (width <= 0 || height <= 0) throw new Failure("ASA window has no drawable area");
  const gdi = dlopen("gdi32.dll", {
    CreateCompatibleDC: { args: [FFIType.u64], returns: FFIType.u64 },
    CreateDIBSection: { args: [FFIType.u64, FFIType.ptr, FFIType.u32, FFIType.ptr, FFIType.u64, FFIType.u32], returns: FFIType.u64 },
    SelectObject: { args: [FFIType.u64, FFIType.u64], returns: FFIType.u64 },
    DeleteObject: { args: [FFIType.u64], returns: FFIType.i32 },
    DeleteDC: { args: [FFIType.u64], returns: FFIType.i32 },
  });
  const dc = gdi.symbols.CreateCompatibleDC(0n);
  const info = Buffer.alloc(40);
  info.writeUInt32LE(40);
  info.writeInt32LE(width, 4);
  info.writeInt32LE(-height, 8);
  info.writeUInt16LE(1, 12);
  info.writeUInt16LE(32, 14);
  const address = new BigUint64Array(1);
  const dib = gdi.symbols.CreateDIBSection(dc, ptr(info), 0, ptr(address), 0n, 0);
  const previous = gdi.symbols.SelectObject(dc, dib);
  try {
    if (!dc || !dib || !previous || !user32.symbols.PrintWindow(window, dc, 3)) throw new Failure("PrintWindow failed");
    // Copy out before the DIB is released in `finally`.
    const pixels = new Uint8Array(toArrayBuffer(Number(address[0]!), 0, width * height * 4)).slice();
    return { width, height, pixels };
  } finally {
    gdi.symbols.SelectObject(dc, previous);
    gdi.symbols.DeleteObject(dib);
    gdi.symbols.DeleteDC(dc);
    gdi.close();
  }
}

function writeScreenshotPng(capture: ScreenshotCapture, out: string) {
  const { width, height, pixels } = capture;
  {
    const stride = width * 3 + 1;
    const rows = Buffer.alloc(stride * height);
    for (let y = 0; y < height; y++) {
      for (let x = 0; x < width; x++) {
        const src = 4 * (y * width + x);
        const dst = y * stride + 1 + 3 * x;
        rows[dst] = pixels[src + 2]!;
        rows[dst + 1] = pixels[src + 1]!;
        rows[dst + 2] = pixels[src]!;
      }
    }
    const chunk = (kind: string, data: Buffer) => {
      const type = Buffer.from(kind);
      const size = Buffer.alloc(4);
      const crc = Buffer.alloc(4);
      size.writeUInt32BE(data.length);
      crc.writeUInt32BE(crc32(Buffer.concat([type, data])));
      return Buffer.concat([size, type, data, crc]);
    };
    const hdr = Buffer.alloc(13);
    hdr.writeUInt32BE(width);
    hdr.writeUInt32BE(height, 4);
    hdr[8] = 8;
    hdr[9] = 2;
    const encoded = deflateSync(rows);
    if (encoded.length < 4000) throw new Failure("hidden capture is blank");
    writeFileSync(out, Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"),
      chunk("IHDR", hdr), chunk("IDAT", encoded), chunk("IEND", Buffer.alloc(0))]));
  }
}

function screenshot(window: bigint, out: string) {
  writeScreenshotPng(captureScreenshotPixels(window), out);
}

type WindowCommand = "create" | "spawn" | "screenshot" | "close";

async function windowOp(pid: number, command: WindowCommand, output?: string) {
  const proc = spawnHidden(["bun", import.meta.path, "--window-op", String(pid), command, ...(output ? [output] : [])], {
    consoleApp: true, hidden: true, offscreenFallback: false,
  });
  try {
    if (await proc.exited !== 0) throw new Failure(`hidden ${command} failed`);
  } finally {
    proc.dispose();
  }
}

if (import.meta.main && process.argv[2] === "--close-run") {
  await windowOp(Number(process.argv[3]), "close");
} else if (import.meta.main && process.argv[2] === "--inspect-layout") {
  const pid = Number(process.argv[3]);
  if (!hiddenClientWindow(pid)) throw new Failure("expected the isolated hidden ASA client");
  const init = JSON.parse(readFileSync(process.argv[4]!, "utf8").split("\n")[0]!) as { exe_base: string };
  const win = dlopen("kernel32.dll", {
    OpenProcess: { args: [FFIType.u32, FFIType.i32, FFIType.u32], returns: FFIType.u64 },
    ReadProcessMemory: { args: [FFIType.u64, FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.u64], returns: FFIType.i32 },
    CloseHandle: { args: [FFIType.u64], returns: FFIType.i32 },
  });
  const handle = win.symbols.OpenProcess(0x10, 0, pid);
  if (!handle) throw new Failure("cannot read hidden test client");
  const view = Buffer.alloc(16);
  const read = (address: bigint, size: number) =>
    win.symbols.ReadProcessMemory(handle, address, ptr(view), BigInt(size), 0n) ? view : undefined;
  const pointer = (address: bigint) => read(address, 8)?.readBigUInt64LE() ?? 0n;
  const array = (address: bigint) => {
    const v = read(address, 16);
    if (!v) return;
    const data = v.readBigUInt64LE();
    const count = v.readUInt32LE(8);
    const capacity = v.readUInt32LE(12);
    if (data >= 0x10000n && count > 0 && count <= capacity && capacity < 1_000_000) return { data, count };
  };
  try {
    const base = BigInt(init.exe_base);
    const engine = pointer(base + 0x0DEF5260n);
    const contexts = array(engine + 0x12c0n);
    if (!contexts) throw new Failure("no world contexts");
    for (let i = 0; i < contexts.count; i++) {
      const context = pointer(contexts.data + BigInt(i * 8));
      if (read(context, 1)?.[0] !== 1) continue;
      const world = pointer(context + 0x2c0n);
      const level = pointer(world + 0x300n);
      console.log({ world, level, owner: pointer(level + 0x1a8n) });
      for (let off = 0x180; off <= 0x600; off += 8) {
        const header = array(world + BigInt(off));
        if (!header) continue;
        const first = pointer(header.data);
        if (first === level || pointer(first + 0x1a8n) === world) {
          console.log({ levelsOffset: off.toString(16), count: header.count });
        }
      }
      for (let off = 0x50; off <= 0x180; off += 8) {
        const header = array(level + BigInt(off));
        if (!header) continue;
        const actors = [];
        for (let a = 0; a < Math.min(header.count, 32); a++) {
          const actor = pointer(header.data + BigInt(a * 8));
          const actorVtable = pointer(actor);
          if (actorVtable > base && actorVtable < base + 0x0EE81000n) actors.push(actor);
        }
        if (actors.length) console.log({ actorOffset: off.toString(16), count: header.count,
          objects: actors.length, rootsAt3a8: actors.filter(a => {
            const vtable = pointer(pointer(a + 0x3a8n));
            return vtable > base && vtable < base + 0x0EE81000n;
          }).length });
      }
    }
  } finally {
    win.symbols.CloseHandle(handle);
    win.close();
  }
} else if (import.meta.main && process.argv[2] === "--window-op") {
  const hwnd = hiddenClientWindow(Number(process.argv[3]));
  if (!hwnd) throw new Failure("no hidden ASA window");
  switch (process.argv[4] as WindowCommand) {
    case "create": click(hwnd, 0.87, 0.89); break;
    case "spawn": click(hwnd, 0.87, 0.9); break;
    case "screenshot": screenshot(hwnd, process.argv[5]!); break;
    case "close": getUser32().symbols.PostMessageW(hwnd, 0x0010, 0n, 0n); break;
    default: throw new Failure("unknown window command");
  }
} else if (import.meta.main && (process.argv.includes("--help") || process.argv.includes("-h"))) {
  // Outside `main()`: usage is a read-only exit-0 path with no postcondition to verify.
  console.log(PROVE_RENDERER_USAGE);
} else if (import.meta.main) await main("renderer-phase2", async () => {
  const cli = parseCliArgs(process.argv.slice(2), process.env);
  const {
    onlyPlan, smoke, allowLintFail, baselinePngPath, cutoverMode, realShaderCutover, shadowVerify,
    nativeBaseline, uncapped,
    vkPipelineDllPath, captureD3d12, passFilter, rtReadback, maxCameraDriftCm, maxCameraRotDeg,
    passAllowlist, minVramMb, crashBreadcrumbPath: cliCrashBreadcrumbPath,
    passLadder, outPath: cliOutPath, saveSnapshot: cliSaveSnapshot,
  } = cli;
  const driftLimits: CameraDriftLimits = {
    maxTranslationCm: maxCameraDriftCm,
    maxRotationDeg: maxCameraRotDeg,
  };
  const offWindows = smoke ? 1 : 3;
  const onWindows = smoke ? (realShaderCutover ? 2 : 1) : (cutoverMode ? 4 : 3);
  const requiredSettlementWindows = getRequiredSettlementWindows({ smoke, realShaderCutover });
  if (passLadder) {
    // Progressive ladder: one isolated child run per rung (own cwd isolates the
    // run.ts pid lock, own crash-breadcrumb.txt per rung). Children run without
    // --pass-ladder, so no recursion; each child caps frames at -FPS=60.
    const ladderOutPath = cliOutPath
      ? path.resolve(cliOutPath)
      : path.join(REPO_ROOT, ".runs", "renderer", "pass-ladder.json");
    const rungRoot = path.join(REPO_ROOT, ".runs", "renderer", "pass-ladder-rungs");
    mkdirSync(rungRoot, { recursive: true });
    const receipt = runPassLadder({
      rungs: passLadder,
      outPath: ladderOutPath,
      runRung: (rung) => {
        const slug = rung.label.replace(/[^a-z0-9]+/gi, "-").replace(/^-+|-+$/g, "") || "rung";
        const rungDir = path.join(rungRoot, slug);
        mkdirSync(rungDir, { recursive: true });
        const rungBreadcrumbPath = path.join(rungDir, "crash-breadcrumb.txt");
        const childArgs = ["--real-shader-cutover", "--shadow-verify"];
        if (smoke) childArgs.push("--smoke");
        if (allowLintFail) childArgs.push("--allow-lint-fail");
        if (cli.maxShadowPasses !== undefined) childArgs.push(`--max-shadow-passes=${cli.maxShadowPasses}`);
        if (vkPipelineDllPath) childArgs.push(`--vk-pipeline-dll=${vkPipelineDllPath}`);
        if (baselinePngPath) childArgs.push(`--baseline-png=${baselinePngPath}`);
        if (passFilter) childArgs.push(`--pass-filter=${passFilter}`);
        if (minVramMb !== undefined) childArgs.push(`--min-vram-mb=${minVramMb}`);
        if (rung.allowlist) childArgs.push(`--pass-allowlist=${rung.allowlist}`);
        childArgs.push(
          `--crash-breadcrumb-path=${rungBreadcrumbPath}`,
          `--max-camera-drift-cm=${maxCameraDriftCm}`,
          `--max-camera-rot-deg=${maxCameraRotDeg}`,
        );
        const res = Bun.spawnSync([process.execPath, import.meta.path, ...childArgs], {
          cwd: rungDir, stdout: "pipe", stderr: "pipe",
        });
        const combined = `${res.stdout.toString()}\n${res.stderr.toString()}`;
        try {
          writeFileSync(path.join(rungDir, "child.log"), combined);
        } catch { /* diagnostic only */ }
        const diagnosisLine = combined.split(/\r?\n/).filter((l) => l.includes("crash breadcrumb:")).at(-1);
        return {
          passed: res.exitCode === 0,
          exitCode: res.exitCode,
          diagnosis: diagnosisLine,
          crashBreadcrumb: readCrashBreadcrumb(rungBreadcrumbPath),
          childLog: combined,
          childLogPath: path.join(rungDir, "child.log"),
        };
      },
    });
    console.log(JSON.stringify({ mode: "pass-ladder", passed: receipt.passed, failedRung: receipt.failedRung, outPath: ladderOutPath }));
    assertPassLadderPassed(receipt, allowLintFail);
    await verify("pass-ladder receipt written and all rungs passed", () => receipt.passed);
    return;
  }
  const vkPipelineDll = resolveVkPipelineDll(REPO_ROOT, vkPipelineDllPath);
  // --dry-run/--plan: print the resolved plan BEFORE any artifact pre-check,
  // so a machine without compiled DLLs still produces an actionable plan.
  // (The plan itself is the postcondition `main()` requires, hence verify().)
  if (onlyPlan || cli.dryRun) {
    const plan = buildLaunchPlan(cli, { vkPipelineDll });
    console.log(JSON.stringify(plan, null, 2));
    await verify("dry-run launch plan resolved", () => plan.dryRun === true && Array.isArray(plan.requiredArtifacts));
    return;
  }
  const hostDll = resolveRendererHostDll(REPO_ROOT);
  const requiredFiles = resolveRequiredArtifacts({ realShaderCutover, vkPipelineDll, cutoverMode, hostDll });
  for (const file of requiredFiles) {
    await need(`built ${path.basename(file)}`, () => existsSync(file) || missingArtifactMessage(file));
  }
  await need("no existing ArkAscended.exe", () => {
    const res = Bun.spawnSync(["tasklist", "/FI", "IMAGENAME eq ArkAscended.exe", "/NH"]);
    return res.exitCode === 0 && !res.stdout.toString().includes("ArkAscended.exe");
  });
  const parent = path.join(REPO_ROOT, ".runs", "renderer");
  mkdirSync(parent, { recursive: true });
  const output = mkdtempSync(path.join(parent, "island-"));
  const win64 = await step("prepare isolated game tree", () => cloneInstall(output));
  console.log(output);

  const artifact = path.join(win64, "VERSION.dll");
  const payload = path.join(win64, "asa_client_payload.dll");
  const deployedVkPipelineDll = path.join(win64, "ark_vk_pipeline.dll");
  const sidecar = path.join(output, "asa_opt_override.env");
  const telemetry = path.join(output, "asa_client_prof.jsonl");
  const parityAuditPath = path.join(output, "parity-audit.json");
  const receiptsOutPath = path.join(output, "pass_receipts.json");
  const crashBreadcrumbPath = cliCrashBreadcrumbPath ?? path.join(output, "crash-breadcrumb.txt");
  const d3d12CaptureDir = path.join(output, "d3d12-capture");
  const d3d12ManifestPath = path.join(d3d12CaptureDir, "manifest.json");
  const spirvOutDir = path.join(output, "spirv");
  if (captureD3d12) {
    mkdirSync(d3d12CaptureDir, { recursive: true });
  }
  const args = [path.join(win64, "ArkAscended.exe"), "TheIsland_WP?AltSaveDirectoryName=AsaBenchRenderer",
    "-NoBattlEye", "-NOSPLASH", "-unattended", "-Windowed", "-ResX=1920", "-ResY=1080",
    "-AltSaveDirectoryName=AsaBenchRenderer", "-NoHangDetection",
    // Visual-clarity proofs measure pixels, not speed: cap the frame rate so the
    // proof never monopolizes the GPU (coexists quietly with other games).
    // `--uncapped` (Phase 3 · Track 4 benchmarks) omits the cap entirely.
    ...resolveFpsCapArgs(cli)];
  const env = buildClientEnv({
    outputDir: output,
    hostDll,
    sidecarPath: sidecar,
    telemetryPath: telemetry,
    parityAuditPath,
    vkPipelineDll: deployedVkPipelineDll,
    receiptsOutPath,
    crashBreadcrumbPath,
    snapshotPath: cliSaveSnapshot,
    cli,
    parentEnv: process.env,
  });
  const processes: HiddenProcess[] = [];
  const launch = (argv: string[], log: string, options: Parameters<typeof spawnHidden>[1] = {}) => {
    const proc = spawnHidden(argv, {
      ...options, logFile: path.join(output, log), hidden: true, offscreenFallback: false,
    });
    processes.push(proc);
    if (proc.mode !== "hidden-desktop") throw new Failure(`expected hidden desktop, got ${proc.mode}`);
    return proc;
  };
  let client: HiddenProcess | undefined;
  let forcedExit = false;
  let completed = false;
  let parityLintRan = false;
  const closeClientCleanly = async () => {
    if (!client?.isAlive()) return;
    const postClose = async () => {
      if (hiddenClientWindow(client!.pid)) {
        await windowOp(client!.pid, "close").catch(() => {});
      }
    };
    // Graceful WM_CLOSE first, re-posted while the client drains its save/quit path;
    // a single 12 s wait raced UE5 shutdown and left `forcedExit` true on clean runs.
    await postClose();
    for (let attempt = 0; attempt < 4 && client.isAlive(); attempt++) {
      await client.waitExit(6_000).catch(() => {});
      if (client.isAlive()) await postClose();
    }
    if (client.isAlive()) {
      // No `/F`: taskkill sends WM_CLOSE to GUI apps and waits for a clean exit (code 0).
      Bun.spawnSync(["taskkill", "/PID", String(client.pid)]);
      await client.waitExit(12_000).catch(() => {});
    }
    forcedExit = client.isAlive();
  };
  try {
    if (!existsSync(DEFAULT_PAK99_UCAS)) {
      await step("start isolated loopback streaming ports", async () => {
        const originPort = 18089;
        const proxyPort = 18088;
        const originUrl = `http://127.0.0.1:${originPort}`;
        const proxyUrl = `http://127.0.0.1:${proxyPort}`;
        const origin = launch(["bun", DEFAULT_ORIGIN_SCRIPT, "--host", "127.0.0.1", "--port",
          String(originPort), "--pak99-utoc", DEFAULT_PAK99_UTOC], "origin.log", { consoleApp: true });
        await waitFor({ http: `${originUrl}/health`, pid: origin.pid, stall: 30 });
        const health = await (await fetch(`${originUrl}/health`)).json() as { containers: Array<{ name: string; virtualUcasSize: number }> };
        const pak = health.containers.find((info) => info.name === "pakchunk99-Windows");
        if (!pak?.virtualUcasSize) throw new Failure("origin did not advertise pakchunk99 size");
        const proxy = launch([DEFAULT_STREAM_EXE, "proxy", "--utoc", DEFAULT_PAK99_UTOC, "--origin",
          originUrl, "--cache-dir", DEFAULT_CACHE_DIR, "--cache-mb", "3072", "--ram-mb", "128",
          "--bind", `127.0.0.1:${proxyPort}`, "--force-origin"], "proxy.log", { consoleApp: true });
        await waitFor({ http: `${proxyUrl}/health`, pid: proxy.pid, stall: 30 });
        Object.assign(env, {
          ASA_VIRTUAL_UCAS_URL: `${proxyUrl}/ucas/pakchunk99-Windows`,
          ASA_VIRTUAL_UCAS_FILE: "pakchunk99-Windows.ucas",
          ASA_VIRTUAL_UCAS_CACHE_DIR: DEFAULT_CACHE_DIR,
          ASA_VIRTUAL_UCAS_UTOC_PATH: DEFAULT_PAK99_UTOC,
          ASA_VIRTUAL_UCAS_SIZE: String(pak.virtualUcasSize),
        });
      });
    }
    copyFileSync(DEFAULT_CLIENT_LOADER_DLL, artifact);
    copyFileSync(DEFAULT_PROF_DLL, payload);
    if (realShaderCutover) {
      copyFileSync(vkPipelineDll, deployedVkPipelineDll);
    }
    writeFileSync(sidecar, cutoverMode ? "ASA_RUST_RENDERER=0\nASA_RUST_RENDERER_CUTOVER=0\n" : "ASA_RUST_RENDERER=0\n");
    writeFileSync(telemetry, "");
    client = launch(args, "client.log", { cwd: win64, env });
    const active = client;
    console.log(`ArkAscended.exe PID ${active.pid} on ${active.desktopName}`);
    const pending = new Set<() => void>();
    let rescan = false;
    let signaledUnixMs = Date.now();
    const wake = () => {
      signaledUnixMs = Date.now();
      rescan = true;
      for (const notify of pending) notify();
    };
    const watcher = watch(telemetry, wake);
    const captureWatcher = captureD3d12 ? watch(d3d12CaptureDir, wake) : undefined;
    const stop = AbortSignal.timeout(240_000);
    stop.addEventListener("abort", () => { for (const notify of pending) notify(); });
    void active.exited.then(() => { for (const notify of pending) notify(); });
    let read = 0;
    let exeBase: bigint | undefined;
    let windowChecks = 0;
    let count = 0;
    let off = 0;
    let on = 0;
    let missed = 0;
    let rollbackAttempts = 0;
    let settlement = createCameraSettlementState();
    let shadowPairBypassed = false;
    let offCamera: CameraPose | null = null;
    let initialOffCamera: CameraPose | null = null;
    let onCamera: CameraPose | null = null;
    let offRecapturedAfterRollback = false;
    const watcherLatencyMs: number[] = [];
    const matched: Window[] = [];
    const sampleCamera = (rec: Window): CameraPose | null =>
      extractCameraPoseFromWindow(rec) ?? (exeBase !== undefined ? readLiveCameraPose(active.pid, exeBase, rec.win) : null);

    try {
      while (!stop.aborted && active.isAlive()) {
        if (captureD3d12 && existsSync(d3d12ManifestPath)) {
          const captureCamera = exeBase !== undefined ? readLiveCameraPose(active.pid, exeBase) : null;
          if (hiddenClientWindow(active.pid)) {
            await windowOp(active.pid, "screenshot", path.join(output, "d3d12-capture-frame.png")).catch(() => {});
          }
          await closeClientCleanly();
          const d3d12Capture = await step("batch-translate captured D3D12 DXIL shaders via ark-dxil-vk", () =>
            runDxilVkBatchTranslate({
              captureDir: d3d12CaptureDir,
              spirvOutDir,
              passFilter,
              rtReadback,
            }));
          writeFileSync(
            path.join(output, "result.json"),
            JSON.stringify(
              {
                mode: "capture-d3d12",
                windowChecks,
                watcherLatencyMs,
                captureCamera,
                d3d12Capture,
                allowLintFail,
              },
              null,
              2,
            ),
          );
          console.log(JSON.stringify({
            rdgPasses: d3d12Capture.rdgPassCount,
            matchedPasses: d3d12Capture.matchedRdgPassCount,
            shaders: d3d12Capture.translation,
          }));
          completed = true;
          assertD3d12CapturePassed(d3d12Capture, allowLintFail);
          return;
        }
        const log = readFileSync(telemetry, "utf8");
        const lastComplete = log.lastIndexOf("\n") + 1;
        for (const line of log.slice(read, lastComplete).trim().split("\n").filter(Boolean)) {
          const parsedRec = JSON.parse(line) as TelemetryRecord;
          if (parsedRec.event === "prof_init" && "exe_base" in parsedRec && typeof parsedRec.exe_base === "string") {
            exeBase = BigInt(parsedRec.exe_base);
            continue;
          }
          if (parsedRec.rust_renderer?.stage === "rejected") {
            throw new Failure(parsedRec.rust_renderer.reason ?? "renderer rejected");
          }
          if (parsedRec.event !== "window") continue;
          const rec = parsedRec as Window;
          const published = rec.rust_renderer?.published_unix_us;
          if (published !== undefined) {
            const latency = signaledUnixMs - published / 1000;
            if (latency >= -1) watcherLatencyMs.push(Math.max(0, latency));
          }
          const hwnd = hiddenClientWindow(active.pid);
          windowChecks++;
          const camera = sampleCamera(rec);
          const cutoverTransition = cutoverMode && isCutoverTransitionWindow(rec);
          const cutoverActive = cutoverMode && isSteadyCutoverWindow(rec);
          const inWorld = isInWorldWindow(rec) || (off >= offWindows && cutoverTransition);
          console.log(JSON.stringify({
            window: rec.win, fps: rec.mean_fps, gpuMs: rec.gpu_ms,
            vramMiB: rec.vram_local_mb, world: inWorld,
            camera: camera ? {
              x: Math.round(camera.x), y: Math.round(camera.y), z: Math.round(camera.z),
              pitch: Number(camera.pitch.toFixed(2)), yaw: Number(camera.yaw.toFixed(2)),
              spawned: camera.spawned,
            } : null,
            renderer: rec.rust_renderer,
            ...(rec.real_shader_cutover ? { realShaderCutover: rec.real_shader_cutover } : {}),
          }));

          if (captureD3d12) {
            if ((!inWorld || !camera?.spawned) && hwnd && rec.frames >= 10 && ++count % 2 === 0) {
              await windowOp(active.pid, count % 4 === 0 ? "spawn" : "create");
            }
            continue;
          }

          // Same-frame ShadowVerify pairs (native RTV0 readback + offscreen
          // Vulkan PNG from one executed pass) are camera-independent: when a
          // pair exists and shadow passes executed in-world, settlement drift
          // is meaningless, so proceed straight to the E010 lint. Whole-screen
          // A/B captures still require full camera settlement below.
          if (
            !settlement.settled
            && realShaderCutover
            && shadowVerify
            && (rec.real_shader_cutover?.shadow_passes ?? 0) > 0
            && findShadowPassPairs(output).length > 0
          ) {
            settlement = {
              ...settlement,
              settled: true,
              settledCamera: settlement.settledCamera ?? camera,
              settledAtWindow: rec.win,
            };
            shadowPairBypassed = true;
            console.log(`[prove-renderer] shadow-pair settlement bypass at window ${rec.win} (same-frame pair present)`);
          }

          if (!settlement.settled) {
            const stepped = stepCameraSettlement(
              settlement,
              { inWorld, camera, windowIndex: rec.win },
              {
                requiredStableWindows: requiredSettlementWindows,
                maxTranslationCm: maxCameraDriftCm,
                maxRotationDeg: maxCameraRotDeg,
              },
            );
            settlement = stepped.state;
            if (!settlement.settled) {
              if (
                stepped.action !== "wait_settle"
                && !camera?.spawned
                && hwnd
                && rec.frames >= 10
                && ++count % 2 === 0
              ) {
                await windowOp(active.pid, count % 4 === 0 ? "spawn" : "create");
              }
              continue;
            }
          } else if (!inWorld && !shadowPairBypassed) {
            continue;
          }

          if (realShaderCutover) {
            const curCamera = sampleCamera(rec) ?? settlement.settledCamera;
            const realNativePng = baselinePngPath && existsSync(baselinePngPath)
              ? baselinePngPath
              : path.join(output, "real-shader-native.png");
            const realVulkanPng = path.join(output, "real-shader-cutover.png");
            // If camera moved between the first settled capture and this window (e.g. late wake-up twitch),
            // reset settlement and recapture real-shader-native.png once stable so E010 compares identical poses.
            if (!baselinePngPath && offCamera && curCamera && !validateCameraPoseDrift(offCamera, curCamera, driftLimits).passed) {
              settlement = createCameraSettlementState();
              const restepped = stepCameraSettlement(
                settlement,
                { inWorld, camera: curCamera, windowIndex: rec.win },
                { requiredStableWindows: requiredSettlementWindows, maxTranslationCm: maxCameraDriftCm, maxRotationDeg: maxCameraRotDeg },
              );
              settlement = restepped.state;
              offCamera = null;
              matched.length = 0;
              continue;
            }
            matched.push(rec);
            if (matched.length === 1) {
              // Pose anchor only: the native PNG is captured back-to-back with the
              // Vulkan PNG below (same settled moment), never windows apart, so
              // drifting cloud shadows cannot skew E010.
              offCamera = curCamera;
            }
            const waitingForShadow = shadowVerify
              && (rec.real_shader_cutover?.shadow_passes ?? 0) === 0
              && matched.length < onWindows + 4;
            if (matched.length >= onWindows && !waitingForShadow) {
              onCamera = curCamera;
              // Same-frame pair first (native RTV0 readback + offscreen Vulkan PNG
              // from one executed pass); otherwise capture both whole-screen PNGs
              // back-to-back in-process (<200 ms apart on the settled camera).
              const shadowPair = resolveRealShaderLintPngs({
                outputDir: output,
                nativePngPath: realNativePng,
                vulkanPngPath: realVulkanPng,
              }).shadowPair;
              // Same-frame pairs need no camera-drift gate (one frame by construction).
              const cameraDrift = baselinePngPath || shadowPair
                ? undefined
                : validateCameraPoseDrift(offCamera, onCamera, driftLimits);
              let backToBackCaptureMs: number | null = null;
              if (!shadowPair && hwnd) {
                const startedAt = Date.now();
                let grabbedNative: ScreenshotCapture | undefined;
                let grabbedVulkan: ScreenshotCapture | undefined;
                try {
                  if (!baselinePngPath) grabbedNative = captureScreenshotPixels(hwnd);
                  grabbedVulkan = captureScreenshotPixels(hwnd);
                } catch {
                  grabbedNative = undefined;
                  grabbedVulkan = undefined;
                }
                const grabbedAt = Date.now();
                backToBackCaptureMs = grabbedAt - startedAt;
                if (grabbedVulkan) {
                  if (grabbedNative && !baselinePngPath) writeScreenshotPng(grabbedNative, realNativePng);
                  writeScreenshotPng(grabbedVulkan, realVulkanPng);
                } else {
                  if (!baselinePngPath) await windowOp(active.pid, "screenshot", realNativePng);
                  await windowOp(active.pid, "screenshot", realVulkanPng);
                }
              }
              await closeClientCleanly();
              if (!existsSync(receiptsOutPath)) {
                throw new Failure(`pass_receipts.json not emitted at ${receiptsOutPath}`);
              }
              const receiptsFile = parseRealShaderReceiptsFile(readFileSync(receiptsOutPath, "utf8"));
              const realShaderSummary = buildRealShaderCutoverSummary({
                receiptsPath: receiptsOutPath,
                pipelineDllPath: deployedVkPipelineDll,
                passFilter,
                passAllowlist,
                minVramMb,
                crashBreadcrumb: readCrashBreadcrumb(crashBreadcrumbPath),
                receiptsFile,
                telemetryWindows: matched,
              });
              const lintPngs = resolveRealShaderLintPngs({
                outputDir: output,
                nativePngPath: realNativePng,
                vulkanPngPath: realVulkanPng,
              });
              const parityLint = runRealShaderPixelLint(output, {
                receiptsPath: receiptsOutPath,
                nativePngPath: lintPngs.nativePngPath,
                vulkanPngPath: lintPngs.vulkanPngPath,
                baselinePngPath: lintPngs.shadowPair ? undefined : baselinePngPath,
              });
              parityLintRan = true;
              writeFileSync(
                path.join(output, "result.json"),
                JSON.stringify(
                  {
                    mode: "real-shader-cutover",
                    shadowVerify,
                    windowChecks,
                    watcherLatencyMs,
                    offCamera,
                    onCamera,
                    ...(cameraDrift ? { cameraDrift } : {}),
                    ...(lintPngs.shadowPair ? { shadowPair: lintPngs.shadowPair } : {}),
                    ...(backToBackCaptureMs !== null ? { backToBackCaptureMs } : {}),
                    cameraSettlement: {
                      preSpawnSkipped: settlement.preSpawnSkipped,
                      unsettledSkipped: settlement.unsettledSkipped,
                      settledAtWindow: settlement.settledAtWindow,
                      stableWindows: settlement.stableWindows,
                    },
                    realShaderCutover: realShaderSummary,
                    parityLint,
                    allowLintFail,
                  },
                  null,
                  2,
                ),
              );
              if (cliOutPath) {
                // Canonical bench receipt for bench-real-shader.ts (Phase 3 · Track 4):
                // written before the strict asserts so a failed lint still leaves
                // evidence, but a non-zero exit means the bench ignores it.
                writeBenchReceiptAtomic(path.resolve(cliOutPath), buildBenchReceipt({
                  mode: "real-shader-cutover",
                  uncapped,
                  windows: matched,
                  parityLint,
                }));
              }
              console.log(JSON.stringify({
                mode: "real-shader-cutover",
                shadowVerify,
                active: realShaderSummary.active,
                registeredPsos: realShaderSummary.registeredPsos,
                skippedMeshPsos: realShaderSummary.skippedMeshPsos,
                cutoverPasses: realShaderSummary.cutoverPasses,
                shadowPasses: realShaderSummary.shadowPasses,
                nativeFallbackPasses: realShaderSummary.nativeFallbackPasses,
                totalVulkanGpuMs: realShaderSummary.totalVulkanGpuMs,
                totalReceipts: realShaderSummary.totalReceipts,
                pixelDiff: parityLint.pixelDiff?.whole_frame ?? null,
              }));
              completed = true;
              if (cameraDrift) {
                assertCameraPoseDriftPassed(cameraDrift);
              }
              assertRealShaderCutoverPassed(realShaderSummary, allowLintFail, { shadowVerify });
              assertParityLintPassed(parityLint, allowLintFail);
              return;
            }
            continue;
          }

          if (nativeBaseline) {
            // Stock baseline: collect settled in-world telemetry windows, then
            // emit the canonical bench receipt (cutover/vis-cull strictly OFF
            // via buildClientEnv) and finish. No screenshots or pixel lint —
            // the native run is the reference every OpenARK run diffs against.
            matched.push(rec);
            if (matched.length >= onWindows) {
              await closeClientCleanly();
              const receipt = buildBenchReceipt({
                mode: "native-baseline",
                uncapped,
                windows: matched,
              });
              if (cliOutPath) {
                writeBenchReceiptAtomic(path.resolve(cliOutPath), receipt);
              }
              writeFileSync(
                path.join(output, "result.json"),
                JSON.stringify(
                  {
                    mode: "native-baseline",
                    uncapped,
                    windowChecks,
                    watcherLatencyMs,
                    cameraSettlement: {
                      preSpawnSkipped: settlement.preSpawnSkipped,
                      unsettledSkipped: settlement.unsettledSkipped,
                      settledAtWindow: settlement.settledAtWindow,
                      stableWindows: settlement.stableWindows,
                    },
                    receipt,
                    allowLintFail,
                  },
                  null,
                  2,
                ),
              );
              console.log(JSON.stringify({
                mode: "native-baseline",
                uncapped,
                metrics: receipt.metrics,
                e010: receipt.e010,
              }));
              completed = true;
              return;
            }
          }

          if (off < offWindows && rec.rust_renderer?.stage === "hot_toggle_off") {
            matched.push(rec);
            if (++off === offWindows) {
              offCamera = sampleCamera(rec) ?? settlement.settledCamera;
              initialOffCamera = offCamera;
              await windowOp(active.pid, "screenshot", path.join(output, "renderer-off.png"));
              writeFileSync(
                sidecar,
                cutoverMode ? "ASA_RUST_RENDERER=1\nASA_RUST_RENDERER_CUTOVER=1\n" : "ASA_RUST_RENDERER=1\n",
              );
            }
          }
          if (cutoverTransition && !cutoverActive) {
            // Transition window (e.g. cutover_frames=1, gpu_ms=0 still presenting UE5):
            // wait for the first steady Vulkan cutover window before screenshotting.
            missed = 0;
          } else if ((cutoverMode && cutoverActive) || (!cutoverMode && rec.rust_renderer?.stage === "world_submitted")) {
            missed = 0;
            matched.push(rec);
            if (++on === onWindows) {
              onCamera = sampleCamera(rec);
              await windowOp(
                active.pid,
                "screenshot",
                path.join(output, cutoverMode ? "renderer-cutover-on.png" : "renderer-on.png"),
              );
              writeFileSync(
                sidecar,
                cutoverMode ? "ASA_RUST_RENDERER=0\nASA_RUST_RENDERER_CUTOVER=0\n" : "ASA_RUST_RENDERER=0\n",
              );
            }
          } else if (
            rec.rust_renderer?.enabled
            && ++missed >= (cutoverMode ? ((rec.rust_renderer.discovery_frames ?? 0) > 0 ? 15 : 5) : 3)
          ) {
            throw new Failure(`playable windows without a host submission/cutover: ${JSON.stringify(rec.rust_renderer)}`);
          }
          if (rec.rust_renderer?.stage === "hot_toggle_off" && on >= onWindows) {
            const nativePngPath = path.join(output, "renderer-off.png");
            if (shouldRecaptureOffAfterRollback(offCamera, onCamera, driftLimits)) {
              if (rec.frames < 10 && rollbackAttempts < 2) {
                rollbackAttempts++;
                continue;
              }
              const postOffCamera = sampleCamera(rec);
              const postDrift = validateCameraPoseDrift(postOffCamera, onCamera, driftLimits);
              if (postDrift.passed && postOffCamera) {
                const postOffPath = path.join(output, "renderer-off-post.png");
                await windowOp(active.pid, "screenshot", postOffPath);
                if (existsSync(nativePngPath)) {
                  renameSync(nativePngPath, path.join(output, "renderer-off-pre.png"));
                }
                renameSync(postOffPath, nativePngPath);
                offCamera = postOffCamera;
                offRecapturedAfterRollback = true;
              }
            }
            const cameraDrift = validateCameraPoseDrift(offCamera, onCamera, driftLimits);
            const rustPngs = cutoverMode
              ? [path.join(output, "renderer-cutover-on.png")].filter((f) => existsSync(f))
              : matched.flatMap((window) => {
                  const renderer = window.rust_renderer;
                  if (!renderer?.render_ms || renderer.render_frame === undefined) return [];
                  const file = path.join(output, `renderer-rust-${renderer.render_frame}.png`);
                  return existsSync(file) ? [file] : [];
                });
            const vulkanPngPath = cutoverMode
              ? path.join(output, "renderer-cutover-on.png")
              : (rustPngs[0] ?? path.join(output, "renderer-on.png"));
            const parityLint = runParityLint(parityAuditPath, output, {
              nativePngPath,
              vulkanPngPath,
              baselinePngPath,
            });
            parityLintRan = true;
            writeFileSync(
              path.join(output, "result.json"),
              JSON.stringify(
                {
                  windowChecks,
                  watcherLatencyMs,
                  offCamera,
                  onCamera,
                  ...(offRecapturedAfterRollback ? { initialOffCamera, offRecapturedAfterRollback } : {}),
                  cameraDrift,
                  cameraSettlement: {
                    preSpawnSkipped: settlement.preSpawnSkipped,
                    unsettledSkipped: settlement.unsettledSkipped,
                    settledAtWindow: settlement.settledAtWindow,
                    stableWindows: settlement.stableWindows,
                  },
                  matched,
                  rollback: rec,
                  rustPngs,
                  cutoverMode,
                  allowLintFail,
                  parityLint,
                },
                null,
                2,
              ),
            );
            completed = true;
            if (rustPngs.length === 0) throw new Failure("the live host produced no timed Vulkan frame or PNG");
            assertCameraPoseDriftPassed(cameraDrift);
            assertParityLintPassed(parityLint, allowLintFail);
            // `--save-snapshot`: pair the host-written ARKVKSP2 snapshot with
            // this run's native reference so the offline loop can replay it.
            if (cliSaveSnapshot) {
              if (!existsSync(cliSaveSnapshot)) {
                throw new Failure(`--save-snapshot requested but the Rust host wrote no snapshot at ${cliSaveSnapshot} (${SNAPSHOT_DUMP_ENV} not honoured by this run)`);
              }
              const refPath = copyRendererOffToSnapshotRef(output, cliSaveSnapshot);
              console.log(JSON.stringify({ snapshot: cliSaveSnapshot, snapshotRef: refPath ?? null }));
            }
            return;
          }
        }
        read = lastComplete;
        if (!rescan && !stop.aborted && active.isAlive()) {
          await new Promise<void>((resolve) => {
            const notify = () => { pending.delete(notify); resolve(); };
            pending.add(notify);
          });
        }
        rescan = false;
      }
      if (captureD3d12 && existsSync(d3d12ManifestPath)) {
        const d3d12Capture = await step("batch-translate captured D3D12 DXIL shaders via ark-dxil-vk", () =>
          runDxilVkBatchTranslate({ captureDir: d3d12CaptureDir, spirvOutDir, passFilter, rtReadback }));
        writeFileSync(
          path.join(output, "result.json"),
          JSON.stringify({ mode: "capture-d3d12", windowChecks, watcherLatencyMs, captureCamera: null, d3d12Capture, allowLintFail }, null, 2),
        );
        completed = true;
        assertD3d12CapturePassed(d3d12Capture, allowLintFail);
        return;
      }
      throw new Failure(
        active.isAlive()
          ? (captureD3d12 ? "timed out waiting for D3D12 manifest.json capture flush" : "timed out waiting for TheIsland_WP A/B windows")
          : `client exited ${active.exitCode}`,
      );
    } finally {
      watcher.close();
      captureWatcher?.close();
    }
  } finally {
    await closeClientCleanly();
    for (const proc of processes.reverse()) {
      if (proc.isAlive()) await proc.kill();
      proc.dispose();
    }
    rmSync(artifact, { force: true });
    rmSync(payload, { force: true });
    rmSync(deployedVkPipelineDll, { force: true });
    for (const file of readdirSync(win64)) {
      if (/^asa_client_payload\.active\.\d+\.\d+\.dll$/.test(file)) rmSync(path.join(win64, file));
    }
    if (!completed) {
      // Non-zero exit / timeout / any incomplete run: surface the flight recorder
      // so a blind GPU crash (`exit 3` / `nvlddmkm 153`) is diagnosable offline.
      const crashBreadcrumb = readCrashBreadcrumb(crashBreadcrumbPath);
      const exitCode = client?.exitCode ?? null;
      const timedOut = client ? client.isAlive() : false;
      const diagnosis = formatCrashBreadcrumbDiagnosis(crashBreadcrumb, exitCode);
      console.log(diagnosis);
      try {
        writeFileSync(
          path.join(output, "result.json"),
          JSON.stringify(
            { mode: realShaderCutover ? "real-shader-cutover" : "capture-d3d12", completed, exitCode, timedOut, forcedExit, crashBreadcrumb, crashBreadcrumbDiagnosis: diagnosis, passAllowlist, minVramMb },
            null,
            2,
          ),
        );
      } catch { /* result.json is best-effort on the failure path */ }
    if (!captureD3d12 && !realShaderCutover && !parityLintRan && (existsSync(parityAuditPath) || existsSync(path.join(output, "renderer-off.png")))) {
      runParityLint(parityAuditPath, output, {
        nativePngPath: path.join(output, "renderer-off.png"),
        vulkanPngPath: path.join(output, cutoverMode ? "renderer-cutover-on.png" : "renderer-on.png"),
        baselinePngPath,
      });
    }
    }
    if (client) {
      console.log(JSON.stringify({ exitCode: client.exitCode, forcedExit, versionDllPresent: existsSync(artifact), output }));
      if (completed) {
        await verify("ArkAscended exited cleanly and test VERSION.dll was removed", () =>
          !forcedExit && client?.exitCode === 0 && !existsSync(artifact));
      }
    }
  }
});

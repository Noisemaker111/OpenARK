// prove-renderer shared types & constants (Stage U2.4 untangle of the prove-renderer.ts monolith).
import { copyFileSync, existsSync, mkdirSync } from "node:fs";
import { homedir } from "node:os";
import path from "node:path";
import { isInWorldWindow } from "../../../../asa-render/tools/grind";

export type TelemetryCameraRaw = {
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

export type Window = Parameters<typeof isInWorldWindow>[0] & {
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

export type TelemetryRecord =
  | Window
  | { event: "prof_init"; exe_base?: string; rust_renderer?: Window["rust_renderer"] }
  | { event: string; rust_renderer?: Window["rust_renderer"] };

export type ParityLintDiagnostic = {
  code: string;
  slug: string;
  severity: "Error" | "Warning";
  pillar: string;
  impact_score: number;
  title: string;
};

export type ParityLintResult = {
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

// prove-renderer CLI: flags, artifact resolution, client env wiring, launch plan (Stage U2.4 untangle).
import { existsSync } from "node:fs";
import path from "node:path";
import { Failure } from "../../../../asa-render/lib/run";
import {
  DEFAULT_CLIENT_LOADER_DLL, DEFAULT_PROF_DLL, DEFAULT_STREAM_EXE, REPO_ROOT,
} from "../../../../asa-render/client-seed/launch-mp-thin";
import {
  DEFAULT_PASS_LADDER_SPEC, DEFAULT_SETTLEMENT_STABLE_WINDOWS, DEFAULT_SNAPSHOT_PATH,
  MAX_CAMERA_ROTATION_DRIFT_DEG, MAX_CAMERA_TRANSLATION_DRIFT_CM, MAX_PASS_LADDER_RUNGS,
  MAX_PASS_LADDER_SEQ, SNAPSHOT_DUMP_ENV, snapshotRefPngPath,
  type PassLadderRung, type ProveRendererCliOptions,
} from "./types";

export const PROVE_RENDERER_USAGE = `Usage: bun client/crates/asa-client-prof/prove-renderer.ts <mode> [options]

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
  --seed-save               Seed AsaBenchRenderer from the cached bench save
                            (default: seeded — unseeded fresh-save boot
                            deterministically crashes ~27s in UE 5.8.3
                            CoreUObject GC; explicit alias for the default)
  --fresh-save              Opt out of seeding: ignore the cached seed,
                            recreate the survivor, then re-harvest
  --out <path>              Receipt/ladder JSON output path
  --save-snapshot [path]    Also persist the ARKVKSP2 scene snapshot to <path>
                            (default: ${DEFAULT_SNAPSHOT_PATH}) and copy
                            renderer-off.png beside it as island-ref.png;
                            sets ASA_RENDERER_DUMP_SCENE for the Rust host.
                            Legacy host mode only (--cutover / phase-2).
  --progress-dir <path>     Durable progress-ledger dir for test-image-(N).png
                            archive + progress-history.jsonl (default:
                            %USERPROFILE%\\.cache\\openark\\progress, or
                            OPENARK_PROGRESS_DIR env)
  --dry-run                 Print the resolved launch plan and exit 0 (no DLL pre-checks)
  --plan                    Alias for --dry-run
  --help, -h                Print this usage and exit 0

Other flags: --smoke --allow-lint-fail --max-shadow-passes <n> --pass-filter <s>
  --rt-readback --capture-frame-index <n> --vk-pipeline-dll <path> --baseline-png <path>
  --min-vram-mb <n> --crash-breadcrumb-path <path> --max-camera-drift-cm <n> --max-camera-rot-deg <n>`;

export const BUILD_LIVE_DLLS_HINT = "run: bun tools/openark.ts build-live-dlls";

/**
 * Telemetry window cadence for legacy host proofs (`ASA_PROF_WINDOW_MS`).
 * The prof DLL's 5 s default is a CHOICE other consumers rely on (bench
 * receipts aggregate 5 s windows); prove-renderer reacts per window (spawn
 * clicks, settlement, sidecar flips), so at 5 s a ~10-window proof pays
 * ~50 s of pure cadence. 500 ms keeps the same window COUNT (same proof
 * strength) at 1/10 the wall latency. The runner scales its missed-window
 * failure thresholds by the same 10× to preserve the time-based grace.
 */
export const PROVE_TELEMETRY_WINDOW_MS = 500;
/** Legacy-branch windows per old 5 s window (5000 / {@link PROVE_TELEMETRY_WINDOW_MS}). */
export const PROVE_WINDOWS_PER_LEGACY_WINDOW = 10;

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
export const MIN_STEADY_CUTOVER_FRAMES = 20;

/**
 * CLI options plus Stage P1.3 `--fresh-save`, Stage P1.6 `--seed-save`
 * (kept out of the shared types module). Seeding is the default: `seedSave`
 * defaults to `true` because unseeded fresh-save boot deterministically
 * crashes ~27s in UE 5.8.3 CoreUObject GC; `--seed-save` is the accepted
 * explicit alias for the default and `--fresh-save` opts out cleanly
 * (last of the two flags wins) and sets `freshSave` for back-compat.
 */
export type ProveRendererCliOptionsWithFreshSave = ProveRendererCliOptions & { freshSave: boolean; seedSave: boolean; progressDir?: string };
export type ProveRendererCliOptionsWithSeedSave = ProveRendererCliOptionsWithFreshSave;

export function parseCliArgs(
  argv: string[],
  env: Record<string, string | undefined> = process.env,
): ProveRendererCliOptionsWithFreshSave {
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
  let freshSave = false;
  let seedSave = true;
  let progressDir: string | undefined = env.OPENARK_PROGRESS_DIR?.trim() || undefined;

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
    } else if (arg === "--progress-dir") { progressDir = takeValue("--progress-dir", i); i++; }
    else if (arg.startsWith("--progress-dir=")) {
      const v = arg.slice("--progress-dir=".length);
      if (!v.trim()) throw new Failure("--progress-dir requires a non-empty path");
      progressDir = v;
    } else if (arg === "--native-baseline") nativeBaseline = true;
    else if (arg === "--uncapped") uncapped = true;
    else if (arg === "--seed-save") { seedSave = true; freshSave = false; }
    else if (arg === "--fresh-save") { freshSave = true; seedSave = false; }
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
    freshSave,
    seedSave,
    progressDir: progressDir ? path.resolve(progressDir) : undefined,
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
    // Fast telemetry cadence for this proof only (parent override wins): every
    // runner reaction (menu clicks, settlement, sidecar flips, rollback) is
    // per-window, so 5 s windows were ~50 s of the measured 172 s run.
    ...(parentEnv.ASA_PROF_WINDOW_MS?.trim() ? {} : { ASA_PROF_WINDOW_MS: String(PROVE_TELEMETRY_WINDOW_MS) }),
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
    freshSave: (cli as ProveRendererCliOptionsWithFreshSave).freshSave ?? false,
    seedSave: (cli as ProveRendererCliOptionsWithFreshSave).seedSave ?? true,
    progressDir: (cli as ProveRendererCliOptionsWithFreshSave).progressDir ?? null,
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

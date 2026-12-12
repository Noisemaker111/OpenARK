// prove-renderer receipts: bench receipt, real-shader cutover summary, pixel-lint gate (Stage U2.4 untangle).
import { existsSync, mkdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { Failure } from "../../../../asa-render/lib/run";
import { REPO_ROOT } from "../../../../asa-render/client-seed/launch-mp-thin";
import { formatCrashBreadcrumbDiagnosis, parseCrashBreadcrumb } from "./breadcrumb";
import { resolveRenderLintCommand } from "./lint";
import type {
  BenchReceipt, BenchReceiptE010, BenchReceiptMetrics, BenchTelemetryWindow, CrashBreadcrumb,
  ParityLintOptions, ParityLintResult, ParityLintSummary, RealShaderCutoverSummary, RealShaderCutoverTelemetry,
  RealShaderPassReceipt, RealShaderPassReceiptsFile, Window,
} from "./types";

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

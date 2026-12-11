// prove-renderer lint: shadow pass pairs, steady-cutover gates, parity lint runner (Stage U2.4 untangle).
import { existsSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { Failure } from "../../../../lib/run";
import { REPO_ROOT } from "../../../../client-seed/launch-mp-thin";
import { MIN_STEADY_CUTOVER_FRAMES } from "./cli";
import type {
  ParityLintOptions, ParityLintResult, ParityLintSummary, ShadowPassPair, Window,
} from "./types";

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

export function resolveRenderLintCommand(): string[] {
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

export function runParityLint(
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

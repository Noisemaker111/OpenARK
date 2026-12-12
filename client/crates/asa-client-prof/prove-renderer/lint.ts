// prove-renderer lint: shadow pass pairs, steady-cutover gates, parity lint runner (Stage U2.4 untangle).
import { existsSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { Failure } from "../../../../asa-render/lib/run";
import { REPO_ROOT } from "../../../../asa-render/client-seed/launch-mp-thin";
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
  // REPO_ROOT here is `asa-render/` (anchored in asa-render/client-seed/launch-mp-thin),
  // so the `proof/` workspace (Slice 2e) is one level up from it.
  const proofRoot = path.join(REPO_ROOT, "..", "proof");
  const candidates = [
    path.join(proofRoot, "target", "release", "ark-render-lint.exe"),
    path.join(proofRoot, "target", "fast", "ark-render-lint.exe"),
    path.join(proofRoot, "target", "debug", "ark-render-lint.exe"),
    path.join(proofRoot, "target", "release", "ark-render-lint"),
    path.join(proofRoot, "target", "fast", "ark-render-lint"),
    path.join(proofRoot, "target", "debug", "ark-render-lint"),
    path.join(REPO_ROOT, "target", "release", "ark-render-lint.exe"),
    path.join(REPO_ROOT, "target", "debug", "ark-render-lint.exe"),
    path.join(REPO_ROOT, "target", "release", "ark-render-lint"),
    path.join(REPO_ROOT, "target", "debug", "ark-render-lint"),
  ];
  for (const bin of candidates) {
    if (existsSync(bin)) return [bin];
  }
  return ["cargo", "run", "--quiet", "--manifest-path", path.join(proofRoot, "Cargo.toml"), "-p", "ark-render-lint", "--"];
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

type LintDiagnosticWithFix = {
  fix?: string;
  how_to_do_that?: string;
  how_to_do?: string;
  remedy?: string;
  action?: string;
};

/**
 * Render the human lint view from the single `--json` report (no second
 * `ark-render-lint` spawn): diagnostics first, then any
 * `Fix these:` / `How to do that:` action items present in the JSON
 * (top-level `action_plan`/`fix_these`/`how_to_do_that` or per-diagnostic
 * `fix`/`how_to_do_that` fields), then `pixel_diff` and the pillar summary.
 * A clean report renders `ALL GATES PASS` with no fix block.
 */
export function formatParityLintHuman(
  parsed: ParityLintResult & { diagnostics: Array<ParityLintResult["diagnostics"][number] & LintDiagnosticWithFix> },
): string {
  const raw = parsed as unknown as Record<string, unknown>;
  const lines: string[] = [];

  const fixItems: string[] = [];
  const howItems: string[] = [];
  const asStrings = (value: unknown): string[] =>
    Array.isArray(value) ? value.filter((v): v is string => typeof v === "string" && v.length > 0) : [];
  const pushActionPlan = (value: unknown) => {
    if (typeof value === "string" && value.trim().length > 0) {
      let section: string[] = fixItems;
      for (const line of value.split(/\r?\n/)) {
        const trimmed = line.trim();
        if (!trimmed) continue;
        if (trimmed === "Fix these:") { section = fixItems; continue; }
        if (trimmed === "How to do that:") { section = howItems; continue; }
        section.push(trimmed.replace(/^\d+\.\s*/, ""));
      }
      return;
    }
    if (value && typeof value === "object") {
      const obj = value as Record<string, unknown>;
      fixItems.push(...asStrings(obj.fix_these), ...asStrings(obj.fixes), ...asStrings(obj.fix));
      howItems.push(...asStrings(obj.how_to_do_that), ...asStrings(obj.how_to), ...asStrings(obj.steps));
    }
  };
  pushActionPlan(raw.action_plan);
  pushActionPlan(raw.actionPlan);
  fixItems.push(...asStrings(raw.fix_these));
  howItems.push(...asStrings(raw.how_to_do_that));
  for (const d of parsed.diagnostics) {
    const fix = d.fix ?? d.remedy ?? d.action;
    if (fix) fixItems.push(`[${d.code}] ${d.title} — ${fix}`);
    const how = d.how_to_do_that ?? d.how_to;
    if (how) howItems.push(how);
  }
  if (fixItems.length > 0 || howItems.length > 0) {
    if (fixItems.length > 0) {
      lines.push("Fix these:", ...fixItems.map((item, i) => `${i + 1}. ${item}`), "");
    }
    if (howItems.length > 0) {
      lines.push("How to do that:", ...howItems.map((item, i) => `${i + 1}. ${item}`), "");
    }
  }

  for (const d of parsed.diagnostics) {
    lines.push(`${d.severity === "Error" ? "error" : "warning"}[${d.code}]: ${d.title} (${d.pillar})`);
  }
  const wf = parsed.pixel_diff?.whole_frame;
  if (wf) {
    lines.push(
      `pixel_diff: ${parsed.pixel_diff!.failing_tile_count} failing tile(s), dE mean ${wf.delta_e_mean.toFixed(2)} / p95 ${wf.delta_e_p95.toFixed(2)} / max ${wf.delta_e_max.toFixed(2)}, SSIM ${wf.ssim.toFixed(3)}`,
    );
  }
  for (const p of parsed.pillar_summary) {
    lines.push(`pillar ${p.pillar}: ${p.errors} error(s), ${p.warnings} warning(s) [${p.status}]`);
  }
  if (parsed.error_count === 0 && parsed.diagnostics.length === 0) {
    lines.unshift("ALL GATES PASS");
  }
  return lines.filter((line, i) => line.length > 0 || (i > 0 && lines[i - 1]!.length > 0)).join("\n").trimEnd();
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

  // Print the E001-E010 diagnostics + pixel diff + pillar summary rendered
  // from the JSON we already have. The old code spawned ark-render-lint a
  // SECOND time just for this human text (~0.5 s per proof, re-decoding both
  // 1080p PNGs); one spawn now serves both the machine and human views.
  const humanText = formatParityLintHuman(parsed);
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

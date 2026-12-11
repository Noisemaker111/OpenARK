// audit-shader-corpus.ts — Run `ark-dxil-vk translate` over a captured DXIL
// corpus (default: the real UE 5.8.3 island capture) and reduce its batch
// summary JSON to a data-driven histogram: stages, shader models, descriptor
// kinds / sets, push constants, and grouped translation errors. The SPIR-V
// scratch dir is deleted afterwards; only the audit JSON (written
// atomically) remains.

import { spawnSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_CAPTURE_DIR =
  "C:\\Users\\Jk101\\Projects\\OpenARK\\asa-render\\.runs\\renderer\\island-M29Qkq\\d3d12-capture";
export const DEFAULT_OUT = path.join(
  os.tmpdir(),
  "opencode",
  "ue5-shader-corpus-audit.json",
);

export interface BoundResourceLike {
  vk_descriptor?: string | null;
  vk_set?: number | null;
  vk_binding?: number | null;
  class?: string | null;
  kind?: string | null;
  is_bindless_heap?: boolean | null;
  [key: string]: unknown;
}

export interface ShaderEntryLike {
  input_path?: string | null;
  stage?: string | null;
  shader_model?: string | null;
  push_constant_words?: number | null;
  bindings?: BoundResourceLike[] | null;
  status?: string | null;
  error?: string | null;
  sha256?: string | null;
  [key: string]: unknown;
}

export interface BatchSummaryLike {
  backend?: string | null;
  dxil_spirv_version?: string | null;
  binding_model?: unknown;
  validate_requested?: boolean | null;
  total?: number | null;
  translated?: number | null;
  failed?: number | null;
  validation_failed?: number | null;
  by_stage?: Record<string, number> | null;
  by_shader_model?: Record<string, number> | null;
  shaders?: ShaderEntryLike[] | null;
  [key: string]: unknown;
}

export interface CorpusAudit {
  backend: string | null;
  dxil_spirv_version: string | null;
  binding_model: string | null;
  validate_requested: boolean;
  total_shaders: number;
  translated_ok: number;
  failed: number;
  validation_failed: number;
  unique_sha256: number;
  by_stage: Record<string, number>;
  by_shader_model: Record<string, number>;
  by_status: Record<string, number>;
  descriptor_kind_counts: Record<string, number>;
  /** Binding (descriptor) instances per vk_set. */
  descriptor_set_binding_counts: Record<string, number>;
  /** Distinct shaders using each vk_set. */
  descriptor_set_shader_counts: Record<string, number>;
  descriptor_sets_seen: number[];
  max_descriptor_set: number | null;
  /** Shaders grouped by their largest vk_set; "(none)" = no bindings. */
  max_descriptor_set_histogram: Record<string, number>;
  shaders_using_set_ge_8: number;
  sets_ge_8_seen: number[];
  bindless_heap_bindings: number;
  resource_class_counts: Record<string, number>;
  resource_kind_counts: Record<string, number>;
  push_constant_words_histogram: Record<string, number>;
  max_push_constant_words: number | null;
  shaders_with_push_constants: number;
  unhandled_or_error_reasons: Record<string, number>;
}

export interface AuditOptions {
  captureDir: string;
  outPath: string;
  exePath?: string;
  bindless?: boolean;
  texelBuffers?: boolean;
  validate?: boolean;
  keepSpv?: boolean;
}

function sortedRecord(counts: Map<string, number>): Record<string, number> {
  const out: Record<string, number> = {};
  for (const key of [...counts.keys()].sort()) out[key] = counts.get(key) ?? 0;
  return out;
}

function bump(counts: Map<string, number>, key: string, by = 1): void {
  counts.set(key, (counts.get(key) ?? 0) + by);
}

/** Pure reduction of one `ark-dxil-vk translate` batch summary to the audit histogram. */
export function aggregateCorpus(summary: BatchSummaryLike): CorpusAudit {
  const shaders = summary.shaders ?? [];
  const byStage = new Map<string, number>();
  const byModel = new Map<string, number>();
  const byStatus = new Map<string, number>();
  const kindCounts = new Map<string, number>();
  const classCounts = new Map<string, number>();
  const resourceKindCounts = new Map<string, number>();
  const setBindingCounts = new Map<string, number>();
  const setShaderCounts = new Map<string, number>();
  const maxSetHistogram = new Map<string, number>();
  const pushHistogram = new Map<string, number>();
  const errors = new Map<string, number>();
  const shas = new Set<string>();

  let translatedOk = 0;
  let validationFailed = 0;
  let globalMaxSet: number | null = null;
  let maxPush: number | null = null;
  let shadersWithPush = 0;
  let shadersUsingGe8 = 0;
  let bindlessHeap = 0;

  for (const shader of shaders) {
    const status = shader.status ?? "unknown";
    bump(byStatus, status);
    if (status === "ok") translatedOk += 1;
    if (status === "validation_failed") validationFailed += 1;
    if (shader.stage) bump(byStage, shader.stage);
    if (shader.shader_model) bump(byModel, shader.shader_model);
    if (shader.sha256) shas.add(shader.sha256);
    if (shader.error) bump(errors, shader.error);

    if (
      typeof shader.push_constant_words === "number" &&
      shader.push_constant_words > 0
    ) {
      shadersWithPush += 1;
      bump(pushHistogram, String(shader.push_constant_words));
      maxPush =
        maxPush === null
          ? shader.push_constant_words
          : Math.max(maxPush, shader.push_constant_words);
    }

    const bindings = shader.bindings ?? [];
    if (bindings.length === 0) {
      bump(maxSetHistogram, "(none)");
      continue;
    }
    const setsInShader = new Set<number>();
    let maxSet: number | null = null;
    for (const b of bindings) {
      bump(kindCounts, b.vk_descriptor ?? "unknown");
      if (b.class) bump(classCounts, b.class);
      if (b.kind) bump(resourceKindCounts, b.kind);
      if (b.is_bindless_heap) bindlessHeap += 1;
      if (typeof b.vk_set === "number") {
        bump(setBindingCounts, String(b.vk_set));
        setsInShader.add(b.vk_set);
        maxSet = maxSet === null ? b.vk_set : Math.max(maxSet, b.vk_set);
        globalMaxSet =
          globalMaxSet === null ? b.vk_set : Math.max(globalMaxSet, b.vk_set);
      }
    }
    for (const set of setsInShader) bump(setShaderCounts, String(set));
    if ([...setsInShader].some((s) => s >= 8)) shadersUsingGe8 += 1;
    bump(maxSetHistogram, maxSet === null ? "(none)" : String(maxSet));
  }

  const setsSeen = [...setShaderCounts.keys()]
    .map(Number)
    .filter(Number.isFinite)
    .sort((a, b) => a - b);

  return {
    backend: summary.backend ?? null,
    dxil_spirv_version: summary.dxil_spirv_version ?? null,
    binding_model:
      summary.binding_model == null ? null : String(summary.binding_model),
    validate_requested: summary.validate_requested ?? false,
    total_shaders: summary.total ?? shaders.length,
    translated_ok: translatedOk,
    // Rust `failed` excludes validation failures (counted separately above).
    failed: summary.failed ?? shaders.length - translatedOk,
    validation_failed: summary.validation_failed ?? validationFailed,
    unique_sha256: shas.size,
    by_stage: sortedRecord(byStage),
    by_shader_model: sortedRecord(byModel),
    by_status: sortedRecord(byStatus),
    descriptor_kind_counts: sortedRecord(kindCounts),
    descriptor_set_binding_counts: sortedRecord(setBindingCounts),
    descriptor_set_shader_counts: sortedRecord(setShaderCounts),
    descriptor_sets_seen: setsSeen,
    max_descriptor_set: globalMaxSet,
    max_descriptor_set_histogram: sortedRecord(maxSetHistogram),
    shaders_using_set_ge_8: shadersUsingGe8,
    sets_ge_8_seen: setsSeen.filter((s) => s >= 8),
    bindless_heap_bindings: bindlessHeap,
    resource_class_counts: sortedRecord(classCounts),
    resource_kind_counts: sortedRecord(resourceKindCounts),
    push_constant_words_histogram: sortedRecord(pushHistogram),
    max_push_constant_words: maxPush,
    shaders_with_push_constants: shadersWithPush,
    unhandled_or_error_reasons: sortedRecord(errors),
  };
}

/** Write `contents` (object serialized as pretty JSON) atomically: tmp file in the same dir, then rename. */
export function writeReportAtomic(outPath: string, report: unknown): void {
  const parent = path.dirname(path.resolve(outPath));
  mkdirSync(parent, { recursive: true });
  const tmp = path.join(
    parent,
    `.${path.basename(outPath)}.${process.pid}.${Date.now()}.tmp`,
  );
  try {
    writeFileSync(tmp, `${JSON.stringify(report, null, 2)}\n`);
    renameSync(tmp, outPath);
  } catch (err) {
    rmSync(tmp, { force: true });
    throw err;
  }
}

export function exeCandidates(): string[] {
  const envExe = process.env.ARK_DXIL_VK_EXE;
  const roots = [
    path.join(REPO_ROOT, "crates", "ark-dxil-vk", "target"),
    path.join(REPO_ROOT, "target"),
  ];
  const out: string[] = [];
  if (envExe) out.push(envExe);
  for (const root of roots) {
    for (const profile of ["fast", "release", "debug"]) {
      out.push(path.join(root, profile, "ark-dxil-vk.exe"));
      out.push(path.join(root, profile, "ark-dxil-vk"));
    }
  }
  return out;
}

export function resolveExe(explicit?: string): string {
  if (explicit) {
    if (!existsSync(explicit)) throw new Error(`--exe not found: ${explicit}`);
    return explicit;
  }
  const found = exeCandidates().find((p) => existsSync(p));
  if (!found) {
    throw new Error(
      `ark-dxil-vk executable not found; tried:\n${exeCandidates().join("\n")}\n` +
        `Build it: cargo build --profile fast --manifest-path asa-render/crates/ark-dxil-vk/Cargo.toml --bin ark-dxil-vk`,
    );
  }
  return found;
}

export function parseArgs(argv: string[]): AuditOptions {
  const opts: AuditOptions = {
    captureDir: DEFAULT_CAPTURE_DIR,
    outPath: DEFAULT_OUT,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!;
    const takeValue = (flag: string): string => {
      const eq = arg.indexOf("=");
      if (eq >= 0) return arg.slice(eq + 1);
      const next = argv[++i];
      if (next === undefined) throw new Error(`${flag} requires a value`);
      return next;
    };
    if (arg === "--capture" || arg.startsWith("--capture="))
      opts.captureDir = takeValue("--capture");
    else if (arg === "--out" || arg.startsWith("--out="))
      opts.outPath = takeValue("--out");
    else if (arg === "--exe" || arg.startsWith("--exe="))
      opts.exePath = takeValue("--exe");
    else if (arg === "--bindless") opts.bindless = true;
    else if (arg === "--texel-buffers") opts.texelBuffers = true;
    else if (arg === "--validate") opts.validate = true;
    else if (arg === "--keep-spv") opts.keepSpv = true;
    else if (arg === "--help" || arg === "-h") {
      console.log(
        "Usage: bun asa-render/tools/audit-shader-corpus.ts [--capture <dir>] [--out <json>] [--exe <ark-dxil-vk.exe>] [--bindless] [--texel-buffers] [--validate] [--keep-spv]",
      );
      process.exit(0);
    } else throw new Error(`unknown flag: ${arg}`);
  }
  return opts;
}

export function runAudit(opts: AuditOptions): CorpusAudit & { capture_dir: string; exe: string } {
  if (!existsSync(opts.captureDir))
    throw new Error(`capture dir not found: ${opts.captureDir}`);
  const exe = resolveExe(opts.exePath);
  const scratch = mkdtempSync(path.join(os.tmpdir(), "ue5-corpus-audit-"));
  const spvDir = path.join(scratch, "spv");
  const summaryPath = path.join(scratch, "summary.json");
  try {
    const args = ["translate", opts.captureDir, "--out", spvDir, "--json-out", summaryPath];
    if (opts.bindless) args.push("--bindless");
    if (opts.texelBuffers) args.push("--texel-buffers");
    if (opts.validate) args.push("--validate");
    // The translator also prints the full batch JSON to stdout; discard it
    // (the --json-out file is authoritative) to avoid buffering ~6,766 entries.
    const res = spawnSync(exe, args, { stdio: ["ignore", "ignore", "inherit"] });
    if (res.error) throw res.error;
    if (!existsSync(summaryPath)) {
      throw new Error(
        `ark-dxil-vk exited ${res.status} without writing ${summaryPath}`,
      );
    }
    const summary = JSON.parse(readFileSync(summaryPath, "utf8")) as BatchSummaryLike;
    const report = {
      capture_dir: opts.captureDir,
      exe,
      ...aggregateCorpus(summary),
    };
    writeReportAtomic(opts.outPath, report);
    return report;
  } finally {
    if (!opts.keepSpv) rmSync(scratch, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  try {
    const opts = parseArgs(process.argv.slice(2));
    const report = runAudit(opts);
    console.log(
      `audit: ${report.translated_ok}/${report.total_shaders} ok, ${report.failed} failed -> ${opts.outPath}`,
    );
  } catch (err) {
    console.error(`audit-shader-corpus: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}

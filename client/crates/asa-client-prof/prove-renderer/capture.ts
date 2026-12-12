// prove-renderer D3D12 capture: manifest filtering, DXIL->SPIR-V batch translation (Stage U2.4 untangle).
import { existsSync, mkdirSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { Failure } from "../../../../asa-render/lib/run";
import { REPO_ROOT } from "../../../../asa-render/client-seed/launch-mp-thin";
import type { D3d12CaptureManifest, D3d12CaptureSummary, DxilVkBatchSummary } from "./types";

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

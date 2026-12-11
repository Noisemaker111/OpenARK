// frame-profiler.ts — Stage 3 · Agent 3.6: sub-0.1 ms whole-game frame profiler.
//
// Reads a preserved prove-renderer run dir (`result.json`, optional
// `parity-audit.json`, optional `client.log`, optional `stage-scorecard.json`)
// and attributes every millisecond / MiB:
//   - CPU: extract / cull / upload / submit / steady_mean / steady_max,
//     engine_gpu_ms (watcher `gpu_ms`: remaining UE5 Slate/D3D12 cost),
//     total_cpu_ms = extract+cull+upload+submit.
//   - GPU: total_gpu_ms (`rust_renderer.render_ms`, falling back to
//     `cutover.gpu_ms`), per-pass Pass 1..6 from `pass_gpu_ms` when Agent 3.3
//     instrumentation is present, else `uninstrumented: true`.
//     `unaccounted_gpu_ms` warns when > 0.3 ms so zero milliseconds hide.
//   - 200+ FPS budget: bottleneck (gpu|cpu|engine), effective_fps,
//     theoretical_fps_ceiling = 1000/bottleneck_ms,
//     ms_over_200fps_floor = bottleneck_ms - 5.0, VRAM vs the 3.7 GB ceiling.
//   - Top-10 triangle offenders: meshes[] ranked by instances*decoded_tris
//     (real parity-audit field is `instance_count`; `drawn_instances` when a
//     future audit emits it wins). Top-10 VRAM offenders: textures[] ranked by
//     decoded_dim w*h*format-bpp (ties broken by usage_count, then name).
//
// Zero-GPU / zero-cargo: pure JSON parsing. Prints a ~20-line summary and
// atomically writes the full profile to `--out` (tmp+rename, never stdout-only).

import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";

export const GPU_FLOOR_MS = 5.0;
export const VRAM_CEILING_GB = 3.7;
export const UNACCOUNTED_WARN_MS = 0.3;

/** Bytes per pixel for every pixel_format in the real stage2-1 parity audit. */
export const TEXTURE_BPP: Record<string, number> = {
  BC1: 0.5, BC3: 1, BC5: 1, BC7: 1, RGBA8: 4, G8: 1,
};
export const DEFAULT_TEXTURE_BPP = 4;

export type PassName = "shadow" | "opaque" | "sky" | "clouds" | "water" | "lighting" | "post_slate";
export const PASS_NAMES: PassName[] = ["shadow", "opaque", "sky", "clouds", "water", "lighting", "post_slate"];
const PASS_KEYS: Record<PassName, string[]> = {
  shadow: ["shadow_ms", "shadow", "pass1_ms", "pass_1_ms"],
  opaque: ["opaque_ms", "opaque", "pass2_ms", "pass_2_ms"],
  sky: ["sky_ms", "sky", "pass3_ms", "pass_3_ms"],
  clouds: ["clouds_ms", "clouds", "pass4_ms", "pass_4_ms"],
  water: ["water_ms", "water", "pass5_ms", "pass_5_ms"],
  lighting: ["lighting_ms", "lighting", "pass6_ms", "pass_6_ms"],
  post_slate: ["post_slate_ms", "post_slate", "post_ms", "slate_ms"],
};

type Rec = Record<string, unknown>;
const rec = (v: unknown): Rec => (v && typeof v === "object" && !Array.isArray(v) ? (v as Rec) : {});
const num = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);
export const round2 = (v: number): number => Math.round(v * 100) / 100;
const round2n = (v: number | null): number | null => (v === null ? null : round2(v));

export interface CpuBreakdown {
  extract_ms: number | null; cull_ms: number | null; upload_ms: number | null; submit_ms: number | null;
  steady_mean_ms: number | null; steady_max_ms: number | null; engine_gpu_ms: number | null; total_cpu_ms: number | null;
}
export interface GpuBreakdown {
  total_gpu_ms: number | null;
  passes_ms: Record<PassName, number | null>;
  uninstrumented: boolean;
  unaccounted_gpu_ms: number | null;
  unaccounted_warning: boolean;
}
export interface BudgetMath {
  bottleneck: "gpu" | "cpu" | "engine";
  bottleneck_ms: number | null;
  effective_fps: number | null;
  theoretical_fps_ceiling: number | null;
  ms_over_200fps_floor: number | null;
  vram_gb: number | null;
  vram_over_ceiling_gb: number | null;
  vram_spill_mb: number | null;
}
export interface MeshOffender {
  rank: number; asset_name: string; drawn_instances: number; decoded_tris: number;
  total_tris: number; pct_of_scene_tris: number;
}
export interface TextureOffender {
  rank: number; texture_name: string; pixel_format: string; width: number; height: number;
  bpp: number; estimated_vram_bytes: number; estimated_vram_mb: number; pct_of_parsed_vram: number; usage_count: number | null;
}
export interface FrameProfile {
  schema_version: 1;
  run_dir: string;
  representative_window: number | null;
  windows_analysed: number;
  cpu: CpuBreakdown;
  gpu: GpuBreakdown;
  budget: BudgetMath;
  mean_ms: number | null;
  top_triangle_offenders: MeshOffender[];
  top_vram_offenders: TextureOffender[];
  totals: { scene_tris: number; parsed_texture_vram_mb: number; mesh_count: number; texture_count: number };
  sources: { has_parity_audit: boolean; has_client_log: boolean; has_stage_scorecard: boolean; pass_gpu_source: string | null };
  warnings: string[];
}

/** Find `pass_gpu_ms` on a window / rust_renderer / cutover / real_shader_cutover / scorecard. */
export function findPassGpuMs(...objs: unknown[]): { raw: Rec; source: string } | null {
  const labels = ["window", "rust_renderer", "cutover", "real_shader_cutover", "stage-scorecard"];
  for (let i = 0; i < objs.length; i++) {
    const o = rec(objs[i]);
    if (o && typeof o.pass_gpu_ms === "object" && o.pass_gpu_ms !== null) {
      return { raw: rec(o.pass_gpu_ms), source: labels[i] ?? `arg${i}` };
    }
  }
  return null;
}

export function parsePassGpuMs(raw: Rec | null, totalGpuMs: number | null): GpuBreakdown["passes_ms"] & { uninstrumented: boolean } {
  const passes = {} as Record<PassName, number | null>;
  for (const name of PASS_NAMES) {
    let v: number | null = null;
    if (raw) for (const k of PASS_KEYS[name]) { v = num(raw[k]); if (v !== null) break; }
    passes[name] = round2n(v);
  }
  void totalGpuMs;
  return { ...passes, uninstrumented: raw === null };
}

export function computeGpuBreakdown(totalGpuMs: number | null, found: { raw: Rec; source: string } | null): GpuBreakdown {
  const parsed = parsePassGpuMs(found?.raw ?? null, totalGpuMs);
  const { uninstrumented, ...passes } = parsed;
  const present = PASS_NAMES.filter((n) => passes[n] !== null);
  const sum = present.reduce((s, n) => s + (passes[n] as number), 0);
  // Uninstrumented: nothing attributed, so the whole GPU time is unaccounted.
  const unaccounted = totalGpuMs === null ? null : round2(totalGpuMs - sum);
  return {
    total_gpu_ms: round2n(totalGpuMs), passes_ms: passes, uninstrumented,
    unaccounted_gpu_ms: unaccounted,
    unaccounted_warning: unaccounted !== null && unaccounted > UNACCOUNTED_WARN_MS,
  };
}

export function computeBudget(cpu: CpuBreakdown, gpu: GpuBreakdown, meanMs: number | null, vramLocalMb: number | null, vramSpillMb: number | null): BudgetMath {
  const candidates: Array<{ bottleneck: BudgetMath["bottleneck"]; ms: number | null }> = [
    { bottleneck: "gpu", ms: gpu.total_gpu_ms },
    { bottleneck: "cpu", ms: cpu.total_cpu_ms },
    { bottleneck: "engine", ms: cpu.engine_gpu_ms },
  ];
  const bottleneck = candidates.reduce((best, c) => ((c.ms ?? -1) > (best.ms ?? -1) ? c : best), candidates[0]);
  const bms = bottleneck.ms;
  const vramGb = vramLocalMb === null ? null : round2(vramLocalMb / 1024);
  return {
    bottleneck: bottleneck.bottleneck,
    bottleneck_ms: bms,
    effective_fps: meanMs !== null && meanMs > 0 ? round2(1000 / meanMs) : bms !== null && bms > 0 ? round2(1000 / bms) : null,
    theoretical_fps_ceiling: bms !== null && bms > 0 ? round2(1000 / bms) : null,
    ms_over_200fps_floor: bms === null ? null : round2(bms - GPU_FLOOR_MS),
    vram_gb: vramGb,
    vram_over_ceiling_gb: vramGb === null ? null : round2(vramGb - VRAM_CEILING_GB),
    vram_spill_mb: round2n(vramSpillMb),
  };
}

/** Representative window: last with render_ms, else last enabled, else last. */
export function selectRepresentativeWindow(matched: unknown[]): Rec | null {
  const wins = matched.map(rec).filter((w) => Object.keys(w).length > 0);
  if (wins.length === 0) return null;
  const withRender = wins.filter((w) => num(rec(w.rust_renderer).render_ms) !== null);
  if (withRender.length) return withRender[withRender.length - 1];
  const enabled = wins.filter((w) => rec(w.rust_renderer).enabled === true);
  if (enabled.length) return enabled[enabled.length - 1];
  return wins[wins.length - 1];
}

export function rankMeshOffenders(meshes: unknown[], topN = 10): { offenders: MeshOffender[]; totalTris: number } {
  const rows = meshes.map(rec).map((m) => {
    const drawn = num(m.drawn_instances) ?? num(m.instance_count) ?? 0;
    const tris = num(m.decoded_tris) ?? 0;
    return { asset_name: String(m.asset_name ?? m.name ?? "?"), drawn_instances: drawn, decoded_tris: tris, total_tris: drawn * tris };
  }).filter((r) => r.total_tris > 0).sort((a, b) => b.total_tris - a.total_tris || a.asset_name.localeCompare(b.asset_name));
  const totalTris = rows.reduce((s, r) => s + r.total_tris, 0);
  return {
    totalTris,
    offenders: rows.slice(0, topN).map((r, i) => ({
      rank: i + 1, ...r, pct_of_scene_tris: totalTris > 0 ? round2((100 * r.total_tris) / totalTris) : 0,
    })),
  };
}

export function rankTextureOffenders(textures: unknown[], topN = 10): { offenders: TextureOffender[]; totalBytes: number } {
  const rows = textures.map(rec).map((t) => {
    const dim = Array.isArray(t.decoded_dim) ? t.decoded_dim : Array.isArray(t.source_dim) ? t.source_dim : [0, 0];
    const w = num(dim[0]) ?? 0, h = num(dim[1]) ?? 0;
    const fmt = String(t.pixel_format ?? "?").toUpperCase();
    const bpp = TEXTURE_BPP[fmt] ?? DEFAULT_TEXTURE_BPP;
    return {
      texture_name: String(t.texture_name ?? t.name ?? "?"), pixel_format: fmt, width: w, height: h, bpp,
      estimated_vram_bytes: w * h * bpp, usage_count: num(t.usage_count),
    };
  }).filter((r) => r.estimated_vram_bytes > 0)
    .sort((a, b) => b.estimated_vram_bytes - a.estimated_vram_bytes || (b.usage_count ?? 0) - (a.usage_count ?? 0) || a.texture_name.localeCompare(b.texture_name));
  const totalBytes = rows.reduce((s, r) => s + r.estimated_vram_bytes, 0);
  return {
    totalBytes,
    offenders: rows.slice(0, topN).map((r, i) => ({
      rank: i + 1, ...r, estimated_vram_mb: round2(r.estimated_vram_bytes / 1048576),
      pct_of_parsed_vram: totalBytes > 0 ? round2((100 * r.estimated_vram_bytes) / totalBytes) : 0,
    })),
  };
}

export interface FrameProfileInputs {
  runDir: string;
  result: unknown;
  parityAudit?: unknown;
  stageScorecard?: unknown;
  hasClientLog?: boolean;
}

export function buildFrameProfile(input: FrameProfileInputs): FrameProfile {
  const result = rec(input.result);
  const matched = Array.isArray(result.matched) ? result.matched : [];
  const win = selectRepresentativeWindow(matched) ?? {};
  const rr = rec(win.rust_renderer);
  const cutover = rec(rr.cutover);
  const rsc = rec(win.real_shader_cutover);

  const extract = num(rr.extract_ms);
  const cull = num(rr.cull_ms) || num(cutover.cull_ms);
  const upload = num(rr.upload_ms);
  const submit = num(rr.submit_ms);
  const totalCpu = extract === null && cull === null && upload === null && submit === null
    ? null : round2((extract ?? 0) + (cull ?? 0) + (upload ?? 0) + (submit ?? 0));
  const cpu: CpuBreakdown = {
    extract_ms: round2n(extract), cull_ms: round2n(cull), upload_ms: round2n(upload), submit_ms: round2n(submit),
    steady_mean_ms: round2n(num(rr.steady_mean_ms)), steady_max_ms: round2n(num(rr.steady_max_ms)),
    engine_gpu_ms: round2n(num(win.gpu_ms)), total_cpu_ms: totalCpu,
  };

  const totalGpu = num(rr.render_ms) ?? num(cutover.gpu_ms) ?? (num(rsc.total_vulkan_gpu_ms) || null) ?? num(win.gpu_ms);
  const found = findPassGpuMs(win, rr, cutover, rsc, input.stageScorecard, result) ??
    (input.stageScorecard ? findPassGpuMs(rec(input.stageScorecard).result, rec(input.stageScorecard).profile) : null);
  const gpu = computeGpuBreakdown(totalGpu, found);

  const meanMs = num(win.mean_ms);
  const budget = computeBudget(cpu, gpu, meanMs, num(win.vram_local_mb), num(win.vram_spill_mb));

  const audit = rec(input.parityAudit);
  const meshes = Array.isArray(audit.meshes) ? audit.meshes : [];
  const textures = Array.isArray(audit.textures) ? audit.textures : [];
  const meshRank = rankMeshOffenders(meshes);
  const texRank = rankTextureOffenders(textures);

  const warnings: string[] = [];
  if (gpu.uninstrumented) warnings.push("pass_gpu_ms absent: per-pass GPU breakdown uninstrumented (Agent 3.3)");
  if (gpu.unaccounted_warning) warnings.push(`unaccounted_gpu_ms=${gpu.unaccounted_gpu_ms} > ${UNACCOUNTED_WARN_MS} ms`);
  if ((budget.ms_over_200fps_floor ?? 0) > 0) warnings.push(`bottleneck ${budget.bottleneck} ${budget.bottleneck_ms} ms is ${budget.ms_over_200fps_floor} ms over the 5.0 ms / 200 FPS floor`);
  if ((budget.vram_over_ceiling_gb ?? 0) > 0) warnings.push(`vram ${budget.vram_gb} GB is ${budget.vram_over_ceiling_gb} GB over the ${VRAM_CEILING_GB} GB ceiling`);

  return {
    schema_version: 1, run_dir: input.runDir,
    representative_window: num(win.win), windows_analysed: matched.length,
    cpu, gpu, budget, mean_ms: round2n(meanMs),
    top_triangle_offenders: meshRank.offenders, top_vram_offenders: texRank.offenders,
    totals: {
      scene_tris: meshRank.totalTris, parsed_texture_vram_mb: round2(texRank.totalBytes / 1048576),
      mesh_count: meshes.length, texture_count: textures.length,
    },
    sources: {
      has_parity_audit: input.parityAudit !== undefined, has_client_log: input.hasClientLog ?? false,
      has_stage_scorecard: input.stageScorecard !== undefined, pass_gpu_source: found?.source ?? null,
    },
    warnings,
  };
}

const fmt = (v: number | null): string => (v === null ? "?" : v.toFixed(2));

/** Crisp ~20-line human summary. */
export function formatFrameProfile(p: FrameProfile): string {
  const passLine = p.gpu.uninstrumented
    ? "gpu passes: UNINSTRUMENTED (no pass_gpu_ms)"
    : `gpu passes: shadow=${fmt(p.gpu.passes_ms.shadow)} opaque=${fmt(p.gpu.passes_ms.opaque)} sky=${fmt(p.gpu.passes_ms.sky)} clouds=${fmt(p.gpu.passes_ms.clouds)} water=${fmt(p.gpu.passes_ms.water)} lighting=${fmt(p.gpu.passes_ms.lighting)} post_slate=${fmt(p.gpu.passes_ms.post_slate)} unaccounted=${fmt(p.gpu.unaccounted_gpu_ms)}${p.gpu.unaccounted_warning ? " WARN>0.3ms" : ""}`;
  const lines = [
    `frame-profiler run=${p.run_dir} window=${p.representative_window ?? "?"} windows=${p.windows_analysed} mean_ms=${fmt(p.mean_ms)} effective_fps=${fmt(p.budget.effective_fps)}`,
    `cpu ms: extract=${fmt(p.cpu.extract_ms)} cull=${fmt(p.cpu.cull_ms)} upload=${fmt(p.cpu.upload_ms)} submit=${fmt(p.cpu.submit_ms)} steady_mean=${fmt(p.cpu.steady_mean_ms)} steady_max=${fmt(p.cpu.steady_max_ms)} total_cpu=${fmt(p.cpu.total_cpu_ms)}`,
    `engine_gpu_ms=${fmt(p.cpu.engine_gpu_ms)} (remaining UE5 Slate/D3D12)  total_gpu_ms=${fmt(p.gpu.total_gpu_ms)} (render_ms)`,
    passLine,
    `budget: bottleneck=${p.budget.bottleneck} ${fmt(p.budget.bottleneck_ms)}ms ceiling_fps=${fmt(p.budget.theoretical_fps_ceiling)} over_200fps_floor=${fmt(p.budget.ms_over_200fps_floor)}ms (floor 5.00ms)`,
    `vram: ${fmt(p.budget.vram_gb)}GB over_ceiling=${fmt(p.budget.vram_over_ceiling_gb)}GB (ceiling 3.70GB) spill=${fmt(p.budget.vram_spill_mb)}MB parsed_textures=${fmt(p.totals.parsed_texture_vram_mb)}MB`,
    `scene triangles (instances*decoded_tris)=${p.totals.scene_tris} across ${p.totals.mesh_count} meshes / ${p.totals.texture_count} textures`,
    "top triangles:",
    ...p.top_triangle_offenders.slice(0, 5).map((m) => `  #${m.rank} ${m.asset_name} ${m.total_tris} tris (${fmt(m.pct_of_scene_tris)}%) inst=${m.drawn_instances} decoded=${m.decoded_tris}`),
    "top vram:",
    ...p.top_vram_offenders.slice(0, 5).map((t) => `  #${t.rank} ${t.texture_name} ${t.pixel_format} ${t.width}x${t.height} ${fmt(t.estimated_vram_mb)}MB (${fmt(t.pct_of_parsed_vram)}%) usage=${t.usage_count ?? "?"}`),
    ...(p.warnings.length ? p.warnings.map((w) => `WARN: ${w}`) : ["warnings: none"]),
  ];
  return lines.join("\n");
}

/** Atomically write JSON: tmp file in the same dir, then rename. */
export function writeProfileAtomic(outPath: string, value: unknown): void {
  const parent = path.dirname(path.resolve(outPath));
  mkdirSync(parent, { recursive: true });
  const tmp = path.join(parent, `.${path.basename(outPath)}.tmp-${process.pid}-${randomUUID()}`);
  try {
    writeFileSync(tmp, `${JSON.stringify(value, null, 2)}\n`, "utf8");
    renameSync(tmp, outPath);
  } catch (err) {
    try { rmSync(tmp, { force: true }); } catch { /* best effort */ }
    throw err;
  }
}

function readJsonIfExists(p: string): unknown {
  return existsSync(p) ? JSON.parse(readFileSync(p, "utf8")) as unknown : undefined;
}

export function loadRunDir(runDir: string): FrameProfileInputs {
  const resultPath = path.join(runDir, "result.json");
  if (!existsSync(resultPath)) throw new Error(`result.json not found in ${runDir}`);
  return {
    runDir,
    result: JSON.parse(readFileSync(resultPath, "utf8")) as unknown,
    parityAudit: readJsonIfExists(path.join(runDir, "parity-audit.json")),
    stageScorecard: readJsonIfExists(path.join(runDir, "stage-scorecard.json")),
    hasClientLog: existsSync(path.join(runDir, "client.log")),
  };
}

export interface FrameProfilerOptions { runDir: string; outPath?: string }

export function parseCliArgs(argv: string[]): FrameProfilerOptions {
  const opts: FrameProfilerOptions = { runDir: "" };
  const take = (flag: string, i: number): string => {
    const v = argv[i + 1];
    if (v === undefined) throw new Error(`${flag} requires a value`);
    return v;
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const eq = arg.includes("=") ? arg.slice(arg.indexOf("=") + 1) : undefined;
    const valueFor = (flag: string): string => { if (eq !== undefined) return eq; const v = take(flag, i); i++; return v; };
    if (arg === "--run-dir" || arg.startsWith("--run-dir=")) opts.runDir = valueFor("--run-dir");
    else if (arg === "--out" || arg.startsWith("--out=")) opts.outPath = valueFor("--out");
    else if (arg === "--help" || arg === "-h") {
      console.log("Usage: bun asa-render/tools/frame-profiler.ts --run-dir <dir> --out <profile.json>");
      process.exit(0);
    } else throw new Error(`unknown flag: ${arg}`);
  }
  if (!opts.runDir) throw new Error("--run-dir <dir> is required");
  return opts;
}

export function runFrameProfiler(opts: FrameProfilerOptions): FrameProfile {
  const profile = buildFrameProfile(loadRunDir(opts.runDir));
  if (opts.outPath) writeProfileAtomic(opts.outPath, profile);
  return profile;
}

if (import.meta.main) {
  try {
    const opts = parseCliArgs(process.argv.slice(2));
    const profile = runFrameProfiler(opts);
    console.log(formatFrameProfile(profile));
    if (opts.outPath) console.log(`profile written: ${opts.outPath}`);
  } catch (err) {
    console.error(`frame-profiler: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(2);
  }
}

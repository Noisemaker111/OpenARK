// perf.ts — Permanent 1-command client perf diff, stage breakdown, VRAM/RAM/streaming audit, hot-leaf RVA resolver (asatool), and $speed anomaly detector.
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";

export interface RvaSample {
  rva: string;
  n: number;
  pct: number;
}

export interface WindowCvars {
  screen_pct?: number;
  ngx_en?: number;
  dlss_en?: number;
  dlss_sup?: boolean;
  dlss_sup_enum?: number;
  dlss_mode_enum?: number;
  fsr_en?: number;
  fsr_fi?: number;
  aa_method?: number;
  hzb?: number;
  cloud_ess?: number;
  cloud_async?: number;
  lumen_refl_async?: number;
  lumen_cull_ug?: number;
  anim_budget?: number;
  mesh_pool_mb?: number;
  tex_pool_mb?: number;
}

export interface WindowEvent {
  event: "window";
  win: number;
  t_sec: number;
  run: string;
  frames: number;
  frame_counter?: number;
  mean_fps: number;
  mean_ms: number;
  p50_ms: number;
  p95_ms: number;
  p99_ms?: number;
  low_1pct_fps: number;
  low_0_1pct_fps?: number;
  max_ms?: number;
  gt_ms: number;
  rt_ms: number;
  rhi_ms: number;
  gpu_ms: number;
  draws?: number;
  prims?: number;
  hitches_25ms: number;
  hitches_50ms: number;
  hitches_100ms: number;
  limiter: string;
  priv_mb?: number;
  ws_mb?: number;
  peak_ws_mb?: number;
  cpu_pct?: number;
  cpu_cores?: number;
  vram_local_mb: number;
  vram_budget_mb: number;
  vram_spill_mb: number;
  dlss_passes?: number;
  ngx_evals?: number;
  tsr_passes?: number;
  mem_patches?: number;
  navmesh_caps?: number;
  samples?: number;
  vucas_reads?: number;
  vucas_bytes?: number;
  vucas_p50_us?: number;
  vucas_p95_us?: number;
  vucas_errors?: number;
  hooks?: {
    installed?: number;
    dlss_lock?: boolean;
    apply_calls?: number;
    res_overrides?: number;
    dlss_blocks?: number;
    cvar_enforces?: number;
  };
  cvars?: WindowCvars;
  top_rvas?: RvaSample[];
  top_leaf?: RvaSample[];
  top_rt_leaf?: RvaSample[];
  top_rhi_leaf?: RvaSample[];
}

export interface ProfInitEvent {
  event: "prof_init";
  run?: string;
  exe_base?: string;
  logical_cpus?: number;
  mem_patches?: number;
  hooks_installed?: number;
  dlss_lock?: boolean;
  vucas_active?: boolean;
  vucas_hooks?: number;
}

export interface StreamProxyStats {
  blocks_served: number;
  cache_hits: number;
  origin_bytes_fetched: number;
  origin_fetches: number;
  raw_bytes_read: number;
  requests: number;
  wire_bytes_sent: number;
  cache: {
    bytes_served_from_cache: number;
    capacity_bytes: number;
    cas_file_bytes: number;
    compactions: number;
    corrupt_rejects: number;
    disk_hits: number;
    evictions: number;
    hits: number;
    misses: number;
    ram_hits: number;
    resident_blocks: number;
    restored_from_disk: number;
    used_bytes: number;
  };
}

export interface LiveStreamSummary {
  url: string;
  reachable: boolean;
  error?: string;
  requests: number;
  rawReadGb: number;
  originFetchedMb: number;
  originMbPerSec: number | null;
  cacheHitPct: number;
  ramHitPct: number;
  diskHitPct: number;
  cacheUsedMb: number;
  cacheCapacityMb: number;
  corruptRejects: number;
  readAmpX: number | null;
}

export interface ResolvedRva {
  rva: string;
  range: string | null;
  sizeBytes: number | null;
  hint: string;
}

export interface AggregatedLeaf {
  rva: string;
  samples: number;
  pct: number;
  resolved?: ResolvedRva;
}

export interface PerfAnomaly {
  code:
    | "THRASH"
    | "VRAM_SPILL"
    | "VRAM_PRESSURE"
    | "TSR_FALLBACK"
    | "HITCHES"
    | "VUCAS_ERRORS"
    | "MEM_PATCHES_OFF"
    | "READ_AMP";
  severity: "crit" | "warn";
  message: string;
}

export interface RunSummary {
  id: string;
  source: "live" | "proof";
  filePath: string;
  mtimeMs: number;
  runName: string;
  totalWindows: number;
  steadyWindows: number;
  steadySpanSec: number;
  totalFrames: number;
  // Frame & Threads
  meanFps: number;
  meanMs: number;
  p50Ms: number;
  p95Ms: number;
  low1PctFps: number;
  gtMs: number;
  rtMs: number;
  rhiMs: number;
  gpuMs: number;
  limiter: string;
  hitches25ms: number;
  hitches50ms: number;
  hitches100ms: number;
  dlssPasses: number;
  tsrPasses: number;
  dlssPct: number | null;
  // VRAM & RAM
  vramLocalMb: number;
  vramBudgetMb: number;
  vramSpillMb: number;
  wsMb: number | null;
  privMb: number | null;
  cpuCores: number | null;
  texPoolMb: number | null;
  meshPoolMb: number | null;
  screenPct: number | null;
  memPatches: number | null;
  hooksInstalled: number | null;
  // Data & Streaming
  vucasReadsTotal: number;
  vucasMbTotal: number;
  vucasReadsPerSec: number;
  vucasMbPerSec: number;
  vucasRecentMbPerSec: number;
  vucasPeakMbPerSec: number;
  vucasP50Us: number;
  vucasP95Us: number;
  vucasErrors: number;
  // Hot CPU leaves
  topLeaf: AggregatedLeaf[];
  topRtLeaf: AggregatedLeaf[];
  topRhiLeaf: AggregatedLeaf[];
  anomalies: PerfAnomaly[];
}

export interface MetricDelta {
  key: string;
  label: string;
  unit: string;
  direction: "higher" | "lower";
  prev: number | null;
  now: number | null;
  diff: number | null;
  pctChange: number | null;
  speedupX: number | null;
  improved: boolean | null;
}

export interface PerfDiff {
  baselineId: string;
  targetId: string;
  metrics: MetricDelta[];
}

export interface PerfReport {
  timestamp: string;
  runs: RunSummary[];
  diff: PerfDiff | null;
  liveStream: LiveStreamSummary | null;
  rvaCache: Record<string, ResolvedRva>;
}

const DEFAULT_REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_PROOF_DIR = path.join(DEFAULT_REPO_ROOT, ".runs", "client-proof");
export const DEFAULT_LIVE_LOG =
  process.env.ASA_CLIENT_PROF_LOG ??
  "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended\\ShooterGame\\Saved\\Logs\\asa_client_prof.jsonl";
export const DEFAULT_STATS_URL = process.env.ASA_STREAM_STATS_URL ?? "http://127.0.0.1:8088/stats";
export const DEFAULT_ASATOOL_EXE = path.join(DEFAULT_REPO_ROOT, "..", "target", "release", "asatool.exe");

/** Binary-verified function labels in ArkAscended.exe (ARK 98.15, UE 5.8.3) to augment asatool bounds/strings. */
export const KNOWN_CLIENT_RVAS: Record<string, string> = {
  "0x04c2772f": "Streamline/Reflex GPU pacing wait",
  "0x0174f796": "FEventWin::Wait (GPU/fence wait)",
  "0x01669310": "FEventWin::Wait (timed/spin wait)",
  "0x04950c56": "FD3D12CommandList::Reset",
  "0x04955a8d": "FD3D12QueryHeap / D3D12Query alloc",
  "0x0499aa2a": "FD3D12ResourceBarrier / state submit",
  "0x04941c90": "FD3D12CommandContext state flush",
  "0x049ebb44": "FD3D12CommandContext / FRDGBuilder",
  "0x038cecd0": "FRDGBuilder::Execute",
  "0x03921480": "FRHIResource / RenderCore lookup",
  "0x03689db5": "FSlate/RenderCore batch flush",
  "0x0427849c": "FSceneRenderer / Shadow-Lumen pass build",
  "0x0646eb40": "AShooterCharacter / ShooterGame tick",
  "0x01940060": "UObject / GC cluster query",
  "0x036d708b": "FSlateApplication::Tick",
  "0x04b43d1f": "GuardedMain",
  "0x02ea7d87": "UGameEngine::Tick",
  "0x0639d360": "UShooterEngine::Tick",
  "0x04b53362": "FEngineLoop::Tick",
  "0x0154c100": "FTaskGraphInterface::ProcessThreadUntilIdle",
  "0x0312c946": "UWorld::Tick",
};

export function normalizeRva(rva: string): string {
  const cleaned = rva.trim().toLowerCase().replace(/^0x/, "");
  if (!/^[0-9a-f]+$/.test(cleaned)) return rva.trim().toLowerCase();
  return "0x" + cleaned.padStart(8, "0");
}

function round(v: number, digits = 2): number {
  const f = 10 ** digits;
  return Math.round(v * f) / f;
}

function mean(vals: number[]): number {
  if (vals.length === 0) return 0;
  return vals.reduce((a, b) => a + b, 0) / vals.length;
}

function median(vals: number[]): number {
  if (vals.length === 0) return 0;
  const s = [...vals].sort((a, b) => a - b);
  const mid = Math.floor(s.length / 2);
  return s.length % 2 === 0 ? (s[mid - 1] + s[mid]) / 2 : s[mid];
}

function optMean(vals: Array<number | undefined>): number | null {
  const valid = vals.filter((v): v is number => typeof v === "number" && Number.isFinite(v));
  return valid.length > 0 ? mean(valid) : null;
}

function modeString(vals: string[]): string {
  if (vals.length === 0) return "Unknown";
  const counts = new Map<string, number>();
  for (const v of vals) counts.set(v, (counts.get(v) ?? 0) + 1);
  let best = vals[0];
  let bestN = -1;
  for (const [k, n] of counts) {
    if (n > bestN) {
      best = k;
      bestN = n;
    }
  }
  return best;
}

/**
 * Parses a JSONL telemetry file and returns the latest session's `prof_init` + `window` events,
 * plus the total elapsed seconds across ALL sessions in the file (so hot-reloads don't skew proxy lifetime origin_MB/s).
 */
export function parseTelemetryJsonl(text: string): {
  init: ProfInitEvent | null;
  windows: WindowEvent[];
  totalFileElapsedSec: number;
} {
  let latestInit: ProfInitEvent | null = null;
  let windows: WindowEvent[] = [];
  let completedSessionsSec = 0;
  let currentSessionMaxSec = 0;

  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || !line.startsWith("{")) continue;
    let obj: Record<string, unknown>;
    try {
      obj = JSON.parse(line) as Record<string, unknown>;
    } catch {
      continue;
    }
    if (obj.event === "prof_init") {
      completedSessionsSec += currentSessionMaxSec;
      currentSessionMaxSec = 0;
      latestInit = obj as unknown as ProfInitEvent;
      windows = [];
    } else if (obj.event === "window" && typeof obj.mean_fps === "number") {
      const w = obj as unknown as WindowEvent;
      if (w.t_sec > currentSessionMaxSec) currentSessionMaxSec = w.t_sec;
      windows.push(w);
    }
  }
  return {
    init: latestInit,
    windows,
    totalFileElapsedSec: round(completedSessionsSec + currentSessionMaxSec, 1),
  };
}

/**
 * Selects steady in-world gameplay windows:
 * - Drops menu/loading windows (`gpu_ms < 5.0` when the run also has real 3D frames `gpu_ms >= 10.0`, or low VRAM `< 72%` peak).
 * - Drops `win === 1` hot-reload / initial-connect spike outliers.
 * - For saved `proof` benchmark files that include menu -> world-load -> spawn-settle ramps, starts after the
 *   last spawn-transition window (`gpu_ms < 5.0` or early `hitches_100ms >= 2`) and trims initial camera-settle
 *   windows whose `gpu_ms` deviates > 8% from the trailing steady plateau.
 */
export function selectSteadyWindows(
  windows: WindowEvent[],
  source: "live" | "proof" = "live",
): WindowEvent[] {
  const valid = windows.filter((w) => w.frames > 0 && Number.isFinite(w.mean_fps) && w.mean_fps > 0);
  if (valid.length <= 2) return valid;

  const maxVram = Math.max(...valid.map((w) => w.vram_local_mb ?? 0));
  const maxGpu = Math.max(...valid.map((w) => w.gpu_ms ?? 0));
  const hasReal3D = maxGpu >= 10.0 && maxVram >= 3500;

  let startIdx = 0;
  if (hasReal3D && source === "proof") {
    // Advance past the last menu/charcreate/load-hitch transition in the first 60% of windows.
    const cutoff = Math.floor(valid.length * 0.65);
    for (let i = 0; i < cutoff; i++) {
      const w = valid[i];
      if (w.gpu_ms < 5.0 || w.vram_local_mb < maxVram * 0.72 || (w.hitches_100ms ?? 0) >= 2) {
        startIdx = i + 1;
      }
    }
  }

  let steady = valid.slice(startIdx).filter((w) => {
    if (hasReal3D && (w.vram_local_mb ?? 0) < maxVram * 0.72) return false;
    if (hasReal3D && w.gpu_ms < 5.0) return false;
    if (w.frames < 15) return false;
    return true;
  });

  // Drop win=1 hot-reload / spawn spike outlier if present.
  if (steady.length >= 3) {
    const medFps = median(steady.slice(1).map((w) => w.mean_fps));
    const first = steady[0];
    if (
      first.win === 1 &&
      ((typeof first.max_ms === "number" && first.max_ms > 150) || first.mean_fps < medFps * 0.68)
    ) {
      steady = steady.slice(1);
    }
  }

  // For proof runs, trim leading post-spawn settle windows before the steady plateau (matches Phase 4A 6-window steady plateau).
  if (source === "proof" && steady.length >= 7) {
    const tailGpuMed = median(steady.slice(-6).map((w) => w.gpu_ms));
    while (steady.length > 6) {
      const head = steady[0];
      const gpuDrift = tailGpuMed > 0 ? Math.abs(head.gpu_ms - tailGpuMed) / tailGpuMed : 0;
      if (gpuDrift > 0.04 || (head.hitches_25ms ?? 0) >= 2 || (head.rt_ms ?? 0) > median(steady.slice(-6).map((w) => w.rt_ms)) * 1.25) {
        steady = steady.slice(1);
      } else {
        break;
      }
    }
  }

  return steady.length > 0 ? steady : valid;
}

export function aggregateLeaves(
  windows: WindowEvent[],
  field: "top_leaf" | "top_rt_leaf" | "top_rhi_leaf",
  limit = 5,
): AggregatedLeaf[] {
  const byRva = new Map<string, number>();
  let totalSamples = 0;

  for (const w of windows) {
    const arr = w[field];
    if (!Array.isArray(arr) || arr.length === 0) continue;
    // Estimate window's denominator from the largest sample entry (n / (pct/100)) or sum of n.
    let winTotal = 0;
    for (const item of arr) {
      if (item.n > 0 && item.pct > 0) {
        const est = item.n / (item.pct / 100);
        if (est > winTotal) winTotal = est;
      }
    }
    if (winTotal === 0) {
      winTotal = arr.reduce((s, x) => s + x.n, 0);
    }
    totalSamples += winTotal;
    for (const item of arr) {
      const key = normalizeRva(item.rva);
      byRva.set(key, (byRva.get(key) ?? 0) + item.n);
    }
  }

  if (byRva.size === 0 || totalSamples <= 0) return [];
  return [...byRva.entries()]
    .sort((a, b) => b[1] - a[1])
    .slice(0, limit)
    .map(([rva, samples]) => ({
      rva,
      samples,
      pct: round((samples / totalSamples) * 100, 1),
    }));
}

export function computeVucasRates(windows: WindowEvent[]): {
  readsTotal: number;
  mbTotal: number;
  readsPerSec: number;
  mbPerSec: number;
  recentMbPerSec: number;
  peakMbPerSec: number;
  p50Us: number;
  p95Us: number;
  errors: number;
} {
  if (windows.length === 0) {
    return {
      readsTotal: 0,
      mbTotal: 0,
      readsPerSec: 0,
      mbPerSec: 0,
      recentMbPerSec: 0,
      peakMbPerSec: 0,
      p50Us: 0,
      p95Us: 0,
      errors: 0,
    };
  }
  const last = windows[windows.length - 1];
  const first = windows[0];
  const readsTotal = last.vucas_reads ?? 0;
  const bytesTotal = last.vucas_bytes ?? 0;
  const mbTotal = bytesTotal / (1024 * 1024);

  let readsPerSec = 0;
  let mbPerSec = 0;
  let peakMbPerSec = 0;
  let recentMbPerSec = 0;

  if (windows.length >= 2) {
    const dt = last.t_sec - first.t_sec;
    if (dt > 0.1) {
      const dReads = Math.max(0, (last.vucas_reads ?? 0) - (first.vucas_reads ?? 0));
      const dBytes = Math.max(0, (last.vucas_bytes ?? 0) - (first.vucas_bytes ?? 0));
      readsPerSec = dReads / dt;
      mbPerSec = dBytes / (1024 * 1024) / dt;
    }

    for (let i = 1; i < windows.length; i++) {
      const stepDt = windows[i].t_sec - windows[i - 1].t_sec;
      if (stepDt > 0.1) {
        const stepMb = Math.max(0, (windows[i].vucas_bytes ?? 0) - (windows[i - 1].vucas_bytes ?? 0)) / (1024 * 1024);
        const rate = stepMb / stepDt;
        if (rate > peakMbPerSec) peakMbPerSec = rate;
      }
    }

    const recentStart = windows[Math.max(0, windows.length - 4)];
    const recentDt = last.t_sec - recentStart.t_sec;
    if (recentDt > 0.1) {
      const recentMb = Math.max(0, (last.vucas_bytes ?? 0) - (recentStart.vucas_bytes ?? 0)) / (1024 * 1024);
      recentMbPerSec = recentMb / recentDt;
    }
  } else if (last.t_sec > 0.1) {
    readsPerSec = readsTotal / last.t_sec;
    mbPerSec = mbTotal / last.t_sec;
    peakMbPerSec = mbPerSec;
    recentMbPerSec = mbPerSec;
  }

  const p50Vals = windows.map((w) => w.vucas_p50_us ?? 0).filter((v) => v > 0);
  const p95Vals = windows.map((w) => w.vucas_p95_us ?? 0).filter((v) => v > 0);
  const errors = Math.max(...windows.map((w) => w.vucas_errors ?? 0));

  return {
    readsTotal,
    mbTotal: round(mbTotal, 1),
    readsPerSec: round(readsPerSec, 1),
    mbPerSec: round(mbPerSec, 1),
    recentMbPerSec: round(recentMbPerSec, 1),
    peakMbPerSec: round(peakMbPerSec, 1),
    p50Us: Math.round(median(p50Vals)),
    p95Us: Math.round(median(p95Vals)),
    errors,
  };
}

export function detectAnomalies(
  summary: Omit<RunSummary, "anomalies">,
  liveStream?: LiveStreamSummary | null,
): PerfAnomaly[] {
  const anomalies: PerfAnomaly[] = [];

  if (summary.vucasMbPerSec > 20 || summary.vucasRecentMbPerSec > 20) {
    anomalies.push({
      code: "THRASH",
      severity: "crit",
      message: `THRASH: vucas_MB/s = ${summary.vucasMbPerSec.toFixed(1)} MB/s steady (recent ${summary.vucasRecentMbPerSec.toFixed(1)}, peak ${summary.vucasPeakMbPerSec.toFixed(1)} MB/s, ${summary.vucasReadsPerSec.toFixed(0)} reads/s > 20 MB/s steady limit)`,
    });
  }

  if (summary.vramSpillMb > 256) {
    const headroom = summary.vramBudgetMb - summary.vramLocalMb;
    const isNearBudget = summary.vramBudgetMb > 0 && headroom < 1024;
    anomalies.push({
      code: "VRAM_SPILL",
      severity: isNearBudget ? "crit" : "warn",
      message: `VRAM_SPILL > 256 MB: ${summary.vramSpillMb.toFixed(1)} MiB NonLocal (local ${summary.vramLocalMb.toFixed(0)} / ${summary.vramBudgetMb.toFixed(0)} MiB budget, headroom ${headroom.toFixed(0)} MiB${isNearBudget ? " — tight!" : " — D3D12 upload heap baseline"})`,
    });
  }

  if (summary.vramBudgetMb > 0 && summary.vramLocalMb / summary.vramBudgetMb > 0.85) {
    anomalies.push({
      code: "VRAM_PRESSURE",
      severity: "warn",
      message: `VRAM_PRESSURE: Local VRAM at ${((summary.vramLocalMb / summary.vramBudgetMb) * 100).toFixed(1)}% of DXGI budget (${summary.vramLocalMb.toFixed(0)} / ${summary.vramBudgetMb.toFixed(0)} MiB)`,
    });
  }

  if (summary.tsrPasses > 0) {
    anomalies.push({
      code: "TSR_FALLBACK",
      severity: summary.dlssPasses === 0 ? "crit" : "warn",
      message: `TSR_FALLBACK > 0: ${summary.tsrPasses} TSR frames vs ${summary.dlssPasses} DLSS frames`,
    });
  }

  if (summary.hitches25ms > 5) {
    anomalies.push({
      code: "HITCHES",
      severity: summary.hitches50ms > 0 || summary.hitches25ms > 30 ? "crit" : "warn",
      message: `HITCHES > 5: ${summary.hitches25ms} (>25ms), ${summary.hitches50ms} (>50ms), ${summary.hitches100ms} (>100ms) across ${summary.steadyWindows} steady windows`,
    });
  }

  if (summary.vucasErrors > 0) {
    anomalies.push({
      code: "VUCAS_ERRORS",
      severity: "crit",
      message: `VUCAS_ERRORS > 0: ${summary.vucasErrors} virtual .ucas read errors`,
    });
  }

  if (summary.hooksInstalled && summary.hooksInstalled > 0 && summary.memPatches === 0) {
    anomalies.push({
      code: "MEM_PATCHES_OFF",
      severity: "warn",
      message: `MEM_PATCHES_OFF: mem_patches=0 despite hooks_installed=${summary.hooksInstalled} (boot-time Phase 4A -457 MB RAM patches not active on hot-reload)`,
    });
  }

  if (liveStream && liveStream.reachable && liveStream.readAmpX !== null && liveStream.readAmpX > 5.0) {
    anomalies.push({
      code: "READ_AMP",
      severity: "crit",
      message: `READ_AMP: proxy served ${liveStream.rawReadGb.toFixed(2)} GB raw reads from ${liveStream.cacheUsedMb.toFixed(0)} MB CAS (${liveStream.readAmpX.toFixed(1)}× re-read amplification; origin only ${liveStream.originFetchedMb.toFixed(1)} MB)`,
    });
  }

  return anomalies;
}

export function summarizeRun(
  id: string,
  source: "live" | "proof",
  filePath: string,
  mtimeMs: number,
  text: string,
  liveStream?: LiveStreamSummary | null,
): RunSummary | null {
  const { init, windows } = parseTelemetryJsonl(text);
  if (windows.length === 0) return null;

  const steady = selectSteadyWindows(windows, source);
  const totalFrames = steady.reduce((s, w) => s + w.frames, 0);
  const steadySpanSec =
    steady.length >= 2
      ? round(steady[steady.length - 1].t_sec - steady[0].t_sec + 5.0, 1)
      : round(steady[0].t_sec, 1);

  const dlssPasses = steady.reduce((s, w) => s + (w.dlss_passes ?? 0), 0);
  const tsrPasses = steady.reduce((s, w) => s + (w.tsr_passes ?? 0), 0);
  const totalUpscale = dlssPasses + tsrPasses;

  const last = steady[steady.length - 1];
  const vucas = computeVucasRates(steady);

  const base: Omit<RunSummary, "anomalies"> = {
    id,
    source,
    filePath,
    mtimeMs,
    runName: last.run || init?.run || id,
    totalWindows: windows.length,
    steadyWindows: steady.length,
    steadySpanSec,
    totalFrames,
    meanFps: round(mean(steady.map((w) => w.mean_fps)), 2),
    meanMs: round(mean(steady.map((w) => w.mean_ms)), 2),
    p50Ms: round(mean(steady.map((w) => w.p50_ms)), 2),
    p95Ms: round(mean(steady.map((w) => w.p95_ms)), 2),
    low1PctFps: round(mean(steady.map((w) => w.low_1pct_fps)), 2),
    gtMs: round(mean(steady.map((w) => w.gt_ms)), 2),
    rtMs: round(mean(steady.map((w) => w.rt_ms)), 2),
    rhiMs: round(mean(steady.map((w) => w.rhi_ms)), 2),
    gpuMs: round(mean(steady.map((w) => w.gpu_ms)), 2),
    limiter: modeString(steady.map((w) => w.limiter || "Unknown")),
    hitches25ms: steady.reduce((s, w) => s + (w.hitches_25ms ?? 0), 0),
    hitches50ms: steady.reduce((s, w) => s + (w.hitches_50ms ?? 0), 0),
    hitches100ms: steady.reduce((s, w) => s + (w.hitches_100ms ?? 0), 0),
    dlssPasses,
    tsrPasses,
    dlssPct: totalUpscale > 0 ? round((dlssPasses / totalUpscale) * 100, 1) : null,
    vramLocalMb: round(mean(steady.map((w) => w.vram_local_mb)), 1),
    vramBudgetMb: round(mean(steady.map((w) => w.vram_budget_mb)), 1),
    vramSpillMb: round(mean(steady.map((w) => w.vram_spill_mb)), 1),
    wsMb: optMean(steady.map((w) => w.ws_mb)) !== null ? round(optMean(steady.map((w) => w.ws_mb))!, 1) : null,
    privMb: optMean(steady.map((w) => w.priv_mb)) !== null ? round(optMean(steady.map((w) => w.priv_mb))!, 1) : null,
    cpuCores:
      optMean(steady.map((w) => w.cpu_cores)) !== null ? round(optMean(steady.map((w) => w.cpu_cores))!, 2) : null,
    texPoolMb: typeof last.cvars?.tex_pool_mb === "number" ? last.cvars.tex_pool_mb : null,
    meshPoolMb: typeof last.cvars?.mesh_pool_mb === "number" ? last.cvars.mesh_pool_mb : null,
    screenPct: typeof last.cvars?.screen_pct === "number" ? round(last.cvars.screen_pct, 1) : null,
    memPatches:
      typeof last.mem_patches === "number"
        ? last.mem_patches
        : typeof init?.mem_patches === "number"
          ? init.mem_patches
          : null,
    hooksInstalled:
      typeof last.hooks?.installed === "number"
        ? last.hooks.installed
        : typeof init?.hooks_installed === "number"
          ? init.hooks_installed
          : null,
    vucasReadsTotal: vucas.readsTotal,
    vucasMbTotal: vucas.mbTotal,
    vucasReadsPerSec: vucas.readsPerSec,
    vucasMbPerSec: vucas.mbPerSec,
    vucasRecentMbPerSec: vucas.recentMbPerSec,
    vucasPeakMbPerSec: vucas.peakMbPerSec,
    vucasP50Us: vucas.p50Us,
    vucasP95Us: vucas.p95Us,
    vucasErrors: vucas.errors,
    topLeaf: aggregateLeaves(steady, "top_leaf", 5),
    topRtLeaf: aggregateLeaves(steady, "top_rt_leaf", 5),
    topRhiLeaf: aggregateLeaves(steady, "top_rhi_leaf", 5),
  };

  return {
    ...base,
    anomalies: detectAnomalies(base, source === "live" ? liveStream : null),
  };
}

export function parseStreamProxyStats(
  raw: StreamProxyStats,
  url: string,
  elapsedSec?: number | null,
): LiveStreamSummary {
  const hits = raw.cache?.hits ?? raw.cache_hits ?? 0;
  const misses = raw.cache?.misses ?? 0;
  const totalLookups = hits + misses;
  const ramHits = raw.cache?.ram_hits ?? 0;
  const diskHits = raw.cache?.disk_hits ?? 0;
  const usedBytes = raw.cache?.used_bytes ?? 0;
  const capBytes = raw.cache?.capacity_bytes ?? 0;
  const originMb = raw.origin_bytes_fetched / (1024 * 1024);
  const rawReadGb = raw.raw_bytes_read / (1024 * 1024 * 1024);

  return {
    url,
    reachable: true,
    requests: raw.requests,
    rawReadGb: round(rawReadGb, 2),
    originFetchedMb: round(originMb, 1),
    originMbPerSec: elapsedSec && elapsedSec > 1 ? round(originMb / elapsedSec, 2) : null,
    cacheHitPct: totalLookups > 0 ? round((hits / totalLookups) * 100, 2) : 0,
    ramHitPct: totalLookups > 0 ? round((ramHits / totalLookups) * 100, 1) : 0,
    diskHitPct: totalLookups > 0 ? round((diskHits / totalLookups) * 100, 1) : 0,
    cacheUsedMb: round(usedBytes / (1024 * 1024), 1),
    cacheCapacityMb: round(capBytes / (1024 * 1024), 1),
    corruptRejects: raw.cache?.corrupt_rejects ?? 0,
    readAmpX: usedBytes > 0 ? round(raw.raw_bytes_read / usedBytes, 1) : null,
  };
}

export async function fetchLiveStreamStats(
  url: string,
  elapsedSec?: number | null,
): Promise<LiveStreamSummary> {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 1500);
  try {
    const res = await fetch(url, { signal: ctrl.signal });
    if (!res.ok) {
      return {
        url,
        reachable: false,
        error: `HTTP ${res.status}`,
        requests: 0,
        rawReadGb: 0,
        originFetchedMb: 0,
        originMbPerSec: null,
        cacheHitPct: 0,
        ramHitPct: 0,
        diskHitPct: 0,
        cacheUsedMb: 0,
        cacheCapacityMb: 0,
        corruptRejects: 0,
        readAmpX: null,
      };
    }
    const json = (await res.json()) as StreamProxyStats;
    return parseStreamProxyStats(json, url, elapsedSec);
  } catch (e) {
    return {
      url,
      reachable: false,
      error: e instanceof Error ? e.message : String(e),
      requests: 0,
      rawReadGb: 0,
      originFetchedMb: 0,
      originMbPerSec: null,
      cacheHitPct: 0,
      ramHitPct: 0,
      diskHitPct: 0,
      cacheUsedMb: 0,
      cacheCapacityMb: 0,
      corruptRejects: 0,
      readAmpX: null,
    };
  } finally {
    clearTimeout(timer);
  }
}

export function parseAsatoolFnOutput(rva: string, output: string): ResolvedRva {
  const norm = normalizeRva(rva);
  // Example header: === FN 0x04950C56 [0x04950C56..0x04950D14] size=190B (offset +0x0, 0.3 ms) ===
  const headerMatch = output.match(/\[(0x[0-9A-Fa-f]+\.\.0x[0-9A-Fa-f]+)\]\s+size=(\d+)B/);
  const range = headerMatch ? headerMatch[1] : null;
  const sizeBytes = headerMatch ? Number(headerMatch[2]) : null;

  // Grab first interesting string from strings or callee hints if any.
  const stringHints: string[] = [];
  for (const line of output.split(/\r?\n/)) {
    const m = line.match(/"([^"]{4,90})"/);
    if (m) {
      const cleaned = m[1].replace(/^C:\\j\\workspace\\RelA\\Engine\\Source\\Runtime\\/, "");
      if (!stringHints.includes(cleaned)) stringHints.push(cleaned);
      if (stringHints.length >= 2) break;
    }
  }

  const known = KNOWN_CLIENT_RVAS[norm];
  let hint = known ?? "";
  if (!hint && stringHints.length > 0) {
    hint = stringHints.join(" | ");
  } else if (hint && stringHints.length > 0 && !hint.includes(stringHints[0])) {
    hint = `${hint} (${stringHints[0]})`;
  }
  if (!hint) {
    const callsMatch = output.match(/calls\s+\((\d+)\):/);
    const callersMatch = output.match(/callers\s+\((\d+)\):/);
    const c = callsMatch ? callsMatch[1] : "?";
    const r = callersMatch ? callersMatch[1] : "?";
    hint = `fn calls=${c} callers=${r}`;
  }

  return { rva: norm, range, sizeBytes, hint };
}

export function resolveRvasViaAsatool(
  rvas: string[],
  asatoolExe = DEFAULT_ASATOOL_EXE,
): Record<string, ResolvedRva> {
  const unique = [...new Set(rvas.map(normalizeRva))];
  const out: Record<string, ResolvedRva> = {};
  const hasExe = existsSync(asatoolExe);

  for (const rva of unique) {
    if (!hasExe) {
      out[rva] = {
        rva,
        range: null,
        sizeBytes: null,
        hint: KNOWN_CLIENT_RVAS[rva] ?? "(asatool.exe missing)",
      };
      continue;
    }
    try {
      const proc = Bun.spawnSync([asatoolExe, "fn", "client", rva], {
        stdout: "pipe",
        stderr: "pipe",
      });
      const text = new TextDecoder().decode(proc.stdout);
      out[rva] = parseAsatoolFnOutput(rva, text);
    } catch {
      out[rva] = {
        rva,
        range: null,
        sizeBytes: null,
        hint: KNOWN_CLIENT_RVAS[rva] ?? "(asatool error)",
      };
    }
  }
  return out;
}

export function computeDiff(baseline: RunSummary, target: RunSummary): PerfDiff {
  const specs: Array<{
    key: string;
    label: string;
    unit: string;
    direction: "higher" | "lower";
    get: (r: RunSummary) => number | null;
  }> = [
    { key: "meanFps", label: "Mean FPS", unit: "FPS", direction: "higher", get: (r) => r.meanFps },
    { key: "p50Ms", label: "p50 Frame", unit: "ms", direction: "lower", get: (r) => r.p50Ms },
    { key: "p95Ms", label: "p95 Frame", unit: "ms", direction: "lower", get: (r) => r.p95Ms },
    { key: "low1PctFps", label: "1% Low FPS", unit: "FPS", direction: "higher", get: (r) => r.low1PctFps },
    { key: "gtMs", label: "GameThread", unit: "ms", direction: "lower", get: (r) => r.gtMs },
    { key: "rtMs", label: "RenderThread", unit: "ms", direction: "lower", get: (r) => r.rtMs },
    { key: "rhiMs", label: "RHIThread", unit: "ms", direction: "lower", get: (r) => r.rhiMs },
    { key: "gpuMs", label: "GPU Time", unit: "ms", direction: "lower", get: (r) => r.gpuMs },
    { key: "hitches25ms", label: "Hitches >25ms", unit: "", direction: "lower", get: (r) => r.hitches25ms },
    { key: "vramLocalMb", label: "VRAM Local", unit: "MiB", direction: "lower", get: (r) => r.vramLocalMb },
    { key: "vramSpillMb", label: "VRAM Spill", unit: "MiB", direction: "lower", get: (r) => r.vramSpillMb },
    { key: "wsMb", label: "Working Set", unit: "MB", direction: "lower", get: (r) => r.wsMb },
    { key: "privMb", label: "Private RAM", unit: "MB", direction: "lower", get: (r) => r.privMb },
    { key: "cpuCores", label: "CPU Cores", unit: "cores", direction: "lower", get: (r) => r.cpuCores },
    { key: "vucasMbPerSec", label: "vucas MB/s", unit: "MB/s", direction: "lower", get: (r) => r.vucasMbPerSec },
  ];

  const metrics: MetricDelta[] = specs.map((s) => {
    const prev = s.get(baseline);
    const now = s.get(target);
    if (prev === null || now === null) {
      return {
        key: s.key,
        label: s.label,
        unit: s.unit,
        direction: s.direction,
        prev,
        now,
        diff: null,
        pctChange: null,
        speedupX: null,
        improved: null,
      };
    }
    const diff = round(now - prev, 2);
    const pctChange = prev !== 0 ? round(((now - prev) / Math.abs(prev)) * 100, 1) : null;
    let speedupX: number | null = null;
    if (prev > 0 && now > 0) {
      speedupX = s.direction === "higher" ? round(now / prev, 2) : round(prev / now, 2);
    }
    const improved =
      diff === 0 ? null : s.direction === "higher" ? diff > 0 : diff < 0;

    return {
      key: s.key,
      label: s.label,
      unit: s.unit,
      direction: s.direction,
      prev,
      now,
      diff,
      pctChange,
      speedupX,
      improved,
    };
  });

  return { baselineId: baseline.id, targetId: target.id, metrics };
}

function fmtNum(v: number | null, digits = 1): string {
  return v === null ? "-" : v.toFixed(digits);
}

function pad(s: string, width: number, right = false): string {
  if (s.length >= width) return s;
  const fill = " ".repeat(width - s.length);
  return right ? fill + s : s + fill;
}

export function formatRunTable(runs: RunSummary[]): string {
  const lines: string[] = [];
  lines.push("== Frame & Thread Breakdown ==");
  const h1 =
    pad("Run", 26) +
    pad("FPS", 7, true) +
    pad("p50", 7, true) +
    pad("p95", 7, true) +
    pad("1%Low", 7, true) +
    pad("GT", 6, true) +
    pad("RT", 6, true) +
    pad("RHI", 6, true) +
    pad("GPU", 7, true) +
    "  " +
    pad("Limiter", 11) +
    pad("H25/50/100", 12, true) +
    pad("DLSS/TSR", 11, true);
  lines.push(h1);
  lines.push("-".repeat(h1.length));

  for (const r of runs) {
    const label = r.source === "live" ? `[LIVE] ${r.runName}` : r.id;
    const hitches = `${r.hitches25ms}/${r.hitches50ms}/${r.hitches100ms}`;
    const upsc = r.dlssPasses + r.tsrPasses > 0 ? `${r.dlssPasses}/${r.tsrPasses}` : "-";
    lines.push(
      pad(label.slice(0, 25), 26) +
        pad(r.meanFps.toFixed(1), 7, true) +
        pad(r.p50Ms.toFixed(1), 7, true) +
        pad(r.p95Ms.toFixed(1), 7, true) +
        pad(r.low1PctFps.toFixed(1), 7, true) +
        pad(r.gtMs.toFixed(1), 6, true) +
        pad(r.rtMs.toFixed(1), 6, true) +
        pad(r.rhiMs.toFixed(1), 6, true) +
        pad(r.gpuMs.toFixed(1), 7, true) +
        "  " +
        pad(r.limiter.slice(0, 10), 11) +
        pad(hitches, 12, true) +
        pad(upsc, 11, true),
    );
  }

  lines.push("");
  lines.push("== VRAM, RAM & Streaming Data ==");
  const h2 =
    pad("Run", 26) +
    pad("VRAM/Bud", 13, true) +
    pad("Spill", 7, true) +
    pad("WS", 7, true) +
    pad("Priv", 8, true) +
    pad("Cores", 6, true) +
    pad("Tex/Msh", 10, true) +
    pad("vucas r/s", 10, true) +
    pad("vucas MB/s", 11, true) +
    pad("p50/p95us", 12, true) +
    pad("Err", 5, true);
  lines.push(h2);
  lines.push("-".repeat(h2.length));

  for (const r of runs) {
    const label = r.source === "live" ? `[LIVE] ${r.runName}` : r.id;
    const vramStr = `${Math.round(r.vramLocalMb)}/${Math.round(r.vramBudgetMb)}`;
    const poolStr =
      r.texPoolMb !== null || r.meshPoolMb !== null
        ? `${r.texPoolMb ?? "-"}/${r.meshPoolMb ?? "-"}`
        : "-";
    const latStr = r.vucasReadsTotal > 0 ? `${r.vucasP50Us}/${r.vucasP95Us}` : "-";
    lines.push(
      pad(label.slice(0, 25), 26) +
        pad(vramStr, 13, true) +
        pad(r.vramSpillMb.toFixed(0), 7, true) +
        pad(fmtNum(r.wsMb, 0), 7, true) +
        pad(fmtNum(r.privMb, 0), 8, true) +
        pad(fmtNum(r.cpuCores, 2), 6, true) +
        pad(poolStr, 10, true) +
        pad(r.vucasReadsPerSec > 0 ? r.vucasReadsPerSec.toFixed(0) : "-", 10, true) +
        pad(r.vucasMbPerSec > 0 ? r.vucasMbPerSec.toFixed(1) : "-", 11, true) +
        pad(latStr, 12, true) +
        pad(String(r.vucasErrors), 5, true),
    );
  }
  return lines.join("\n");
}

export function formatDiffTable(diff: PerfDiff): string {
  const lines: string[] = [];
  lines.push(`== Perf Diff: ${diff.baselineId} -> ${diff.targetId} ==`);
  const hdr =
    pad("Metric", 16) +
    pad("Prev", 10, true) +
    "    " +
    pad("Now", 10, true) +
    pad("Delta", 13, true) +
    pad("Change", 11, true) +
    "  " +
    pad("Factor", 14, true);
  lines.push(hdr);
  lines.push("-".repeat(hdr.length));

  for (const m of diff.metrics) {
    if (m.prev === null && m.now === null) continue;
    const unit = m.unit ? ` ${m.unit}` : "";
    const prevStr = m.prev === null ? "-" : `${m.prev.toFixed(m.prev >= 100 ? 1 : 2)}`;
    const nowStr = m.now === null ? "-" : `${m.now.toFixed(m.now >= 100 ? 1 : 2)}`;
    const diffStr =
      m.diff === null ? "-" : `${m.diff > 0 ? "+" : ""}${m.diff.toFixed(Math.abs(m.diff) >= 100 ? 1 : 2)}${unit}`;
    const pctStr =
      m.pctChange === null ? "-" : `${m.pctChange > 0 ? "+" : ""}${m.pctChange.toFixed(1)}%`;
    const xStr =
      m.speedupX === null
        ? "-"
        : m.speedupX >= 1
          ? `${m.speedupX.toFixed(2)}x`
          : `${(1 / m.speedupX).toFixed(2)}x slower`;
    const tag = m.improved === true ? " [OK]" : m.improved === false ? " [!]" : "";

    lines.push(
      pad(m.label, 16) +
        pad(prevStr, 10, true) +
        " -> " +
        pad(nowStr, 10, true) +
        pad(diffStr, 13, true) +
        pad(pctStr, 11, true) +
        "  " +
        pad(xStr, 14, true) +
        tag,
    );
  }
  return lines.join("\n");
}

export function formatHotLeaves(run: RunSummary, rvaCache: Record<string, ResolvedRva>): string {
  const sections: Array<[string, AggregatedLeaf[]]> = [
    ["GameThread (top_leaf)", run.topLeaf],
    ["RenderThread (top_rt_leaf)", run.topRtLeaf],
    ["RHIThread (top_rhi_leaf)", run.topRhiLeaf],
  ];
  const lines: string[] = [`== Hot CPU Leaf Functions (${run.source === "live" ? "LIVE " + run.runName : run.id}) ==`];
  let any = false;
  for (const [title, list] of sections) {
    if (list.length === 0) continue;
    any = true;
    lines.push(`  ${title}:`);
    for (const item of list) {
      const info = item.resolved ?? rvaCache[item.rva];
      const bounds = info?.range ? `${info.range} (${info.sizeBytes}B)` : item.rva;
      const hint = info?.hint ? ` — ${info.hint}` : "";
      lines.push(`    ${pad(item.pct.toFixed(1) + "%", 6, true)}  ${pad(item.rva, 11)} ${bounds}${hint}`);
    }
  }
  if (!any) {
    lines.push("  (no stack samples in steady windows)");
  }
  return lines.join("\n");
}

export function formatLiveStreamSection(s: LiveStreamSummary): string {
  const lines: string[] = [`== Live Stream Proxy (${s.url}) ==`];
  if (!s.reachable) {
    lines.push(`  unreachable: ${s.error ?? "connection refused"}`);
    return lines.join("\n");
  }
  const origRate = s.originMbPerSec !== null ? ` (${s.originMbPerSec.toFixed(2)} MB/s avg)` : "";
  const amp = s.readAmpX !== null ? ` | read amp: ${s.readAmpX.toFixed(1)}x` : "";
  lines.push(
    `  requests: ${s.requests.toLocaleString()} | raw read: ${s.rawReadGb.toFixed(2)} GB | origin CDN: ${s.originFetchedMb.toFixed(1)} MB${origRate}`,
  );
  lines.push(
    `  cache hit: ${s.cacheHitPct.toFixed(2)}% (RAM ${s.ramHitPct.toFixed(1)}% / Disk ${s.diskHitPct.toFixed(1)}%) | CAS: ${s.cacheUsedMb.toFixed(0)}/${s.cacheCapacityMb.toFixed(0)} MB | rejects: ${s.corruptRejects}${amp}`,
  );
  return lines.join("\n");
}

export function formatPlainReport(report: PerfReport, focusRun: RunSummary | null): string {
  const parts: string[] = [];
  parts.push(formatRunTable(report.runs));
  if (report.diff) {
    parts.push("");
    parts.push(formatDiffTable(report.diff));
  }
  if (report.liveStream) {
    parts.push("");
    parts.push(formatLiveStreamSection(report.liveStream));
  }
  if (focusRun) {
    parts.push("");
    parts.push(formatHotLeaves(focusRun, report.rvaCache));
    parts.push("");
    parts.push(`== $speed Anomaly Flags (${focusRun.source === "live" ? "LIVE " + focusRun.runName : focusRun.id}) ==`);
    if (focusRun.anomalies.length === 0) {
      parts.push("  NONE — all $speed thresholds clean.");
    } else {
      for (const a of focusRun.anomalies) {
        parts.push(`  [${a.severity.toUpperCase()}] ${a.message}`);
      }
    }
  }
  return parts.join("\n");
}

export interface CliOptions {
  latest: boolean;
  diff: boolean;
  live: boolean;
  json: boolean;
  noRva: boolean;
  baseline?: string;
  target?: string;
  proofDir: string;
  liveLog: string;
  statsUrl: string;
  asatoolExe: string;
}

export function parseCliArgs(argv: string[]): CliOptions {
  const opts: CliOptions = {
    latest: false,
    diff: false,
    live: false,
    json: false,
    noRva: false,
    proofDir: DEFAULT_PROOF_DIR,
    liveLog: DEFAULT_LIVE_LOG,
    statsUrl: DEFAULT_STATS_URL,
    asatoolExe: DEFAULT_ASATOOL_EXE,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--latest") opts.latest = true;
    else if (a === "--diff") opts.diff = true;
    else if (a === "--live") opts.live = true;
    else if (a === "--json") opts.json = true;
    else if (a === "--no-rva") opts.noRva = true;
    else if (a === "--baseline" && argv[i + 1]) opts.baseline = argv[++i];
    else if (a === "--target" && argv[i + 1]) opts.target = argv[++i];
    else if (a === "--dir" && argv[i + 1]) opts.proofDir = argv[++i];
    else if (a === "--live-log" && argv[i + 1]) opts.liveLog = argv[++i];
    else if (a === "--stats-url" && argv[i + 1]) opts.statsUrl = argv[++i];
  }
  return opts;
}

function loadRuns(opts: CliOptions, liveStream: LiveStreamSummary | null): RunSummary[] {
  const runs: RunSummary[] = [];

  if (existsSync(opts.proofDir)) {
    const files = readdirSync(opts.proofDir)
      .filter((f) => f.endsWith(".jsonl") && !f.startsWith("gpu-probe"))
      .sort();
    for (const f of files) {
      const full = path.join(opts.proofDir, f);
      try {
        const st = statSync(full);
        const text = readFileSync(full, "utf8");
        const id = f.replace(/\.jsonl$/i, "");
        const s = summarizeRun(id, "proof", full, st.mtimeMs, text, null);
        if (s) runs.push(s);
      } catch {
        // Ignore unreadable files
      }
    }
  }

  if (existsSync(opts.liveLog)) {
    try {
      const st = statSync(opts.liveLog);
      const text = readFileSync(opts.liveLog, "utf8");
      const s = summarizeRun("live-session", "live", opts.liveLog, st.mtimeMs, text, liveStream);
      if (s) runs.push(s);
    } catch {
      // Live file temporarily locked or unreadable
    }
  }

  runs.sort((a, b) => a.mtimeMs - b.mtimeMs);
  return runs;
}

function findRun(runs: RunSummary[], query: string): RunSummary | undefined {
  const q = query.toLowerCase().replace(/\.jsonl$/, "");
  return (
    runs.find((r) => r.id.toLowerCase() === q) ??
    runs.find((r) => r.runName.toLowerCase() === q) ??
    runs.find((r) => r.id.toLowerCase().includes(q) || r.filePath.toLowerCase().includes(q))
  );
}

export async function runPerfCli(opts: CliOptions): Promise<{ report: PerfReport; focusRun: RunSummary | null }> {
  // Peek live session duration first so origin_MB/s has an accurate multi-session denominator across hot-reloads.
  let liveElapsedSec: number | null = null;
  if (opts.live && existsSync(opts.liveLog)) {
    try {
      const parsed = parseTelemetryJsonl(readFileSync(opts.liveLog, "utf8"));
      if (parsed.totalFileElapsedSec > 0) {
        liveElapsedSec = parsed.totalFileElapsedSec;
      }
    } catch {
      liveElapsedSec = null;
    }
  }

  const liveStream = opts.live ? await fetchLiveStreamStats(opts.statsUrl, liveElapsedSec) : null;
  const allRuns = loadRuns(opts, liveStream);

  const liveRun = allRuns.find((r) => r.source === "live") ?? null;
  const phase4aRun = findRun(allRuns, "bench-native-hooks1") ?? null;
  const stockRun = findRun(allRuns, "bench-stock-hooks0") ?? null;

  let targetRun: RunSummary | null = null;
  let baselineRun: RunSummary | null = null;

  if (opts.target) {
    targetRun = findRun(allRuns, opts.target) ?? null;
  } else if (opts.live && liveRun) {
    targetRun = liveRun;
  } else if (allRuns.length > 0) {
    targetRun = allRuns[allRuns.length - 1];
  }

  if (opts.baseline) {
    baselineRun = findRun(allRuns, opts.baseline) ?? null;
  } else if (targetRun?.source === "live" && phase4aRun) {
    baselineRun = phase4aRun;
  } else if (targetRun?.id === "bench-native-hooks1" && stockRun) {
    baselineRun = stockRun;
  } else if (allRuns.length >= 2) {
    const idx = targetRun ? allRuns.indexOf(targetRun) : allRuns.length - 1;
    baselineRun = idx > 0 ? allRuns[idx - 1] : allRuns[0];
  }

  let displayRuns = allRuns;
  if (opts.latest && targetRun) {
    displayRuns = baselineRun && baselineRun !== targetRun ? [baselineRun, targetRun] : [targetRun];
  } else if (opts.live && liveRun) {
    const picks = [stockRun, phase4aRun, liveRun].filter((x): x is RunSummary => x !== null);
    displayRuns = picks.length > 0 ? [...new Set(picks)] : allRuns;
  } else if (opts.diff && baselineRun && targetRun) {
    displayRuns = baselineRun === targetRun ? [targetRun] : [baselineRun, targetRun];
  }

  const focusRun = targetRun ?? displayRuns[displayRuns.length - 1] ?? null;

  // Resolve top hot leaf RVAs for the focus run (and baseline if different) via asatool.
  const rvasToResolve: string[] = [];
  if (focusRun) {
    for (const leaf of [...focusRun.topLeaf, ...focusRun.topRtLeaf, ...focusRun.topRhiLeaf]) {
      rvasToResolve.push(leaf.rva);
    }
  }
  const rvaCache = opts.noRva ? {} : resolveRvasViaAsatool(rvasToResolve, opts.asatoolExe);
  if (focusRun) {
    for (const list of [focusRun.topLeaf, focusRun.topRtLeaf, focusRun.topRhiLeaf]) {
      for (const item of list) {
        if (rvaCache[item.rva]) item.resolved = rvaCache[item.rva];
      }
    }
  }

  const diff = baselineRun && targetRun && baselineRun !== targetRun ? computeDiff(baselineRun, targetRun) : null;

  const report: PerfReport = {
    timestamp: new Date().toISOString(),
    runs: displayRuns,
    diff,
    liveStream,
    rvaCache,
  };
  return { report, focusRun };
}

if (import.meta.main) {
  const opts = parseCliArgs(process.argv.slice(2));
  const { report, focusRun } = await runPerfCli(opts);
  if (opts.json) {
    console.log(JSON.stringify(report, null, 2));
  } else if (report.runs.length === 0) {
    console.error(`No telemetry JSONL runs found in ${opts.proofDir} or ${opts.liveLog}`);
    process.exit(1);
  } else {
    console.log(formatPlainReport(report, focusRun));
  }
}

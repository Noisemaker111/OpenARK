// grind.ts — Durable 6-cell performance matrix runner, real-data ledger seeder, Layer-1/3 extreme-regime covering set planner, and diff/gap reporter for ASE Client & Dedicated Server.
// Shares the exact `GrindRecord` schema & matrix diff format with `../asa-render/tools/grind.ts` across idle / load / heavy tiers in `history/grind-ledger.jsonl`.
// Usage:
//   bun tools/grind.ts report [--diff] [--json] [--ledger <path>]
//   bun tools/grind.ts seed-ledger [--ledger <path>] [--dry-run]
//   bun tools/grind.ts server --tier <idle|load|heavy|all> [--map TheIsland|Gen2] [--save-dir ArkBench] [--sample-sec 15] [--tag <tag>] [--dry-run]
//   bun tools/grind.ts client --tier <idle|load|heavy|all> [--renderer d3d11|vulkan|headless] [--arkstream <url>] [--sample-sec <N>] [--tag <tag>] [--dry-run]
//   bun tools/grind.ts regimes [--atlas <path>] [--map <Map>] [--regime <id|all>] [--json] [--dry-run]
//   bun tools/grind.ts --ab [--regimes] [--bisect] [--map <Map>] [--atlas <path>] [--frames <dir>] [--dry-run] [--json]   (Layer 3+4 stock-vs-patched oracle, tools/parity-oracle.ts)

import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
} from "node:fs";
import path from "node:path";
import {
  DEFAULT_OPT_REGISTRY_RS,
  LAYER2_TRAP_CODES,
  OPT_OVERRIDE_FILE_NAME,
  assertTopologicalOrder,
  bisectCulpritOpt,
  evaluateAbaParity,
  formatOverrideFile,
  hotToggleCandidates,
  loadImageRgba,
  loadOptRegistryFromSource,
  parseLayer2Traps,
  type AbaParityFrames,
  type AbaParityResult,
  type DecodedRgbaImage,
  type Layer2TrapParseResult,
  type OptRegistryEntry,
} from "./parity-oracle";
import {
  appendLedgerRecordsCore, buildMatrixReportCore, computeRecordDiffCore, evaluateCellGaps, expandTiers,
  fmtDeltaInline, fmtGb, fmtNum, formatMatrixReportCore, getHeadCommitShortCore, isFiniteNum, loadLedgerCore,
  normalizeSourcePath, recordDedupKey, round, validateGrindRecord, validateSaveDirNameCore,
} from "../../tools/kit/grind-core.ts";
export {
  evaluateCellGaps, expandTiers, normalizeSourcePath, recordDedupKey, validateGrindRecord,
};

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_LEDGER_PATH = path.join(REPO_ROOT, "history", "grind-ledger.jsonl");
export const DEFAULT_ATLAS_PATH = path.join(REPO_ROOT, "..", "target", "pdbscan-index", "ase-world-atlas.json"); // shared repo-root target/ (pdbscan writes its index beside its binary)

import type { GrindSide, GrindTier, GrindTierArg, CellKey, GpuPassesBreakdown, GrindGpuMetrics, GrindRamMetrics, GrindCpuMetrics, GrindFpsMetrics, GrindLatencyMetrics, GrindRecord, CellTargets, MetricDelta, CellGapItem, CellReport, GrindMatrixReport } from "../../tools/kit/grind-core.ts";
export type { GrindSide, GrindTier, GrindTierArg, CellKey, GpuPassesBreakdown, GrindGpuMetrics, GrindRamMetrics, GrindCpuMetrics, GrindFpsMetrics, GrindLatencyMetrics, GrindRecord, CellTargets, MetricDelta, CellGapItem, CellReport, GrindMatrixReport } from "../../tools/kit/grind-core.ts";
import { ALL_CELLS, makeCellTargets } from "../../tools/kit/grind-core.ts";
export { ALL_CELLS };
export type AseRenderer = "d3d11" | "vulkan" | "headless";
/** Permanent performance targets per matrix cell (Jon's grind bar). */
export const CELL_TARGETS = makeCellTargets({ clientStreamP50Us: 500, serverStretchFps: 120 });


export interface AseServerTierPlan {
  tier: GrindTier;
  map: string;
  saveDir: string;
  sampleSec: number;
  fakePlayers: number;
  tickHz: number;
  command: string[];
  description: string;
}

export interface AseClientTierPlan {
  tier: GrindTier;
  renderer: AseRenderer;
  scriptPath: string;
  arkstreamUrl: string | null;
  sampleSec: number;
  command: string[];
  description: string;
}

// ============================================================================
// Helpers
// ============================================================================

// round/isFiniteNum now live in tools/kit/grind-core.ts (imported above).

// normalizeSourcePath now lives in tools/kit/grind-core.ts (imported + re-exported above).

// recordDedupKey now lives in tools/kit/grind-core.ts (imported + re-exported above).

// expandTiers now lives in tools/kit/grind-core.ts (imported + re-exported above).

export function validateSaveDirName(saveDir: string): { ok: true; value: string } | { ok: false; reason: string } {
  return validateSaveDirNameCore(saveDir, {
    forbidden: ["savedarks", "theisland", "ragnarok", "aberration", "extinction", "gen1", "gen2", "live", "prod", "production"],
    example: "ArkBench",
  });
}

export function getHeadCommitShort(repoRoot = REPO_ROOT): string {
  return getHeadCommitShortCore(repoRoot);
}

// ============================================================================
// Schema Validation & Ledger I/O (1:1 identical with asa-render)
// ============================================================================

// validateGrindRecord now lives in tools/kit/grind-core.ts (imported + re-exported above).

export function loadLedger(ledgerPath = DEFAULT_LEDGER_PATH): GrindRecord[] {
  return loadLedgerCore(ledgerPath);
}

export function appendLedgerRecords(
  ledgerPath: string,
  records: GrindRecord[],
  opts: { dedup?: boolean } = {},
): { added: number; skipped: number; total: number } {
  return appendLedgerRecordsCore(ledgerPath, records, {
    ...opts,
    onInvalid: (message) => {
      throw new Error(message);
    },
  });
}

// ============================================================================
// Seed Real Measured ASE Data From Docs (Strictly Zero Fabricated Numbers)
// ============================================================================

export interface SeedSources {
  repoRoot?: string;
}

/**
 * Collect verified real measured ASE milestones documented in `docs/PERF.md`,
 * `docs/VISIBILITY_ARCHITECTURE.md`, `docs/ASE_THIN_CLIENT_PROOF.md`, and `STATE.md`.
 * Every unmeasured field stays `null` (never invented); `client:idle` D3D11 GPU+VRAM
 * remains honestly `pending` until a real D3D11 idle bench run is logged (headless CPU
 * `empty` numbers are kept separate or only GPU/D3D11 cells with real RTX 3070 data).
 */
export function collectSeedRecords(sources: SeedSources = {}): GrindRecord[] {
  const repoRoot = sources.repoRoot ?? REPO_ROOT;
  const perfDoc = path.join(repoRoot, "docs", "PERF.md");
  const visDoc = path.join(repoRoot, "docs", "VISIBILITY_ARCHITECTURE.md");
  const stateDoc = path.join(repoRoot, "STATE.md");
  const seeded: GrindRecord[] = [];

  // 1) Client:load — Real D3D11 RTX 3070 `tames-behind` (`[!CanSee]`, 300 tames) from docs/VISIBILITY_ARCHITECTURE.md
  if (existsSync(visDoc)) {
    seeded.push(
      {
        ts: "2026-12-08T20:30:00.000Z",
        commit: "34f7026",
        side: "client",
        tier: "load",
        tag: "d3d11-stock-tames-behind",
        source: "docs/VISIBILITY_ARCHITECTURE.md#tames-behind-before",
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: null, privMb: null, peakWsMb: null },
        cpu: { pct: null, cores: null, gtMs: 11.14, rtMs: 4.04, rhiMs: null },
        fps: { mean: 84.9, p50Ms: 11.0, p95Ms: null, low1Pct: 63.9, maxMs: null, hitches25: null, stalls: null },
        latency: {
          frameP50Ms: 11.0,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: null,
          rconMs: null,
        },
      },
      {
        ts: "2026-12-08T21:20:00.000Z",
        commit: "7be1083",
        side: "client",
        tier: "load",
        tag: "d3d11-vis-oracle-tames-behind",
        source: "docs/VISIBILITY_ARCHITECTURE.md#tames-behind-after",
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: null, privMb: null, peakWsMb: null },
        cpu: { pct: null, cores: null, gtMs: 8.82, rtMs: 3.46, rhiMs: null },
        fps: { mean: 107.4, p50Ms: 9.0, p95Ms: null, low1Pct: 76.7, maxMs: null, hitches25: null, stalls: null },
        latency: {
          frameP50Ms: 9.0,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: null,
          rconMs: null,
        },
      },
      // 2) Client:heavy — Real D3D11 RTX 3070 `tames-facing` (300 tames in view) from docs/VISIBILITY_ARCHITECTURE.md
      {
        ts: "2026-12-08T20:35:00.000Z",
        commit: "34f7026",
        side: "client",
        tier: "heavy",
        tag: "d3d11-stock-tames-facing-300",
        source: "docs/VISIBILITY_ARCHITECTURE.md#tames-facing-before",
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: null, privMb: null, peakWsMb: null },
        cpu: { pct: null, cores: null, gtMs: null, rtMs: 9.15, rhiMs: null },
        fps: { mean: 28.0, p50Ms: 28.01, p95Ms: null, low1Pct: null, maxMs: null, hitches25: null, stalls: null },
        latency: {
          frameP50Ms: 28.01,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: null,
          rconMs: null,
        },
      },
      {
        ts: "2026-12-08T21:24:00.000Z",
        commit: "7be1083",
        side: "client",
        tier: "heavy",
        tag: "d3d11-vis-oracle-tames-facing-300",
        source: "docs/VISIBILITY_ARCHITECTURE.md#tames-facing-after",
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: null, privMb: null, peakWsMb: null },
        cpu: { pct: null, cores: null, gtMs: null, rtMs: 8.68, rhiMs: null },
        fps: { mean: 28.7, p50Ms: 28.01, p95Ms: null, low1Pct: null, maxMs: null, hitches25: null, stalls: null },
        latency: {
          frameP50Ms: 28.01,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: null,
          rconMs: null,
        },
      },
    );
  }

  // Note: `client:idle` is intentionally left PENDING until a real D3D11 RTX 3070 stationary
  // open-world run (capturing GPU ms + VRAM + RAM + FPS) is recorded (headless `empty` has 0% GPU).

  // 3) Server:idle — TheIsland live save (4 mods, 27.6k wild dinos, 0 players, 0-swap uncompressed)
  if (existsSync(perfDoc)) {
    seeded.push(
      {
        ts: "2026-12-06T12:00:00.000Z",
        commit: "stock",
        side: "server",
        tier: "idle",
        tag: "stock-theisland-idle",
        source: "docs/PERF.md#theisland-idle-stock",
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: 5871.0, privMb: 5871.0, peakWsMb: 5871.0 },
        cpu: { pct: 72.0, cores: 0.72, gtMs: null, rtMs: null, rhiMs: null },
        fps: { mean: 30.0, p50Ms: 33.33, p95Ms: null, low1Pct: null, maxMs: null, hitches25: null, stalls: null },
        latency: {
          frameP50Ms: 33.33,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: null,
          rconMs: null,
        },
      },
      {
        ts: "2026-12-08T14:00:00.000Z",
        commit: "854a144",
        side: "server",
        tier: "idle",
        tag: "wave8-theisland-idle",
        source: "docs/PERF.md#theisland-idle-wave8",
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: 2335.0, privMb: 2268.3, peakWsMb: 2335.0 },
        cpu: { pct: 2.9, cores: 0.029, gtMs: null, rtMs: null, rhiMs: null },
        fps: { mean: 30.0, p50Ms: 33.33, p95Ms: null, low1Pct: null, maxMs: null, hitches25: null, stalls: 0 },
        latency: {
          frameP50Ms: 33.33,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: null,
          rconMs: null,
        },
      },
      {
        ts: "2026-12-08T18:30:00.000Z",
        commit: "91f35e8",
        side: "server",
        tier: "idle",
        tag: "wave9-theisland-idle",
        source: "docs/PERF.md#theisland-idle-wave9",
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: 1410.4, privMb: 1342.4, peakWsMb: 1410.4 },
        cpu: { pct: 2.9, cores: 0.029, gtMs: null, rtMs: null, rhiMs: null },
        fps: { mean: 30.0, p50Ms: 33.33, p95Ms: null, low1Pct: null, maxMs: null, hitches25: null, stalls: 0 },
        latency: {
          frameP50Ms: 33.33,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: null,
          rconMs: null,
        },
      },
    );
  }

  // 4) Server:load — TheIsland 30 players @ 120 Hz (CPU Waves 10–25 + RAM Wave 9)
  if (existsSync(perfDoc) && existsSync(stateDoc)) {
    seeded.push(
      {
        ts: "2026-12-06T12:15:00.000Z",
        commit: "stock",
        side: "server",
        tier: "load",
        tag: "stock-theisland-30p-120hz",
        source: "docs/PERF.md#theisland-30p-stock",
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: 5871.0, privMb: 5871.0, peakWsMb: 5871.0 },
        cpu: { pct: 112.4, cores: 1.124, gtMs: 5.44, rtMs: null, rhiMs: null },
        fps: { mean: 118.0, p50Ms: 8.47, p95Ms: null, low1Pct: null, maxMs: null, hitches25: null, stalls: null },
        latency: {
          frameP50Ms: 8.47,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: null,
          rconMs: null,
        },
      },
      {
        ts: "2026-12-08T19:00:00.000Z",
        commit: "096135d",
        side: "server",
        tier: "load",
        tag: "wave25-ram9-theisland-30p-118hz",
        source: "STATE.md#theisland-30p-wave25",
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: 1410.4, privMb: 1342.4, peakWsMb: 1410.4 },
        cpu: { pct: 7.2, cores: 0.072, gtMs: 0.6, rtMs: null, rhiMs: null },
        fps: { mean: 118.0, p50Ms: 8.47, p95Ms: null, low1Pct: null, maxMs: null, hitches25: null, stalls: 0 },
        latency: {
          frameP50Ms: 8.47,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: null,
          rconMs: null,
        },
      },
      // 5) Server:heavy — Genesis Part 2 (55.3k wild dinos, 30 players @ 117–120 Hz, 0-swap uncompressed)
      {
        ts: "2026-12-06T12:30:00.000Z",
        commit: "stock",
        side: "server",
        tier: "heavy",
        tag: "stock-gen2-30p-120hz",
        source: "docs/PERF.md#gen2-30p-stock",
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: 13730.0, privMb: null, peakWsMb: 14220.0 },
        cpu: { pct: 88.5, cores: 0.885, gtMs: 12.93, rtMs: null, rhiMs: null },
        fps: { mean: 117.0, p50Ms: 8.55, p95Ms: null, low1Pct: null, maxMs: null, hitches25: null, stalls: null },
        latency: {
          frameP50Ms: 8.55,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: null,
          rconMs: null,
        },
      },
      {
        ts: "2026-12-08T14:30:00.000Z",
        commit: "854a144",
        side: "server",
        tier: "heavy",
        tag: "wave8-gen2-30p-117hz",
        source: "docs/PERF.md#gen2-wave8",
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: 4171.8, privMb: 4105.2, peakWsMb: 4171.8 },
        cpu: { pct: null, cores: null, gtMs: 0.74, rtMs: null, rhiMs: null },
        fps: { mean: 117.0, p50Ms: 8.55, p95Ms: null, low1Pct: null, maxMs: null, hitches25: null, stalls: 0 },
        latency: {
          frameP50Ms: 8.55,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: null,
          rconMs: null,
        },
      },
      {
        ts: "2026-12-08T19:15:00.000Z",
        commit: "91f35e8",
        side: "server",
        tier: "heavy",
        tag: "wave25-ram9-gen2-30p-117hz",
        source: "docs/PERF.md#gen2-wave9",
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: 2232.1, privMb: 2164.6, peakWsMb: 2232.1 },
        cpu: { pct: null, cores: null, gtMs: 0.73, rtMs: null, rhiMs: null },
        fps: { mean: 112.0, p50Ms: 8.93, p95Ms: null, low1Pct: null, maxMs: null, hitches25: null, stalls: 0 },
        latency: {
          frameP50Ms: 8.93,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: null,
          rconMs: null,
        },
      },
    );
  }

  seeded.sort((a, b) => Date.parse(a.ts) - Date.parse(b.ts));
  return seeded;
}

// ============================================================================
// Diff, Gap Scoring & Matrix Reporting (1:1 unified format with asa-render)
// ============================================================================

export function computeRecordDiff(from: GrindRecord, to: GrindRecord): MetricDelta[] {
  return computeRecordDiffCore(from, to, true);
}

// evaluateCellGaps now lives in tools/kit/grind-core.ts (imported + re-exported above).

export function buildMatrixReport(records: GrindRecord[], ledgerPath = DEFAULT_LEDGER_PATH): GrindMatrixReport {
  return buildMatrixReportCore(records, ledgerPath, CELL_TARGETS, true);
}

// fmtNum/fmtGb/fmtDeltaInline now live in tools/kit/grind-core.ts (imported above).

export function formatMatrixReport(report: GrindMatrixReport, opts: { diff?: boolean } = {}): string {
  return formatMatrixReportCore(report, { ...opts, engine: "ASE" });
}

// ============================================================================
// Deterministic ASE Tier Command Builders (Guarded by --dry-run & Isolated Saves)
// ============================================================================

export function buildAseServerTierPlan(opts: {
  tier: GrindTier;
  map?: string;
  saveDir?: string;
  sampleSec?: number;
}): AseServerTierPlan {
  const saveCheck = validateSaveDirName(opts.saveDir ?? "ArkBench");
  if (!saveCheck.ok) {
    throw new Error(saveCheck.reason);
  }
  const map = opts.map ?? (opts.tier === "heavy" ? "Gen2" : "TheIsland");
  const sampleSec = opts.sampleSec ?? 15;
  const fakePlayers = opts.tier === "idle" ? 0 : 30;
  const tickHz = opts.tier === "idle" ? 30 : 120;
  const command =
    opts.tier === "idle"
      ? ["bun", "tools/vps.ts", "prove", "arkfix", "--map", map, "--save-dir", saveCheck.value]
      : ["bun", "tools/bench/run.ts", "--server", "--script", "tools/bench/server-load.txt", "--save-dir", saveCheck.value];

  const description =
    opts.tier === "idle"
      ? `${map} 0-player idle steady RAM/CPU sample on isolated testmap (${saveCheck.value})`
      : opts.tier === "load"
        ? `${map} 30-player @ ${tickHz}Hz active server tick & RAM sample (${saveCheck.value})`
        : `${map} 55k-dino 30-player @ ${tickHz}Hz heavy server stress & RAM sample (${saveCheck.value})`;

  return {
    tier: opts.tier,
    map,
    saveDir: saveCheck.value,
    sampleSec,
    fakePlayers,
    tickHz,
    command,
    description,
  };
}

export function buildAseClientTierPlan(opts: {
  tier: GrindTier;
  renderer?: AseRenderer;
  arkstreamUrl?: string | null;
  sampleSec?: number;
}): AseClientTierPlan {
  const renderer: AseRenderer = opts.renderer ?? "d3d11";
  const sampleSec = opts.sampleSec ?? (opts.tier === "idle" ? 20 : 25);
  const scriptPath =
    opts.tier === "idle"
      ? "tools/bench/quick.txt"
      : opts.tier === "load"
        ? "tools/bench/base.txt"
        : "tools/bench/tames.txt";
  const command = ["bun", "tools/bench/run.ts", "--renderer", renderer, "--script", scriptPath];
  if (opts.arkstreamUrl) {
    command.push("--arkstream", opts.arkstreamUrl);
  }

  const description =
    opts.tier === "idle"
      ? `Stationary open-world ${renderer} sample via ${scriptPath}`
      : opts.tier === "load"
        ? `3,000-piece base / tames-behind ${renderer} load sample via ${scriptPath}`
        : `300-tame facing heavy ${renderer} stress sample via ${scriptPath}`;

  return {
    tier: opts.tier,
    renderer,
    scriptPath,
    arkstreamUrl: opts.arkstreamUrl ?? null,
    sampleSec,
    command,
    description,
  };
}

// ============================================================================
// Layer-1 / Layer-3 Extreme-Regime Covering Set (`bun tools/grind.ts regimes`)
// ============================================================================

export const LAYER2_CONSERVATION_TRAPS = [
  "ASSET_FALLBACK_BOUND",
  "VISIBLE_SIM_FROZEN",
  "STREAM_THRASH_OSCILLATION",
  "VIS_ORACLE_WAKE_MISS",
  "SPAWNER_STARVED",
  "WORLD_CLOCK_OR_SAVE_DRIFT",
] as const;

export const LAYER3_ORACLE_GATES = [
  "worst_8x8_tile_perceptual_diff",
  "temporal_motion_delta_parity",
  "logical_entity_save_physx_equality",
  "zero_layer2_conservation_traps",
] as const;

export interface AseWorldAtlasMap {
  map_name: string;
  installed: boolean;
  source_dir: string;
  root_umap: string | null;
  world_settings_override: string | null;
  submap_count: number;
  detected_grids: string[];
  grid_counts: Record<string, number>;
  xy_cells?: string[];
  regimes: string[];
  regime_evidence?: Record<string, string[]>;
  submaps?: string[];
}

export interface AseWorldAtlasSummary {
  maps_total: number;
  maps_installed: number;
  maps_uninstalled_declared: number;
  maps_dir_umaps: number;
  dlc_mods_umaps: number;
  utility_umaps: number;
  workshop_mod_umaps: number;
  total_official_umaps: number;
  world_settings_overrides: number;
  regimes_covered: number;
}

export interface AseWorldAtlasRegimeCoverage {
  regime: string;
  title: string;
  recommended_map: string;
  installed_maps: string[];
  evidence_submaps: string[];
}

export interface AseWorldAtlas {
  schema: number;
  game: string;
  ark_root: string;
  elapsed_ms: number;
  summary: AseWorldAtlasSummary;
  world_settings_overrides: Array<{ map_name: string; file: string; bytes: number }>;
  utility_umaps?: string[];
  regime_covering_set?: AseWorldAtlasRegimeCoverage[];
  maps: AseWorldAtlasMap[];
}

export interface AseRegimeProbeSpec {
  regime: string;
  title: string;
  recommendedMap: string | null;
  installedMaps: string[];
  detectedGrids: string[];
  evidenceSubmaps: string[];
  worldSettingsOverride: string | null;
  layer2Traps: readonly string[];
  layer3OracleGates: readonly string[];
}

export interface AseRegimeCoveringSetPlan {
  event: "ase_grind_regimes_dry_run";
  schema: 1;
  atlasSource: "atlas" | "fallback_schema";
  atlasPath: string;
  warning: string | null;
  mapsInstalled: number;
  mapsTotal: number;
  totalOfficialUmaps: number;
  worldSettingsOverrides: number;
  regimesCount: number;
  coveringMaps: string[];
  probes: AseRegimeProbeSpec[];
}

const REGIME_TITLES: Record<string, string> = {
  zero_g_space: "Zero-G Space / Low-Gravity Lunar",
  underground_rad_cave: "Underground / Radiation Cave & Trench",
  deep_ocean: "Deep Ocean / Underwater Trench",
  clouds_sky: "Clouds / Skybox / High-Altitude Overworld",
  dense_foliage_base: "Dense Foliage / Canopy & Base Streaming",
  urban_megastructure: "Urban Sanctuary / Tek Megastructure",
  extreme_heat_volcanic: "Volcanic / Magma / Desert Dome",
  boss_arena_instance: "Boss Arena / Ascension Instance",
};

const CANONICAL_REGIME_ORDER = Object.keys(REGIME_TITLES);

export function validateWorldAtlas(
  raw: unknown,
): { ok: true; atlas: AseWorldAtlas } | { ok: false; error: string } {
  if (!raw || typeof raw !== "object") {
    return { ok: false, error: "world atlas root must be a JSON object" };
  }
  const obj = raw as Record<string, unknown>;
  if (obj.schema !== 1) {
    return { ok: false, error: `unsupported world atlas schema '${String(obj.schema)}' (expected 1)` };
  }
  if (typeof obj.game !== "string" || obj.game.toUpperCase() !== "ASE") {
    return { ok: false, error: `world atlas game must be 'ASE' (got '${String(obj.game)}')` };
  }
  if (!obj.summary || typeof obj.summary !== "object") {
    return { ok: false, error: "world atlas missing summary object" };
  }
  if (!Array.isArray(obj.maps)) {
    return { ok: false, error: "world atlas missing maps array" };
  }
  for (let i = 0; i < obj.maps.length; i++) {
    const m = obj.maps[i] as Record<string, unknown>;
    if (!m || typeof m !== "object" || typeof m.map_name !== "string" || typeof m.installed !== "boolean") {
      return { ok: false, error: `invalid map entry at index ${i}` };
    }
    if (!Array.isArray(m.detected_grids) || !Array.isArray(m.regimes)) {
      return { ok: false, error: `map '${m.map_name}' missing detected_grids or regimes arrays` };
    }
  }
  return { ok: true, atlas: raw as AseWorldAtlas };
}

export function buildFallbackWorldAtlas(atlasPath = DEFAULT_ATLAS_PATH): AseWorldAtlas {
  return {
    schema: 1,
    game: "ASE",
    ark_root: "",
    elapsed_ms: 0,
    summary: {
      maps_total: 0,
      maps_installed: 0,
      maps_uninstalled_declared: 0,
      maps_dir_umaps: 0,
      dlc_mods_umaps: 0,
      utility_umaps: 0,
      workshop_mod_umaps: 0,
      total_official_umaps: 0,
      world_settings_overrides: 0,
      regimes_covered: 0,
    },
    world_settings_overrides: [],
    regime_covering_set: CANONICAL_REGIME_ORDER.slice(0, 5).map((r) => ({
      regime: r,
      title: REGIME_TITLES[r],
      recommended_map: "",
      installed_maps: [],
      evidence_submaps: [],
    })),
    maps: [],
  };
}

export function loadAseWorldAtlas(atlasPath = DEFAULT_ATLAS_PATH): {
  source: "atlas" | "fallback_schema";
  atlasPath: string;
  atlas: AseWorldAtlas;
  warning: string | null;
} {
  if (!existsSync(atlasPath)) {
    return {
      source: "fallback_schema",
      atlasPath,
      atlas: buildFallbackWorldAtlas(atlasPath),
      warning: `Atlas file not found at ${normalizeSourcePath(atlasPath)}; using fallback schema (run \`target/release/pdbscan.exe atlas\` to populate from Steam ASE).`,
    };
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(readFileSync(atlasPath, "utf8"));
  } catch (err) {
    throw new Error(
      `failed to parse world atlas JSON at ${atlasPath}: ${err instanceof Error ? err.message : String(err)}`,
    );
  }
  const check = validateWorldAtlas(parsed);
  if (!check.ok) {
    throw new Error(`invalid world atlas at ${atlasPath}: ${check.error}`);
  }
  return {
    source: "atlas",
    atlasPath,
    atlas: check.atlas,
    warning: null,
  };
}

function scoreMapForRegime(map: AseWorldAtlasMap, regime: string): number {
  const gc = map.grid_counts ?? {};
  const evLen = map.regime_evidence?.[regime]?.length ?? 0;
  switch (regime) {
    case "zero_g_space":
      return (gc.space ?? 0) * 3 + (gc.lunar ?? 0) * 2 + evLen;
    case "underground_rad_cave":
      return (gc.underworld ?? 0) * 2 + (gc.cave ?? 0) + evLen;
    case "deep_ocean":
      return (gc.ocean ?? 0) * 2 + (gc.underworld ?? 0) + evLen;
    case "clouds_sky":
      return (gc.sky_lighting ?? 0) * 2 + (gc.far ?? 0) + evLen;
    case "dense_foliage_base":
      return (gc.foliage ?? 0) * 3 + (gc.near ?? 0) + evLen;
    case "boss_arena_instance":
      return (gc.boss ?? 0) * 2 + evLen;
    default:
      return evLen * 10 + (map.submap_count ?? 0);
  }
}

export function buildAseRegimeCoveringSet(
  atlas: AseWorldAtlas,
  opts: {
    mapFilter?: string;
    regimeFilter?: string;
    atlasSource?: "atlas" | "fallback_schema";
    atlasPath?: string;
    warning?: string | null;
  } = {},
): AseRegimeCoveringSetPlan {
  const mapFilterLower = opts.mapFilter?.trim().toLowerCase();
  const regimeFilterLower =
    opts.regimeFilter && opts.regimeFilter !== "all" ? opts.regimeFilter.trim().toLowerCase() : undefined;

  const installedMaps = atlas.maps.filter((m) => {
    if (!m.installed) return false;
    if (mapFilterLower && m.map_name.toLowerCase() !== mapFilterLower) return false;
    return true;
  });

  // Collect all regimes present in the atlas (ordered canonically, plus any unseen future regimes).
  const regimeSet = new Set<string>();
  for (const r of CANONICAL_REGIME_ORDER) {
    if (
      installedMaps.some((m) => m.regimes.includes(r)) ||
      (installedMaps.length === 0 && opts.atlasSource === "fallback_schema" && CANONICAL_REGIME_ORDER.indexOf(r) < 5)
    ) {
      regimeSet.add(r);
    }
  }
  for (const m of installedMaps) {
    for (const r of m.regimes) regimeSet.add(r);
  }

  const probes: AseRegimeProbeSpec[] = [];
  const coveringSet = new Set<string>();

  for (const regime of regimeSet) {
    if (regimeFilterLower && regime.toLowerCase() !== regimeFilterLower) continue;

    const matching = installedMaps
      .filter((m) => m.regimes.includes(regime))
      .sort((a, b) => {
        const diff = scoreMapForRegime(b, regime) - scoreMapForRegime(a, regime);
        if (diff !== 0) return diff;
        if (b.submap_count !== a.submap_count) return b.submap_count - a.submap_count;
        return a.map_name.localeCompare(b.map_name);
      });

    const best = matching[0] ?? null;
    if (best) coveringSet.add(best.map_name);

    probes.push({
      regime,
      title: REGIME_TITLES[regime] ?? regime,
      recommendedMap: best ? best.map_name : null,
      installedMaps: matching.map((m) => m.map_name),
      detectedGrids: best ? [...best.detected_grids] : [],
      evidenceSubmaps: best?.regime_evidence?.[regime] ? [...best.regime_evidence[regime]] : [],
      worldSettingsOverride: best ? best.world_settings_override : null,
      layer2Traps: LAYER2_CONSERVATION_TRAPS,
      layer3OracleGates: LAYER3_ORACLE_GATES,
    });
  }

  return {
    event: "ase_grind_regimes_dry_run",
    schema: 1,
    atlasSource: opts.atlasSource ?? "atlas",
    atlasPath: normalizeSourcePath(opts.atlasPath ?? DEFAULT_ATLAS_PATH),
    warning: opts.warning ?? null,
    mapsInstalled: atlas.summary.maps_installed,
    mapsTotal: atlas.summary.maps_total,
    totalOfficialUmaps: atlas.summary.total_official_umaps,
    worldSettingsOverrides: atlas.summary.world_settings_overrides,
    regimesCount: probes.length,
    coveringMaps: [...coveringSet].sort(),
    probes,
  };
}

export function formatRegimeCoveringSet(plan: AseRegimeCoveringSetPlan): string {
  const lines: string[] = [];
  lines.push(
    `ASE Extreme-Regime Covering Set (${plan.regimesCount} regimes | ${plan.mapsInstalled}/${plan.mapsTotal} maps installed | ${plan.totalOfficialUmaps} official .umaps | ${plan.worldSettingsOverrides} WorldSettingsOverrides)`,
  );
  lines.push(`Atlas: ${plan.atlasPath} [${plan.atlasSource}]`);
  if (plan.warning) {
    lines.push(`WARN: ${plan.warning}`);
  }
  lines.push(
    `Covering Maps (${plan.coveringMaps.length}): ${plan.coveringMaps.length > 0 ? plan.coveringMaps.join(", ") : "(none installed)"}`,
  );
  lines.push("");
  for (const p of plan.probes) {
    const rec = p.recommendedMap ?? "(fallback-unscanned)";
    const others = p.installedMaps.length > 0 ? p.installedMaps.join(", ") : "none";
    const ev = p.evidenceSubmaps.length > 0 ? p.evidenceSubmaps.slice(0, 3).join(", ") : "n/a";
    lines.push(
      `  ${p.regime.padEnd(23)} -> ${rec.padEnd(12)} | grids=[${p.detectedGrids.join(",")}] | maps=[${others}] | evidence=[${ev}]`,
    );
  }
  lines.push("");
  lines.push(`Layer-2 Conservation Traps (${LAYER2_CONSERVATION_TRAPS.length}): ${LAYER2_CONSERVATION_TRAPS.join(", ")}`);
  lines.push(`Layer-3 Differential Gates (${LAYER3_ORACLE_GATES.length}): ${LAYER3_ORACLE_GATES.join(", ")}`);
  return lines.join("\n");
}

// ============================================================================
// Layer 3 + 4 Stock-vs-Patched A/B (`bun tools/grind.ts --ab`)
// ============================================================================

export const DEFAULT_AB_MAP = "TheIsland";
/** HighResShot captures per arm: T0 for the tile diff, T10 (~0.6 s later) for motion parity. */
export const AB_ARM_ORDER = ["stockA", "patchedB", "stockA2"] as const;
export type AbArmName = (typeof AB_ARM_ORDER)[number];

export interface AseAbArm {
  name: AbArmName;
  env: Record<string, string>;
  overrideFile: string;
  captures: string[];
}

export interface AseAbProbe {
  map: string;
  regimes: string[];
  evidenceSubmaps: string[];
  arms: AseAbArm[];
}

export interface AseAbBisectPlan {
  enabled: boolean;
  candidates: string[];
  maxSteps: number;
  /** Offline self-check: every candidate injected as the culprit and isolated by the real bisector. */
  selfCheck: { candidates: number; isolated: number; maxStepsUsed: number; misses: string[] } | null;
}

export interface AseAbPlan {
  event: "ase_grind_ab_dry_run";
  schema: 1;
  regimesEnabled: boolean;
  atlasSource: "atlas" | "fallback_schema" | "not_used";
  atlasPath: string | null;
  warning: string | null;
  regimesCovered: number;
  coveringMaps: string[];
  optRegistry: {
    source: string;
    count: number;
    hotToggle: number;
    bootOnly: number;
    parityScopeIds: string[];
    tier2OptInIds: string[];
    bootOnlyIds: string[];
  };
  stockEnv: Record<string, string>;
  patchedEnv: Record<string, string>;
  probes: AseAbProbe[];
  bisect: AseAbBisectPlan;
  layer2Traps: readonly string[];
  layer3Gates: readonly string[];
  steps: string[];
}

/** Stock arm: every registry opt off. */
export function abStockEnv(): Record<string, string> {
  return { ARK_ALL_OPTS: "0" };
}

/** Patched arm: every Tier0/Tier1 opt on; Tier2OptIn (visible by design) stays off so parity compares like for like. */
export function abPatchedEnv(registry: readonly OptRegistryEntry[]): Record<string, string> {
  const tier2 = registry.filter((e) => e.tier === "Tier2OptIn").map((e) => e.id);
  return tier2.length > 0 ? { ARK_ALL_OPTS: "1", ARK_OPT_DISABLE: tier2.join(",") } : { ARK_ALL_OPTS: "1" };
}

function abArms(registry: readonly OptRegistryEntry[]): AseAbArm[] {
  return AB_ARM_ORDER.map((name) => {
    const env = name === "patchedB" ? abPatchedEnv(registry) : abStockEnv();
    return {
      name,
      env,
      overrideFile: formatOverrideFile(env, `grind --ab arm ${name}`),
      captures: name === "stockA2" ? [`${name}.bmp`] : [`${name}.bmp`, `${name}10.bmp`],
    };
  });
}

/** Run the real bisector against every possible single culprit (no game, milliseconds). */
export async function selfCheckBisector(
  registry: readonly OptRegistryEntry[],
  candidates: readonly OptRegistryEntry[],
): Promise<NonNullable<AseAbBisectPlan["selfCheck"]>> {
  let isolated = 0;
  let maxStepsUsed = 0;
  const misses: string[] = [];
  const candidateIndices = candidates.map((c) => c.index);
  for (const culprit of candidates) {
    const res = await bisectCulpritOpt(registry, ({ effectiveIds }) => effectiveIds.includes(culprit.id), { candidateIndices });
    maxStepsUsed = Math.max(maxStepsUsed, res.steps);
    if (res.culprit?.id === culprit.id) isolated++;
    else misses.push(culprit.id);
  }
  return { candidates: candidates.length, isolated, maxStepsUsed, misses };
}

export async function buildAseAbPlan(opts: {
  regimes: boolean;
  bisect: boolean;
  map?: string;
  atlasPath?: string;
  registry?: OptRegistryEntry[];
}): Promise<AseAbPlan> {
  const registry = opts.registry ?? loadOptRegistryFromSource();
  assertTopologicalOrder(registry);
  const candidates = hotToggleCandidates(registry).filter((e) => e.tier !== "Tier2OptIn");
  const maxSteps = candidates.length > 0 ? Math.ceil(Math.log2(candidates.length)) : 0;

  let probes: AseAbProbe[];
  let atlasSource: AseAbPlan["atlasSource"] = "not_used";
  let atlasPath: string | null = null;
  let warning: string | null = null;
  let regimesCovered = 0;
  if (opts.regimes) {
    const loaded = loadAseWorldAtlas(opts.atlasPath ?? DEFAULT_ATLAS_PATH);
    const cover = buildAseRegimeCoveringSet(loaded.atlas, {
      mapFilter: opts.map,
      atlasSource: loaded.source,
      atlasPath: loaded.atlasPath,
      warning: loaded.warning,
    });
    atlasSource = loaded.source;
    atlasPath = cover.atlasPath;
    warning = cover.warning;
    regimesCovered = cover.probes.filter((p) => p.recommendedMap).length;
    probes = cover.coveringMaps.map((map) => {
      const mine = cover.probes.filter((p) => p.recommendedMap === map);
      return {
        map,
        regimes: mine.map((p) => p.regime),
        evidenceSubmaps: [...new Set(mine.flatMap((p) => p.evidenceSubmaps.slice(0, 3)))],
        arms: abArms(registry),
      };
    });
  } else {
    probes = [{ map: opts.map ?? DEFAULT_AB_MAP, regimes: [], evidenceSubmaps: [], arms: abArms(registry) }];
  }

  return {
    event: "ase_grind_ab_dry_run",
    schema: 1,
    regimesEnabled: opts.regimes,
    atlasSource,
    atlasPath,
    warning,
    regimesCovered,
    coveringMaps: probes.map((p) => p.map),
    optRegistry: {
      source: normalizeSourcePath(path.relative(REPO_ROOT, DEFAULT_OPT_REGISTRY_RS)),
      count: registry.length,
      hotToggle: registry.filter((e) => e.reloadScope === "HotToggle").length,
      bootOnly: registry.filter((e) => e.reloadScope === "BootOnly").length,
      parityScopeIds: registry.filter((e) => e.tier !== "Tier2OptIn").map((e) => e.id),
      tier2OptInIds: registry.filter((e) => e.tier === "Tier2OptIn").map((e) => e.id),
      bootOnlyIds: registry.filter((e) => e.reloadScope === "BootOnly").map((e) => e.id),
    },
    stockEnv: abStockEnv(),
    patchedEnv: abPatchedEnv(registry),
    probes,
    bisect: {
      enabled: opts.bisect,
      candidates: candidates.map((c) => c.id),
      maxSteps,
      selfCheck: opts.bisect ? await selfCheckBisector(registry, candidates) : null,
    },
    layer2Traps: LAYER2_TRAP_CODES,
    layer3Gates: LAYER3_ORACLE_GATES,
    steps: [
      "per map: one bench/run.ts session (no relaunch between arms); BootOnly opts stay at their launch state in every arm",
      `per arm: write ${OPT_OVERRIDE_FILE_NAME} next to ShooterGame.exe, hot-swap the payload (activation re-reads it), settle, HighResShot T0 + T10 (~0.6 s)`,
      "arms run stockA -> patchedB -> stockA2 at equal gaps; noise floor = stockA vs stockA2",
      "gate: worst 8x8/4x4 tile diff vs both stock neighbours, motion-delta parity, 0 Layer-2 traps in ark-render-diag.jsonl",
      opts.bisect
        ? `on FAIL: bisect ${candidates.length} HotToggle Tier0/Tier1 opts in <= ${maxSteps} hot-swaps via ARK_OPT_BISECT_MASK`
        : "on FAIL: rerun with --bisect to isolate the culprit opt",
    ],
  };
}

export function formatAseAbPlan(plan: AseAbPlan): string {
  const lines: string[] = [];
  lines.push(
    `ASE stock-vs-patched A/B (${plan.probes.length} map${plan.probes.length === 1 ? "" : "s"}${plan.regimesEnabled ? `, ${plan.regimesCovered} regimes` : ""} | OPT_REGISTRY ${plan.optRegistry.count} opts: ${plan.optRegistry.hotToggle} HotToggle, ${plan.optRegistry.bootOnly} BootOnly)`,
  );
  if (plan.warning) lines.push(`WARN: ${plan.warning}`);
  lines.push(`stock   env: ${Object.entries(plan.stockEnv).map(([k, v]) => `${k}=${v}`).join(" ")}`);
  lines.push(`patched env: ${Object.entries(plan.patchedEnv).map(([k, v]) => `${k}=${v}`).join(" ")}`);
  lines.push("");
  for (const p of plan.probes) {
    lines.push(`  ${p.map.padEnd(12)} regimes=[${p.regimes.join(", ")}] evidence=[${p.evidenceSubmaps.slice(0, 3).join(", ")}]`);
  }
  lines.push("");
  const b = plan.bisect;
  lines.push(`Bisect: ${b.enabled ? "on" : "off"} | ${b.candidates.length} candidates | <= ${b.maxSteps} hot-swaps`);
  if (b.selfCheck) {
    lines.push(
      `  self-check: ${b.selfCheck.isolated}/${b.selfCheck.candidates} culprits isolated, max ${b.selfCheck.maxStepsUsed} steps${b.selfCheck.misses.length ? `, MISSED [${b.selfCheck.misses.join(", ")}]` : ""}`,
    );
  }
  lines.push("");
  for (const [i, s] of plan.steps.entries()) lines.push(`${i + 1}. ${s}`);
  return lines.join("\n");
}

export interface AseAbFramesVerdict {
  event: "ase_grind_ab_frames";
  dir: string;
  missing: string[];
  result: AbaParityResult;
}

/** Judge one captured A/B/A2 set offline: `<dir>/{stockA,stockA10,patchedB,patchedB10,stockA2}.bmp|png` + `ark-render-diag.jsonl`. */
export function evaluateAbFramesDir(dir: string): AseAbFramesVerdict {
  const missing: string[] = [];
  const load = (name: string): DecodedRgbaImage | null => {
    for (const ext of [".bmp", ".png"]) {
      const p = path.join(dir, name + ext);
      if (existsSync(p)) return loadImageRgba(p);
    }
    missing.push(name);
    return null;
  };
  const frames: AbaParityFrames = {
    stockA: load("stockA"),
    stockA10: load("stockA10"),
    patchedB: load("patchedB"),
    patchedB10: load("patchedB10"),
    stockA2: load("stockA2"),
  };
  const diagPath = path.join(dir, "ark-render-diag.jsonl");
  let traps: Layer2TrapParseResult | null = null;
  if (existsSync(diagPath)) traps = parseLayer2Traps(readFileSync(diagPath, "utf8"));
  else missing.push("ark-render-diag.jsonl");
  return { event: "ase_grind_ab_frames", dir: normalizeSourcePath(dir), missing, result: evaluateAbaParity(frames, traps) };
}

// ============================================================================
// CLI Parsing & Entry Point
// ============================================================================

export interface ParsedGrindCli {
  command: "report" | "seed-ledger" | "server" | "client" | "regimes" | "ab" | "help";
  diff: boolean;
  json: boolean;
  dryRun: boolean;
  ledgerPath: string;
  atlasPath: string;
  regime?: string;
  tier: GrindTierArg;
  saveDir: string;
  sampleSec?: number;
  map?: string;
  renderer: AseRenderer;
  arkstreamUrl: string | null;
  tag?: string;
  /** `--ab`: cover every extreme regime with the atlas's minimal map set. */
  regimes: boolean;
  /** `--ab`: plan (and self-check) the O(log N) culprit bisection. */
  bisect: boolean;
  /** `--ab`: judge an already captured A/B/A2 frame set offline. */
  framesDir?: string;
}

export function parseGrindArgs(argv: string[]): ParsedGrindCli {
  const cmdRaw = argv[0] ?? "report";
  let command: ParsedGrindCli["command"];
  let startIdx = 1;
  if (cmdRaw === "--help" || cmdRaw === "-h" || cmdRaw === "help") {
    command = "help";
  } else if (
    cmdRaw === "report" ||
    cmdRaw === "seed-ledger" ||
    cmdRaw === "server" ||
    cmdRaw === "client" ||
    cmdRaw === "regimes" ||
    cmdRaw === "ab"
  ) {
    command = cmdRaw;
  } else if (cmdRaw.startsWith("-")) {
    command = "report";
    startIdx = 0;
  } else {
    throw new Error(`unknown subcommand '${cmdRaw}' (expected: report | seed-ledger | server | client | regimes | ab | --ab)`);
  }

  let diff = false;
  let json = false;
  let dryRun = false;
  let ledgerPath = DEFAULT_LEDGER_PATH;
  let atlasPath = DEFAULT_ATLAS_PATH;
  let regime: string | undefined;
  let tier: GrindTierArg = "all";
  let saveDir = "ArkBench";
  let sampleSec: number | undefined;
  let map: string | undefined;
  let renderer: AseRenderer = "d3d11";
  let arkstreamUrl: string | null = null;
  let tag: string | undefined;
  let regimes = false;
  let bisect = false;
  let framesDir: string | undefined;

  for (let i = startIdx; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Error(`missing value for ${a}`);
      return v;
    };
    if (a === "--diff") diff = true;
    else if (a === "--json") json = true;
    else if (a === "--dry-run") dryRun = true;
    else if (a === "--ledger") ledgerPath = path.resolve(next());
    else if (a === "--atlas") atlasPath = path.resolve(next());
    else if (a === "--regime") regime = next();
    else if (a === "--tier") {
      const t = next();
      if (t !== "idle" && t !== "load" && t !== "heavy" && t !== "all") {
        throw new Error(`invalid --tier '${t}' (expected idle|load|heavy|all)`);
      }
      tier = t;
    } else if (a === "--save-dir") saveDir = next();
    else if (a === "--sample-sec") {
      const n = Number(next());
      if (!Number.isFinite(n) || n < 1 || n > 600) {
        throw new Error(`invalid --sample-sec '${n}' (expected 1..600)`);
      }
      sampleSec = n;
    } else if (a === "--map") map = next();
    else if (a === "--renderer") {
      const r = next();
      if (r !== "d3d11" && r !== "vulkan" && r !== "headless") {
        throw new Error(`invalid --renderer '${r}' (expected d3d11|vulkan|headless)`);
      }
      renderer = r;
    } else if (a === "--arkstream") arkstreamUrl = next();
    else if (a === "--tag") tag = next();
    else if (a === "--ab") command = "ab";
    else if (a === "--regimes") regimes = true;
    else if (a === "--bisect") bisect = true;
    else if (a === "--frames") framesDir = path.resolve(next());
    else if (a === "--help" || a === "-h") command = "help";
    else throw new Error(`unknown flag '${a}'`);
  }

  return {
    command,
    diff,
    json,
    dryRun,
    ledgerPath,
    atlasPath,
    regime,
    tier,
    saveDir,
    sampleSec,
    map,
    renderer,
    arkstreamUrl,
    tag,
    regimes,
    bisect,
    framesDir,
  };
}

const HELP_TEXT = [
  "Usage:",
  "  bun tools/grind.ts report [--diff] [--json] [--ledger <path>]",
  "  bun tools/grind.ts seed-ledger [--ledger <path>] [--dry-run]",
  "  bun tools/grind.ts server --tier <idle|load|heavy|all> [--map TheIsland|Gen2] [--save-dir ArkBench] [--sample-sec 15] [--tag <tag>] [--dry-run]",
  "  bun tools/grind.ts client --tier <idle|load|heavy|all> [--renderer d3d11|vulkan|headless] [--arkstream <url>] [--sample-sec <N>] [--tag <tag>] [--dry-run]",
  "  bun tools/grind.ts regimes [--atlas <path>] [--map <Map>] [--regime <id|all>] [--json] [--dry-run]",
  "  bun tools/grind.ts --ab [--regimes] [--bisect] [--map <Map>] [--atlas <path>] [--frames <dir>] [--dry-run] [--json]",
].join("\n");

if (import.meta.main) {
  try {
    const parsed = parseGrindArgs(process.argv.slice(2));
    if (parsed.command === "help") {
      console.log(HELP_TEXT);
      process.exit(0);
    }

    if (parsed.command === "report") {
      const records = loadLedger(parsed.ledgerPath);
      const report = buildMatrixReport(records, parsed.ledgerPath);
      if (parsed.json) {
        console.log(JSON.stringify(report, null, 2));
      } else {
        console.log(formatMatrixReport(report, { diff: parsed.diff }));
      }
      process.exit(0);
    }

    if (parsed.command === "seed-ledger") {
      const records = collectSeedRecords();
      if (parsed.dryRun) {
        console.log(JSON.stringify({ event: "seed_dry_run", count: records.length, records }, null, 2));
        process.exit(0);
      }
      const res = appendLedgerRecords(parsed.ledgerPath, records, { dedup: true });
      console.log(
        `Seeded ${parsed.ledgerPath}: +${res.added} added, ${res.skipped} already present (${res.total} total records).`,
      );
      process.exit(0);
    }

    if (parsed.command === "server") {
      const plans = expandTiers(parsed.tier).map((tier) =>
        buildAseServerTierPlan({
          tier,
          map: parsed.map,
          saveDir: parsed.saveDir,
          sampleSec: parsed.sampleSec,
        }),
      );
      if (!parsed.dryRun) {
        console.error(
          "Live ASE server grind must run via `bun tools/vps.ts warm up` / `bun tools/bench/run.ts` on an isolated testmap; pass --dry-run to inspect tier plans.",
        );
        process.exit(2);
      }
      console.log(
        JSON.stringify(
          {
            event: "ase_grind_server_dry_run",
            ledgerPath: normalizeSourcePath(parsed.ledgerPath),
            tiers: plans,
          },
          null,
          2,
        ),
      );
      process.exit(0);
    }

    if (parsed.command === "client") {
      const plans = expandTiers(parsed.tier).map((tier) =>
        buildAseClientTierPlan({
          tier,
          renderer: parsed.renderer,
          arkstreamUrl: parsed.arkstreamUrl,
          sampleSec: parsed.sampleSec,
        }),
      );
      if (!parsed.dryRun) {
        console.error(
          "Live ASE client grind must run through `bun tools/bench/run.ts` while no game is running; pass --dry-run to inspect tier plans.",
        );
        process.exit(2);
      }
      console.log(
        JSON.stringify(
          {
            event: "ase_grind_client_dry_run",
            ledgerPath: normalizeSourcePath(parsed.ledgerPath),
            tiers: plans,
          },
          null,
          2,
        ),
      );
      process.exit(0);
    }

    if (parsed.command === "ab") {
      if (parsed.framesDir) {
        const verdict = evaluateAbFramesDir(parsed.framesDir);
        if (parsed.json) console.log(JSON.stringify(verdict, null, 2));
        else {
          console.log(`A/B frames ${verdict.dir}: ${verdict.result.verdict.pass ? "PASS" : "FAIL"}`);
          for (const f of verdict.result.verdict.failures) console.log(`  - ${f}`);
        }
        process.exit(verdict.result.verdict.pass ? 0 : 1);
      }
      const plan = await buildAseAbPlan({
        regimes: parsed.regimes,
        bisect: parsed.bisect,
        map: parsed.map,
        atlasPath: parsed.atlasPath,
      });
      if (!parsed.dryRun) {
        console.error(
          "Live ASE stock-vs-patched A/B must run through `bun tools/bench/run.ts` while no game is running; pass --dry-run to inspect the plan or --frames <dir> to judge captured frames.",
        );
        process.exit(2);
      }
      if (parsed.json) console.log(JSON.stringify(plan, null, 2));
      else console.log(formatAseAbPlan(plan));
      const sc = plan.bisect.selfCheck;
      process.exit(sc && sc.misses.length > 0 ? 1 : 0);
    }

    if (parsed.command === "regimes") {
      const loaded = loadAseWorldAtlas(parsed.atlasPath);
      const plan = buildAseRegimeCoveringSet(loaded.atlas, {
        mapFilter: parsed.map,
        regimeFilter: parsed.regime,
        atlasSource: loaded.source,
        atlasPath: loaded.atlasPath,
        warning: loaded.warning,
      });
      if (!parsed.dryRun) {
        console.error(
          "Live ASE extreme-regime differential probes must run through `bun tools/bench/run.ts` while no game is running; pass --dry-run to inspect the covering set.",
        );
        process.exit(2);
      }
      if (parsed.json) {
        console.log(JSON.stringify(plan, null, 2));
      } else {
        console.log(formatRegimeCoveringSet(plan));
      }
      process.exit(0);
    }
  } catch (err) {
    console.error(`grind error: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(2);
  }
}

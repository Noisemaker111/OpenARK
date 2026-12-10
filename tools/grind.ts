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

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_LEDGER_PATH = path.join(REPO_ROOT, "history", "grind-ledger.jsonl");
export const DEFAULT_ATLAS_PATH = path.join(REPO_ROOT, "target", "pdbscan-index", "ase-world-atlas.json");

export type GrindSide = "client" | "server";
export type GrindTier = "idle" | "load" | "heavy";
export type GrindTierArg = GrindTier | "all";
export type CellKey = `${GrindSide}:${GrindTier}`;
export type AseRenderer = "d3d11" | "vulkan" | "headless";

export const ALL_CELLS: ReadonlyArray<{ side: GrindSide; tier: GrindTier; key: CellKey }> = [
  { side: "client", tier: "idle", key: "client:idle" },
  { side: "client", tier: "load", key: "client:load" },
  { side: "client", tier: "heavy", key: "client:heavy" },
  { side: "server", tier: "idle", key: "server:idle" },
  { side: "server", tier: "load", key: "server:load" },
  { side: "server", tier: "heavy", key: "server:heavy" },
];

export interface GpuPassesBreakdown {
  active?: boolean;
  frames?: number;
  baseNaniteMs?: number;
  shadowsMs?: number;
  lumenGiMs?: number;
  lumenReflMs?: number;
  cloudsMs?: number;
  fogWaterMs?: number;
  dlssPostMs?: number;
  otherMs?: number;
  asyncMs?: number;
  sumGfxMs?: number;
}

export interface GrindGpuMetrics {
  ms: number | null;
  vramMb: number | null;
  vramBudgetMb: number | null;
  spillMb: number | null;
  passes?: GpuPassesBreakdown | null;
}

export interface GrindRamMetrics {
  wsMb: number | null;
  privMb: number | null;
  peakWsMb: number | null;
}

export interface GrindCpuMetrics {
  pct: number | null;
  cores: number | null;
  gtMs: number | null;
  rtMs: number | null;
  rhiMs: number | null;
  gtCpuPct?: number | null;
}

export interface GrindFpsMetrics {
  mean: number | null;
  p50Ms: number | null;
  p95Ms: number | null;
  low1Pct: number | null;
  maxMs: number | null;
  hitches25: number | null;
  stalls: number | null;
}

export interface GrindLatencyMetrics {
  frameP50Ms: number | null;
  streamP50Us: number | null;
  streamP95Us: number | null;
  streamMbS: number | null;
  wanRttMs: number | null;
  saveWorldMs: number | null;
  rconMs: number | null;
}

/** Unified ASE/ASA ledger record schema (`history/grind-ledger.jsonl`). */
export interface GrindRecord {
  ts: string;
  commit: string;
  side: GrindSide;
  tier: GrindTier;
  tag: string;
  source: string;
  gpu: GrindGpuMetrics;
  ram: GrindRamMetrics;
  cpu: GrindCpuMetrics;
  fps: GrindFpsMetrics;
  latency: GrindLatencyMetrics;
}

export interface CellTargets {
  minFps: number;
  stretchFps?: number;
  maxVramMb?: number;
  maxSpillMb?: number;
  maxRamMb: number;
  maxCpuPct?: number;
  maxGpuMs?: number;
  maxHitches25?: number;
  maxStalls?: number;
  maxSaveWorldMs?: number;
  maxStreamP50Us?: number;
  maxStreamMbS?: number;
}

/** Permanent performance targets per matrix cell (aligned with ASA grind targets). */
export const CELL_TARGETS: Record<CellKey, CellTargets> = {
  "client:idle": {
    minFps: 100,
    stretchFps: 200,
    maxVramMb: 4096,
    maxSpillMb: 256,
    maxRamMb: 4096,
    maxGpuMs: 5.0,
    maxHitches25: 0,
  },
  "client:load": {
    minFps: 100,
    stretchFps: 200,
    maxVramMb: 4096,
    maxSpillMb: 256,
    maxRamMb: 4096,
    maxGpuMs: 10.0,
    maxHitches25: 0,
    maxStreamP50Us: 500,
    maxStreamMbS: 20,
  },
  "client:heavy": {
    minFps: 100,
    maxVramMb: 4096,
    maxSpillMb: 256,
    maxRamMb: 4096,
    maxGpuMs: 10.0,
    maxHitches25: 5,
    maxStreamP50Us: 500,
    maxStreamMbS: 20,
  },
  "server:idle": {
    minFps: 29.8,
    stretchFps: 30,
    maxRamMb: 1536,
    maxCpuPct: 5,
    maxStalls: 0,
    maxSaveWorldMs: 20,
  },
  "server:load": {
    minFps: 29.8,
    stretchFps: 120,
    maxRamMb: 2560,
    maxCpuPct: 15,
    maxStalls: 0,
    maxSaveWorldMs: 50,
  },
  "server:heavy": {
    minFps: 29.8,
    stretchFps: 120,
    maxRamMb: 2560,
    maxCpuPct: 35,
    maxStalls: 0,
    maxSaveWorldMs: 100,
  },
};

export interface MetricDelta {
  key: string;
  label: string;
  unit: string;
  direction: "higher" | "lower";
  from: number | null;
  to: number | null;
  diff: number | null;
  pct: number | null;
  improved: boolean | null;
}

export interface CellGapItem {
  metric: string;
  actual: number;
  target: number;
  unit: string;
  gapScore: number;
  summary: string;
}

export interface CellReport {
  side: GrindSide;
  tier: GrindTier;
  key: CellKey;
  status: "pass" | "gap" | "pending";
  count: number;
  targets: CellTargets;
  baseline: GrindRecord | null;
  previous: GrindRecord | null;
  latest: GrindRecord | null;
  diffVsBaseline: MetricDelta[];
  diffVsPrevious: MetricDelta[];
  gaps: CellGapItem[];
  totalGapScore: number;
  worstGap: CellGapItem | null;
}

export interface GrindMatrixReport {
  ts: string;
  ledgerPath: string;
  totalRecords: number;
  measuredCells: number;
  pendingCells: CellKey[];
  cells: CellReport[];
  priorityCell: CellKey | null;
  priorityReason: string;
}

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

function round(v: number, digits = 2): number {
  const f = 10 ** digits;
  return Math.round(v * f) / f;
}

function isFiniteNum(v: unknown): v is number {
  return typeof v === "number" && Number.isFinite(v);
}

export function normalizeSourcePath(src: string): string {
  return src.replace(/\\/g, "/").trim();
}

export function recordDedupKey(rec: Pick<GrindRecord, "side" | "tier" | "tag" | "source">): string {
  return `${rec.side}|${rec.tier}|${rec.tag}|${normalizeSourcePath(rec.source)}`;
}

export function expandTiers(tier: GrindTierArg): GrindTier[] {
  if (tier === "all") return ["idle", "load", "heavy"];
  return [tier];
}

export function validateSaveDirName(saveDir: string): { ok: true; value: string } | { ok: false; reason: string } {
  const trimmed = saveDir.trim();
  if (!trimmed) return { ok: false, reason: "save-dir cannot be empty" };
  if (!/^[A-Za-z0-9_-]{3,48}$/.test(trimmed)) {
    return {
      ok: false,
      reason: `save-dir '${saveDir}' must be 3-48 alphanumeric/_/- characters (no path separators)`,
    };
  }
  const forbidden = new Set([
    "savedarks",
    "theisland",
    "ragnarok",
    "aberration",
    "extinction",
    "gen1",
    "gen2",
    "live",
    "prod",
    "production",
  ]);
  if (forbidden.has(trimmed.toLowerCase())) {
    return {
      ok: false,
      reason: `save-dir '${saveDir}' is forbidden — benchmarks must use an isolated save folder (e.g. ArkBench)`,
    };
  }
  return { ok: true, value: trimmed };
}

export function getHeadCommitShort(repoRoot = REPO_ROOT): string {
  try {
    const res = Bun.spawnSync(["git", "-C", repoRoot, "rev-parse", "--short", "HEAD"]);
    if (res.exitCode === 0) {
      const sha = res.stdout.toString().trim();
      if (sha) return sha;
    }
  } catch {}
  return "unknown";
}

// ============================================================================
// Schema Validation & Ledger I/O (1:1 identical with asa-render)
// ============================================================================

export function validateGrindRecord(raw: unknown): { ok: true; record: GrindRecord } | { ok: false; error: string } {
  if (!raw || typeof raw !== "object") {
    return { ok: false, error: "record must be an object" };
  }
  const r = raw as Record<string, unknown>;
  if (typeof r.ts !== "string" || !r.ts.trim()) return { ok: false, error: "missing or empty ts" };
  if (typeof r.commit !== "string" || !r.commit.trim()) return { ok: false, error: "missing or empty commit" };
  if (r.side !== "client" && r.side !== "server") return { ok: false, error: `invalid side '${String(r.side)}'` };
  if (r.tier !== "idle" && r.tier !== "load" && r.tier !== "heavy") {
    return { ok: false, error: `invalid tier '${String(r.tier)}'` };
  }
  if (typeof r.tag !== "string" || !r.tag.trim()) return { ok: false, error: "missing or empty tag" };
  if (typeof r.source !== "string" || !r.source.trim()) return { ok: false, error: "missing or empty source" };

  for (const section of ["gpu", "ram", "cpu", "fps", "latency"] as const) {
    if (!r[section] || typeof r[section] !== "object") {
      return { ok: false, error: `missing section '${section}'` };
    }
    const obj = r[section] as Record<string, unknown>;
    for (const [k, v] of Object.entries(obj)) {
      if (v === null || v === undefined) continue;
      if (section === "gpu" && k === "passes") {
        if (typeof v !== "object") return { ok: false, error: "gpu.passes must be an object or null" };
        continue;
      }
      if (typeof v !== "number" || !Number.isFinite(v)) {
        return { ok: false, error: `invalid numeric value at ${section}.${k}: ${String(v)}` };
      }
    }
  }

  return { ok: true, record: r as unknown as GrindRecord };
}

export function loadLedger(ledgerPath = DEFAULT_LEDGER_PATH): GrindRecord[] {
  if (!existsSync(ledgerPath)) return [];
  const text = readFileSync(ledgerPath, "utf8");
  const out: GrindRecord[] = [];
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || !line.startsWith("{")) continue;
    try {
      const parsed = JSON.parse(line);
      const checked = validateGrindRecord(parsed);
      if (checked.ok) out.push(checked.record);
    } catch {
      // Skip malformed trailing/corrupt lines defensively without crashing reporter.
    }
  }
  return out;
}

export function appendLedgerRecords(
  ledgerPath: string,
  records: GrindRecord[],
  opts: { dedup?: boolean } = {},
): { added: number; skipped: number; total: number } {
  const existing = loadLedger(ledgerPath);
  const seen = new Set(existing.map((r) => recordDedupKey(r)));
  const toWrite: GrindRecord[] = [];
  let skipped = 0;

  for (const rec of records) {
    const checked = validateGrindRecord(rec);
    if (!checked.ok) {
      throw new Error(`refusing to write invalid GrindRecord (${rec.side}:${rec.tier}:${rec.tag}): ${checked.error}`);
    }
    const normalized: GrindRecord = {
      ...checked.record,
      source: normalizeSourcePath(checked.record.source),
    };
    const key = recordDedupKey(normalized);
    if (opts.dedup && seen.has(key)) {
      skipped++;
      continue;
    }
    seen.add(key);
    toWrite.push(normalized);
  }

  if (toWrite.length > 0) {
    mkdirSync(path.dirname(path.resolve(ledgerPath)), { recursive: true });
    const payload = toWrite.map((r) => JSON.stringify(r)).join("\n") + "\n";
    appendFileSync(ledgerPath, payload, "utf8");
  }

  return { added: toWrite.length, skipped, total: existing.length + toWrite.length };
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
  const mk = (
    key: string,
    label: string,
    unit: string,
    direction: "higher" | "lower",
    a: number | null | undefined,
    b: number | null | undefined,
  ): MetricDelta => {
    const av = isFiniteNum(a) ? a : null;
    const bv = isFiniteNum(b) ? b : null;
    if (av === null || bv === null) {
      return { key, label, unit, direction, from: av, to: bv, diff: null, pct: null, improved: null };
    }
    const diff = round(bv - av, 2);
    const pct = Math.abs(av) > 1e-6 ? round(((bv - av) / av) * 100, 1) : null;
    const improved = Math.abs(diff) < 1e-6 ? null : direction === "higher" ? diff > 0 : diff < 0;
    return { key, label, unit, direction, from: av, to: bv, diff, pct, improved };
  };

  if (to.side === "client") {
    return [
      mk("fps", "FPS", "fps", "higher", from.fps.mean, to.fps.mean),
      mk("low1", "1% Low", "fps", "higher", from.fps.low1Pct, to.fps.low1Pct),
      mk("gpuMs", "GPU", "ms", "lower", from.gpu.ms, to.gpu.ms),
      mk("vramMb", "VRAM", "MB", "lower", from.gpu.vramMb, to.gpu.vramMb),
      mk("wsMb", "RAM WS", "MB", "lower", from.ram.wsMb, to.ram.wsMb),
      mk("gtMs", "GT", "ms", "lower", from.cpu.gtMs, to.cpu.gtMs),
      mk("rtMs", "RT", "ms", "lower", from.cpu.rtMs, to.cpu.rtMs),
      mk("cpuCores", "CPU", "cores", "lower", from.cpu.cores, to.cpu.cores),
      mk("frameP50Ms", "Frame p50", "ms", "lower", from.latency.frameP50Ms, to.latency.frameP50Ms),
      mk("streamP50Us", "Stream p50", "us", "lower", from.latency.streamP50Us, to.latency.streamP50Us),
      mk("streamMbS", "Stream", "MB/s", "lower", from.latency.streamMbS, to.latency.streamMbS),
    ];
  }

  return [
    mk("fps", "Tick FPS", "fps", "higher", from.fps.mean, to.fps.mean),
    mk("wsMb", "RAM WS", "MB", "lower", from.ram.wsMb, to.ram.wsMb),
    mk("privMb", "RAM Priv", "MB", "lower", from.ram.privMb, to.ram.privMb),
    mk("cpuPct", "CPU", "%", "lower", from.cpu.pct, to.cpu.pct),
    mk("gtMs", "GT", "ms", "lower", from.cpu.gtMs, to.cpu.gtMs),
    mk("p95Ms", "Tick p95", "ms", "lower", from.fps.p95Ms, to.fps.p95Ms),
    mk("saveWorldMs", "SaveWorld", "ms", "lower", from.latency.saveWorldMs, to.latency.saveWorldMs),
    mk("rconMs", "RCON", "ms", "lower", from.latency.rconMs, to.latency.rconMs),
  ];
}

export function evaluateCellGaps(rec: GrindRecord, targets: CellTargets): CellGapItem[] {
  const gaps: CellGapItem[] = [];

  if (isFiniteNum(rec.fps.mean)) {
    const fpsGoal = targets.stretchFps && rec.side === "client" ? targets.stretchFps : targets.minFps;
    if (rec.fps.mean < targets.minFps) {
      const ratio = round((targets.minFps - rec.fps.mean) / targets.minFps, 3);
      const mult = rec.fps.mean > 0 ? round(fpsGoal / rec.fps.mean, 2) : 99;
      gaps.push({
        metric: "fps",
        actual: rec.fps.mean,
        target: targets.minFps,
        unit: "FPS",
        gapScore: round(ratio * 100, 1),
        summary: `FPS ${rec.fps.mean.toFixed(1)} vs >=${targets.minFps}${targets.stretchFps && rec.side === "client" ? `/${targets.stretchFps}` : ""} (${mult}x to ${fpsGoal})`,
      });
    } else if (targets.stretchFps && rec.side === "client" && rec.fps.mean < targets.stretchFps) {
      const ratio = round(((targets.stretchFps - rec.fps.mean) / targets.stretchFps) * 0.5, 3);
      gaps.push({
        metric: "fps_stretch",
        actual: rec.fps.mean,
        target: targets.stretchFps,
        unit: "FPS",
        gapScore: round(ratio * 100, 1),
        summary: `FPS ${rec.fps.mean.toFixed(1)} vs ${targets.stretchFps} stretch`,
      });
    }
  }

  if (targets.maxGpuMs !== undefined && isFiniteNum(rec.gpu.ms) && rec.gpu.ms > targets.maxGpuMs) {
    const ratio = (rec.gpu.ms - targets.maxGpuMs) / targets.maxGpuMs;
    gaps.push({
      metric: "gpu_ms",
      actual: rec.gpu.ms,
      target: targets.maxGpuMs,
      unit: "ms",
      gapScore: round(ratio * 60, 1),
      summary: `GPU ${rec.gpu.ms.toFixed(2)} ms vs <=${targets.maxGpuMs} ms`,
    });
  }

  if (targets.maxVramMb !== undefined && isFiniteNum(rec.gpu.vramMb) && rec.gpu.vramMb > targets.maxVramMb) {
    const ratio = (rec.gpu.vramMb - targets.maxVramMb) / targets.maxVramMb;
    gaps.push({
      metric: "vram_mb",
      actual: rec.gpu.vramMb,
      target: targets.maxVramMb,
      unit: "MB",
      gapScore: round(ratio * 100, 1),
      summary: `VRAM ${(rec.gpu.vramMb / 1024).toFixed(2)} GB vs <=${(targets.maxVramMb / 1024).toFixed(1)} GB (+${Math.round(rec.gpu.vramMb - targets.maxVramMb)} MB)`,
    });
  }

  const ramVal = isFiniteNum(rec.ram.wsMb) ? rec.ram.wsMb : rec.ram.peakWsMb;
  if (isFiniteNum(ramVal) && ramVal > targets.maxRamMb) {
    const ratio = (ramVal - targets.maxRamMb) / targets.maxRamMb;
    gaps.push({
      metric: "ram_mb",
      actual: ramVal,
      target: targets.maxRamMb,
      unit: "MB",
      gapScore: round(ratio * 100, 1),
      summary: `RAM ${(ramVal / 1024).toFixed(2)} GB vs <=${(targets.maxRamMb / 1024).toFixed(1)} GB (+${Math.round(ramVal - targets.maxRamMb)} MB)`,
    });
  }

  if (targets.maxCpuPct !== undefined && isFiniteNum(rec.cpu.pct) && rec.cpu.pct > targets.maxCpuPct) {
    const ratio = (rec.cpu.pct - targets.maxCpuPct) / targets.maxCpuPct;
    gaps.push({
      metric: "cpu_pct",
      actual: rec.cpu.pct,
      target: targets.maxCpuPct,
      unit: "%",
      gapScore: round(ratio * 100, 1),
      summary: `CPU ${rec.cpu.pct.toFixed(1)}% vs <=${targets.maxCpuPct}%`,
    });
  }

  if (targets.maxStalls !== undefined && isFiniteNum(rec.fps.stalls) && rec.fps.stalls > targets.maxStalls) {
    gaps.push({
      metric: "stalls",
      actual: rec.fps.stalls,
      target: targets.maxStalls,
      unit: "stalls",
      gapScore: round(rec.fps.stalls * 40, 1),
      summary: `Stalls ${rec.fps.stalls} vs ${targets.maxStalls}`,
    });
  }

  if (targets.maxHitches25 !== undefined && isFiniteNum(rec.fps.hitches25) && rec.fps.hitches25 > targets.maxHitches25) {
    gaps.push({
      metric: "hitches25",
      actual: rec.fps.hitches25,
      target: targets.maxHitches25,
      unit: "hitches",
      gapScore: round(Math.min(120, (rec.fps.hitches25 - targets.maxHitches25) * 4), 1),
      summary: `Hitches(>25ms) ${rec.fps.hitches25} vs <=${targets.maxHitches25}`,
    });
  }

  if (
    targets.maxSaveWorldMs !== undefined &&
    isFiniteNum(rec.latency.saveWorldMs) &&
    rec.latency.saveWorldMs > targets.maxSaveWorldMs
  ) {
    const ratio = (rec.latency.saveWorldMs - targets.maxSaveWorldMs) / targets.maxSaveWorldMs;
    gaps.push({
      metric: "saveworld_ms",
      actual: rec.latency.saveWorldMs,
      target: targets.maxSaveWorldMs,
      unit: "ms",
      gapScore: round(ratio * 70, 1),
      summary: `SaveWorld ${rec.latency.saveWorldMs.toFixed(1)} ms vs <=${targets.maxSaveWorldMs} ms`,
    });
  }

  if (
    targets.maxStreamP50Us !== undefined &&
    isFiniteNum(rec.latency.streamP50Us) &&
    rec.latency.streamP50Us > targets.maxStreamP50Us
  ) {
    const ratio = (rec.latency.streamP50Us - targets.maxStreamP50Us) / targets.maxStreamP50Us;
    gaps.push({
      metric: "stream_p50_us",
      actual: rec.latency.streamP50Us,
      target: targets.maxStreamP50Us,
      unit: "us",
      gapScore: round(Math.min(100, ratio * 25), 1),
      summary: `Stream p50 ${rec.latency.streamP50Us} us vs <=${targets.maxStreamP50Us} us`,
    });
  }

  if (
    targets.maxStreamMbS !== undefined &&
    isFiniteNum(rec.latency.streamMbS) &&
    rec.latency.streamMbS > targets.maxStreamMbS
  ) {
    const ratio = (rec.latency.streamMbS - targets.maxStreamMbS) / targets.maxStreamMbS;
    gaps.push({
      metric: "stream_mb_s",
      actual: rec.latency.streamMbS,
      target: targets.maxStreamMbS,
      unit: "MB/s",
      gapScore: round(ratio * 80, 1),
      summary: `Stream ${rec.latency.streamMbS.toFixed(1)} MB/s vs <=${targets.maxStreamMbS} MB/s`,
    });
  }

  gaps.sort((a, b) => b.gapScore - a.gapScore);
  return gaps;
}

export function buildMatrixReport(
  records: GrindRecord[],
  ledgerPath = DEFAULT_LEDGER_PATH,
): GrindMatrixReport {
  const byCell = new Map<CellKey, GrindRecord[]>();
  for (const c of ALL_CELLS) byCell.set(c.key, []);
  for (const r of records) {
    const key: CellKey = `${r.side}:${r.tier}`;
    byCell.get(key)?.push(r);
  }

  const cells: CellReport[] = ALL_CELLS.map(({ side, tier, key }) => {
    const list = byCell.get(key) ?? [];
    const targets = CELL_TARGETS[key];
    if (list.length === 0) {
      return {
        side,
        tier,
        key,
        status: "pending",
        count: 0,
        targets,
        baseline: null,
        previous: null,
        latest: null,
        diffVsBaseline: [],
        diffVsPrevious: [],
        gaps: [],
        totalGapScore: 0,
        worstGap: null,
      };
    }

    const baseline = list[0];
    const latest = list[list.length - 1];
    const previous = list.length >= 2 ? list[list.length - 2] : null;
    const gaps = evaluateCellGaps(latest, targets);
    const totalGapScore = round(gaps.reduce((s, g) => s + g.gapScore, 0), 1);

    return {
      side,
      tier,
      key,
      status: gaps.length === 0 ? "pass" : "gap",
      count: list.length,
      targets,
      baseline,
      previous,
      latest,
      diffVsBaseline: list.length >= 2 ? computeRecordDiff(baseline, latest) : [],
      diffVsPrevious: previous ? computeRecordDiff(previous, latest) : [],
      gaps,
      totalGapScore,
      worstGap: gaps[0] ?? null,
    };
  });

  const pendingCells = cells.filter((c) => c.status === "pending").map((c) => c.key);
  const measuredWithGaps = cells
    .filter((c) => c.status === "gap")
    .sort((a, b) => b.totalGapScore - a.totalGapScore);

  let priorityCell: CellKey | null = null;
  let priorityReason = "All measured cells meet target thresholds.";
  if (measuredWithGaps.length > 0) {
    const top = measuredWithGaps[0];
    priorityCell = top.key;
    priorityReason = `${top.key} (gap score ${top.totalGapScore}): ${top.gaps
      .slice(0, 3)
      .map((g) => g.summary)
      .join(" | ")}`;
  } else if (pendingCells.length > 0) {
    priorityCell = pendingCells[0];
    priorityReason = `${pendingCells[0]} has no measured baseline yet (pending).`;
  }

  return {
    ts: new Date().toISOString(),
    ledgerPath: normalizeSourcePath(ledgerPath),
    totalRecords: records.length,
    measuredCells: cells.filter((c) => c.status !== "pending").length,
    pendingCells,
    cells,
    priorityCell,
    priorityReason,
  };
}

function fmtNum(v: number | null | undefined, digits = 1, suffix = ""): string {
  return isFiniteNum(v) ? `${v.toFixed(digits)}${suffix}` : "-";
}

function fmtGb(mb: number | null | undefined): string {
  return isFiniteNum(mb) ? `${(mb / 1024).toFixed(2)}G` : "-";
}

function fmtDeltaInline(deltas: MetricDelta[], keys: string[]): string {
  const parts: string[] = [];
  for (const k of keys) {
    const d = deltas.find((x) => x.key === k);
    if (!d || d.diff === null) continue;
    const sign = d.diff > 0 ? "+" : "";
    const pctStr = d.pct !== null ? ` (${sign}${d.pct.toFixed(1)}%)` : "";
    const mark = d.improved === true ? "OK" : d.improved === false ? "REG" : "=";
    parts.push(`${d.label} ${sign}${d.diff.toFixed(1)}${d.unit}${pctStr}[${mark}]`);
  }
  return parts.join(", ");
}

export function formatMatrixReport(report: GrindMatrixReport, opts: { diff?: boolean } = {}): string {
  const lines: string[] = [];
  lines.push(
    `ASE 6-Cell Performance Matrix (${report.measuredCells}/6 measured, ${report.totalRecords} ledger records)`,
  );
  lines.push(`Ledger: ${report.ledgerPath}`);
  lines.push("");

  const header = [
    "CELL".padEnd(13),
    "STATUS".padEnd(8),
    "GPU / VRAM".padEnd(24),
    "RAM (WS/Priv)".padEnd(18),
    "CPU".padEnd(20),
    "FPS / TICK".padEnd(25),
    "LATENCY".padEnd(28),
    "TAG @ COMMIT",
  ].join(" | ");
  lines.push(header);
  lines.push("-".repeat(header.length + 12));

  for (const c of report.cells) {
    if (c.status === "pending" || !c.latest) {
      lines.push(
        [
          c.key.padEnd(13),
          "PENDING".padEnd(8),
          "pending".padEnd(24),
          "pending".padEnd(18),
          "pending".padEnd(20),
          "pending".padEnd(25),
          "pending".padEnd(28),
          "(unmeasured — run grind)",
        ].join(" | "),
      );
      continue;
    }

    const r = c.latest;
    const statusLabel = c.status === "pass" ? "PASS" : `GAP(${c.gaps.length})`;
    const gpuCol =
      c.side === "client"
        ? `${fmtNum(r.gpu.ms, 1, "ms")} ${fmtGb(r.gpu.vramMb)} sp:${fmtNum(r.gpu.spillMb, 0, "M")}`
        : "n/a (CPU server)";
    const ramCol = `${fmtGb(r.ram.wsMb ?? r.ram.peakWsMb)} / ${fmtGb(r.ram.privMb)}`;
    const cpuCol =
      c.side === "client"
        ? `${fmtNum(r.cpu.cores, 1, "c")} G:${fmtNum(r.cpu.gtMs, 1)} R:${fmtNum(r.cpu.rtMs, 1)}`
        : r.cpu.gtMs !== null
          ? `${fmtNum(r.cpu.pct, 1, "%")} GT:${fmtNum(r.cpu.gtMs, 2)}m`
          : `${fmtNum(r.cpu.pct, 1, "%")} (${fmtNum(r.cpu.cores, 2, "c")})`;
    const fpsCol =
      c.side === "client"
        ? `${fmtNum(r.fps.mean, 1)} (1%:${fmtNum(r.fps.low1Pct, 1)} h:${r.fps.hitches25 ?? "-"})`
        : `${fmtNum(r.fps.mean, 1)} (p95:${fmtNum(r.fps.p95Ms, 1)} s:${r.fps.stalls ?? "-"})`;
    const latCol =
      c.side === "client"
        ? `p50:${fmtNum(r.latency.frameP50Ms, 1)}m io:${r.latency.streamP50Us ?? "-"}u ${fmtNum(r.latency.streamMbS, 1, "M/s")}`
        : `p50:${fmtNum(r.latency.frameP50Ms, 1)}m sv:${fmtNum(r.latency.saveWorldMs, 1)}m rc:${fmtNum(r.latency.rconMs, 1)}m`;

    lines.push(
      [
        c.key.padEnd(13),
        statusLabel.padEnd(8),
        gpuCol.slice(0, 24).padEnd(24),
        ramCol.slice(0, 18).padEnd(18),
        cpuCol.slice(0, 20).padEnd(20),
        fpsCol.slice(0, 25).padEnd(25),
        latCol.slice(0, 28).padEnd(28),
        `${r.tag} @ ${r.commit} (n=${c.count})`,
      ].join(" | "),
    );

    if (opts.diff && c.diffVsBaseline.length > 0 && c.baseline) {
      const keys =
        c.side === "client"
          ? ["fps", "low1", "gtMs", "rtMs", "gpuMs", "vramMb", "wsMb", "streamP50Us"]
          : ["fps", "wsMb", "cpuPct", "gtMs", "saveWorldMs", "rconMs"];
      const baseStr = fmtDeltaInline(c.diffVsBaseline, keys);
      if (baseStr) {
        lines.push(`  vs base (${c.baseline.tag}@${c.baseline.commit}): ${baseStr}`);
      }
      if (c.previous && c.previous !== c.baseline) {
        const prevStr = fmtDeltaInline(c.diffVsPrevious, keys);
        if (prevStr) {
          lines.push(`  vs prev (${c.previous.tag}@${c.previous.commit}): ${prevStr}`);
        }
      }
    }
  }

  lines.push("");
  lines.push(`Biggest Gap / Next Priority: ${report.priorityReason}`);
  if (report.pendingCells.length > 0) {
    lines.push(`Pending (unmeasured) cells:  ${report.pendingCells.join(", ")}`);
  }
  lines.push(
    "Targets: Client >=100/200 FPS, <=4.0 GB VRAM, <=4.0 GB RAM | Server >=30 FPS 0 stalls, <=1.5/2.5 GB RAM, <=5/15/35% CPU",
  );
  return lines.join("\n");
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

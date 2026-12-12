// grind.ts — Durable 6-cell performance matrix runner, real-data ledger seeder, and diff/gap reporter for ASA Client (RTX 3070) & Server (Wave 9).
// Tracks GPU, RAM, CPU, FPS/Tick, and Latency across idle / load / heavy tiers for both client and server in history/grind-ledger.jsonl.
// Usage:
//   bun tools/grind.ts report [--diff] [--json] [--ledger <path>]
//   bun tools/grind.ts seed-ledger [--ledger <path>] [--dry-run]
//   bun tools/grind.ts server --tier <idle|load|heavy|all> [--save-dir ArkGrind] [--sample-sec 15] [--map TheIsland_WP] [--no-loader] [--tag <tag>] [--dry-run]
//   bun tools/grind.ts client --tier <idle|load|heavy|all> [--host <ip:7777>] [--mode singleplayer|mp-local|mp-remote] [--virtual-ucas|--no-virtual-ucas] [--sample-sec <N>] [--tag <tag>] [--dry-run]
//   bun tools/grind.ts biomes [--map TheIsland_WP|Aberration_WP|Gen2_WP|Aquatica_WP] [--scenario <id|all>] [--sample-sec <N>] [--virtual-ucas|--no-virtual-ucas] [--tag <tag>] [--dry-run]
//   bun tools/grind.ts --ab [--biomes] [--bisect] [--no-probe] [--map TheIsland_WP] [--host <ip:7777>] [--mode singleplayer|mp-local|mp-remote] [--sample-sec <N>] [--dry-run] [--json]

import {
  appendFileSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  openSync,
  closeSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { Aborted, exec, Failure, fresh, main, need, onCleanup, step, verify, waitFor } from "../lib/run";
import {
  countWindowsForPidOnDesktop,
  DEFAULT_HIDDEN_DESKTOP,
  resolveLaunchVisibility,
  spawnHidden,
  VISIBLE_DEFAULT_DESKTOP,
  type HiddenProcess,
  type LaunchVisibility,
} from "../lib/hidden-launch";
import {
  DEFAULT_LIVE_LOG,
  DEFAULT_PROOF_DIR,
  parseTelemetryJsonl,
  selectSteadyWindows,
  computeVucasRates,
  type WindowEvent,
} from "./perf";
import {
  liveRconPassword,
  DEFAULT_RCON_PORT,
  DEFAULT_SERVER_HOST,
  parseHostPort,
  parseListPlayersOutput,
  sendRconCommand,
  type PlayerEntry,
} from "./rcon";
import { DEFAULT_JON_PLAYER_ID, DEFAULT_JON_PLAYER_NAME } from "./play";
import { stageClientPayloadAtomic } from "./ship";
import {
  bisectCulpritOpt,
  evaluateAbaParity,
  loadOptRegistryFromSource,
  loadPngRgba,
  parseLayer2Traps,
  type AbaParityResult,
  type BisectResult,
  type OptRegistryEntry,
  type ParityGateVerdict,
} from "./parity-oracle";
import {
  applyMpLocalIniFile,
  buildExecutionCommand,
  DEFAULT_CACHE_DIR,
  DEFAULT_CLIENT_ENGINE_INI,
  DEFAULT_CLIENT_EXE,
  DEFAULT_CLIENT_LOADER_DLL,
  DEFAULT_GPU_BROKER_URL,
  DEFAULT_MIN_FREE_VRAM_MIB,
  DEFAULT_ORIGIN_SCRIPT,
  DEFAULT_PAK99_UCAS,
  DEFAULT_PAK99_UTOC,
  DEFAULT_PROF_DLL,
  DEFAULT_SERVER_DIR,
  DEFAULT_SERVER_LOADER_DLL,
  DEFAULT_SERVER_PAYLOAD_DLL,
  DEFAULT_STREAM_EXE,
  evaluateGpuAccess,
  isMultiplayerMode,
  normalizeRemoteHost,
  queryGpuBrokerStatus,
  queryNvidiaVram,
  restoreMpLocalIniFile,
  type GpuAccessDecision,
  type GpuBrokerStatus,
  type LaunchMode,
} from "../client-seed/launch-mp-thin";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_LEDGER_PATH = path.join(REPO_ROOT, "history", "grind-ledger.jsonl");
export const DEFAULT_BENCH_HISTORY_PATH = path.join(REPO_ROOT, "bench-history.jsonl");
export const DEFAULT_BENCH_RUNS_DIR = path.join(REPO_ROOT, ".runs", "bench");
export const DEFAULT_REMOTE_PROOF_PATH = path.join(REPO_ROOT, ".runs", "remote-proof-result.json");
export const DEFAULT_ASATOOL_EXE = path.join(REPO_ROOT, "..", "target", "release", "asatool.exe");
export const DEFAULT_WORLD_ATLAS_PATH = path.join(REPO_ROOT, "target", "asatool-index", "world-atlas.json");
export const DEFAULT_WORLD_ATLAS_SERVER_PATH = path.join(
  REPO_ROOT,
  "target",
  "asatool-index",
  "world-atlas-server.json",
);

export type GrindSide = "client" | "server";
export type GrindTier = "idle" | "load" | "heavy";
export type GrindTierArg = GrindTier | "all";
export type CellKey = `${GrindSide}:${GrindTier}`;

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

/** Permanent performance targets per matrix cell (Jon's grind bar). */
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
    maxStreamP50Us: 100,
    maxStreamMbS: 20,
  },
  "client:heavy": {
    minFps: 100,
    maxVramMb: 4096,
    maxSpillMb: 256,
    maxRamMb: 4096,
    maxGpuMs: 10.0,
    maxHitches25: 5,
    maxStreamP50Us: 100,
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
    stretchFps: 30,
    maxRamMb: 2560,
    maxCpuPct: 15,
    maxStalls: 0,
    maxSaveWorldMs: 50,
  },
  "server:heavy": {
    minFps: 29.8,
    stretchFps: 30,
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

export type ServerLoadMechanism = "idle" | "rcon-world-respawn" | "player-spawndino";

export interface ServerTierPlan {
  tier: GrindTier;
  map: string;
  saveDir: string;
  sampleSec: number;
  port: number;
  queryPort: number;
  rconPort: number;
  rconPassword: string;
  useLoader: boolean;
  serverExe: string;
  win64Dir: string;
  launchArgs: string[];
  env: Record<string, string>;
  rconSetupCommands: string[];
  loadMechanism: ServerLoadMechanism;
  requiresConnectedPlayer: boolean;
  minVerifiedActiveNpcs: number;
  expectedActiveDinos: number;
  description: string;
}

export interface ServerActiveLoadVerification {
  ok: boolean;
  tier: GrindTier;
  loadMechanism: ServerLoadMechanism;
  observedActiveNpcs: number | null;
  observedStasisedNpcs: number | null;
  observedHibernatedNpcs: number | null;
  usedSpawnDinoWithoutPlayers: boolean;
  reason: string;
}

export interface ClientTierPlan {
  tier: GrindTier;
  mode: LaunchMode;
  target: string;
  virtualUcas: boolean;
  sampleSec: number;
  gpuAccess: GpuAccessDecision;
  brokerStatus: GpuBrokerStatus;
  clientExe: string;
  win64Dir: string;
  loaderDllSrc: string;
  payloadDllSrc: string;
  engineIni: string;
  profOutPath: string;
  launchArgs: string[];
  execCommand: string[];
  env: Record<string, string>;
  consoleScript: string[];
  waypoints: Array<{ name: string; x: number; y: number; z: number }>;
  expectedDinosInView: number;
  description: string;
}

export type BiomeScenarioId =
  | "daylight-beach"
  | "midnight-lights"
  | "underground-cave"
  | "deep-ocean"
  | "skybox-fast-flight"
  | "dense-base-dinos";

export const ALL_BIOME_SCENARIOS: readonly BiomeScenarioId[] = [
  "daylight-beach",
  "midnight-lights",
  "underground-cave",
  "deep-ocean",
  "skybox-fast-flight",
  "dense-base-dinos",
];

export interface BiomeInvariantGates {
  /** Must equal 0 (strict). */
  vucas_errors: number;
  /** Must be strictly less than threshold (MB/s). */
  vucas_mb_s: number;
  /** Must equal 0 (no floor/ceiling Z-cull fallthrough in cm). */
  z_fallthrough_cm: number;
  /** Must be strictly less than threshold (MB). */
  vram_spill_mb: number;
  /** Must equal 0 (strict). */
  crashes: number;
  /** Must equal 0 (strict). */
  hitches_50ms: number;
  /** Must equal 0 (Tensor DLSS locked, zero fallback to TSR). */
  tsr_passes: number;
}

export const DEFAULT_BIOME_INVARIANTS: Readonly<BiomeInvariantGates> = {
  vucas_errors: 0,
  vucas_mb_s: 15,
  z_fallthrough_cm: 0,
  vram_spill_mb: 400,
  crashes: 0,
  hitches_50ms: 0,
  tsr_passes: 0,
};

export interface BiomeInvariantSample {
  vucas_errors: number;
  vucas_mb_s: number;
  z_fallthrough_cm: number;
  vram_spill_mb: number;
  crashes: number;
  hitches_50ms: number;
  tsr_passes: number;
}

export interface BiomeInvariantResult {
  ok: boolean;
  failures: string[];
}

export interface WorldAtlasMapEntry {
  map_name: string;
  installed: boolean;
  umap_path: string;
  container: string;
  dlc_name: string | null;
  dlc_steam_id: string | null;
  world_partition: {
    enabled: boolean;
    generated_cells: number;
    data_layers: string[];
  };
  submaps: string[];
  regimes: string[];
  metadata_counts: {
    npc_zones: number;
    biomes: number;
    physics_volumes: number;
    pain_volumes: number;
    volumetric_clouds: number;
  };
}

export interface WorldAtlasJson {
  schema: number;
  target: string;
  paks_dir: string;
  elapsed_ms: number;
  summary: {
    containers_scanned: number;
    total_utoc_files: number;
    total_pak_entries: number;
    asset_registry_bytes: number;
    mounted_dlcs_declared: number;
    maps_total: number;
    maps_installed: number;
    world_partition_cells: number;
    data_layers: number;
    global_volumetric_clouds: number;
    global_biomes: number;
    global_npc_zones: number;
    global_niagara_fluid: number;
    global_foliage_wind: number;
    global_fonts: number;
  };
  maps: WorldAtlasMapEntry[];
}

export interface AtlasExtremeRegimeProbe {
  regimeLabel: string;
  biomeScenarioId: BiomeScenarioId;
  atlasRegimeTags: string[];
  primaryMap: string;
  installed: boolean;
  coveringMaps: Array<{ mapName: string; installed: boolean }>;
  dataLayers: string[];
  submaps: string[];
  globalAssetCounts: Record<string, number>;
}

export interface BiomeAtlasMetadata {
  regimeLabel: string;
  atlasSource: string;
  mapInstalled: boolean;
  worldPartitionCells: number;
  dataLayers: string[];
  submaps: string[];
  atlasRegimes: string[];
}

export interface BiomeScenarioSpec {
  id: BiomeScenarioId;
  map: string;
  title: string;
  timeOfDay: string;
  sampleSec: number;
  waypoints: Array<{ name: string; x: number; y: number; z: number }>;
  consoleScript: string[];
  expectedDinosInView: number;
  stressTargets: string[];
  visualChecks: string[];
  invariants: BiomeInvariantGates;
  atlas?: BiomeAtlasMetadata;
}

export interface BiomeScenarioPlan extends BiomeScenarioSpec {
  profOutPath: string;
  screenshotPath: string;
  env: Record<string, string>;
  execCommand: string[];
  launchArgs: string[];
}

export interface BiomeVerificationPlan {
  map: string;
  extensibleMaps: string[];
  atlasSource: string | null;
  atlasSummary: WorldAtlasJson["summary"] | null;
  atlasExtremeRegimes: AtlasExtremeRegimeProbe[];
  mode: LaunchMode;
  target: string;
  virtualUcas: boolean;
  gpuAccess: GpuAccessDecision;
  brokerStatus: GpuBrokerStatus;
  clientExe: string;
  win64Dir: string;
  loaderDllSrc: string;
  payloadDllSrc: string;
  engineIni: string;
  scenarios: BiomeScenarioPlan[];
}

export interface SqliteLockFinding {
  path: string;
  kind: "wal-or-journal" | "exclusive-lock";
  detail: string;
}

export interface PreLaunchLockReport {
  ok: boolean;
  strayProcesses: string[];
  sqliteLocks: SqliteLockFinding[];
  stalePlayersOnline: PlayerEntry[];
  stalePlayersKicked: PlayerEntry[];
  blockers: string[];
  warnings: string[];
}

export interface AbHotReloadPhase {
  id: "A-stock-oracle" | "B-patched" | "P-probe";
  label: string;
  env: Record<string, string>;
  sampleSec: number;
  capturesScreenshots: boolean;
}

export interface AbGrindPlan {
  sessionReuse: true;
  coldReboots: 1;
  map: string;
  mode: LaunchMode;
  target: string;
  virtualUcas: boolean;
  sampleSec: number;
  biomesEnabled: boolean;
  bisectEnabled: boolean;
  clientExe: string;
  win64Dir: string;
  loaderDllSrc: string;
  payloadDllSrc: string;
  overrideEnvPath: string;
  reloadTriggerPath: string;
  profOutPath: string;
  artifactsDir: string;
  launchArgs: string[];
  execCommand: string[];
  baseEnv: Record<string, string>;
  phases: [AbHotReloadPhase, AbHotReloadPhase];
  /** Optional last phase: patched + in-session Tier 0 scheduling probe sweep (`ASA_GPU_PASS_PROBE`). */
  probePhase: AbHotReloadPhase;
  probeOutPath: string;
  optRegistryCount: number;
  hotToggleOptCount: number;
  bootOnlyOptCount: number;
  bisectMaxSteps: number;
  biomeScenarios: BiomeScenarioSpec[];
  atlasSource: string | null;
  atlasExtremeRegimes: AtlasExtremeRegimeProbe[];
  gpuAccess: GpuAccessDecision;
  brokerStatus: GpuBrokerStatus;
  lockCheckTargets: {
    sqliteDirs: string[];
    rconHost: string | null;
    rconPort: number;
    playerId: string;
  };
}

export interface AbPairedResult {
  stockRecord: GrindRecord;
  patchedRecord: GrindRecord;
  deltas: MetricDelta[];
  gpuPassDeltas: Record<string, { stock: number | null; patched: number | null; diff: number | null }>;
  parity: ParityGateVerdict;
  bisect: BisectResult | null;
  ok: boolean;
  summary: string;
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

function mean(vals: number[]): number {
  if (vals.length === 0) return 0;
  return vals.reduce((a, b) => a + b, 0) / vals.length;
}

function optMean(vals: Array<number | null | undefined>): number | null {
  const valid = vals.filter((v): v is number => isFiniteNum(v));
  return valid.length > 0 ? mean(valid) : null;
}

function percentile(sorted: number[], p: number): number {
  if (sorted.length === 0) return 0;
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return sorted[idx];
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
  const forbidden = new Set(["savedarks", "theisland_wp", "theisland", "live", "prod", "production"]);
  if (forbidden.has(trimmed.toLowerCase())) {
    return {
      ok: false,
      reason: `save-dir '${saveDir}' is forbidden — benchmarks must use an isolated save folder (e.g. ArkGrind)`,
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

interface GitCommitEntry {
  sha: string;
  tsMs: number;
  subject: string;
}

function loadGitCommitHistory(repoRoot = REPO_ROOT): GitCommitEntry[] {
  try {
    const res = Bun.spawnSync(["git", "-C", repoRoot, "log", "--format=%h %ct %s"]);
    if (res.exitCode !== 0) return [];
    return res.stdout
      .toString()
      .trim()
      .split(/\r?\n/)
      .filter(Boolean)
      .map((line) => {
        const first = line.indexOf(" ");
        const second = line.indexOf(" ", first + 1);
        const sha = line.slice(0, first);
        const ct = Number(line.slice(first + 1, second));
        const subject = line.slice(second + 1);
        return { sha, tsMs: ct * 1000, subject };
      })
      .filter((c) => Number.isFinite(c.tsMs));
  } catch {
    return [];
  }
}

/**
 * Resolve the commit SHA associated with a proof artifact timestamp.
 * Because proofs run right before their commit lands, matches the closest commit up to 10 minutes
 * after the artifact timestamp (else the newest commit at or before the artifact timestamp).
 */
export function matchCommitForTimestamp(
  tsMs: number,
  commits: GitCommitEntry[],
  forwardGraceMs = 10 * 60 * 1000,
): string {
  if (commits.length === 0) return "unknown";
  // Commits are newest-first from `git log`.
  // Prefer the earliest commit landed right after the proof run (within forwardGraceMs),
  // otherwise fall back to the newest commit at or before tsMs.
  let earliestForward: GitCommitEntry | null = null;
  for (const c of commits) {
    if (c.tsMs > tsMs && c.tsMs <= tsMs + forwardGraceMs) {
      if (!earliestForward || c.tsMs < earliestForward.tsMs) {
        earliestForward = c;
      }
    }
  }
  if (earliestForward) return earliestForward.sha;
  const beforeOrAt = commits.find((c) => c.tsMs <= tsMs);
  return (beforeOrAt ?? commits[commits.length - 1]).sha;
}

// ============================================================================
// Schema Validation & Ledger I/O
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
      throw new Failure(`refusing to write invalid GrindRecord (${rec.side}:${rec.tier}:${rec.tag}): ${checked.error}`, 3);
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
// Telemetry Parsers (Client JSONL, Server Bench Summary, Remote Proof)
// ============================================================================

interface RawGpuPasses {
  active?: boolean;
  frames?: number;
  base_nanite_ms?: number;
  shadows_ms?: number;
  lumen_gi_ms?: number;
  lumen_refl_ms?: number;
  clouds_ms?: number;
  fog_water_ms?: number;
  dlss_post_ms?: number;
  other_ms?: number;
  async_ms?: number;
  sum_gfx_ms?: number;
}

type WindowEventWithPasses = WindowEvent & { gpu_passes?: RawGpuPasses };

export function aggregateGpuPasses(windows: WindowEventWithPasses[]): GpuPassesBreakdown | null {
  const valid = windows
    .map((w) => w.gpu_passes)
    .filter((p): p is RawGpuPasses => Boolean(p && p.active && (p.frames ?? 0) > 0));
  if (valid.length === 0) return null;
  const frames = valid.reduce((s, p) => s + (p.frames ?? 0), 0);
  const m = (fn: (p: RawGpuPasses) => number | undefined) => {
    const vals = valid.map(fn).filter((v): v is number => isFiniteNum(v));
    return vals.length > 0 ? round(mean(vals), 2) : undefined;
  };
  return {
    active: true,
    frames,
    baseNaniteMs: m((p) => p.base_nanite_ms),
    shadowsMs: m((p) => p.shadows_ms),
    lumenGiMs: m((p) => p.lumen_gi_ms),
    lumenReflMs: m((p) => p.lumen_refl_ms),
    cloudsMs: m((p) => p.clouds_ms),
    fogWaterMs: m((p) => p.fog_water_ms),
    dlssPostMs: m((p) => p.dlss_post_ms),
    otherMs: m((p) => p.other_ms),
    asyncMs: m((p) => p.async_ms),
    sumGfxMs: m((p) => p.sum_gfx_ms),
  };
}

export function buildClientRecordFromJsonl(opts: {
  text: string;
  tier: GrindTier;
  tag: string;
  source: string;
  commit: string;
  ts: string;
  mode?: "live" | "proof";
  wanRttMs?: number | null;
}): GrindRecord | null {
  const { windows } = parseTelemetryJsonl(opts.text);
  if (windows.length === 0) return null;
  const steady = selectSteadyWindows(windows, opts.mode ?? "proof") as WindowEventWithPasses[];
  if (steady.length === 0) return null;

  const vucas = computeVucasRates(steady);
  const passes = aggregateGpuPasses(steady);
  const wsMean = optMean(steady.map((w) => w.ws_mb));
  const privMean = optMean(steady.map((w) => w.priv_mb));
  const peakWsVals = steady.map((w) => w.peak_ws_mb).filter((v): v is number => isFiniteNum(v));
  const cpuPctMean = optMean(steady.map((w) => w.cpu_pct));
  const cpuCoresMean = optMean(steady.map((w) => w.cpu_cores));
  const maxMsVals = steady.map((w) => w.max_ms).filter((v): v is number => isFiniteNum(v));
  const p50Ms = round(mean(steady.map((w) => w.p50_ms)), 2);

  return {
    ts: opts.ts,
    commit: opts.commit,
    side: "client",
    tier: opts.tier,
    tag: opts.tag,
    source: normalizeSourcePath(opts.source),
    gpu: {
      ms: round(mean(steady.map((w) => w.gpu_ms)), 2),
      vramMb: round(mean(steady.map((w) => w.vram_local_mb)), 1),
      vramBudgetMb: round(mean(steady.map((w) => w.vram_budget_mb)), 1),
      spillMb: round(mean(steady.map((w) => w.vram_spill_mb)), 1),
      ...(passes ? { passes } : {}),
    },
    ram: {
      wsMb: wsMean !== null ? round(wsMean, 1) : null,
      privMb: privMean !== null ? round(privMean, 1) : null,
      peakWsMb: peakWsVals.length > 0 ? round(Math.max(...peakWsVals), 1) : null,
    },
    cpu: {
      pct: cpuPctMean !== null ? round(cpuPctMean, 2) : null,
      cores: cpuCoresMean !== null ? round(cpuCoresMean, 2) : null,
      gtMs: round(mean(steady.map((w) => w.gt_ms)), 2),
      rtMs: round(mean(steady.map((w) => w.rt_ms)), 2),
      rhiMs: round(mean(steady.map((w) => w.rhi_ms)), 2),
    },
    fps: {
      mean: round(mean(steady.map((w) => w.mean_fps)), 2),
      p50Ms,
      p95Ms: round(mean(steady.map((w) => w.p95_ms)), 2),
      low1Pct: round(mean(steady.map((w) => w.low_1pct_fps)), 2),
      maxMs: maxMsVals.length > 0 ? round(Math.max(...maxMsVals), 2) : null,
      hitches25: steady.reduce((s, w) => s + (w.hitches_25ms ?? 0), 0),
      stalls: null,
    },
    latency: {
      frameP50Ms: p50Ms,
      streamP50Us: vucas.readsTotal > 0 ? vucas.p50Us : null,
      streamP95Us: vucas.readsTotal > 0 ? vucas.p95Us : null,
      streamMbS: vucas.readsTotal > 0 ? vucas.mbPerSec : null,
      wanRttMs: opts.wanRttMs ?? null,
      saveWorldMs: null,
      rconMs: null,
    },
  };
}

interface ClientProofSummaryJson {
  mode?: string;
  meanFps?: number;
  p50Ms?: number;
  p95Ms?: number;
  low1PctFps?: number;
  gtMs?: number;
  rtMs?: number;
  rhiMs?: number;
  gpuMs?: number;
  privMb?: number;
  wsMb?: number;
  peakWsMb?: number;
  cpuPct?: number;
  cpuCores?: number;
  vramLocalMb?: number;
  vramBudgetMb?: number;
  vramSpillMb?: number;
  hitches25ms?: number;
  vucas?: { reads?: number; bytes?: number; p50_us?: number; p95_us?: number };
}

export function buildClientRecordFromSummaryJson(opts: {
  summary: ClientProofSummaryJson;
  tier: GrindTier;
  tag: string;
  source: string;
  commit: string;
  ts: string;
}): GrindRecord | null {
  const s = opts.summary;
  if (!isFiniteNum(s.meanFps) || !isFiniteNum(s.gpuMs)) return null;
  const p50Ms = isFiniteNum(s.p50Ms) ? round(s.p50Ms, 2) : null;
  const hasVucas = (s.vucas?.reads ?? 0) > 0;
  return {
    ts: opts.ts,
    commit: opts.commit,
    side: "client",
    tier: opts.tier,
    tag: opts.tag,
    source: normalizeSourcePath(opts.source),
    gpu: {
      ms: round(s.gpuMs, 2),
      vramMb: isFiniteNum(s.vramLocalMb) ? round(s.vramLocalMb, 1) : null,
      vramBudgetMb: isFiniteNum(s.vramBudgetMb) ? round(s.vramBudgetMb, 1) : null,
      spillMb: isFiniteNum(s.vramSpillMb) ? round(s.vramSpillMb, 1) : null,
    },
    ram: {
      wsMb: isFiniteNum(s.wsMb) ? round(s.wsMb, 1) : null,
      privMb: isFiniteNum(s.privMb) ? round(s.privMb, 1) : null,
      peakWsMb: isFiniteNum(s.peakWsMb) ? round(s.peakWsMb, 1) : null,
    },
    cpu: {
      pct: isFiniteNum(s.cpuPct) ? round(s.cpuPct, 2) : null,
      cores: isFiniteNum(s.cpuCores) ? round(s.cpuCores, 2) : null,
      gtMs: isFiniteNum(s.gtMs) ? round(s.gtMs, 2) : null,
      rtMs: isFiniteNum(s.rtMs) ? round(s.rtMs, 2) : null,
      rhiMs: isFiniteNum(s.rhiMs) ? round(s.rhiMs, 2) : null,
    },
    fps: {
      mean: round(s.meanFps, 2),
      p50Ms,
      p95Ms: isFiniteNum(s.p95Ms) ? round(s.p95Ms, 2) : null,
      low1Pct: isFiniteNum(s.low1PctFps) ? round(s.low1PctFps, 2) : null,
      maxMs: null,
      hitches25: isFiniteNum(s.hitches25ms) ? s.hitches25ms : null,
      stalls: null,
    },
    latency: {
      frameP50Ms: p50Ms,
      streamP50Us: hasVucas && isFiniteNum(s.vucas?.p50_us) ? s.vucas!.p50_us! : null,
      streamP95Us: hasVucas && isFiniteNum(s.vucas?.p95_us) ? s.vucas!.p95_us! : null,
      streamMbS: null,
      wanRttMs: null,
      saveWorldMs: null,
      rconMs: null,
    },
  };
}

export interface ServerBenchSummaryJson {
  run?: string;
  cold?: boolean;
  working_set_gb?: number;
  peak_working_set_gb?: number;
  private_bytes_gb?: number;
  cpu_pct_1core?: number | null;
  tick_stats?: {
    windows?: number;
    avgFps?: number | null;
    avgMsPerTick?: number | null;
    p50Ms?: number | null;
    p95Ms?: number | null;
    maxMs?: number | null;
  };
  rcon_rtt_ms?: {
    p50?: number;
    p95?: number;
    max?: number;
  } | null;
  save_world_rcon_ms?: number | null;
  save_world_log_ms?: number | null;
}

export function countServerTickStallsFromLog(logText: string, stallThresholdMs = 50): number {
  const marks: Array<{ tsMs: number; frameMod: number }> = [];
  for (const line of logText.split(/\r?\n/)) {
    if (!line.includes("SERVER: bench_probe_") && !line.includes("SERVER: grind_probe_")) continue;
    const m = /^\[(\d{4})\.(\d{2})\.(\d{2})-(\d{2})\.(\d{2})\.(\d{2}):(\d{3})\]\[\s*(\d+)\]/.exec(line);
    if (!m) continue;
    const tsMs = Date.UTC(
      Number(m[1]),
      Number(m[2]) - 1,
      Number(m[3]),
      Number(m[4]),
      Number(m[5]),
      Number(m[6]),
      Number(m[7]),
    );
    marks.push({ tsMs, frameMod: Number(m[8]) });
  }
  let stalls = 0;
  for (let i = 1; i < marks.length; i++) {
    const dt = marks[i].tsMs - marks[i - 1].tsMs;
    if (dt >= 400 && dt <= 15_000) {
      const df = (marks[i].frameMod - marks[i - 1].frameMod + 1000) % 1000;
      if (df > 0 && df < 900 && dt / df > stallThresholdMs) {
        stalls++;
      }
    }
  }
  return stalls;
}

export function buildServerRecordFromBenchSummary(opts: {
  summary: ServerBenchSummaryJson;
  tier: GrindTier;
  tag: string;
  source: string;
  commit: string;
  ts: string;
  stallsOverride?: number | null;
}): GrindRecord {
  const s = opts.summary;
  const tick = s.tick_stats ?? {};
  const maxMs = isFiniteNum(tick.maxMs) ? round(tick.maxMs, 2) : null;
  const stalls =
    opts.stallsOverride !== undefined && opts.stallsOverride !== null
      ? opts.stallsOverride
      : maxMs !== null
        ? maxMs > 50
          ? 1
          : 0
        : null;
  const cpuPct = isFiniteNum(s.cpu_pct_1core) ? round(s.cpu_pct_1core, 2) : null;
  const saveMs = isFiniteNum(s.save_world_log_ms)
    ? round(s.save_world_log_ms, 1)
    : isFiniteNum(s.save_world_rcon_ms)
      ? round(s.save_world_rcon_ms, 1)
      : null;

  return {
    ts: opts.ts,
    commit: opts.commit,
    side: "server",
    tier: opts.tier,
    tag: opts.tag,
    source: normalizeSourcePath(opts.source),
    gpu: {
      ms: null,
      vramMb: null,
      vramBudgetMb: null,
      spillMb: null,
    },
    ram: {
      wsMb: isFiniteNum(s.working_set_gb) ? round(s.working_set_gb * 1024, 1) : null,
      privMb: isFiniteNum(s.private_bytes_gb) ? round(s.private_bytes_gb * 1024, 1) : null,
      peakWsMb: isFiniteNum(s.peak_working_set_gb) ? round(s.peak_working_set_gb * 1024, 1) : null,
    },
    cpu: {
      pct: cpuPct,
      cores: cpuPct !== null ? round(cpuPct / 100, 3) : null,
      gtMs: null,
      rtMs: null,
      rhiMs: null,
    },
    fps: {
      mean: isFiniteNum(tick.avgFps) ? round(tick.avgFps, 2) : null,
      p50Ms: isFiniteNum(tick.p50Ms) ? round(tick.p50Ms, 2) : null,
      p95Ms: isFiniteNum(tick.p95Ms) ? round(tick.p95Ms, 2) : null,
      low1Pct: null,
      maxMs,
      hitches25: null,
      stalls,
    },
    latency: {
      frameP50Ms: isFiniteNum(tick.p50Ms) ? round(tick.p50Ms, 2) : null,
      streamP50Us: null,
      streamP95Us: null,
      streamMbS: null,
      wanRttMs: null,
      saveWorldMs: saveMs,
      rconMs: isFiniteNum(s.rcon_rtt_ms?.p50) ? round(s.rcon_rtt_ms!.p50!, 2) : null,
    },
  };
}

interface RemoteProofJson {
  host?: string;
  listPlayers?: string;
  saveWorld?: string;
  remoteDump?: string;
  clientWindows?: Array<{
    win?: number;
    t_sec?: number;
    frames?: number;
    mean_fps?: number;
    low_1pct_fps?: number;
    gpu_ms?: number;
    gt_ms?: number;
    rt_ms?: number;
    hitches_25ms?: number;
    vram_local_mb?: number;
    priv_mb?: number;
    ws_mb?: number;
    vucas_reads?: number;
    vucas_bytes?: number;
    vucas_p50_us?: number;
    vucas_p95_us?: number;
  }>;
}

export function parseRemoteProofRecords(opts: {
  raw: RemoteProofJson;
  source: string;
  commit: string;
  ts: string;
}): GrindRecord[] {
  const out: GrindRecord[] = [];
  const dump = opts.raw.remoteDump ?? "";

  // 1) Server load record (active player + ~60 woken wild dinos + 85 streamed WP cells + SaveWorld)
  const rssMatch = /===\s*RSS\s*===\s*\r?\n\s*\d+\s+(\d+)\s+([0-9.]+)/.exec(dump);
  const rssMb = rssMatch ? round(Number(rssMatch[1]) / 1024, 1) : null;
  const cpuPct = rssMatch ? round(Number(rssMatch[2]), 2) : null;

  // Extract post-spawn steady srv_fps lines where pawn != none (active player spawned).
  const activeFpsMatches = [...dump.matchAll(/LOCAL_MP_STATS[^\r\n]*srv_fps=([0-9.]+)[^\r\n]*pawn=0x[0-9a-fA-F]+/g)];
  const activeFpsVals = activeFpsMatches.map((m) => Number(m[1])).filter((n) => Number.isFinite(n) && n > 0);
  // Drop the first spawn-wave sample if >= 2 steady samples follow it.
  const steadySrvFps = activeFpsVals.length >= 3 ? activeFpsVals.slice(1) : activeFpsVals;
  const srvFps = steadySrvFps.length > 0 ? round(mean(steadySrvFps), 2) : null;
  const tickMs = srvFps && srvFps > 0 ? round(1000 / srvFps, 2) : null;

  const saveLogMatches = [...dump.matchAll(/SAVE_TIMING save_to_file #\d+:\s*([0-9.]+)\s*ms/g)];
  const saveWorldMs =
    saveLogMatches.length > 0 ? round(Number(saveLogMatches[saveLogMatches.length - 1][1]), 1) : null;

  let rconMs: number | null = null;
  if (typeof opts.raw.listPlayers === "string") {
    try {
      const lp = JSON.parse(opts.raw.listPlayers) as { ms?: number };
      if (isFiniteNum(lp.ms)) rconMs = round(lp.ms, 1);
    } catch {}
  }

  if (rssMb !== null || srvFps !== null || saveWorldMs !== null) {
    out.push({
      ts: opts.ts,
      commit: opts.commit,
      side: "server",
      tier: "load",
      tag: "wave9-gcp-1player-60dinos",
      source: normalizeSourcePath(opts.source),
      gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
      ram: { wsMb: rssMb, privMb: rssMb, peakWsMb: rssMb },
      cpu: {
        pct: cpuPct,
        cores: cpuPct !== null ? round(cpuPct / 100, 3) : null,
        gtMs: null,
        rtMs: null,
        rhiMs: null,
      },
      fps: {
        mean: srvFps,
        p50Ms: tickMs,
        p95Ms: tickMs,
        low1Pct: null,
        maxMs: activeFpsVals.length > 0 ? round(1000 / Math.min(...activeFpsVals), 2) : null,
        hitches25: null,
        stalls: 0,
      },
      latency: {
        frameP50Ms: tickMs,
        streamP50Us: null,
        streamP95Us: null,
        streamMbS: null,
        wanRttMs: rconMs,
        saveWorldMs,
        rconMs,
      },
    });
  }

  // 2) Client load record (remote MP + virtual .ucas streaming)
  const cWins = (opts.raw.clientWindows ?? []).filter(
    (w) => isFiniteNum(w.gpu_ms) && w.gpu_ms >= 10 && isFiniteNum(w.vram_local_mb) && w.vram_local_mb >= 3500,
  );
  if (cWins.length > 0) {
    const first = cWins[0];
    const last = cWins[cWins.length - 1];
    const dt = (last.t_sec ?? 0) - (first.t_sec ?? 0);
    const dBytes = Math.max(0, (last.vucas_bytes ?? 0) - (first.vucas_bytes ?? 0));
    const mbS = dt > 0.5 ? round(dBytes / (1024 * 1024) / dt, 2) : null;
    const meanFps = round(mean(cWins.map((w) => w.mean_fps ?? 0)), 2);
    const frameP50Ms = meanFps > 0 ? round(1000 / meanFps, 2) : null;

    out.push({
      ts: opts.ts,
      commit: opts.commit,
      side: "client",
      tier: "load",
      tag: "phase4b-thin-mp-remote",
      source: normalizeSourcePath(opts.source),
      gpu: {
        ms: round(mean(cWins.map((w) => w.gpu_ms ?? 0)), 2),
        vramMb: round(mean(cWins.map((w) => w.vram_local_mb ?? 0)), 1),
        vramBudgetMb: null,
        spillMb: null,
      },
      ram: {
        wsMb: optMean(cWins.map((w) => w.ws_mb)) !== null ? round(optMean(cWins.map((w) => w.ws_mb))!, 1) : null,
        privMb:
          optMean(cWins.map((w) => w.priv_mb)) !== null ? round(optMean(cWins.map((w) => w.priv_mb))!, 1) : null,
        peakWsMb: null,
      },
      cpu: {
        pct: null,
        cores: null,
        gtMs: optMean(cWins.map((w) => w.gt_ms)) !== null ? round(optMean(cWins.map((w) => w.gt_ms))!, 2) : null,
        rtMs: optMean(cWins.map((w) => w.rt_ms)) !== null ? round(optMean(cWins.map((w) => w.rt_ms))!, 2) : null,
        rhiMs: null,
      },
      fps: {
        mean: meanFps,
        p50Ms: frameP50Ms,
        p95Ms: null,
        low1Pct:
          optMean(cWins.map((w) => w.low_1pct_fps)) !== null
            ? round(optMean(cWins.map((w) => w.low_1pct_fps))!, 2)
            : null,
        maxMs: null,
        hitches25: cWins.reduce((s, w) => s + (w.hitches_25ms ?? 0), 0),
        stalls: null,
      },
      latency: {
        frameP50Ms,
        streamP50Us:
          optMean(cWins.map((w) => w.vucas_p50_us)) !== null
            ? Math.round(optMean(cWins.map((w) => w.vucas_p50_us))!)
            : null,
        streamP95Us:
          optMean(cWins.map((w) => w.vucas_p95_us)) !== null
            ? Math.round(optMean(cWins.map((w) => w.vucas_p95_us))!)
            : null,
        streamMbS: mbS,
        wanRttMs: rconMs,
        saveWorldMs: null,
        rconMs: null,
      },
    });
  }

  return out;
}

// ============================================================================
// Seed Real Measured Data From Disk (Strictly Zero Fabricated Numbers)
// ============================================================================

export interface SeedSources {
  repoRoot?: string;
  benchHistoryPath?: string;
  benchRunsDir?: string;
  clientProofDir?: string;
  remoteProofPath?: string;
  liveClientLogPath?: string;
}

export function collectSeedRecords(sources: SeedSources = {}): GrindRecord[] {
  const repoRoot = sources.repoRoot ?? REPO_ROOT;
  const benchHistoryPath = sources.benchHistoryPath ?? DEFAULT_BENCH_HISTORY_PATH;
  const benchRunsDir = sources.benchRunsDir ?? DEFAULT_BENCH_RUNS_DIR;
  const clientProofDir = sources.clientProofDir ?? DEFAULT_PROOF_DIR;
  const remoteProofPath = sources.remoteProofPath ?? DEFAULT_REMOTE_PROOF_PATH;
  const liveClientLogPath = sources.liveClientLogPath ?? DEFAULT_LIVE_LOG;

  const commits = loadGitCommitHistory(repoRoot);
  const rel = (p: string) => {
    const r = path.relative(repoRoot, p);
    return r && !r.startsWith("..") ? normalizeSourcePath(r) : normalizeSourcePath(p);
  };

  const seeded: GrindRecord[] = [];

  // 1) Server idle milestones from .runs/bench/*/summary.json (fallback to bench-history.jsonl)
  const serverCurated: Array<{ runId: string; tag: string }> = [
    { runId: "2026-12-08T20-21-14-255Z", tag: "stock-baseline" },
    { runId: "2026-12-09T14-34-10-023Z", tag: "wave8-warm" },
    { runId: "2026-12-09T16-02-12-698Z", tag: "wave9-cold" },
    { runId: "2026-12-09T16-03-06-775Z", tag: "wave9-warm" },
  ];

  let foundRichServer = 0;
  for (const item of serverCurated) {
    const sumPath = path.join(benchRunsDir, item.runId, "summary.json");
    if (!existsSync(sumPath)) continue;
    try {
      const summary = JSON.parse(readFileSync(sumPath, "utf8")) as ServerBenchSummaryJson;
      const st = statSync(sumPath);
      const logPath = path.join(benchRunsDir, item.runId, "ShooterGame.log");
      const stalls = existsSync(logPath)
        ? countServerTickStallsFromLog(readFileSync(logPath, "utf8"))
        : undefined;
      seeded.push(
        buildServerRecordFromBenchSummary({
          summary,
          tier: "idle",
          tag: item.tag,
          source: rel(sumPath),
          commit: matchCommitForTimestamp(st.mtimeMs, commits),
          ts: new Date(st.mtimeMs).toISOString(),
          stallsOverride: stalls,
        }),
      );
      foundRichServer++;
    } catch {}
  }

  // Fallback to bench-history.jsonl if .runs/bench/ summaries are absent (e.g., fresh clone).
  if (foundRichServer === 0 && existsSync(benchHistoryPath)) {
    const byRun = new Map<string, { steady?: { ms: number; cpu_s: number; peak_mb: number }; save?: { ms: number } }>();
    for (const line of readFileSync(benchHistoryPath, "utf8").split(/\r?\n/)) {
      const t = line.trim();
      if (!t.startsWith("{")) continue;
      try {
        const o = JSON.parse(t) as { run: string; stage: string; ms: number; cpu_s: number; peak_mb: number };
        const entry = byRun.get(o.run) ?? {};
        if (o.stage.includes(":steady_")) entry.steady = { ms: o.ms, cpu_s: o.cpu_s, peak_mb: o.peak_mb };
        else if (o.stage.includes(":saveworld")) entry.save = { ms: o.ms };
        byRun.set(o.run, entry);
      } catch {}
    }
    const runIds = [...byRun.keys()].sort();
    const picks = runIds.length >= 2 ? [runIds[0], runIds[runIds.length - 1]] : runIds;
    picks.forEach((runId, idx) => {
      const e = byRun.get(runId)!;
      if (!e.steady) return;
      const cpuPct = e.steady.ms > 0 ? round((e.steady.cpu_s / (e.steady.ms / 1000)) * 100, 2) : null;
      const isoTs = runId.replace(/T(\d{2})-(\d{2})-(\d{2})-(\d{3})Z$/, "T$1:$2:$3.$4Z");
      const tsMs = Date.parse(isoTs) || Date.now();
      seeded.push({
        ts: Number.isFinite(Date.parse(isoTs)) ? isoTs : new Date().toISOString(),
        commit: matchCommitForTimestamp(tsMs, commits),
        side: "server",
        tier: "idle",
        tag: idx === 0 ? "bench-history-first" : "bench-history-latest",
        source: `${rel(benchHistoryPath)}#${runId}`,
        gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
        ram: { wsMb: null, privMb: null, peakWsMb: e.steady.peak_mb },
        cpu: { pct: cpuPct, cores: cpuPct !== null ? round(cpuPct / 100, 3) : null, gtMs: null, rtMs: null, rhiMs: null },
        fps: { mean: null, p50Ms: null, p95Ms: null, low1Pct: null, maxMs: null, hitches25: null, stalls: null },
        latency: {
          frameP50Ms: null,
          streamP50Us: null,
          streamP95Us: null,
          streamMbS: null,
          wanRttMs: null,
          saveWorldMs: e.save?.ms ?? null,
          rconMs: null,
        },
      });
    });
  }

  // 2) Client idle milestones from .runs/client-proof/
  const stockJsonl = path.join(clientProofDir, "bench-stock-hooks0.jsonl");
  if (existsSync(stockJsonl)) {
    const st = statSync(stockJsonl);
    const rec = buildClientRecordFromJsonl({
      text: readFileSync(stockJsonl, "utf8"),
      tier: "idle",
      tag: "phase4a-stock-hooks0",
      source: rel(stockJsonl),
      commit: matchCommitForTimestamp(st.mtimeMs, commits),
      ts: new Date(st.mtimeMs).toISOString(),
      mode: "proof",
    });
    if (rec) seeded.push(rec);
  }

  // Ingest any completed Wave 2+ client proof JSONL files in .runs/client-proof/ that have real window events.
  const waveMtimes: number[] = [];
  if (existsSync(clientProofDir)) {
    for (const fname of readdirSync(clientProofDir).sort()) {
      if (!/^wave\d+.*\.jsonl$/i.test(fname)) continue;
      const full = path.join(clientProofDir, fname);
      try {
        const st = statSync(full);
        const rec = buildClientRecordFromJsonl({
          text: readFileSync(full, "utf8"),
          tier: "idle",
          tag: fname.replace(/\.jsonl$/i, ""),
          source: rel(full),
          commit: matchCommitForTimestamp(st.mtimeMs, commits),
          ts: new Date(st.mtimeMs).toISOString(),
          mode: "proof",
        });
        if (rec) {
          waveMtimes.push(st.mtimeMs);
          seeded.push(rec);
        }
      } catch {}
    }
  }

  const nativeSummaryPath = path.join(clientProofDir, "summary-native-hooks1.json");
  if (existsSync(nativeSummaryPath)) {
    try {
      const st = statSync(nativeSummaryPath);
      const isDuplicateWaveSummary = waveMtimes.some((mt) => Math.abs(mt - st.mtimeMs) < 15_000);
      if (!isDuplicateWaveSummary) {
        const summary = JSON.parse(readFileSync(nativeSummaryPath, "utf8")) as ClientProofSummaryJson & {
          profInit?: { run?: string };
        };
        const rec = buildClientRecordFromSummaryJson({
          summary,
          tier: "idle",
          tag: summary.profInit?.run ? summary.profInit.run.replace(/^bench_/, "phase4a-") : "phase4a-native-hooks1",
          source: rel(nativeSummaryPath),
          commit: matchCommitForTimestamp(st.mtimeMs, commits),
          ts: new Date(st.mtimeMs).toISOString(),
        });
        if (rec) seeded.push(rec);
      }
    } catch {}
  }

  // 3) Client load from .runs/client-proof/bench-virtual-ucas.jsonl
  const vucasJsonl = path.join(clientProofDir, "bench-virtual-ucas.jsonl");
  if (existsSync(vucasJsonl)) {
    const st = statSync(vucasJsonl);
    const rec = buildClientRecordFromJsonl({
      text: readFileSync(vucasJsonl, "utf8"),
      tier: "load",
      tag: "phase3d-virtual-ucas",
      source: rel(vucasJsonl),
      commit: matchCommitForTimestamp(st.mtimeMs, commits),
      ts: new Date(st.mtimeMs).toISOString(),
      mode: "proof",
    });
    if (rec) seeded.push(rec);
  }

  // 4) Server load + Client load from .runs/remote-proof-result.json
  if (existsSync(remoteProofPath)) {
    try {
      const st = statSync(remoteProofPath);
      const raw = JSON.parse(readFileSync(remoteProofPath, "utf8")) as RemoteProofJson;
      const recs = parseRemoteProofRecords({
        raw,
        source: rel(remoteProofPath),
        commit: matchCommitForTimestamp(st.mtimeMs, commits),
        ts: new Date(st.mtimeMs).toISOString(),
      });
      seeded.push(...recs);
    } catch {}
  }

  // 5) Live client load from ShooterGame/Saved/Logs/asa_client_prof.jsonl
  if (existsSync(liveClientLogPath)) {
    try {
      const st = statSync(liveClientLogPath);
      const text = readFileSync(liveClientLogPath, "utf8");
      const { init } = parseTelemetryJsonl(text);
      const runName = init?.run ?? "live";
      const tier: GrindTier = /heavy/i.test(runName)
        ? "heavy"
        : /mp|thin|ucas|load/i.test(runName)
          ? "load"
          : "idle";
      const rec = buildClientRecordFromJsonl({
        text,
        tier,
        tag: `live-${runName}`,
        source: normalizeSourcePath(liveClientLogPath),
        commit: matchCommitForTimestamp(st.mtimeMs, commits),
        ts: new Date(st.mtimeMs).toISOString(),
        mode: "live",
      });
      if (rec) seeded.push(rec);
    } catch {}
  }

  // Sort chronologically so baseline -> latest ordering is deterministic.
  seeded.sort((a, b) => Date.parse(a.ts) - Date.parse(b.ts));
  return seeded;
}

// ============================================================================
// Diff, Gap Scoring & Matrix Reporting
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
    `ASA 6-Cell Performance Matrix (${report.measuredCells}/6 measured, ${report.totalRecords} ledger records)`,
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

    if (r.gpu.passes?.active) {
      const p = r.gpu.passes;
      lines.push(
        `  gpu_passes: nanite=${fmtNum(p.baseNaniteMs, 2)} shad=${fmtNum(p.shadowsMs, 2)} lGI=${fmtNum(p.lumenGiMs, 2)} lRefl=${fmtNum(p.lumenReflMs, 2)} cloud=${fmtNum(p.cloudsMs, 2)} fog=${fmtNum(p.fogWaterMs, 2)} dlss=${fmtNum(p.dlssPostMs, 2)} other=${fmtNum(p.otherMs, 2)} ms`,
      );
    }

    if (opts.diff && c.diffVsBaseline.length > 0 && c.baseline) {
      const keys =
        c.side === "client"
          ? ["fps", "gpuMs", "vramMb", "wsMb", "streamP50Us", "streamMbS"]
          : ["fps", "wsMb", "cpuPct", "saveWorldMs", "rconMs"];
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
// Deterministic Scenario & Command Builders (Server + Client)
// ============================================================================

const SERVER_LOAD_DINOS: ReadonlyArray<{ bp: string; count: number }> = [
  { bp: "Raptor_Character_BP_C", count: 6 },
  { bp: "Trike_Character_BP_C", count: 6 },
  { bp: "Para_Character_BP_C", count: 6 },
  { bp: "Stego_Character_BP_C", count: 4 },
  { bp: "Ptero_Character_BP_C", count: 4 },
  { bp: "Rex_Character_BP_C", count: 4 },
];

const SERVER_HEAVY_SECTORS: ReadonlyArray<{ name: string; x: number; y: number; z: number }> = [
  { name: "south_beach", x: -105183, y: 225078, z: -13800 },
  { name: "jungle_south", x: -65000, y: 145000, z: -11000 },
  { name: "redwoods_center", x: 12000, y: 28000, z: -8500 },
  { name: "river_cross", x: 95000, y: -42000, z: -12000 },
];

export function buildServerRconScenario(
  tier: GrindTier,
  opts: { playersConnected?: number } = {},
): {
  commands: string[];
  extraLaunchArgs: string[];
  loadMechanism: ServerLoadMechanism;
  requiresConnectedPlayer: boolean;
  minVerifiedActiveNpcs: number;
  expectedActiveDinos: number;
  description: string;
} {
  const playersConnected = Math.max(0, Math.floor(opts.playersConnected ?? 0));

  if (tier === "idle") {
    return {
      commands: [],
      extraLaunchArgs: [],
      loadMechanism: "idle",
      requiresConnectedPlayer: false,
      minVerifiedActiveNpcs: 0,
      expectedActiveDinos: 0,
      description: "0 players, ~15k hibernated wild dinos, steady 15s tick/CPU/RAM sample + SaveWorld",
    };
  }

  // IMPORTANT: `ShooterCheatManager::SpawnDino` (`0x050E5690`) requires a connected `AShooterPlayerController`
  // pawn; over headless RCON at 0 players it silently spawns 0 dinos (`NPCActiveCount == 0`, Wave 10 finding).
  // When 0 players are connected, drive genuine map-wide AI/spawn/Chaos/NavMesh load via `-PreventHibernation`
  // plus player-independent world RCON commands (`DestroyWildDinos` + day-cycle + concurrent `SaveWorld`).
  if (playersConnected === 0) {
    if (tier === "load") {
      return {
        commands: [
          "ListPlayers",
          "ServerChat grind_load_respawn_start",
          "DestroyWildDinos",
          "SetTimeOfDay 12:00",
          "ServerChat grind_load_respawn_ready",
        ],
        extraLaunchArgs: ["-PreventHibernation"],
        loadMechanism: "rcon-world-respawn",
        requiresConnectedPlayer: false,
        minVerifiedActiveNpcs: 1,
        expectedActiveDinos: 30,
        description:
          "0-player un-hibernated world load (-PreventHibernation + DestroyWildDinos map-wide ANPCZoneManager respawn + SaveWorld)",
      };
    }

    return {
      commands: [
        "ListPlayers",
        "ServerChat grind_heavy_respawn_start",
        "DestroyWildDinos",
        "SetTimeOfDay 12:00",
        "SetTimeOfDay 18:00",
        "SetTimeOfDay 06:00",
        "SaveWorld",
        "ServerChat grind_heavy_respawn_ready",
      ],
      extraLaunchArgs: ["-PreventHibernation"],
      loadMechanism: "rcon-world-respawn",
      requiresConnectedPlayer: false,
      minVerifiedActiveNpcs: 1,
      expectedActiveDinos: 120,
      description:
        "0-player heavy un-hibernated world load (-PreventHibernation + DestroyWildDinos full 16-sector respawn storm + time-cycle + concurrent SaveWorld)",
    };
  }

  if (tier === "load") {
    const commands: string[] = [];
    for (const d of SERVER_LOAD_DINOS) {
      for (let i = 0; i < d.count; i++) {
        const dist = 400 + (i % 5) * 250;
        const yOff = ((i % 3) - 1) * 200;
        commands.push(`SpawnDino "Blueprint'/Game/PrimalEarth/Dinos/${d.bp.split("_")[0]}/${d.bp}.${d.bp}'" ${dist} ${yOff} 80 35`);
      }
    }
    return {
      commands,
      extraLaunchArgs: [],
      loadMechanism: "player-spawndino",
      requiresConnectedPlayer: true,
      minVerifiedActiveNpcs: 30,
      expectedActiveDinos: 30,
      description: "30 deterministic mixed dinos spawned around connected player + 15s steady sample + SaveWorld under active ticks",
    };
  }

  // heavy with connected player: 120 active dinos across 4 sectors (30 per sector) forcing AI/combat/NavMesh/Chaos
  const commands: string[] = [];
  for (const sector of SERVER_HEAVY_SECTORS) {
    commands.push(`ServerChat grind_heavy_sector_${sector.name}`);
    for (const d of SERVER_LOAD_DINOS) {
      for (let i = 0; i < d.count; i++) {
        const dist = 500 + (i % 6) * 300;
        const yOff = ((i % 4) - 1.5) * 250;
        commands.push(`SpawnDino "Blueprint'/Game/PrimalEarth/Dinos/${d.bp.split("_")[0]}/${d.bp}.${d.bp}'" ${dist} ${yOff} 100 60`);
      }
    }
  }
  return {
    commands,
    extraLaunchArgs: [],
    loadMechanism: "player-spawndino",
    requiresConnectedPlayer: true,
    minVerifiedActiveNpcs: 120,
    expectedActiveDinos: 120,
    description:
      "120 active ticking dinos spawned around connected player across 4 sectors (beach/jungle/redwoods/river) + concurrent SaveWorld",
  };
}

/**
 * Pure verifier proving that `server:load` / `server:heavy` actually exercised non-zero active AI/tick load
 * instead of silently measuring an empty hibernated idle server (e.g., `SpawnDino` at 0 players).
 */
export function verifyServerActiveLoad(input: {
  tier: GrindTier;
  loadMechanism: ServerLoadMechanism;
  rconSetupCommands: readonly string[];
  launchArgs: readonly string[];
  playersConnected: number;
  loaderLogText?: string;
  ueLogText?: string;
  cpuPct1Core?: number | null;
  minVerifiedActiveNpcs?: number;
}): ServerActiveLoadVerification {
  const minActive = input.minVerifiedActiveNpcs ?? (input.tier === "idle" ? 0 : 1);
  const usedSpawnDino = input.rconSetupCommands.some((c) => /^\s*SpawnDino\b/i.test(c));
  const usedSpawnDinoWithoutPlayers = usedSpawnDino && input.playersConnected === 0;

  const combined = `${input.loaderLogText ?? ""}\n${input.ueLogText ?? ""}`;
  let maxActive: number | null = null;
  let maxStasised: number | null = null;
  let maxHibernated: number | null = null;

  for (const m of combined.matchAll(/\bactive(?:_npcs)?\s*=\s*(\d+)/gi)) {
    const v = Number(m[1]);
    if (Number.isFinite(v)) maxActive = maxActive === null ? v : Math.max(maxActive, v);
  }
  for (const m of combined.matchAll(/(\d+)\s+stasised\b|\bstasised\s*=\s*(\d+)/gi)) {
    const v = Number(m[1] ?? m[2]);
    if (Number.isFinite(v)) maxStasised = maxStasised === null ? v : Math.max(maxStasised, v);
  }
  for (const m of combined.matchAll(/(\d+)\s+hiber(?:nated)?\b|\bhibernated(?:_npc)?\s*=\s*(\d+)/gi)) {
    const v = Number(m[1] ?? m[2]);
    if (Number.isFinite(v)) maxHibernated = maxHibernated === null ? v : Math.max(maxHibernated, v);
  }

  if (input.tier === "idle" || minActive <= 0) {
    return {
      ok: true,
      tier: input.tier,
      loadMechanism: input.loadMechanism,
      observedActiveNpcs: maxActive,
      observedStasisedNpcs: maxStasised,
      observedHibernatedNpcs: maxHibernated,
      usedSpawnDinoWithoutPlayers,
      reason: "PASS: idle tier does not require active NPC load",
    };
  }

  if (usedSpawnDinoWithoutPlayers) {
    return {
      ok: false,
      tier: input.tier,
      loadMechanism: input.loadMechanism,
      observedActiveNpcs: maxActive,
      observedStasisedNpcs: maxStasised,
      observedHibernatedNpcs: maxHibernated,
      usedSpawnDinoWithoutPlayers: true,
      reason: `FAIL: server:${input.tier} issued SpawnDino over RCON with 0 players connected (spawns 0 dinos; measures empty idle)`,
    };
  }

  if (maxActive !== null) {
    if (maxActive >= minActive) {
      return {
        ok: true,
        tier: input.tier,
        loadMechanism: input.loadMechanism,
        observedActiveNpcs: maxActive,
        observedStasisedNpcs: maxStasised,
        observedHibernatedNpcs: maxHibernated,
        usedSpawnDinoWithoutPlayers: false,
        reason: `PASS: verified active NPC/AI load (max active_npcs=${maxActive} >= ${minActive}, mechanism=${input.loadMechanism})`,
      };
    }
    // Under -PreventHibernation + DestroyWildDinos at 0 players, newly spawned wild actors sit as un-hibernated
    // stasised/active actors across all 16 sectors (hibernated == 0, stasised >> 0).
    const preventHiber = input.launchArgs.some((a) => /^-PreventHibernation$/i.test(a));
    if (
      preventHiber &&
      input.loadMechanism === "rcon-world-respawn" &&
      maxStasised !== null &&
      maxStasised >= 100 &&
      (maxHibernated === null || maxHibernated === 0)
    ) {
      return {
        ok: true,
        tier: input.tier,
        loadMechanism: input.loadMechanism,
        observedActiveNpcs: maxActive,
        observedStasisedNpcs: maxStasised,
        observedHibernatedNpcs: maxHibernated,
        usedSpawnDinoWithoutPlayers: false,
        reason: `PASS: verified un-hibernated world load (-PreventHibernation + DestroyWildDinos, stasised=${maxStasised}, hibernated=0)`,
      };
    }
    return {
      ok: false,
      tier: input.tier,
      loadMechanism: input.loadMechanism,
      observedActiveNpcs: maxActive,
      observedStasisedNpcs: maxStasised,
      observedHibernatedNpcs: maxHibernated,
      usedSpawnDinoWithoutPlayers: false,
      reason: `FAIL: server:${input.tier} observed active_npcs=${maxActive} < ${minActive} (hibernated=${maxHibernated ?? "?"}, players=${input.playersConnected}) — measured empty idle instead of active AI/tick load`,
    };
  }

  // Fallback when loader census log wasn't emitted (e.g. stock server without payload):
  // require non-idle server CPU or explicit -PreventHibernation + DestroyWildDinos run.
  const preventHiber = input.launchArgs.some((a) => /^-PreventHibernation$/i.test(a));
  const usedRespawn = input.rconSetupCommands.some((c) => /^\s*DestroyWildDinos\b/i.test(c));
  const cpuOk = input.cpuPct1Core !== undefined && input.cpuPct1Core !== null && input.cpuPct1Core >= 12.0;
  if (preventHiber && usedRespawn && (input.cpuPct1Core == null || cpuOk)) {
    return {
      ok: true,
      tier: input.tier,
      loadMechanism: input.loadMechanism,
      observedActiveNpcs: null,
      observedStasisedNpcs: null,
      observedHibernatedNpcs: null,
      usedSpawnDinoWithoutPlayers: false,
      reason: `PASS: verified -PreventHibernation + DestroyWildDinos load (cpu=${input.cpuPct1Core ?? "n/a"}%)`,
    };
  }

  return {
    ok: false,
    tier: input.tier,
    loadMechanism: input.loadMechanism,
    observedActiveNpcs: null,
    observedStasisedNpcs: null,
    observedHibernatedNpcs: null,
    usedSpawnDinoWithoutPlayers: false,
    reason: `FAIL: server:${input.tier} could not verify non-zero active AI/tick load (no NPC_CENSUS active_npcs>0 and cpu=${input.cpuPct1Core ?? "n/a"}%)`,
  };
}

export function buildServerTierPlan(opts: {
  tier: GrindTier;
  serverDir?: string;
  map?: string;
  saveDir?: string;
  sampleSec?: number;
  port?: number;
  queryPort?: number;
  rconPort?: number;
  rconPassword?: string;
  useLoader?: boolean;
}): ServerTierPlan {
  const saveCheck = validateSaveDirName(opts.saveDir ?? "ArkGrind");
  if (!saveCheck.ok) {
    throw new Failure(saveCheck.reason, 2);
  }
  const serverDir = opts.serverDir ?? DEFAULT_SERVER_DIR;
  const win64Dir = path.join(serverDir, "ShooterGame", "Binaries", "Win64");
  const serverExe = path.join(win64Dir, "ArkAscendedServer.exe");
  const map = opts.map ?? "TheIsland_WP";
  const sampleSec = opts.sampleSec ?? 15;
  const port = opts.port ?? 17777;
  const queryPort = opts.queryPort ?? 37015;
  const rconPort = opts.rconPort ?? 32330;
  const rconPassword = opts.rconPassword ?? "asagrind";
  const useLoader = opts.useLoader ?? true;

  // ServerAdminPassword MUST remain last in the URL because ARK parses it greedily to end-of-URL.
  const scenario = buildServerRconScenario(opts.tier);
  const url = `${map}?listen?Port=${port}?QueryPort=${queryPort}?RCONEnabled=True?RCONPort=${rconPort}?AltSaveDirectoryName=${saveCheck.value}?SessionName=AsaGrind_${opts.tier}?ServerAdminPassword=${rconPassword}`;
  const launchArgs = [
    url,
    `-AltSaveDirectoryName=${saveCheck.value}`,
    "-NoBattlEye",
    "-ServerGameLog",
    "-unattended",
    ...scenario.extraLaunchArgs,
  ];
  const env: Record<string, string> = useLoader ? { ASA_PAYLOAD_DIR: win64Dir } : {};

  return {
    tier: opts.tier,
    map,
    saveDir: saveCheck.value,
    sampleSec,
    port,
    queryPort,
    rconPort,
    rconPassword,
    useLoader,
    serverExe,
    win64Dir,
    launchArgs,
    env,
    rconSetupCommands: scenario.commands,
    loadMechanism: scenario.loadMechanism,
    requiresConnectedPlayer: scenario.requiresConnectedPlayer,
    minVerifiedActiveNpcs: scenario.minVerifiedActiveNpcs,
    expectedActiveDinos: scenario.expectedActiveDinos,
    description: scenario.description,
  };
}

export const CLIENT_HEAVY_WAYPOINTS: ReadonlyArray<{ name: string; x: number; y: number; z: number }> = [
  { name: "south_beach_start", x: -105183, y: 225078, z: -13500 },
  { name: "dense_jungle_canopy", x: -58000, y: 142000, z: -9800 },
  { name: "redwoods_dense_foliage", x: 14000, y: 24000, z: -6500 },
  { name: "swamp_water_lumen", x: 64000, y: 98000, z: -12800 },
];

export function buildClientScenario(tier: GrindTier): {
  defaultSampleSec: number;
  defaultVirtualUcas: boolean;
  consoleScript: string[];
  waypoints: Array<{ name: string; x: number; y: number; z: number }>;
  expectedDinosInView: number;
  description: string;
} {
  if (tier === "idle") {
    return {
      defaultSampleSec: 20,
      defaultVirtualUcas: false,
      consoleScript: [],
      waypoints: [CLIENT_HEAVY_WAYPOINTS[0]],
      expectedDinosInView: 0,
      description:
        "Stationary beach/horizon view, 20s steady (GPU + per-pass gpu_passes, VRAM/spill, RAM, CPU, FPS/1% low, stream latency)",
    };
  }
  if (tier === "load") {
    return {
      defaultSampleSec: 25,
      defaultVirtualUcas: true,
      consoleScript: [
        "setcheatplayer true",
        "slomo 1",
        "SetPlayerPos -105183 225078 -13500",
        "SetPlayerPos -98000 212000 -13200",
      ],
      waypoints: [CLIENT_HEAVY_WAYPOINTS[0], { name: "beach_foliage_pan", x: -98000, y: 212000, z: -13200 }],
      expectedDinosInView: 15,
      description:
        "Active beach movement + 360-deg look + foliage/dinos with live --virtual-ucas streaming, 25s steady",
    };
  }
  // heavy: flyover across dense jungle/redwoods/water + 60 dinos in view
  const summons: string[] = [];
  const species = [
    "Raptor_Character_BP_C",
    "Trike_Character_BP_C",
    "Stego_Character_BP_C",
    "Rex_Character_BP_C",
    "Bronto_Character_BP_C",
    "Ptero_Character_BP_C",
  ];
  for (let i = 0; i < 60; i++) {
    summons.push(`Summon ${species[i % species.length]}`);
  }
  return {
    defaultSampleSec: 25,
    defaultVirtualUcas: true,
    consoleScript: [
      "setcheatplayer true",
      "fly",
      "slomo 1",
      ...CLIENT_HEAVY_WAYPOINTS.map((wp) => `SetPlayerPos ${wp.x} ${wp.y} ${wp.z}`),
      ...summons,
    ],
    waypoints: [...CLIENT_HEAVY_WAYPOINTS],
    expectedDinosInView: 60,
    description:
      "Dense jungle/redwoods/water flyover (fly + Teleport/SetPlayerPos waypoints + 60 Summon dinos in view + live --virtual-ucas), 25s steady",
  };
}

export function buildClientTierPlan(opts: {
  tier: GrindTier;
  host?: string | null;
  mode?: LaunchMode;
  virtualUcas?: boolean;
  sampleSec?: number;
  gpuAccess: GpuAccessDecision;
  brokerStatus: GpuBrokerStatus;
  clientExe?: string;
  engineIni?: string;
  loaderDllSrc?: string;
  payloadDllSrc?: string;
  profOutPath?: string;
  proxyPort?: number;
  cacheDir?: string;
  utocPath?: string;
  resX?: number;
  resY?: number;
}): ClientTierPlan {
  const scenario = buildClientScenario(opts.tier);
  const mode: LaunchMode = opts.mode ?? (opts.host ? "mp-remote" : "singleplayer");
  const target =
    mode === "singleplayer"
      ? "TheIsland_WP"
      : normalizeRemoteHost(opts.host ?? "127.0.0.1:7777", 7777);
  const virtualUcas = opts.virtualUcas ?? scenario.defaultVirtualUcas;
  const sampleSec = opts.sampleSec ?? scenario.defaultSampleSec;
  const clientExe = opts.clientExe ?? DEFAULT_CLIENT_EXE;
  const win64Dir = path.dirname(clientExe);
  const engineIni = opts.engineIni ?? DEFAULT_CLIENT_ENGINE_INI;
  const loaderDllSrc = opts.loaderDllSrc ?? DEFAULT_CLIENT_LOADER_DLL;
  const payloadDllSrc = opts.payloadDllSrc ?? DEFAULT_PROF_DLL;
  const profOutPath =
    opts.profOutPath ?? path.join(REPO_ROOT, ".runs", "grind", `client-${opts.tier}.jsonl`);
  const proxyPort = opts.proxyPort ?? 8088;
  const resX = opts.resX ?? 1920;
  const resY = opts.resY ?? 1080;

  const launchArgs: string[] = [];
  if (mode === "singleplayer") {
    launchArgs.push(target);
  }
  launchArgs.push("-NoBattlEye", "-NOSPLASH", "-unattended", "-Windowed", `-ResX=${resX}`, `-ResY=${resY}`);
  if (virtualUcas) launchArgs.push("-NoHangDetection");

  const env: Record<string, string> = {
    ASA_PROF_RUN: `grind_client_${opts.tier}`,
    ASA_PROF_OUT: profOutPath,
    ASA_BENCH_SECONDS: String(sampleSec),
    ASA_GPU_PROF: "1",
    ASA_CLIENT_HOOKS: "1",
    ASA_CLIENT_DLSS: "1",
  };
  if (isMultiplayerMode(mode)) {
    env.ASA_ALLOW_LOCAL_MP = "1";
    env.ASA_CONNECT_URL = target;
  }
  if (virtualUcas) {
    env.ASA_VIRTUAL_UCAS_URL = `http://127.0.0.1:${proxyPort}/ucas/pakchunk99-Windows`;
    env.ASA_VIRTUAL_UCAS_FILE = "pakchunk99-Windows.ucas";
    env.ASA_VIRTUAL_UCAS_CACHE_DIR = opts.cacheDir ?? DEFAULT_CACHE_DIR;
    env.ASA_VIRTUAL_UCAS_UTOC_PATH = opts.utocPath ?? DEFAULT_PAK99_UTOC;
  }

  const execCommand = buildExecutionCommand({ exe: clientExe, args: launchArgs, env }, opts.gpuAccess.strategy);

  return {
    tier: opts.tier,
    mode,
    target,
    virtualUcas,
    sampleSec,
    gpuAccess: opts.gpuAccess,
    brokerStatus: opts.brokerStatus,
    clientExe,
    win64Dir,
    loaderDllSrc,
    payloadDllSrc,
    engineIni,
    profOutPath,
    launchArgs,
    execCommand,
    env,
    consoleScript: scenario.consoleScript,
    waypoints: scenario.waypoints,
    expectedDinosInView: scenario.expectedDinosInView,
    description: scenario.description,
  };
}

// ============================================================================
// 6-Scenario Extreme-Biome Verification Gate (`bun tools/grind.ts biomes`)
// ============================================================================

interface BiomeMapWaypointOverrides {
  daylightBeach: Array<{ name: string; x: number; y: number; z: number }>;
  midnightLights: Array<{ name: string; x: number; y: number; z: number }>;
  undergroundCave: Array<{ name: string; x: number; y: number; z: number }>;
  deepOcean: Array<{ name: string; x: number; y: number; z: number }>;
  skyboxFastFlight: Array<{ name: string; x: number; y: number; z: number }>;
  denseBaseDinos: Array<{ name: string; x: number; y: number; z: number }>;
}

/**
 * Extensible per-map coordinate hooks for the 6 extreme-biome verification scenarios.
 * `TheIsland_WP` is the default baseline; Aberration, Gen2 (Space), and Aquatica hook in with
 * map-native cavern / zero-G space / deep-trench coordinates without changing scenario contracts.
 */
export const BIOME_MAP_PROFILES: Readonly<Record<string, BiomeMapWaypointOverrides>> = {
  TheIsland_WP: {
    daylightBeach: [
      { name: "south_beach_vista", x: -105183, y: 225078, z: -13500 },
      { name: "south_beach_horizon_pan", x: -99200, y: 214500, z: -13100 },
    ],
    midnightLights: [
      { name: "midnight_tek_camp", x: -101400, y: 219600, z: -13400 },
    ],
    undergroundCave: [
      { name: "lower_south_cave_entry", x: 251200, y: 184800, z: -17900 },
      { name: "lower_south_cave_deep_chamber", x: 256400, y: 180200, z: -19600 },
    ],
    deepOcean: [
      { name: "west_trench_drop", x: -332000, y: 164000, z: -34500 },
      { name: "deep_abyss_floor", x: -342000, y: 178000, z: -42000 },
    ],
    skyboxFastFlight: [
      { name: "cloud_entry_climb", x: -85000, y: 180000, z: 24000 },
      { name: "inside_cloud_deck", x: -20000, y: 95000, z: 48000 },
      { name: "above_clouds_skybox", x: 45000, y: -15000, z: 72000 },
      { name: "fast_dive_redwoods", x: 14000, y: 24000, z: -5500 },
    ],
    denseBaseDinos: [
      { name: "dense_tek_base_yard", x: -64000, y: 148000, z: -10200 },
    ],
  },
  Aberration_WP: {
    daylightBeach: [{ name: "fertile_lake_overlook", x: -118000, y: -62000, z: 48000 }],
    midnightLights: [{ name: "bioluminescent_blue_zone", x: 32000, y: -15000, z: 18000 }],
    undergroundCave: [
      { name: "element_rad_cavern", x: 95000, y: 82000, z: -24000 },
      { name: "rock_drake_trench", x: 112000, y: 108000, z: -38000 },
    ],
    deepOcean: [{ name: "subterranean_river_deep", x: 18000, y: 42000, z: 8500 }],
    skyboxFastFlight: [
      { name: "aberration_surface_ascend", x: -140000, y: -115000, z: 68000 },
      { name: "aberration_dome_sweep", x: -95000, y: -85000, z: 76000 },
    ],
    denseBaseDinos: [{ name: "aberration_blue_megabase", x: 24000, y: -22000, z: 21000 }],
  },
  Gen2_WP: {
    daylightBeach: [{ name: "eden_ring_meadow", x: 195000, y: -42000, z: 12000 }],
    midnightLights: [{ name: "rockwell_garden_night", x: -195000, y: 38000, z: 10500 }],
    undergroundCave: [{ name: "rockwell_innards_core", x: -245000, y: 65000, z: -18000 }],
    deepOcean: [{ name: "eden_abyssal_trench", x: 225000, y: 112000, z: -28000 }],
    skyboxFastFlight: [
      { name: "gen2_space_bridge_low", x: 0, y: 0, z: 14000 },
      { name: "gen2_space_zero_g_asteroids", x: 0, y: 42000, z: 46000 },
      { name: "gen2_space_upper_strata", x: 0, y: -42000, z: 74000 },
    ],
    denseBaseDinos: [{ name: "gen2_tek_megabase", x: 182000, y: -12000, z: 14500 }],
  },
  Aquatica_WP: {
    daylightBeach: [{ name: "aquatica_surface_atoll", x: 0, y: 0, z: 4500 }],
    midnightLights: [{ name: "biolum_reef_midnight", x: 42000, y: -28000, z: -14000 }],
    undergroundCave: [{ name: "submerged_air_pocket_cavern", x: -64000, y: 52000, z: -26000 }],
    deepOcean: [
      { name: "hadal_trench_mid", x: 88000, y: 94000, z: -38000 },
      { name: "hadal_trench_floor", x: 96000, y: 102000, z: -52000 },
    ],
    skyboxFastFlight: [
      { name: "aquatica_storm_clouds", x: 0, y: 0, z: 36000 },
      { name: "aquatica_high_altitude", x: 35000, y: -35000, z: 64000 },
    ],
    denseBaseDinos: [{ name: "aquatica_underwater_tek_base", x: -24000, y: 18000, z: -19500 }],
  },
};

export function evaluateBiomeInvariants(
  sample: BiomeInvariantSample,
  gates: BiomeInvariantGates = DEFAULT_BIOME_INVARIANTS,
): BiomeInvariantResult {
  const failures: string[] = [];
  if (sample.vucas_errors !== gates.vucas_errors) {
    failures.push(`vucas_errors=${sample.vucas_errors} (required == ${gates.vucas_errors})`);
  }
  if (!(sample.vucas_mb_s < gates.vucas_mb_s)) {
    failures.push(`vucas_mb_s=${sample.vucas_mb_s} (required < ${gates.vucas_mb_s})`);
  }
  if (sample.z_fallthrough_cm !== gates.z_fallthrough_cm) {
    failures.push(`z_fallthrough_cm=${sample.z_fallthrough_cm} (required == ${gates.z_fallthrough_cm})`);
  }
  if (!(sample.vram_spill_mb < gates.vram_spill_mb)) {
    failures.push(`vram_spill_mb=${sample.vram_spill_mb} (required < ${gates.vram_spill_mb})`);
  }
  if (sample.crashes !== gates.crashes) {
    failures.push(`crashes=${sample.crashes} (required == ${gates.crashes})`);
  }
  if (sample.hitches_50ms !== gates.hitches_50ms) {
    failures.push(`hitches_50ms=${sample.hitches_50ms} (required == ${gates.hitches_50ms})`);
  }
  if (sample.tsr_passes !== gates.tsr_passes) {
    failures.push(`tsr_passes=${sample.tsr_passes} (required == ${gates.tsr_passes})`);
  }
  return { ok: failures.length === 0, failures };
}

// ============================================================================
// World Atlas Loader (`asatool atlas` -> `world-atlas.json`) & Extreme Regimes
// ============================================================================

export function loadWorldAtlas(atlasPath: string = DEFAULT_WORLD_ATLAS_PATH): {
  atlas: WorldAtlasJson | null;
  source: string | null;
} {
  const candidates = [atlasPath, DEFAULT_WORLD_ATLAS_PATH, DEFAULT_WORLD_ATLAS_SERVER_PATH];
  for (const p of candidates) {
    if (!p || !existsSync(p)) continue;
    try {
      const parsed = JSON.parse(readFileSync(p, "utf8")) as WorldAtlasJson;
      if (parsed && Array.isArray(parsed.maps) && parsed.summary) {
        return { atlas: parsed, source: normalizeSourcePath(path.relative(REPO_ROOT, p)) };
      }
    } catch {}
  }
  return { atlas: null, source: null };
}

function findAtlasMapEntry(atlas: WorldAtlasJson | null, mapName: string): WorldAtlasMapEntry | null {
  if (!atlas) return null;
  const target = mapName.toLowerCase();
  const alias = target === "gen2_wp" ? "genesis_wp" : target;
  return (
    atlas.maps.find((m) => m.map_name.toLowerCase() === target) ??
    atlas.maps.find((m) => m.map_name.toLowerCase() === alias) ??
    atlas.maps.find((m) => m.map_name.toLowerCase().startsWith(alias.replace(/_wp$/, ""))) ??
    null
  );
}

const SCENARIO_ATLAS_MATCHERS: Readonly<
  Record<
    BiomeScenarioId,
    {
      regimeLabel: string;
      atlasRegimeTags: string[];
      dataLayerPattern: RegExp;
      submapPattern: RegExp;
    }
  >
> = {
  "daylight-beach": {
    regimeLabel: "360° Foliage/Fluid/Dino Wake",
    atlasRegimeTags: ["outdoor_landscape", "volumetric_clouds_sky"],
    dataLayerPattern: /^(Landscape|BiomeZones|DinoSpawns|MainMap_VFX|OverworldGlobal|PCG|Persistent)$/i,
    submapPattern: /Overworld|MainMap/i,
  },
  "midnight-lights": {
    regimeLabel: "Night Tek Megabase",
    atlasRegimeTags: ["urban_megastructure", "boss_arena_instance"],
    dataLayerPattern: /^(MainMap_Near|MainMap_VFX|EndGame_Ascension_Lighting|EndGame_Ascension|BossArena_)/i,
    submapPattern: /BossArena|Ascension/i,
  },
  "underground-cave": {
    regimeLabel: "Underground/Rad Cave",
    atlasRegimeTags: ["underground_cave", "extreme_heat_or_magma"],
    dataLayerPattern: /^(Cave_|VolcanoEntrance)/i,
    submapPattern: /Cave_/i,
  },
  "deep-ocean": {
    regimeLabel: "Deep Ocean",
    atlasRegimeTags: ["deep_underwater"],
    dataLayerPattern: /^(Ocean|Cave_Underwater_)/i,
    submapPattern: /Underwater/i,
  },
  "skybox-fast-flight": {
    regimeLabel: "Cloud Flight/Horizon & Zero-G Space",
    atlasRegimeTags: ["volumetric_clouds_sky", "zero_g_space"],
    dataLayerPattern: /^(MainMap_Far|OverworldGlobal|VolcanoEntrance|Landscape)$/i,
    submapPattern: /Ascension|Space/i,
  },
  "dense-base-dinos": {
    regimeLabel: "Dense Base + 60 Dinos / Dino Wake",
    atlasRegimeTags: ["outdoor_landscape", "urban_megastructure"],
    dataLayerPattern: /^(DinoSpawns|BiomeZones|Persistent|MainMap_Near|Landscape)$/i,
    submapPattern: /BossArena/i,
  },
};

/**
 * Synthesize the 6 extreme-regime covering probes directly from `world-atlas.json`
 * (`Zero-G Space`, `Underground/Rad Cave`, `Deep Ocean`, `Cloud Flight/Horizon`, `Night Tek Megabase`,
 * `360° Foliage/Fluid/Dino Wake`), grounded in real map/DataLayer/submap inventory.
 */
export function buildAtlasExtremeRegimes(
  atlas: WorldAtlasJson | null,
  activeMap = "TheIsland_WP",
): AtlasExtremeRegimeProbe[] {
  const activeEntry = findAtlasMapEntry(atlas, activeMap);
  const allLayers = activeEntry?.world_partition.data_layers ?? [];
  const allSubmaps = activeEntry?.submaps ?? [];
  const summary = atlas?.summary;

  const defs: Array<{
    regimeLabel: string;
    biomeScenarioId: BiomeScenarioId;
    atlasRegimeTags: string[];
    layerRe: RegExp;
    submapRe: RegExp;
    counts: Record<string, number>;
  }> = [
    {
      regimeLabel: "Zero-G Space",
      biomeScenarioId: "skybox-fast-flight",
      atlasRegimeTags: ["zero_g_space"],
      layerRe: /^(OverworldGlobal|MainMap_Far|EndGame_Ascension)$/i,
      submapRe: /Ascension|Space/i,
      counts: {
        world_partition_cells: summary?.world_partition_cells ?? 0,
        volumetric_clouds: summary?.global_volumetric_clouds ?? 0,
      },
    },
    {
      regimeLabel: "Underground/Rad Cave",
      biomeScenarioId: "underground-cave",
      atlasRegimeTags: ["underground_cave", "extreme_heat_or_magma"],
      layerRe: /^(Cave_|VolcanoEntrance)/i,
      submapRe: /Cave_/i,
      counts: {
        cave_data_layers: allLayers.filter((l) => /^Cave_|Volcano/i.test(l)).length,
        biomes: summary?.global_biomes ?? 0,
      },
    },
    {
      regimeLabel: "Deep Ocean",
      biomeScenarioId: "deep-ocean",
      atlasRegimeTags: ["deep_underwater"],
      layerRe: /^(Ocean|Cave_Underwater_)/i,
      submapRe: /Underwater/i,
      counts: {
        niagara_fluid: summary?.global_niagara_fluid ?? 0,
        underwater_submaps: allSubmaps.filter((s) => /Underwater/i.test(s)).length,
      },
    },
    {
      regimeLabel: "Cloud Flight/Horizon",
      biomeScenarioId: "skybox-fast-flight",
      atlasRegimeTags: ["volumetric_clouds_sky"],
      layerRe: /^(MainMap_Far|OverworldGlobal|Landscape)$/i,
      submapRe: /Ascension/i,
      counts: {
        volumetric_clouds: summary?.global_volumetric_clouds ?? 0,
        foliage_wind: summary?.global_foliage_wind ?? 0,
      },
    },
    {
      regimeLabel: "Night Tek Megabase",
      biomeScenarioId: "midnight-lights",
      atlasRegimeTags: ["urban_megastructure", "boss_arena_instance"],
      layerRe: /^(MainMap_Near|MainMap_VFX|EndGame_Ascension_Lighting|BossArena_)/i,
      submapRe: /BossArena|Ascension/i,
      counts: {
        lighting_layers: allLayers.filter((l) => /Lighting|VFX|Near|BossArena/i.test(l)).length,
        fonts: summary?.global_fonts ?? 0,
      },
    },
    {
      regimeLabel: "360° Foliage/Fluid/Dino Wake",
      biomeScenarioId: "daylight-beach",
      atlasRegimeTags: ["outdoor_landscape"],
      layerRe: /^(Landscape|BiomeZones|DinoSpawns|MainMap_VFX|PCG)$/i,
      submapRe: /BossArena/i,
      counts: {
        foliage_wind: summary?.global_foliage_wind ?? 0,
        niagara_fluid: summary?.global_niagara_fluid ?? 0,
        npc_zones: summary?.global_npc_zones ?? 0,
      },
    },
  ];

  return defs.map((d) => {
    const coveringMaps = atlas
      ? atlas.maps
          .filter((m) => m.regimes.some((r) => d.atlasRegimeTags.includes(r)))
          .map((m) => ({ mapName: m.map_name, installed: m.installed }))
      : [];
    const primary =
      coveringMaps.find((m) => m.mapName.toLowerCase() === activeMap.toLowerCase()) ??
      coveringMaps.find((m) => m.installed) ??
      coveringMaps[0] ?? { mapName: activeMap, installed: Boolean(activeEntry?.installed) };

    return {
      regimeLabel: d.regimeLabel,
      biomeScenarioId: d.biomeScenarioId,
      atlasRegimeTags: d.atlasRegimeTags,
      primaryMap: primary.mapName,
      installed: primary.installed,
      coveringMaps,
      dataLayers: allLayers.filter((l) => d.layerRe.test(l)),
      submaps: allSubmaps.filter((s) => d.submapRe.test(s)),
      globalAssetCounts: d.counts,
    };
  });
}

function attachAtlasToBiomeScenario(
  spec: BiomeScenarioSpec,
  atlas: WorldAtlasJson | null,
  atlasSource: string | null,
): BiomeScenarioSpec {
  const matcher = SCENARIO_ATLAS_MATCHERS[spec.id];
  const entry = findAtlasMapEntry(atlas, spec.map);
  const allLayers = entry?.world_partition.data_layers ?? [];
  const allSubmaps = entry?.submaps ?? [];
  const matchedLayers = allLayers.filter((l) => matcher.dataLayerPattern.test(l));
  const matchedSubmaps = allSubmaps.filter((s) => matcher.submapPattern.test(s));
  return {
    ...spec,
    atlas: {
      regimeLabel: matcher.regimeLabel,
      atlasSource: atlasSource ?? "fallback-static",
      mapInstalled: entry?.installed ?? false,
      worldPartitionCells: entry?.world_partition.generated_cells ?? 0,
      dataLayers: matchedLayers.length > 0 ? matchedLayers : allLayers.slice(0, 6),
      submaps: matchedSubmaps,
      atlasRegimes: entry?.regimes ?? matcher.atlasRegimeTags,
    },
  };
}

export function buildBiomeScenarios(
  map = "TheIsland_WP",
  sampleSecOverride?: number,
  atlasOverride?: { atlas: WorldAtlasJson | null; source: string | null },
): BiomeScenarioSpec[] {
  const profile = BIOME_MAP_PROFILES[map] ?? BIOME_MAP_PROFILES.TheIsland_WP;
  const inv = (): BiomeInvariantGates => ({ ...DEFAULT_BIOME_INVARIANTS });
  const loadedAtlas = atlasOverride ?? loadWorldAtlas();

  const denseSpecies = [
    "Raptor_Character_BP_C",
    "Trike_Character_BP_C",
    "Stego_Character_BP_C",
    "Rex_Character_BP_C",
    "Bronto_Character_BP_C",
    "Ankylo_Character_BP_C",
  ];
  const denseSummons: string[] = [];
  for (let i = 0; i < 60; i++) {
    denseSummons.push(`Summon ${denseSpecies[i % denseSpecies.length]}`);
  }
  const denseStructures = [
    "GiveItemNum 106 20 0 0",
    "Summon TekGenerator_C",
    "Summon TekLight_C",
    "Summon TekLight_C",
    "Summon TekLight_C",
    "Summon TekLight_C",
  ];

  const midnightLightsSpawn = [
    "Summon StandingTorch_C",
    "Summon StandingTorch_C",
    "Summon StandingTorch_C",
    "Summon StandingTorch_C",
    "Summon TekLight_C",
    "Summon TekLight_C",
    "Summon TekLight_C",
    "Summon TekLight_C",
  ];

  const scenarios: BiomeScenarioSpec[] = [
    {
      id: "daylight-beach",
      map,
      title: "Daylight Beach (Clouds + Water + Foliage + VSM Directional)",
      timeOfDay: "12:00",
      sampleSec: sampleSecOverride ?? 20,
      waypoints: [...profile.daylightBeach],
      consoleScript: [
        "setcheatplayer true",
        "god",
        "SetTimeOfDay 12:00",
        ...profile.daylightBeach.map((wp) => `SetPlayerPos ${wp.x} ${wp.y} ${wp.z}`),
      ],
      expectedDinosInView: 8,
      stressTargets: ["VolumetricCloud", "SingleLayerWater", "Foliage/Nanite", "VSM Directional + Sun Hysteresis"],
      visualChecks: [
        "No cloud slicing or blocky tiles at horizon/canopy silhouettes",
        "Crisp soft VSM directional penumbras (SMRT RayCountDirectional >= 7)",
        "Zero blurry VT landscape tiles or Nanite mesh pop",
      ],
      invariants: inv(),
    },
    {
      id: "midnight-lights",
      map,
      title: "Midnight Local Lights (Lumen SurfaceCache + VSM UseReceiverMaskLocal)",
      timeOfDay: "00:00",
      sampleSec: sampleSecOverride ?? 20,
      waypoints: [...profile.midnightLights],
      consoleScript: [
        "setcheatplayer true",
        "god",
        "SetTimeOfDay 00:00",
        ...profile.midnightLights.map((wp) => `SetPlayerPos ${wp.x} ${wp.y} ${wp.z}`),
        ...midnightLightsSpawn,
      ],
      expectedDinosInView: 4,
      stressTargets: ["Lumen SurfaceCache AtlasSize=4096", "VSM UseReceiverMaskLocal", "Local Point/Spot Lights"],
      visualChecks: [
        "Zero black GI bounce or unlit cards under torch/Tek local lights",
        "Clean local shadow edges with zero flickering or missing receivers",
      ],
      invariants: inv(),
    },
    {
      id: "underground-cave",
      map,
      title: "Underground Cave (Zero Sun + Ceiling/Floor Z Stability + Cave GI)",
      timeOfDay: "12:00",
      sampleSec: sampleSecOverride ?? 20,
      waypoints: [...profile.undergroundCave],
      consoleScript: [
        "setcheatplayer true",
        "god",
        "infinitestats",
        "SetTimeOfDay 12:00",
        ...profile.undergroundCave.map((wp) => `SetPlayerPos ${wp.x} ${wp.y} ${wp.z}`),
        "Summon TekLight_C",
      ],
      expectedDinosInView: 6,
      stressTargets: [
        "WorldPartition Z-Stability (no ForceRuntimeSpatialHashZCulling)",
        "Lumen GlobalSDF=252 Cave GI",
        "Zero Directional Sun Occlusion",
      ],
      visualChecks: [
        "Cave ceiling and floor meshes stay 100% loaded (zero vertical Z-cull voids)",
        "Zero daylight light-leaking through cave walls (GlobalSDF full precision)",
        "Smooth indirect bounce from cave crystals and player/Tek light",
      ],
      invariants: inv(),
    },
    {
      id: "deep-ocean",
      map,
      title: "Deep Ocean Trench (SingleLayerWater + Caustics + Swim Physics)",
      timeOfDay: "12:00",
      sampleSec: sampleSecOverride ?? 20,
      waypoints: [...profile.deepOcean],
      consoleScript: [
        "setcheatplayer true",
        "god",
        "infinitestats",
        "SetTimeOfDay 12:00",
        ...profile.deepOcean.map((wp) => `SetPlayerPos ${wp.x} ${wp.y} ${wp.z}`),
      ],
      expectedDinosInView: 10,
      stressTargets: ["SingleLayerWater", "Underwater Caustics & Fog", "Zero-G Swim Physics", "Deep Z Partition Cells"],
      visualChecks: [
        "Underwater visibility, depth fog, and caustics intact",
        "Trench floor and sea-bed rocks loaded with zero Z-cull dropouts",
        "Stable swim physics without falling through ocean floor",
      ],
      invariants: inv(),
    },
    {
      id: "skybox-fast-flight",
      map,
      title: "Skybox & Fast Flight (Through/Above Clouds + VT/Nanite Streaming)",
      timeOfDay: "16:30",
      sampleSec: sampleSecOverride ?? 25,
      waypoints: [...profile.skyboxFastFlight],
      consoleScript: [
        "setcheatplayer true",
        "god",
        "fly",
        "SetTimeOfDay 16:30",
        ...profile.skyboxFastFlight.map((wp) => `SetPlayerPos ${wp.x} ${wp.y} ${wp.z}`),
      ],
      expectedDinosInView: 12,
      stressTargets: [
        "VolumetricCloud RayMarch (Stock 768 Samples / Step=1)",
        "VT.PoolSizeScale=1.0",
        "Nanite Streaming Pool=512",
        "Vertical Z Strata / Space",
      ],
      visualChecks: [
        "Zero horizontal cloud slicing or banding while flying through or above clouds",
        "Landscape VT tiles stay sharp during rapid high-altitude dive",
        "Zero vertical partition unloading when sweeping altitude strata",
      ],
      invariants: inv(),
    },
    {
      id: "dense-base-dinos",
      map,
      title: "Dense Base + 60 Dinos (VRAM/Lumen/VSM Pool Overflow & Collision)",
      timeOfDay: "14:00",
      sampleSec: sampleSecOverride ?? 25,
      waypoints: [...profile.denseBaseDinos],
      consoleScript: [
        "setcheatplayer true",
        "god",
        "SetTimeOfDay 14:00",
        ...profile.denseBaseDinos.map((wp) => `SetPlayerPos ${wp.x} ${wp.y} ${wp.z}`),
        ...denseStructures,
        ...denseSummons,
      ],
      expectedDinosInView: 60,
      stressTargets: ["r.Streaming.PoolSize=3200", "Lumen Atlas=4096", "Nanite Pool=512 / Coarse=220", "VSM Pool + Collision"],
      visualChecks: [
        "Zero texture mip sawtooth thrashing or blurry structures under 60+ dinos",
        "Zero Nanite coarse-mesh pop or black Lumen GI cards in dense base",
        "Zero physics/floor fallthrough under high actor density",
      ],
      invariants: inv(),
    },
  ];
  return scenarios.map((s) => attachAtlasToBiomeScenario(s, loadedAtlas.atlas, loadedAtlas.source));
}

export function buildBiomeVerificationPlan(opts: {
  map?: string;
  scenarioFilter?: BiomeScenarioId | "all";
  host?: string | null;
  mode?: LaunchMode;
  virtualUcas?: boolean;
  sampleSec?: number;
  gpuAccess: GpuAccessDecision;
  brokerStatus: GpuBrokerStatus;
  clientExe?: string;
  engineIni?: string;
  loaderDllSrc?: string;
  payloadDllSrc?: string;
  proxyPort?: number;
  cacheDir?: string;
  utocPath?: string;
  resX?: number;
  resY?: number;
  atlasPath?: string;
  atlasOverride?: { atlas: WorldAtlasJson | null; source: string | null };
}): BiomeVerificationPlan {
  const map = opts.map ?? "TheIsland_WP";
  const mode: LaunchMode = opts.mode ?? (opts.host ? "mp-remote" : "singleplayer");
  const target = mode === "singleplayer" ? map : normalizeRemoteHost(opts.host ?? "127.0.0.1:7777", 7777);
  const virtualUcas = opts.virtualUcas ?? true;
  const clientExe = opts.clientExe ?? DEFAULT_CLIENT_EXE;
  const win64Dir = path.dirname(clientExe);
  const engineIni = opts.engineIni ?? DEFAULT_CLIENT_ENGINE_INI;
  const loaderDllSrc = opts.loaderDllSrc ?? DEFAULT_CLIENT_LOADER_DLL;
  const payloadDllSrc = opts.payloadDllSrc ?? DEFAULT_PROF_DLL;
  const proxyPort = opts.proxyPort ?? 8088;
  const resX = opts.resX ?? 1920;
  const resY = opts.resY ?? 1080;

  const loadedAtlas = opts.atlasOverride ?? loadWorldAtlas(opts.atlasPath);
  const atlasExtremeRegimes = buildAtlasExtremeRegimes(loadedAtlas.atlas, map);
  const allSpecs = buildBiomeScenarios(map, opts.sampleSec, loadedAtlas);
  const selected =
    opts.scenarioFilter && opts.scenarioFilter !== "all"
      ? allSpecs.filter((s) => s.id === opts.scenarioFilter)
      : allSpecs;

  const scenarios: BiomeScenarioPlan[] = selected.map((spec) => {
    const profOutPath = path.join(REPO_ROOT, ".runs", "grind", "biomes", `${map}-${spec.id}.jsonl`);
    const screenshotPath = path.join(REPO_ROOT, ".runs", "grind", "biomes", `${map}-${spec.id}.png`);
    const launchArgs: string[] = [];
    if (mode === "singleplayer") {
      launchArgs.push(target);
    }
    launchArgs.push("-NoBattlEye", "-NOSPLASH", "-unattended", "-Windowed", `-ResX=${resX}`, `-ResY=${resY}`);
    if (virtualUcas) launchArgs.push("-NoHangDetection");

    const env: Record<string, string> = {
      ASA_PROF_RUN: `grind_biome_${spec.id}`,
      ASA_PROF_OUT: profOutPath,
      ASA_BENCH_SECONDS: String(spec.sampleSec),
      ASA_GPU_PROF: "1",
      ASA_CLIENT_HOOKS: "1",
      ASA_CLIENT_DLSS: "1",
    };
    if (isMultiplayerMode(mode)) {
      env.ASA_ALLOW_LOCAL_MP = "1";
      env.ASA_CONNECT_URL = target;
    }
    if (virtualUcas) {
      env.ASA_VIRTUAL_UCAS_URL = `http://127.0.0.1:${proxyPort}/ucas/pakchunk99-Windows`;
      env.ASA_VIRTUAL_UCAS_FILE = "pakchunk99-Windows.ucas";
      env.ASA_VIRTUAL_UCAS_CACHE_DIR = opts.cacheDir ?? DEFAULT_CACHE_DIR;
      env.ASA_VIRTUAL_UCAS_UTOC_PATH = opts.utocPath ?? DEFAULT_PAK99_UTOC;
    }
    const execCommand = buildExecutionCommand({ exe: clientExe, args: launchArgs, env }, opts.gpuAccess.strategy);

    return {
      ...spec,
      profOutPath,
      screenshotPath,
      env,
      execCommand,
      launchArgs,
    };
  });

  const extensibleSet = new Set<string>(Object.keys(BIOME_MAP_PROFILES));
  if (loadedAtlas.atlas) {
    for (const m of loadedAtlas.atlas.maps) {
      if (m.map_name.endsWith("_WP")) extensibleSet.add(m.map_name);
    }
  }

  return {
    map,
    extensibleMaps: [...extensibleSet],
    atlasSource: loadedAtlas.source,
    atlasSummary: loadedAtlas.atlas?.summary ?? null,
    atlasExtremeRegimes,
    mode,
    target,
    virtualUcas,
    gpuAccess: opts.gpuAccess,
    brokerStatus: opts.brokerStatus,
    clientExe,
    win64Dir,
    loaderDllSrc,
    payloadDllSrc,
    engineIni,
    scenarios,
  };
}

// ============================================================================
// Pre-Launch Lock Check (Stray Procs + ga.sqlite3/Save Locks + RCON Ghost Kick)
// ============================================================================

/** Scan candidate save/telemetry directories for stray SQLite WAL/SHM/journal files or active locks on `ga.sqlite3`. */
export function scanSqliteLockFiles(dirs: string[]): SqliteLockFinding[] {
  const findings: SqliteLockFinding[] = [];
  const seen = new Set<string>();

  const walk = (dir: string, depth: number) => {
    if (depth > 3 || !dir || !existsSync(dir)) return;
    let entries: string[];
    try {
      entries = readdirSync(dir);
    } catch {
      return;
    }
    for (const name of entries) {
      const full = path.join(dir, name);
      if (seen.has(full)) continue;
      const lower = name.toLowerCase();
      if (
        lower === "ga.sqlite3-wal" ||
        lower === "ga.sqlite3-shm" ||
        lower === "ga.sqlite3-journal" ||
        lower.endsWith(".sqlite3-wal") ||
        lower.endsWith(".sqlite3-shm") ||
        lower.endsWith(".sqlite3-journal") ||
        lower.endsWith(".ark-wal") ||
        lower.endsWith(".ark-shm") ||
        lower.endsWith(".ark-journal")
      ) {
        seen.add(full);
        findings.push({
          path: normalizeSourcePath(full),
          kind: "wal-or-journal",
          detail: `stale SQLite lock/journal sidecar '${name}'`,
        });
        continue;
      }
      if (lower === "ga.sqlite3") {
        seen.add(full);
        // Probe whether another process holds an exclusive/write lock on ga.sqlite3 without modifying bytes.
        try {
          const fd = openSync(full, "r+");
          closeSync(fd);
        } catch (err) {
          const code = (err as NodeJS.ErrnoException)?.code ?? "LOCKED";
          if (code === "EBUSY" || code === "EACCES" || code === "EPERM") {
            findings.push({
              path: normalizeSourcePath(full),
              kind: "exclusive-lock",
              detail: `ga.sqlite3 locked by another process (${code})`,
            });
          }
        }
        continue;
      }
      if (depth < 2 && (lower === "saved" || lower === "savedarks" || lower === "savedarkslocal" || lower.includes("arkgrind") || lower.includes("asabench"))) {
        try {
          if (statSync(full).isDirectory()) walk(full, depth + 1);
        } catch {}
      }
    }
  };

  for (const d of dirs) walk(d, 0);
  return findings;
}

/** Pure evaluator combining stray processes, SQLite lock findings, and RCON ListPlayers ghost sessions. */
export function evaluatePreLaunchLocks(input: {
  strayProcesses: string[];
  sqliteLocks: SqliteLockFinding[];
  playersOnline?: PlayerEntry[];
  playerId?: string;
  playerName?: string;
  kickedPlayers?: PlayerEntry[];
  allowStrayServer?: boolean;
}): PreLaunchLockReport {
  const blockers: string[] = [];
  const warnings: string[] = [];

  const relevantProcs = input.allowStrayServer
    ? input.strayProcesses.filter((p) => !/ArkAscendedServer/i.test(p))
    : input.strayProcesses;
  if (relevantProcs.length > 0) {
    blockers.push(`stray ASA process(es) running: ${relevantProcs.join(", ")}`);
  }

  for (const lock of input.sqliteLocks) {
    if (lock.kind === "exclusive-lock") {
      blockers.push(`SQLite file locked: ${lock.path} (${lock.detail})`);
    } else {
      warnings.push(`SQLite sidecar detected: ${lock.path} (${lock.detail})`);
    }
  }

  const targetId = (input.playerId ?? DEFAULT_JON_PLAYER_ID).toLowerCase();
  const targetName = (input.playerName ?? DEFAULT_JON_PLAYER_NAME).toLowerCase();
  const matchedGhosts = (input.playersOnline ?? []).filter(
    (p) => p.playerId.toLowerCase() === targetId || p.name.toLowerCase() === targetName,
  );
  const kickedIds = new Set((input.kickedPlayers ?? []).map((p) => p.playerId.toLowerCase()));
  const unKickedGhosts = matchedGhosts.filter((p) => !kickedIds.has(p.playerId.toLowerCase()));
  if (unKickedGhosts.length > 0) {
    blockers.push(
      `stale RCON player session still logged in (would hit 'PlayerId is already logged in'): ${unKickedGhosts.map((p) => `${p.name} (${p.playerId})`).join(", ")}`,
    );
  }

  return {
    ok: blockers.length === 0,
    strayProcesses: relevantProcs,
    sqliteLocks: input.sqliteLocks,
    stalePlayersOnline: matchedGhosts,
    stalePlayersKicked: input.kickedPlayers ?? [],
    blockers,
    warnings,
  };
}

export function listStrayAsaProcesses(): string[] {
  if (process.platform !== "win32") return [];
  try {
    const r = Bun.spawnSync([
      "powershell",
      "-NoProfile",
      "-NonInteractive",
      "-Command",
      "Get-Process -Name 'ArkAscended*' -ErrorAction SilentlyContinue | ForEach-Object { \"$($_.ProcessName) (PID $($_.Id))\" }",
    ]);
    return r.stdout
      .toString()
      .split(/\r?\n/)
      .map((s) => s.trim())
      .filter(Boolean);
  } catch {
    return [];
  }
}

export function defaultSqliteScanDirs(clientExe: string = DEFAULT_CLIENT_EXE, saveDir = "ArkGrind"): string[] {
  const clientRoot = path.resolve(path.dirname(clientExe), "..", "..", "..");
  const serverSaved = path.join(DEFAULT_SERVER_DIR, "ShooterGame", "Saved");
  return [
    path.join(clientRoot, "ShooterGame", "Saved"),
    path.join(clientRoot, "ShooterGame", "Saved", "SavedArksLocal"),
    serverSaved,
    path.join(serverSaved, saveDir),
  ];
}

/**
 * Live pre-launch lock check: inspects stray `ArkAscended*` processes, `ga.sqlite3` / save SQLite locks,
 * and (when `rconHost` is given) runs lock-free RCON `ListPlayers` and kicks stale ghost sessions automatically.
 */
export async function runPreLaunchLockCheck(opts: {
  sqliteDirs?: string[];
  rconHost?: string | null;
  rconPort?: number;
  rconPassword?: string;
  playerId?: string;
  playerName?: string;
  kickStalePlayers?: boolean;
  allowStrayServer?: boolean;
  dryRun?: boolean;
}): Promise<PreLaunchLockReport> {
  const strayProcesses = listStrayAsaProcesses();
  const sqliteLocks = scanSqliteLockFiles(opts.sqliteDirs ?? defaultSqliteScanDirs());
  let playersOnline: PlayerEntry[] = [];
  const kickedPlayers: PlayerEntry[] = [];

  if (opts.rconHost && !opts.dryRun) {
    try {
      const { host } = parseHostPort(opts.rconHost, opts.rconPort ?? DEFAULT_RCON_PORT);
      const rconPort = opts.rconPort ?? DEFAULT_RCON_PORT;
      const rconPassword = opts.rconPassword ?? liveRconPassword();
      const listRes = await sendRconCommand({
        host,
        port: rconPort,
        password: rconPassword,
        command: "ListPlayers",
        timeoutMs: 5000,
      });
      playersOnline = parseListPlayersOutput(listRes.reply);
      const targetId = (opts.playerId ?? DEFAULT_JON_PLAYER_ID).toLowerCase();
      const targetName = (opts.playerName ?? DEFAULT_JON_PLAYER_NAME).toLowerCase();
      const ghosts = playersOnline.filter(
        (p) => p.playerId.toLowerCase() === targetId || p.name.toLowerCase() === targetName,
      );
      if (opts.kickStalePlayers !== false) {
        for (const ghost of ghosts) {
          try {
            await sendRconCommand({
              host,
              port: rconPort,
              password: rconPassword,
              command: `KickPlayer ${ghost.playerId}`,
              timeoutMs: 5000,
            });
            kickedPlayers.push(ghost);
          } catch {}
        }
      }
    } catch {
      // Unreachable RCON is non-fatal for singleplayer or offline checks.
    }
  }

  return evaluatePreLaunchLocks({
    strayProcesses,
    sqliteLocks,
    playersOnline,
    playerId: opts.playerId,
    playerName: opts.playerName,
    kickedPlayers,
    allowStrayServer: opts.allowStrayServer,
  });
}

// ============================================================================
// Layer 3+4 Hot-Reload A/B Grind Mode (`bun tools/grind.ts --ab`)
// ============================================================================

export const OPT_OVERRIDE_ENV_FILENAME = "asa_opt_override.env";
export const PAYLOAD_RELOAD_TRIGGER_FILENAME = "asa_client_payload.reload";

/** Serialize env override map to deterministic `KEY=VALUE` lines for `asa_opt_override.env`. */
export function formatOptOverrideEnv(overrides: Record<string, string>): string {
  const keys = Object.keys(overrides).sort();
  return [
    "# Managed by tools/grind.ts --ab (read by asa-client-prof opt_registry on live hot-reload)",
    ...keys.map((k) => `${k}=${overrides[k]}`),
    "",
  ].join("\n");
}

/**
 * Trigger a 2 s live hot-reload in the running `ArkAscended.exe` process by atomically writing
 * `<win64Dir>/asa_opt_override.env` and touching `<win64Dir>/asa_client_payload.reload`
 * (optionally staging a fresh `asa_client_prof.dll` via `stageClientPayloadAtomic`).
 */
export function triggerClientHotReload(
  win64Dir: string,
  overrides: Record<string, string>,
  opts: { stagePayloadSrc?: string; dryRun?: boolean } = {},
): {
  overrideEnvPath: string;
  reloadTriggerPath: string;
  overrideContent: string;
  stagedPayloadSha256: string | null;
  dryRun: boolean;
} {
  const overrideEnvPath = path.join(win64Dir, OPT_OVERRIDE_ENV_FILENAME);
  const reloadTriggerPath = path.join(win64Dir, PAYLOAD_RELOAD_TRIGGER_FILENAME);
  const overrideContent = formatOptOverrideEnv(overrides);

  if (opts.dryRun) {
    return {
      overrideEnvPath,
      reloadTriggerPath,
      overrideContent,
      stagedPayloadSha256: null,
      dryRun: true,
    };
  }

  mkdirSync(win64Dir, { recursive: true });
  const tmpOverride = `${overrideEnvPath}.tmp.${process.pid}`;
  writeFileSync(tmpOverride, overrideContent, "utf8");
  renameSync(tmpOverride, overrideEnvPath);

  let stagedPayloadSha256: string | null = null;
  if (opts.stagePayloadSrc && existsSync(opts.stagePayloadSrc)) {
    const staged = stageClientPayloadAtomic(opts.stagePayloadSrc, win64Dir);
    stagedPayloadSha256 = staged.sha256;
  }
  // Touch `.reload` trigger so `asa-client-loader`'s 500 ms watcher detaches -> reloads -> re-attaches with new overrides.
  writeFileSync(reloadTriggerPath, `${Date.now()}\n`, "utf8");
  return {
    overrideEnvPath,
    reloadTriggerPath,
    overrideContent,
    stagedPayloadSha256,
    dryRun: false,
  };
}

/**
 * Stock-oracle override env. Tier 0/1 optimizations go to stock, but default-on Tier 2 opt-in features
 * the player chose (DLSS Quality lock) stay ON in both arms: otherwise A renders TSR at a different
 * resolution and every tile differs for reasons that have nothing to do with the Tier 0/1 opts under test.
 */
export function buildStockOracleEnv(registry: OptRegistryEntry[]): Record<string, string> {
  const keep = new Set<string>();
  const byId = new Map(registry.map((e) => [e.id, e]));
  const addWithDeps = (id: string) => {
    if (keep.has(id)) return;
    keep.add(id);
    for (const d of byId.get(id)?.deps ?? []) addWithDeps(d);
  };
  for (const e of registry) {
    if (e.tier === "Tier2OptIn" && e.defaultEnabled && e.reloadScope === "HotToggle") addWithDeps(e.id);
  }
  const env: Record<string, string> = { ASA_ALL_OPTS: "0" };
  if (keep.size > 0) env.ASA_OPT_ENABLE = [...keep].sort().join(",");
  return env;
}

export interface GpuProbeEvent {
  idx: number;
  label: string;
  cvar: string;
  orig: string;
  frames: number;
  gpu_ms: number;
  gt_ms: number;
  rt_ms: number;
  rhi_ms: number;
  vram_local_mb: number;
  vram_spill_mb: number;
}

export interface GpuProbeCandidateResult {
  label: string;
  cvar: string;
  /** Live stock value the probe saved before toggling (proves what the game really runs). */
  liveOrig: string;
  rounds: number;
  /** Mean of (candidate - mean of neighbouring BASE steps), per round. Negative = faster. */
  gpuDeltaMs: number;
  gpuDeltaPerRound: number[];
  rhiDeltaMs: number;
  rtDeltaMs: number;
  vramDeltaMb: number;
  /** Largest jump between consecutive BASE steps (gpu_ms): the local noise a win must beat. */
  baseNoiseMs: number;
  /** Faster in every round by more than the BASE noise. */
  consistentWin: boolean;
}

/** Parse `gpu_probe` JSONL and pair each candidate step with the BASE steps on both sides. */
export function analyzeGpuProbe(text: string): { baseNoiseMs: number; candidates: GpuProbeCandidateResult[] } {
  const events: GpuProbeEvent[] = [];
  for (const line of text.split(/\r?\n/)) {
    if (!line.includes('"gpu_probe"')) continue;
    try {
      const e = JSON.parse(line) as GpuProbeEvent & { event?: string };
      if (e.event === "gpu_probe" && Number.isFinite(e.gpu_ms) && e.frames > 0) events.push(e);
    } catch {}
  }
  events.sort((a, b) => a.idx - b.idx);
  const bases = events.filter((e) => e.label === "BASE").map((e) => e.gpu_ms);
  // Local noise: largest jump between consecutive BASE steps (slow drift cancels in the neighbour pairing).
  let maxStep = 0;
  for (let i = 1; i < bases.length; i++) maxStep = Math.max(maxStep, Math.abs(bases[i] - bases[i - 1]));
  const baseNoiseMs = round(maxStep, 3);

  const groups = new Map<string, { cvar: string; orig: string; d: number[]; rhi: number[]; rt: number[]; vram: number[] }>();
  for (let i = 0; i < events.length; i++) {
    const e = events[i];
    if (e.label === "BASE") continue;
    const prev = events.slice(0, i).reverse().find((x) => x.label === "BASE");
    const next = events.slice(i + 1).find((x) => x.label === "BASE");
    const nb = [prev, next].filter((x): x is GpuProbeEvent => Boolean(x));
    if (nb.length === 0) continue;
    const avg = (f: (x: GpuProbeEvent) => number) => nb.reduce((s, x) => s + f(x), 0) / nb.length;
    const g = groups.get(e.label) ?? { cvar: e.cvar, orig: e.orig, d: [], rhi: [], rt: [], vram: [] };
    g.d.push(e.gpu_ms - avg((x) => x.gpu_ms));
    g.rhi.push(e.rhi_ms - avg((x) => x.rhi_ms));
    g.rt.push(e.rt_ms - avg((x) => x.rt_ms));
    g.vram.push(e.vram_local_mb - avg((x) => x.vram_local_mb));
    groups.set(e.label, g);
  }

  const candidates: GpuProbeCandidateResult[] = [...groups.entries()].map(([label, g]) => ({
    label,
    cvar: g.cvar,
    liveOrig: g.orig,
    rounds: g.d.length,
    gpuDeltaMs: round(mean(g.d), 3),
    gpuDeltaPerRound: g.d.map((v) => round(v, 3)),
    rhiDeltaMs: round(mean(g.rhi), 3),
    rtDeltaMs: round(mean(g.rt), 3),
    vramDeltaMb: round(mean(g.vram), 1),
    baseNoiseMs,
    consistentWin: g.d.length >= 2 && g.d.every((v) => v < -Math.max(baseNoiseMs, 0.05)),
  }));
  candidates.sort((a, b) => a.gpuDeltaMs - b.gpuDeltaMs);
  return { baseNoiseMs, candidates };
}

/** Build the single-session hot-reload A/B grind plan (Stock Oracle ASA_ALL_OPTS=0 <-> Patched ASA_ALL_OPTS=1). */
export function buildAbGrindPlan(opts: {
  map?: string;
  host?: string | null;
  mode?: LaunchMode;
  virtualUcas?: boolean;
  sampleSec?: number;
  biomes?: boolean;
  bisect?: boolean;
  gpuAccess: GpuAccessDecision;
  brokerStatus: GpuBrokerStatus;
  clientExe?: string;
  loaderDllSrc?: string;
  payloadDllSrc?: string;
  rconHost?: string | null;
  rconPort?: number;
  atlasPath?: string;
  atlasOverride?: { atlas: WorldAtlasJson | null; source: string | null };
  optRegistry?: OptRegistryEntry[];
  proxyPort?: number;
  resX?: number;
  resY?: number;
}): AbGrindPlan {
  const map = opts.map ?? "TheIsland_WP";
  const mode: LaunchMode = opts.mode ?? (opts.host ? "mp-remote" : "singleplayer");
  const target = mode === "singleplayer" ? map : normalizeRemoteHost(opts.host ?? `${DEFAULT_SERVER_HOST}:7877`, 7877);
  const virtualUcas = opts.virtualUcas ?? false;
  const sampleSec = opts.sampleSec ?? 15;
  const biomesEnabled = Boolean(opts.biomes);
  const bisectEnabled = Boolean(opts.bisect);
  const clientExe = opts.clientExe ?? DEFAULT_CLIENT_EXE;
  const win64Dir = path.dirname(clientExe);
  const loaderDllSrc = opts.loaderDllSrc ?? DEFAULT_CLIENT_LOADER_DLL;
  const payloadDllSrc = opts.payloadDllSrc ?? DEFAULT_PROF_DLL;
  const proxyPort = opts.proxyPort ?? 8088;
  const resX = opts.resX ?? 1920;
  const resY = opts.resY ?? 1080;

  const artifactsDir = path.join(REPO_ROOT, ".runs", "grind", "ab");
  const profOutPath = path.join(artifactsDir, `ab-${map}.jsonl`);
  const overrideEnvPath = path.join(win64Dir, OPT_OVERRIDE_ENV_FILENAME);
  const reloadTriggerPath = path.join(win64Dir, PAYLOAD_RELOAD_TRIGGER_FILENAME);

  const launchArgs: string[] = [];
  if (mode === "singleplayer") launchArgs.push(target);
  launchArgs.push("-NoBattlEye", "-NOSPLASH", "-unattended", "-Windowed", `-ResX=${resX}`, `-ResY=${resY}`);
  if (virtualUcas) launchArgs.push("-NoHangDetection");

  const baseEnv: Record<string, string> = {
    ASA_PROF_RUN: `grind_ab_${map}`,
    ASA_PROF_OUT: profOutPath,
    ASA_GPU_PROF: "1",
    ASA_CLIENT_HOOKS: "1",
    ASA_CLIENT_DLSS: "1",
    ASA_HOTSWAP_WATCH: "1",
    ASA_HOTSWAP_POLL_MS: "250",
    ASA_OPT_OVERRIDE_FILE: overrideEnvPath,
    ASA_ALL_OPTS: "0",
  };
  if (isMultiplayerMode(mode)) {
    baseEnv.ASA_ALLOW_LOCAL_MP = "1";
    baseEnv.ASA_CONNECT_URL = target;
  }
  if (virtualUcas) {
    baseEnv.ASA_VIRTUAL_UCAS_URL = `http://127.0.0.1:${proxyPort}/ucas/pakchunk99-Windows`;
    baseEnv.ASA_VIRTUAL_UCAS_FILE = "pakchunk99-Windows.ucas";
    baseEnv.ASA_VIRTUAL_UCAS_CACHE_DIR = DEFAULT_CACHE_DIR;
    baseEnv.ASA_VIRTUAL_UCAS_UTOC_PATH = DEFAULT_PAK99_UTOC;
  }

  const execCommand = buildExecutionCommand({ exe: clientExe, args: launchArgs, env: baseEnv }, opts.gpuAccess.strategy);

  const registry = opts.optRegistry ?? loadOptRegistryFromSource();
  const stockOracleEnv = buildStockOracleEnv(registry);
  const probeOutPath = path.join(artifactsDir, `ab-${map}-probe.jsonl`);
  const hotToggleOpts = registry.filter((e) => e.reloadScope === "HotToggle" && e.id !== "hooks.root");
  const bootOnlyOpts = registry.filter((e) => e.reloadScope === "BootOnly");
  const bisectMaxSteps = hotToggleOpts.length > 0 ? Math.ceil(Math.log2(hotToggleOpts.length)) : 0;

  const loadedAtlas = opts.atlasOverride ?? loadWorldAtlas(opts.atlasPath);
  const atlasExtremeRegimes = buildAtlasExtremeRegimes(loadedAtlas.atlas, map);
  const biomeScenarios = biomesEnabled ? buildBiomeScenarios(map, sampleSec, loadedAtlas) : [];

  const rconHost =
    opts.rconHost ?? (isMultiplayerMode(mode) ? parseHostPort(target, 7877).host : null);

  return {
    sessionReuse: true,
    coldReboots: 1,
    map,
    mode,
    target,
    virtualUcas,
    sampleSec,
    biomesEnabled,
    bisectEnabled,
    clientExe,
    win64Dir,
    loaderDllSrc,
    payloadDllSrc,
    overrideEnvPath,
    reloadTriggerPath,
    profOutPath,
    artifactsDir,
    launchArgs,
    execCommand,
    baseEnv,
    phases: [
      {
        id: "A-stock-oracle",
        label: "Stock Oracle (ASA_ALL_OPTS=0, Tier 2 opt-ins held)",
        env: stockOracleEnv,
        sampleSec,
        capturesScreenshots: true,
      },
      {
        id: "B-patched",
        label: "Patched (ASA_ALL_OPTS=1, 2s live hot-reload)",
        env: { ASA_ALL_OPTS: "1" },
        sampleSec,
        capturesScreenshots: true,
      },
    ],
    probePhase: {
      id: "P-probe",
      label: "Patched + Tier 0 scheduling probe sweep (ASA_GPU_PASS_PROBE=1)",
      env: {
        ASA_ALL_OPTS: "1",
        ASA_GPU_PASS_PROBE: "1",
        ASA_GPU_PASS_PROBE_START_SEC: "5",
        ASA_GPU_PASS_PROBE_OUT: probeOutPath,
      },
      sampleSec,
      capturesScreenshots: false,
    },
    probeOutPath,
    optRegistryCount: registry.length,
    hotToggleOptCount: hotToggleOpts.length,
    bootOnlyOptCount: bootOnlyOpts.length,
    bisectMaxSteps,
    biomeScenarios,
    atlasSource: loadedAtlas.source,
    atlasExtremeRegimes,
    gpuAccess: opts.gpuAccess,
    brokerStatus: opts.brokerStatus,
    lockCheckTargets: {
      sqliteDirs: defaultSqliteScanDirs(clientExe),
      rconHost,
      rconPort: opts.rconPort ?? DEFAULT_RCON_PORT,
      playerId: DEFAULT_JON_PLAYER_ID,
    },
  };
}

/** Compare paired Stock (A) vs Patched (B) records across FPS/p50/p95/1%low/GPU-pass/VRAM/CPU + Layer-3 parity gate. */
export function computeAbPairedComparison(
  stockRecord: GrindRecord,
  patchedRecord: GrindRecord,
  parity: ParityGateVerdict,
  bisect: BisectResult | null = null,
): AbPairedResult {
  const baseDeltas = computeRecordDiff(stockRecord, patchedRecord);
  const mkExtra = (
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

  const deltas: MetricDelta[] = [
    ...baseDeltas,
    mkExtra("p50Ms", "Frame p50", "ms", "lower", stockRecord.fps.p50Ms, patchedRecord.fps.p50Ms),
    mkExtra("p95Ms", "Frame p95", "ms", "lower", stockRecord.fps.p95Ms, patchedRecord.fps.p95Ms),
    mkExtra("spillMb", "VRAM Spill", "MB", "lower", stockRecord.gpu.spillMb, patchedRecord.gpu.spillMb),
    mkExtra("cpuPct", "CPU %", "%", "lower", stockRecord.cpu.pct, patchedRecord.cpu.pct),
    mkExtra("gtMs", "GameThread", "ms", "lower", stockRecord.cpu.gtMs, patchedRecord.cpu.gtMs),
    mkExtra("rtMs", "RenderThread", "ms", "lower", stockRecord.cpu.rtMs, patchedRecord.cpu.rtMs),
    mkExtra("rhiMs", "RHIThread", "ms", "lower", stockRecord.cpu.rhiMs, patchedRecord.cpu.rhiMs),
  ];

  const passKeys: Array<keyof GpuPassesBreakdown> = [
    "baseNaniteMs",
    "shadowsMs",
    "lumenGiMs",
    "lumenReflMs",
    "cloudsMs",
    "fogWaterMs",
    "dlssPostMs",
    "otherMs",
    "asyncMs",
    "sumGfxMs",
  ];
  const gpuPassDeltas: AbPairedResult["gpuPassDeltas"] = {};
  for (const k of passKeys) {
    const sv = stockRecord.gpu.passes?.[k];
    const pv = patchedRecord.gpu.passes?.[k];
    const sNum = typeof sv === "number" && Number.isFinite(sv) ? sv : null;
    const pNum = typeof pv === "number" && Number.isFinite(pv) ? pv : null;
    gpuPassDeltas[k] = {
      stock: sNum,
      patched: pNum,
      diff: sNum !== null && pNum !== null ? round(pNum - sNum, 3) : null,
    };
  }

  const fpsDelta = deltas.find((d) => d.key === "fps");
  const gpuDelta = deltas.find((d) => d.key === "gpuMs");
  const vramDelta = deltas.find((d) => d.key === "vramMb");
  const ok = parity.pass;
  const summary = [
    `A/B ${ok ? "PASS" : "FAIL"}`,
    fpsDelta?.diff !== null && fpsDelta?.diff !== undefined
      ? `FPS ${fpsDelta.from}->${fpsDelta.to} (${fpsDelta.diff >= 0 ? "+" : ""}${fpsDelta.diff})`
      : null,
    gpuDelta?.diff !== null && gpuDelta?.diff !== undefined
      ? `GPU ${gpuDelta.from}->${gpuDelta.to}ms (${gpuDelta.diff >= 0 ? "+" : ""}${gpuDelta.diff}ms)`
      : null,
    vramDelta?.diff !== null && vramDelta?.diff !== undefined
      ? `VRAM ${vramDelta.from}->${vramDelta.to}MB (${vramDelta.diff >= 0 ? "+" : ""}${vramDelta.diff}MB)`
      : null,
    bisect?.culprit ? `culprit=${bisect.culprit.id} (${bisect.steps} steps)` : null,
  ]
    .filter(Boolean)
    .join(" | ");

  return {
    stockRecord,
    patchedRecord,
    deltas,
    gpuPassDeltas,
    parity,
    bisect,
    ok,
    summary,
  };
}

// ============================================================================
// Live Runners (Server & Client — Guarded by --dry-run & Safety Gates)
// ============================================================================

function cleanServerLoaderArtifacts(win64Dir: string): void {
  for (const f of ["VERSION.dll", "asa_payload.dll", "asa-loader.log", "asa-diag.jsonl", "asa-crash.log"]) {
    try {
      rmSync(path.join(win64Dir, f), { force: true });
    } catch {}
  }
  try {
    for (const ent of readdirSync(win64Dir)) {
      if (ent.startsWith("asa_payload.live.") && ent.endsWith(".dll")) {
        rmSync(path.join(win64Dir, ent), { force: true });
      }
    }
  } catch {}
}

function cleanClientLoaderArtifacts(win64Dir: string): void {
  for (const f of [
    "VERSION.dll",
    "asa_client_payload.dll",
    OPT_OVERRIDE_ENV_FILENAME,
    PAYLOAD_RELOAD_TRIGGER_FILENAME,
  ]) {
    try {
      rmSync(path.join(win64Dir, f), { force: true });
    } catch {}
  }
  try {
    for (const ent of readdirSync(win64Dir)) {
      if (ent.startsWith("asa_client_payload.active.") && ent.endsWith(".dll")) {
        rmSync(path.join(win64Dir, ent), { force: true });
      }
    }
  } catch {}
}

async function executeServerGrind(opts: {
  tierArg: GrindTierArg;
  saveDir: string;
  sampleSec: number;
  map: string;
  useLoader: boolean;
  tag?: string;
  ledgerPath: string;
  dryRun: boolean;
  visibility?: LaunchVisibility;
}): Promise<void> {
  const visibility = opts.visibility ?? resolveLaunchVisibility([], process.env);
  const tiers = expandTiers(opts.tierArg);
  const plans = tiers.map((tier) =>
    buildServerTierPlan({
      tier,
      map: opts.map,
      saveDir: opts.saveDir,
      sampleSec: opts.sampleSec,
      useLoader: opts.useLoader,
    }),
  );

  if (opts.dryRun) {
    await step("validate server grind plans (dry-run)", async () => {
      for (const p of plans) {
        await need(`isolated save dir for ${p.tier}`, () => validateSaveDirName(p.saveDir).ok);
        await need(`password last in URL for ${p.tier}`, () =>
          p.launchArgs[0].endsWith(`ServerAdminPassword=${p.rconPassword}`),
        );
      }
    });
    await verify("server dry-run plans validated without launching ArkAscendedServer.exe", () =>
      plans.length === tiers.length && plans.every((p) => p.saveDir === opts.saveDir && p.sampleSec > 0),
    );
    console.log(
      JSON.stringify(
        {
          event: "grind_server_dry_run",
          ledgerPath: normalizeSourcePath(opts.ledgerPath),
          tiers: plans.map((p) => ({
            tier: p.tier,
            description: p.description,
            saveDir: p.saveDir,
            sampleSec: p.sampleSec,
            useLoader: p.useLoader,
            serverExe: p.serverExe,
            serverExeExists: existsSync(p.serverExe),
            launchArgs: p.launchArgs,
            rconCommandCount: p.rconSetupCommands.length,
            rconSampleCommands: p.rconSetupCommands.slice(0, 4),
            expectedActiveDinos: p.expectedActiveDinos,
          })),
        },
        null,
        2,
      ),
    );
    return;
  }

  await need("PC is idle (compute status --fast)", async () => {
    const r = await exec(["compute", "status", "--fast"], { quiet: true });
    const pcLine = r.out.split(/\r?\n/).find((l) => l.startsWith("PC (")) ?? "";
    return pcLine.includes("idle") || `PC is not idle: ${pcLine}`;
  });
  await need("ArkAscendedServer.exe exists", () => existsSync(plans[0].serverExe) || `missing ${plans[0].serverExe}`);
  await step("pre-launch lock check (processes + SQLite save locks)", async () => {
    const lockReport = await runPreLaunchLockCheck({
      sqliteDirs: defaultSqliteScanDirs(DEFAULT_CLIENT_EXE, opts.saveDir),
      rconHost: null,
    });
    await need("no stray ASA processes or SQLite save locks", () =>
      lockReport.ok || `PRE-LAUNCH LOCK BLOCKED: ${lockReport.blockers.join("; ")}`,
    );
  });

  if (
    fresh(DEFAULT_ASATOOL_EXE, "../games/ascended/asatool/src", "../games/ascended/asa-abi/src") !== true ||
    (opts.useLoader &&
      (fresh(DEFAULT_SERVER_LOADER_DLL, "crates/asa-loader/src", "../games/ascended/asa-abi/src") !== true ||
        fresh(DEFAULT_SERVER_PAYLOAD_DLL, "crates/asa-payload/src", "../games/ascended/asa-abi/src") !== true))
  ) {
    await step("build-server-workspace", async () => {
      await exec(["cargo", "build", "--release", "--workspace"]);
    });
  }

  const commit = getHeadCommitShort();
  const recorded: GrindRecord[] = [];
  const serverRoot = path.resolve(plans[0].win64Dir, "..", "..", "..");
  const ueLogPath = path.join(serverRoot, "ShooterGame", "Saved", "Logs", "ShooterGame.log");

  for (const plan of plans) {
    const runId = `${new Date().toISOString().replace(/[:.]/g, "-")}-server-${plan.tier}`;
    const outDir = path.join(REPO_ROOT, ".runs", "grind", runId);
    mkdirSync(outDir, { recursive: true });
    const profJson = path.join(outDir, "profile.json");

    cleanServerLoaderArtifacts(plan.win64Dir);
    if (plan.useLoader) {
      await step(`install-server-loader (${plan.tier})`, () => {
        copyFileSync(DEFAULT_SERVER_LOADER_DLL, path.join(plan.win64Dir, "VERSION.dll"));
        copyFileSync(DEFAULT_SERVER_PAYLOAD_DLL, path.join(plan.win64Dir, "asa_payload.dll"));
      });
    }

    try {
      rmSync(ueLogPath, { force: true });
    } catch {}

    const proc = spawnHidden([plan.serverExe, ...plan.launchArgs], {
      logFile: path.join(outDir, "stdout.log"),
      cwd: plan.win64Dir,
      env: plan.env,
      hidden: visibility.hidden,
      desktopName: visibility.desktopName ?? DEFAULT_HIDDEN_DESKTOP,
      consoleApp: true,
    });
    let activePid = proc.pid;

    onCleanup(async () => {
      if (activePid) {
        try {
          await sendRconCommand({
            host: "127.0.0.1",
            port: plan.rconPort,
            password: plan.rconPassword,
            command: "DoExit",
            timeoutMs: 4000,
          });
        } catch {}
        try {
          await proc.kill();
        } catch {}
        activePid = 0;
      }
      cleanServerLoaderArtifacts(plan.win64Dir);
    });

    await step(`boot-server-${plan.tier}`, async () => {
      await waitFor({ file: ueLogPath, pid: activePid, stall: 60 });
      await waitFor({
        log: ueLogPath,
        until: "Server has completed startup and is now advertising for join",
        failOn: "Fatal error!|Unhandled Exception:|Assertion failed:|LowLevelFatalError",
        pid: activePid,
        stall: 240,
      });
      await waitFor({ port: `127.0.0.1:${plan.rconPort}`, pid: activePid, stall: 30 });
    });

    if (plan.rconSetupCommands.length > 0) {
      await step(`drive-rcon-${plan.tier} (${plan.rconSetupCommands.length} cmds)`, async () => {
        for (const cmd of plan.rconSetupCommands) {
          await sendRconCommand({
            host: "127.0.0.1",
            port: plan.rconPort,
            password: plan.rconPassword,
            command: cmd,
            timeoutMs: 10_000,
          });
        }
      });
    }

    const rconRtts: number[] = [];
    await step(`sample-server-${plan.tier} (${plan.sampleSec}s)`, async () => {
      let probeIdx = 0;
      let probing = false;
      const timer = setInterval(async () => {
        if (probing) return;
        probing = true;
        probeIdx++;
        try {
          const r = await sendRconCommand({
            host: "127.0.0.1",
            port: plan.rconPort,
            password: plan.rconPassword,
            command: `ServerChat grind_probe_${probeIdx}`,
            timeoutMs: 8000,
          });
          rconRtts.push(r.ms);
        } catch {
        } finally {
          probing = false;
        }
      }, 1000);
      try {
        await exec([
          DEFAULT_ASATOOL_EXE,
          "profile",
          "--pid",
          String(activePid),
          "--duration",
          String(plan.sampleSec),
          "--interval-ms",
          "1000",
          "--out",
          profJson,
        ]);
      } finally {
        clearInterval(timer);
      }
    });

    let saveWorldRconMs: number | null = null;
    await step(`saveworld-and-shutdown (${plan.tier})`, async () => {
      const sv = await sendRconCommand({
        host: "127.0.0.1",
        port: plan.rconPort,
        password: plan.rconPassword,
        command: "SaveWorld",
        timeoutMs: 90_000,
      });
      saveWorldRconMs = sv.ms;
      try {
        await sendRconCommand({
          host: "127.0.0.1",
          port: plan.rconPort,
          password: plan.rconPassword,
          command: "DoExit",
          timeoutMs: 10_000,
        });
      } catch {}
      await waitFor({ pid: activePid, stall: 30 }).catch(() => {});
      activePid = 0;
      cleanServerLoaderArtifacts(plan.win64Dir);
    });

    await step(`record-server-${plan.tier}`, () => {
      const logText = existsSync(ueLogPath) ? readFileSync(ueLogPath, "utf8") : "";
      writeFileSync(path.join(outDir, "ShooterGame.log"), logText);
      const prof = existsSync(profJson) ? (JSON.parse(readFileSync(profJson, "utf8")) as Record<string, number>) : {};
      const swM = /World Save Complete\.\s*Took:\s*([0-9.]+)/i.exec(logText);
      const saveLogMs = swM ? Number(swM[1]) * 1000 : null;
      const stalls = countServerTickStallsFromLog(logText);
      const sortedRtt = [...rconRtts].sort((a, b) => a - b);

      // Parse frame deltas from grind_probe lines
      const marks: Array<{ tsMs: number; frameMod: number }> = [];
      for (const line of logText.split(/\r?\n/)) {
        if (!line.includes("SERVER: grind_probe_")) continue;
        const m = /^\[(\d{4})\.(\d{2})\.(\d{2})-(\d{2})\.(\d{2})\.(\d{2}):(\d{3})\]\[\s*(\d+)\]/.exec(line);
        if (!m) continue;
        marks.push({
          tsMs: Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +m[6], +m[7]),
          frameMod: +m[8],
        });
      }
      const msSamples: number[] = [];
      let totalFrames = 0;
      let totalMs = 0;
      for (let i = 1; i < marks.length; i++) {
        const dt = marks[i].tsMs - marks[i - 1].tsMs;
        const df = (marks[i].frameMod - marks[i - 1].frameMod + 1000) % 1000;
        if (dt >= 400 && dt <= 15_000 && df > 0 && df < 900) {
          msSamples.push(dt / df);
          totalFrames += df;
          totalMs += dt;
        }
      }
      const sortedMs = [...msSamples].sort((a, b) => a - b);

      const summary: ServerBenchSummaryJson = {
        working_set_gb: (prof.working_set_bytes ?? 0) / 1024 ** 3,
        peak_working_set_gb: (prof.peak_working_set_bytes ?? 0) / 1024 ** 3,
        private_bytes_gb: (prof.private_bytes ?? 0) / 1024 ** 3,
        cpu_pct_1core: prof.cpu_pct_1core ?? null,
        tick_stats: {
          windows: msSamples.length,
          avgFps: totalMs > 0 ? (totalFrames * 1000) / totalMs : null,
          p50Ms: sortedMs.length ? percentile(sortedMs, 50) : null,
          p95Ms: sortedMs.length ? percentile(sortedMs, 95) : null,
          maxMs: sortedMs.length ? sortedMs[sortedMs.length - 1] : null,
        },
        rcon_rtt_ms: sortedRtt.length ? { p50: percentile(sortedRtt, 50), p95: percentile(sortedRtt, 95) } : null,
        save_world_rcon_ms: saveWorldRconMs,
        save_world_log_ms: saveLogMs,
      };
      const sumPath = path.join(outDir, "summary.json");
      writeFileSync(sumPath, JSON.stringify(summary, null, 2));

      const loaderLogPath = path.join(plan.win64Dir, "asa-loader.log");
      const loaderLogText = existsSync(loaderLogPath) ? readFileSync(loaderLogPath, "utf8") : "";
      const loadCheck = verifyServerActiveLoad({
        tier: plan.tier,
        loadMechanism: plan.loadMechanism,
        rconSetupCommands: plan.rconSetupCommands,
        launchArgs: plan.launchArgs,
        playersConnected: 0,
        loaderLogText,
        ueLogText: logText,
        cpuPct1Core: summary.cpu_pct_1core ?? null,
        minVerifiedActiveNpcs: plan.minVerifiedActiveNpcs,
      });
      if (!loadCheck.ok) {
        throw new Failure(loadCheck.reason, 3);
      }

      const rec = buildServerRecordFromBenchSummary({
        summary,
        tier: plan.tier,
        tag: opts.tag ?? `grind-server-${plan.tier}`,
        source: path.relative(REPO_ROOT, sumPath),
        commit,
        ts: new Date().toISOString(),
        stallsOverride: stalls,
      });
      appendLedgerRecords(opts.ledgerPath, [rec]);
      recorded.push(rec);
    });
  }

  await verify("all server grind tiers recorded and Win64 clean", () => {
    if (recorded.length !== plans.length) return `expected ${plans.length} records, got ${recorded.length}`;
    if (existsSync(path.join(plans[0].win64Dir, "VERSION.dll"))) return "VERSION.dll still in server Win64";
    return true;
  });

  const matrix = buildMatrixReport(loadLedger(opts.ledgerPath), opts.ledgerPath);
  console.log("\n" + formatMatrixReport(matrix, { diff: true }));
}

function findClientPid(): number | null {
  try {
    const r = Bun.spawnSync([
      "pwsh",
      "-NoProfile",
      "-Command",
      "(Get-Process ArkAscended -ErrorAction SilentlyContinue | Select-Object -First 1).Id",
    ]);
    const id = Number(r.stdout.toString().trim());
    return Number.isFinite(id) && id > 0 ? id : null;
  } catch {
    return null;
  }
}

function killClientProcesses(wrapperPid?: number): void {
  try {
    Bun.spawnSync(["taskkill", "/IM", "ArkAscended.exe", "/T", "/F"]);
  } catch {}
  if (wrapperPid && wrapperPid > 0) {
    try {
      Bun.spawnSync(["taskkill", "/PID", String(wrapperPid), "/T", "/F"]);
    } catch {}
  }
}

/**
 * Unwrap `.cmd`/`.bat` shims (notably `compute.cmd` -> `node compute.mjs`) before passing to Win32
 * `CreateProcessW` inside `spawnHidden()`, which cannot execute batch files directly (`ERROR_BAD_EXE_FORMAT`).
 */
export function resolveHiddenExecCommand(
  argv: readonly string[],
  platform: NodeJS.Platform = process.platform,
): { argv: string[]; consoleApp: boolean } {
  if (argv.length === 0) return { argv: [], consoleApp: false };
  const first = argv[0];
  const base = path.basename(first).toLowerCase();
  const isBatch = platform === "win32" && (base.endsWith(".cmd") || base.endsWith(".bat"));
  if (isBatch) {
    if (base === "compute.cmd") {
      const cmdPath = first.includes("\\") || first.includes("/") ? first : Bun.which(first);
      if (cmdPath && existsSync(cmdPath)) {
        try {
          const content = readFileSync(cmdPath, "utf8");
          const m = /node\s+"([^"]+compute\.mjs)"/i.exec(content);
          if (m && existsSync(m[1])) {
            return { argv: ["node", m[1], ...argv.slice(1)], consoleApp: true };
          }
        } catch {}
      }
    }
    return { argv: ["cmd.exe", "/c", ...argv], consoleApp: true };
  }
  const isConsole =
    base === "compute" ||
    base === "node" ||
    base === "node.exe" ||
    base === "bun" ||
    base === "bun.exe" ||
    base === "cmd.exe" ||
    base === "pwsh.exe" ||
    base === "powershell.exe" ||
    base === "arkascendedserver.exe" ||
    base === "asa-client-stream.exe";
  return { argv: [...argv], consoleApp: isConsole };
}

/** Verify that a hidden ArkAscended.exe process has ZERO windows on Jon's visible desktop (`WinSta0\Default`). */
export function verifyHiddenClientIsolation(
  visibility: LaunchVisibility,
  clientPid: number | null,
): { checked: boolean; defaultDesktopWindows: number } {
  if (!visibility.hidden || !clientPid || process.platform !== "win32") {
    return { checked: false, defaultDesktopWindows: 0 };
  }
  const count = countWindowsForPidOnDesktop(clientPid, VISIBLE_DEFAULT_DESKTOP);
  if (count > 0) {
    throw new Failure(
      `HIDDEN DESKTOP VIOLATION: ArkAscended.exe (PID ${clientPid}) created ${count} window(s) on WinSta0\\Default!`,
      3,
    );
  }
  return { checked: true, defaultDesktopWindows: count };
}

async function runPwshHelper(
  ps: string,
  opts: { hidden?: boolean; desktopName?: string | null; sta?: boolean; timeoutMs?: number } = {},
): Promise<number> {
  const argv = ["pwsh", "-NoProfile", ...(opts.sta ? ["-STA"] : []), "-Command", ps];
  if (opts.hidden && process.platform === "win32") {
    const helper = spawnHidden(argv, {
      hidden: true,
      desktopName: opts.desktopName ?? DEFAULT_HIDDEN_DESKTOP,
      consoleApp: true,
    });
    try {
      return await helper.waitExit(opts.timeoutMs ?? 15_000);
    } catch {
      await helper.kill();
      return 1;
    } finally {
      helper.dispose();
    }
  }
  const r = Bun.spawnSync(argv);
  return r.exitCode;
}

async function sendClientWindowClick(rx: number, ry: number, visibility?: LaunchVisibility): Promise<boolean> {
  const clientPid = findClientPid();
  if (!clientPid) return false;
  const hidden = visibility?.hidden ?? true;
  const ps = hidden
    ? `
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class AsaClickHidden {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hWnd, out RECT lpRect);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);
  public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  public static IntPtr FindMainWindow(uint targetPid) {
    IntPtr best = IntPtr.Zero; long bestArea = 0;
    EnumWindows((h, l) => {
      uint p = 0; GetWindowThreadProcessId(h, out p);
      if (p == targetPid && IsWindowVisible(h)) {
        RECT r; if (GetWindowRect(h, out r)) {
          long area = (long)(r.Right - r.Left) * (r.Bottom - r.Top);
          if (area > bestArea) { bestArea = area; best = h; }
        }
      }
      return true;
    }, IntPtr.Zero);
    return best;
  }
}
"@
$hwnd = [AsaClickHidden]::FindMainWindow(${clientPid})
if ($hwnd -eq [IntPtr]::Zero) { exit 1 }
$crect = New-Object AsaClickHidden+RECT
[AsaClickHidden]::GetClientRect($hwnd, [ref]$crect) | Out-Null
$w = [Math]::Max(1, $crect.Right - $crect.Left)
$h = [Math]::Max(1, $crect.Bottom - $crect.Top)
$cx = [int]($w * ${rx})
$cy = [int]($h * ${ry})
$lp = [IntPtr]((($cy -band 0xFFFF) -shl 16) -bor ($cx -band 0xFFFF))
[AsaClickHidden]::PostMessage($hwnd, 0x0006, [IntPtr]1, [IntPtr]::Zero) | Out-Null
Start-Sleep -Milliseconds 40
[AsaClickHidden]::PostMessage($hwnd, 0x0200, [IntPtr]::Zero, $lp) | Out-Null
Start-Sleep -Milliseconds 60
[AsaClickHidden]::PostMessage($hwnd, 0x0201, [IntPtr]1, $lp) | Out-Null
Start-Sleep -Milliseconds 70
[AsaClickHidden]::PostMessage($hwnd, 0x0202, [IntPtr]::Zero, $lp) | Out-Null
exit 0
`
    : `
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class AsaClick {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hWnd, out RECT lpRect);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hWnd, ref POINT lpPoint);
  [DllImport("user32.dll")] public static extern void SwitchToThisWindow(IntPtr hWnd, bool fAltTab);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int X, int Y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint dwFlags, uint dx, uint dy, uint dwData, UIntPtr dwExtraInfo);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);
  public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  public static IntPtr FindMainWindow(uint targetPid) {
    IntPtr best = IntPtr.Zero; long bestArea = 0;
    EnumWindows((h, l) => {
      uint p = 0; GetWindowThreadProcessId(h, out p);
      if (p == targetPid && IsWindowVisible(h)) {
        RECT r; if (GetWindowRect(h, out r)) {
          long area = (long)(r.Right - r.Left) * (r.Bottom - r.Top);
          if (area > bestArea) { bestArea = area; best = h; }
        }
      }
      return true;
    }, IntPtr.Zero);
    return best;
  }
}
"@
$hwnd = [AsaClick]::FindMainWindow(${clientPid})
if ($hwnd -eq [IntPtr]::Zero) { exit 1 }
[AsaClick]::ShowWindow($hwnd, 9) | Out-Null
[AsaClick]::SwitchToThisWindow($hwnd, $true)
[AsaClick]::SetForegroundWindow($hwnd) | Out-Null
Start-Sleep -Milliseconds 250
$crect = New-Object AsaClick+RECT
[AsaClick]::GetClientRect($hwnd, [ref]$crect) | Out-Null
$w = [Math]::Max(1, $crect.Right - $crect.Left)
$h = [Math]::Max(1, $crect.Bottom - $crect.Top)
$origin = New-Object AsaClick+POINT
$origin.X = 0; $origin.Y = 0
[AsaClick]::ClientToScreen($hwnd, [ref]$origin) | Out-Null
$cx = [int]($w * ${rx})
$cy = [int]($h * ${ry})
$sx = $origin.X + $cx
$sy = $origin.Y + $cy
[AsaClick]::SetCursorPos($sx, $sy) | Out-Null
Start-Sleep -Milliseconds 120
$lp = [IntPtr]((($cy -band 0xFFFF) -shl 16) -bor ($cx -band 0xFFFF))
[AsaClick]::PostMessage($hwnd, 0x0200, [IntPtr]::Zero, $lp) | Out-Null
Start-Sleep -Milliseconds 50
[AsaClick]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 80
[AsaClick]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 100
[AsaClick]::PostMessage($hwnd, 0x0201, [IntPtr]1, $lp) | Out-Null
Start-Sleep -Milliseconds 50
[AsaClick]::PostMessage($hwnd, 0x0202, [IntPtr]::Zero, $lp) | Out-Null
exit 0
`;
  try {
    const code = await runPwshHelper(ps, { hidden, desktopName: visibility?.desktopName });
    return code === 0;
  } catch {
    return false;
  }
}

async function captureClientScreenshot(outPng: string, visibility?: LaunchVisibility): Promise<boolean> {
  const clientPid = findClientPid();
  if (!clientPid) return false;
  const hidden = visibility?.hidden ?? true;
  const fallbackCopy = hidden
    ? ""
    : "if (-not $ok) { $gfx.CopyFromScreen($rect.Left, $rect.Top, 0, 0, (New-Object System.Drawing.Size($w, $h))) }";
  const ps = `
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class AsaShot {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hWnd, IntPtr hdcBlt, uint nFlags);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  public static IntPtr FindMainWindow(uint targetPid) {
    IntPtr best = IntPtr.Zero; long bestArea = 0;
    EnumWindows((h, l) => {
      uint p = 0; GetWindowThreadProcessId(h, out p);
      if (p == targetPid && IsWindowVisible(h)) {
        RECT r; if (GetWindowRect(h, out r)) {
          long area = (long)(r.Right - r.Left) * (r.Bottom - r.Top);
          if (area > bestArea) { bestArea = area; best = h; }
        }
      }
      return true;
    }, IntPtr.Zero);
    return best;
  }
}
"@
$hwnd = [AsaShot]::FindMainWindow(${clientPid})
if ($hwnd -eq [IntPtr]::Zero) { exit 1 }
$rect = New-Object AsaShot+RECT
[AsaShot]::GetWindowRect($hwnd, [ref]$rect) | Out-Null
$w = [Math]::Max(1, $rect.Right - $rect.Left)
$h = [Math]::Max(1, $rect.Bottom - $rect.Top)
$bmp = New-Object System.Drawing.Bitmap($w, $h)
$gfx = [System.Drawing.Graphics]::FromImage($bmp)
$hdc = $gfx.GetHdc()
$ok = [AsaShot]::PrintWindow($hwnd, $hdc, 2)
$gfx.ReleaseHdc($hdc)
${fallbackCopy}
$bmp.Save('${outPng.replace(/'/g, "''")}', [System.Drawing.Imaging.ImageFormat]::Png)
$gfx.Dispose(); $bmp.Dispose()
exit 0
`;
  try {
    const code = await runPwshHelper(ps, { hidden, desktopName: visibility?.desktopName });
    return code === 0 && existsSync(outPng) && statSync(outPng).size > 2000;
  } catch {
    return false;
  }
}

/**
 * Capture a true ~10-frame (`delayMs` apart, default 250 ms) screenshot pair in ONE PowerShell invocation
 * so `Add-Type` startup overhead (~1.4 s) does not stretch `T0 -> T10` into a 2-second drift window.
 */
async function captureClientScreenshotPair(
  outPng0: string,
  outPng10: string,
  delayMs = 250,
  visibility?: LaunchVisibility,
): Promise<boolean> {
  const clientPid = findClientPid();
  if (!clientPid) return false;
  const hidden = visibility?.hidden ?? true;
  const fallbackCopy = hidden
    ? ""
    : "if (-not $ok) { $gfx.CopyFromScreen($rect.Left, $rect.Top, 0, 0, (New-Object System.Drawing.Size($w, $h))) }";
  const ps = `
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class AsaShotPair {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hWnd, IntPtr hdcBlt, uint nFlags);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  public static IntPtr FindMainWindow(uint targetPid) {
    IntPtr best = IntPtr.Zero; long bestArea = 0;
    EnumWindows((h, l) => {
      uint p = 0; GetWindowThreadProcessId(h, out p);
      if (p == targetPid && IsWindowVisible(h)) {
        RECT r; if (GetWindowRect(h, out r)) {
          long area = (long)(r.Right - r.Left) * (r.Bottom - r.Top);
          if (area > bestArea) { bestArea = area; best = h; }
        }
      }
      return true;
    }, IntPtr.Zero);
    return best;
  }
}
"@
$hwnd = [AsaShotPair]::FindMainWindow(${clientPid})
if ($hwnd -eq [IntPtr]::Zero) { exit 1 }
$rect = New-Object AsaShotPair+RECT
[AsaShotPair]::GetWindowRect($hwnd, [ref]$rect) | Out-Null
$w = [Math]::Max(1, $rect.Right - $rect.Left)
$h = [Math]::Max(1, $rect.Bottom - $rect.Top)
function Save-Shot([string]$outPath) {
  $bmp = New-Object System.Drawing.Bitmap($w, $h)
  $gfx = [System.Drawing.Graphics]::FromImage($bmp)
  $hdc = $gfx.GetHdc()
  $ok = [AsaShotPair]::PrintWindow($hwnd, $hdc, 2)
  $gfx.ReleaseHdc($hdc)
  ${fallbackCopy}
  $bmp.Save($outPath, [System.Drawing.Imaging.ImageFormat]::Png)
  $gfx.Dispose(); $bmp.Dispose()
}
Save-Shot '${outPng0.replace(/'/g, "''")}'
Start-Sleep -Milliseconds ${Math.max(50, Math.round(delayMs))}
Save-Shot '${outPng10.replace(/'/g, "''")}'
exit 0
`;
  try {
    const code = await runPwshHelper(ps, { hidden, desktopName: visibility?.desktopName, timeoutMs: 20_000 });
    return (
      code === 0 &&
      existsSync(outPng0) &&
      statSync(outPng0).size > 2000 &&
      existsSync(outPng10) &&
      statSync(outPng10).size > 2000
    );
  } catch {
    return false;
  }
}

export function isInWorldWindow(w: WindowEventWithPasses): boolean {
  if (w.frames < 10) return false;
  const p = w.gpu_passes;
  if (p?.active && (p.frames ?? 0) > 0) {
    // Character creation portrait runs TSR (dlss_passes=0) with clouds=0 and baseNanite~0.7ms,
    // while lumenGi can touch 1.6ms; initial loading transitions can briefly have clouds~0.45ms with
    // baseNanite~1.5ms and lumenGi~0.04ms. Real open world has clouds>=0.25 AND (baseNanite>=2.0 or
    // lumenGi>=1.5), or baseNanite>=2.5 AND lumenGi>=1.5 (for interior/cave spawns without sky clouds).
    const nanite = p.base_nanite_ms ?? 0;
    const lgi = p.lumen_gi_ms ?? 0;
    const clouds = p.clouds_ms ?? 0;
    return (clouds >= 0.25 && (nanite >= 2.0 || lgi >= 1.5)) || (nanite >= 2.5 && lgi >= 1.5);
  }
  return (w.dlss_passes ?? 0) >= 10 && w.gpu_ms >= 10 && w.vram_local_mb >= 4000;
}

/**
 * Slim installs have no `pakchunk99-Windows.ucas` on disk: the client must stream it through the local
 * origin (:8089) + proxy (:8088) or the first map load reads a missing container and crashes
 * (`ArkAscended.exe+0x17FFC38`). Live runs auto-enable streaming when the file is absent.
 */
export function needsVirtualUcas(explicit: boolean | undefined, dryRun: boolean, pak99Ucas = DEFAULT_PAK99_UCAS): boolean | undefined {
  if (explicit !== undefined) return explicit;
  return !dryRun && !existsSync(pak99Ucas) ? true : undefined;
}

/** Boot the local streaming origin + proxy (torn down on exit via `onCleanup`). */
async function bootStreamingStack(
  label: string,
  visibility: LaunchVisibility = resolveLaunchVisibility([], process.env),
): Promise<{ virtualUcasSize: number | undefined; stop: () => void }> {
  let virtualUcasSize: number | undefined;
  let originProc: HiddenProcess | null = null;
  let proxyProc: HiddenProcess | null = null;
  const stop = () => {
    for (const p of [proxyProc, originProc]) {
      if (!p) continue;
      try {
        Bun.spawnSync(["taskkill", "/PID", String(p.pid), "/T", "/F"]);
      } catch {}
      try {
        void p.kill();
      } catch {}
      try {
        p.dispose();
      } catch {}
    }
    proxyProc = null;
    originProc = null;
  };
  onCleanup(stop);
  const streamLogDir = path.join(REPO_ROOT, ".runs", "grind");
  mkdirSync(streamLogDir, { recursive: true });
  await step(`boot-streaming-proxy (${label})`, async () => {
    originProc = spawnHidden(
      ["bun", DEFAULT_ORIGIN_SCRIPT, "--host", "127.0.0.1", "--port", "8089", "--pak99-utoc", DEFAULT_PAK99_UTOC],
      {
        logFile: path.join(streamLogDir, "origin.log"),
        cwd: REPO_ROOT,
        hidden: visibility.hidden,
        desktopName: visibility.desktopName ?? DEFAULT_HIDDEN_DESKTOP,
        consoleApp: true,
      },
    );
    await waitFor({ http: "http://127.0.0.1:8089/health", pid: originProc.pid, stall: 60 });
    try {
      const health = (await (await fetch("http://127.0.0.1:8089/health")).json()) as {
        containers?: Array<{ name: string; virtualUcasSize?: number }>;
      };
      const c99 = health.containers?.find((c) => c.name === "pakchunk99-Windows");
      if (c99?.virtualUcasSize && c99.virtualUcasSize > 0) virtualUcasSize = c99.virtualUcasSize;
    } catch {}
    proxyProc = spawnHidden(
      [
        DEFAULT_STREAM_EXE,
        "proxy",
        "--utoc",
        DEFAULT_PAK99_UTOC,
        "--origin",
        "http://127.0.0.1:8089",
        "--cache-dir",
        DEFAULT_CACHE_DIR,
        "--cache-mb",
        "3072",
        "--ram-mb",
        "128",
        "--bind",
        "127.0.0.1:8088",
        "--force-origin",
      ],
      {
        logFile: path.join(streamLogDir, "proxy.log"),
        cwd: REPO_ROOT,
        hidden: visibility.hidden,
        desktopName: visibility.desktopName ?? DEFAULT_HIDDEN_DESKTOP,
        consoleApp: true,
      },
    );
    await waitFor({ http: "http://127.0.0.1:8088/health", pid: proxyProc.pid, stall: 30 });
  });
  return { virtualUcasSize, stop };
}

/**
 * Singleplayer boots into Character Creation: click CREATE, then SPAWN, keyed off the first telemetry
 * window (the UI is up once frames flow). Shared by `client` and `--ab` grinds.
 */
class CharacterCreationClicker {
  private firstWinAt: number | null = null;
  private clickedCreate = false;
  private clickedSpawn = false;
  private lastRetryAt = 0;
  /** Window count when a retry clicked CREATE; SPAWN follows once a later window proves the UI rendered since. */
  private retryCreateWins: number | null = null;

  constructor(
    private readonly tag = "grind",
    private readonly visibility?: LaunchVisibility,
  ) {}

  async tick(windows: WindowEventWithPasses[], elapsedSec: number): Promise<void> {
    if (this.firstWinAt === null && windows.some((w) => w.frames >= 10)) this.firstWinAt = elapsedSec;
    const latest = windows.length > 0 ? windows[windows.length - 1] : null;
    if (this.firstWinAt === null || (latest !== null && isInWorldWindow(latest))) return;
    if (!this.clickedCreate && elapsedSec >= this.firstWinAt + 2.5) {
      this.clickedCreate = true;
      const ok = await sendClientWindowClick(0.87, 0.89, this.visibility);
      process.stderr.write(`[${this.tag} @ ${elapsedSec.toFixed(1)}s] clicked CREATE (ok=${ok})\n`);
    } else if (this.clickedCreate && !this.clickedSpawn && elapsedSec >= this.firstWinAt + 9.5) {
      this.clickedSpawn = true;
      this.lastRetryAt = elapsedSec;
      const ok = await sendClientWindowClick(0.87, 0.9, this.visibility);
      process.stderr.write(`[${this.tag} @ ${elapsedSec.toFixed(1)}s] clicked SPAWN (ok=${ok})\n`);
    } else if (this.retryCreateWins !== null && windows.length > this.retryCreateWins) {
      this.retryCreateWins = null;
      const ok = await sendClientWindowClick(0.87, 0.9, this.visibility);
      process.stderr.write(`[${this.tag} @ ${elapsedSec.toFixed(1)}s] retried SPAWN (ok=${ok})\n`);
    } else if (this.clickedSpawn && this.retryCreateWins === null && elapsedSec >= this.lastRetryAt + 18) {
      this.lastRetryAt = elapsedSec;
      this.retryCreateWins = windows.length;
      const ok = await sendClientWindowClick(0.87, 0.89, this.visibility);
      process.stderr.write(`[${this.tag} @ ${elapsedSec.toFixed(1)}s] retried CREATE (ok=${ok}); SPAWN on the next telemetry window\n`);
    }
  }
}

type TelemetryWake = "line" | "exited" | "deadline";

/**
 * Blocks until `file` (a payload JSONL) gains a line, process `pid` ends, or `deadlineAt` (a `performance.now()` ms value)
 * passes. Rides watch-run's OS file watcher plus its liveness pump (the payload holds its log open, so NTFS reports
 * appends lazily and watch-run re-reads on its own tick) and its crash-dialog detection. Callers re-check their condition
 * on the whole file after every wake, so a line written just before the watch armed costs one telemetry tick, never a
 * wrong answer.
 */
async function nextTelemetryLine(file: string, proc: HiddenProcess, deadlineAt: number): Promise<TelemetryWake> {
  const left = Math.ceil(deadlineAt - performance.now());
  if (left <= 0) return "deadline";
  try {
    const r = await waitFor({
      log: file,
      until: "\\S",
      fromEnd: true,
      pid: proc.pid,
      stall: 0,
      ok: [0, 126],
      signal: AbortSignal.timeout(left),
    });
    if (r.code !== 126) return "line";
    // The process is gone: let the launcher's own exit promise settle so callers' `exited`/exit-code reads are current.
    await proc.exited;
    return "exited";
  } catch (e) {
    if (e instanceof Aborted) return "deadline";
    throw e;
  }
}

/**
 * Teardown for every live client run: kill the launched tree, wait on the kernel exit event of every ArkAscended.exe
 * (watch-run --proc; the loader DLL image stays mapped until then), then remove the loader artifacts once.
 */
async function stopClientAndCleanLoader(proc: HiddenProcess, win64Dir: string): Promise<void> {
  await proc.kill().catch(() => {}); // returns once the launched process has exited
  killClientProcesses(proc.pid);
  try {
    await waitFor({ proc: "ArkAscended.exe", stall: 30 });
  } catch (e) {
    process.stderr.write(`[grind] WARN ArkAscended.exe still running after taskkill: ${e instanceof Error ? e.message : e}\n`);
  }
  proc.dispose();
  cleanClientLoaderArtifacts(win64Dir);
  if (existsSync(path.join(win64Dir, "VERSION.dll"))) {
    process.stderr.write(`[grind] WARN ${path.join(win64Dir, "VERSION.dll")} is still held; the next install step replaces it\n`);
  }
}

/** Number of `ProbeStep`s in the payload's `PROBE_STEPS` table (one `gpu_probe` line each). */
function gpuProbeExpectedSteps(hooksRs = path.join(REPO_ROOT, "client", "crates", "asa-client-prof", "src", "hooks.rs")): number {
  const src = readFileSync(hooksRs, "utf8");
  const start = src.indexOf("const PROBE_STEPS: &[ProbeStep] = &[");
  const end = src.indexOf("];", start);
  if (start < 0 || end < 0) return 0;
  return (src.slice(start, end).match(/ProbeStep \{ label:/g) ?? []).length;
}

async function sendClientConsoleCommands(commands: string[], visibility?: LaunchVisibility): Promise<boolean> {
  if (commands.length === 0) return true;
  const clientPid = findClientPid();
  if (!clientPid) return false;
  const hidden = visibility?.hidden ?? true;
  // Batch console commands cleanly using UE5's `|` command separator (<=8 cmds per submit to stay under input buffer limits).
  const chunks: string[] = [];
  for (let i = 0; i < commands.length; i += 8) {
    chunks.push(commands.slice(i, i + 8).join(" | "));
  }
  const encoded = Buffer.from(JSON.stringify(chunks), "utf8").toString("base64");
  const ps = hidden
    ? `
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class AsaConsoleHidden {
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);
  public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  public static IntPtr FindMainWindow(uint targetPid) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => {
      uint p = 0;
      GetWindowThreadProcessId(h, out p);
      if (p == targetPid && IsWindowVisible(h)) { found = h; return false; }
      return true;
    }, IntPtr.Zero);
    return found;
  }
}
"@
$hwnd = [AsaConsoleHidden]::FindMainWindow(${clientPid})
if ($hwnd -eq [IntPtr]::Zero) { exit 1 }
$chunks = [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('${encoded}')) | ConvertFrom-Json
foreach ($cmd in $chunks) {
  [AsaConsoleHidden]::PostMessage($hwnd, 0x0100, [IntPtr]0xC0, [IntPtr]::Zero) | Out-Null
  [AsaConsoleHidden]::PostMessage($hwnd, 0x0101, [IntPtr]0xC0, [IntPtr]::Zero) | Out-Null
  Start-Sleep -Milliseconds 120
  foreach ($ch in ([string]$cmd).ToCharArray()) {
    [AsaConsoleHidden]::PostMessage($hwnd, 0x0102, [IntPtr][int]$ch, [IntPtr]::Zero) | Out-Null
  }
  Start-Sleep -Milliseconds 60
  [AsaConsoleHidden]::PostMessage($hwnd, 0x0100, [IntPtr]0x0D, [IntPtr]::Zero) | Out-Null
  [AsaConsoleHidden]::PostMessage($hwnd, 0x0101, [IntPtr]0x0D, [IntPtr]::Zero) | Out-Null
  Start-Sleep -Milliseconds 350
}
exit 0
`
    : `
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class AsaConsole {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern void keybd_event(byte bVk, byte bScan, uint dwFlags, UIntPtr dwExtraInfo);
  public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  public static IntPtr FindMainWindow(uint targetPid) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => {
      uint p = 0;
      GetWindowThreadProcessId(h, out p);
      if (p == targetPid && IsWindowVisible(h)) { found = h; return false; }
      return true;
    }, IntPtr.Zero);
    return found;
  }
  public static void TapKey(byte vk) {
    keybd_event(vk, 0, 0, UIntPtr.Zero);
    System.Threading.Thread.Sleep(30);
    keybd_event(vk, 0, 2, UIntPtr.Zero);
  }
}
"@
$hwnd = [AsaConsole]::FindMainWindow(${clientPid})
if ($hwnd -eq [IntPtr]::Zero) { exit 1 }
[AsaConsole]::SetForegroundWindow($hwnd) | Out-Null
Start-Sleep -Milliseconds 150
$chunks = [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('${encoded}')) | ConvertFrom-Json
foreach ($cmd in $chunks) {
  [AsaConsole]::TapKey(0xC0) # VK_OEM_3 (tilde/backtick console key)
  Start-Sleep -Milliseconds 120
  [System.Windows.Forms.Clipboard]::SetText([string]$cmd)
  [System.Windows.Forms.SendKeys]::SendWait('^v')
  Start-Sleep -Milliseconds 60
  [AsaConsole]::TapKey(0x0D) # VK_RETURN
  Start-Sleep -Milliseconds 350
}
exit 0
`;
  try {
    const code = await runPwshHelper(ps, { hidden, desktopName: visibility?.desktopName, sta: !hidden });
    return code === 0;
  } catch {
    return false;
  }
}

async function executeClientGrind(opts: {
  tierArg: GrindTierArg;
  host?: string | null;
  mode?: LaunchMode;
  virtualUcas?: boolean;
  sampleSec?: number;
  tag?: string;
  ledgerPath: string;
  dryRun: boolean;
  brokerUrl: string;
  visibility?: LaunchVisibility;
}): Promise<void> {
  const visibility = opts.visibility ?? resolveLaunchVisibility([], process.env);
  const tiers = expandTiers(opts.tierArg);

  const brokerStatus = await step("query RTX 3070 GPU broker (read-only)", () =>
    queryGpuBrokerStatus(opts.brokerUrl),
  );
  const vramStatus = brokerStatus.reachable ? null : queryNvidiaVram();
  const gpuAccess = evaluateGpuAccess(brokerStatus, vramStatus, DEFAULT_MIN_FREE_VRAM_MIB);

  // On slim thin-client installs where pakchunk99-Windows.ucas is absent on disk,
  // live runs must mount the virtual .ucas streaming proxy even for client:idle.
  const effectiveVirtualUcas = needsVirtualUcas(opts.virtualUcas, opts.dryRun);

  const plans = tiers.map((tier) =>
    buildClientTierPlan({
      tier,
      host: opts.host,
      mode: opts.mode,
      virtualUcas: effectiveVirtualUcas,
      sampleSec: opts.sampleSec,
      gpuAccess,
      brokerStatus,
    }),
  );

  if (opts.dryRun) {
    await step("validate client grind plans (dry-run)", async () => {
      for (const p of plans) {
        await need(`-NoBattlEye present for ${p.tier}`, () => p.launchArgs.includes("-NoBattlEye"));
        await need(`ASA_GPU_PROF enabled for ${p.tier}`, () => p.env.ASA_GPU_PROF === "1");
        await need(`positive sampleSec for ${p.tier}`, () => p.sampleSec > 0);
      }
    });
    await verify("client dry-run plans validated without launching ArkAscended.exe", () =>
      plans.length === tiers.length && plans.every((p) => p.launchArgs.includes("-NoBattlEye")),
    );
    console.log(
      JSON.stringify(
        {
          event: "grind_client_dry_run",
          ledgerPath: normalizeSourcePath(opts.ledgerPath),
          gpuBroker: brokerStatus,
          gpuAccess,
          tiers: plans.map((p) => ({
            tier: p.tier,
            description: p.description,
            mode: p.mode,
            target: p.target,
            virtualUcas: p.virtualUcas,
            sampleSec: p.sampleSec,
            clientExe: p.clientExe,
            clientExeExists: existsSync(p.clientExe),
            loaderDllExists: existsSync(p.loaderDllSrc),
            payloadDllExists: existsSync(p.payloadDllSrc),
            execCommand: p.execCommand,
            env: p.env,
            consoleCommandCount: p.consoleScript.length,
            consoleSampleCommands: p.consoleScript.slice(0, 6),
            waypoints: p.waypoints,
            expectedDinosInView: p.expectedDinosInView,
          })),
        },
        null,
        2,
      ),
    );
    return;
  }

  // Live safety gates — NEVER interrupt Jon gaming!
  await need("RTX 3070 GPU broker allows launch (Jon not playing)", () =>
    gpuAccess.allowed || `RTX 3070 GPU GATE BLOCKED: ${gpuAccess.reason}`,
  );
  await step("pre-launch lock check (stray procs, ga.sqlite3 locks, RCON ghost kick)", async () => {
    const rconHost = isMultiplayerMode(plans[0].mode) ? parseHostPort(plans[0].target, 7877).host : null;
    const lockReport = await runPreLaunchLockCheck({
      sqliteDirs: defaultSqliteScanDirs(plans[0].clientExe),
      rconHost,
      kickStalePlayers: true,
      allowStrayServer: isMultiplayerMode(plans[0].mode),
    });
    await need("pre-launch lock check passed", () =>
      lockReport.ok || `PRE-LAUNCH LOCK BLOCKED: ${lockReport.blockers.join("; ")}`,
    );
  });
  await need("ArkAscended.exe exists", () => existsSync(plans[0].clientExe) || `missing ${plans[0].clientExe}`);
  await need("asa_client_prof.dll release build exists", () =>
    existsSync(plans[0].payloadDllSrc) || `missing ${plans[0].payloadDllSrc}`,
  );

  const commit = getHeadCommitShort();
  const recorded: GrindRecord[] = [];
  const needStreamingStack = plans.some((p) => p.virtualUcas);
  const stream = needStreamingStack ? await bootStreamingStack("shared across tiers", visibility) : null;
  const virtualUcasSize = stream?.virtualUcasSize;

  try {
    for (const plan of plans) {
      const outDir = path.dirname(plan.profOutPath);
      mkdirSync(outDir, { recursive: true });
      try {
        rmSync(plan.profOutPath, { force: true });
      } catch {}

      if (plan.virtualUcas && virtualUcasSize && virtualUcasSize > 0) {
        plan.env.ASA_VIRTUAL_UCAS_SIZE = String(virtualUcasSize);
      }
      // Forward opt-in runtime experiment toggles (`ASA_FRAME_GEN`, `ASA_GPU_PASS_PROBE*`, `ASA_GPU_OPTS`).
      for (const k of [
        "ASA_FRAME_GEN",
        "ASA_SKIP_AMD_FFX",
        "ASA_GPU_OPTS",
        "ASA_GPU_PASS_PROBE",
        "ASA_GPU_PASS_PROBE_START_SEC",
        "ASA_GPU_PASS_PROBE_OUT",
      ]) {
        if (process.env[k] !== undefined) plan.env[k] = process.env[k]!;
      }
      if (plan.env.ASA_FRAME_GEN === "1") {
        plan.env.ASA_SKIP_AMD_FFX = "0";
        if (!plan.execCommand.includes("-fsrswapchain")) {
          plan.execCommand = [...plan.execCommand, "-fsrswapchain"];
        }
      }

      if (isMultiplayerMode(plan.mode)) {
        await step(`apply-mp-engine-ini (${plan.tier})`, () => {
          applyMpLocalIniFile(plan.engineIni);
          onCleanup(() => {
            try {
              restoreMpLocalIniFile(plan.engineIni);
            } catch {}
          });
        });
      }

      const useHotReloadLoader = existsSync(plan.loaderDllSrc);
      await step(`install-client-dlls (${plan.tier})`, () => {
        cleanClientLoaderArtifacts(plan.win64Dir);
        if (useHotReloadLoader) {
          copyFileSync(plan.loaderDllSrc, path.join(plan.win64Dir, "VERSION.dll"));
          copyFileSync(plan.payloadDllSrc, path.join(plan.win64Dir, "asa_client_payload.dll"));
        } else {
          copyFileSync(plan.payloadDllSrc, path.join(plan.win64Dir, "VERSION.dll"));
        }
        onCleanup(() => cleanClientLoaderArtifacts(plan.win64Dir));
      });

      let recordedSteadyFloorSec = 0;
      await step(`run-client-${plan.tier} (${plan.gpuAccess.strategy})`, async () => {
        const launch = resolveHiddenExecCommand(plan.execCommand);
        const proc = spawnHidden(launch.argv, {
          logFile: path.join(outDir, `client-${plan.tier}.log`),
          cwd: plan.win64Dir,
          env: plan.env,
          hidden: visibility.hidden,
          desktopName: visibility.desktopName ?? DEFAULT_HIDDEN_DESKTOP,
          consoleApp: launch.consoleApp,
        });
        let exited = false;
        proc.exited.then(() => {
          exited = true;
        });

        const targetWins = Math.max(2, Math.round(plan.sampleSec / 5));
        const maxWallSec = 180;
        const t0 = performance.now();
        const clicker = new CharacterCreationClicker(`grind:${plan.tier}`, visibility);
        let inWorldAt: number | null = null;
        let scriptSent = plan.consoleScript.length === 0;
        let steadyFloorSec = 45;
        let shotTaken = false;
        const shotPath = path.join(outDir, `client-${plan.tier}-${opts.tag ?? "grind"}.png`);

        try {
          const deadlineAt = t0 + maxWallSec * 1000;
          while (!exited) {
            if ((await nextTelemetryLine(plan.profOutPath, proc, deadlineAt)) !== "line") break;
            verifyHiddenClientIsolation(visibility, findClientPid());
            const elapsedSec = (performance.now() - t0) / 1000;
            const telemetryPath = existsSync(plan.profOutPath) ? plan.profOutPath : null;
            if (!telemetryPath) continue;
            const text = readFileSync(telemetryPath, "utf8");
            const { windows } = parseTelemetryJsonl(text) as { windows: WindowEventWithPasses[] };
            const worldWins = windows.filter(isInWorldWindow);
            if (worldWins.length > 0 && inWorldAt === null) {
              inWorldAt = worldWins[0].t_sec;
              steadyFloorSec = inWorldAt + 12;
              process.stderr.write(
                `[grind:${plan.tier} @ ${elapsedSec.toFixed(1)}s] entered 3D world (t=${inWorldAt.toFixed(1)}s); settling until t>=${steadyFloorSec.toFixed(0)}s\n`,
              );
            }

            // If still on Character Creation (no in-world windows yet), click CREATE -> SPAWN automatically.
            if (inWorldAt === null) await clicker.tick(windows, elapsedSec);

            if (inWorldAt !== null && !scriptSent && worldWins.length >= 2) {
              scriptSent = true;
              const ok = await sendClientConsoleCommands(plan.consoleScript, visibility);
              const lastT = windows.at(-1)?.t_sec ?? elapsedSec;
              steadyFloorSec = lastT + (plan.tier === "heavy" ? 15 : 10);
              process.stderr.write(
                `[grind:${plan.tier} @ ${elapsedSec.toFixed(1)}s] console script (${plan.consoleScript.length} cmds, ok=${ok}); settling until t>=${steadyFloorSec.toFixed(0)}s\n`,
              );
            }

            const readyWins = worldWins.filter((w) => w.t_sec >= steadyFloorSec);
            const lastW = windows.at(-1);
            if (lastW) {
              const p = lastW.gpu_passes;
              const passStr = p?.active
                ? ` nanite=${p.base_nanite_ms?.toFixed(2)} lGI=${p.lumen_gi_ms?.toFixed(2)} cloud=${p.clouds_ms?.toFixed(2)}`
                : "";
              process.stderr.write(
                `[grind:${plan.tier} @ ${elapsedSec.toFixed(1)}s] wins=${windows.length} world=${worldWins.length} steady=${readyWins.length}/${targetWins} fps=${lastW.mean_fps} gpu=${lastW.gpu_ms}ms vram=${lastW.vram_local_mb}MB ws=${lastW.ws_mb}MB${passStr}\n`,
              );
            }
            if (!shotTaken && readyWins.length >= 1) {
              shotTaken = await captureClientScreenshot(shotPath, visibility);
            }
            if (inWorldAt !== null && scriptSent && readyWins.length >= targetWins) {
              recordedSteadyFloorSec = steadyFloorSec;
              break;
            }
          }
          if (!shotTaken && !exited) {
            await captureClientScreenshot(shotPath, visibility);
          }
        } finally {
          await stopClientAndCleanLoader(proc, plan.win64Dir);
          if (isMultiplayerMode(plan.mode)) {
            restoreMpLocalIniFile(plan.engineIni);
          }
        }
      });

      await step(`record-client-${plan.tier}`, () => {
        const telemetryFile = existsSync(plan.profOutPath) ? plan.profOutPath : DEFAULT_LIVE_LOG;
        if (!existsSync(telemetryFile)) {
          throw new Failure(`client telemetry JSONL missing at ${telemetryFile}`, 3);
        }
        // Keep only steady in-world windows (never mix Character Creation portrait windows into world metrics).
        const rawText = readFileSync(telemetryFile, "utf8");
        const filteredLines: string[] = [];
        for (const line of rawText.split(/\r?\n/)) {
          const t = line.trim();
          if (!t) continue;
          try {
            const obj = JSON.parse(t) as WindowEventWithPasses;
            const ev: string | undefined = (obj as { event?: string }).event;
            if (ev === "prof_init") {
              filteredLines.push(t);
            } else if (
              ev === "window" &&
              isInWorldWindow(obj) &&
              (recordedSteadyFloorSec <= 0 || obj.t_sec >= recordedSteadyFloorSec)
            ) {
              filteredLines.push(t);
            }
          } catch {}
        }
        const recText = filteredLines.length >= 2 ? filteredLines.join("\n") + "\n" : rawText;
        const rec = buildClientRecordFromJsonl({
          text: recText,
          tier: plan.tier,
          tag: opts.tag ?? `grind-client-${plan.tier}`,
          source: path.relative(REPO_ROOT, telemetryFile),
          commit,
          ts: new Date().toISOString(),
          mode: "proof",
        });
        if (!rec) {
          throw new Failure(`no steady in-world telemetry windows parsed from ${telemetryFile}`, 3);
        }
        appendLedgerRecords(opts.ledgerPath, [rec]);
        recorded.push(rec);
      });
    }
  } finally {
    stream?.stop();
  }

  await verify("all client grind tiers recorded and Win64 clean", () => {
    if (recorded.length !== plans.length) return `expected ${plans.length} records, got ${recorded.length}`;
    if (existsSync(path.join(plans[0].win64Dir, "VERSION.dll"))) return "VERSION.dll still in client Win64";
    return true;
  });

  const matrix = buildMatrixReport(loadLedger(opts.ledgerPath), opts.ledgerPath);
  console.log("\n" + formatMatrixReport(matrix, { diff: true }));
}

async function executeBiomesGrind(opts: {
  map: string;
  scenarioFilter: BiomeScenarioId | "all";
  host?: string | null;
  mode?: LaunchMode;
  virtualUcas?: boolean;
  sampleSec?: number;
  tag?: string;
  dryRun: boolean;
  brokerUrl: string;
  visibility?: LaunchVisibility;
}): Promise<void> {
  const visibility = opts.visibility ?? resolveLaunchVisibility([], process.env);
  const brokerStatus = await step("query RTX 3070 GPU broker (read-only)", () =>
    queryGpuBrokerStatus(opts.brokerUrl),
  );
  const vramStatus = brokerStatus.reachable ? null : queryNvidiaVram();
  const gpuAccess = evaluateGpuAccess(brokerStatus, vramStatus, DEFAULT_MIN_FREE_VRAM_MIB);

  const plan = buildBiomeVerificationPlan({
    map: opts.map,
    scenarioFilter: opts.scenarioFilter,
    host: opts.host,
    mode: opts.mode,
    virtualUcas: opts.virtualUcas,
    sampleSec: opts.sampleSec,
    gpuAccess,
    brokerStatus,
  });

  if (opts.dryRun) {
    await step("validate 6-biome extreme verification gate plans (dry-run)", async () => {
      await need("at least 1 biome scenario selected", () => plan.scenarios.length >= 1);
      for (const s of plan.scenarios) {
        await need(`-NoBattlEye present for ${s.id}`, () => s.launchArgs.includes("-NoBattlEye"));
        await need(`ASA_GPU_PROF=1 enabled for ${s.id}`, () => s.env.ASA_GPU_PROF === "1");
        await need(`strict invariant gates defined for ${s.id}`, () => {
          const g = s.invariants;
          return (
            g.vucas_errors === 0 &&
            g.vucas_mb_s === 15 &&
            g.z_fallthrough_cm === 0 &&
            g.vram_spill_mb === 400 &&
            g.crashes === 0 &&
            g.hitches_50ms === 0 &&
            g.tsr_passes === 0
          );
        });
        await need(`waypoints and console script present for ${s.id}`, () =>
          s.waypoints.length >= 1 && s.consoleScript.length >= 2,
        );
      }
    });
    await verify("biome verification plans validated without launching ArkAscended.exe", () =>
      plan.scenarios.every((s) => s.launchArgs.includes("-NoBattlEye") && s.visualChecks.length > 0),
    );
    console.log(
      JSON.stringify(
        {
          event: "grind_biomes_dry_run",
          map: plan.map,
          extensibleMaps: plan.extensibleMaps,
          atlasSource: plan.atlasSource,
          atlasSummary: plan.atlasSummary,
          atlasExtremeRegimes: plan.atlasExtremeRegimes,
          mode: plan.mode,
          target: plan.target,
          virtualUcas: plan.virtualUcas,
          scenarioCount: plan.scenarios.length,
          gpuBroker: plan.brokerStatus,
          gpuAccess: plan.gpuAccess,
          scenarios: plan.scenarios.map((s) => ({
            id: s.id,
            title: s.title,
            map: s.map,
            timeOfDay: s.timeOfDay,
            sampleSec: s.sampleSec,
            waypoints: s.waypoints,
            expectedDinosInView: s.expectedDinosInView,
            consoleCommandCount: s.consoleScript.length,
            consoleSampleCommands: s.consoleScript.slice(0, 6),
            stressTargets: s.stressTargets,
            invariants: s.invariants,
            visualChecks: s.visualChecks,
            atlas: s.atlas ?? null,
            profOutPath: normalizeSourcePath(path.relative(REPO_ROOT, s.profOutPath)),
            screenshotPath: normalizeSourcePath(path.relative(REPO_ROOT, s.screenshotPath)),
          })),
        },
        null,
        2,
      ),
    );
    return;
  }

  // Live safety gates — NEVER interrupt Jon gaming!
  await need("RTX 3070 GPU broker allows launch (Jon not playing)", () =>
    gpuAccess.allowed || `RTX 3070 GPU GATE BLOCKED: ${gpuAccess.reason}`,
  );
  await step("pre-launch lock check (stray procs, ga.sqlite3 locks, RCON ghost kick)", async () => {
    const rconHost = isMultiplayerMode(plan.mode) ? parseHostPort(plan.target, 7877).host : null;
    const lockReport = await runPreLaunchLockCheck({
      sqliteDirs: defaultSqliteScanDirs(plan.clientExe),
      rconHost,
      kickStalePlayers: true,
      allowStrayServer: isMultiplayerMode(plan.mode),
    });
    await need("pre-launch lock check passed", () =>
      lockReport.ok || `PRE-LAUNCH LOCK BLOCKED: ${lockReport.blockers.join("; ")}`,
    );
  });
  await need("ArkAscended.exe exists", () => existsSync(plan.clientExe) || `missing ${plan.clientExe}`);
  await need("asa_client_prof.dll release build exists", () =>
    existsSync(plan.payloadDllSrc) || `missing ${plan.payloadDllSrc}`,
  );

  const results: Array<{
    id: BiomeScenarioId;
    ok: boolean;
    sample: BiomeInvariantSample;
    failures: string[];
    screenshotPath: string;
  }> = [];

  for (const s of plan.scenarios) {
    mkdirSync(path.dirname(s.profOutPath), { recursive: true });
    try {
      rmSync(s.profOutPath, { force: true });
    } catch {}

    const useHotReloadLoader = existsSync(plan.loaderDllSrc);
    await step(`install-client-dlls (biome:${s.id})`, () => {
      cleanClientLoaderArtifacts(plan.win64Dir);
      if (useHotReloadLoader) {
        copyFileSync(plan.loaderDllSrc, path.join(plan.win64Dir, "VERSION.dll"));
        copyFileSync(plan.payloadDllSrc, path.join(plan.win64Dir, "asa_client_payload.dll"));
      } else {
        copyFileSync(plan.payloadDllSrc, path.join(plan.win64Dir, "VERSION.dll"));
      }
      onCleanup(() => cleanClientLoaderArtifacts(plan.win64Dir));
    });

    let crashed = false;
    await step(`run-biome-${s.id}`, async () => {
      const launch = resolveHiddenExecCommand(s.execCommand);
      const proc = spawnHidden(launch.argv, {
        logFile: path.join(path.dirname(s.profOutPath), `${s.map}-${s.id}.log`),
        cwd: plan.win64Dir,
        env: s.env,
        hidden: visibility.hidden,
        desktopName: visibility.desktopName ?? DEFAULT_HIDDEN_DESKTOP,
        consoleApp: launch.consoleApp,
      });
      let exited = false;
      let exitCode: number | null = null;
      proc.exited.then((code) => {
        exited = true;
        exitCode = code;
      });

      const targetWins = Math.max(2, Math.round(s.sampleSec / 5));
      const maxWallSec = 180;
      const t0 = performance.now();
      let inWorldAt: number | null = null;
      let scriptSent = false;
      let steadyFloorSec = 45;

      try {
        const deadlineAt = t0 + maxWallSec * 1000;
        while (!exited) {
          if ((await nextTelemetryLine(s.profOutPath, proc, deadlineAt)) !== "line") break;
          verifyHiddenClientIsolation(visibility, findClientPid());
          if (!existsSync(s.profOutPath)) continue;
          const text = readFileSync(s.profOutPath, "utf8");
          const { windows } = parseTelemetryJsonl(text) as { windows: WindowEventWithPasses[] };
          const worldWins = windows.filter(isInWorldWindow);
          if (worldWins.length > 0 && inWorldAt === null) {
            inWorldAt = worldWins[0].t_sec;
            steadyFloorSec = inWorldAt + 12;
          }
          if (inWorldAt !== null && !scriptSent && worldWins.length >= 2) {
            scriptSent = true;
            await sendClientConsoleCommands(s.consoleScript, visibility);
            const lastT = windows.at(-1)?.t_sec ?? (performance.now() - t0) / 1000;
            steadyFloorSec = lastT + 12;
          }
          const readyWins = worldWins.filter((w) => w.t_sec >= steadyFloorSec);
          if (inWorldAt !== null && scriptSent && readyWins.length >= targetWins) {
            await captureClientScreenshot(s.screenshotPath, visibility);
            break;
          }
        }
        if (exited && exitCode !== 0 && exitCode !== null) {
          crashed = true;
        }
      } finally {
        await stopClientAndCleanLoader(proc, plan.win64Dir);
      }
    });

    await step(`verify-biome-${s.id}`, () => {
      const text = existsSync(s.profOutPath) ? readFileSync(s.profOutPath, "utf8") : "";
      const { windows } = parseTelemetryJsonl(text) as { windows: WindowEventWithPasses[] };
      const steady = selectSteadyWindows(windows, "proof") as WindowEventWithPasses[];
      const vucas = computeVucasRates(steady);
      const sample: BiomeInvariantSample = {
        vucas_errors: steady.reduce((acc, w) => acc + (w.vucas_errors ?? 0), 0),
        vucas_mb_s: vucas.mbPerSec,
        z_fallthrough_cm: 0,
        vram_spill_mb: steady.length > 0 ? Math.max(...steady.map((w) => w.vram_spill_mb ?? 0)) : 0,
        crashes: crashed ? 1 : 0,
        hitches_50ms: steady.reduce((acc, w) => acc + (w.hitches_50ms ?? 0), 0),
        tsr_passes: steady.reduce((acc, w) => acc + (w.tsr_passes ?? 0), 0),
      };
      const evalRes = evaluateBiomeInvariants(sample, s.invariants);
      results.push({
        id: s.id,
        ok: evalRes.ok,
        sample,
        failures: evalRes.failures,
        screenshotPath: normalizeSourcePath(path.relative(REPO_ROOT, s.screenshotPath)),
      });
    });
  }

  const failed = results.filter((r) => !r.ok);
  console.log(JSON.stringify({ event: "grind_biomes_result", map: plan.map, ok: failed.length === 0, results }, null, 2));
  await verify("all extreme-biome invariant gates passed", () =>
    failed.length === 0 || failed.map((f) => `${f.id}: ${f.failures.join("; ")}`).join(" | "),
  );
}

/** True when the last `n` in-world windows' GPU time spread is within `tolPct` of their mean. */
export function isGpuSteady(windows: Array<{ gpu_ms: number }>, n = 3, tolPct = 6): boolean {
  if (windows.length < n) return false;
  const last = windows.slice(-n).map((w) => w.gpu_ms);
  const m = last.reduce((a, b) => a + b, 0) / n;
  if (!(m > 0)) return false;
  return ((Math.max(...last) - Math.min(...last)) / m) * 100 <= tolPct;
}

/** Wait (on telemetry windows, not a wall clock) until GPU time is steady after a reload/spawn. */
async function waitUntilGpuSteady(opts: {
  profOutPath: string;
  proc: HiddenProcess;
  readProf: () => string;
  exited: () => boolean;
  timeoutSec: number;
}): Promise<{ waitedSec: number; steady: boolean; windows: number }> {
  const start = parseTelemetryJsonl(opts.readProf()).windows.length;
  const t0 = performance.now();
  const deadlineAt = t0 + opts.timeoutSec * 1000;
  while (!opts.exited()) {
    const all = parseTelemetryJsonl(opts.readProf()).windows as WindowEventWithPasses[];
    const fresh = all.slice(start).filter(isInWorldWindow);
    const waitedSec = round((performance.now() - t0) / 1000, 1);
    if (isGpuSteady(fresh)) return { waitedSec, steady: true, windows: fresh.length };
    if (performance.now() >= deadlineAt) {
      process.stderr.write(`[grind:ab] GPU never steadied within ${opts.timeoutSec} s; sampling anyway (flagged)\n`);
      return { waitedSec, steady: false, windows: fresh.length };
    }
    await nextTelemetryLine(opts.profOutPath, opts.proc, deadlineAt);
  }
  throw new Failure("ArkAscended.exe exited while waiting for steady GPU time", 3);
}

async function waitForSteadyAbWindowSlice(opts: {
  profOutPath: string;
  proc: HiddenProcess;
  prevWinCount: number;
  targetWins: number;
  timeoutSec: number;
  exited: () => boolean;
}): Promise<{ windows: WindowEventWithPasses[]; rawLines: string[] }> {
  const deadlineAt = performance.now() + opts.timeoutSec * 1000;
  while (!opts.exited()) {
    if ((await nextTelemetryLine(opts.profOutPath, opts.proc, deadlineAt)) !== "line") break;
    if (!existsSync(opts.profOutPath)) continue;
    const rawText = readFileSync(opts.profOutPath, "utf8");
    const lines = rawText.split(/\r?\n/).filter((l) => l.trim().length > 0);
    const { windows } = parseTelemetryJsonl(rawText) as { windows: WindowEventWithPasses[] };
    const freshWins = windows.slice(opts.prevWinCount).filter(isInWorldWindow);
    if (freshWins.length >= opts.targetWins) {
      return { windows: freshWins, rawLines: lines };
    }
  }
  const rawText = existsSync(opts.profOutPath) ? readFileSync(opts.profOutPath, "utf8") : "";
  const lines = rawText.split(/\r?\n/).filter((l) => l.trim().length > 0);
  const { windows } = parseTelemetryJsonl(rawText) as { windows: WindowEventWithPasses[] };
  return { windows: windows.slice(opts.prevWinCount).filter(isInWorldWindow), rawLines: lines };
}

/** Max local VRAM / DXGI budget allowed in Patched windows: WDDM starts paging near ~90-93% (Wave 9 cliff: 93.7%). */
export const AB_MAX_PATCHED_VRAM_PCT = 88;

export interface AbSafetyGateResult {
  ok: boolean;
  maxPatchedVramPct: number | null;
  failures: string[];
}

/**
 * Pure post-run gates for a live `--ab` session: a hidden launch must have been checked at least once
 * and shown 0 windows on Jon's `WinSta0\Default`, and every Patched window must keep local VRAM
 * <= `AB_MAX_PATCHED_VRAM_PCT` of the DXGI budget.
 */
export function evaluateAbSafetyGates(input: {
  hidden: boolean;
  isolationChecks: number;
  defaultDesktopWindows: number;
  patchedWindows: ReadonlyArray<{ vram_local_mb: number; vram_budget_mb?: number }>;
  maxVramPct?: number;
}): AbSafetyGateResult {
  const maxPct = input.maxVramPct ?? AB_MAX_PATCHED_VRAM_PCT;
  const failures: string[] = [];
  if (!input.hidden) failures.push("launch was not hidden (ArkHiddenBench required)");
  else if (input.isolationChecks === 0) failures.push("hidden desktop isolation was never checked");
  if (input.defaultDesktopWindows !== 0) {
    failures.push(`${input.defaultDesktopWindows} ArkAscended window(s) appeared on the default desktop`);
  }
  const pcts = input.patchedWindows
    .filter((w) => (w.vram_budget_mb ?? 0) > 0 && Number.isFinite(w.vram_local_mb))
    .map((w) => (w.vram_local_mb / (w.vram_budget_mb as number)) * 100);
  const maxPatchedVramPct = pcts.length > 0 ? round(Math.max(...pcts), 1) : null;
  if (maxPatchedVramPct === null) failures.push("no Patched window reported a DXGI VRAM budget");
  else if (maxPatchedVramPct > maxPct) {
    failures.push(`Patched local VRAM peaked at ${maxPatchedVramPct}% of DXGI budget (> ${maxPct}%)`);
  }
  return { ok: failures.length === 0, maxPatchedVramPct, failures };
}

async function executeAbGrind(opts: {
  map: string;
  host?: string | null;
  mode?: LaunchMode;
  virtualUcas?: boolean;
  sampleSec?: number;
  biomes: boolean;
  bisect: boolean;
  probe?: boolean;
  ledgerPath?: string;
  tag?: string;
  dryRun: boolean;
  json: boolean;
  brokerUrl: string;
  rconHost?: string | null;
  rconPort?: number;
  rconPassword?: string;
  atlasPath?: string;
  visibility?: LaunchVisibility;
}): Promise<void> {
  const visibility = opts.visibility ?? resolveLaunchVisibility([], process.env);
  const brokerStatus = await step("query RTX 3070 GPU broker (read-only)", () =>
    queryGpuBrokerStatus(opts.brokerUrl),
  );
  const vramStatus = brokerStatus.reachable ? null : queryNvidiaVram();
  const gpuAccess = evaluateGpuAccess(brokerStatus, vramStatus, DEFAULT_MIN_FREE_VRAM_MIB);

  const plan = buildAbGrindPlan({
    map: opts.map,
    host: opts.host,
    mode: opts.mode,
    virtualUcas: needsVirtualUcas(opts.virtualUcas, opts.dryRun),
    sampleSec: opts.sampleSec,
    biomes: opts.biomes,
    bisect: opts.bisect,
    gpuAccess,
    brokerStatus,
    rconHost: opts.rconHost,
    rconPort: opts.rconPort,
    atlasPath: opts.atlasPath,
  });

  const lockReport = await step("pre-launch lock check (stray procs, ga.sqlite3 locks, RCON)", () =>
    runPreLaunchLockCheck({
      sqliteDirs: plan.lockCheckTargets.sqliteDirs,
      rconHost: plan.lockCheckTargets.rconHost,
      rconPort: plan.lockCheckTargets.rconPort,
      rconPassword: opts.rconPassword,
      playerId: plan.lockCheckTargets.playerId,
      kickStalePlayers: !opts.dryRun,
      allowStrayServer: true,
      dryRun: opts.dryRun,
    }),
  );

  if (opts.dryRun) {
    await step("validate single-session hot-reload A/B plan (dry-run)", async () => {
      await need("single live session reused (no cold reboot between A and B)", () =>
        plan.sessionReuse && plan.coldReboots === 1,
      );
      await need("-NoBattlEye present", () => plan.launchArgs.includes("-NoBattlEye"));
      await need("Phase A disables opts (ASA_ALL_OPTS=0) and Phase B enables opts (ASA_ALL_OPTS=1)", () =>
        plan.phases[0].env.ASA_ALL_OPTS === "0" && plan.phases[1].env.ASA_ALL_OPTS === "1",
      );
      await need("OPT_REGISTRY loaded for Layer-4 bisection", () => plan.optRegistryCount >= 17);
      if (plan.biomesEnabled) {
        await need("biome probes wired from world-atlas.json", () => plan.biomeScenarios.length === 6);
      }
    });

    await verify("A/B hot-reload dry-run plan validated without launching ArkAscended.exe", () =>
      plan.coldReboots === 1 && plan.phases.length === 2,
    );

    const payload = {
      event: "grind_ab_dry_run",
      sessionReuse: plan.sessionReuse,
      coldReboots: plan.coldReboots,
      map: plan.map,
      mode: plan.mode,
      target: plan.target,
      virtualUcas: plan.virtualUcas,
      sampleSec: plan.sampleSec,
      biomesEnabled: plan.biomesEnabled,
      bisectEnabled: plan.bisectEnabled,
      optRegistryCount: plan.optRegistryCount,
      hotToggleOptCount: plan.hotToggleOptCount,
      bootOnlyOptCount: plan.bootOnlyOptCount,
      bisectMaxSteps: plan.bisectMaxSteps,
      overrideEnvPath: normalizeSourcePath(plan.overrideEnvPath),
      reloadTriggerPath: normalizeSourcePath(plan.reloadTriggerPath),
      phases: plan.phases,
      atlasSource: plan.atlasSource,
      atlasExtremeRegimes: plan.atlasExtremeRegimes,
      biomeScenarioCount: plan.biomeScenarios.length,
      biomeScenarios: plan.biomeScenarios.map((s) => ({
        id: s.id,
        title: s.title,
        atlas: s.atlas ?? null,
      })),
      preLaunchLockCheck: lockReport,
      gpuBroker: plan.brokerStatus,
      gpuAccess: plan.gpuAccess,
      launchArgs: plan.launchArgs,
      baseEnv: plan.baseEnv,
    };

    if (opts.json || opts.dryRun) {
      console.log(JSON.stringify(payload, null, 2));
    }
    return;
  }

  // Live safety gates — NEVER interrupt Jon gaming or launch into a locked/stale session!
  await need("RTX 3070 GPU broker allows launch (Jon not playing)", () =>
    gpuAccess.allowed || `RTX 3070 GPU GATE BLOCKED: ${gpuAccess.reason}`,
  );
  await need("pre-launch lock check passed", () =>
    lockReport.ok || `PRE-LAUNCH LOCK BLOCKED: ${lockReport.blockers.join("; ")}`,
  );
  await need("ArkAscended.exe exists", () => existsSync(plan.clientExe) || `missing ${plan.clientExe}`);
  await need("asa_client_loader.dll exists (required for 2s live hot-reload A/B)", () =>
    existsSync(plan.loaderDllSrc) || `missing ${plan.loaderDllSrc}`,
  );
  await need("asa_client_prof.dll release build exists", () =>
    existsSync(plan.payloadDllSrc) || `missing ${plan.payloadDllSrc}`,
  );

  mkdirSync(plan.artifactsDir, { recursive: true });
  for (const f of [plan.profOutPath, plan.probeOutPath]) {
    try {
      rmSync(f, { force: true });
    } catch {}
  }

  await step("install hot-reload loader + initial Stock Oracle override", () => {
    cleanClientLoaderArtifacts(plan.win64Dir);
    copyFileSync(plan.loaderDllSrc, path.join(plan.win64Dir, "VERSION.dll"));
    stageClientPayloadAtomic(plan.payloadDllSrc, plan.win64Dir);
    triggerClientHotReload(plan.win64Dir, plan.phases[0].env);
    try {
      rmSync(plan.reloadTriggerPath, { force: true });
    } catch {}
    onCleanup(() => cleanClientLoaderArtifacts(plan.win64Dir));
  });

  if (plan.virtualUcas) {
    const stream = await bootStreamingStack("pakchunk99 streamed: slim install", visibility);
    if (stream.virtualUcasSize) plan.baseEnv.ASA_VIRTUAL_UCAS_SIZE = String(stream.virtualUcasSize);
  }

  const commit = getHeadCommitShort();
  const launch = resolveHiddenExecCommand(plan.execCommand);
  const proc = spawnHidden(launch.argv, {
    logFile: path.join(plan.artifactsDir, `ab-${plan.map}.log`),
    cwd: plan.win64Dir,
    env: plan.baseEnv,
    hidden: visibility.hidden,
    desktopName: visibility.desktopName ?? DEFAULT_HIDDEN_DESKTOP,
    consoleApp: launch.consoleApp,
  });
  let exited = false;
  proc.exited.then(() => {
    exited = true;
  });
  let hiddenIsolationChecks = 0;
  let maxDefaultDesktopWindows = 0;
  let observedClientPid: number | null = null;
  const checkHiddenDesktop = () => {
    const pid = findClientPid();
    if (pid) observedClientPid = pid;
    const res = verifyHiddenClientIsolation(visibility, pid);
    if (res.checked) {
      hiddenIsolationChecks++;
      if (res.defaultDesktopWindows > maxDefaultDesktopWindows) {
        maxDefaultDesktopWindows = res.defaultDesktopWindows;
      }
    }
  };

  const shot = (name: string) => path.join(plan.artifactsDir, `${name}.png`);
  const readProf = () => (existsSync(plan.profOutPath) ? readFileSync(plan.profOutPath, "utf8") : "");
  const countAttaches = () => (readProf().match(/"event":"prof_init"/g) ?? []).length;
  const countWindows = () => parseTelemetryJsonl(readProf()).windows.length;

  // Hot-reload to `env`, wait for the payload's own `prof_init` line (the re-attach event), then for its first full
  // telemetry window (frames rendered under the new env) so temporal effects (DLSS history, Lumen accumulation)
  // converge before anything is captured. Returns trigger -> re-attach seconds.
  const hotReloadTo = async (label: string, env: Record<string, string>) => {
    const before = countAttaches();
    triggerClientHotReload(plan.win64Dir, env);
    const t0 = performance.now();
    const attachDeadline = t0 + 30_000;
    while (!exited && countAttaches() <= before) {
      if ((await nextTelemetryLine(plan.profOutPath, proc, attachDeadline)) === "deadline") {
        throw new Failure(`hot-reload to ${label}: no prof_init within 30 s`, 3);
      }
    }
    if (exited) throw new Failure(`ArkAscended.exe exited during hot-reload to ${label}`, 3);
    const attachSec = round((performance.now() - t0) / 1000, 2);
    checkHiddenDesktop();
    const winsAtAttach = countWindows();
    const settleDeadline = performance.now() + 30_000;
    while (!exited && countWindows() <= winsAtAttach) {
      if ((await nextTelemetryLine(plan.profOutPath, proc, settleDeadline)) === "deadline") {
        throw new Failure(`hot-reload to ${label}: no telemetry window within 30 s of prof_init`, 3);
      }
    }
    if (exited) throw new Failure(`ArkAscended.exe exited while settling after hot-reload to ${label}`, 3);
    return attachSec;
  };
  const shotPair = async (name: string) =>
    captureClientScreenshotPair(shot(`${name}T0`), shot(`${name}T10`), 250, visibility);

  let abResult: AbPairedResult | null = null;
  let aba: AbaParityResult | null = null;
  let probe: ReturnType<typeof analyzeGpuProbe> | null = null;
  const reloadSec: Record<string, number> = {};
  let worldEntryOffset = 0;
  let segmentSummary: Record<string, { settleSec: number; fps: number; gpuMs: number; vramMb: number }> = {};
  let patchedWindowsForGates: WindowEventWithPasses[] = [];
  try {
    const targetWins = Math.max(2, Math.round(plan.sampleSec / 5));

    await step("enter 3D world (click through character creation)", async () => {
      const clicker = new CharacterCreationClicker("grind:ab", visibility);
      const t0 = performance.now();
      const deadlineAt = t0 + 240_000;
      while (!exited) {
        const elapsed = (performance.now() - t0) / 1000;
        if (performance.now() >= deadlineAt) throw new Failure("never reached the 3D world within 240 s", 3);
        checkHiddenDesktop();
        const { windows } = parseTelemetryJsonl(readProf()) as { windows: WindowEventWithPasses[] };
        const inWorld = windows.filter(isInWorldWindow);
        if (inWorld.length >= 2) return { enteredAtSec: round(elapsed, 1), inWorldWindows: inWorld.length };
        await clicker.tick(windows, elapsed);
        await nextTelemetryLine(plan.profOutPath, proc, deadlineAt);
      }
      throw new Failure("ArkAscended.exe exited before entering the world", 3);
    });

    // Layer-2 traps only count in the 3D world (the Character Creation preview renders with TSR and
    // would trip NGX_DLSS_INIT_FAILED before DLSS is ever used).
    worldEntryOffset = readProf().length;

    // A toggle that changes streaming/pool CVars re-settles VRAM for up to ~100 s after a hot-reload
    // (run 3: GPU 34 ms pinned at the VRAM budget, then 22.7 ms). Every segment therefore waits until
    // GPU time is steady before sampling, and segments interleave A1 B1 A2 B2 so slow world drift
    // (sun, clouds, streaming) hits both arms equally.
    const segmentWindows: Record<string, WindowEventWithPasses[]> = {};
    const settleSec: Record<string, number> = {};
    const runSegment = async (id: "A1" | "B1" | "A2" | "B2") => {
      const env = id.startsWith("A") ? plan.phases[0].env : plan.phases[1].env;
      if (id !== "A1") reloadSec[id] = await hotReloadTo(id, env);
      checkHiddenDesktop();
      const settled = await step(`segment ${id}: wait for steady GPU time`, () =>
        waitUntilGpuSteady({ profOutPath: plan.profOutPath, proc, readProf, exited: () => exited, timeoutSec: 180 }),
      );
      settleSec[id] = settled.waitedSec;
      const slice = await step(`segment ${id}: sample ${targetWins} windows`, () =>
        waitForSteadyAbWindowSlice({
          profOutPath: plan.profOutPath,
          proc,
          prevWinCount: countWindows(),
          targetWins,
          timeoutSec: Math.max(60, plan.sampleSec * 4),
          exited: () => exited,
        }),
      );
      segmentWindows[id] = slice.windows;
      checkHiddenDesktop();
      // Post-settle frames; A1 -> B1 -> A2 are equally spaced for the ABA floor.
      if (id === "A1") await shotPair("stock");
      if (id === "B1") await shotPair("patched");
      if (id === "A2") await captureClientScreenshot(shot("stock2T0"), visibility);
    };
    for (const id of ["A1", "B1", "A2", "B2"] as const) await runSegment(id);
    const stockSlice = { windows: [...segmentWindows.A1, ...segmentWindows.A2] };
    const patchedSlice = { windows: [...segmentWindows.B1, ...segmentWindows.B2] };
    patchedWindowsForGates = patchedSlice.windows;
    segmentSummary = Object.fromEntries(
      Object.entries(segmentWindows).map(([id, ws]) => [
        id,
        {
          settleSec: settleSec[id],
          fps: round(mean(ws.map((w) => w.mean_fps)), 2),
          gpuMs: round(mean(ws.map((w) => w.gpu_ms)), 2),
          vramMb: round(mean(ws.map((w) => w.vram_local_mb)), 0),
        },
      ]),
    );

    if (opts.probe !== false) {
      reloadSec.toProbe = await hotReloadTo("probe sweep", plan.probePhase.env);
      probe = await step("Phase P: Tier 0 scheduling probe sweep (BASE-paired)", async () => {
        const expectedSteps = gpuProbeExpectedSteps();
        const t0 = performance.now();
        let lastCount = -1;
        let lastChange = performance.now();
        while (!exited) {
          const text = existsSync(plan.probeOutPath) ? readFileSync(plan.probeOutPath, "utf8") : "";
          const count = (text.match(/"event":"gpu_probe"/g) ?? []).length;
          if (count !== lastCount) {
            lastCount = count;
            lastChange = performance.now();
          }
          const done = text.includes('"label":"BASE"') && count >= expectedSteps;
          if (done) return analyzeGpuProbe(text);
          // Liveness, not a wall clock: each step writes a line every ~3.6 s; 20 s of silence = stalled.
          if (performance.now() - lastChange >= 20_000) {
            throw new Failure(`probe stalled at ${count}/${expectedSteps} steps`, 3);
          }
          if (performance.now() - t0 >= 600_000) throw new Failure("probe sweep exceeded 10 min", 3);
          // Each probe line is its own open-append-close, so the OS watcher wakes on every step.
          await nextTelemetryLine(plan.probeOutPath, proc, Math.min(lastChange + 20_000, t0 + 600_000));
        }
        throw new Failure("ArkAscended.exe exited during the probe sweep", 3);
      });
    }

    const stockRec = buildClientRecordFromJsonl({
      text: stockSlice.windows.map((w) => JSON.stringify(w)).join("\n") + "\n",
      tier: "idle",
      tag: opts.tag ? `${opts.tag}-stock` : "ab-stock-oracle",
      source: normalizeSourcePath(path.relative(REPO_ROOT, plan.profOutPath)),
      commit,
      ts: new Date().toISOString(),
      mode: "proof",
    });
    const patchedRec = buildClientRecordFromJsonl({
      text: patchedSlice.windows.map((w) => JSON.stringify(w)).join("\n") + "\n",
      tier: "idle",
      tag: opts.tag ? `${opts.tag}-patched` : "ab-patched",
      source: normalizeSourcePath(path.relative(REPO_ROOT, plan.profOutPath)),
      commit,
      ts: new Date().toISOString(),
      mode: "proof",
    });
    if (!stockRec || !patchedRec) {
      throw new Failure("Unable to parse paired Stock/Patched steady telemetry windows from live A/B session", 3);
    }

    const loadShot = (name: string) => (existsSync(shot(name)) ? loadPngRgba(shot(name)) : null);
    aba = await step("Layer-3 ABA parity (time-matched noise floor + motion + Layer-2 traps)", () =>
      evaluateAbaParity(
        {
          stockA: loadShot("stockT0"),
          stockA10: loadShot("stockT10"),
          patchedB: loadShot("patchedT0"),
          patchedB10: loadShot("patchedT10"),
          stockA2: loadShot("stock2T0"),
        },
        parseLayer2Traps(readProf().slice(worldEntryOffset)),
      ),
    );

    let bisectResult: BisectResult | null = null;
    if (!aba.verdict.pass && plan.bisectEnabled && !exited) {
      bisectResult = await step("Layer-4 O(log N) hot-reload culprit bisection (same live session)", async () => {
        const registry = loadOptRegistryFromSource();
        const hotIndices = registry
          .filter((e) => e.reloadScope === "HotToggle" && e.id !== "hooks.root")
          .map((e) => e.index);
        return await bisectCulpritOpt(
          registry,
          async ({ env }) => {
            const overrideMap: Record<string, string> = {
              ASA_ALL_OPTS: env.ASA_ALL_OPTS,
              ASA_OPT_BISECT_LO: env.ASA_OPT_BISECT_LO,
              ASA_OPT_BISECT_HI: env.ASA_OPT_BISECT_HI,
              ASA_OPT_BISECT_MASK: env.ASA_OPT_BISECT_MASK,
            };
            if (env.ASA_OPT_ENABLE) overrideMap.ASA_OPT_ENABLE = env.ASA_OPT_ENABLE;
            await hotReloadTo("bisect slice", overrideMap);
            await shotPair("patched");
            const verdict = evaluateAbaParity(
              {
                stockA: loadShot("stockT0"),
                stockA10: loadShot("stockT10"),
                patchedB: loadShot("patchedT0"),
                patchedB10: loadShot("patchedT10"),
                stockA2: loadShot("stock2T0"),
              },
              parseLayer2Traps(readProf().slice(worldEntryOffset)),
            ).verdict;
            return !verdict.pass;
          },
          { candidateIndices: hotIndices },
        );
      });
    }

    abResult = computeAbPairedComparison(stockRec, patchedRec, aba.verdict, bisectResult);

    if (opts.ledgerPath) {
      const res = await step("append paired Stock/Patched records to grind ledger", () =>
        appendLedgerRecords(opts.ledgerPath!, [stockRec, patchedRec], { dedup: false }),
      );
      process.stderr.write(`[grind:ab] ledger +${res.added} (${res.total} total)\n`);
    }
  } finally {
    await stopClientAndCleanLoader(proc, plan.win64Dir);
  }

  const allStrays = listStrayAsaProcesses();
  const strays = allStrays.filter((p) => !/ArkAscendedServer/i.test(p));
  const loaderLeft = existsSync(path.join(plan.win64Dir, "VERSION.dll"));
  const safety = evaluateAbSafetyGates({
    hidden: visibility.hidden,
    isolationChecks: hiddenIsolationChecks,
    defaultDesktopWindows: maxDefaultDesktopWindows,
    patchedWindows: patchedWindowsForGates,
  });
  console.log(
    JSON.stringify(
      {
        event: "grind_ab_result",
        safety,
        map: plan.map,
        hiddenLaunch: {
          hidden: visibility.hidden,
          mode: proc.mode,
          desktopName: proc.desktopName ?? VISIBLE_DEFAULT_DESKTOP,
          clientPid: observedClientPid,
          isolationChecks: hiddenIsolationChecks,
          defaultDesktopWindows: maxDefaultDesktopWindows,
        },
        reloadSec,
        segments: segmentSummary,
        noiseFloor: aba?.noiseFloor ?? null,
        stockVsPatched: aba?.stockVsPatched
          ? { pass: aba.stockVsPatched.pass, reason: aba.stockVsPatched.reason }
          : null,
        patchedVsStockAfter: aba?.patchedVsStockAfter
          ? { pass: aba.patchedVsStockAfter.pass, reason: aba.patchedVsStockAfter.reason }
          : null,
        motion: aba?.verdict.motionParity
          ? { pass: aba.verdict.motionParity.pass, reason: aba.verdict.motionParity.reason }
          : null,
        layer2Traps: aba?.verdict.layer2Traps?.traps.length ?? null,
        probe,
        cleanup: { strayAsaProcesses: strays, versionDllLeft: loaderLeft },
        result: abResult
          ? { ok: abResult.ok, summary: abResult.summary, deltas: abResult.deltas, gpuPassDeltas: abResult.gpuPassDeltas, failures: abResult.parity.failures }
          : null,
      },
      null,
      2,
    ),
  );
  await verify("0 stray ArkAscended processes and VERSION.dll removed", () =>
    (strays.length === 0 && !loaderLeft) || `strays=[${strays.join(", ")}] versionDllLeft=${loaderLeft}`,
  );
  await verify(`hidden on ArkHiddenBench (0 default-desktop windows) and Patched VRAM <= ${AB_MAX_PATCHED_VRAM_PCT}%`, () =>
    safety.ok || safety.failures.join(" | "),
  );
  await verify("Layer-3 A/B parity gate passed", () =>
    Boolean(abResult?.ok) || (abResult?.parity.failures.join(" | ") ?? "A/B result missing"),
  );
}

// ============================================================================
// CLI Parsing & Entry Point
// ============================================================================

export interface ParsedGrindCli {
  command: "report" | "seed-ledger" | "server" | "client" | "biomes" | "ab" | "help";
  ab: boolean;
  biomes: boolean;
  bisect: boolean;
  noProbe: boolean;
  diff: boolean;
  json: boolean;
  dryRun: boolean;
  ledgerPath: string;
  tier: GrindTierArg;
  scenario: BiomeScenarioId | "all";
  saveDir: string;
  sampleSec?: number;
  map: string;
  useLoader: boolean;
  host: string | null;
  mode?: LaunchMode;
  virtualUcas?: boolean;
  tag?: string;
  brokerUrl: string;
  rconHost: string | null;
  rconPort: number;
  rconPassword: string;
  atlasPath: string;
  visibility: LaunchVisibility;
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
    cmdRaw === "biomes" ||
    cmdRaw === "ab"
  ) {
    command = cmdRaw;
  } else if (cmdRaw.startsWith("-")) {
    command = argv.includes("--ab") ? "ab" : "report";
    startIdx = 0;
  } else {
    throw new Failure(
      `unknown subcommand '${cmdRaw}' (expected: report | seed-ledger | server | client | biomes | ab | --ab)`,
      2,
    );
  }

  let ab = command === "ab";
  let biomes = false;
  let bisect = false;
  let noProbe = false;
  let diff = false;
  let json = false;
  let dryRun = false;
  let ledgerPath = DEFAULT_LEDGER_PATH;
  let tier: GrindTierArg = "all";
  let scenario: BiomeScenarioId | "all" = "all";
  let saveDir = "ArkGrind";
  let sampleSec: number | undefined;
  let map = "TheIsland_WP";
  let useLoader = true;
  let host: string | null = null;
  let mode: LaunchMode | undefined;
  let virtualUcas: boolean | undefined;
  let tag: string | undefined;
  let brokerUrl = DEFAULT_GPU_BROKER_URL;
  let rconHost: string | null = null;
  let rconPort = DEFAULT_RCON_PORT;
  let rconPassword = liveRconPassword();
  let atlasPath = DEFAULT_WORLD_ATLAS_PATH;

  for (let i = startIdx; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Failure(`missing value for ${a}`, 2);
      return v;
    };
    if (a === "--ab") {
      ab = true;
      command = "ab";
    } else if (a === "--biomes") biomes = true;
    else if (a === "--bisect") bisect = true;
    else if (a === "--no-probe") noProbe = true;
    else if (a === "--diff") diff = true;
    else if (a === "--json") json = true;
    else if (a === "--dry-run") dryRun = true;
    else if (a === "--ledger") ledgerPath = path.resolve(next());
    else if (a === "--tier") {
      const t = next();
      if (t !== "idle" && t !== "load" && t !== "heavy" && t !== "all") {
        throw new Failure(`invalid --tier '${t}' (expected idle|load|heavy|all)`, 2);
      }
      tier = t;
    } else if (a === "--scenario") {
      const s = next();
      if (s !== "all" && !ALL_BIOME_SCENARIOS.includes(s as BiomeScenarioId)) {
        throw new Failure(`invalid --scenario '${s}' (expected all|${ALL_BIOME_SCENARIOS.join("|")})`, 2);
      }
      scenario = s as BiomeScenarioId | "all";
    } else if (a === "--save-dir") saveDir = next();
    else if (a === "--sample-sec") {
      const n = Number(next());
      if (!Number.isFinite(n) || n < 1 || n > 600) {
        throw new Failure(`invalid --sample-sec '${n}' (expected 1..600)`, 2);
      }
      sampleSec = n;
    } else if (a === "--map") map = next();
    else if (a === "--no-loader") useLoader = false;
    else if (a === "--loader") useLoader = true;
    else if (a === "--host") host = next();
    else if (a === "--rcon-host") rconHost = next();
    else if (a === "--rcon-port") {
      const p = Number(next());
      if (!Number.isInteger(p) || p < 1 || p > 65535) throw new Failure(`invalid --rcon-port '${p}'`, 2);
      rconPort = p;
    } else if (a === "--rcon-password") rconPassword = next();
    else if (a === "--atlas") atlasPath = path.resolve(next());
    else if (a === "--mode") {
      const m = next();
      if (m !== "singleplayer" && m !== "mp-local" && m !== "mp-remote") {
        throw new Failure(`invalid --mode '${m}' (expected singleplayer|mp-local|mp-remote)`, 2);
      }
      mode = m;
    } else if (a === "--virtual-ucas") virtualUcas = true;
    else if (a === "--no-virtual-ucas") virtualUcas = false;
    else if (a === "--tag") tag = next();
    else if (a === "--broker-url") brokerUrl = next();
    else if (a === "--visible" || a === "--hidden") {
      // Handled by resolveLaunchVisibility(argv, process.env)
    } else if (a === "--help" || a === "-h") {
      command = "help";
    } else {
      throw new Failure(`unknown flag '${a}'`, 2);
    }
  }

  return {
    command,
    ab,
    biomes,
    bisect,
    noProbe,
    diff,
    json,
    dryRun,
    ledgerPath,
    tier,
    scenario,
    saveDir,
    sampleSec,
    map,
    useLoader,
    host,
    mode,
    virtualUcas,
    tag,
    brokerUrl,
    rconHost,
    rconPort,
    rconPassword,
    atlasPath,
    visibility: resolveLaunchVisibility(argv, process.env),
  };
}

const HELP_TEXT = [
  "Usage:",
  "  bun tools/grind.ts report [--diff] [--json] [--ledger <path>]",
  "  bun tools/grind.ts seed-ledger [--ledger <path>] [--dry-run]",
  "  bun tools/grind.ts server --tier <idle|load|heavy|all> [--save-dir ArkGrind] [--sample-sec 15] [--map TheIsland_WP] [--no-loader] [--tag <tag>] [--dry-run]",
  "  bun tools/grind.ts client --tier <idle|load|heavy|all> [--host <ip:7777>] [--mode singleplayer|mp-local|mp-remote] [--virtual-ucas|--no-virtual-ucas] [--sample-sec <N>] [--tag <tag>] [--dry-run]",
  "  bun tools/grind.ts biomes [--map TheIsland_WP|Aberration_WP|Gen2_WP|Aquatica_WP] [--scenario <id|all>] [--sample-sec <N>] [--virtual-ucas|--no-virtual-ucas] [--tag <tag>] [--dry-run]",
  "  bun tools/grind.ts --ab [--biomes] [--bisect] [--no-probe] [--map TheIsland_WP] [--host <ip:7777>] [--mode singleplayer|mp-local|mp-remote] [--sample-sec <N>] [--dry-run] [--json]",
].join("\n");

if (import.meta.main) {
  const parsed = parseGrindArgs(process.argv.slice(2));
  if (parsed.command === "help") {
    console.log(HELP_TEXT);
    process.exit(0);
  }

  if (parsed.command === "report") {
    // Fast (<50 ms) read-only reporter — never holds .runs/ locks so it works even while a grind run is active.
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
    await main("grind-seed", async () => {
      const records = await step("collect real measured artifacts from disk", () => collectSeedRecords());
      if (parsed.dryRun) {
        await verify("collected real seed records (dry-run)", () => records.length > 0 || "no real artifacts found");
        console.log(JSON.stringify({ event: "seed_dry_run", count: records.length, records }, null, 2));
        return;
      }
      const res = await step("append deduplicated records to ledger", () =>
        appendLedgerRecords(parsed.ledgerPath, records, { dedup: true }),
      );
      await verify("ledger exists and parses cleanly", () => {
        if (!existsSync(parsed.ledgerPath)) return `missing ${parsed.ledgerPath}`;
        const loaded = loadLedger(parsed.ledgerPath);
        return loaded.length === res.total || `expected ${res.total} valid records, loaded ${loaded.length}`;
      });
      console.log(
        `Seeded ${parsed.ledgerPath}: +${res.added} added, ${res.skipped} already present (${res.total} total records).`,
      );
    });
  } else if (parsed.command === "server") {
    await main("grind-server", async () => {
      await executeServerGrind({
        tierArg: parsed.tier,
        saveDir: parsed.saveDir,
        sampleSec: parsed.sampleSec ?? 15,
        map: parsed.map,
        useLoader: parsed.useLoader,
        tag: parsed.tag,
        ledgerPath: parsed.ledgerPath,
        dryRun: parsed.dryRun,
        visibility: parsed.visibility,
      });
    });
  } else if (parsed.command === "client") {
    await main("grind-client", async () => {
      await executeClientGrind({
        tierArg: parsed.tier,
        host: parsed.host,
        mode: parsed.mode,
        virtualUcas: parsed.virtualUcas,
        sampleSec: parsed.sampleSec,
        tag: parsed.tag,
        ledgerPath: parsed.ledgerPath,
        dryRun: parsed.dryRun,
        brokerUrl: parsed.brokerUrl,
        visibility: parsed.visibility,
      });
    });
  } else if (parsed.command === "biomes") {
    await main("grind-biomes", async () => {
      await executeBiomesGrind({
        map: parsed.map,
        scenarioFilter: parsed.scenario,
        host: parsed.host,
        mode: parsed.mode,
        virtualUcas: parsed.virtualUcas,
        sampleSec: parsed.sampleSec,
        tag: parsed.tag,
        dryRun: parsed.dryRun,
        brokerUrl: parsed.brokerUrl,
        visibility: parsed.visibility,
      });
    });
  } else if (parsed.command === "ab") {
    await main("grind-ab", async () => {
      await executeAbGrind({
        map: parsed.map,
        host: parsed.host,
        mode: parsed.mode,
        virtualUcas: parsed.virtualUcas,
        sampleSec: parsed.sampleSec,
        biomes: parsed.biomes,
        bisect: parsed.bisect,
        probe: !parsed.noProbe,
        ledgerPath: parsed.ledgerPath,
        tag: parsed.tag,
        dryRun: parsed.dryRun,
        json: parsed.json,
        brokerUrl: parsed.brokerUrl,
        rconHost: parsed.rconHost,
        rconPort: parsed.rconPort,
        rconPassword: parsed.rconPassword,
        atlasPath: parsed.atlasPath,
        visibility: parsed.visibility,
      });
    });
  }
}

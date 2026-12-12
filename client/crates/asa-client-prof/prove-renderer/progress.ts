// prove-renderer progress ledger (Stage P1.5): durable numbered screenshot
// archive + 100+ field JSONL metrics ledger + automatic regression gate.
// Every completed proof archives its cutover screenshot as test-image-<NNN>.png
// (never overwriting) under ~/.cache/openark/progress (override:
// OPENARK_PROGRESS_DIR env or --progress-dir), appends one flat
// ProgressRecord to progress-history.jsonl, and alarms when wall-clock, cold
// sync, GPU time, VRAM, SSIM, delta-E, Nanite fallbacks, or clutter drawn
// regress vs the previous run and/or the best-ever run.
import { appendFileSync, copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { homedir } from "node:os";
import path from "node:path";
import { REPO_ROOT } from "../../../../asa-render/client-seed/launch-mp-thin";

export type ProgressScalar = number | string | boolean | null;

/** Flat durable record: every canonical field is a scalar (null only when genuinely absent). */
export interface ProgressRecord {
  // Identity
  run_number: number; timestamp_iso: string | null; git_sha: string | null; git_branch: string | null; git_dirty: boolean | null; run_dir: string | null;
  mode: string | null; seeded_save: boolean | null; image_path: string | null; vanilla_image_path: string | null; snapshot_path: string | null; snapshot_size_mb: number | null;
  // Wall
  total_wall_ms: number | null; clone_install_ms: number | null; stream_proxy_ms: number | null; boot_to_first_win_ms: number | null; menu_to_spawn_ms: number | null; settlement_ms: number | null;
  off_capture_ms: number | null; cutover_toggle_ms: number | null; cold_sync_ms: number | null; on_capture_ms: number | null; rollback_ms: number | null; lint_ms: number | null;
  shutdown_ms: number | null; telemetry_window_ms: number | null; window_count: number | null; watcher_latency_p50_ms: number | null; watcher_latency_p95_ms: number | null; watcher_latency_max_ms: number | null;
  // Cold
  cold_upload_ms: number | null; meshes_extract_ms: number | null; mats_extract_ms: number | null; meshes_upload_ms: number | null; skel_ms: number | null; landscape_extract_ms: number | null;
  landscape_upload_ms: number | null; snapshot_save_ms: number | null; sync_threads: number | null; warmup_ms: number | null; discovery_frames: number | null; discovery_max_ms: number | null;
  discovery_cpu_ms: number | null;
  // GPU
  gpu_ms_mean: number | null; gpu_ms_best: number | null; gpu_ms_max: number | null; fps_implied: number | null; pass_shadow_ms: number | null; pass_opaque_ms: number | null;
  pass_sky_clouds_ms: number | null; pass_water_ms: number | null; pass_lighting_ms: number | null; pass_post_slate_ms: number | null; cull_ms: number | null; submit_ms: number | null;
  extract_ms: number | null; steady_frames: number | null; cutover_frames: number | null; fallback_events: number | null; slate_redirect_hits: number | null; total_presents: number | null;
  stock_bypasses: number | null; fps_off_mean: number | null; fps_on_mean: number | null;
  // Memory
  vram_local_mb: number | null; vram_budget_mb: number | null; vram_spill_mb: number | null; priv_mb: number | null; ws_mb: number | null; peak_ws_mb: number | null;
  cpu_pct: number | null; cpu_cores: number | null; vucas_reads: number | null; vucas_bytes: number | null; vucas_p50_us: number | null; vucas_p95_us: number | null;
  vucas_errors: number | null;
  // Scene
  static_count: number | null; ism_count: number | null; ism_instances: number | null; skeletal_count: number | null; skinned_skeletal_draws: number | null; lights_count: number | null;
  landscapes_count: number | null; drawn_landscapes: number | null; total_instances: number | null; drawn_instances: number | null; draws: number | null; cached_meshes: number | null;
  cached_textures: number | null; vt_textures_decoded: number | null; nanite_meshes: number | null; nanite_clusters: number | null; nanite_tris: number | null; nanite_fallbacks: number | null;
  nanite_root_pages: number | null; nanite_streamable_pages: number | null; pbr_universal_mats: number | null; pbr_albedo: number | null; pbr_normal: number | null; pbr_orm: number | null;
  pbr_emissive: number | null; weightmap_real: number | null; weightmap_synth: number | null; clutter_batches: number | null; clutter_cached: number | null; clutter_drawn: number | null;
  clutter_rej_tile_frustum: number | null; clutter_rej_tile_dist: number | null; clutter_rej_underwater: number | null; clutter_rej_inst_dist: number | null; clutter_rej_proj: number | null; clutter_rej_frustum: number | null;
  clutter_skip_zero_inst: number | null; clouds_pass3b_active: number | null;
  // Visual
  delta_e_mean: number | null; delta_e_p95: number | null; delta_e_max: number | null; ssim: number | null; failing_tile_count: number | null; lint_errors: number | null;
  lint_warnings: number | null; camera_pos_drift_cm: number | null; camera_rot_drift_deg: number | null; camera_settled_windows: number | null; camera_unsettled_skipped: number | null; pillar_1_errors: number | null;
  pillar_2_errors: number | null; pillar_3_errors: number | null; pillar_4_errors: number | null; pillar_5_errors: number | null; pillar_6_errors: number | null; pillar_7_errors: number | null;
  pillar_8_errors: number | null; pillar_1_warnings: number | null; pillar_2_warnings: number | null; pillar_3_warnings: number | null; pillar_4_warnings: number | null; pillar_5_warnings: number | null;
  pillar_6_warnings: number | null; pillar_7_warnings: number | null; pillar_8_warnings: number | null;
  // Meta
  data_point_count: number | null; regression_count: number | null; prev_run_number: number | null; best_run_number: number | null;
  [key: string]: ProgressScalar;
}

const META_KEYS = new Set(["data_point_count", "regression_count", "prev_run_number", "best_run_number"]);
const NUMERIC_FIELDS = (
  "total_wall_ms clone_install_ms stream_proxy_ms boot_to_first_win_ms menu_to_spawn_ms settlement_ms off_capture_ms cutover_toggle_ms cold_sync_ms on_capture_ms rollback_ms lint_ms shutdown_ms telemetry_window_ms window_count watcher_latency_p50_ms watcher_latency_p95_ms watcher_latency_max_ms cold_upload_ms meshes_extract_ms mats_extract_ms meshes_upload_ms skel_ms landscape_extract_ms " +
  "landscape_upload_ms snapshot_save_ms sync_threads warmup_ms discovery_frames discovery_max_ms discovery_cpu_ms gpu_ms_mean gpu_ms_best gpu_ms_max fps_implied pass_shadow_ms pass_opaque_ms pass_sky_clouds_ms pass_water_ms pass_lighting_ms pass_post_slate_ms cull_ms submit_ms extract_ms steady_frames cutover_frames fallback_events slate_redirect_hits " +
  "total_presents stock_bypasses fps_off_mean fps_on_mean vram_local_mb vram_budget_mb vram_spill_mb priv_mb ws_mb peak_ws_mb cpu_pct cpu_cores vucas_reads vucas_bytes vucas_p50_us vucas_p95_us vucas_errors static_count ism_count ism_instances skeletal_count skinned_skeletal_draws lights_count landscapes_count " +
  "drawn_landscapes total_instances drawn_instances draws cached_meshes cached_textures vt_textures_decoded nanite_meshes nanite_clusters nanite_tris nanite_fallbacks nanite_root_pages nanite_streamable_pages pbr_universal_mats pbr_albedo pbr_normal pbr_orm pbr_emissive weightmap_real weightmap_synth clutter_batches clutter_cached clutter_drawn clutter_rej_tile_frustum " +
  "clutter_rej_tile_dist clutter_rej_underwater clutter_rej_inst_dist clutter_rej_proj clutter_rej_frustum clutter_skip_zero_inst clouds_pass3b_active delta_e_mean delta_e_p95 delta_e_max ssim failing_tile_count lint_errors lint_warnings camera_pos_drift_cm camera_rot_drift_deg camera_settled_windows camera_unsettled_skipped snapshot_size_mb pillar_1_errors pillar_2_errors pillar_3_errors pillar_4_errors pillar_5_errors " +
  "pillar_6_errors pillar_7_errors pillar_8_errors pillar_1_warnings pillar_2_warnings pillar_3_warnings pillar_4_warnings pillar_5_warnings pillar_6_warnings pillar_7_warnings pillar_8_warnings"
).split(" ");
const STRING_FIELDS = ["timestamp_iso", "git_sha", "git_branch", "run_dir", "mode", "image_path", "vanilla_image_path", "snapshot_path"] as const;

export function emptyProgressRecord(): ProgressRecord {
  const rec = { run_number: 0 } as ProgressRecord;
  for (const f of STRING_FIELDS) rec[f] = null;
  rec.git_dirty = null; rec.seeded_save = null;
  for (const f of NUMERIC_FIELDS) rec[f] = null;
  rec.data_point_count = null; rec.regression_count = null; rec.prev_run_number = null; rec.best_run_number = null;
  return rec;
}

/** Non-meta scalar metrics present (numbers incl. 0, strings, booleans; nulls excluded). */
export function countDataPoints(record: ProgressRecord): number {
  let n = 0;
  for (const [k, v] of Object.entries(record)) {
    if (META_KEYS.has(k) || v === null || v === undefined) continue;
    if (typeof v === "number" && !Number.isFinite(v)) continue;
    n++;
  }
  return n;
}

export const DEFAULT_PROGRESS_DIR = path.join(homedir(), ".cache", "openark", "progress");
export const PROGRESS_HISTORY_FILE = "progress-history.jsonl";
export const OPENARK_PROGRESS_DIR_ENV = "OPENARK_PROGRESS_DIR";

export function resolveProgressDir(
  explicit?: string | null,
  env: Record<string, string | undefined> = process.env,
): string {
  const fromEnv = env[OPENARK_PROGRESS_DIR_ENV]?.trim();
  const chosen = explicit?.trim() || fromEnv || DEFAULT_PROGRESS_DIR;
  return path.resolve(chosen);
}

export function formatTestImageName(runNumber: number): string {
  return `test-image-${String(runNumber).padStart(3, "0")}.png`;
}
export function formatVanillaImageName(runNumber: number): string {
  return `test-image-${String(runNumber).padStart(3, "0")}-vanilla.png`;
}
export function formatTestImageJsonName(runNumber: number): string {
  return `test-image-${String(runNumber).padStart(3, "0")}.json`;
}

/** max existing test-image number + 1 (considers PNGs and JSON sidecars; never reuses a number). */
export function nextRunNumber(progressDir: string): number {
  if (!existsSync(progressDir)) return 1;
  let max = 0;
  for (const f of readdirSync(progressDir)) {
    const m = /^test-image-(\d+)(?:-vanilla)?\.(?:png|json)$/.exec(f);
    if (m) max = Math.max(max, Number.parseInt(m[1]!, 10));
  }
  return max + 1;
}

export function progressLedgerPath(progressDir: string): string {
  return path.join(progressDir, PROGRESS_HISTORY_FILE);
}

/** Tolerant ledger read: missing file -> [], blank/malformed lines skipped. */
export function readProgressHistory(progressDir: string): ProgressRecord[] {
  const ledger = progressLedgerPath(progressDir);
  if (!existsSync(ledger)) return [];
  const out: ProgressRecord[] = [];
  for (const line of readFileSync(ledger, "utf8").split(/\r?\n/)) {
    if (!line.trim()) continue;
    try { out.push(JSON.parse(line) as ProgressRecord); } catch { /* skip malformed line */ }
  }
  return out;
}

function num(v: unknown): number | null {
  if (typeof v === "number" && Number.isFinite(v)) return v;
  if (typeof v === "string" && v.trim() !== "" && Number.isFinite(Number(v))) return Number(v);
  return null;
}
function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}
/** BFS deep search (alias keys in priority order at each level). */
export function findNum(root: unknown, keys: readonly string[], maxDepth = 5): number | null {
  if (!isObj(root) && !Array.isArray(root)) return null;
  let level: unknown[] = [root];
  for (let d = 0; d <= maxDepth && level.length > 0; d++) {
    for (const node of level) {
      if (!isObj(node)) continue;
      for (const k of keys) {
        const v = num(node[k]);
        if (v !== null) return v;
      }
    }
    const next: unknown[] = [];
    for (const node of level) {
      if (Array.isArray(node)) next.push(...node);
      else if (isObj(node)) next.push(...Object.values(node));
    }
    level = next;
  }
  return null;
}
function vals(windows: unknown[], pick: (w: Record<string, unknown>) => number | null): number[] {
  const out: number[] = [];
  for (const w of windows) {
    if (!isObj(w)) continue;
    const v = pick(w);
    if (v !== null) out.push(v);
  }
  return out;
}
const mean = (xs: number[]): number | null => (xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : null);
const maxOf = (xs: number[]): number | null => (xs.length ? Math.max(...xs) : null);
const minPos = (xs: number[]): number | null => {
  const p = xs.filter((v) => v > 0);
  return p.length ? Math.min(...p) : null;
};
const lastOf = (xs: number[]): number | null => (xs.length ? xs[xs.length - 1]! : null);
function percentile(xs: number[], p: number): number | null {
  if (!xs.length) return null;
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.max(0, Math.ceil((p / 100) * s.length) - 1))]!;
}
function latestWith(windows: unknown[], pick: (w: Record<string, unknown>) => Record<string, unknown> | null): Record<string, unknown> | null {
  for (let i = windows.length - 1; i >= 0; i--) {
    if (!isObj(windows[i])) continue;
    const v = pick(windows[i] as Record<string, unknown>);
    if (v) return v;
  }
  return null;
}
const rustOf = (w: Record<string, unknown>): Record<string, unknown> | null => (isObj(w.rust_renderer) ? w.rust_renderer : null);
const cutoverOf = (w: Record<string, unknown>): Record<string, unknown> | null => {
  const r = rustOf(w);
  return r && isObj(r.cutover) ? r.cutover : null;
};

/**
 * Active Vulkan cutover window: the renderer is enabled with stock
 * presents suppressed (`enabled === true && stock_present === false`).
 * The transitional `cutover_active` window right after toggle-off
 * (`island-zmQmnh` win 70) has `stock_present === true`, zeroed scene
 * fields, yet the cumulative `cutover.cutover_frames > 0` — a
 * stage/frame-count check alone misclassifies it as active and zeroes
 * the ledger scene metrics. Ledger telemetry must be read from the last
 * window satisfying the enabled/stock-suppressed predicate, never from
 * the final post-toggle-off window. Windows predating `stock_present`
 * (older telemetry / synthetic fixtures) fall back to the legacy
 * `cutover_active` stage + real-work check.
 */
export function isActiveCutoverWindow(w: Record<string, unknown>): boolean {
  const r = rustOf(w);
  if (!r) return false;
  if (r.enabled === true && r.stock_present === false) return true;
  if (r.stock_present === true || r.enabled === false) return false;
  if (r.stage !== "cutover_active") return false;
  const cut = cutoverOf(w);
  return (num(cut?.cutover_frames) ?? 0) > 0
    || (num(r.drawn_instances) ?? num(cut?.drawn_instances) ?? 0) > 0;
}

export interface ParsedClientLog {
  /** generic key=value / key:value numeric pairs (last wins), incl. canonical cold keys */
  kv: Record<string, number>;
  /** canonical fields extracted from the last 8-pillar[...] line */
  eightPillar: Partial<ProgressRecord>;
  coldUploadMs: number | null;
}

/** Parses `ark_renderer_host 8-pillar[<tag>]: nanite(...) pbr(...) landscape(...) clutter_rej(...) clouds(...)` lines. */
export function parseEightPillarLine(line: string): Partial<ProgressRecord> {
  const out: Partial<ProgressRecord> = {};
  const set = (field: keyof ProgressRecord, re: RegExp) => {
    const m = re.exec(line);
    if (m) out[field] = Number.parseInt(m[1]!, 10);
  };
  set("nanite_meshes", /\bmeshes=(\d+)/);
  set("nanite_clusters", /\bclusters=(\d+)/);
  set("nanite_tris", /\btris=(\d+)/);
  set("nanite_fallbacks", /\bfallback=(\d+)/);
  set("nanite_root_pages", /\broot_pages=(\d+)/);
  set("nanite_streamable_pages", /\bstreamable_pages=(\d+)/);
  set("pbr_universal_mats", /\buniversal_mats=(\d+)/);
  set("pbr_albedo", /\balbedo=(\d+)/);
  set("pbr_normal", /\bnormal=(\d+)/);
  set("pbr_orm", /\borm=(\d+)/);
  set("pbr_emissive", /\bemissive=(\d+)/);
  set("vt_textures_decoded", /\bvt_decoded=(\d+)/);
  set("weightmap_real", /\bweightmap_real=(\d+)/);
  set("weightmap_synth", /\bweightmap_synth=(\d+)/);
  set("clutter_batches", /\bclutter_batches=(\d+)/);
  set("clutter_cached", /\bclutter_cached=(\d+)/);
  set("clutter_drawn", /\bclutter_drawn=(\d+)/);
  set("clutter_rej_tile_frustum", /\btile_frustum=(\d+)/);
  set("clutter_rej_tile_dist", /\btile_dist=(\d+)/);
  set("clutter_rej_underwater", /\bunderwater=(\d+)/);
  set("clutter_rej_inst_dist", /\binst_dist=(\d+)/);
  set("clutter_rej_proj", /\bproj=(\d+)/);
  set("clutter_rej_frustum", /\bfrustum=(\d+)/);
  set("clutter_skip_zero_inst", /\bzero_inst=(\d+)/);
  const clouds = /\bpass3b_active=(true|false|\d+)/.exec(line);
  if (clouds) out.clouds_pass3b_active = clouds[1] === "true" ? 1 : clouds[1] === "false" ? 0 : Number.parseInt(clouds[1]!, 10);
  return out;
}

export function parseClientLog(text: string): ParsedClientLog {
  const kv: Record<string, number> = {};
  let eightPillar: Partial<ProgressRecord> = {};
  let coldUploadMs: number | null = null;
  for (const line of text.split(/\r?\n/)) {
    if (line.includes("8-pillar[")) {
      const parsed = parseEightPillarLine(line);
      if (Object.keys(parsed).length > 0) eightPillar = parsed; // last (steady) wins if it carries data
    }
    const cold = /2E cutover\[cold\][^\n]*?\bupload=(\d+(?:\.\d+)?)/.exec(line);
    if (cold) coldUploadMs = Number(cold[1]);
    for (const m of line.matchAll(/([A-Za-z][A-Za-z0-9_]*)\s*[=:]\s*(-?\d+(?:\.\d+)?)/g)) {
      kv[m[1]!] = Number(m[2]);
    }
  }
  return { kv, eightPillar, coldUploadMs };
}

export function parseTelemetryJsonl(text: string): unknown[] {
  const out: unknown[] = [];
  for (const line of text.split(/\r?\n/)) {
    if (!line.trim()) continue;
    try { out.push(JSON.parse(line)); } catch { /* skip partial line */ }
  }
  return out;
}

export interface PhaseMarks {
  runStartMs?: number; cloneDoneMs?: number; streamDoneMs?: number; firstWindowMs?: number;
  spawnedMs?: number; settledMs?: number; offCaptureMs?: number; cutoverToggleMs?: number;
  onCaptureMs?: number; rollbackMs?: number; lintDoneMs?: number; shutdownMs?: number;
}

function diff(a: number | undefined, b: number | undefined): number | null {
  return a !== undefined && b !== undefined ? Math.max(0, a - b) : null;
}

export function phasesFromMarks(marks: PhaseMarks, nowMs: number): Partial<ProgressRecord> {
  const end = marks.shutdownMs ?? nowMs;
  return {
    total_wall_ms: diff(end, marks.runStartMs),
    clone_install_ms: diff(marks.cloneDoneMs, marks.runStartMs),
    stream_proxy_ms: diff(marks.streamDoneMs, marks.cloneDoneMs),
    boot_to_first_win_ms: diff(marks.firstWindowMs, marks.runStartMs),
    menu_to_spawn_ms: diff(marks.spawnedMs, marks.firstWindowMs),
    settlement_ms: diff(marks.settledMs, marks.spawnedMs) ?? diff(marks.settledMs, marks.firstWindowMs),
    off_capture_ms: diff(marks.offCaptureMs, marks.settledMs) ?? diff(marks.offCaptureMs, marks.firstWindowMs),
    cutover_toggle_ms: diff(marks.cutoverToggleMs, marks.offCaptureMs),
    cold_sync_ms: diff(marks.settledMs, marks.firstWindowMs),
    on_capture_ms: diff(marks.onCaptureMs, marks.cutoverToggleMs),
    rollback_ms: diff(marks.rollbackMs, marks.onCaptureMs),
    lint_ms: diff(marks.lintDoneMs, marks.rollbackMs) ?? diff(marks.lintDoneMs, marks.onCaptureMs),
    shutdown_ms: diff(end, marks.lintDoneMs) ?? diff(end, marks.rollbackMs) ?? diff(end, marks.onCaptureMs),
  };
}

export interface BuildProgressRecordOpts {
  runDir: string;
  runNumber: number;
  mode?: string;
  imagePath?: string | null;
  vanillaImagePath?: string | null;
  phases?: PhaseMarks;
  phaseValues?: Partial<ProgressRecord>;
  nowMs?: number;
  timestampIso?: string;
  git?: { sha: string | null; branch: string | null; dirty: boolean | null } | null;
  seededSave?: boolean | null;
  snapshotPath?: string | null;
  telemetryWindowMs?: number | null;
  watcherLatencyMs?: number[];
  windows?: unknown[];
  result?: Record<string, unknown> | null;
  parityAudit?: unknown;
  parityLint?: unknown;
  clientLogText?: string;
}

function readJsonSafe(file: string): unknown {
  try { return existsSync(file) ? JSON.parse(readFileSync(file, "utf8")) : null; } catch { return null; }
}
function readTextSafe(file: string): string {
  try { return existsSync(file) ? readFileSync(file, "utf8") : ""; } catch { return ""; }
}

export function collectGitInfo(dir: string): { sha: string | null; branch: string | null; dirty: boolean | null } {
  const git = (args: string[]): string | null => {
    try {
      const r = spawnSync("git", ["-C", dir, ...args], { encoding: "utf8", timeout: 10_000 });
      return r.status === 0 ? r.stdout.trim() : null;
    } catch { return null; }
  };
  const sha = git(["rev-parse", "HEAD"]);
  if (!sha) return { sha: null, branch: null, dirty: null };
  const status = git(["status", "--porcelain"]);
  return { sha, branch: git(["branch", "--show-current"]), dirty: status !== null ? status.length > 0 : null };
}

const SCENE_FROM_RUST: Record<string, string[]> = {
  static_count: ["static", "input_static_instances", "static_count"], ism_count: ["ism", "input_ism_batches", "ism_count"],
  ism_instances: ["ism_instances", "input_ism_instances"], skeletal_count: ["skeletal", "input_skeletal_instances", "skeletal_count"],
  skinned_skeletal_draws: ["skinned_skeletal_draws"], lights_count: ["lights", "active_lights", "lights_count"],
  landscapes_count: ["landscapes", "landscape_components", "landscapes_count"], drawn_landscapes: ["drawn_landscapes", "drawn_landscape_components"],
  total_instances: ["total_instances", "total_input_instances"], drawn_instances: ["drawn_instances", "total_drawn_instances"],
  cached_meshes: ["cached_meshes"], cached_textures: ["cached_textures"],
  vt_textures_decoded: ["vt_textures_decoded", "vt_decoded"],
};
const SCENE_FROM_AUDIT: Partial<Record<string, string[]>> = {
  nanite_meshes: ["nanite_meshes", "nanite_meshes_decoded"], nanite_clusters: ["nanite_clusters", "nanite_clusters_decoded"],
  nanite_tris: ["nanite_tris", "nanite_tris_decoded"], nanite_fallbacks: ["nanite_fallbacks", "nanite_fallback_count", "fallback"],
  nanite_root_pages: ["nanite_root_pages", "nanite_root_pages_decoded"], nanite_streamable_pages: ["nanite_streamable_pages", "nanite_streamable_pages_decoded"],
  pbr_universal_mats: ["pbr_universal_mats", "universal_mats", "universal_materials"], pbr_albedo: ["pbr_albedo", "albedo"],
  pbr_normal: ["pbr_normal", "normal"], pbr_orm: ["pbr_orm", "orm"],
  pbr_emissive: ["pbr_emissive", "emissive"], weightmap_real: ["weightmap_real", "weightmap_tiles_real", "real"],
  weightmap_synth: ["weightmap_synth", "weightmap_tiles_synthesized", "synthesized"], clutter_batches: ["clutter_batches", "clutter_batches_generated"],
  clutter_cached: ["clutter_cached", "clutter_instances_cached"], clutter_drawn: ["clutter_drawn"],
  clutter_rej_tile_frustum: ["clutter_rej_tile_frustum", "tile_frustum"], clutter_rej_tile_dist: ["clutter_rej_tile_dist", "tile_dist"],
  clutter_rej_underwater: ["clutter_rej_underwater", "underwater"], clutter_rej_inst_dist: ["clutter_rej_inst_dist", "inst_dist"],
  clutter_rej_proj: ["clutter_rej_proj", "proj"], clutter_rej_frustum: ["clutter_rej_frustum", "frustum"],
  clutter_skip_zero_inst: ["clutter_skip_zero_inst", "zero_inst"], clouds_pass3b_active: ["clouds_pass3b_active", "pass3b_active"],
};
const COLD_FROM_LOG: Record<string, string[]> = {
  cold_upload_ms: ["cold_upload_ms"], meshes_extract_ms: ["meshes_extract_ms"],
  mats_extract_ms: ["mats_extract_ms"], meshes_upload_ms: ["meshes_upload_ms"],
  skel_ms: ["skel_ms"], landscape_extract_ms: ["landscape_extract_ms"],
  landscape_upload_ms: ["landscape_upload_ms"], snapshot_save_ms: ["snapshot_save_ms"],
  sync_threads: ["sync_threads"],
};

export function buildProgressRecord(opts: BuildProgressRecordOpts): ProgressRecord {
  const rec = emptyProgressRecord();
  const runDir = path.resolve(opts.runDir);
  const result = opts.result !== undefined ? opts.result : (readJsonSafe(path.join(runDir, "result.json")) as Record<string, unknown> | null);
  const audit = opts.parityAudit !== undefined ? opts.parityAudit : readJsonSafe(path.join(runDir, "parity-audit.json"));
  const lint = opts.parityLint !== undefined ? opts.parityLint
    : (isObj(result?.parityLint) ? result!.parityLint : readJsonSafe(path.join(runDir, "parity-lint.json")));
  const logText = opts.clientLogText ?? readTextSafe(path.join(runDir, "client.log"));
  const parsedLog = parseClientLog(logText);
  let windows: unknown[] = opts.windows ?? [];
  if (!windows.length) {
    const telText = readTextSafe(path.join(runDir, "asa_client_prof.jsonl"));
    windows = telText ? parseTelemetryJsonl(telText) : [];
  }
  if (!windows.length && Array.isArray(result?.matched)) windows = result!.matched as unknown[];
  const winObjs = windows.filter(isObj) as Record<string, unknown>[];
  const latestRust = latestWith(winObjs, rustOf);
  const latestCut = latestWith(winObjs, cutoverOf);
  // P1.6: GPU/pass/scene/VRAM telemetry comes from the active cutover
  // windows (`enabled && !stock_present`) when any exist — the trailing
  // post-toggle-off windows are all zeros; non-cutover modes fall back
  // to every window.
  const activeWinObjs = winObjs.filter(isActiveCutoverWindow);
  const telemetryWinObjs = activeWinObjs.length ? activeWinObjs : winObjs;
  const latestActiveRust = latestWith(telemetryWinObjs, rustOf);
  const latestActiveCut = latestWith(telemetryWinObjs, cutoverOf);
  const nowMs = opts.nowMs ?? Date.now();

  // Identity & provenance
  rec.run_number = opts.runNumber;
  rec.timestamp_iso = opts.timestampIso ?? new Date(nowMs).toISOString();
  const git = opts.git === undefined ? collectGitInfo(runDir) : opts.git;
  rec.git_sha = git?.sha ?? null; rec.git_branch = git?.branch ?? null; rec.git_dirty = git?.dirty ?? null;
  rec.run_dir = runDir;
  rec.mode = opts.mode ?? (typeof result?.mode === "string" ? result.mode : null);
  rec.seeded_save = opts.seededSave ?? null;
  rec.image_path = opts.imagePath ?? null;
  rec.vanilla_image_path = opts.vanillaImagePath ?? null;
  const snapPath = opts.snapshotPath ?? (typeof result?.snapshot === "string" ? result.snapshot : null);
  rec.snapshot_path = snapPath;
  rec.snapshot_size_mb = snapPath && existsSync(snapPath) ? statSync(snapPath).size / (1024 * 1024) : null;

  // Wall-clock phases (explicit values win over mark-derived durations)
  if (opts.phases) Object.assign(rec, phasesFromMarks(opts.phases, nowMs));
  if (opts.phaseValues) Object.assign(rec, opts.phaseValues);
  rec.telemetry_window_ms = rec.telemetry_window_ms ?? opts.telemetryWindowMs ?? null;
  rec.window_count = rec.window_count ?? (winObjs.length || null);
  const lat = opts.watcherLatencyMs ?? (Array.isArray(result?.watcherLatencyMs) ? (result!.watcherLatencyMs as number[]) : []);
  rec.watcher_latency_p50_ms = percentile(lat, 50);
  rec.watcher_latency_p95_ms = percentile(lat, 95);
  rec.watcher_latency_max_ms = maxOf(lat);

  // Cold first-sync: client.log kv + 2E[cold] upload, telemetry discovery/warmup
  rec.cold_upload_ms = parsedLog.coldUploadMs ?? parsedLog.kv.cold_upload_ms ?? null;
  for (const [field, keys] of Object.entries(COLD_FROM_LOG)) {
    if (field === "cold_upload_ms") continue;
    for (const k of keys) if (parsedLog.kv[k] !== undefined) { rec[field] = parsedLog.kv[k]!; break; }
  }
  rec.warmup_ms = num(latestRust?.warmup_ms);
  rec.discovery_frames = num(latestRust?.discovery_frames);
  rec.discovery_max_ms = num(latestRust?.discovery_max_ms);
  rec.discovery_cpu_ms = num(latestRust?.discovery_cpu_ms);

  // GPU & frames (active cutover windows; prefer Vulkan cutover timing
  // over the raw D3D12 window `gpu_ms`, which measures the stock presents)
  const gpuVals = vals(telemetryWinObjs, (w) => num(cutoverOf(w)?.gpu_ms) ?? num(w.gpu_ms));
  rec.gpu_ms_mean = mean(gpuVals);
  rec.gpu_ms_best = minPos(gpuVals);
  rec.gpu_ms_max = maxOf(gpuVals);
  rec.fps_implied = rec.gpu_ms_best && rec.gpu_ms_best > 0 ? 1000 / rec.gpu_ms_best : null;
  const passSrc = (isObj(latestActiveCut?.pass_gpu_ms) ? latestActiveCut!.pass_gpu_ms : null)
    ?? (isObj(latestActiveRust?.pass_gpu_ms) ? latestActiveRust!.pass_gpu_ms : null)
    ?? (isObj(latestRust?.pass_gpu_ms) ? latestRust!.pass_gpu_ms : null)
    ?? (isObj(latestCut?.pass_gpu_ms) ? latestCut!.pass_gpu_ms : null);
  rec.pass_shadow_ms = num(passSrc?.shadow_ms);
  rec.pass_opaque_ms = num(passSrc?.opaque_ms);
  rec.pass_sky_clouds_ms = num(passSrc?.sky_clouds_ms) ?? num(passSrc?.sky_ms);
  rec.pass_water_ms = num(passSrc?.water_ms);
  rec.pass_lighting_ms = num(passSrc?.lighting_ms);
  rec.pass_post_slate_ms = num(passSrc?.post_slate_ms);
  rec.cull_ms = lastOf(vals(telemetryWinObjs, (w) => num(cutoverOf(w)?.cull_ms) ?? num(rustOf(w)?.cull_ms)));
  rec.submit_ms = lastOf(vals(telemetryWinObjs, (w) => num(cutoverOf(w)?.submit_ms) ?? num(rustOf(w)?.submit_ms)));
  rec.extract_ms = lastOf(vals(telemetryWinObjs, (w) => num(rustOf(w)?.extract_ms)));
  rec.steady_frames = num(latestActiveRust?.steady_frames) ?? num(latestRust?.steady_frames);
  rec.cutover_frames = num(latestActiveCut?.cutover_frames) ?? num(latestCut?.cutover_frames);
  rec.fallback_events = num(latestActiveCut?.fallback_events) ?? num(latestCut?.fallback_events);
  rec.slate_redirect_hits = num(latestActiveCut?.slate_redirect_hits) ?? num(latestCut?.slate_redirect_hits);
  rec.total_presents = num(latestActiveCut?.total_presents) ?? num(latestCut?.total_presents);
  rec.stock_bypasses = num(latestActiveCut?.stock_bypasses) ?? num(latestCut?.stock_bypasses);
  rec.fps_off_mean = mean(vals(winObjs.filter((w) => rustOf(w)?.stage === "hot_toggle_off"), (w) => num(w.mean_fps)));
  rec.fps_on_mean = mean(vals(winObjs.filter((w) => ["cutover_active", "world_submitted"].includes(String(rustOf(w)?.stage))), (w) => num(w.mean_fps)));

  // Memory, VRAM & IO (peaks where a peak is the honest aggregate, else latest;
  // VRAM fields read from the active cutover windows, falling back to all)
  rec.vram_local_mb = maxOf(vals(telemetryWinObjs, (w) => num(w.vram_local_mb)))
    ?? maxOf(vals(winObjs, (w) => num(w.vram_local_mb)));
  rec.vram_budget_mb = lastOf(vals(telemetryWinObjs, (w) => num(w.vram_budget_mb)))
    ?? lastOf(vals(winObjs, (w) => num(w.vram_budget_mb)));
  rec.vram_spill_mb = maxOf(vals(telemetryWinObjs, (w) => num(w.vram_spill_mb)))
    ?? maxOf(vals(winObjs, (w) => num(w.vram_spill_mb)));
  rec.priv_mb = lastOf(vals(winObjs, (w) => num(w.priv_mb)));
  rec.ws_mb = lastOf(vals(winObjs, (w) => num(w.ws_mb)));
  rec.peak_ws_mb = maxOf(vals(winObjs, (w) => num(w.peak_ws_mb)));
  rec.cpu_pct = lastOf(vals(winObjs, (w) => num(w.cpu_pct)));
  rec.cpu_cores = lastOf(vals(winObjs, (w) => num(w.cpu_cores)));
  rec.vucas_reads = lastOf(vals(winObjs, (w) => num(w.vucas_reads)));
  rec.vucas_bytes = lastOf(vals(winObjs, (w) => num(w.vucas_bytes)));
  rec.vucas_p50_us = lastOf(vals(winObjs, (w) => num(w.vucas_p50_us)));
  rec.vucas_p95_us = lastOf(vals(winObjs, (w) => num(w.vucas_p95_us)));
  rec.vucas_errors = lastOf(vals(winObjs, (w) => num(w.vucas_errors)));

  // Scene & 8-pillar: active cutover rust telemetry first (never the zeroed
  // trailing rollback window), then any-window rust, 8-pillar log, audit
  for (const [field, keys] of Object.entries(SCENE_FROM_RUST)) {
    rec[field] = num(latestActiveRust?.[keys[0]!]) ?? findNum(latestActiveRust, keys)
      ?? num(latestRust?.[keys[0]!]) ?? findNum(latestRust, keys);
  }
  rec.draws = num(latestActiveRust?.draws)
    ?? lastOf(vals(telemetryWinObjs, (w) => num(rustOf(w)?.draws)))
    ?? num(latestRust?.draws) ?? lastOf(vals(winObjs, (w) => num(w.draws)));
  Object.assign(rec, parsedLog.eightPillar);
  for (const [field, keys] of Object.entries(SCENE_FROM_AUDIT)) {
    if (typeof rec[field] === "number") continue;
    const v = findNum(audit, keys);
    if (v !== null) rec[field] = v;
  }
  if (typeof rec.clouds_pass3b_active === "boolean") rec.clouds_pass3b_active = rec.clouds_pass3b_active ? 1 : 0;

  // Visual parity, pixel diff & camera (lint summary camelCase or report snake_case)
  const lintObj = isObj(lint) ? lint : null;
  const pd = isObj(lintObj?.pixelDiff) ? lintObj.pixelDiff : isObj(lintObj?.pixel_diff) ? lintObj.pixel_diff : null;
  const whole = isObj(pd?.whole_frame) ? pd.whole_frame : null;
  rec.delta_e_mean = num(whole?.delta_e_mean);
  rec.delta_e_p95 = num(whole?.delta_e_p95);
  rec.delta_e_max = num(whole?.delta_e_max);
  rec.ssim = num(whole?.ssim);
  rec.failing_tile_count = num(pd?.failing_tile_count);
  rec.lint_errors = num(lintObj?.errorCount) ?? num(lintObj?.error_count);
  rec.lint_warnings = num(lintObj?.warningCount) ?? num(lintObj?.warning_count);
  const pillars = (Array.isArray(lintObj?.pillarSummary) ? lintObj.pillarSummary
    : Array.isArray(lintObj?.pillar_summary) ? lintObj.pillar_summary : []) as Array<Record<string, unknown>>;
  for (let i = 0; i < 8; i++) {
    const p = pillars[i];
    if (!p) continue;
    rec[`pillar_${i + 1}_errors`] = num(p.errors);
    rec[`pillar_${i + 1}_warnings`] = num(p.warnings);
  }
  const drift = isObj(result?.cameraDrift) ? result.cameraDrift : null;
  rec.camera_pos_drift_cm = num(drift?.translationCm) ?? num(drift?.translation_cm);
  rec.camera_rot_drift_deg = num(drift?.rotationDeg) ?? num(drift?.rotation_deg);
  const settle = isObj(result?.cameraSettlement) ? result.cameraSettlement : null;
  rec.camera_settled_windows = num(settle?.stableWindows) ?? num(settle?.settledAtWindow);
  rec.camera_unsettled_skipped = num(settle?.unsettledSkipped);
  return rec;
}


export interface Regression {
  metric: string;
  baseline: "prev" | "best" | "prev+best";
  prev_value: number | null;
  best_value: number | null;
  current_value: number;
  delta: number;
  threshold: string;
}
export interface RegressionReport {
  passed: boolean;
  regressions: Regression[];
  prev: ProgressRecord | null;
  best: ProgressRecord | null;
}

/** Best-ever = lowest positive gpu_ms_best (fallback: lowest total_wall_ms), excluding the current run. */
export function bestProgressRecord(history: readonly ProgressRecord[], excludeRunNumber?: number): ProgressRecord | null {
  const pool = history.filter((r) => r.run_number !== excludeRunNumber);
  if (!pool.length) return null;
  const byGpu = pool.filter((r) => typeof r.gpu_ms_best === "number" && r.gpu_ms_best > 0)
    .sort((a, b) => (a.gpu_ms_best as number) - (b.gpu_ms_best as number));
  if (byGpu.length) return byGpu[0]!;
  const byWall = pool.filter((r) => typeof r.total_wall_ms === "number")
    .sort((a, b) => (a.total_wall_ms as number) - (b.total_wall_ms as number));
  return byWall[0] ?? pool[pool.length - 1]!;
}

type RuleKind = "ratio" | "abs" | "drop" | "gt";
const REGRESSION_RULES: Array<{ metric: string; kind: RuleKind; factor?: number; margin: number; label: string }> = [
  { metric: "total_wall_ms", kind: "ratio", factor: 1.15, margin: 5000, label: "> prev/best x1.15 (+5000ms)" },
  { metric: "cold_upload_ms", kind: "ratio", factor: 1.25, margin: 1000, label: "> prev/best x1.25 (+1000ms)" },
  { metric: "gpu_ms_best", kind: "ratio", factor: 1.15, margin: 0.8, label: "> prev/best x1.15 (+0.8ms)" },
  { metric: "vram_local_mb", kind: "abs", margin: 150, label: "> prev/best +150MB" },
  { metric: "ssim", kind: "drop", margin: 0.02, label: "< prev/best -0.02" },
  { metric: "delta_e_mean", kind: "abs", margin: 1.5, label: "> prev/best +1.5" },
  { metric: "nanite_fallbacks", kind: "gt", margin: 0, label: "> prev/best (any increase)" },
];

function ruleHit(rule: (typeof REGRESSION_RULES)[number], base: number, current: number): boolean {
  switch (rule.kind) {
    case "ratio": return base > 0 && current > base * rule.factor! && current > base + rule.margin;
    case "abs": return current > base + rule.margin;
    case "drop": return current < base - rule.margin;
    case "gt": return current > base;
  }
}

export function detectRegressions(current: ProgressRecord, history: readonly ProgressRecord[]): RegressionReport {
  const prior = history.filter((r) => r.run_number !== current.run_number);
  const prev = prior.length ? prior[prior.length - 1]! : null;
  const best = bestProgressRecord(history, current.run_number);
  const regressions: Regression[] = [];
  for (const rule of REGRESSION_RULES) {
    const cur = num(current[rule.metric]);
    if (cur === null) continue;
    const prevV = prev ? num(prev[rule.metric]) : null;
    const bestV = best ? num(best[rule.metric]) : null;
    const hitPrev = prevV !== null && ruleHit(rule, prevV, cur);
    const hitBest = bestV !== null && best !== prev && ruleHit(rule, bestV, cur);
    if (!hitPrev && !hitBest) continue;
    const base = hitPrev ? prevV! : bestV!;
    regressions.push({
      metric: rule.metric,
      baseline: hitPrev && hitBest ? "prev+best" : hitPrev ? "prev" : "best",
      prev_value: prevV, best_value: bestV, current_value: cur,
      delta: cur - base, threshold: rule.label,
    });
  }
  // Clutter collapse is judged against the immediately previous run only.
  const curClutter = num(current.clutter_drawn);
  const prevClutter = prev ? num(prev.clutter_drawn) : null;
  if (curClutter !== null && prevClutter !== null && prevClutter > 0 && curClutter < prevClutter * 0.5) {
    regressions.push({
      metric: "clutter_drawn", baseline: "prev", prev_value: prevClutter,
      best_value: best ? num(best.clutter_drawn) : null, current_value: curClutter,
      delta: curClutter - prevClutter, threshold: "< prev x0.5",
    });
  }
  return { passed: regressions.length === 0, regressions, prev, best };
}

function fmt(v: ProgressScalar): string {
  if (v === null || v === undefined) return "-";
  if (typeof v === "number") return Number.isInteger(v) ? String(v) : v.toFixed(3).replace(/\.?0+$/, "");
  return String(v);
}

export function formatProgressReport(
  result: ArchiveResult,
): string {
  const r = result.record;
  const lines: string[] = [
    `[progress] archived ${result.imagePath}${result.vanillaImagePath ? ` (+ vanilla ${result.vanillaImagePath})` : ""}`,
    `[progress] ledger ${result.ledgerPath} (record ${result.jsonPath})`,
    `[progress] ${r.data_point_count ?? countDataPoints(r)} data points | wall total=${fmt(r.total_wall_ms)}ms clone=${fmt(r.clone_install_ms)}ms boot=${fmt(r.boot_to_first_win_ms)}ms spawn=${fmt(r.menu_to_spawn_ms)}ms settle=${fmt(r.settlement_ms)}ms | cold upload=${fmt(r.cold_upload_ms)}ms warmup=${fmt(r.warmup_ms)}ms discovery=${fmt(r.discovery_frames)}f/${fmt(r.discovery_max_ms)}ms`,
    `[progress] gpu mean=${fmt(r.gpu_ms_mean)}ms best=${fmt(r.gpu_ms_best)}ms max=${fmt(r.gpu_ms_max)}ms fps~${fmt(r.fps_implied)} passes[shadow=${fmt(r.pass_shadow_ms)} opaque=${fmt(r.pass_opaque_ms)} sky=${fmt(r.pass_sky_clouds_ms)} water=${fmt(r.pass_water_ms)} light=${fmt(r.pass_lighting_ms)} post=${fmt(r.pass_post_slate_ms)}] cull=${fmt(r.cull_ms)}ms submit=${fmt(r.submit_ms)}ms cutover_frames=${fmt(r.cutover_frames)} fallbacks=${fmt(r.fallback_events)}`,
    `[progress] mem vram=${fmt(r.vram_local_mb)}MB/${fmt(r.vram_budget_mb)}MB spill=${fmt(r.vram_spill_mb)}MB priv=${fmt(r.priv_mb)}MB ws=${fmt(r.ws_mb)}MB peak=${fmt(r.peak_ws_mb)}MB cpu=${fmt(r.cpu_pct)}%/${fmt(r.cpu_cores)}cores vucas reads=${fmt(r.vucas_reads)} bytes=${fmt(r.vucas_bytes)} p95=${fmt(r.vucas_p95_us)}us err=${fmt(r.vucas_errors)}`,
    `[progress] scene static=${fmt(r.static_count)} ism=${fmt(r.ism_count)}(${fmt(r.ism_instances)}) skeletal=${fmt(r.skeletal_count)} lights=${fmt(r.lights_count)} landscapes=${fmt(r.drawn_landscapes)}/${fmt(r.landscapes_count)} draws=${fmt(r.draws)} cached=${fmt(r.cached_meshes)}m/${fmt(r.cached_textures)}t nanite tris=${fmt(r.nanite_tris)} fallbacks=${fmt(r.nanite_fallbacks)} clutter drawn=${fmt(r.clutter_drawn)}/${fmt(r.clutter_cached)} clouds3b=${fmt(r.clouds_pass3b_active)}`,
    `[progress] parity dE mean=${fmt(r.delta_e_mean)} p95=${fmt(r.delta_e_p95)} max=${fmt(r.delta_e_max)} SSIM=${fmt(r.ssim)} failing_tiles=${fmt(r.failing_tile_count)} lint E/W=${fmt(r.lint_errors)}/${fmt(r.lint_warnings)} camera drift=${fmt(r.camera_pos_drift_cm)}cm/${fmt(r.camera_rot_drift_deg)}deg git=${fmt(r.git_sha)}`,
  ];
  const det = result.detection;
  if (det.passed) {
    lines.push(`REGRESSION CHECK: PASS (0 regressions vs prev #${det.prev?.run_number ?? "-"} & best #${det.best?.run_number ?? "-"})`);
  } else {
    lines.push(`REGRESSION DETECTED (${det.regressions.length} regression(s) vs prev #${det.prev?.run_number ?? "-"} / best #${det.best?.run_number ?? "-"}):`);
    for (const reg of det.regressions) {
      lines.push(`  ${reg.metric} [${reg.baseline}] prev=${fmt(reg.prev_value)} best=${fmt(reg.best_value)} current=${fmt(reg.current_value)} delta=${reg.delta >= 0 ? "+" : ""}${fmt(reg.delta)} (threshold ${reg.threshold})`);
    }
  }
  return lines.join("\n");
}

export interface ArchiveResult {
  record: ProgressRecord;
  detection: RegressionReport;
  imagePath: string;
  vanillaImagePath: string | null;
  jsonPath: string;
  ledgerPath: string;
}

const ON_IMAGE_CANDIDATES = ["renderer-cutover-on.png", "renderer-on.png", "real-shader-cutover.png"] as const;
const VANILLA_IMAGE_CANDIDATES = ["renderer-off.png", "real-shader-native.png"] as const;

function firstExisting(runDir: string, names: readonly string[]): string | null {
  for (const n of names) {
    const p = path.join(runDir, n);
    if (existsSync(p)) return p;
  }
  return null;
}

function archiveOne(progressDir: string, runDir: string, opts: BuildProgressRecordOpts): ArchiveResult | null {
  const onSrc = firstExisting(runDir, ON_IMAGE_CANDIDATES);
  if (!onSrc) return null;
  mkdirSync(progressDir, { recursive: true });
  const n = nextRunNumber(progressDir);
  const imagePath = path.join(progressDir, formatTestImageName(n));
  copyFileSync(onSrc, imagePath);
  const vanillaSrc = firstExisting(runDir, VANILLA_IMAGE_CANDIDATES);
  const vanillaImagePath = vanillaSrc ? path.join(progressDir, formatVanillaImageName(n)) : null;
  if (vanillaSrc && vanillaImagePath) copyFileSync(vanillaSrc, vanillaImagePath);
  const record = buildProgressRecord({ ...opts, runDir, runNumber: n, imagePath, vanillaImagePath });
  const detection = detectRegressions(record, readProgressHistory(progressDir));
  record.regression_count = detection.regressions.length;
  record.prev_run_number = detection.prev?.run_number ?? null;
  record.best_run_number = detection.best?.run_number ?? null;
  record.data_point_count = countDataPoints(record);
  const jsonPath = path.join(progressDir, formatTestImageJsonName(n));
  writeFileSync(jsonPath, `${JSON.stringify(record, null, 2)}\n`, "utf8");
  const ledgerPath = progressLedgerPath(progressDir);
  appendFileSync(ledgerPath, `${JSON.stringify(record)}\n`, "utf8");
  return { record, detection, imagePath, vanillaImagePath, jsonPath, ledgerPath };
}

export interface BackfillOpts {
  progressDir: string;
  /** Root holding island-* run dirs (default: <repo>/.runs/renderer). */
  runsRoot?: string;
  excludeRunDir?: string | null;
}

/**
 * One-time historical backfill: archives every completed island-* run under
 * runsRoot (oldest first, skipping excludeRunDir and runs already in the
 * ledger) as test-image-001..00K so the live run continues at K+1.
 */
export function backfillHistoricalRuns(opts: BackfillOpts): ArchiveResult[] {
  const runsRoot = opts.runsRoot ?? path.join(REPO_ROOT, ".runs", "renderer");
  if (!existsSync(runsRoot)) return [];
  const exclude = opts.excludeRunDir ? path.resolve(opts.excludeRunDir) : null;
  const known = new Set(readProgressHistory(opts.progressDir).map((r) => (r.run_dir ? path.resolve(r.run_dir) : "")));
  const dirs = readdirSync(runsRoot, { withFileTypes: true })
    .filter((e) => e.isDirectory() && e.name.startsWith("island-"))
    .map((e) => path.join(runsRoot, e.name))
    .filter((d) => path.resolve(d) !== exclude && !known.has(path.resolve(d)))
    .sort((a, b) => {
      const ta = statSync(a).mtimeMs, tb = statSync(b).mtimeMs;
      return ta - tb || a.localeCompare(b);
    });
  const out: ArchiveResult[] = [];
  for (const dir of dirs) {
    const mtime = statSync(dir).mtime;
    const archived = archiveOne(opts.progressDir, dir, {
      runDir: dir, runNumber: 0, timestampIso: mtime.toISOString(), git: null,
    });
    if (archived) out.push(archived);
  }
  return out;
}

export interface RecordProgressSnapshotOpts extends Omit<BuildProgressRecordOpts, "runDir" | "runNumber" | "imagePath" | "vanillaImagePath"> {
  progressDir?: string;
  runDir: string;
  /** Root scanned for one-time backfill when the ledger is empty (default <repo>/.runs/renderer; null disables). */
  backfillRunsRoot?: string | null;
  env?: Record<string, string | undefined>;
}

export interface ProgressSnapshotResult extends ArchiveResult { report: string }

/**
 * Archives the just-finished run: backfills history first when the ledger is
 * empty, copies screenshots to the next durable test-image-<NNN> name, writes
 * the JSON record + ledger line, and returns the regression report to print.
 * Returns null when the run dir has no cutover/on screenshot to archive.
 */
export function recordProgressSnapshot(opts: RecordProgressSnapshotOpts): ProgressSnapshotResult | null {
  const progressDir = resolveProgressDir(opts.progressDir, opts.env);
  mkdirSync(progressDir, { recursive: true });
  if (readProgressHistory(progressDir).length === 0 && opts.backfillRunsRoot !== null) {
    backfillHistoricalRuns({
      progressDir,
      runsRoot: opts.backfillRunsRoot ?? undefined,
      excludeRunDir: opts.runDir,
    });
  }
  const archived = archiveOne(progressDir, opts.runDir, { ...opts, runDir: opts.runDir, runNumber: 0 });
  if (!archived) return null;
  return { ...archived, report: formatProgressReport(archived) };
}

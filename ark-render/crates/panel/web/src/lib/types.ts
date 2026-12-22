import type { FoodEffectivenessEntry } from "../../../../../../tools/sim/taming-core";

export interface Me {
  role: RoleName;
  /** Settings, restarts, mods, bans and backups on the ARK cluster. */
  manage: boolean;
  /** Owner of every server. */
  own: boolean;
  grants?: Array<{ server?: string; role: RoleName }>;
  /** False for someone given only other servers. */
  ark?: boolean;
  name: string;
  email?: string | null;
  picture?: string | null;
  owner: boolean;
  console: boolean;
}

export interface PlayerInfo {
  name: string;
  id: string;
}

export interface MapStats {
  cpu_percent: number;
  ram_mb: number;
  uptime_s: number;
}

export interface MapStatus {
  map: string;
  title: string;
  custom: boolean;
  state: "online" | "starting" | "stopped";
  address: string;
  query_address?: string;
  game_address?: string;
  steam: string;
  players: PlayerInfo[];
  stats?: MapStats | null;
}

export interface JobInfo {
  id: number;
  name: string;
  by: string;
  map?: string | null;
  running: boolean;
  ok: boolean;
  log: string[];
}

export interface StatusResp {
  me: Me;
  installed: boolean;
  join: {
    name: string;
    password: string;
    password_set?: boolean;
  };
  maps: MapStatus[];
  jobs: JobInfo[];
}

export interface CatalogRange {
  min: number;
  max: number;
  sensible_min: number;
  sensible_max: number;
  stop_mattering_at?: number;
  stop_mattering_note?: string;
}

export interface CatalogItem {
  file: string;
  section: string;
  name: string;
  kind: "number" | "int" | "bool" | "text" | "lines" | "struct";
  default: string;
  topic: string;
  apply_mode: "live" | "dino_wipe" | "restart";
  inverse?: boolean;
  verified?: boolean;
  summary?: string;
  source?: string;
  direction?: string;
  more_label?: string;
  less_label?: string;
  units?: string;
  range?: CatalogRange;
  interactions?: string[];
  visual_group?: string;
  live_note?: string;
}

export interface SettingsHistoryChange {
  key: string;
  name: string;
  scope: string;
  from: string;
  to: string;
}

export interface SettingsHistoryEntry {
  id: string;
  ts: number;
  who: string;
  scope: string;
  maps: string[];
  changes: SettingsHistoryChange[];
  note: string;
  undone_at?: number | null;
  undone_by?: string | null;
}

export interface ProposedSettingChange {
  key: string;
  name: string;
  from: string;
  to: string;
  default: string;
  apply_mode: "live" | "dino_wipe" | "restart";
  verified: boolean;
  visual_group: string;
  reason: string;
}

export interface SettingsProposalResp {
  ok: boolean;
  ai_available: boolean;
  kind: "propose" | "answer" | "refuse" | "unavailable" | "quota";
  reply: string;
  changes: ProposedSettingChange[];
  notes: string[];
  remaining_today: number;
  daily_limit: number;
}

export interface BaseFootprint {
  map: string;
  label: string;
  structures: Array<{ x: number; y: number; isCore: boolean }>;
  nodes: Array<{ x: number; y: number; kind: "tree" | "rock" | "metal" | "bush" }>;
}

export interface CustomMap {
  map: string;
  title: string;
  mod_id: string;
}

export interface Template {
  id: string;
  name: string;
  note: string;
  settings: Record<string, string>;
}

export interface OfficialMap {
  map: string;
  title: string;
  installed: boolean;
  on: boolean;
}

export interface SettingsResp {
  game: {
    session_name: string;
    server_password: string;
    admin_password: string | null;
    max_players: number;
    port: number;
    query_port: number;
    rcon_port: number;
    low_tick_when_empty: boolean;
    tick_rate: number;
    extra_args: string | null;
  };
  friends_can_use_console: boolean;
  google_enabled: boolean;
  allow_password_login: boolean;
  owner_emails: string[] | null;
  friend_emails: string[] | null;
  templates: Template[];
  official_maps: OfficialMap[];
  custom_maps: CustomMap[];
  mods: string[];
  hide_vanilla_reusable_engrams?: boolean;
  admins: string[];
  settings: Record<string, string>;
  map_settings: Record<string, Record<string, string>>;
  extra_ini: Record<string, string> | null;
  catalog: CatalogItem[];
}

export interface ClientPayloadInfo {
  version: number;
  sha256: string;
  size_mb: number;
  built_at: number;
  note: string;
}

export interface ClientPlayerVersion {
  player: string;
  machine: string;
  loader_version: number;
  payload_version: number;
  event: string;
  detail: string;
  updated_at: string;
  online_map?: string;
}

export interface ClientInfo {
  available: boolean;
  loader_version?: number;
  size_mb?: number;
  sha256?: string;
  payload?: ClientPayloadInfo | null;
  players?: ClientPlayerVersion[];
}

export interface LiveApplyReport {
  maps: Array<{
    map: string;
    title: string;
    live_applied: number;
    dynamic_config_ok: boolean;
    hot_reload_active: boolean;
  }>;
  restart_reasons: string[];
  difficulty_changed: boolean;
}

export interface WorkshopItem {
  id: string;
  found: boolean;
  title?: string;
  preview?: string;
  size_mb?: number;
  subscribers?: number;
  app?: string | number;
  updated?: number;
}

export interface LiveModReceipt {
  phase: string;
  why?: string;
  mods: string[];
  wanted: string[];
  freeze_ms: number | null;
  players: Array<{ name: string; status: string }>;
}

/** `/api/mods/status`: the server's side of every mod in the settings. */
export interface ModsStatus {
  mods: Array<{ id: string; server_copy: number | null; updated: number | null }>;
  maps: Array<{
    map: string;
    title: string;
    running: boolean;
    started: number | null;
    loaded: string[];
    wanted: string[];
    restart: string | null;
    live?: LiveModReceipt | null;
  }>;
}

export interface BackupItem {
  name: string;
  size_mb: number;
}

export interface LiveChangeEntry {
  ts: string;
  ts_unix: number;
  who: string;
  map: string;
  kind: string;
  what: string;
  hash: string;
  result: string;
  detail: string;
}

export interface GateBlockedEntry {
  kind: string;
  hash: string;
  map: string;
  reason: string;
  blocked_at: number;
  crash_uptime_s: number;
}

export interface GateStatusResp {
  passes: Array<{ kind: string; map: string; hash: string; testmap: string; passed_at: number; by: string; detail: string }>;
  blocked: GateBlockedEntry[];
  live_changes: LiveChangeEntry[];
  alerts: Array<{ map: string; title: string; refusal?: { kind?: string; hash?: string; reason?: string } | null; last_rollback?: { what?: string; reason?: string; blocked_hash?: string } | null; crash_breaker?: { reason?: string } | null }>;
  web_release?: { current?: { sha?: string; subject?: string } | null; previous?: { sha?: string; subject?: string } | null; prev_available?: boolean };
}

export interface ArkfixLoadedReceipt {
  sha256: string;
  gen: number;
  pid?: number;
  ok: boolean;
  hooks?: number;
  taps?: number;
  hot_swap?: boolean;
  hot_swapped?: boolean;
  swap_ms?: number;
  ticks?: number;
  at?: number;
  error?: string;
}

export interface LivemodsLoadedReceipt {
  sha256: string;
  gen: number;
  pid?: number;
  ok: boolean;
  load_ms?: number;
  ticks?: number;
  at?: number;
  error?: string;
}

export interface KnownGoodSummary {
  arkfix_hash: string;
  livemods_hash: string;
  captured_at: number;
}

export interface PendingChangeSummary {
  kind: string;
  what: string;
  hash: string;
  ts: number;
  hot_swapped: boolean;
}

export interface MapRuntimeStatus {
  arkfix?: ArkfixLoadedReceipt | null;
  livemods?: LivemodsLoadedReceipt | null;
  known_good?: KnownGoodSummary | null;
  pending?: PendingChangeSummary | null;
}

export interface LogsResp {
  /** Oldest first; each line is `YYYYMMDD-HHMMSS` (UTC), name, role, action, tab-separated. */
  activity: string[];
  live_changes?: LiveChangeEntry[];
  server: Array<{ map: string; lines: string[] }>;
}

export interface CreatureTamingData {
  eatIntervalSec: number;
  tameIneffectivenessByAffinity: number;
  baseFoodConsumptionRate: number;
  proneFoodMult: number;
  baseMaxFood: number;
  baseMaxTorpor: number;
  torporPerWildLevelFrac: number;
  torporBaseRecovery: number;
  koTorporRecoveryMult: number;
  foods: FoodEffectivenessEntry[];
  extraFoods?: FoodEffectivenessEntry[];
}

export interface CreatureSpec {
  name: string;
  blueprintPath: string;
  icon: string;
  diet: "carnivore" | "herbivore" | "other";
  flyer: boolean;
  hp: number;
  hpWild: number;
  torpor: number;
  torporWild: number;
  weight: number;
  headMult: number;
  violent: boolean;
  passive: boolean;
  aff0: number;
  affPL: number;
  foodPS: number;
  torporPS: number;
  hatchMin: number;
  matureMin: number;
  matingMin: number;
  taming: CreatureTamingData;
  handFields: string[];
}

export interface AuthInfo {
  cluster: string;
  google: boolean;
  password: boolean;
  signups?: boolean;
  test_signup?: boolean;
}

export interface HubNodeSummary {
  id: number;
  name: string;
  fqdn: string;
  sftp_port: number;
  memory_mb: number;
  disk_mb: number;
  free_ports: number[];
}

export interface HubServerSummary {
  internal_id: number;
  identifier: string;
  uuid: string;
  name: string;
  description: string;
  egg_name: string;
  address: string;
  port: number;
  state: string;
  is_installing: boolean;
  cpu_pct: number;
  ram_bytes: number;
  ram_limit_mb: number;
  disk_bytes: number;
  disk_limit_mb: number;
  uptime_ms: number;
  sftp_host: string;
  sftp_port: number;
}

export interface HubOverviewResp {
  enabled: boolean;
  error?: string;
  node: HubNodeSummary | null;
  servers: HubServerSummary[];
}

export interface HubEggVariable {
  name: string;
  description: string;
  env_variable: string;
  default_value: string;
  user_editable: boolean;
  rules: string;
}

export interface HubEgg {
  id: number;
  uuid: string;
  name: string;
  description: string;
  author: string;
  docker_image: string;
  docker_images: Array<[string, string]>;
  startup: string;
  default_port: number;
  suggested_memory_mb: number;
  play_slug: string;
  play_domain: string;
  variables: HubEggVariable[];
}

export interface EggCatalogItem {
  nest: string;
  name: string;
  download_url: string;
}

export interface HubServerVariable {
  name: string;
  description: string;
  env_variable: string;
  default_value: string;
  server_value: string | null;
  is_editable: boolean;
  rules: string;
}

export interface HubServerBackup {
  uuid: string;
  name: string;
  bytes: number;
  is_successful: boolean;
  completed_at: string | null;
  created_at: string;
}

export interface HubServerDetail {
  identifier: string;
  uuid: string;
  internal_id: number;
  name: string;
  description: string;
  is_installing: boolean;
  address: string;
  port: number;
  sftp: { ip: string; port: number };
  limits: { memory: number; swap: number; disk: number; io: number; cpu: number };
  state: string;
  resources?: {
    memory_bytes?: number;
    cpu_absolute?: number;
    disk_bytes?: number;
    uptime?: number;
  };
  variables: HubServerVariable[];
  backups: HubServerBackup[];
}

export interface HubFileEntry {
  name: string;
  mode: string;
  size: number;
  is_file: boolean;
  is_symlink: boolean;
  mimetype: string;
  modified_at: string;
}

export interface ArkWhitelistEntry {
  steam_id: string;
  name: string;
}

export interface FriendEntry {
  steam_id: string;
  name: string;
  status: "allowed" | "removed";
  added_at: number;
  added_by: string;
  added_map?: string | null;
  last_played_at?: number | null;
  last_map?: string | null;
  removed_at?: number | null;
  removed_by?: string | null;
}

export interface FriendsResp {
  ok: boolean;
  entries: FriendEntry[];
  allowed_count: number;
  removed_count: number;
  damaged: boolean;
  damaged_error?: string | null;
  server_password_set: boolean;
  server_password: string;
  online_players: Array<{ name: string; id: string; map: string }>;
}

export interface HubWhitelistResp {
  owner: boolean;
  google_enabled: boolean;
  allow_password_login: boolean;
  owner_emails: string[] | null;
  friend_emails: string[] | null;
  ark: {
    enabled: boolean;
    entries: ArkWhitelistEntry[];
    admins: string[];
    online_players: Array<{ name: string; id: string; map: string }>;
  };
}

export interface GameWhitelistResp {
  kind: "minecraft" | "valheim" | "factorio" | "generic";
  label: string;
  placeholder: string;
  enabled: boolean;
  entries: Array<{ id: string; name: string; meta?: string }>;
  note: string;
}

export interface DinoSpeciesRow {
  species: string;
  class_name: string;
  count: number;
  avg_level: number;
  min_level: number;
  max_level: number;
  level_120_plus: number;
  aggressive: number;
  aggressive_pct: number;
  carnivore: number;
  attack_on_sight: number;
}

export interface DinoZoneRow {
  name: string;
  container: string;
  enabled: boolean;
  current: number;
  current_weight: number;
  live_dinos: number;
  desired: number;
  min_desired: number;
  max_npc: number;
  fill_pct: number;
  below_normal: boolean;
  spawns_5m: number;
  deaths_5m: number;
  spawns_10m: number;
  deaths_10m: number;
  num_spawned_total: number;
  num_spawn_failures: number;
  last_increase_ago_s: number | null;
  last_decrease_ago_s: number | null;
}

export interface DinoCensusResp {
  map: string;
  title: string;
  stale?: boolean;
  generated_at: number;
  tracking_since: number;
  tracking_s: number;
  scan_ms: number;
  total_actors: number;
  total_wild: number;
  total_tamed: number;
  species_count: number;
  avg_level: number;
  min_level: number;
  max_level: number;
  level_120_plus: number;
  aggressive_count: number;
  aggressive_pct: number;
  carnivore_count: number;
  carnivore_pct: number;
  attack_on_sight_count: number;
  zones_total: number;
  zones_enabled: number;
  zones_below_normal: number;
  spawns_5m: number;
  deaths_5m: number;
  spawns_10m: number;
  deaths_10m: number;
  species: DinoSpeciesRow[];
  zones: DinoZoneRow[];
}

export interface ServerTickStats {
  target_hz: number;
  tick_hz: number;
  sample_count: number;
  mean_ms: number;
  p50_ms: number;
  p95_ms: number;
  p99_ms: number;
  p99_9_ms: number;
  max_ms: number;
  over_8_33ms: number;
  over_16_67ms: number;
  over_33_33ms: number;
  hitches_50ms: number;
  hitches_100ms: number;
  hitches_250ms: number;
  hitches_500ms: number;
  world_clock_rate: number | null;
  uptime_s: number;
}

export interface ServerWorldStats {
  online_players: number;
  capable_players: number;
  wild_dinos: number | null;
  tamed_dinos: number | null;
  total_actors: number | null;
  uobject_count: number | null;
  open_beds: number | null;
  active_mods: number;
}

export interface ServerCombatStats {
  shots_judged: number;
  client_assisted_hits: number;
  server_counted_hits: number;
  redirected_hits: number;
  instant_settles: number;
  multi_arrow_waits: number;
  broken_arrow_fallbacks: number;
  rejected_hits: number;
  reload_lock_resyncs: number;
  weapon_fire_dropped: number;
  weapon_reload_dropped: number;
  netrate_synced_targets: number;
  netrate_animated_targets: number;
  netrate_tick_ms: number;
}

export interface ServerProcessStats {
  pid: number;
  rss_mb: number;
  pss_mb: number | null;
  private_dirty_mb: number | null;
  shared_clean_mb: number | null;
  swap_mb: number;
  zswap_stored_mb: number | null;
  zswap_pool_mb: number | null;
  zswap_ratio: number | null;
  major_faults_per_sec: number;
  minor_faults_per_sec: number;
  voluntary_ctx_switches_per_sec: number;
  involuntary_ctx_switches_per_sec: number;
  threads: number;
  cpu_user_pct: number;
  cpu_sys_pct: number;
  cpu_total_pct: number;
  disk_read_bps: number;
  disk_write_bps: number;
  save_size_mb: number | null;
  last_autosave_freeze_ms: number | null;
  last_autosave_wall_ms: number | null;
  last_autosave_ok: boolean | null;
}

export interface ServerTelemetryFrame {
  schema_version: number;
  timestamp_ms: number;
  map: string;
  hires: boolean;
  cadence_s: number;
  tick: ServerTickStats;
  world: ServerWorldStats;
  combat: ServerCombatStats;
  process: ServerProcessStats;
  telemetry_us_per_min: number;
  telemetry_overhead_pct: number;
}

export interface TelemetryHistoryPoint {
  timestamp_ms: number;
  tick_hz: number;
  target_hz: number;
  mean_ms: number;
  p50_ms: number;
  p95_ms: number;
  p99_ms: number;
  max_ms: number;
  hitches_50ms: number;
  online_players: number;
  rss_mb: number;
  cpu_total_pct: number;
}

export interface HostZswapInfo {
  enabled: boolean | null;
  compressor: string | null;
  zpool: string | null;
  max_pool_percent: number | null;
  stored_mb: number | null;
  pool_mb: number | null;
  ratio: number | null;
}

export interface TelemetryMapEntry {
  map: string;
  title: string;
  running: boolean;
  state: string;
  age_s: number | null;
  latest: ServerTelemetryFrame | null;
  history: TelemetryHistoryPoint[];
  legacy_tick: {
    tick_hz?: number;
    mean_ms?: number;
    p95_ms?: number;
    max_ms?: number;
    hitches?: number;
  } | null;
}

export interface ClusterTelemetryResp {
  generated_at_ms: number;
  utc_day: string;
  host: {
    loadavg: string;
    mem_total_mb: number;
    mem_avail_mb: number;
    mem_used_mb: number;
    swap_used_mb: number;
    disk_free_gb: number | null;
    disk_total_gb: number | null;
    zswap: HostZswapInfo;
  };
  maps: TelemetryMapEntry[];
}

export type HumanOutcomeId =
  | "player_capacity"
  | "hosting_economics"
  | "client_smoothness"
  | "combat_fairness"
  | "day30_longevity"
  | "time_to_fun";

export type PillarId =
  | "server_sim"
  | "capacity"
  | "memory_storage"
  | "network_combat"
  | "client_gpu_cpu"
  | "player_journey"
  | "ops_reliability";

export interface CatalogMetricEntry {
  key: string;
  label: string;
  pillar: PillarId;
  pillar_label: string;
  outcome: HumanOutcomeId;
  outcome_label: string;
  direction: "higher_better" | "lower_better" | "target_parity";
  unit: string;
  unit_suffix: string;
  why_it_matters: string;
  status: "live_server" | "live_client" | "benchmark" | "planned";
  live_now: boolean;
}

export interface MetricsCatalogResp {
  total_metrics: number;
  live_now_count: number;
  counts: {
    live_server: number;
    live_client: number;
    benchmark: number;
    planned: number;
  };
  outcomes: Array<{
    id: HumanOutcomeId;
    label: string;
    question: string;
    metric_count: number;
    live_count: number;
    metrics: CatalogMetricEntry[];
  }>;
  pillars: Array<{
    id: PillarId;
    label: string;
    metric_count: number;
    live_count: number;
  }>;
}

export interface ScalingPoint {
  player_count: number;
  variant: "stock" | "ours";
  achieved_hz: number;
  tick_mean_ms: number;
  tick_p99_ms: number;
  rss_mb: number;
  net_kbps_per_player: number;
  cpu_pct: number;
}

export interface CompareMetricRow {
  scenario: string;
  map: string;
  player_count: number;
  metric: string;
  label: string;
  pillar: PillarId;
  outcome: HumanOutcomeId;
  direction: "higher_better" | "lower_better" | "target_parity";
  unit: string;
  unit_suffix: string;
  stock: number;
  ours: number;
  delta: number;
  pct_change: number | null;
  gain_factor: number | null;
  status: "improved" | "neutral" | "regressed";
  summary: string;
}

export interface ClientMatrixRun {
  id: string;
  variant: "stock" | "ours";
  renderer: "d3d11" | "vulkan" | "headless" | "server";
  gpu: string | null;
  resolution: string | null;
  quality: string | null;
  map: string;
  scenario: string;
  avg_fps: number | null;
  one_pct_low_fps: number | null;
  point_one_pct_low_fps: number | null;
  gt_ms: number | null;
  rt_ms: number | null;
  gpu_ms: number | null;
  vram_used_mb: number | null;
  draw_calls: number | null;
  merge_ratio: number | null;
}

export interface MetricsCompareResp {
  source: "store" | "verified_baseline";
  store: {
    store_dir: string;
    total_runs: number;
    stock_runs: number;
    ours_runs: number;
    server_frames: number;
    client_frames: number;
    maps: string[];
    scenarios: string[];
    latest_run_ms: number | null;
  };
  scaling: {
    scenario: string;
    source: "store" | "verified_baseline";
    ladder_targets: number[];
    stock: ScalingPoint[];
    ours: ScalingPoint[];
    cliffs: {
      stock: { hz30: number | null; hz60: number | null; hz120: number | null };
      ours: { hz30: number | null; hz60: number | null; hz120: number | null };
    };
  };
  by_outcome: Record<HumanOutcomeId, CompareMetricRow[]>;
  client_matrix: ClientMatrixRun[];
  runs_count: number;
}

export type RoleName = "Owner" | "Manager" | "Helper";

export interface Person {
  id: string;
  name: string;
  grants: Array<{ server?: string; role: RoleName }>;
  you: boolean;
  email?: string | null;
  invite_pending?: boolean;
  added_by?: string;
}

export interface PeopleResp {
  people: Person[];
  can_change: boolean;
}

export interface MeResp {
  name: string;
  role: RoleName;
  grants: Person["grants"];
  own: boolean;
  ark: boolean;
}

export interface Me {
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
  };
  maps: MapStatus[];
  jobs: JobInfo[];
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

export interface CreatureSpec {
  name: string;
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
}

export interface AuthInfo {
  cluster: string;
  google: boolean;
  password: boolean;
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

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
  map_mods: Record<string, string[]>;
  admins: string[];
  settings: Record<string, string>;
  map_settings: Record<string, Record<string, string>>;
  extra_ini: Record<string, string> | null;
  catalog: CatalogItem[];
}

export interface ClientInfo {
  available: boolean;
  size_mb?: number;
  sha256?: string;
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
}

export interface BackupItem {
  name: string;
  size_mb: number;
}

export interface LogsResp {
  /** Oldest first; each line is `YYYYMMDD-HHMMSS` (UTC), name, role, action, tab-separated. */
  activity: string[];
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

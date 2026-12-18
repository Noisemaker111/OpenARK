//! CLI and UE 4.5 / ARK dedicated server launch URL parser.
//!
//! Accepts both standard `ShooterGameServer` launch strings:
//! `TheIsland?listen?SessionName=MyServer?Port=7777?QueryPort=27015?RCONEnabled=True?RCONPort=32330?MaxPlayers=70?AltSaveDirectoryName=SavedArks -ActiveMods=731604991,2016338122 -NoBattlEye`
//! and standalone native server flags (`--content-dir`, `--save-file`, `--config-dir`,
//! `--diag-out`, `--max-ticks`, `--tick-hz`, `--save-out`, `--no-physics-submaps`,
//! `--smoke-client`, `--no-sleep`).

use std::collections::BTreeMap;
use std::path::PathBuf;

/// Fully parsed server launch configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchConfig {
    /// UE4 map name (e.g. `"TheIsland"`, `"Gen2"`, `"Ragnarok"`).
    pub map_name: String,
    /// True if `?listen` was present in the URL (default true for dedicated servers).
    pub listen: bool,
    /// Local bind IP address (default `"0.0.0.0"` or `"127.0.0.1"` via `--bind`).
    pub bind_ip: String,
    /// UDP game port (`-Port=` or `?Port=`; `0` requests an ephemeral OS port).
    pub game_port: u16,
    /// UDP Steam A2S query port (`-QueryPort=` or `?QueryPort=`; `0` requests an ephemeral OS port).
    pub query_port: u16,
    /// TCP Source RCON port (`-RCONPort=` or `?RCONPort=`; `0` requests an ephemeral OS port).
    pub rcon_port: u16,
    /// Whether Source RCON listener is enabled (defaults to true when password or port set).
    pub rcon_enabled: bool,
    /// Ordered Workshop mod IDs from `-ActiveMods=` / `?ActiveMods=` / `-GameModIds=`.
    pub active_mods: Vec<u64>,
    /// Optional override for `Saved/<AltSaveDirectoryName>` (default `"SavedArks"`).
    pub alt_save_directory_name: Option<String>,
    /// Optional server join password (`-ServerPassword=` / `?ServerPassword=`).
    pub server_password: Option<String>,
    /// Optional admin / RCON password (`-ServerAdminPassword=` / `?ServerAdminPassword=`).
    pub server_admin_password: Option<String>,
    /// Optional session display name (`-SessionName=` / `?SessionName=`).
    pub session_name: Option<String>,
    /// Optional max players override (`-MaxPlayers=` / `?MaxPlayers=`).
    pub max_players: Option<u32>,
    /// True when `-NoBattlEye` is set (default true for OpenARK native server).
    pub no_battleye: bool,
    /// Extra `?Key=Value` options preserved from the UE4 launch URL.
    pub url_options: BTreeMap<String, String>,

    // --- Native server paths & runtime controls ---
    /// Path to `ShooterGame/Content` directory.
    pub content_dir: Option<PathBuf>,
    /// Explicit `.ark` v9 save file path.
    pub save_file: Option<PathBuf>,
    /// Explicit directory containing `GameUserSettings.ini`, `Game.ini`, `Engine.ini`.
    pub config_dir: Option<PathBuf>,
    /// Shared cross-map Obelisk/Transmitter transfer directory (`--cluster-dir` / `-ClusterDirOverride=`).
    pub cluster_dir: Option<PathBuf>,
    /// Output path for `ark-server-diag/v1` JSONL stream.
    pub diag_out: Option<PathBuf>,
    /// Output path for structured packet/RPC/replication wire trace JSONL (`--net-trace <jsonl>`).
    pub net_trace: Option<PathBuf>,
    /// Skip Steam backend auth checks (explicit Goldberg/rig opt-in via
    /// `--no-steam-auth` / `-NoSteamAuth`). Default `false`: stock Steam
    /// ticket admission is on. Independent of `-NoBattlEye`.
    pub no_steam_auth: bool,
    /// Stop cleanly after running this many server ticks (`None` = run until shutdown signal / RCON `DoExit`).
    pub max_ticks: Option<u64>,
    /// Target simulation tick rate in Hz (default `30.0`).
    pub tick_hz: f64,
    /// Output path for `.ark` v9 save export on graceful shutdown / `SaveWorld`.
    pub save_out: Option<PathBuf>,
    /// Skip loading cooked `*SubMaps/*.umap` physics & navmesh tiles.
    pub no_physics_submaps: bool,
    /// Optional limit on the number of submap `.umap` files decoded for physics/navmesh.
    pub physics_max_submaps: Option<usize>,
    /// Run built-in real UDP/A2S/RCON smoke client against this live server instance.
    pub smoke_client: bool,
    /// Skip real-time frame-rate sleep between ticks (useful for synthetic benchmarks/tests).
    pub no_sleep: bool,
    /// Standby handover directory (`--standby-dir <dir>`): boot into standby without binding live
    /// ports, write `ready` JSON, wait for `go`/`abort`, reload fresh delta save, then bind & tick.
    pub standby_dir: Option<PathBuf>,
    /// Panel handover state dir (`--state-dir <path>`): where `live-reconnect.txt`,
    /// `handover-players.req`, and `handover-thaw.req` are polled (see
    /// `ark_contracts::handover`). Defaults to `--standby-dir`'s parent when omitted.
    pub state_dir: Option<PathBuf>,
    /// Explicit 64-bit Steam gameserver `OWNINGID` (`--steam-id <u64>`).
    pub steam_id: Option<u64>,
    /// Max seconds to wait parked at the standby gate before timing out (default `600`).
    pub standby_timeout_secs: u64,
    /// Stage-105 World-Parity Probe JSONL output path (`--parity-out <jsonl>`).
    pub parity_out: Option<PathBuf>,
    /// Empty-map phase duration in seconds for `--parity-out` (default `10`).
    pub parity_empty_secs: u32,
    /// Stand-in route phase duration in seconds for `--parity-out` (default `20`).
    pub parity_route_secs: u32,
    /// Deterministic waypoint selection seed for `--parity-out` (default `1`).
    pub parity_seed: u64,
    /// Optional synchronized start `world_time` (seconds) for `--parity-out` (`--parity-start-world`).
    pub parity_start_world: Option<f64>,
    /// Optional explicit hover waypoints (`x,y,z;x,y,z;...`) for `--parity-out` (`--parity-waypoints`).
    pub parity_waypoints: Vec<[f32; 3]>,
    /// Stage-105 negative control: freeze wild dinos near the route (`--freeze-wild`).
    pub freeze_wild: bool,
    /// Optional cap on cooked RecastNavMesh tiles decoded into `ark-ai` (default `1024`).
    pub navmesh_max_tiles: Option<usize>,
    /// Prefer grounded South Beach spawns with nearby saved wild dinos/structures in visual range (default `true`).
    pub spawn_near_populated: bool,
    /// Optional explicit player spawn coordinate (`--spawn-at x,y,z`).
    pub spawn_at: Option<[f32; 3]>,
    /// Help requested (`-h` / `--help`).
    pub show_help: bool,
}

impl Default for LaunchConfig {
    fn default() -> Self {
        Self {
            map_name: "TheIsland".into(),
            listen: true,
            bind_ip: "127.0.0.1".into(),
            game_port: 7777,
            query_port: 27015,
            rcon_port: 32330,
            rcon_enabled: true,
            active_mods: Vec::new(),
            alt_save_directory_name: None,
            server_password: None,
            server_admin_password: None,
            session_name: None,
            max_players: None,
            no_battleye: true,
            url_options: BTreeMap::new(),
            content_dir: None,
            save_file: None,
            config_dir: None,
            cluster_dir: None,
            diag_out: None,
            net_trace: None,
            no_steam_auth: false,
            max_ticks: None,
            tick_hz: 30.0,
            save_out: None,
            no_physics_submaps: false,
            physics_max_submaps: None,
            smoke_client: false,
            no_sleep: false,
            standby_dir: None,
            state_dir: None,
            steam_id: None,
            standby_timeout_secs: 600,
            parity_out: None,
            parity_empty_secs: 10,
            parity_route_secs: 20,
            parity_seed: 1,
            parity_start_world: None,
            parity_waypoints: Vec::new(),
            freeze_wild: false,
            navmesh_max_tiles: None,
            spawn_near_populated: true,
            spawn_at: None,
            show_help: false,
        }
    }
}

impl LaunchConfig {
    /// Parses command-line arguments (excluding argv[0]).
    pub fn parse_args<I, S>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
        let mut cfg = Self::default();
        let mut saw_positional_map = false;
        let mut i = 0usize;

        while i < items.len() {
            let arg = items[i].trim();
            if arg.is_empty() {
                i += 1;
                continue;
            }
            if arg == "-h" || arg == "--help" {
                cfg.show_help = true;
                return Ok(cfg);
            }

            // Long `--flag` options (supporting both `--flag value` and `--flag=value`).
            if let Some(long) = arg.strip_prefix("--") {
                let (key, inline_val) = match long.split_once('=') {
                    Some((k, v)) => (k, Some(v.to_string())),
                    None => (long, None),
                };
                match key {
                    "no-physics-submaps" => cfg.no_physics_submaps = true,
                    "smoke-client" => cfg.smoke_client = true,
                    "no-sleep" => cfg.no_sleep = true,
                    "no-battleye" => cfg.no_battleye = true,
                    "no-steam-auth" => cfg.no_steam_auth = true,
                    "steam-auth" => cfg.no_steam_auth = false,
                    "freeze-wild" => cfg.freeze_wild = true,
                    "spawn-near-populated" => cfg.spawn_near_populated = true,
                    "no-spawn-near-populated" => cfg.spawn_near_populated = false,
                    "spawn-at" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        let pts = parse_parity_waypoints(&v)?;
                        cfg.spawn_at = pts.into_iter().next();
                    }
                    "standby-dir" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.standby_dir = Some(PathBuf::from(v));
                    }
                    "state-dir" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.state_dir = Some(PathBuf::from(v));
                    }
                    "steam-id" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.steam_id = Some(
                            v.parse::<u64>()
                                .map_err(|_| format!("invalid --steam-id value '{v}'"))?,
                        );
                    }
                    "standby-timeout" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.standby_timeout_secs = v
                            .parse::<u64>()
                            .map_err(|_| format!("invalid --standby-timeout value '{v}'"))?;
                    }
                    "parity-out" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.parity_out = Some(PathBuf::from(v));
                    }
                    "parity-empty" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.parity_empty_secs = v
                            .parse::<u32>()
                            .map_err(|_| format!("invalid --parity-empty value '{v}'"))?;
                    }
                    "parity-route" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.parity_route_secs = v
                            .parse::<u32>()
                            .map_err(|_| format!("invalid --parity-route value '{v}'"))?;
                    }
                    "parity-seed" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.parity_seed = v
                            .parse::<u64>()
                            .map_err(|_| format!("invalid --parity-seed value '{v}'"))?;
                    }
                    "parity-start-world" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        let wt = v
                            .parse::<f64>()
                            .map_err(|_| format!("invalid --parity-start-world value '{v}'"))?;
                        if !wt.is_finite() || wt < 0.0 {
                            return Err(format!("--parity-start-world must be finite and >= 0: {v}"));
                        }
                        cfg.parity_start_world = Some(wt);
                    }
                    "parity-waypoints" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.parity_waypoints = parse_parity_waypoints(&v)?;
                    }
                    "navmesh-max-tiles" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.navmesh_max_tiles = Some(
                            v.parse::<usize>()
                                .map_err(|_| format!("invalid --navmesh-max-tiles value '{v}'"))?,
                        );
                    }
                    "content-dir" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.content_dir = Some(PathBuf::from(v));
                    }
                    "save-file" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.save_file = Some(PathBuf::from(v));
                    }
                    "config-dir" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.config_dir = Some(PathBuf::from(v));
                    }
                    "cluster-dir" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.cluster_dir = Some(PathBuf::from(v));
                    }
                    "diag-out" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.diag_out = Some(PathBuf::from(v));
                    }
                    "net-trace" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.net_trace = Some(PathBuf::from(v));
                    }
                    "save-out" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.save_out = Some(PathBuf::from(v));
                    }
                    "bind" => {
                        cfg.bind_ip = take_value(key, inline_val, &items, &mut i)?;
                    }
                    "max-ticks" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.max_ticks = Some(
                            v.parse::<u64>()
                                .map_err(|_| format!("invalid --max-ticks value '{v}'"))?,
                        );
                    }
                    "tick-hz" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        let hz = v
                            .parse::<f64>()
                            .map_err(|_| format!("invalid --tick-hz value '{v}'"))?;
                        if !hz.is_finite() || hz <= 0.0 || hz > 1000.0 {
                            return Err(format!("--tick-hz out of range (0, 1000]: {hz}"));
                        }
                        cfg.tick_hz = hz;
                    }
                    "physics-max-submaps" => {
                        let v = take_value(key, inline_val, &items, &mut i)?;
                        cfg.physics_max_submaps = Some(
                            v.parse::<usize>()
                                .map_err(|_| format!("invalid --physics-max-submaps value '{v}'"))?,
                        );
                    }
                    other => return Err(format!("unknown flag '--{other}'")),
                }
                i += 1;
                continue;
            }

            // UE4 / ARK single-dash `-Key=Value` or `-Switch` flags.
            if let Some(ue_flag) = arg.strip_prefix('-') {
                if let Some((k, v)) = ue_flag.split_once('=') {
                    apply_ark_option(&mut cfg, k, v)?;
                } else {
                    match ue_flag.to_ascii_lowercase().as_str() {
                        "nobattleye" => cfg.no_battleye = true,
                        "usebattleye" => cfg.no_battleye = false,
                        "nosteamauth" => cfg.no_steam_auth = true,
                        "steamauth" => cfg.no_steam_auth = false,
                        "server" | "log" | "nosteamclient" | "crossplay" | "automanagedmods"
                        | "forceallowcaveflyers" | "usecache" | "forcerespawndinos" => {
                            // Accepted standard ARK dedicated server switches.
                        }
                        other => {
                            // Keep unknown UE4 switches non-fatal like stock ShooterGameServer.
                            cfg.url_options.insert(other.to_string(), "true".to_string());
                        }
                    }
                }
                i += 1;
                continue;
            }

            // Positional `<MapName>?listen?Opt=Val...` launch URL.
            if !saw_positional_map {
                parse_ue_launch_url(&mut cfg, arg)?;
                saw_positional_map = true;
                i += 1;
                continue;
            }

            return Err(format!("unexpected positional argument '{arg}'"));
        }

        Ok(cfg)
    }

    /// Resolves the `ShooterGame/Saved` directory inferred from `--content-dir` when available.
    pub fn inferred_saved_dir(&self) -> Option<PathBuf> {
        let content = self.content_dir.as_ref()?;
        let shooter_game = content.parent()?;
        Some(shooter_game.join("Saved"))
    }

    /// Resolves the handover state dir (`--state-dir`, or `--standby-dir`'s parent directory).
    pub fn resolved_state_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.state_dir {
            return Some(dir.clone());
        }
        self.standby_dir
            .as_ref()
            .and_then(|d| d.parent().map(PathBuf::from))
            .filter(|d| !d.as_os_str().is_empty())
    }

    /// Resolves the effective INI config directory (`--config-dir` or `<ShooterGame>/Saved/Config/LinuxServer`).
    pub fn resolved_config_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.config_dir {
            return Some(dir.clone());
        }
        let saved = self.inferred_saved_dir()?;
        let linux_cfg = saved.join("Config").join("LinuxServer");
        if linux_cfg.is_dir() {
            return Some(linux_cfg);
        }
        let win_cfg = saved.join("Config").join("WindowsServer");
        if win_cfg.is_dir() {
            return Some(win_cfg);
        }
        None
    }

    /// Resolves the effective `.ark` save file (`--save-file` or `<Saved>/<AltSave|SavedArks>/<Map>.ark`).
    pub fn resolved_save_file(&self) -> Option<PathBuf> {
        if let Some(p) = &self.save_file {
            return Some(p.clone());
        }
        let saved = self.inferred_saved_dir()?;
        let sub = self
            .alt_save_directory_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("SavedArks");
        let candidate = saved.join(sub).join(format!("{}.ark", self.map_name));
        if candidate.is_file() {
            return Some(candidate);
        }
        let map_dir_candidate = saved.join(&self.map_name).join(format!("{}.ark", self.map_name));
        if map_dir_candidate.is_file() {
            return Some(map_dir_candidate);
        }
        None
    }

    /// Returns the directory containing sibling `.arkprofile` and `.arktribe` files, if known.
    pub fn resolved_save_dir(&self) -> Option<PathBuf> {
        self.resolved_save_file()
            .and_then(|p| p.parent().map(PathBuf::from))
            .or_else(|| {
                let saved = self.inferred_saved_dir()?;
                let sub = self
                    .alt_save_directory_name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("SavedArks");
                let dir = saved.join(sub);
                dir.is_dir().then_some(dir)
            })
    }

    /// Returns the UE4 virtual map path advertised in `NMT_Welcome` (e.g. `/Game/Maps/TheIslandSubMaps/TheIsland`).
    pub fn ue_map_path(&self) -> String {
        if self.map_name.starts_with('/') {
            self.map_name.clone()
        } else {
            match self.map_name.to_ascii_lowercase().as_str() {
                "theisland" => "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
                "scorchedearth_p" => "/Game/Maps/ScorchedEarth/ScorchedEarth_P".into(),
                "aberration_p" | "aberration" => "/Game/Maps/Aberration/Aberration_P".into(),
                "extinction" => "/Game/Maps/Extinction/Extinction".into(),
                "genesis" => "/Game/Maps/Genesis/Genesis".into(),
                "gen2" | "genesis2" => "/Game/Maps/Genesis2/Gen2".into(),
                "ragnarok" => "/Game/Mods/Ragnarok/Ragnarok".into(),
                "thecenter" => "/Game/Mods/TheCenter/TheCenter".into(),
                "valguero_p" => "/Game/Mods/Valguero/Valguero_P".into(),
                "crystalisles" => "/Game/Mods/CrystalIsles/CrystalIsles".into(),
                "lostisland" => "/Game/Mods/LostIsland/LostIsland".into(),
                "fjordur" => "/Game/Mods/FjordurOfficial/Fjordur".into(),
                _ => format!("/Game/Maps/{0}SubMaps/{0}", self.map_name),
            }
        }
    }

    /// Human-readable CLI help banner.
    pub fn usage() -> &'static str {
        "Usage: ark-server [<MapName>?listen?...] [ARK options] [native options]\n\
         \n\
         ARK Dedicated Server Arguments:\n\
           <MapName>?listen?...         UE4 map & query options (SessionName, Port, QueryPort, RCONPort, ...)\n\
           -Port=<u16>                  UDP game port (default 7777; 0 for ephemeral)\n\
           -QueryPort=<u16>             UDP Steam A2S query port (default 27015; 0 for ephemeral)\n\
           -RCONPort=<u16>              TCP Source RCON port (default 32330; 0 for ephemeral)\n\
           -ActiveMods=<id,id,...>      Ordered Workshop mod IDs\n\
           -AltSaveDirectoryName=<dir>  Save subdirectory under ShooterGame/Saved\n\
           -ServerPassword=<pw>         Player join password\n\
           -ServerAdminPassword=<pw>    Admin & RCON password\n\
           -SessionName=<name>          Server browser display name\n\
           -MaxPlayers=<u32>            Max concurrent players\n\
           -NoBattlEye                  Disable BattlEye\n\
         \n\
         Native Server Options:\n\
           --content-dir <path>         Path to ShooterGame/Content\n\
           --save-file <path>           Path to .ark v9 world save file\n\
           --config-dir <path>          Directory with GameUserSettings.ini / Game.ini / Engine.ini\n\
           --diag-out <jsonl>           Write ark-server-diag/v1 JSONL telemetry\n\
           --net-trace <jsonl>          Write packet/control/replication/RPC JSONL wire trace\n\
           --steam-auth                 Require a Steam auth ticket at login (default; also -SteamAuth)\n\
           --no-steam-auth              Accept Goldberg/rig logins without Steam backend auth (explicit opt-in)\n\
           --max-ticks <N>              Run N server ticks then gracefully save & exit\n\
           --tick-hz <Hz>               Target server tick rate (default 30)\n\
           --save-out <file>            Export .ark v9 save on shutdown / SaveWorld\n\
           --bind <ip>                  Bind IP address (default 127.0.0.1)\n\
           --no-physics-submaps         Skip cooked map collision/navmesh submap scan\n\
           --physics-max-submaps <N>    Cap number of submaps decoded for physics/navmesh\n\
           --navmesh-max-tiles <N>      Cap cooked RecastNavMesh tiles decoded into ark-ai (default 1024)\n\
           --standby-dir <dir>          Boot into standby gate (ready -> go/abort -> live takeover)\n\
           --state-dir <dir>            Handover state dir (live-reconnect/handover-players polling; default: --standby-dir parent)\n\
           --steam-id <u64>             Override 64-bit Steam OWNINGID advertised in A2S/standby\n\
           --parity-start-world <secs>  Fast-advance world clock & spawners to synchronized start_world\n\
           --parity-waypoints <x,y,z;>  Explicit semicolon-separated [x,y,z] parity route waypoints\n\
           --standby-timeout <secs>     Max seconds to wait parked in standby (default 600)\n\
           --parity-out <jsonl>         Run Stage-105 WorldParityProbe inside 30 Hz loop & write JSONL\n\
           --parity-empty <secs>        Parity probe empty phase duration in seconds (default 10)\n\
           --parity-route <secs>        Parity probe route phase duration in seconds (default 20)\n\
           --parity-seed <n>            Parity probe deterministic route seed (default 1)\n\
           --freeze-wild                Stage-105 negative control: freeze wild dinos near route\n\
           --spawn-near-populated       Prefer grounded beach starts with visible wild dinos/structures (default)\n\
           --spawn-at <x,y,z>           Override player spawn location\n\
           --smoke-client               Run live loopback UDP + A2S + RCON smoke client\n\
           --no-sleep                   Tick as fast as possible without frame pacing\n"
    }
}

fn take_value(
    key: &str,
    inline_val: Option<String>,
    items: &[String],
    i: &mut usize,
) -> Result<String, String> {
    if let Some(v) = inline_val {
        return Ok(v);
    }
    *i += 1;
    items
        .get(*i)
        .cloned()
        .ok_or_else(|| format!("missing value for '--{key}'"))
}

fn parse_ue_launch_url(cfg: &mut LaunchConfig, raw: &str) -> Result<(), String> {
    let mut parts = raw.split('?');
    let map = parts.next().unwrap_or("").trim();
    if !map.is_empty() {
        // Strip leading path if passed as `/Game/Maps/.../TheIsland` for short display name.
        cfg.map_name = map
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(map)
            .to_string();
    }
    for token in parts {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        if let Some((k, v)) = token.split_once('=') {
            apply_ark_option(cfg, k.trim(), v.trim())?;
        } else if token.eq_ignore_ascii_case("listen") {
            cfg.listen = true;
        } else {
            cfg.url_options
                .insert(token.to_ascii_lowercase(), "true".to_string());
        }
    }
    Ok(())
}

fn apply_ark_option(cfg: &mut LaunchConfig, key: &str, raw_val: &str) -> Result<(), String> {
    let val = raw_val.trim().trim_matches('"');
    match key.to_ascii_lowercase().as_str() {
        "port" => {
            cfg.game_port = val
                .parse::<u16>()
                .map_err(|_| format!("invalid Port '{val}'"))?;
        }
        "queryport" => {
            cfg.query_port = val
                .parse::<u16>()
                .map_err(|_| format!("invalid QueryPort '{val}'"))?;
        }
        "rconport" => {
            cfg.rcon_port = val
                .parse::<u16>()
                .map_err(|_| format!("invalid RCONPort '{val}'"))?;
            cfg.rcon_enabled = true;
        }
        "rconenabled" => {
            cfg.rcon_enabled = matches!(
                val.to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            );
        }
        "activemods" | "gamemodids" => {
            cfg.active_mods = parse_mod_csv(val)?;
        }
        "altsavedirectoryname" => {
            if !val.is_empty() {
                cfg.alt_save_directory_name = Some(val.to_string());
            }
        }
        "clusterdiroverride" => {
            if !val.is_empty() {
                cfg.cluster_dir = Some(PathBuf::from(val));
            }
        }
        "serverpassword" => {
            cfg.server_password = Some(val.to_string());
        }
        "serveradminpassword" => {
            cfg.server_admin_password = Some(val.to_string());
        }
        "sessionname" => {
            if !val.is_empty() {
                cfg.session_name = Some(val.to_string());
            }
        }
        "maxplayers" => {
            cfg.max_players = Some(
                val.parse::<u32>()
                    .map_err(|_| format!("invalid MaxPlayers '{val}'"))?,
            );
        }
        "multihome" | "bind" => {
            if !val.is_empty() {
                cfg.bind_ip = val.to_string();
            }
        }
        other => {
            cfg.url_options.insert(other.to_string(), val.to_string());
        }
    }
    Ok(())
}

/// Parses a comma-separated list of numeric Steam Workshop mod IDs, deduplicating in order.
pub fn parse_mod_csv(csv: &str) -> Result<Vec<u64>, String> {
    let mut out = Vec::new();
    for tok in csv.split(',') {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        let id = t
            .parse::<u64>()
            .map_err(|_| format!("invalid Workshop mod ID '{t}'"))?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}

/// Parses semicolon-separated `x,y,z` hover waypoints for `--parity-waypoints`.
pub fn parse_parity_waypoints(raw: &str) -> Result<Vec<[f32; 3]>, String> {
    let mut out = Vec::new();
    for seg in raw.split(';') {
        let s = seg.trim();
        if s.is_empty() {
            continue;
        }
        let coords: Vec<&str> = s.split(',').map(str::trim).collect();
        if coords.len() != 3 {
            return Err(format!(
                "invalid --parity-waypoints entry '{s}' (expected x,y,z)"
            ));
        }
        let x = coords[0]
            .parse::<f32>()
            .map_err(|_| format!("invalid waypoint X '{}' in '{s}'", coords[0]))?;
        let y = coords[1]
            .parse::<f32>()
            .map_err(|_| format!("invalid waypoint Y '{}' in '{s}'", coords[1]))?;
        let z = coords[2]
            .parse::<f32>()
            .map_err(|_| format!("invalid waypoint Z '{}' in '{s}'", coords[2]))?;
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return Err(format!("non-finite waypoint coordinate in '{s}'"));
        }
        out.push([x, y, z]);
    }
    if out.is_empty() {
        return Err("--parity-waypoints must contain at least one x,y,z waypoint".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_dir_flag_parses_and_defaults_to_standby_parent() {
        let cfg = LaunchConfig::parse_args([
            "TheIsland?listen",
            "--standby-dir",
            "/srv/ark/maps/TheIsland/handover",
            "--state-dir",
            "/srv/ark/maps/TheIsland",
        ])
        .unwrap();
        assert_eq!(cfg.resolved_state_dir(), Some(PathBuf::from("/srv/ark/maps/TheIsland")));

        let cfg = LaunchConfig::parse_args([
            "TheIsland?listen",
            "--standby-dir=/srv/ark/maps/TheIsland/handover",
        ])
        .unwrap();
        assert_eq!(cfg.resolved_state_dir(), Some(PathBuf::from("/srv/ark/maps/TheIsland")));

        let cfg = LaunchConfig::parse_args(["TheIsland?listen"]).unwrap();
        assert_eq!(cfg.resolved_state_dir(), None);
    }

    #[test]
    fn steam_auth_defaults_on_and_flags_flip_both_ways() {
        // Secure default: stock Steam ticket admission is on; the
        // Goldberg/rig bypass is the explicit opt-in.
        let cfg = LaunchConfig::parse_args(["TheIsland?listen"]).unwrap();
        assert!(!cfg.no_steam_auth, "default must require Steam ticket auth");

        let cfg = LaunchConfig::parse_args(["TheIsland?listen", "--no-steam-auth"]).unwrap();
        assert!(cfg.no_steam_auth, "--no-steam-auth opts into Goldberg/rig mode");

        let cfg = LaunchConfig::parse_args(["TheIsland?listen", "-NoSteamAuth"]).unwrap();
        assert!(cfg.no_steam_auth, "-NoSteamAuth opts into Goldberg/rig mode");

        let cfg = LaunchConfig::parse_args(["TheIsland?listen", "-nosteamauth"]).unwrap();
        assert!(cfg.no_steam_auth, "-NoSteamAuth matching stays case-insensitive");

        // Last flag wins in both directions (mirrors the stock switch parser).
        let cfg = LaunchConfig::parse_args(["TheIsland?listen", "--no-steam-auth", "--steam-auth"]).unwrap();
        assert!(!cfg.no_steam_auth, "--steam-auth after --no-steam-auth re-enables ticket auth");

        let cfg = LaunchConfig::parse_args(["TheIsland?listen", "--steam-auth", "--no-steam-auth"]).unwrap();
        assert!(cfg.no_steam_auth, "--no-steam-auth after --steam-auth restores Goldberg mode");

        let cfg = LaunchConfig::parse_args(["TheIsland?listen", "-SteamAuth"]).unwrap();
        assert!(!cfg.no_steam_auth, "-SteamAuth keeps ticket auth on");
    }
}

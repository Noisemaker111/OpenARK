//! The panel's one settings file (JSON): the panel's own setup, the two login passwords
//! (hashed), which maps are in the cluster, mods, admins, and every ARK setting. It is the
//! only place settings live. Before a map starts, the panel writes the server's ini files
//! and the map's start script from it, so what ARK itself rewrites on shutdown never
//! wins over what was set in the panel.
use crate::people::Person;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

mod hidden_engrams;
pub use hidden_engrams::*;

/// Every official map a cluster can hold: (map name the server loads, name players see).
/// Their order fixes each map's ports, so it only ever grows at the end; custom maps
/// come after them.
pub const MAPS: [(&str, &str); 12] = [
    ("TheIsland", "The Island"),
    ("TheCenter", "The Center"),
    ("ScorchedEarth_P", "Scorched Earth"),
    ("Ragnarok", "Ragnarok"),
    ("Aberration_P", "Aberration"),
    ("Extinction", "Extinction"),
    ("Valguero_P", "Valguero"),
    ("Genesis", "Genesis Part 1"),
    ("CrystalIsles", "Crystal Isles"),
    ("Gen2", "Genesis Part 2"),
    ("LostIsland", "Lost Island"),
    ("Fjordur", "Fjordur"),
];

/// The maps the owner's own game has downloaded (checked on his PC, Dec 2026): a friend
/// can only join a map their game has, so these are the cluster to start with.
pub const DEFAULT_MAPS: [&str; 6] = ["TheIsland", "Ragnarok", "Aberration_P", "Extinction", "Genesis", "Gen2"];

/// The settings catalog: every GameUserSettings.ini and Game.ini option ARK reads, with
/// its section, kind and default (names, types and defaults from the ARK wiki's server
/// configuration tables).
pub const CATALOG: &str = include_str!("../static/settings.json");

/// A catalog entry; the page also reads its `kind`, `default`, `apply_mode`, and `inverse`.
#[derive(Deserialize)]
pub struct Setting {
    pub file: String,
    pub section: String,
    pub name: String,
    pub topic: String,
    #[serde(default)]
    pub apply_mode: String,
}

pub fn catalog() -> Vec<Setting> {
    serde_json::from_str(CATALOG).expect("settings.json")
}

/// The key a setting is stored under in `Config::settings`.
pub fn setting_key(file: &str, section: &str, name: &str) -> String {
    format!("{file}|{section}|{name}")
}

#[derive(Serialize, Deserialize, Clone)]
pub struct CustomMap {
    /// The map's name as the server loads it.
    pub map: String,
    pub title: String,
    /// Its Steam Workshop id.
    pub mod_id: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Template {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct WhitelistEntry {
    pub steam_id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    /// Where the panel listens; Caddy in front serves it over HTTPS.
    pub listen: String,
    /// The address players connect to, shown on the join card.
    pub public_host: String,
    /// Holds `server/` (the SteamCMD install), `cluster/` (what players carry between
    /// maps), `maps/<map>/start.sh`, `backups/`, `audit.log`.
    pub ark_dir: PathBuf,
    pub steamcmd: PathBuf,
    /// Links the maps: servers with the same cluster id and cluster folder list each other
    /// at obelisks, terminals and transmitters. Random, so no stranger's server joins it.
    #[serde(default)]
    pub cluster_id: String,
    /// Argon2 hashes (legacy fallback when `allow_password_login` is true).
    pub owner_password: String,
    pub friend_password: String,
    /// Google Sign-In allowlists (lowercase emails). When Google OAuth is configured,
    /// password login is disabled by default unless explicitly re-enabled.
    #[serde(default)]
    pub owner_emails: Vec<String>,
    #[serde(default)]
    pub friend_emails: Vec<String>,
    /// Who may manage the servers and what each may do (`people.rs`). The two email lists
    /// above are kept in step for an older panel.
    #[serde(default)]
    pub people: Vec<Person>,
    /// Off until the new site goes live: a friend who was on the old list keeps the admin
    /// console and the join password, which a Manager does not get.
    #[serde(default)]
    pub roles_on: bool,
    #[serde(default)]
    pub allow_password_login: Option<bool>,
    pub friends_can_use_console: bool,
    pub game: Game,
    /// Official maps in the cluster, by map name.
    #[serde(default = "default_maps")]
    pub maps: Vec<String>,
    #[serde(default)]
    pub custom_maps: Vec<CustomMap>,
    /// Steam Workshop mod ids, highest priority first. Every map runs all of them: there
    /// is no per-map list (a per-map list left The Island and the rest running different
    /// mods; `load` folds an old `map_mods` into this one).
    #[serde(default)]
    pub mods: Vec<String>,
    /// When true and Lethal's Reusables (`1967741708`) is active, hides the replaced vanilla
    /// non-reusable engrams in `Game.ini` via `OverrideNamedEngramEntries`.
    #[serde(default = "default_true")]
    pub hide_vanilla_reusable_engrams: bool,
    /// When true and Structures Plus (`731604991`) is active, hides every vanilla structure S+
    /// replaces and ASE's integrated S+ duplicates, so players only see the S+ mod's pieces.
    #[serde(default = "default_true")]
    pub hide_vanilla_splus_engrams: bool,
    /// OpenARK runtime auto-engram mode (`off` | `level` | `all`), emitted to `live-settings.kv`.
    #[serde(default)]
    pub auto_engrams: Option<String>,
    /// Whether `level` mode also unlocks Tek/boss engrams (`OpenARKAutoEngramsIncludeTek`).
    #[serde(default)]
    pub auto_engrams_include_tek: Option<bool>,
    /// Steam ids with in-game admin rights (AllowedCheaterSteamIDs.txt).
    #[serde(default)]
    pub admins: Vec<String>,
    /// When true, ARK launches with `-exclusivejoin` and only `ark_whitelist` SteamID64s can connect.
    #[serde(default)]
    pub ark_whitelist_enabled: bool,
    /// Allowed SteamID64 players for ARK (`PlayersExclusiveJoinList.txt`).
    #[serde(default)]
    pub ark_whitelist: Vec<WhitelistEntry>,
    /// Every catalog setting someone set, by `setting_key`; unset ones keep ARK's default.
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    /// Per-map overrides layered on top of `settings` (e.g. Island-only spawn or difficulty tweaks).
    #[serde(default)]
    pub map_settings: BTreeMap<String, BTreeMap<String, String>>,
    /// Custom saved rate/setting templates created on the panel.
    #[serde(default)]
    pub templates: Vec<Template>,
    /// Extra lines per ini file, for list settings (spawn entries, crafting costs...) and
    /// anything not in the catalog. Owner only.
    #[serde(default)]
    pub extra_ini: BTreeMap<String, String>,
}

fn default_maps() -> Vec<String> {
    DEFAULT_MAPS.iter().map(|m| m.to_string()).collect()
}

fn default_true() -> bool {
    true
}

/// Settings the panel itself owns: how the cluster is reached and run.
#[derive(Serialize, Deserialize, Clone)]
pub struct Game {
    /// Players see "<session name> - <map>" in the server list.
    pub session_name: String,
    /// What friends type to join. Empty = open server.
    pub server_password: String,
    /// RCON and in-game admin password; never shown to friends.
    pub admin_password: String,
    pub max_players: u32,
    /// Ports of the first map; map number i adds 2i to the game port and i to the query
    /// and RCON ports.
    pub port: u16,
    pub query_port: u16,
    pub rcon_port: u16,
    /// `-nitradotest2` (empty map at 3 ticks a second). Off by default: parity 2026-12-14 measured awake
    /// 19.6 -> 1.0, -245 wild dinos, -27 structures in 60 s empty, route awake 41.9 -> 33.4 (CPU 26.4% -> 4.4%).
    pub low_tick_when_empty: bool,
    /// Ticks a second while players are on (UNetDriver::NetServerMaxTickRate, stock 30).
    /// The gap between ticks is the server's part of hit registration: 33 ms at 30, 9 ms at
    /// 120. The game advances by elapsed time, so its clocks run the same at any rate
    /// (docs/server.md).
    #[serde(default = "default_tick_rate")]
    pub tick_rate: u32,
    /// Extra launch switches, owner only.
    pub extra_args: String,
    // Earlier versions kept a few ARK settings here; `Config::load` moves them into
    // `settings`.
    #[serde(default, skip_serializing)]
    pve: Option<bool>,
    #[serde(default, skip_serializing)]
    difficulty_offset: Option<f32>,
    #[serde(default, skip_serializing)]
    xp_multiplier: Option<f32>,
    #[serde(default, skip_serializing)]
    taming_speed_multiplier: Option<f32>,
    #[serde(default, skip_serializing)]
    harvest_amount_multiplier: Option<f32>,
    #[serde(default, skip_serializing)]
    day_cycle_speed_scale: Option<f32>,
    #[serde(default, skip_serializing)]
    any_creature_any_map: Option<bool>,
}

fn default_tick_rate() -> u32 {
    120
}

impl Game {
    pub fn new(server_password: String, admin_password: String) -> Game {
        Game {
            session_name: "ARK".into(),
            server_password,
            admin_password,
            max_players: 10,
            port: 7777,
            query_port: 27015,
            rcon_port: 32330,
            low_tick_when_empty: false,
            tick_rate: default_tick_rate(),
            extra_args: String::new(),
            pve: None,
            difficulty_offset: None,
            xp_multiplier: None,
            taming_speed_multiplier: None,
            harvest_amount_multiplier: None,
            day_cycle_speed_scale: None,
            any_creature_any_map: None,
        }
    }
}

const GUS: &str = "GameUserSettings.ini";
const GAME_INI: &str = "Game.ini";
const SERVER_SETTINGS: &str = "ServerSettings";
const GAME_MODE: &str = "/script/shootergame.shootergamemode";
pub const IP_NET_DRIVER_SECTION: &str = "[/Script/OnlineSubsystemUtils.IpNetDriver]";
/// 30 minutes: keeps cold Tiny first joins connected through initial map download and load.
pub const CONNECT_TIMEOUT_SECS: f32 = 1800.0;

/// Inserts or replaces `InitialConnectTimeout` and `ConnectionTimeout` under
/// `[/Script/OnlineSubsystemUtils.IpNetDriver]` in an `Engine.ini` body.
pub fn with_connect_timeouts(existing: &str, timeout_secs: f32) -> String {
    let keys = [
        format!("InitialConnectTimeout={timeout_secs:.1}"),
        format!("ConnectionTimeout={timeout_secs:.1}"),
    ];
    let mut out: Vec<String> = Vec::new();
    let mut placed = false;
    for line in existing.lines() {
        let key = line.split('=').next().unwrap_or("").trim();
        if key == "InitialConnectTimeout" || key == "ConnectionTimeout" {
            continue;
        }
        out.push(line.to_string());
        if line.trim() == IP_NET_DRIVER_SECTION {
            out.extend(keys.iter().cloned());
            placed = true;
        }
    }
    if !placed {
        if out.last().is_some_and(|l| !l.trim().is_empty()) {
            out.push(String::new());
        }
        out.push(IP_NET_DRIVER_SECTION.to_string());
        out.extend(keys);
    }
    out.join("\n") + "\n"
}

/// Updates `engine_ini` on disk so `[/Script/OnlineSubsystemUtils.IpNetDriver]` sets
/// `InitialConnectTimeout` and `ConnectionTimeout` to `timeout_secs`.
pub fn write_connect_timeouts(engine_ini: &Path, timeout_secs: f32) -> Result<(), String> {
    let old = std::fs::read_to_string(engine_ini).unwrap_or_default();
    if let Some(d) = engine_ini.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("mkdir {}: {e}", d.display()))?;
    }
    std::fs::write(engine_ini, with_connect_timeouts(&old, timeout_secs))
        .map_err(|e| format!("write {}: {e}", engine_ini.display()))
}

/// One map of the cluster: official or custom.
pub struct MapInfo {
    pub map: String,
    pub title: String,
    pub mod_id: Option<String>,
    /// Fixes its ports.
    pub index: u16,
}

/// The cluster's two files: `server.json` says what the server is (the repo's file) and `private.json` holds the
/// passwords, ports and people. The website writes both and splits an old `panel.json` into them (`server_file.blood`).
struct ClusterFiles {
    dir: PathBuf,
    server: serde_json::Value,
    private: serde_json::Value,
}

impl ClusterFiles {
    /// The two files next to `config`, once the website has made them.
    fn beside(config: &Path) -> Result<Option<ClusterFiles>, String> {
        let dir = config.parent().unwrap_or(Path::new("")).to_path_buf();
        if !dir.join("private.json").is_file() {
            return Ok(None);
        }
        let read = |name: &str| -> Result<serde_json::Value, String> {
            let path = dir.join(name);
            // A fresh box has only the private file until the website first saves.
            if name == "server.json" && !path.exists() {
                return Ok(serde_json::json!({}));
            }
            let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
        };
        Ok(Some(ClusterFiles { server: read("server.json")?, private: read("private.json")?, dir }))
    }

    fn joined(&self) -> serde_json::Value {
        fn lay(under: &mut serde_json::Value, over: &serde_json::Value) {
            match (under, over) {
                (serde_json::Value::Object(u), serde_json::Value::Object(o)) => {
                    for (k, v) in o {
                        lay(u.entry(k.clone()).or_insert(serde_json::Value::Null), v);
                    }
                }
                (u, o) => *u = o.clone(),
            }
        }
        let mut doc = self.private.clone();
        lay(&mut doc, &self.server);
        doc
    }

    /// Puts each value where it already lives; one neither file has goes to the private file.
    fn take(&mut self, config: &serde_json::Value) {
        fn put(all: &serde_json::Value, server: &mut serde_json::Value, private: &mut serde_json::Value, inside: bool) {
            let (Some(all), Some(server)) = (all.as_object(), server.as_object_mut()) else { return };
            if !private.is_object() {
                *private = serde_json::json!({});
            }
            let private = private.as_object_mut().expect("made an object above");
            for (k, v) in all {
                match server.get_mut(k) {
                    Some(there) if there.is_object() && v.is_object() => {
                        put(v, there, private.entry(k.clone()).or_insert(serde_json::json!({})), true);
                    }
                    Some(there) => *there = v.clone(),
                    None => drop(private.insert(k.clone(), v.clone())),
                }
            }
            if inside {
                server.retain(|k, _| all.contains_key(k));
                private.retain(|k, _| all.contains_key(k));
            }
        }
        put(config, &mut self.server, &mut self.private, false);
    }

    fn save(&self) -> Result<(), String> {
        for (name, doc) in [("server.json", &self.server), ("private.json", &self.private)] {
            ark_contracts::kv::atomic_write(&self.dir.join(name), &format!("{}\n", serde_json::to_string_pretty(doc).map_err(|e| e.to_string())?))?;
        }
        Ok(())
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        let text = match ClusterFiles::beside(path)? {
            Some(files) => files.joined().to_string(),
            None => std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?,
        };
        let mut c = Self::from_json(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let g = &mut c.game;
        let legacy: [(&str, Option<String>); 7] = [
            ("serverPVE", g.pve.take().map(|b| if b { "True" } else { "False" }.into())),
            ("DifficultyOffset", g.difficulty_offset.take().map(|v| v.to_string())),
            ("XPMultiplier", g.xp_multiplier.take().map(|v| v.to_string())),
            ("TamingSpeedMultiplier", g.taming_speed_multiplier.take().map(|v| v.to_string())),
            ("HarvestAmountMultiplier", g.harvest_amount_multiplier.take().map(|v| v.to_string())),
            ("DayCycleSpeedScale", g.day_cycle_speed_scale.take().map(|v| v.to_string())),
            ("CrossARKAllowForeignDinoDownloads", g.any_creature_any_map.take().map(|b| if b { "True" } else { "False" }.into())),
        ];
        for (name, v) in legacy {
            if let Some(v) = v {
                c.settings.entry(setting_key(GUS, SERVER_SETTINGS, name)).or_insert(v);
            }
        }
        Ok(c)
    }

    /// Parses the cluster document, folding a per-map mod list from before the single list into
    /// `mods` (after the cluster's, maps in name order).
    pub fn from_json(text: &str) -> Result<Config, String> {
        let mut v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if let Some(obj) = v.as_object_mut() {
            if let Some(per_map) = obj.remove("map_mods") {
                let mut mods: Vec<serde_json::Value> = obj.get("mods").and_then(|m| m.as_array()).cloned().unwrap_or_default();
                for ids in per_map.as_object().into_iter().flat_map(|o| o.values()) {
                    for id in ids.as_array().into_iter().flatten() {
                        if !mods.contains(id) {
                            mods.push(id.clone());
                        }
                    }
                }
                obj.insert("mods".into(), serde_json::Value::Array(mods));
            }
        }
        let mut c: Config = serde_json::from_value(v).map_err(|e| e.to_string())?;
        // ARK's own dynamic config fetches Wildcard's official weekend rates over ours; no saved value may bring it back.
        let ours = |k: &str| !k.to_ascii_lowercase().ends_with("customdynamicconfigurl");
        c.settings.retain(|k, _| ours(k));
        c.map_settings.values_mut().for_each(|m| m.retain(|k, _| ours(k)));
        c.game.extra_args = c.game.extra_args.split_whitespace().filter(|a| !a.eq_ignore_ascii_case("-UseDynamicConfig")).collect::<Vec<_>>().join(" ");
        // A list from before people had roles: two lists of Google addresses.
        if c.people.is_empty() {
            c.people = crate::people::from_email_lists(&c.owner_emails, &c.friend_emails);
        }
        Ok(c)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        match ClusterFiles::beside(path)? {
            Some(mut files) => {
                files.take(&serde_json::to_value(self).map_err(|e| e.to_string())?);
                files.save()
            }
            None => ark_contracts::kv::atomic_write(path, &serde_json::to_string_pretty(self).unwrap()),
        }
    }

    /// The maps of the cluster, official ones in `MAPS` order, then custom ones.
    pub fn cluster_maps(&self) -> Vec<MapInfo> {
        let mut v: Vec<MapInfo> = MAPS
            .iter()
            .enumerate()
            .filter(|(_, (m, _))| self.maps.iter().any(|x| x == m))
            .map(|(i, (m, t))| MapInfo { map: m.to_string(), title: t.to_string(), mod_id: None, index: i as u16 })
            .collect();
        v.extend(self.custom_maps.iter().enumerate().map(|(i, m)| MapInfo {
            map: m.map.clone(),
            title: m.title.clone(),
            mod_id: Some(m.mod_id.clone()),
            index: (MAPS.len() + i) as u16,
        }));
        v
    }

    pub fn map_info(&self, map: &str) -> Option<MapInfo> {
        self.cluster_maps().into_iter().find(|m| m.map == map)
    }

    /// Resolves a loose map name (exact or unique substring match on map key or display title,
    /// ignoring case, spaces, underscores, and hyphens).
    pub fn resolve_map(&self, name: &str) -> Result<MapInfo, String> {
        let norm = |x: &str| x.to_lowercase().replace([' ', '_', '-'], "");
        let want = norm(name);
        let maps = self.cluster_maps();
        if let Some(m) = maps.iter().find(|m| norm(&m.map) == want || norm(&m.title) == want) {
            return Ok(MapInfo { map: m.map.clone(), title: m.title.clone(), mod_id: m.mod_id.clone(), index: m.index });
        }
        let hits: Vec<&MapInfo> = maps
            .iter()
            .filter(|m| norm(&m.map).contains(&want) || norm(&m.title).contains(&want))
            .collect();
        match hits[..] {
            [one] => Ok(MapInfo { map: one.map.clone(), title: one.title.clone(), mod_id: one.mod_id.clone(), index: one.index }),
            [] => Err(format!("no cluster map called '{name}'")),
            _ => Err(format!(
                "'{name}' could be {}",
                hits.iter().map(|m| m.title.as_str()).collect::<Vec<_>>().join(" or ")
            )),
        }
    }

    pub fn server_dir(&self) -> PathBuf {
        self.ark_dir.join("server")
    }

    pub fn server_exe(&self) -> PathBuf {
        self.server_dir().join("ShooterGame/Binaries/Linux/ShooterGameServer")
    }

    /// Each map saves its world, players and tribes in its own folder under here,
    /// `Saved/<map>` (`-AltSaveDirectoryName`).
    pub fn saved_dir(&self) -> PathBuf {
        self.server_dir().join("ShooterGame/Saved")
    }

    /// The world save a running cluster map reads and writes. The cluster maps pass
    /// `-AltSaveDirectoryName` on the command line, which moves only their ini files: their
    /// saves (and every player's profile and tribe file) land in `Saved/SavedArks/`, while
    /// `Saved/<map>/` can still hold an older save. The newer of the two is the live one.
    pub fn map_save_file(&self, map: &str) -> Option<PathBuf> {
        let fname = format!("{map}.ark");
        [self.saved_dir().join("SavedArks").join(&fname), self.saved_dir().join(map).join(&fname)]
            .into_iter()
            .filter_map(|p| std::fs::metadata(&p).and_then(|m| m.modified()).ok().map(|t| (t, p)))
            .max_by_key(|(t, _)| *t)
            .map(|(_, p)| p)
    }

    /// Each map reads and rewrites its own ini files (`-ConfigsUseAltDir` puts them next
    /// to its world), so a running map saving its settings can't undo a change made for
    /// another.
    pub fn ini_dir(&self, map: &str) -> PathBuf {
        self.saved_dir().join(map).join("Config/LinuxServer")
    }

    pub fn cluster_dir(&self) -> PathBuf {
        self.ark_dir.join("cluster")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.ark_dir.join("backups")
    }

    pub fn server_log(&self, map: &str) -> PathBuf {
        self.saved_dir().join(format!("Logs/{map}.log"))
    }

    pub fn audit_log(&self) -> PathBuf {
        self.ark_dir.join("audit.log")
    }

    pub fn friends_file(&self) -> PathBuf {
        self.ark_dir.join(ark_contracts::friends::FRIENDS_FILE_NAME)
    }

    pub fn start_script(&self, map: &str) -> PathBuf {
        self.ark_dir.join("maps").join(map).join("start.sh")
    }

    pub fn run_server_script(&self, map: &str) -> PathBuf {
        self.ark_dir.join("maps").join(map).join("run-server.sh")
    }

    pub fn live_settings_file(&self, map: &str) -> PathBuf {
        self.map_dir(map).join(ark_contracts::paths::LIVE_SETTINGS_KV)
    }

    pub fn live_mods_file(&self, map: &str) -> PathBuf {
        self.map_dir(map).join(ark_contracts::paths::LIVE_MODS_TXT)
    }

    pub fn live_mods_receipt(&self, map: &str) -> PathBuf {
        self.map_dir(map).join(ark_contracts::paths::LIVE_MODS_JSON)
    }

    pub fn handover_dir(&self, map: &str) -> PathBuf {
        self.ark_dir.join("maps").join(map).join("handover")
    }

    pub fn map_dir(&self, map: &str) -> PathBuf {
        self.ark_dir.join("maps").join(map)
    }

    pub fn map_livemods_so(&self, map: &str) -> PathBuf {
        self.map_dir(map).join("liblivemods.so")
    }

    pub fn map_arkfix_so(&self, map: &str) -> PathBuf {
        self.map_dir(map).join("libarkfix.so")
    }

    pub fn gate_dir(&self) -> PathBuf {
        std::env::var_os("ARKFIX_GATE_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.ark_dir.join("gate"))
    }

    pub fn releases_dir(&self) -> PathBuf {
        self.ark_dir.join("releases")
    }

    pub fn icons_dir(&self) -> PathBuf {
        self.ark_dir.join("icons")
    }

    pub fn maps_art_dir(&self) -> PathBuf {
        self.ark_dir.join("maps-art")
    }

    pub fn client_dll(&self) -> PathBuf {
        self.ark_dir.join("client/d3d11.dll")
    }

    pub fn client_loader_meta(&self) -> PathBuf {
        self.ark_dir.join("client/loader.json")
    }

    pub fn client_payloads_dir(&self) -> PathBuf {
        self.ark_dir.join("client/payloads")
    }

    pub fn client_payload_latest(&self) -> PathBuf {
        self.ark_dir.join("client").join(ark_contracts::paths::GLOBAL_PAYLOAD_NAME)
    }

    pub fn client_status_dir(&self) -> PathBuf {
        self.ark_dir.join("client-status")
    }

    pub fn metrics_dir(&self) -> PathBuf {
        self.ark_dir.join("metrics")
    }

    /// Cluster-wide settings merged with any per-map overrides for `map`.
    pub fn effective_settings(&self, map: &str) -> BTreeMap<String, String> {
        let mut out = self.settings.clone();
        if let Some(ov) = self.map_settings.get(map) {
            for (k, v) in ov {
                if v.trim().is_empty() {
                    out.remove(k);
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
        }
        out
    }

    /// The systemd user unit that runs one map (an instance of `ark-map@.service`).
    pub fn unit(&self, map: &str) -> String {
        format!("ark-map@{map}.service")
    }

    /// Mod ids the server must download: the mods, then the custom maps' mods.
    pub fn all_mod_ids(&self) -> Vec<String> {
        let mut v = self.mods.clone();
        for m in &self.custom_maps {
            if !v.contains(&m.mod_id) {
                v.push(m.mod_id.clone());
            }
        }
        v
    }
}

/// Ports of a map: (game, query, RCON). The game port's next number is taken too.
pub fn ports(g: &Game, index: u16) -> (u16, u16, u16) {
    (g.port + 2 * index, g.query_port + index, g.rcon_port + index)
}

pub fn valid_mod_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.chars().all(|c| c.is_ascii_digit())
}

/// Values that end up inside the server's map URL, a shell line or an ini file may
/// not break any of them.
pub fn check(c: &Config) -> Result<(), String> {
    let g = &c.game;
    let plain = |what: &str, v: &str, allow_empty: bool| {
        if v.is_empty() && !allow_empty {
            return Err(format!("{what} can't be empty"));
        }
        if v.chars().any(|c| matches!(c, '?' | '"' | '\'' | '\\' | '$' | '`' | '=') || c.is_control()) {
            return Err(format!("{what} can't contain ? \" ' \\ $ ` = or control characters"));
        }
        Ok(())
    };
    plain("Server name", &g.session_name, false)?;
    plain("Join password", &g.server_password, true)?;
    plain("Admin password", &g.admin_password, false)?;
    if g.server_password.contains(' ') || g.admin_password.contains(' ') {
        return Err("Passwords can't contain spaces".into());
    }
    if !(1..=255).contains(&g.max_players) {
        return Err("Max players must be 1 to 255".into());
    }
    if !(10..=120).contains(&g.tick_rate) {
        return Err("Ticks per second must be 10 to 120 (the server's own limits)".into());
    }
    if g.extra_args.chars().any(|c| matches!(c, '"' | '\'' | '\\' | '$' | '`' | ';' | '&' | '|' | '<' | '>' | '*' | '?' | '[' | '(' | ')') || c.is_control()) {
        return Err("Extra switches can only be plain -Words".into());
    }
    for (k, v) in c.settings.iter().chain(c.map_settings.values().flatten()) {
        // Values travel inside a map URL in single quotes and inside ini lines.
        if v.chars().any(|c| matches!(c, '?' | '\'' | '\\') || c.is_control()) {
            return Err(format!("{}: can't contain ? ' \\ or line breaks", k.rsplit('|').next().unwrap_or(k)));
        }
    }
    for id in c.mods.iter().chain(c.custom_maps.iter().map(|m| &m.mod_id)).chain(c.admins.iter()) {
        if !valid_mod_id(id) {
            return Err(format!("{id} isn't a Steam id (digits only)"));
        }
    }
    for m in &c.custom_maps {
        if m.map.is_empty() || !m.map.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!("{}: a map name is letters, digits and _ only", m.map));
        }
        plain("Custom map title", &m.title, false)?;
    }
    for m in &c.maps {
        if !MAPS.iter().any(|(x, _)| x == m) {
            return Err(format!("{m} isn't an official map"));
        }
    }
    Ok(())
}

/// The ini files a map reads. ARK rewrites GameUserSettings.ini as a map starts and keeps
/// only keys it already knew, so [ServerSettings] travels on the map's URL instead
/// (`server_settings_url`); the file keeps the message of the day and the owner's extra
/// lines. Game.ini is never rewritten, so it holds the Game.ini settings and the mod list
/// for the server's own installer.
pub fn ini_files(c: &Config, map: &str) -> Vec<(&'static str, String)> {
    let eff = c.effective_settings(map);
    let lines = |file: &str, section: &str| -> Vec<String> {
        eff.iter()
            .filter_map(|(k, v)| {
                let mut p = k.splitn(3, '|');
                (p.next() == Some(file) && p.next() == Some(section)).then(|| format!("{}={v}", p.next().unwrap_or("")))
            })
            .collect()
    };
    let mut gus = String::from("[ServerSettings]\n");
    if let Some(extra) = c.extra_ini.get(GUS).filter(|s| !s.trim().is_empty()) {
        gus += extra.trim_end();
        gus.push('\n');
    }
    let motd = lines(GUS, "MessageOfTheDay");
    if !motd.is_empty() {
        gus += "\n[MessageOfTheDay]\n";
        gus += &motd.join("\n");
        gus.push('\n');
    }
    let mut game = format!("[{GAME_MODE}]\n");
    for l in lines(GAME_INI, GAME_MODE) {
        game += &l;
        game.push('\n');
    }
    for l in hide_engram_lines(c) {
        game += &l;
        game.push('\n');
    }
    if let Some(extra) = c.extra_ini.get(GAME_INI).filter(|s| !s.trim().is_empty()) {
        game += extra.trim_end();
        game.push('\n');
    }
    let mut ids = c.mods.clone();
    for m in &c.custom_maps {
        if !ids.contains(&m.mod_id) {
            ids.push(m.mod_id.clone());
        }
    }
    // ARK's installer fetches every id listed here from the Workshop, and deletes the `.mod` of one it cannot find.
    ids.retain(|id| id != DINO_BOOKS_MOD_ID);
    if !ids.is_empty() {
        game += "\n[ModInstaller]\n";
        for id in ids {
            game += &format!("ModIDS={id}\n");
        }
    }
    let engine = with_connect_timeouts(
        &format!("{IP_NET_DRIVER_SECTION}\nNetServerMaxTickRate={}\n", c.game.tick_rate),
        CONNECT_TIMEOUT_SECS,
    );
    vec![(GUS, gus), (GAME_INI, game), ("Engine.ini", engine)]
}

/// Settings written to `live-settings.kv` for `libarkfix.so` to hot-apply directly to
/// `AShooterGameMode` and `APrimalWorldSettings` in memory without restarting the map.
/// Only writes verified hot-reloadable (`apply_mode != "restart"`) scalars so restart-only
/// state (stacks, PvE/PvP, tame caps) is never mutated unsafely on a live map.
pub fn live_settings_kv(c: &Config, map: &str) -> String {
    let eff = c.effective_settings(map);
    let mut out = String::new();
    let cat: Vec<serde_json::Value> = serde_json::from_str(CATALOG).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    for item in &cat {
        let (Some(file), Some(section), Some(name), Some(kind)) = (
            item.get("file").and_then(|v| v.as_str()),
            item.get("section").and_then(|v| v.as_str()),
            item.get("name").and_then(|v| v.as_str()),
            item.get("kind").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        let mode = item.get("apply_mode").and_then(|v| v.as_str()).unwrap_or("restart");
        if !file.ends_with(".ini") || mode == "restart" || !matches!(kind, "number" | "int" | "bool") {
            continue;
        }
        let k = setting_key(file, section, name);
        let explicit = eff.get(&k).map(String::as_str);
        // Never push OverrideOfficialDifficulty=0.0 when unset — preserves native map difficulty.
        if name.eq_ignore_ascii_case("OverrideOfficialDifficulty") {
            if let Some(v) = explicit.filter(|s| s.parse::<f32>().is_ok_and(|n| n > 0.0)) {
                if seen.insert(name.to_ascii_lowercase()) {
                    out.push_str(name);
                    out.push('=');
                    out.push_str(v);
                    out.push('\n');
                }
            }
            continue;
        }
        let val = explicit.or_else(|| {
            item.get("default").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
        });
        if let Some(v) = val {
            if seen.insert(name.to_ascii_lowercase()) {
                out.push_str(name);
                out.push('=');
                out.push_str(v);
                out.push('\n');
            }
        }
    }
    // Also forward any explicit PerLevelStatsMultiplier_* index (0..11, Player/DinoTamed/DinoWild/Add/Affinity)
    // even if that specific index isn't listed as a separate catalog row.
    for (k, v) in &eff {
        let name = k.rsplit('|').next().unwrap_or(k);
        if name.to_ascii_lowercase().starts_with("perlevelstatsmultiplier_")
            && !v.trim().is_empty()
            && seen.insert(name.to_ascii_lowercase())
        {
            out.push_str(name);
            out.push('=');
            out.push_str(v.trim());
            out.push('\n');
        }
    }
    out.push_str(&hidden_engrams_kv_line(c));
    if let Some(mode) = c.auto_engrams.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(ark_contracts::paths::LIVE_AUTO_ENGRAMS_KEY);
        out.push('=');
        out.push_str(mode);
        out.push('\n');
    }
    if let Some(include_tek) = c.auto_engrams_include_tek {
        out.push_str(ark_contracts::paths::LIVE_AUTO_ENGRAMS_TEK_KEY);
        out.push('=');
        out.push_str(if include_tek { "true" } else { "false" });
        out.push('\n');
    }
    out
}

/// Whether a setting key genuinely cannot be hot-reloaded and requires a map restart.
/// Derived directly from the PDB-verified `settings.json` catalog (`apply_mode == "restart"`).
pub fn setting_needs_restart(key: &str) -> bool {
    let name = key.rsplit('|').next().unwrap_or(key);
    catalog()
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(name))
        .map(|s| s.apply_mode == "restart" || s.apply_mode.is_empty())
        .unwrap_or(true)
}

/// Every [ServerSettings] setting and the mod list for `map`, as `?Key=Value` map URL options.
fn server_settings_url(c: &Config, map: &str) -> String {
    let eff = c.effective_settings(map);
    let mods = c.mods.clone();
    let mut url = String::new();
    for (k, v) in &eff {
        let mut p = k.splitn(3, '|');
        if p.next() == Some(GUS) && p.next() == Some(SERVER_SETTINGS) {
            let name = p.next().unwrap_or("");
            url += &format!("?{name}={v}");
        }
    }
    if !mods.is_empty() {
        url += &format!("?ActiveMods={}?GameModIds={}", mods.join(","), mods.join(","));
    }
    url
}
/// The script one map's systemd unit runs (`start.sh`): delegates to `ark supervise <map>`
/// so background-prepared handovers swap the server process inside the same unit & cgroup.
pub fn start_script(c: &Config, m: &MapInfo) -> String {
    let ark_bin = c.ark_dir.join("bin/ark");
    let run_sh = c.run_server_script(&m.map);
    format!(
        "#!/bin/sh\n# Written from server.json; change settings on the website or in that file, not here.\n\
         if [ -x '{ark}' ]; then\n\
           export ARK_CONFIG='{cfg}'\n\
           exec '{ark}' supervise '{map}'\n\
         fi\n\
         exec '{run}'\n",
        ark = ark_bin.display(),
        cfg = c.ark_dir.join("private.json").display(),
        map = m.map,
        run = run_sh.display(),
    )
}

/// Dino Books ships inside OpenARK and is not on the Workshop: its files are copied into `Content/Mods`.
pub const DINO_BOOKS_MOD_ID: &str = "999000095";

/// True when every configured mod (cluster mods + custom map mods) already has its unpacked
/// `<id>.mod` manifest in `ShooterGame/Content/Mods/`, meaning `modinstall::ensure_installed`
/// already handled SteamCMD and `-automanagedmods` would only waste 6-12 s per boot.
pub fn mods_all_installed(c: &Config) -> bool {
    let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
    c.all_mod_ids()
        .iter()
        .all(|id| mods_dir.join(format!("{id}.mod")).exists())
}

/// The inner script `ark supervise <map>` spawns for both live and standby server processes.
pub fn run_server_script(c: &Config, m: &MapInfo) -> String {
    let g = &c.game;
    let (port, query, rcon) = ports(g, m.index);
    let mut url = format!(
        "{}?listen?SessionName={} - {}?MaxPlayers={}?Port={port}?QueryPort={query}?RCONEnabled=True?RCONPort={rcon}?ServerAdminPassword={}",
        m.map, g.session_name, m.title, g.max_players, g.admin_password,
    );
    if !g.server_password.is_empty() {
        url += &format!("?ServerPassword={}", g.server_password);
    }
    url += &server_settings_url(c, &m.map);
    let cluster = format!("-clusterid={} -ClusterDirOverride={} -NoTransferFromFiltering", c.cluster_id, c.cluster_dir().display());
    let mut args = vec!["-server".to_string(), format!("-log={}.log", m.map), "-FORCELOGFLUSH".into(), "-NoBattlEye".into(), format!("-AltSaveDirectoryName={}", m.map), "-ConfigsUseAltDir".into(), cluster];
    if !c.all_mod_ids().is_empty() && !mods_all_installed(c) {
        // Fallback only when a mod's `<id>.mod` has not yet been unpacked by `modinstall::ensure_installed`.
        args.push("-automanagedmods".into());
    }
    if let Some(id) = &m.mod_id {
        args.push(format!("-MapModID={id}"));
    }
    if g.low_tick_when_empty {
        args.push("-nitradotest2".into());
    }
    if c.ark_whitelist_enabled {
        args.push("-exclusivejoin".into());
    }
    args.extend(g.extra_args.split_whitespace().map(String::from));
    format!(
        "#!/bin/sh\n# Written from server.json; change settings on the website or in that file, not here.\n\
         cd '{}' || exit 1\n\
         # Production safety gate + per-map isolated libraries (enables canary rollout & automatic rollback).\n\
         export ARKFIX_PROD=1\n\
         export ARKFIX_MAP='{map}'\n\
         export ARKFIX_GATE_DIR='{gate}'\n\
         export ARKFIX_LIVE_SETTINGS='{live}'\n\
         LIVEMODS_SO='{map_livemods}'\n\
         [ -f \"$LIVEMODS_SO\" ] || LIVEMODS_SO='{bin_livemods}'\n\
         export ARKFIX_LIVEMODS=\"$LIVEMODS_SO\"\n\
         ARKFIX_SO='{map_arkfix}'\n\
         [ -f \"$ARKFIX_SO\" ] || ARKFIX_SO='{bin_arkfix}'\n\
         [ -f \"$ARKFIX_SO\" ] && export LD_PRELOAD=\"$ARKFIX_SO${{LD_PRELOAD:+:$LD_PRELOAD}}\"\n\
         # Modern jemalloc + -ansimalloc returns freed map-load buffers to the OS (~29% less RAM).\n\
         ALLOC_FLAG=\"\"\n\
         if [ -f /usr/lib/x86_64-linux-gnu/libjemalloc.so.2 ]; then\n\
           export LD_PRELOAD=\"/usr/lib/x86_64-linux-gnu/libjemalloc.so.2${{LD_PRELOAD:+:$LD_PRELOAD}}\"\n\
           export MALLOC_CONF=\"${{MALLOC_CONF:-dirty_decay_ms:0,muzzy_decay_ms:0,narenas:2,tcache_max:4096}}\"\n\
           ALLOC_FLAG=\"-ansimalloc\"\n\
         fi\n\
         # Line-buffer stdout/stderr so Saved/Logs/<map>.log streams live instead of buffering 8 KB.\n\
         if [ -x /usr/bin/stdbuf ]; then\n\
           exec /usr/bin/stdbuf -oL -eL ./ShooterGameServer '{url}' $ALLOC_FLAG {}\n\
         fi\n\
         exec ./ShooterGameServer '{url}' $ALLOC_FLAG {}\n",
        c.server_exe().parent().unwrap().display(),
        args.join(" "),
        args.join(" "),
        map = m.map,
        gate = c.gate_dir().display(),
        live = c.live_settings_file(&m.map).display(),
        map_livemods = c.map_livemods_so(&m.map).display(),
        bin_livemods = c.ark_dir.join("bin/liblivemods.so").display(),
        map_arkfix = c.map_arkfix_so(&m.map).display(),
        bin_arkfix = c.ark_dir.join("bin/libarkfix.so").display(),
    )
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Dec 28: the settings page said eggs hatch at 40x while the game ran ARK's official weekend 2x.
    #[test]
    fn no_map_is_started_with_arks_own_dynamic_config() {
        let mut v = serde_json::to_value(sample_config()).unwrap();
        v["settings"]["GameUserSettings.ini|ServerSettings|CustomDynamicConfigUrl"] = "http://x/y.ini".into();
        v["map_settings"] = serde_json::json!({ "TheIsland": { "GameUserSettings.ini|ServerSettings|customdynamicconfigurl": "http://x/y.ini" } });
        v["game"]["extra_args"] = "-servergamelog -UseDynamicConfig -nohitchdetection".into();
        let c = Config::from_json(&v.to_string()).unwrap();
        for m in c.cluster_maps() {
            let script = run_server_script(&c, &m).to_ascii_lowercase();
            assert!(!script.contains("dynamicconfig"), "{}: {script}", m.map);
            assert!(script.contains("-servergamelog -nohitchdetection"));
        }
    }

    /// Jon 2026-12-07: "when i add a mod i want it for all". A per-map mod list (`map_mods`)
    /// once left five maps running older mod lists than The Island; it must not come back.
    #[test]
    fn every_map_runs_the_one_mod_list() {
        let mut v = serde_json::to_value(sample_config()).unwrap();
        assert!(v.get("map_mods").is_none(), "the server file grew a per-map mod list again: keep one `mods` list every map runs");
        v["mods"] = serde_json::json!(["1404697612", "1967741708"]);
        v["map_mods"] = serde_json::json!({ "TheIsland": ["1404697612", "2863707757"], "Ragnarok": ["1428596566"] });
        let c = Config::from_json(&v.to_string()).unwrap();
        assert_eq!(c.mods, ["1404697612", "1967741708", "1428596566", "2863707757"]);
        assert!(serde_json::to_value(&c).unwrap().get("map_mods").is_none());
        for m in ["TheIsland", "Ragnarok", "Gen2"] {
            assert!(server_settings_url(&c, m).contains("?GameModIds=1404697612,1967741708,1428596566,2863707757"), "{m} doesn't run every mod");
        }
    }

    #[test]
    fn a_mod_taken_out_after_a_crash_leaves_both_files_whole() {
        let dir = std::env::temp_dir().join(format!("ark-two-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut private = serde_json::to_value(sample_config()).unwrap();
        for k in ["mods", "maps", "settings"] {
            private.as_object_mut().unwrap().remove(k);
        }
        private["settings"] = serde_json::json!({ "GameUserSettings.ini|ServerSettings|SpectatorPassword": "eye" });
        let hatch = "Game.ini|/script/shootergame.shootergamemode|EggHatchSpeedMultiplier";
        let server = serde_json::json!({ "about": "x", "run": ["TheIsland"], "maps": ["TheIsland"], "mods": ["1", "2"], "settings": { hatch: "120.0" } });
        std::fs::write(dir.join("private.json"), private.to_string()).unwrap();
        std::fs::write(dir.join("server.json"), server.to_string()).unwrap();
        // The map's own unit still names the old single file.
        let old = dir.join("panel.json");
        let mut c = Config::load(&old).unwrap();
        assert_eq!((c.mods.len(), c.settings[hatch].as_str(), c.settings.len(), c.game.admin_password.as_str()), (2, "120.0", 2, "admin"));
        c.mods.retain(|m| m != "2");
        c.save(&old).unwrap();
        let read = |n: &str| serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(dir.join(n)).unwrap()).unwrap();
        let mut want = server.clone();
        want["mods"] = serde_json::json!(["1"]);
        assert_eq!(read("server.json"), want);
        assert_eq!(read("private.json")["settings"].as_object().unwrap().len(), 1);
        assert!(!old.exists() && read("private.json").get("mods").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    pub fn sample_config() -> Config {
        Config {
            listen: "127.0.0.1:8080".into(),
            public_host: "example.com".into(),
            ark_dir: PathBuf::from("/srv/ark"),
            steamcmd: PathBuf::from("/srv/ark/steamcmd/steamcmd.sh"),
            cluster_id: "ark-test".into(),
            owner_password: String::new(),
            friend_password: String::new(),
            owner_emails: vec![],
            friend_emails: vec![],
            roles_on: false,
            people: vec![],
            allow_password_login: Some(false),
            friends_can_use_console: true,
            game: Game::new("pw".into(), "admin".into()),
            maps: vec!["TheIsland".into(), "Ragnarok".into()],
            custom_maps: vec![],
            mods: vec![],
            hide_vanilla_reusable_engrams: true,
            hide_vanilla_splus_engrams: true,
            auto_engrams: None,
            auto_engrams_include_tek: None,
            admins: vec![],
            ark_whitelist_enabled: false,
            ark_whitelist: vec![],
            settings: BTreeMap::new(),
            map_settings: BTreeMap::new(),
            templates: vec![],
            extra_ini: BTreeMap::new(),
        }
    }

    #[test]
    fn ase_catalog_has_no_asa_ghosts_and_live_kv_excludes_restart_only() {
        let cat = catalog();
        assert!(!cat.iter().any(|s| s.name == "MaxTrainCars" || s.name == "bDisablePhotoMode" || s.name == "ArmadoggoDeathCooldown"));
        assert!(setting_needs_restart("GameUserSettings.ini|ServerSettings|serverPVE"));
        assert!(!setting_needs_restart("GameUserSettings.ini|ServerSettings|ItemStackSizeMultiplier"));
        assert!(!setting_needs_restart("GameUserSettings.ini|ServerSettings|XPMultiplier"));

        let mut c = sample_config();
        c.settings.insert(setting_key(GUS, SERVER_SETTINGS, "serverPVE"), "True".into());
        c.settings.insert(setting_key(GUS, SERVER_SETTINGS, "ItemStackSizeMultiplier"), "5.0".into());
        c.settings.insert(setting_key(GUS, SERVER_SETTINGS, "XPMultiplier"), "2.5".into());
        c.settings.insert(setting_key(GAME_INI, GAME_MODE, "PerLevelStatsMultiplier_Player[2]"), "3.0".into());
        c.map_settings.entry("TheIsland".into()).or_default().insert(setting_key(GUS, SERVER_SETTINGS, "OverrideOfficialDifficulty"), "6.0".into());

        let rag_kv = live_settings_kv(&c, "Ragnarok");
        assert!(!rag_kv.contains("serverPVE="));
        assert!(rag_kv.contains("ItemStackSizeMultiplier=5.0"));
        assert!(!rag_kv.contains("OverrideOfficialDifficulty="));
        assert!(rag_kv.contains("XPMultiplier=2.5"));
        assert!(rag_kv.contains("PerLevelStatsMultiplier_Player[2]=3.0"));

        let isl_kv = live_settings_kv(&c, "TheIsland");
        assert!(isl_kv.contains("OverrideOfficialDifficulty=6.0"));
    }

    #[test]
    fn player_food_water_oxygen_crafting_multipliers_are_in_catalog_and_live_kv() {
        let cat = catalog();
        for idx in [3, 4, 5, 11] {
            let name = format!("PerLevelStatsMultiplier_Player[{idx}]");
            let entry = cat.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("missing {name} in catalog"));
            assert_eq!(entry.apply_mode, "live", "{name} should hot-apply live");
            assert!(!setting_needs_restart(&setting_key(GAME_INI, GAME_MODE, &name)));
        }

        let mut c = sample_config();
        c.settings.insert(setting_key(GAME_INI, GAME_MODE, "PerLevelStatsMultiplier_Player[3]"), "2.0".into());
        c.settings.insert(setting_key(GAME_INI, GAME_MODE, "PerLevelStatsMultiplier_Player[4]"), "3.0".into());
        c.settings.insert(setting_key(GAME_INI, GAME_MODE, "PerLevelStatsMultiplier_Player[5]"), "3.5".into());
        c.settings.insert(setting_key(GAME_INI, GAME_MODE, "PerLevelStatsMultiplier_Player[11]"), "1.5".into());

        let kv = live_settings_kv(&c, "TheIsland");
        assert!(kv.contains("PerLevelStatsMultiplier_Player[3]=2.0"));
        assert!(kv.contains("PerLevelStatsMultiplier_Player[4]=3.0"));
        assert!(kv.contains("PerLevelStatsMultiplier_Player[5]=3.5"));
        assert!(kv.contains("PerLevelStatsMultiplier_Player[11]=1.5"));
    }

    #[test]
    fn tamed_dino_stats_build_anywhere_and_drain_settings_are_in_catalog_and_live_kv() {
        let cat = catalog();
        let mut seen = std::collections::HashSet::new();
        for s in &cat {
            let k = setting_key(&s.file, &s.section, &s.name).to_ascii_lowercase();
            assert!(seen.insert(k), "duplicate catalog entry: {}|{}|{}", s.file, s.section, s.name);
        }

        let assert_live = |file: &str, section: &str, name: &str| {
            let entry = cat
                .iter()
                .find(|s| s.name == name && s.file == file && s.section == section)
                .unwrap_or_else(|| panic!("missing {file}|{section}|{name} in catalog"));
            assert_eq!(entry.apply_mode, "live", "{name} should hot-apply live");
            assert!(!setting_needs_restart(&setting_key(file, section, name)));
        };

        for idx in 0..=11 {
            assert_live(GAME_INI, GAME_MODE, &format!("PerLevelStatsMultiplier_Player[{idx}]"));
            assert_live(GAME_INI, GAME_MODE, &format!("PlayerBaseStatMultipliers[{idx}]"));
        }
        for prefix in [
            "PerLevelStatsMultiplier_DinoTamed",
            "PerLevelStatsMultiplier_DinoTamed_Add",
            "PerLevelStatsMultiplier_DinoTamed_Affinity",
            "PerLevelStatsMultiplier_DinoWild",
        ] {
            for idx in 0..=10 {
                assert_live(GAME_INI, GAME_MODE, &format!("{prefix}[{idx}]"));
            }
        }

        let build_anywhere = [
            (GAME_INI, GAME_MODE, "bDisableStructurePlacementCollision"),
            (GAME_INI, GAME_MODE, "bIgnoreStructuresPreventionVolumes"),
            (GUS, SERVER_SETTINGS, "PvEAllowStructuresAtSupplyDrops"),
            (GUS, SERVER_SETTINGS, "AllowCaveBuildingPvE"),
            (GUS, SERVER_SETTINGS, "AllowCrateSpawnsOnTopOfStructures"),
            (GUS, SERVER_SETTINGS, "OverrideStructurePlatformPrevention"),
            (GAME_INI, GAME_MODE, "bAllowPlatformSaddleMultiFloors"),
            (GAME_INI, GAME_MODE, "bFlyerPlatformAllowUnalignedDinoBasing"),
        ];
        for (file, section, name) in build_anywhere {
            assert_live(file, section, name);
        }

        let drain_and_survival = [
            (GUS, SERVER_SETTINGS, "PlayerCharacterFoodDrainMultiplier"),
            (GUS, SERVER_SETTINGS, "PlayerCharacterWaterDrainMultiplier"),
            (GUS, SERVER_SETTINGS, "PlayerCharacterStaminaDrainMultiplier"),
            (GUS, SERVER_SETTINGS, "PlayerCharacterHealthRecoveryMultiplier"),
            (GUS, SERVER_SETTINGS, "OxygenSwimSpeedStatMultiplier"),
            (GUS, SERVER_SETTINGS, "DinoCharacterFoodDrainMultiplier"),
            (GAME_INI, GAME_MODE, "TamedDinoCharacterFoodDrainMultiplier"),
            (GUS, SERVER_SETTINGS, "DinoCharacterStaminaDrainMultiplier"),
            (GUS, SERVER_SETTINGS, "DinoCharacterHealthRecoveryMultiplier"),
            (GAME_INI, GAME_MODE, "bAllowFlyerSpeedLeveling"),
            (GUS, SERVER_SETTINGS, "AllowFlyingStaminaRecovery"),
        ];
        for (file, section, name) in drain_and_survival {
            assert_live(file, section, name);
        }

        let mut c = sample_config();
        for (name, val) in [
            ("PerLevelStatsMultiplier_DinoTamed[0]", "2.5"),
            ("PerLevelStatsMultiplier_DinoTamed[1]", "2.0"),
            ("PerLevelStatsMultiplier_DinoTamed[3]", "1.5"),
            ("PerLevelStatsMultiplier_DinoTamed[4]", "1.25"),
            ("PerLevelStatsMultiplier_DinoTamed[7]", "3.0"),
            ("PerLevelStatsMultiplier_DinoTamed[8]", "2.2"),
            ("PerLevelStatsMultiplier_DinoTamed[9]", "1.4"),
            ("PerLevelStatsMultiplier_DinoTamed_Add[0]", "1.5"),
            ("PerLevelStatsMultiplier_DinoTamed_Add[8]", "1.6"),
            ("PerLevelStatsMultiplier_DinoTamed_Affinity[0]", "1.7"),
            ("PerLevelStatsMultiplier_DinoTamed_Affinity[8]", "1.8"),
            ("bDisableStructurePlacementCollision", "True"),
            ("bIgnoreStructuresPreventionVolumes", "True"),
            ("TamedDinoCharacterFoodDrainMultiplier", "0.5"),
        ] {
            c.settings.insert(setting_key(GAME_INI, GAME_MODE, name), val.into());
        }
        for (name, val) in [
            ("PvEAllowStructuresAtSupplyDrops", "True"),
            ("AllowCaveBuildingPvE", "True"),
            ("OverrideStructurePlatformPrevention", "True"),
            ("PlayerCharacterFoodDrainMultiplier", "0.5"),
            ("PlayerCharacterWaterDrainMultiplier", "0.5"),
            ("PlayerCharacterStaminaDrainMultiplier", "0.7"),
            ("OxygenSwimSpeedStatMultiplier", "2.0"),
            ("DinoCharacterStaminaDrainMultiplier", "0.6"),
        ] {
            c.settings.insert(setting_key(GUS, SERVER_SETTINGS, name), val.into());
        }

        let kv = live_settings_kv(&c, "TheIsland");
        for expected in [
            "PerLevelStatsMultiplier_DinoTamed[0]=2.5",
            "PerLevelStatsMultiplier_DinoTamed[1]=2.0",
            "PerLevelStatsMultiplier_DinoTamed[3]=1.5",
            "PerLevelStatsMultiplier_DinoTamed[4]=1.25",
            "PerLevelStatsMultiplier_DinoTamed[7]=3.0",
            "PerLevelStatsMultiplier_DinoTamed[8]=2.2",
            "PerLevelStatsMultiplier_DinoTamed[9]=1.4",
            "PerLevelStatsMultiplier_DinoTamed_Add[0]=1.5",
            "PerLevelStatsMultiplier_DinoTamed_Add[8]=1.6",
            "PerLevelStatsMultiplier_DinoTamed_Affinity[0]=1.7",
            "PerLevelStatsMultiplier_DinoTamed_Affinity[8]=1.8",
            "bDisableStructurePlacementCollision=True",
            "bIgnoreStructuresPreventionVolumes=True",
            "PvEAllowStructuresAtSupplyDrops=True",
            "AllowCaveBuildingPvE=True",
            "OverrideStructurePlatformPrevention=True",
            "PlayerCharacterFoodDrainMultiplier=0.5",
            "PlayerCharacterWaterDrainMultiplier=0.5",
            "PlayerCharacterStaminaDrainMultiplier=0.7",
            "OxygenSwimSpeedStatMultiplier=2.0",
            "DinoCharacterStaminaDrainMultiplier=0.6",
            "TamedDinoCharacterFoodDrainMultiplier=0.5",
        ] {
            assert!(kv.contains(expected), "live_settings_kv missing {expected}");
        }
    }

    #[test]
    fn lethals_reusables_hides_verified_vanilla_engrams_when_active() {
        let mut c = sample_config();
        assert!(hide_engram_lines(&c).is_empty(), "should not emit when 1967741708 is inactive");

        c.mods.push(LETHALS_REUSABLES_MOD_ID.into());
        let lines = hide_engram_lines(&c);
        assert_eq!(lines.len(), LETHALS_REUSABLES_REPLACED_ENGRAMS.len());
        assert!(lines.iter().all(|l| l.starts_with("OverrideNamedEngramEntries=(EngramClassName=\"EngramEntry_") && l.ends_with("_C\",EngramHidden=true)")));

        // Verify key non-obvious vanilla names match real ARK assets
        let game_ini = ini_files(&c, "TheIsland").into_iter().find(|(n, _)| *n == GAME_INI).unwrap().1;
        for must_have in [
            "EngramEntry_Bola_C",
            "EngramEntry_FlareLauncher_C",
            "EngramEntry_WeaponWhip_C",
            "EngramEntry_ScubaShirt_SuitWithTank_C",
            "EngramEntry_HazardSuit_Chest_C",
            "EngramEntry_Glowstick_C",
            "EngramEntry_Fishbasket_C",
            "EngramEntry_MiracleGro_C",
            "EngramEntry_StorageBox_Balloon_C",
        ] {
            assert!(
                game_ini.contains(&format!("OverrideNamedEngramEntries=(EngramClassName=\"{must_have}\",EngramHidden=true)")),
                "Game.ini missing {must_have}"
            );
        }

        // Toggle off -> emits nothing
        c.hide_vanilla_reusable_engrams = false;
        assert!(hide_engram_lines(&c).is_empty());

        // Owner raw extra_ini override wins without duplicating
        c.hide_vanilla_reusable_engrams = true;
        c.extra_ini.insert(GAME_INI.into(), "OverrideNamedEngramEntries=(EngramClassName=\"EngramEntry_Bola_C\",EngramHidden=false)\n".into());
        let filtered = hide_engram_lines(&c);
        assert!(!filtered.iter().any(|l| l.contains("EngramEntry_Bola_C")));
        assert_eq!(filtered.len(), LETHALS_REUSABLES_REPLACED_ENGRAMS.len() - 1);
    }

    #[test]
    fn splus_hides_replaced_vanilla_and_integrated_engrams_in_game_ini_and_live_kv() {
        let mut c = sample_config();
        c.mods = vec![SPLUS_MOD_ID.into()];
        let all: Vec<&str> = SPLUS_REPLACED_VANILLA_ENGRAMS.iter().chain(SPLUS_INTEGRATED_ENGRAMS).copied().collect();
        assert_eq!((SPLUS_REPLACED_VANILLA_ENGRAMS.len(), SPLUS_INTEGRATED_ENGRAMS.len()), (225, 48));
        let unique: std::collections::HashSet<&str> = all.iter().copied().collect();
        assert_eq!(unique.len(), all.len(), "duplicate engram names");
        assert!(all.iter().all(|n| n.starts_with("EngramEntry_") && n.ends_with("_C")));
        assert_eq!(hidden_engram_classes(&c), all);

        let game_ini = ini_files(&c, "TheIsland").into_iter().find(|(n, _)| *n == GAME_INI).unwrap().1;
        let hides = |n: &str| game_ini.contains(&format!("OverrideNamedEngramEntries=(EngramClassName=\"{n}\",EngramHidden=true)"));
        // Vanilla pieces S+ replaces, and ASE's integrated S+ duplicates, are hidden...
        for n in ["EngramEntry_WoodWall_C", "EngramEntry_StorageBox_Huge_C", "EngramEntry_TekGenerator_C", "EngramEntry_DoubleDoor_Wood_C"] {
            assert!(hides(n), "Game.ini missing {n}");
        }
        // ...while S+'s own pieces and vanilla pieces S+ has no version of stay visible.
        for n in ["EngramEntry_Wall_Wood_C", "EngramEntry_DoubleDoor_WoodSP_C", "EngramEntry_WoodSign_C", "EngramEntry_PearlWall_C"] {
            assert!(!game_ini.contains(n), "{n} must stay visible");
        }

        // The live line carries the same list, in order, for running maps.
        let kv = live_settings_kv(&c, "TheIsland");
        let line = kv.lines().find(|l| l.starts_with("OpenARKHiddenEngrams=")).expect("live hidden-engrams line");
        assert_eq!(line.trim_start_matches("OpenARKHiddenEngrams=").split(',').collect::<Vec<_>>(), all);

        // With Lethal's Reusables too, the shared WaterTank engram is listed once.
        c.mods.push(LETHALS_REUSABLES_MOD_ID.into());
        assert_eq!(hidden_engram_classes(&c).len(), LETHALS_REUSABLES_REPLACED_ENGRAMS.len() + all.len() - 1);

        // Switched off: only Lethal's list remains; with no list at all the live line says `none`
        // so running maps un-hide what an earlier live apply hid.
        c.hide_vanilla_splus_engrams = false;
        assert_eq!(hidden_engram_classes(&c), LETHALS_REUSABLES_REPLACED_ENGRAMS);
        c.mods = vec![SPLUS_MOD_ID.into()];
        assert!(live_settings_kv(&c, "TheIsland").contains("\nOpenARKHiddenEngrams=none\n"));
    }

    #[test]
    fn the_mod_installer_is_never_asked_for_dino_books() {
        let mut c = sample_config();
        c.mods = vec![SPLUS_MOD_ID.into(), DINO_BOOKS_MOD_ID.into()];
        let game = ini_files(&c, "TheIsland").into_iter().find(|(name, _)| *name == GAME_INI).unwrap().1;
        assert!(game.contains(&format!("ModIDS={SPLUS_MOD_ID}")));
        assert!(!game.contains(DINO_BOOKS_MOD_ID));
        assert!(server_settings_url(&c, "TheIsland").contains(DINO_BOOKS_MOD_ID));
    }

    #[test]
    fn run_server_script_omits_automanagedmods_when_mods_are_unpacked() {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ark-cfg-mods-{}-{ns}", std::process::id()));
        let mods_dir = root.join("server/ShooterGame/Content/Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();

        let mut c = sample_config();
        c.ark_dir = root.clone();
        let info = c.map_info("TheIsland").unwrap();

        // No mods configured -> no -automanagedmods.
        let s0 = run_server_script(&c, &info);
        assert!(!s0.contains("-automanagedmods"), "empty mod list must not pass -automanagedmods");

        // Mods configured, not yet unpacked -> keeps -automanagedmods fallback.
        c.mods = vec!["761535755".into(), "569786012".into()];
        assert!(!mods_all_installed(&c));
        let s1 = run_server_script(&c, &info);
        assert!(s1.contains("-automanagedmods"), "missing .mod file should keep -automanagedmods fallback");
        assert!(s1.contains("?ActiveMods=761535755,569786012"));

        // Only one of two unpacked -> still keeps fallback.
        std::fs::write(mods_dir.join("761535755.mod"), b"mod-a").unwrap();
        assert!(!mods_all_installed(&c));
        assert!(run_server_script(&c, &info).contains("-automanagedmods"));

        // All mods unpacked by modinstall::ensure_installed -> drops redundant -automanagedmods!
        std::fs::write(mods_dir.join("569786012.mod"), b"mod-b").unwrap();
        assert!(mods_all_installed(&c));
        let s2 = run_server_script(&c, &info);
        assert!(!s2.contains("-automanagedmods"), "unpacked mods must omit redundant -automanagedmods");
        assert!(s2.contains("?ActiveMods=761535755,569786012"));
        assert!(s2.contains("?GameModIds=761535755,569786012"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn engine_ini_sets_30_min_connect_timeouts_and_tick_rate() {
        let c = sample_config();
        let engine = ini_files(&c, "TheIsland")
            .into_iter()
            .find(|(n, _)| *n == "Engine.ini")
            .expect("Engine.ini emitted")
            .1;
        assert!(
            engine.contains("[/Script/OnlineSubsystemUtils.IpNetDriver]\nInitialConnectTimeout=1800.0\nConnectionTimeout=1800.0\nNetServerMaxTickRate=120\n"),
            "unexpected Engine.ini:\n{engine}"
        );
    }

    /// A per-map value lands inside a single-quoted shell word, like a cluster-wide one.
    #[test]
    fn a_per_map_value_cannot_break_out_of_the_map_url() {
        let key = setting_key(GUS, SERVER_SETTINGS, "XPMultiplier");
        for bad in ["x'; touch /tmp/p; '", "1?ServerAdminPassword=mine", "1\nextra=1"] {
            let mut c = sample_config();
            c.map_settings.entry("TheIsland".into()).or_default().insert(key.clone(), bad.into());
            assert!(check(&c).is_err(), "check accepted a per-map {bad:?}");
        }
    }

    #[test]
    fn with_connect_timeouts_replaces_existing_and_preserves_other_sections() {
        let updated = with_connect_timeouts(
            "[/Script/OnlineSubsystemUtils.IpNetDriver]\nNetServerMaxTickRate=120\nConnectionTimeout=300.0\n\n[Core.System]\nPaths=x\n",
            CONNECT_TIMEOUT_SECS,
        );
        assert_eq!(updated.matches("InitialConnectTimeout=1800.0").count(), 1, "{updated}");
        assert_eq!(updated.matches("ConnectionTimeout=1800.0").count(), 1, "{updated}");
        assert!(!updated.contains("=300.0"), "{updated}");
        assert!(updated.contains("NetServerMaxTickRate=120"), "{updated}");
        assert!(updated.contains("[Core.System]\nPaths=x"), "{updated}");
    }

    #[test]
    fn run_server_script_wires_two_arena_jemalloc_malloc_conf() {
        let c = sample_config();
        let info = c.map_info("TheIsland").unwrap();
        let script = run_server_script(&c, &info);
        assert!(
            script.contains(r#"export MALLOC_CONF="${MALLOC_CONF:-dirty_decay_ms:0,muzzy_decay_ms:0,narenas:2,tcache_max:4096}""#),
            "run_server_script must set 2-arena jemalloc MALLOC_CONF with env override"
        );
    }
}

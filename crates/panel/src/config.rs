//! The panel's one settings file (JSON): the panel's own setup, the two login passwords
//! (hashed), which maps are in the cluster, mods, admins, and every ARK setting. It is the
//! only place settings live. Before a map starts, the panel writes the server's ini files
//! and the map's start script from it, so what ARK itself rewrites on shutdown never
//! wins over what was set in the panel.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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

/// A catalog entry; the page also reads its `kind` and `default` to draw the input.
#[derive(Deserialize)]
pub struct Setting {
    pub file: String,
    pub section: String,
    pub name: String,
    pub topic: String,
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
    #[serde(default)]
    pub allow_password_login: Option<bool>,
    pub friends_can_use_console: bool,
    pub game: Game,
    /// Official maps in the cluster, by map name.
    #[serde(default = "default_maps")]
    pub maps: Vec<String>,
    #[serde(default)]
    pub custom_maps: Vec<CustomMap>,
    /// Steam Workshop mod ids, highest priority first.
    #[serde(default)]
    pub mods: Vec<String>,
    /// Steam ids with in-game admin rights (AllowedCheaterSteamIDs.txt).
    #[serde(default)]
    pub admins: Vec<String>,
    /// Every catalog setting someone set, by `setting_key`; unset ones keep ARK's default.
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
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
    /// `-nitradotest2`: the server's own switch that drops an empty map to 3 ticks a
    /// second (docs/findings.md).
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
            low_tick_when_empty: true,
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

/// One map of the cluster: official or custom.
pub struct MapInfo {
    pub map: String,
    pub title: String,
    pub mod_id: Option<String>,
    /// Fixes its ports.
    pub index: u16,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut c: Config = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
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

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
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

    pub fn start_script(&self, map: &str) -> PathBuf {
        self.ark_dir.join("maps").join(map).join("start.sh")
    }

    pub fn live_settings_file(&self, map: &str) -> PathBuf {
        self.ark_dir.join("maps").join(map).join("live-settings.kv")
    }

    pub fn live_applied_file(&self, map: &str) -> PathBuf {
        self.ark_dir.join("maps").join(map).join("live-applied.json")
    }

    pub fn icons_dir(&self) -> PathBuf {
        self.ark_dir.join("icons")
    }

    pub fn client_dll(&self) -> PathBuf {
        self.ark_dir.join("client/d3d11.dll")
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
    for (k, v) in &c.settings {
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
pub fn ini_files(c: &Config) -> Vec<(&'static str, String)> {
    let lines = |file: &str, section: &str| -> Vec<String> {
        c.settings
            .iter()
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
    if let Some(extra) = c.extra_ini.get(GAME_INI).filter(|s| !s.trim().is_empty()) {
        game += extra.trim_end();
        game.push('\n');
    }
    let ids = c.all_mod_ids();
    if !ids.is_empty() {
        game += "\n[ModInstaller]\n";
        for id in ids {
            game += &format!("ModIDS={id}\n");
        }
    }
    let engine = format!("[/Script/OnlineSubsystemUtils.IpNetDriver]\nNetServerMaxTickRate={}\n", c.game.tick_rate);
    vec![(GUS, gus), (GAME_INI, game), ("Engine.ini", engine)]
}

/// Settings written to `live-settings.kv` for `libarkfix.so` to hot-apply directly to
/// `AShooterGameMode` and `APrimalWorldSettings` in memory without restarting the map.
/// Includes explicit defaults for unset catalog scalars so resetting a setting also reverts live.
pub fn live_settings_kv(c: &Config) -> String {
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
        if !matches!(kind, "number" | "int" | "bool") {
            continue;
        }
        let k = setting_key(file, section, name);
        let val = c.settings.get(&k).map(String::as_str).or_else(|| {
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
    out
}

/// ARK's native `-UseDynamicConfig` format served to loopback on `/internal/dynamic-config`.
pub fn dynamic_config_ini(c: &Config) -> String {
    const DYNAMIC_KEYS: &[(&str, &str)] = &[
        ("TamingSpeedMultiplier", "1.0"),
        ("HarvestAmountMultiplier", "1.0"),
        ("XPMultiplier", "1.0"),
        ("MatingIntervalMultiplier", "1.0"),
        ("MatingSpeedMultiplier", "1.0"),
        ("BabyMatureSpeedMultiplier", "1.0"),
        ("EggHatchSpeedMultiplier", "1.0"),
        ("BabyCuddleIntervalMultiplier", "1.0"),
        ("BabyImprintAmountMultiplier", "1.0"),
        ("BabyFoodConsumptionSpeedMultiplier", "1.0"),
        ("CropGrowthSpeedMultiplier", "1.0"),
        ("DinoCharacterFoodDrainMultiplier", "1.0"),
        ("StructureDamageMultiplier", "1.0"),
        ("GlobalSpoilingTimeMultiplier", "1.0"),
        ("PvEStructureDecayPeriodMultiplier", "1.0"),
        ("PvEDinoDecayPeriodMultiplier", "1.0"),
        ("CustomRecipeEffectivenessMultiplier", "1.0"),
        ("HexagonRewardMultiplier", "1.0"),
    ];
    let mut out = String::new();
    for &(name, def) in DYNAMIC_KEYS {
        let val = c
            .settings
            .iter()
            .find_map(|(k, v)| k.rsplit('|').next().filter(|n| n.eq_ignore_ascii_case(name)).map(|_| v.as_str()))
            .unwrap_or(def);
        out.push_str(&format!("{name}={val}\n"));
    }
    out
}

/// Whether a setting key genuinely cannot be hot-reloaded and requires a map restart.
pub fn setting_needs_restart(key: &str) -> bool {
    let name = key.rsplit('|').next().unwrap_or(key);
    matches!(
        name,
        "serverPVE"
            | "ItemStackSizeMultiplier"
            | "ActiveTotalConversion"
            | "MaxTamedDinos"
            | "MaxPersonalTamedDinos"
            | "OverrideMaxExperiencePointsPlayer"
            | "OverrideMaxExperiencePointsDino"
            | "bAutoUnlockAllEngrams"
            | "bOnlyAllowSpecifiedEngrams"
            | "CustomDynamicConfigUrl"
            | "CustomLiveTuningUrl"
    )
}

/// Every [ServerSettings] setting and the mod list, as `?Key=Value` map URL options.
fn server_settings_url(c: &Config) -> String {
    let mut url = String::new();
    let mut has_dyn_url = false;
    for (k, v) in &c.settings {
        let mut p = k.splitn(3, '|');
        if p.next() == Some(GUS) && p.next() == Some(SERVER_SETTINGS) {
            let name = p.next().unwrap_or("");
            if name.eq_ignore_ascii_case("CustomDynamicConfigUrl") {
                has_dyn_url = true;
            }
            url += &format!("?{name}={v}");
        }
    }
    if !has_dyn_url {
        url += &format!("?CustomDynamicConfigUrl=http://{}/internal/dynamic-config", c.listen);
    }
    if !c.mods.is_empty() {
        url += &format!("?ActiveMods={}?GameModIds={}", c.mods.join(","), c.mods.join(","));
    }
    url
}
/// The script one map's systemd unit runs: that map with the cluster's settings. The ini
/// files hold the shared settings; the URL holds what differs per map.
pub fn start_script(c: &Config, m: &MapInfo) -> String {
    let g = &c.game;
    let (port, query, rcon) = ports(g, m.index);
    let mut url = format!(
        "{}?listen?SessionName={} - {}?MaxPlayers={}?Port={port}?QueryPort={query}?RCONEnabled=True?RCONPort={rcon}?ServerAdminPassword={}",
        m.map, g.session_name, m.title, g.max_players, g.admin_password,
    );
    if !g.server_password.is_empty() {
        url += &format!("?ServerPassword={}", g.server_password);
    }
    url += &server_settings_url(c);
    let cluster = format!("-clusterid={} -ClusterDirOverride={} -NoTransferFromFiltering", c.cluster_id, c.cluster_dir().display());
    let mut args = vec!["-server".to_string(), format!("-log={}.log", m.map), "-NoBattlEye".into(), "-UseDynamicConfig".into(), format!("-AltSaveDirectoryName={}", m.map), "-ConfigsUseAltDir".into(), cluster];
    if !c.all_mod_ids().is_empty() {
        // The server downloads, installs and updates the mods itself with SteamCMD.
        args.push("-automanagedmods".into());
    }
    if let Some(id) = &m.mod_id {
        args.push(format!("-MapModID={id}"));
    }
    if g.low_tick_when_empty {
        args.push("-nitradotest2".into());
    }
    args.extend(g.extra_args.split_whitespace().map(String::from));
    format!(
        "#!/bin/sh\n# Written by ark-panel from panel.json; change settings in the panel, not here.\n\
         cd '{}' || exit 1\n\
         # The server fixes (crates/arkfix), when installed.\n\
         [ -f '{fix}' ] && export LD_PRELOAD=\"{fix}${{LD_PRELOAD:+:$LD_PRELOAD}}\"\n\
         export ARKFIX_LIVE_SETTINGS='{live}'\n\
         # Modern jemalloc + -ansimalloc returns freed map-load buffers to the OS (~29% less RAM).\n\
         ALLOC_FLAG=\"\"\n\
         if [ -f /usr/lib/x86_64-linux-gnu/libjemalloc.so.2 ]; then\n\
           export LD_PRELOAD=\"/usr/lib/x86_64-linux-gnu/libjemalloc.so.2${{LD_PRELOAD:+:$LD_PRELOAD}}\"\n\
           export MALLOC_CONF=\"${{MALLOC_CONF:-dirty_decay_ms:0,muzzy_decay_ms:0}}\"\n\
           ALLOC_FLAG=\"-ansimalloc\"\n\
         fi\n\
         exec ./ShooterGameServer '{url}' $ALLOC_FLAG {}\n",
        c.server_exe().parent().unwrap().display(),
        args.join(" "),
        fix = c.ark_dir.join("bin/libarkfix.so").display(),
        live = c.live_settings_file(&m.map).display(),
    )
}

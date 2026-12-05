//! The panel's one settings file (JSON). It holds the panel's own setup, the two login
//! passwords (hashed), and the game settings every map of the cluster is launched with.
//! Every change made in the panel is written back here; each map's start script is
//! generated from it.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Every official map a cluster can hold: (map name the server loads, name players see).
/// Their order fixes each map's ports, so it only ever grows at the end.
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

pub fn map_title(map: &str) -> &str {
    MAPS.iter().find(|(m, _)| *m == map).map(|(_, t)| *t).unwrap_or(map)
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
    /// Argon2 hashes. The owner can do everything; friends can do everything except
    /// change passwords, restore or delete backups, and change raw launch switches.
    pub owner_password: String,
    pub friend_password: String,
    pub friends_can_use_console: bool,
    pub game: Game,
}

/// Settings shared by every map of the cluster.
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
    pub pve: bool,
    pub difficulty_offset: f32,
    pub xp_multiplier: f32,
    pub taming_speed_multiplier: f32,
    pub harvest_amount_multiplier: f32,
    pub day_cycle_speed_scale: f32,
    /// Lets every creature be carried onto every map (Aberration and Genesis turn most
    /// away otherwise).
    #[serde(default = "yes")]
    pub any_creature_any_map: bool,
    /// `-nitradotest2`: the server's own switch that drops an empty map to 3 ticks a
    /// second (docs/findings.md).
    pub low_tick_when_empty: bool,
    /// Extra launch switches, owner only.
    pub extra_args: String,
}

fn yes() -> bool {
    true
}

/// Ports of one map: (game, query, RCON). The game port's next number is taken too.
pub fn ports(g: &Game, map: &str) -> (u16, u16, u16) {
    let i = MAPS.iter().position(|(m, _)| *m == map).unwrap_or(0) as u16;
    (g.port + 2 * i, g.query_port + i, g.rcon_port + i)
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    pub fn server_dir(&self) -> PathBuf {
        self.ark_dir.join("server")
    }

    pub fn server_exe(&self) -> PathBuf {
        self.server_dir().join("ShooterGame/Binaries/Linux/ShooterGameServer")
    }

    pub fn saved_dir(&self) -> PathBuf {
        self.server_dir().join("ShooterGame/Saved")
    }

    /// Each map saves its world, players and tribes in its own folder under Saved/.
    pub fn saves_dir(&self, map: &str) -> PathBuf {
        self.saved_dir().join(map)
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

    /// The systemd user unit that runs one map (an instance of `ark-map@.service`).
    pub fn unit(&self, map: &str) -> String {
        format!("ark-map@{map}.service")
    }
}

pub fn known_map(map: &str) -> bool {
    MAPS.iter().any(|(m, _)| *m == map)
}

/// Values that end up inside the server's map URL or a shell line may not break either.
pub fn check_game(g: &Game) -> Result<(), String> {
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
    for (what, v, max) in [
        ("Difficulty", g.difficulty_offset, 1.0),
        ("XP multiplier", g.xp_multiplier, 100.0),
        ("Taming speed", g.taming_speed_multiplier, 100.0),
        ("Harvest amount", g.harvest_amount_multiplier, 100.0),
        ("Day length", g.day_cycle_speed_scale, 100.0),
    ] {
        if !(0.0..=max).contains(&v) {
            return Err(format!("{what} must be between 0 and {max}"));
        }
    }
    if g.extra_args.chars().any(|c| matches!(c, '"' | '\'' | '\\' | '$' | '`' | ';' | '&' | '|' | '<' | '>' | '*' | '?' | '[' | '(' | ')') || c.is_control()) {
        return Err("Extra switches can only be plain -Words".into());
    }
    Ok(())
}

/// The script one map's systemd unit runs: that map with the cluster's settings.
pub fn start_script(c: &Config, map: &str) -> String {
    let g = &c.game;
    let (port, query, rcon) = ports(g, map);
    let mut url = format!(
        "{map}?listen?SessionName={} - {}?MaxPlayers={}?Port={port}?QueryPort={query}?RCONEnabled=True?RCONPort={rcon}?ServerAdminPassword={}\
         ?ServerPVE={}?DifficultyOffset={}?XPMultiplier={}?TamingSpeedMultiplier={}?HarvestAmountMultiplier={}?DayCycleSpeedScale={}\
         ?CrossARKAllowForeignDinoDownloads={}",
        g.session_name,
        map_title(map),
        g.max_players,
        g.admin_password,
        if g.pve { "True" } else { "False" },
        g.difficulty_offset,
        g.xp_multiplier,
        g.taming_speed_multiplier,
        g.harvest_amount_multiplier,
        g.day_cycle_speed_scale,
        if g.any_creature_any_map { "True" } else { "False" },
    );
    if !g.server_password.is_empty() {
        url += &format!("?ServerPassword={}", g.server_password);
    }
    let cluster = format!("-clusterid={} -ClusterDirOverride={} -NoTransferFromFiltering", c.cluster_id, c.cluster_dir().display());
    let mut args = vec!["-server".to_string(), format!("-log={map}.log"), "-NoBattlEye".into(), format!("-AltSaveDirectoryName={map}"), cluster];
    if g.low_tick_when_empty {
        args.push("-nitradotest2".into());
    }
    args.extend(g.extra_args.split_whitespace().map(String::from));
    format!(
        "#!/bin/sh\n# Written by ark-panel from panel.json; edit settings in the panel, not here.\n\
         cd '{}' || exit 1\nexec ./ShooterGameServer '{url}' {}\n",
        c.server_exe().parent().unwrap().display(),
        args.join(" "),
    )
}

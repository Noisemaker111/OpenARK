//! The panel's one settings file (JSON). It holds the panel's own setup, the two login
//! passwords (hashed), and the game settings the server is launched with. Every change
//! made in the panel is written back here; the launch script is generated from it.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    /// Where the panel listens; Caddy in front serves it over HTTPS.
    pub listen: String,
    /// The address players connect to, shown on the join card.
    pub public_host: String,
    /// Holds `server/` (the SteamCMD install), `backups/`, `start-server.sh`, `audit.log`.
    pub ark_dir: PathBuf,
    pub steamcmd: PathBuf,
    /// The systemd user unit that runs the server.
    pub unit: String,
    /// Which server build runs: the native Linux one, or the Windows one under Wine
    /// (it ships a PDB, so this project's profiler and DLL work on it).
    #[serde(default)]
    pub platform: Platform,
    /// Argon2 hashes. The owner can do everything; friends can do everything except
    /// change passwords, restore or delete backups, and change raw launch switches.
    pub owner_password: String,
    pub friend_password: String,
    pub friends_can_use_console: bool,
    pub game: Game,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Game {
    pub map: String,
    pub session_name: String,
    /// What friends type to join. Empty = open server.
    pub server_password: String,
    /// RCON and in-game admin password; never shown to friends.
    pub admin_password: String,
    pub max_players: u32,
    pub port: u16,
    pub query_port: u16,
    pub rcon_port: u16,
    pub pve: bool,
    pub difficulty_offset: f32,
    pub xp_multiplier: f32,
    pub taming_speed_multiplier: f32,
    pub harvest_amount_multiplier: f32,
    pub day_cycle_speed_scale: f32,
    /// `-nitradotest2`: the server's own switch that drops an empty server to 3 ticks
    /// a second (docs/findings.md).
    pub low_tick_when_empty: bool,
    /// Extra launch switches, owner only.
    pub extra_args: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Default, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    #[default]
    Linux,
    Windows,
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
        self.ark_dir.join(match self.platform {
            Platform::Linux => "server",
            Platform::Windows => "server-win",
        })
    }

    /// The server program inside the install.
    pub fn server_exe(&self) -> PathBuf {
        self.server_dir().join(match self.platform {
            Platform::Linux => "ShooterGame/Binaries/Linux/ShooterGameServer",
            Platform::Windows => "ShooterGame/Binaries/Win64/ShooterGameServer.exe",
        })
    }

    pub fn saves_dir(&self) -> PathBuf {
        self.server_dir().join("ShooterGame/Saved/SavedArks")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.ark_dir.join("backups")
    }

    pub fn server_log(&self) -> PathBuf {
        self.server_dir().join("ShooterGame/Saved/Logs/ShooterGame.log")
    }

    pub fn audit_log(&self) -> PathBuf {
        self.ark_dir.join("audit.log")
    }

    pub fn start_script(&self) -> PathBuf {
        self.ark_dir.join("start-server.sh")
    }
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
    if !g.map.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("Unknown map".into());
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

/// The script the systemd unit runs: the server with these settings in its map URL.
pub fn start_script(c: &Config) -> String {
    let g = &c.game;
    let mut url = format!(
        "{}?listen?SessionName={}?MaxPlayers={}?Port={}?QueryPort={}?RCONEnabled=True?RCONPort={}?ServerAdminPassword={}\
         ?ServerPVE={}?DifficultyOffset={}?XPMultiplier={}?TamingSpeedMultiplier={}?HarvestAmountMultiplier={}?DayCycleSpeedScale={}",
        g.map,
        g.session_name,
        g.max_players,
        g.port,
        g.query_port,
        g.rcon_port,
        g.admin_password,
        if g.pve { "True" } else { "False" },
        g.difficulty_offset,
        g.xp_multiplier,
        g.taming_speed_multiplier,
        g.harvest_amount_multiplier,
        g.day_cycle_speed_scale,
    );
    if !g.server_password.is_empty() {
        url += &format!("?ServerPassword={}", g.server_password);
    }
    let mut args = vec!["-server", "-log", "-NoBattlEye"];
    if g.low_tick_when_empty {
        args.push("-nitradotest2");
    }
    let extra: Vec<&str> = g.extra_args.split_whitespace().collect();
    args.extend(extra);
    let exe = c.server_exe();
    let dir = exe.parent().unwrap().display().to_string();
    let run = match c.platform {
        Platform::Linux => "exec ./ShooterGameServer".to_string(),
        // d3d11.dll from the exe's folder first, so this project's DLL loads when present.
        Platform::Windows => "export WINEDEBUG=-all WINEDLLOVERRIDES='d3d11=n,b'\nexec wine ShooterGameServer.exe".to_string(),
    };
    format!(
        "#!/bin/sh\n# Written by ark-panel from panel.json; edit settings in the panel, not here.\n\
         cd '{dir}' || exit 1\n{run} '{url}' {args}\n",
        args = args.join(" "),
    )
}

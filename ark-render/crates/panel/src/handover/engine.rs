//! Engine selector (`EngineKind::{Cpp, Rust}`), native Rust `ark-server` standby launcher,
//! receipt parsers (JSON/KV/legacy-PID with string-safe 64-bit Steam `OWNINGID`), `.ark` v9
//! save handoff verification, and UDP A2S `OWNINGID` cutover probing for bi-directional
//! `C++ <-> Rust` seamless handovers.

use crate::arksplit::{self, Census};
use crate::config::{Config, ports};
use crate::testmap::TestMapEntry;
use ark_contracts::kv::{atomic_write, kv_get};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const DEFAULT_RUST_SERVER_BIN: &str = "/srv/ark/bin/ark-server";
pub const ENV_ARK_ENGINE: &str = "ARK_ENGINE";
pub const ENV_RUST_SERVER_BIN: &str = "ARK_RUST_SERVER_BIN";
pub const ACTIVE_ENGINE_FILE: &str = "active-engine";

const A2S_SINGLE_HEADER: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];
const A2S_SPLIT_HEADER: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFE];

/// Server engine backing a supervised map or handover target.
///
/// Defaults to [`EngineKind::Cpp`] so existing live maps and handovers remain 100% unchanged
/// unless `--engine rust` or `ARK_ENGINE=rust` is explicitly requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineKind {
    #[default]
    Cpp,
    Rust,
}

impl EngineKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cpp => "cpp",
            Self::Rust => "rust",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cpp" | "c++" | "stock" | "shootergameserver" => Ok(Self::Cpp),
            "rust" | "ark-server" | "native" => Ok(Self::Rust),
            other => Err(format!("invalid engine '{other}'; expected 'rust' or 'cpp'")),
        }
    }

    pub fn from_env_val(env_val: Option<&str>) -> Result<Self, String> {
        match env_val.map(str::trim).filter(|s| !s.is_empty()) {
            Some(v) => Self::parse(v),
            None => Ok(Self::Cpp),
        }
    }

    /// Resolves target engine: explicit CLI `--engine` takes precedence over `ARK_ENGINE`,
    /// defaulting to [`EngineKind::Cpp`] when neither is set.
    pub fn resolve(cli: Option<Self>) -> Result<Self, String> {
        let env_val = std::env::var(ENV_ARK_ENGINE).ok();
        Self::resolve_with_env(cli, env_val.as_deref())
    }

    pub fn resolve_with_env(cli: Option<Self>, env_val: Option<&str>) -> Result<Self, String> {
        match cli {
            Some(e) => Ok(e),
            None => Self::from_env_val(env_val),
        }
    }
}

impl fmt::Display for EngineKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Resolves the `ark-server` binary path: `ARK_RUST_SERVER_BIN` env var first, then
/// `<ark_dir>/bin/ark-server` when present, defaulting to `/srv/ark/bin/ark-server`.
pub fn rust_server_bin_for(ark_dir: &Path) -> PathBuf {
    let env_val = std::env::var(ENV_RUST_SERVER_BIN).ok();
    rust_server_bin_from(env_val.as_deref(), Some(ark_dir))
}

pub fn rust_server_bin_from(env_val: Option<&str>, ark_dir: Option<&Path>) -> PathBuf {
    if let Some(v) = env_val.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(v);
    }
    if let Some(dir) = ark_dir {
        let local = dir.join("bin/ark-server");
        if local.exists() {
            return local;
        }
    }
    PathBuf::from(DEFAULT_RUST_SERVER_BIN)
}

/// Direction of a handover transition between outgoing and incoming server engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HandoverDirection {
    CppToCpp,
    CppToRust,
    RustToCpp,
    RustToRust,
}

impl HandoverDirection {
    pub fn from_engines(outgoing: EngineKind, incoming: EngineKind) -> Self {
        match (outgoing, incoming) {
            (EngineKind::Cpp, EngineKind::Cpp) => Self::CppToCpp,
            (EngineKind::Cpp, EngineKind::Rust) => Self::CppToRust,
            (EngineKind::Rust, EngineKind::Cpp) => Self::RustToCpp,
            (EngineKind::Rust, EngineKind::Rust) => Self::RustToRust,
        }
    }

    pub fn outgoing(self) -> EngineKind {
        match self {
            Self::CppToCpp | Self::CppToRust => EngineKind::Cpp,
            Self::RustToCpp | Self::RustToRust => EngineKind::Rust,
        }
    }

    pub fn incoming(self) -> EngineKind {
        match self {
            Self::CppToCpp | Self::RustToCpp => EngineKind::Cpp,
            Self::CppToRust | Self::RustToRust => EngineKind::Rust,
        }
    }

    pub fn is_cross_engine(self) -> bool {
        self.outgoing() != self.incoming()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CppToCpp => "cpp->cpp",
            Self::CppToRust => "cpp->rust",
            Self::RustToCpp => "rust->cpp",
            Self::RustToRust => "rust->rust",
        }
    }
}

/// Deterministic handover state machine phases (fail-closed before `Swapping`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoverPhase {
    Idle,
    Warming,
    Ready,
    Saving,
    Swapping,
    Live,
    Aborted,
    Failed,
}

impl HandoverPhase {
    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Idle, Self::Warming)
                | (Self::Warming, Self::Ready | Self::Aborted | Self::Failed)
                | (Self::Ready, Self::Saving | Self::Swapping | Self::Aborted | Self::Failed)
                | (Self::Saving, Self::Swapping | Self::Aborted | Self::Failed)
                | (Self::Swapping, Self::Live | Self::Failed)
        )
    }

    pub fn advance(&mut self, next: Self) -> Result<(), String> {
        if self.can_transition_to(next) {
            *self = next;
            Ok(())
        } else {
            Err(format!("illegal handover phase transition {:?} -> {:?}", *self, next))
        }
    }
}

/// Reads the supervisor's currently active engine from `hdir/active-engine` (defaults to `Cpp`
/// when absent so legacy supervised maps seamlessly report C++).
pub fn read_active_engine(hdir: &Path) -> EngineKind {
    std::fs::read_to_string(hdir.join(ACTIVE_ENGINE_FILE))
        .ok()
        .and_then(|raw| EngineKind::parse(&raw).ok())
        .unwrap_or(EngineKind::Cpp)
}

/// Atomically persists the currently active engine to `hdir/active-engine`.
pub fn write_active_engine(hdir: &Path, engine: EngineKind) -> Result<(), String> {
    atomic_write(&hdir.join(ACTIVE_ENGINE_FILE), &format!("{}\n", engine.as_str()))
}

/// Parsed CLI options for `ark handover <map|testmap> [--engine rust|cpp] [--wait-players <secs>] [--json]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoverCliArgs {
    pub target: String,
    pub engine: Option<EngineKind>,
    pub wait_players: Duration,
    pub json: bool,
}

pub const HANDOVER_USAGE: &str =
    "usage: ark handover <map|testmap> [--engine rust|cpp] [--wait-players <secs>] [--json]";

pub fn parse_handover_cli_args(args: &[String]) -> Result<HandoverCliArgs, String> {
    let mut target: Option<String> = None;
    let mut engine: Option<EngineKind> = None;
    let mut wait_players = Duration::from_secs(600);
    let mut json = false;
    let mut i = 0usize;

    while i < args.len() {
        let tok = args[i].as_str();
        if tok == "--json" {
            json = true;
            i += 1;
        } else if tok == "--engine" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| format!("missing value for '--engine'; {HANDOVER_USAGE}"))?;
            engine = Some(EngineKind::parse(val)?);
            i += 2;
        } else if let Some(val) = tok.strip_prefix("--engine=") {
            engine = Some(EngineKind::parse(val)?);
            i += 1;
        } else if tok == "--wait-players" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| format!("missing value for '--wait-players'; {HANDOVER_USAGE}"))?;
            let secs: u64 = val
                .parse()
                .map_err(|_| format!("invalid --wait-players seconds '{val}'"))?;
            wait_players = Duration::from_secs(secs);
            i += 2;
        } else if let Some(val) = tok.strip_prefix("--wait-players=") {
            let secs: u64 = val
                .parse()
                .map_err(|_| format!("invalid --wait-players seconds '{val}'"))?;
            wait_players = Duration::from_secs(secs);
            i += 1;
        } else if tok.starts_with('-') {
            return Err(format!("unknown option '{tok}'; {HANDOVER_USAGE}"));
        } else if target.is_none() {
            target = Some(tok.to_string());
            i += 1;
        } else {
            return Err(format!("unexpected extra argument '{tok}'; {HANDOVER_USAGE}"));
        }
    }

    let target = target.ok_or_else(|| HANDOVER_USAGE.to_string())?;
    Ok(HandoverCliArgs {
        target,
        engine,
        wait_players,
        json,
    })
}

/// Target for `ark supervise`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuperviseCliTarget {
    ClusterMap(String),
    TestMap(String),
}

/// Parsed CLI options for `ark supervise <map> [--engine rust|cpp]` or
/// `ark supervise --testmap <name> [--engine rust|cpp]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuperviseCliArgs {
    pub target: SuperviseCliTarget,
    pub engine: Option<EngineKind>,
}

pub const SUPERVISE_USAGE: &str =
    "usage: ark supervise <map> [--engine rust|cpp] | ark supervise --testmap <name> [--engine rust|cpp]";

pub fn parse_supervise_cli_args(args: &[String]) -> Result<SuperviseCliArgs, String> {
    let mut target: Option<SuperviseCliTarget> = None;
    let mut engine: Option<EngineKind> = None;
    let mut i = 0usize;

    while i < args.len() {
        let tok = args[i].as_str();
        if tok == "--testmap" {
            let name = args
                .get(i + 1)
                .ok_or_else(|| format!("missing testmap name; {SUPERVISE_USAGE}"))?;
            target = Some(SuperviseCliTarget::TestMap(name.clone()));
            i += 2;
        } else if tok == "--engine" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| format!("missing value for '--engine'; {SUPERVISE_USAGE}"))?;
            engine = Some(EngineKind::parse(val)?);
            i += 2;
        } else if let Some(val) = tok.strip_prefix("--engine=") {
            engine = Some(EngineKind::parse(val)?);
            i += 1;
        } else if tok.starts_with('-') {
            return Err(format!("unknown option '{tok}'; {SUPERVISE_USAGE}"));
        } else if target.is_none() {
            target = Some(SuperviseCliTarget::ClusterMap(tok.to_string()));
            i += 1;
        } else {
            return Err(format!("unexpected argument '{tok}'; {SUPERVISE_USAGE}"));
        }
    }

    let target = target.ok_or_else(|| SUPERVISE_USAGE.to_string())?;
    Ok(SuperviseCliArgs { target, engine })
}

/// Request written to `hdir/request` to ask the supervisor to spawn a standby process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandbyRequestSpec {
    pub mode: String,
    pub engine: EngineKind,
    pub warm: Option<PathBuf>,
    pub delta: Option<PathBuf>,
    pub save: Option<PathBuf>,
}

impl StandbyRequestSpec {
    /// Serializes to `hdir/request`. Preserves the exact legacy format when targeting `Cpp`
    /// with no explicit `save` override.
    pub fn format(&self) -> String {
        let mut out = format!("{}\n", self.mode);
        if self.engine != EngineKind::Cpp {
            out.push_str(&format!("engine={}\n", self.engine.as_str()));
        }
        if let Some(ref w) = self.warm {
            out.push_str(&format!("warm={}\n", w.display()));
        }
        if let Some(ref d) = self.delta {
            out.push_str(&format!("delta={}\n", d.display()));
        }
        if let Some(ref s) = self.save {
            out.push_str(&format!("save={}\n", s.display()));
        }
        out
    }

    pub fn parse(raw: &str) -> Self {
        let mut mode = "loadworld".to_string();
        let mut engine = EngineKind::Cpp;
        let mut warm = None;
        let mut delta = None;
        let mut save = None;
        for (i, line) in raw.lines().enumerate() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            if i == 0 && !t.contains('=') {
                mode = if t.eq_ignore_ascii_case("tick") {
                    "tick".to_string()
                } else {
                    "loadworld".to_string()
                };
            } else if let Some((k, v)) = t.split_once('=') {
                let v = v.trim();
                if v.is_empty() {
                    continue;
                }
                match k.trim() {
                    "engine" => {
                        if let Ok(e) = EngineKind::parse(v) {
                            engine = e;
                        }
                    }
                    "warm" => warm = Some(PathBuf::from(v)),
                    "delta" => delta = Some(PathBuf::from(v)),
                    "save" => save = Some(PathBuf::from(v)),
                    _ => {}
                }
            }
        }
        Self {
            mode,
            engine,
            warm,
            delta,
            save,
        }
    }
}

/// Payload carried through `hdir/swap` -> `hdir/go` for fresh save reload on Rust standby.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwapSignal {
    pub save: Option<PathBuf>,
    pub save_dir: Option<PathBuf>,
}

impl SwapSignal {
    pub fn format_swap(&self) -> String {
        let mut out = String::from("swap\n");
        if let Some(ref s) = self.save {
            out.push_str(&format!("save={}\n", s.display()));
        }
        if let Some(ref sd) = self.save_dir {
            out.push_str(&format!("save_dir={}\n", sd.display()));
        }
        out
    }

    pub fn format_go(&self) -> String {
        let mut out = String::from("go\n");
        if let Some(ref s) = self.save {
            out.push_str(&format!("save={}\n", s.display()));
        }
        if let Some(ref sd) = self.save_dir {
            out.push_str(&format!("save_dir={}\n", sd.display()));
        }
        out
    }

    pub fn parse(raw: &str) -> Self {
        let mut sig = Self::default();
        for line in raw.lines() {
            let t = line.trim();
            if let Some(v) = t.strip_prefix("save=") {
                let v = v.trim();
                if !v.is_empty() {
                    sig.save = Some(PathBuf::from(v));
                }
            } else if let Some(v) = t.strip_prefix("save_dir=") {
                let v = v.trim();
                if !v.is_empty() {
                    sig.save_dir = Some(PathBuf::from(v));
                }
            }
        }
        sig
    }
}

/// Complete launch specification for spawning `ark-server` (live or `--standby-dir`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustServerLaunchSpec {
    pub map_name: String,
    pub game_port: u16,
    pub query_port: u16,
    pub rcon_port: u16,
    pub active_mods: Vec<String>,
    pub alt_save_dir: Option<String>,
    pub admin_password: String,
    pub server_password: String,
    pub session_name: String,
    pub max_players: u32,
    pub bind_ip: String,
    pub content_dir: PathBuf,
    pub save_file: Option<PathBuf>,
    pub save_out: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub steam_id: Option<u64>,
    /// Panel handover state dir (`site.state_dir`): passed as `--state-dir` so `ark-server`
    /// polls `live-reconnect.txt` / `handover-players.req` / `handover-thaw.req` there.
    pub state_dir: Option<PathBuf>,
}

impl RustServerLaunchSpec {
    /// Builds a launch spec from cluster map configuration.
    pub fn from_cluster_map(c: &Config, map: &str) -> Result<Self, String> {
        let info = c
            .map_info(map)
            .ok_or_else(|| format!("no cluster map '{map}'"))?;
        let (game_port, query_port, rcon_port) = ports(&c.game, info.index);
        let save_path = c
            .map_save_file(&info.map)
            .unwrap_or_else(|| c.saved_dir().join("SavedArks").join(format!("{}.ark", info.map)));
        let save_file = save_path.is_file().then(|| save_path.clone());
        let ini_dir = c.ini_dir(&info.map);
        let config_dir = if ini_dir.is_dir() {
            Some(ini_dir)
        } else {
            let fallback = c.saved_dir().join("Config/LinuxServer");
            fallback.is_dir().then_some(fallback)
        };
        let active_mods = c
            .mods
            .iter()
            .filter(|id| crate::config::valid_mod_id(id))
            .cloned()
            .collect();
        Ok(Self {
            map_name: info.map.clone(),
            game_port,
            query_port,
            rcon_port,
            active_mods,
            alt_save_dir: Some(info.map.clone()),
            admin_password: c.game.admin_password.clone(),
            server_password: c.game.server_password.clone(),
            session_name: format!("{} - {}", c.game.session_name, info.title),
            max_players: c.game.max_players,
            bind_ip: "0.0.0.0".into(),
            content_dir: c.server_dir().join("ShooterGame/Content"),
            save_file,
            save_out: Some(save_path),
            config_dir,
            steam_id: None,
            state_dir: Some(c.map_dir(&info.map)),
        })
    }

    /// Builds a launch spec from an isolated `TestMapEntry`.
    pub fn from_testmap(c: &Config, tm: &TestMapEntry) -> Self {
        let save_path = c
            .saved_dir()
            .join(&tm.save_dir_name)
            .join(format!("{}.ark", tm.map));
        let save_file = save_path.is_file().then(|| save_path.clone());
        let tm_cfg = c
            .saved_dir()
            .join(&tm.save_dir_name)
            .join("Config/LinuxServer");
        let config_dir = if tm_cfg.join("GameUserSettings.ini").is_file() {
            Some(tm_cfg)
        } else {
            let map_ini = c.ini_dir(&tm.map);
            if map_ini.join("GameUserSettings.ini").is_file() {
                Some(map_ini)
            } else {
                let base_ini = c.saved_dir().join("Config/LinuxServer");
                if base_ini.is_dir() {
                    Some(base_ini)
                } else {
                    tm_cfg.is_dir().then_some(tm_cfg)
                }
            }
        };
        // Prefer live url.txt mods if boot_mods updated them, else registry mods.
        let url_mods = std::fs::read_to_string(tm.dir.join("url.txt"))
            .ok()
            .map(|raw| crate::mods::started_with(&format!("?{}", raw.trim())))
            .unwrap_or_default();
        let raw_mods = if !url_mods.is_empty() { &url_mods } else { &tm.mods };
        let active_mods = raw_mods
            .iter()
            .filter(|id| crate::config::valid_mod_id(id))
            .cloned()
            .collect();
        Self {
            map_name: tm.map.clone(),
            game_port: tm.game_port,
            query_port: tm.query_port,
            rcon_port: tm.rcon_port,
            active_mods,
            alt_save_dir: Some(tm.save_dir_name.clone()),
            admin_password: tm.admin_password.clone(),
            server_password: tm.server_password.clone(),
            session_name: format!("TestMap {}", tm.name),
            max_players: 10,
            bind_ip: "0.0.0.0".into(),
            content_dir: c.server_dir().join("ShooterGame/Content"),
            save_file,
            save_out: Some(save_path),
            config_dir,
            steam_id: None,
            state_dir: Some(tm.state_dir.clone()),
        }
    }

    /// Constructs the exact `ark-server` CLI argv vector accepted by `games/evolved/ark-server/src/cli.rs`.
    pub fn build_args(&self, standby_dir: Option<&Path>) -> Vec<String> {
        let mut args = Vec::with_capacity(24);
        args.push(format!("{}?listen", self.map_name));
        args.push(format!("-Port={}", self.game_port));
        args.push(format!("-QueryPort={}", self.query_port));
        args.push(format!("-RCONPort={}", self.rcon_port));
        if !self.active_mods.is_empty() {
            args.push(format!("-ActiveMods={}", self.active_mods.join(",")));
        }
        if let Some(ref alt) = self.alt_save_dir
            && !alt.is_empty()
        {
            args.push(format!("-AltSaveDirectoryName={alt}"));
        }
        if !self.admin_password.is_empty() {
            args.push(format!("-ServerAdminPassword={}", self.admin_password));
        }
        if !self.server_password.is_empty() {
            args.push(format!("-ServerPassword={}", self.server_password));
        }
        if !self.session_name.is_empty() {
            args.push(format!("-SessionName={}", self.session_name));
        }
        if self.max_players > 0 {
            args.push(format!("-MaxPlayers={}", self.max_players));
        }
        args.push("-NoBattlEye".into());
        if !self.bind_ip.is_empty() {
            args.push("--bind".into());
            args.push(self.bind_ip.clone());
        }
        if let Some(dir) = standby_dir {
            args.push("--standby-dir".into());
            args.push(dir.display().to_string());
        }
        args.push("--content-dir".into());
        args.push(self.content_dir.display().to_string());
        if let Some(ref save) = self.save_file {
            args.push("--save-file".into());
            args.push(save.display().to_string());
        }
        if let Some(ref out) = self.save_out {
            args.push("--save-out".into());
            args.push(out.display().to_string());
        }
        if let Some(ref cfg) = self.config_dir {
            args.push("--config-dir".into());
            args.push(cfg.display().to_string());
        }
        if let Some(sid) = self.steam_id
            && sid > 0
        {
            args.push("--steam-id".into());
            args.push(sid.to_string());
        }
        if let Some(ref dir) = self.state_dir
            && !dir.as_os_str().is_empty()
        {
            args.push("--state-dir".into());
            args.push(dir.display().to_string());
        }
        args
    }
}

/// Rich standby `ready` receipt parsed from either `ark-server` JSON, `arkfix` KV, or legacy `<pid>`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReadyReceipt {
    pub pid: Option<u32>,
    pub owning_id: Option<u64>,
    /// Preserves the exact decimal string for 64-bit Steam `steam_id`/`OWNINGID`.
    pub steam_id_str: Option<String>,
    pub port: Option<u16>,
    pub query_port: Option<u16>,
    pub rcon_port: Option<u16>,
    pub active_mods: Vec<u64>,
    pub rss_mb: Option<f64>,
    pub boot_ms: Option<f64>,
    pub engine: Option<EngineKind>,
}

/// Rich post-swap `live` receipt parsed from either `ark-server` JSON or `arkfix` KV.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LiveReceipt {
    pub pid: Option<u32>,
    pub owning_id: Option<u64>,
    pub steam_id_str: Option<String>,
    pub resume_ms: Option<f64>,
    pub rss_mb: Option<f64>,
    pub objects_loaded: Option<usize>,
    pub engine: Option<EngineKind>,
}

fn json_u64_and_str(v: &Value, key: &str) -> Option<(u64, String)> {
    let field = v.get(key)?;
    if let Some(s) = field.as_str() {
        let trimmed = s.trim();
        let n = trimmed.parse::<u64>().ok().filter(|&x| x > 0)?;
        Some((n, trimmed.to_string()))
    } else {
        field.as_u64().filter(|&x| x > 0).map(|n| (n, n.to_string()))
    }
}

/// Parses `hdir/ready` from:
/// 1. `ark-server` canonical JSON (`pid`, `steam_id`/`owning_id`/`OWNINGID` as string or u64,
///    `port`, `query_port`, `rcon_port`, `active_mods`, `rss_mb`, `boot_ms`, `engine`),
/// 2. `arkfix` KV (`pid=<pid>\nowning_id=<id>\n`), or
/// 3. Legacy bare `<pid>\n`.
pub fn parse_ready_receipt(raw: &str) -> ReadyReceipt {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ReadyReceipt::default();
    }
    if trimmed.starts_with('{')
        && let Ok(v) = serde_json::from_str::<Value>(trimmed)
    {
        let pid = v
            .get("pid")
            .and_then(|p| {
                p.as_u64()
                    .or_else(|| p.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            })
            .and_then(|p| u32::try_from(p).ok())
            .filter(|&p| p > 0);
        let (owning_id, steam_id_str) = match json_u64_and_str(&v, "steam_id")
            .or_else(|| json_u64_and_str(&v, "owning_id"))
            .or_else(|| json_u64_and_str(&v, "OWNINGID"))
        {
            Some((id, s)) => (Some(id), Some(s)),
            None => (None, None),
        };
        let port = v.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok());
        let query_port = v.get("query_port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok());
        let rcon_port = v.get("rcon_port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok());
        let active_mods = v
            .get("active_mods")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_u64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
                    .collect()
            })
            .unwrap_or_default();
        let rss_mb = v.get("rss_mb").and_then(Value::as_f64).filter(|f| f.is_finite());
        let boot_ms = v.get("boot_ms").and_then(Value::as_f64).filter(|f| f.is_finite());
        let engine = v
            .get("engine")
            .and_then(Value::as_str)
            .and_then(|s| EngineKind::parse(s).ok());
        return ReadyReceipt {
            pid,
            owning_id,
            steam_id_str,
            port,
            query_port,
            rcon_port,
            active_mods,
            rss_mb,
            boot_ms,
            engine,
        };
    }

    let mut out = ReadyReceipt::default();
    for line in trimmed.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            match k {
                "pid" => out.pid = v.parse::<u32>().ok().filter(|&p| p > 0),
                "owning_id" | "steam_id" | "OWNINGID" => {
                    if let Ok(id) = v.parse::<u64>()
                        && id > 0
                    {
                        out.owning_id = Some(id);
                        out.steam_id_str = Some(v.to_string());
                    }
                }
                "port" => out.port = v.parse::<u16>().ok(),
                "query_port" => out.query_port = v.parse::<u16>().ok(),
                "rcon_port" => out.rcon_port = v.parse::<u16>().ok(),
                "active_mods" => {
                    out.active_mods = v
                        .split(',')
                        .filter_map(|s| s.trim().parse::<u64>().ok())
                        .collect();
                }
                "rss_mb" => out.rss_mb = v.parse::<f64>().ok().filter(|f| f.is_finite()),
                "boot_ms" => out.boot_ms = v.parse::<f64>().ok().filter(|f| f.is_finite()),
                "engine" => out.engine = EngineKind::parse(v).ok(),
                _ => {}
            }
        } else if out.pid.is_none() {
            out.pid = t.parse::<u32>().ok().filter(|&p| p > 0);
        }
    }
    out
}

/// Parses `hdir/live` from either `ark-server` canonical JSON or `arkfix` KV.
pub fn parse_live_receipt(raw: &str) -> LiveReceipt {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return LiveReceipt::default();
    }
    if trimmed.starts_with('{')
        && let Ok(v) = serde_json::from_str::<Value>(trimmed)
    {
        let pid = v
            .get("pid")
            .and_then(|p| {
                p.as_u64()
                    .or_else(|| p.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            })
            .and_then(|p| u32::try_from(p).ok())
            .filter(|&p| p > 0);
        let (owning_id, steam_id_str) = match json_u64_and_str(&v, "owning_id")
            .or_else(|| json_u64_and_str(&v, "steam_id"))
            .or_else(|| json_u64_and_str(&v, "OWNINGID"))
        {
            Some((id, s)) => (Some(id), Some(s)),
            None => (None, None),
        };
        let resume_ms = v.get("resume_ms").and_then(Value::as_f64).filter(|f| f.is_finite());
        let rss_mb = v.get("rss_mb").and_then(Value::as_f64).filter(|f| f.is_finite());
        let objects_loaded = v
            .get("objects_loaded")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let engine = v
            .get("engine")
            .and_then(Value::as_str)
            .and_then(|s| EngineKind::parse(s).ok());
        return LiveReceipt {
            pid,
            owning_id,
            steam_id_str,
            resume_ms,
            rss_mb,
            objects_loaded,
            engine,
        };
    }

    let owning_str = kv_get(trimmed, "owning_id").or_else(|| kv_get(trimmed, "steam_id"));
    let owning_id = owning_str
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&id| id > 0);
    LiveReceipt {
        pid: kv_get(trimmed, "pid")
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|&p| p > 0),
        owning_id,
        steam_id_str: owning_id.map(|_| owning_str.unwrap_or_default().to_string()),
        resume_ms: kv_get(trimmed, "resume_ms")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite()),
        rss_mb: kv_get(trimmed, "rss_mb")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite()),
        objects_loaded: kv_get(trimmed, "objects_loaded").and_then(|v| v.parse::<usize>().ok()),
        engine: kv_get(trimmed, "engine").and_then(|v| EngineKind::parse(v).ok()),
    }
}

/// Verified pre-cutover save snapshot (`.ark` v9 census + sibling `.arkprofile`/`.arktribe` files).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SaveHandoffCensus {
    pub save_bytes: u64,
    pub objects: usize,
    pub wild_creatures: usize,
    pub tamed_creatures: usize,
    pub player_pawns: usize,
    pub items: usize,
    pub owned_other: usize,
    pub profiles: usize,
    pub tribes: usize,
}

impl SaveHandoffCensus {
    fn from_census(save_bytes: u64, c: &Census, profiles: usize, tribes: usize) -> Self {
        Self {
            save_bytes,
            objects: c.objects,
            wild_creatures: c.wild_creatures,
            tamed_creatures: c.tamed_creatures,
            player_pawns: c.player_pawns,
            items: c.items,
            owned_other: c.owned_other,
            profiles,
            tribes,
        }
    }
}

/// Verifies that `save_path` is a valid non-empty `.ark` SaveVersion 9 file, parses its object
/// census, and verifies sibling `.arkprofile` / `.arktribe` files are non-empty.
pub fn verify_save_handoff(save_path: &Path) -> Result<SaveHandoffCensus, String> {
    let meta = std::fs::metadata(save_path)
        .map_err(|e| format!("save file missing {}: {e}", save_path.display()))?;
    if meta.len() == 0 {
        return Err(format!("save file {} is empty (0 bytes)", save_path.display()));
    }
    if !arksplit::is_v9_save(save_path) {
        return Err(format!(
            "save file {} is not a valid .ark SaveVersion 9 file",
            save_path.display()
        ));
    }
    let census = arksplit::census(save_path)
        .map_err(|e| format!("failed to parse .ark v9 census {}: {e}", save_path.display()))?;

    let mut profiles = 0usize;
    let mut tribes = 0usize;
    if let Some(dir) = save_path.parent()
        && let Ok(rd) = std::fs::read_dir(dir)
    {
        for entry in rd.flatten() {
            let p = entry.path();
            match p.extension().and_then(|e| e.to_str()) {
                Some("arkprofile") => {
                    let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    if len == 0 {
                        return Err(format!("corrupt 0-byte profile file {}", p.display()));
                    }
                    profiles += 1;
                }
                Some("arktribe") => {
                    let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    if len == 0 {
                        return Err(format!("corrupt 0-byte tribe file {}", p.display()));
                    }
                    tribes += 1;
                }
                _ => {}
            }
        }
    }

    Ok(SaveHandoffCensus::from_census(
        meta.len(),
        &census,
        profiles,
        tribes,
    ))
}

/// Live UDP Steam A2S snapshot used to verify `OWNINGID` cutover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A2sProbe {
    pub server_name: String,
    pub map_name: String,
    pub game_port: u16,
    pub owning_id: u64,
    pub players: u8,
    pub max_players: u8,
    pub rules: BTreeMap<String, String>,
}

fn read_cstr(data: &[u8], pos: &mut usize) -> Option<String> {
    let start = *pos;
    let nul = data.get(start..)?.iter().position(|&b| b == 0)?;
    let s = String::from_utf8_lossy(&data[start..start + nul]).into_owned();
    *pos = start + nul + 1;
    Some(s)
}

/// Parses an `A2S_INFO` reply packet (`FF FF FF FF 49 ...`).
pub fn parse_a2s_info_packet(pkt: &[u8]) -> Option<A2sProbe> {
    if pkt.len() < 16 || pkt[..4] != A2S_SINGLE_HEADER || pkt[4] != b'I' {
        return None;
    }
    let mut pos = 6usize; // skip header (4), 'I' (1), protocol (1)
    let server_name = read_cstr(pkt, &mut pos)?;
    let map_name = read_cstr(pkt, &mut pos)?;
    let _folder = read_cstr(pkt, &mut pos)?;
    let _game = read_cstr(pkt, &mut pos)?;
    if pos + 9 > pkt.len() {
        return None;
    }
    pos += 2; // app_id
    let players = pkt[pos];
    let max_players = pkt[pos + 1];
    pos += 7; // players, max_players, bots, server_type, env, visibility, vac
    let _version = read_cstr(pkt, &mut pos)?;
    let mut game_port = 0u16;
    let mut owning_id = 0u64;
    if pos < pkt.len() {
        let edf = pkt[pos];
        pos += 1;
        if (edf & 0x80) != 0 && pos + 2 <= pkt.len() {
            game_port = u16::from_le_bytes([pkt[pos], pkt[pos + 1]]);
            pos += 2;
        }
        if (edf & 0x10) != 0 && pos + 8 <= pkt.len() {
            owning_id = u64::from_le_bytes(pkt[pos..pos + 8].try_into().ok()?);
            pos += 8;
        }
        if (edf & 0x40) != 0 && pos + 2 <= pkt.len() {
            pos += 2;
            let _ = read_cstr(pkt, &mut pos);
        }
        if (edf & 0x20) != 0 {
            let _ = read_cstr(pkt, &mut pos);
        }
        if (edf & 0x01) != 0 && pos + 8 <= pkt.len() {
            let _ = &pkt[pos..pos + 8];
        }
    }
    Some(A2sProbe {
        server_name,
        map_name,
        game_port,
        owning_id,
        players,
        max_players,
        rules: BTreeMap::new(),
    })
}

/// Parses an `A2S_RULES` reply packet (`FF FF FF FF 45 <u16 count> (k\0 v\0)*`).
pub fn parse_a2s_rules_packet(pkt: &[u8]) -> Option<BTreeMap<String, String>> {
    if pkt.len() < 7 || pkt[..4] != A2S_SINGLE_HEADER || pkt[4] != b'E' {
        return None;
    }
    let count = u16::from_le_bytes([pkt[5], pkt[6]]) as usize;
    let mut pos = 7usize;
    let mut out = BTreeMap::new();
    for _ in 0..count {
        let k = read_cstr(pkt, &mut pos)?;
        let v = read_cstr(pkt, &mut pos)?;
        out.insert(k, v);
    }
    Some(out)
}

/// Reassembles Valve Source Engine split UDP packets (`FF FF FF FE`).
pub fn reassemble_a2s_split(parts: &[Vec<u8>]) -> Option<Vec<u8>> {
    if parts.is_empty() {
        return None;
    }
    let first = &parts[0];
    if first.len() < 12 || first[..4] != A2S_SPLIT_HEADER {
        return None;
    }
    let total = usize::from(first[8]);
    if total == 0 || parts.len() < total {
        return None;
    }
    let mut ordered: Vec<Option<&[u8]>> = vec![None; total];
    for p in parts {
        if p.len() < 12 || p[..4] != A2S_SPLIT_HEADER {
            return None;
        }
        let idx = usize::from(p[9]);
        if idx >= total {
            return None;
        }
        ordered[idx] = Some(&p[12..]);
    }
    let mut merged = Vec::new();
    for chunk in ordered {
        merged.extend_from_slice(chunk?);
    }
    Some(merged)
}

fn recv_a2s_possibly_split(sock: &UdpSocket, timeout: Duration) -> Result<Vec<u8>, String> {
    let mut buf = [0u8; 4096];
    let (n, _) = sock.recv_from(&mut buf).map_err(|e| e.to_string())?;
    if n >= 4 && buf[..4] == A2S_SINGLE_HEADER {
        return Ok(buf[..n].to_vec());
    }
    if n >= 12 && buf[..4] == A2S_SPLIT_HEADER {
        let total = usize::from(buf[8]);
        let mut parts = vec![buf[..n].to_vec()];
        let deadline = Instant::now() + timeout;
        while parts.len() < total && Instant::now() < deadline {
            if let Ok((m, _)) = sock.recv_from(&mut buf) {
                parts.push(buf[..m].to_vec());
            }
        }
        return reassemble_a2s_split(&parts).ok_or_else(|| "incomplete A2S split reply".into());
    }
    Err(format!("unexpected A2S packet header ({n} B)"))
}

/// Queries `127.0.0.1:<query_port>` via UDP `A2S_INFO` + `A2S_RULES` to read `OWNINGID`.
pub fn query_a2s_owning_id(query_port: u16, timeout: Duration) -> Result<A2sProbe, String> {
    let query_addr = SocketAddr::from(([127, 0, 0, 1], query_port));
    let sock = UdpSocket::bind("127.0.0.1:0").map_err(|e| format!("bind A2S probe: {e}"))?;
    sock.set_read_timeout(Some(timeout))
        .map_err(|e| format!("set A2S read timeout: {e}"))?;

    let info_req = b"\xff\xff\xff\xffTSource Engine Query\0";
    sock.send_to(info_req, query_addr)
        .map_err(|e| format!("send A2S_INFO to {query_addr}: {e}"))?;
    let mut buf = [0u8; 4096];
    let (mut n, _) = sock
        .recv_from(&mut buf)
        .map_err(|e| format!("recv A2S_INFO from {query_addr}: {e}"))?;
    if n >= 9 && buf[..4] == A2S_SINGLE_HEADER && buf[4] == b'A' {
        let mut retry = info_req.to_vec();
        retry.extend_from_slice(&buf[5..9]);
        sock.send_to(&retry, query_addr)
            .map_err(|e| format!("resend challenged A2S_INFO: {e}"))?;
        let (n2, _) = sock
            .recv_from(&mut buf)
            .map_err(|e| format!("recv challenged A2S_INFO: {e}"))?;
        n = n2;
    }
    let mut probe = parse_a2s_info_packet(&buf[..n])
        .ok_or_else(|| format!("malformed A2S_INFO reply ({n} B) from {query_addr}"))?;

    // Fetch A2S_RULES for explicit `OWNINGID` and `MOD*_s` keys.
    let rules_probe = [0xFF, 0xFF, 0xFF, 0xFF, b'V', 0xFF, 0xFF, 0xFF, 0xFF];
    if sock.send_to(&rules_probe, query_addr).is_ok()
        && let Ok((rn, _)) = sock.recv_from(&mut buf)
    {
        let reply = if rn >= 9 && buf[..4] == A2S_SINGLE_HEADER && buf[4] == b'A' {
            let mut challenged = [0xFF, 0xFF, 0xFF, 0xFF, b'V', 0, 0, 0, 0];
            challenged[5..9].copy_from_slice(&buf[5..9]);
            if sock.send_to(&challenged, query_addr).is_ok() {
                recv_a2s_possibly_split(&sock, timeout).ok()
            } else {
                None
            }
        } else {
            Some(buf[..rn].to_vec())
        };
        if let Some(full) = reply
            && let Some(rules) = parse_a2s_rules_packet(&full)
        {
            if let Some(id) = rules.get("OWNINGID").and_then(|s| s.parse::<u64>().ok())
                && id > 0
            {
                probe.owning_id = id;
            }
            probe.rules = rules;
        }
    }

    Ok(probe)
}

/// Polls A2S on `query_port` until the server answers and (when `old_owning_id` is non-zero)
/// reports a new `OWNINGID` (matching `expected_new` when provided).
pub fn wait_for_a2s_owning_id(
    query_port: u16,
    old_owning_id: Option<u64>,
    expected_new: Option<u64>,
    timeout: Duration,
) -> Result<A2sProbe, String> {
    let deadline = Instant::now() + timeout;
    let mut last_err = String::from("no A2S reply");
    while Instant::now() < deadline {
        match query_a2s_owning_id(query_port, Duration::from_millis(200)) {
            Ok(probe) => {
                let flipped = match old_owning_id.filter(|&id| id > 0) {
                    Some(old) => probe.owning_id > 0 && probe.owning_id != old,
                    None => probe.owning_id > 0 || expected_new.is_none(),
                };
                let matches_expected = expected_new
                    .filter(|&id| id > 0)
                    .is_none_or(|want| probe.owning_id == want);
                if flipped && matches_expected {
                    return Ok(probe);
                }
                last_err = format!(
                    "A2S OWNINGID={} (old={:?}, expected={:?})",
                    probe.owning_id, old_owning_id, expected_new
                );
            }
            Err(e) => last_err = e,
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!(
        "A2S OWNINGID cutover on port {query_port} did not confirm within {} s ({last_err})",
        timeout.as_secs()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_kind_parsing_env_and_cli_precedence() {
        assert_eq!(EngineKind::default(), EngineKind::Cpp);
        assert_eq!(EngineKind::parse("rust").unwrap(), EngineKind::Rust);
        assert_eq!(EngineKind::parse("RUST").unwrap(), EngineKind::Rust);
        assert_eq!(EngineKind::parse("ark-server").unwrap(), EngineKind::Rust);
        assert_eq!(EngineKind::parse("cpp").unwrap(), EngineKind::Cpp);
        assert_eq!(EngineKind::parse("C++").unwrap(), EngineKind::Cpp);
        assert!(EngineKind::parse("python").is_err());

        // Default when both CLI and env are omitted -> Cpp
        assert_eq!(EngineKind::resolve_with_env(None, None).unwrap(), EngineKind::Cpp);
        assert_eq!(EngineKind::resolve_with_env(None, Some("  ")).unwrap(), EngineKind::Cpp);
        // Env selects Rust when CLI is omitted
        assert_eq!(EngineKind::resolve_with_env(None, Some("rust")).unwrap(), EngineKind::Rust);
        // Explicit CLI overrides env
        assert_eq!(
            EngineKind::resolve_with_env(Some(EngineKind::Cpp), Some("rust")).unwrap(),
            EngineKind::Cpp
        );
        assert_eq!(
            EngineKind::resolve_with_env(Some(EngineKind::Rust), Some("cpp")).unwrap(),
            EngineKind::Rust
        );
        // Binary path resolution
        assert_eq!(
            rust_server_bin_from(None, None),
            PathBuf::from(DEFAULT_RUST_SERVER_BIN)
        );
        assert_eq!(
            rust_server_bin_from(Some("  "), None),
            PathBuf::from(DEFAULT_RUST_SERVER_BIN)
        );
        assert_eq!(
            rust_server_bin_from(Some("/tmp/custom/ark-server"), None),
            PathBuf::from("/tmp/custom/ark-server")
        );
    }

    #[test]
    fn cli_parsers_handle_handover_and_supervise_engine_flags() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();

        let a = parse_handover_cli_args(&s(&["TheIsland"])).unwrap();
        assert_eq!(a.target, "TheIsland");
        assert_eq!(a.engine, None);
        assert_eq!(a.wait_players, Duration::from_secs(600));
        assert!(!a.json);

        let b = parse_handover_cli_args(&s(&[
            "island",
            "--engine",
            "rust",
            "--wait-players",
            "30",
            "--json",
        ]))
        .unwrap();
        assert_eq!(b.target, "island");
        assert_eq!(b.engine, Some(EngineKind::Rust));
        assert_eq!(b.wait_players, Duration::from_secs(30));
        assert!(b.json);

        let c = parse_handover_cli_args(&s(&["--engine=cpp", "tm1", "--wait-players=0"])).unwrap();
        assert_eq!(c.target, "tm1");
        assert_eq!(c.engine, Some(EngineKind::Cpp));
        assert_eq!(c.wait_players, Duration::ZERO);

        assert!(parse_handover_cli_args(&s(&["island", "--engine", "invalid"])).is_err());
        assert!(parse_handover_cli_args(&s(&["--engine", "rust"])).is_err());

        let sup1 = parse_supervise_cli_args(&s(&["TheIsland", "--engine", "rust"])).unwrap();
        assert_eq!(sup1.target, SuperviseCliTarget::ClusterMap("TheIsland".into()));
        assert_eq!(sup1.engine, Some(EngineKind::Rust));

        let sup2 = parse_supervise_cli_args(&s(&["--testmap", "rt1", "--engine=cpp"])).unwrap();
        assert_eq!(sup2.target, SuperviseCliTarget::TestMap("rt1".into()));
        assert_eq!(sup2.engine, Some(EngineKind::Cpp));
    }

    #[test]
    fn builds_exact_ark_server_standby_argv() {
        let spec = RustServerLaunchSpec {
            map_name: "TheIsland".into(),
            game_port: 7821,
            query_port: 27042,
            rcon_port: 32353,
            active_mods: vec!["731604991".into(), "2016338122".into()],
            alt_save_dir: Some("TestMap_rt".into()),
            admin_password: "secret".into(),
            server_password: "joinpw".into(),
            session_name: "TestMap rt".into(),
            max_players: 10,
            bind_ip: "0.0.0.0".into(),
            content_dir: PathBuf::from("/srv/ark/server/ShooterGame/Content"),
            save_file: Some(PathBuf::from("/srv/ark/server/ShooterGame/Saved/TestMap_rt/TheIsland.ark")),
            save_out: Some(PathBuf::from("/srv/ark/server/ShooterGame/Saved/TestMap_rt/TheIsland.ark")),
            config_dir: Some(PathBuf::from("/srv/ark/server/ShooterGame/Saved/TestMap_rt/Config/LinuxServer")),
            steam_id: Some(90200012345678901),
            state_dir: Some(PathBuf::from("/srv/ark/testmaps/rt")),
        };
        let argv = spec.build_args(Some(Path::new("/srv/ark/testmaps/rt/handover")));
        assert_eq!(argv[0], "TheIsland?listen");
        assert!(argv.contains(&"-Port=7821".to_string()));
        assert!(argv.contains(&"-QueryPort=27042".to_string()));
        assert!(argv.contains(&"-RCONPort=32353".to_string()));
        assert!(argv.contains(&"-ActiveMods=731604991,2016338122".to_string()));
        assert!(argv.contains(&"-AltSaveDirectoryName=TestMap_rt".to_string()));
        assert!(argv.contains(&"-ServerAdminPassword=secret".to_string()));
        assert!(argv.contains(&"-ServerPassword=joinpw".to_string()));
        assert!(argv.contains(&"-SessionName=TestMap rt".to_string()));
        assert!(argv.contains(&"-MaxPlayers=10".to_string()));
        assert!(argv.contains(&"-NoBattlEye".to_string()));

        let flag_val = |flag: &str| {
            argv.iter()
                .position(|x| x == flag)
                .and_then(|idx| argv.get(idx + 1))
                .cloned()
        };
        assert_eq!(flag_val("--bind").as_deref(), Some("0.0.0.0"));
        assert_eq!(
            flag_val("--standby-dir").as_deref(),
            Some("/srv/ark/testmaps/rt/handover")
        );
        assert_eq!(
            flag_val("--content-dir").as_deref(),
            Some("/srv/ark/server/ShooterGame/Content")
        );
        assert_eq!(
            flag_val("--save-file").as_deref(),
            Some("/srv/ark/server/ShooterGame/Saved/TestMap_rt/TheIsland.ark")
        );
        assert_eq!(
            flag_val("--save-out").as_deref(),
            Some("/srv/ark/server/ShooterGame/Saved/TestMap_rt/TheIsland.ark")
        );
        assert_eq!(
            flag_val("--config-dir").as_deref(),
            Some("/srv/ark/server/ShooterGame/Saved/TestMap_rt/Config/LinuxServer")
        );
        assert_eq!(flag_val("--steam-id").as_deref(), Some("90200012345678901"));
        assert_eq!(
            flag_val("--state-dir").as_deref(),
            Some("/srv/ark/testmaps/rt"),
            "ark-server must receive the panel state dir for handover polling"
        );
    }

    #[test]
    fn parses_ready_and_live_json_preserving_64bit_steam_id_and_legacy_formats() {
        // 64-bit Steam ID exceeding IEEE-754 f64 53-bit mantissa (9007199254740992)
        let sid_str = "90200012345678907";
        let ready_json = format!(
            "{{\"pid\":4242,\"steam_id\":\"{sid_str}\",\"owning_id\":\"{sid_str}\",\"OWNINGID\":\"{sid_str}\",\"port\":7821,\"query_port\":27042,\"rcon_port\":32353,\"active_mods\":[731604991,2016338122],\"rss_mb\":642.5,\"boot_ms\":4061.2,\"engine\":\"rust\",\"mode\":\"tick\"}}\n"
        );
        let r = parse_ready_receipt(&ready_json);
        assert_eq!(r.pid, Some(4242));
        assert_eq!(r.owning_id, Some(90200012345678907));
        assert_eq!(r.steam_id_str.as_deref(), Some(sid_str));
        assert_eq!(r.port, Some(7821));
        assert_eq!(r.query_port, Some(27042));
        assert_eq!(r.rcon_port, Some(32353));
        assert_eq!(r.active_mods, vec![731604991, 2016338122]);
        assert_eq!(r.rss_mb, Some(642.5));
        assert_eq!(r.boot_ms, Some(4061.2));
        assert_eq!(r.engine, Some(EngineKind::Rust));

        // JSON with only OWNINGID string key
        let owning_only = r#"{"pid":101,"OWNINGID":"18446744073709551615","engine":"rust"}"#;
        let r2 = parse_ready_receipt(owning_only);
        assert_eq!(r2.pid, Some(101));
        assert_eq!(r2.owning_id, Some(u64::MAX));
        assert_eq!(r2.steam_id_str.as_deref(), Some("18446744073709551615"));

        // Legacy panel KV format
        let r_kv = parse_ready_receipt("pid=12345\nowning_id=90200012345678907\n");
        assert_eq!(r_kv.pid, Some(12345));
        assert_eq!(r_kv.owning_id, Some(90200012345678907));
        assert_eq!(r_kv.steam_id_str.as_deref(), Some(sid_str));

        // Legacy bare PID format
        let r_pid = parse_ready_receipt("7777\n");
        assert_eq!(r_pid.pid, Some(7777));
        assert_eq!(r_pid.owning_id, None);

        // Live receipt JSON
        let live_json = format!(
            "{{\"pid\":4242,\"owning_id\":\"{sid_str}\",\"resume_ms\":388.15,\"rss_mb\":663.4,\"objects_loaded\":59314,\"engine\":\"rust\"}}\n"
        );
        let l = parse_live_receipt(&live_json);
        assert_eq!(l.pid, Some(4242));
        assert_eq!(l.owning_id, Some(90200012345678907));
        assert_eq!(l.steam_id_str.as_deref(), Some(sid_str));
        assert_eq!(l.resume_ms, Some(388.15));
        assert_eq!(l.rss_mb, Some(663.4));
        assert_eq!(l.objects_loaded, Some(59314));
        assert_eq!(l.engine, Some(EngineKind::Rust));

        // Live receipt KV
        let l_kv = parse_live_receipt("pid=99\nowning_id=90200012345678907\nresume_ms=412.5\n");
        assert_eq!(l_kv.pid, Some(99));
        assert_eq!(l_kv.owning_id, Some(90200012345678907));
        assert_eq!(l_kv.resume_ms, Some(412.5));
    }

    #[test]
    fn standby_request_and_swap_signal_roundtrip_and_preserve_legacy_cpp_format() {
        // Default C++ request omits `engine=` line for 100% legacy compatibility
        let legacy = StandbyRequestSpec {
            mode: "tick".into(),
            engine: EngineKind::Cpp,
            warm: Some(PathBuf::from("/tmp/warm.ark")),
            delta: Some(PathBuf::from("/tmp/delta.ark")),
            save: None,
        };
        let encoded = legacy.format();
        assert_eq!(encoded, "tick\nwarm=/tmp/warm.ark\ndelta=/tmp/delta.ark\n");
        assert_eq!(StandbyRequestSpec::parse(&encoded), legacy);

        // Rust request includes `engine=rust` and `save=`
        let rust_req = StandbyRequestSpec {
            mode: "tick".into(),
            engine: EngineKind::Rust,
            warm: None,
            delta: None,
            save: Some(PathBuf::from("/srv/ark/TheIsland.ark")),
        };
        let encoded_rust = rust_req.format();
        assert!(encoded_rust.contains("engine=rust\n"));
        assert_eq!(StandbyRequestSpec::parse(&encoded_rust), rust_req);

        // Swap / Go signals
        let plain = SwapSignal::default();
        assert_eq!(plain.format_swap(), "swap\n");
        assert_eq!(plain.format_go(), "go\n");
        assert_eq!(SwapSignal::parse(&plain.format_swap()), plain);

        let with_save = SwapSignal {
            save: Some(PathBuf::from("/srv/ark/TheIsland.ark")),
            save_dir: Some(PathBuf::from("/srv/ark")),
        };
        assert_eq!(SwapSignal::parse(&with_save.format_swap()), with_save);
        assert_eq!(SwapSignal::parse(&with_save.format_go()), with_save);
    }

    #[test]
    fn handover_direction_and_phase_state_machine_enforce_fail_closed_transitions() {
        let c2r = HandoverDirection::from_engines(EngineKind::Cpp, EngineKind::Rust);
        assert_eq!(c2r, HandoverDirection::CppToRust);
        assert!(c2r.is_cross_engine());
        assert_eq!(c2r.as_str(), "cpp->rust");

        let r2c = HandoverDirection::from_engines(EngineKind::Rust, EngineKind::Cpp);
        assert_eq!(r2c, HandoverDirection::RustToCpp);
        assert!(r2c.is_cross_engine());
        assert_eq!(r2c.as_str(), "rust->cpp");

        let c2c = HandoverDirection::from_engines(EngineKind::Cpp, EngineKind::Cpp);
        assert!(!c2c.is_cross_engine());

        // Legal happy path
        assert!(HandoverPhase::Idle.can_transition_to(HandoverPhase::Warming));
        assert!(HandoverPhase::Warming.can_transition_to(HandoverPhase::Ready));
        assert!(HandoverPhase::Ready.can_transition_to(HandoverPhase::Saving));
        assert!(HandoverPhase::Saving.can_transition_to(HandoverPhase::Swapping));
        assert!(HandoverPhase::Swapping.can_transition_to(HandoverPhase::Live));
        // Legal fail-closed aborts before swap and failure transitions
        assert!(HandoverPhase::Warming.can_transition_to(HandoverPhase::Aborted));
        assert!(HandoverPhase::Warming.can_transition_to(HandoverPhase::Failed));
        assert!(HandoverPhase::Ready.can_transition_to(HandoverPhase::Aborted));
        assert!(HandoverPhase::Saving.can_transition_to(HandoverPhase::Aborted));
        assert!(HandoverPhase::Swapping.can_transition_to(HandoverPhase::Failed));
        // Illegal transitions (cannot jump Idle -> Live or abort after Live)
        assert!(!HandoverPhase::Idle.can_transition_to(HandoverPhase::Live));
        assert!(!HandoverPhase::Swapping.can_transition_to(HandoverPhase::Aborted));
        assert!(!HandoverPhase::Live.can_transition_to(HandoverPhase::Aborted));
        assert!(!HandoverPhase::Failed.can_transition_to(HandoverPhase::Live));

        let mut phase = HandoverPhase::Idle;
        phase.advance(HandoverPhase::Warming).unwrap();
        phase.advance(HandoverPhase::Ready).unwrap();
        phase.advance(HandoverPhase::Saving).unwrap();
        phase.advance(HandoverPhase::Swapping).unwrap();
        phase.advance(HandoverPhase::Live).unwrap();
        assert!(phase.advance(HandoverPhase::Aborted).is_err());
    }

    #[test]
    fn parses_a2s_info_rules_and_split_packets_with_64bit_owning_id() {
        let mut info = Vec::new();
        info.extend_from_slice(&A2S_SINGLE_HEADER);
        info.push(b'I');
        info.push(17); // protocol
        info.extend_from_slice(b"OpenARK TheIsland\0TheIsland\0ark_survival_evolved\0ARK\0");
        info.extend_from_slice(&0u16.to_le_bytes()); // app_id (0 in legacy u16 slot for ARK 346110)
        info.extend_from_slice(&[2, 70, 0, b'd', b'l', 0, 0]);
        info.extend_from_slice(b"361.7\0");
        info.push(0x80 | 0x10); // EDF: port + steam_id
        info.extend_from_slice(&7821u16.to_le_bytes());
        info.extend_from_slice(&90200012345678907u64.to_le_bytes());

        let parsed = parse_a2s_info_packet(&info).expect("parse A2S_INFO");
        assert_eq!(parsed.server_name, "OpenARK TheIsland");
        assert_eq!(parsed.map_name, "TheIsland");
        assert_eq!(parsed.game_port, 7821);
        assert_eq!(parsed.owning_id, 90200012345678907);
        assert_eq!(parsed.players, 2);
        assert_eq!(parsed.max_players, 70);

        // Rules packet split across 2 Valve split packets
        let mut rules_full = Vec::new();
        rules_full.extend_from_slice(&A2S_SINGLE_HEADER);
        rules_full.push(b'E');
        rules_full.extend_from_slice(&2u16.to_le_bytes());
        rules_full.extend_from_slice(b"OWNINGID\x0090200012345678907\x00MOD0_s\x00731604991:abc\x00");

        let mid = rules_full.len() / 2;
        let mut p0 = Vec::new();
        p0.extend_from_slice(&A2S_SPLIT_HEADER);
        p0.extend_from_slice(&1u32.to_le_bytes());
        p0.extend_from_slice(&[2, 0]);
        p0.extend_from_slice(&1248u16.to_le_bytes());
        p0.extend_from_slice(&rules_full[..mid]);

        let mut p1 = Vec::new();
        p1.extend_from_slice(&A2S_SPLIT_HEADER);
        p1.extend_from_slice(&1u32.to_le_bytes());
        p1.extend_from_slice(&[2, 1]);
        p1.extend_from_slice(&1248u16.to_le_bytes());
        p1.extend_from_slice(&rules_full[mid..]);

        let merged = reassemble_a2s_split(&[p1, p0]).expect("reassemble out-of-order");
        let rules = parse_a2s_rules_packet(&merged).expect("parse rules");
        assert_eq!(rules.get("OWNINGID").map(String::as_str), Some("90200012345678907"));
        assert_eq!(rules.get("MOD0_s").map(String::as_str), Some("731604991:abc"));
    }

    #[test]
    fn active_engine_persists_and_defaults_to_cpp() {
        let dir = std::env::temp_dir().join(format!("ark-engine-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read_active_engine(&dir), EngineKind::Cpp);
        write_active_engine(&dir, EngineKind::Rust).unwrap();
        assert_eq!(read_active_engine(&dir), EngineKind::Rust);
        write_active_engine(&dir, EngineKind::Cpp).unwrap();
        assert_eq!(read_active_engine(&dir), EngineKind::Cpp);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

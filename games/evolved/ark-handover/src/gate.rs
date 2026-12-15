//! Standby Gate Protocol (`src/gate.rs`) implementing OpenARK's bi-directional `C++ <-> Rust`
//! seamless handover file/control protocol and Steam A2S `OWNINGID` cutover verification.
//!
//! File contract inside a map's handover directory (`ARKFIX_HANDOVER_DIR` / `hdir`):
//! - `standby.req` (rich JSON) and/or `request` (legacy `panel` KV lines: `<mode>\nwarm=...\ndelta=...\n`)
//! - `ready` (JSON carrying `pid`, `steam_id`/`owning_id`, `port`, `query_port`, `active_mods`,
//!   `rss_mb`, `boot_ms`, `engine`, `mode`; parser also accepts `panel`'s `pid=\nowning_id=\n` KV
//!   and bare `<pid>` receipts for seamless `C++ <-> Rust` interoperability)
//! - `go` (coordinator trigger authorizing standby to bind the live ports and load fresh state)
//! - `abort` (coordinator fail-closed trigger instructing standby to clean up and exit without binding)
//! - `live` (standby receipt written once ports are bound, delta/save is loaded, and A2S answers)
//! - `error` (written on standby failure so the coordinator fails closed immediately)
//! - `handover.lock` (exclusive OS file lock preventing concurrent handovers on the same map)
//! - `release-sockets.req` / `sockets-released` (fast socket handoff control between coordinator & outgoing node)

use crate::{atomic_write_str, now_unix_ms};
use ark_native_diag::json::{self, JsonObj, JsonValue};
use ark_server_net::a2s::{
    SINGLE_HEADER, SPLIT_HEADER, parse_a2s_info, parse_a2s_rules, reassemble_a2s_split,
};
use std::collections::BTreeMap;
use std::fs::File;
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// --- OpenARK panel handover control filenames ---
pub const STANDBY_REQ: &str = "standby.req";
pub const PANEL_REQUEST: &str = "request";
pub const HANDOVER_READY: &str = "ready";
pub const HANDOVER_GO: &str = "go";
pub const HANDOVER_ABORT: &str = "abort";
pub const HANDOVER_LIVE: &str = "live";
pub const HANDOVER_ERROR: &str = "error";
pub const HANDOVER_SWAP: &str = "swap";
pub const HANDOVER_SWAPPED: &str = "swapped";
pub const STANDBY_PID: &str = "standby.pid";
pub const HANDOVER_LOCK: &str = "handover.lock";
pub const HANDOVER_SAVE_REQ: &str = "handover-save.req";
pub const HANDOVER_SAVE_DONE: &str = "handover-save.done";
pub const HANDOVER_THAW_REQ: &str = "handover-thaw.req";
pub const LIVE_RECONNECT_TXT: &str = "live-reconnect.txt";
pub const LIVE_RECONNECT_DONE: &str = "live-reconnect.done";
pub const RELEASE_SOCKETS_REQ: &str = "release-sockets.req";
pub const SOCKETS_RELEASED: &str = "sockets-released";

// --- Standard panel / arkfix environment variables ---
pub const ENV_HANDOVER_DIR: &str = "ARKFIX_HANDOVER_DIR";
pub const ENV_HANDOVER_AT: &str = "ARKFIX_HANDOVER_AT";
pub const ENV_HANDOVER_WARM: &str = "ARKFIX_HANDOVER_WARM";
pub const ENV_HANDOVER_DELTA: &str = "ARKFIX_HANDOVER_DELTA";

/// Which dedicated server engine owns a side of a handover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoverEngine {
    /// Standalone native Rust `ark-server`.
    Rust,
    /// Stock C++ `ShooterGameServer` with `libarkfix.so` + `liblivemods.so`.
    Cpp,
}

impl HandoverEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Cpp => "cpp",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "rust" | "ark-server" | "native" => Some(Self::Rust),
            "cpp" | "c++" | "shootergameserver" | "stock" => Some(Self::Cpp),
            _ => None,
        }
    }
}

/// Direction of a seamless handover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoverDirection {
    /// Outgoing C++ `ShooterGameServer` -> Standby Rust `ark-server`.
    CppToRust,
    /// Outgoing Rust `ark-server` -> Standby C++ `ShooterGameServer`.
    RustToCpp,
    /// Outgoing Rust `ark-server` -> Standby Rust `ark-server`.
    RustToRust,
}

impl HandoverDirection {
    pub fn from_engines(outgoing: HandoverEngine, incoming: HandoverEngine) -> Self {
        match (outgoing, incoming) {
            (HandoverEngine::Cpp, HandoverEngine::Rust) => Self::CppToRust,
            (HandoverEngine::Rust, HandoverEngine::Cpp) => Self::RustToCpp,
            (HandoverEngine::Rust, HandoverEngine::Rust) => Self::RustToRust,
            // C++ -> C++ uses the same panel KV contract as RustToCpp.
            (HandoverEngine::Cpp, HandoverEngine::Cpp) => Self::RustToCpp,
        }
    }

    pub fn outgoing(self) -> HandoverEngine {
        match self {
            Self::CppToRust => HandoverEngine::Cpp,
            Self::RustToCpp | Self::RustToRust => HandoverEngine::Rust,
        }
    }

    pub fn incoming(self) -> HandoverEngine {
        match self {
            Self::CppToRust | Self::RustToRust => HandoverEngine::Rust,
            Self::RustToCpp => HandoverEngine::Cpp,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CppToRust => "cpp->rust",
            Self::RustToCpp => "rust->cpp",
            Self::RustToRust => "rust->rust",
        }
    }
}

/// Gate parking point matching `ARKFIX_HANDOVER_AT` (`panel/src/handover/mod.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StandbyMode {
    /// Pre-loads `warm.ark` (wild creatures), parks before first tick, then loads `delta.ark` on `go`.
    #[default]
    Tick,
    /// Parks right before `LoadWorld`, then loads the full fresh `.ark` save on `go`.
    LoadWorld,
}

impl StandbyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tick => "tick",
            Self::LoadWorld => "loadworld",
        }
    }

    pub fn parse(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("loadworld") {
            Self::LoadWorld
        } else {
            Self::Tick
        }
    }
}

/// Wire format for writing `ready` / `live` / request files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WireFormat {
    /// Canonical JSON (full telemetry: pid, steam_id/owning_id, port, query_port, active_mods, rss_mb, boot_ms).
    #[default]
    Json,
    /// Legacy `panel` `key=value` format (`pid=<pid>\nowning_id=<id>\n`) for unmodified C++ `panel` readers.
    PanelKv,
}

/// Deterministic state machine for a single handover attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateState {
    Idle,
    Warming,
    Ready,
    Frozen,
    Swapping,
    Live,
    Aborted,
    Failed,
}

impl GateState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Warming => "warming",
            Self::Ready => "ready",
            Self::Frozen => "frozen",
            Self::Swapping => "swapping",
            Self::Live => "live",
            Self::Aborted => "aborted",
            Self::Failed => "failed",
        }
    }

    /// Returns whether transitioning `self -> next` is legal in the handover state machine.
    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Idle, Self::Warming)
                | (Self::Warming, Self::Ready | Self::Aborted | Self::Failed)
                | (Self::Ready, Self::Frozen | Self::Swapping | Self::Aborted | Self::Failed)
                | (Self::Frozen, Self::Swapping | Self::Aborted | Self::Failed)
                | (Self::Swapping, Self::Live | Self::Failed)
        )
    }
}

/// Standby spawn request written to `hdir/standby.req` (JSON) and/or `hdir/request` (panel KV).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandbyRequest {
    pub direction: HandoverDirection,
    pub mode: StandbyMode,
    pub map_name: String,
    pub warm_save: Option<PathBuf>,
    pub delta_save: Option<PathBuf>,
    pub full_save: Option<PathBuf>,
    pub save_dir: Option<PathBuf>,
    pub port: u16,
    pub query_port: u16,
    pub rcon_port: Option<u16>,
    pub active_mods: Vec<u64>,
    pub expected_old_owning_id: Option<u64>,
    pub requested_steam_id: Option<u64>,
    pub requested_at_unix_ms: u64,
}

impl Default for StandbyRequest {
    fn default() -> Self {
        Self {
            direction: HandoverDirection::RustToRust,
            mode: StandbyMode::Tick,
            map_name: "TheIsland".into(),
            warm_save: None,
            delta_save: None,
            full_save: None,
            save_dir: None,
            port: 7777,
            query_port: 27015,
            rcon_port: Some(32330),
            active_mods: Vec::new(),
            expected_old_owning_id: None,
            requested_steam_id: None,
            requested_at_unix_ms: now_unix_ms(),
        }
    }
}

impl StandbyRequest {
    /// Encodes as canonical JSON for `hdir/standby.req`.
    pub fn to_json(&self) -> String {
        let mut o = JsonObj::new();
        o.str("direction", self.direction.as_str())
            .str("mode", self.mode.as_str())
            .str("map_name", &self.map_name)
            .u64("port", u64::from(self.port))
            .u64("query_port", u64::from(self.query_port))
            .opt_u64("rcon_port", self.rcon_port.map(u64::from))
            .raw("active_mods", &encode_u64_array(&self.active_mods))
            .u64("requested_at_unix_ms", self.requested_at_unix_ms);
        if let Some(id) = self.expected_old_owning_id {
            o.str("expected_old_owning_id", &id.to_string());
        }
        if let Some(id) = self.requested_steam_id {
            o.str("requested_steam_id", &id.to_string());
        }
        if let Some(ref p) = self.warm_save {
            o.str("warm_save", &p.to_string_lossy());
        }
        if let Some(ref p) = self.delta_save {
            o.str("delta_save", &p.to_string_lossy());
        }
        if let Some(ref p) = self.full_save {
            o.str("full_save", &p.to_string_lossy());
        }
        if let Some(ref p) = self.save_dir {
            o.str("save_dir", &p.to_string_lossy());
        }
        format!("{}\n", o.finish())
    }

    /// Encodes in `panel/src/handover/mod.rs`'s `hdir/request` line format:
    /// `<mode>\nwarm=<path>\ndelta=<path>\n`.
    pub fn to_panel_request(&self) -> String {
        let mut out = format!("{}\n", self.mode.as_str());
        if let Some(ref w) = self.warm_save {
            out.push_str(&format!("warm={}\n", w.display()));
        }
        if let Some(ref d) = self.delta_save {
            out.push_str(&format!("delta={}\n", d.display()));
        }
        out
    }

    /// Parses either JSON (`standby.req`) or `panel`'s line format (`request`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty standby request".into());
        }
        if trimmed.starts_with('{') {
            let v = json::parse(trimmed).map_err(|e| format!("parse standby.req JSON: {e}"))?;
            let dir_str = v.get_str("direction").unwrap_or("rust->rust");
            let direction = match dir_str {
                "cpp->rust" => HandoverDirection::CppToRust,
                "rust->cpp" => HandoverDirection::RustToCpp,
                _ => HandoverDirection::RustToRust,
            };
            let mode = v
                .get_str("mode")
                .map(StandbyMode::parse)
                .unwrap_or(StandbyMode::Tick);
            let map_name = v.get_str("map_name").unwrap_or("TheIsland").to_string();
            let port = v.get_u64("port").unwrap_or(7777) as u16;
            let query_port = v.get_u64("query_port").unwrap_or(27015) as u16;
            let rcon_port = v.get_u64("rcon_port").map(|p| p as u16);
            let active_mods = decode_u64_array(v.get("active_mods"));
            Ok(Self {
                direction,
                mode,
                map_name,
                warm_save: v.get_str("warm_save").map(PathBuf::from),
                delta_save: v.get_str("delta_save").map(PathBuf::from),
                full_save: v.get_str("full_save").map(PathBuf::from),
                save_dir: v.get_str("save_dir").map(PathBuf::from),
                port,
                query_port,
                rcon_port,
                active_mods,
                expected_old_owning_id: parse_json_u64(&v, "expected_old_owning_id"),
                requested_steam_id: parse_json_u64(&v, "requested_steam_id"),
                requested_at_unix_ms: parse_json_u64(&v, "requested_at_unix_ms").unwrap_or(0),
            })
        } else {
            // Parse panel's `request` line protocol (`tick\nwarm=...\ndelta=...\n`).
            let mut req = Self::default();
            for (i, line) in trimmed.lines().enumerate() {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                if i == 0 && !t.contains('=') {
                    req.mode = StandbyMode::parse(t);
                } else if let Some((k, v)) = t.split_once('=') {
                    let v = v.trim();
                    if v.is_empty() {
                        continue;
                    }
                    match k.trim() {
                        "warm" => req.warm_save = Some(PathBuf::from(v)),
                        "delta" => req.delta_save = Some(PathBuf::from(v)),
                        "full" => req.full_save = Some(PathBuf::from(v)),
                        "save_dir" => req.save_dir = Some(PathBuf::from(v)),
                        "map" | "map_name" => req.map_name = v.to_string(),
                        "port" => {
                            if let Ok(p) = v.parse::<u16>() {
                                req.port = p;
                            }
                        }
                        "query_port" => {
                            if let Ok(p) = v.parse::<u16>() {
                                req.query_port = p;
                            }
                        }
                        "rcon_port" => {
                            if let Ok(p) = v.parse::<u16>() {
                                req.rcon_port = Some(p);
                            }
                        }
                        "active_mods" => {
                            req.active_mods = v
                                .split(',')
                                .filter_map(|s| s.trim().parse::<u64>().ok())
                                .collect();
                        }
                        _ => {}
                    }
                }
            }
            Ok(req)
        }
    }

    /// Loads a standby request from `hdir` (`standby.req` preferred, falling back to `request`)
    /// merged with `ARKFIX_HANDOVER_*` environment variables when set.
    pub fn load_from_dir_and_env(hdir: &Path) -> Result<Self, String> {
        let mut req = if let Ok(raw) = std::fs::read_to_string(hdir.join(STANDBY_REQ)) {
            Self::parse(&raw)?
        } else if let Ok(raw) = std::fs::read_to_string(hdir.join(PANEL_REQUEST)) {
            Self::parse(&raw)?
        } else {
            Self::default()
        };
        if let Ok(at) = std::env::var(ENV_HANDOVER_AT)
            && !at.trim().is_empty()
        {
            req.mode = StandbyMode::parse(&at);
        }
        if let Ok(w) = std::env::var(ENV_HANDOVER_WARM)
            && !w.trim().is_empty()
        {
            req.warm_save = Some(PathBuf::from(w));
        }
        if let Ok(d) = std::env::var(ENV_HANDOVER_DELTA)
            && !d.trim().is_empty()
        {
            req.delta_save = Some(PathBuf::from(d));
        }
        Ok(req)
    }
}

/// Receipt written by the standby server to `hdir/ready` once warmed and parked at the gate.
///
/// Supports three wire formats transparently on parse:
/// 1. Canonical JSON with `pid`, `steam_id`, `owning_id`/`OWNINGID`, `port`, `query_port`,
///    `active_mods`, `rss_mb`, `boot_ms`, `engine`, `mode`.
/// 2. OpenARK `panel` KV format (`pid=<pid>\nowning_id=<id>\n`) written by C++ `libarkfix.so`.
/// 3. Legacy bare `<pid>\n`.
#[derive(Clone, Debug, PartialEq)]
pub struct ReadyReceipt {
    pub pid: u32,
    pub steam_id: u64,
    pub port: u16,
    pub query_port: u16,
    pub rcon_port: Option<u16>,
    pub active_mods: Vec<u64>,
    pub rss_mb: f64,
    pub boot_ms: f64,
    pub engine: HandoverEngine,
    pub mode: StandbyMode,
}

impl ReadyReceipt {
    /// Returns the server's Steam `OWNINGID` (same value as `steam_id`, non-zero when logged on).
    pub fn owning_id(&self) -> Option<u64> {
        (self.steam_id > 0).then_some(self.steam_id)
    }

    /// Serializes to canonical `ready` JSON (64-bit Steam IDs encoded as decimal strings to avoid
    /// IEEE-754 `f64` 53-bit truncation in JSON/JS parsers).
    pub fn to_json(&self) -> String {
        let mut o = JsonObj::new();
        let sid = self.steam_id.to_string();
        o.u64("pid", u64::from(self.pid))
            .str("steam_id", &sid)
            .str("owning_id", &sid)
            .str("OWNINGID", &sid)
            .u64("port", u64::from(self.port))
            .u64("query_port", u64::from(self.query_port))
            .opt_u64("rcon_port", self.rcon_port.map(u64::from))
            .raw("active_mods", &encode_u64_array(&self.active_mods))
            .f64("rss_mb", round2(self.rss_mb))
            .f64("boot_ms", round2(self.boot_ms))
            .str("engine", self.engine.as_str())
            .str("mode", self.mode.as_str());
        format!("{}\n", o.finish())
    }

    /// Serializes to `panel/src/handover/mod.rs`'s `pid=...\nowning_id=...\n` KV format so an
    /// unmodified C++ `panel` supervisor can parse it directly.
    pub fn to_panel_kv(&self) -> String {
        let mut out = format!("pid={}\n", self.pid);
        if self.steam_id > 0 {
            out.push_str(&format!("owning_id={}\n", self.steam_id));
        }
        out.push_str(&format!("port={}\nquery_port={}\n", self.port, self.query_port));
        if let Some(rp) = self.rcon_port {
            out.push_str(&format!("rcon_port={rp}\n"));
        }
        if !self.active_mods.is_empty() {
            let csv: Vec<String> = self.active_mods.iter().map(ToString::to_string).collect();
            out.push_str(&format!("active_mods={}\n", csv.join(",")));
        }
        out.push_str(&format!(
            "rss_mb={:.2}\nboot_ms={:.2}\nengine={}\nmode={}\n",
            self.rss_mb,
            self.boot_ms,
            self.engine.as_str(),
            self.mode.as_str()
        ));
        out
    }

    /// Parses `hdir/ready` from JSON, `panel` KV (`pid=...\nowning_id=...`), or bare `<pid>`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty ready receipt".into());
        }
        if trimmed.starts_with('{') {
            let v = json::parse(trimmed).map_err(|e| format!("parse ready JSON: {e}"))?;
            let pid = v
                .get_u64("pid")
                .and_then(|p| u32::try_from(p).ok())
                .filter(|&p| p > 0)
                .ok_or_else(|| "ready JSON missing positive pid".to_string())?;
            let steam_id = parse_json_u64(&v, "steam_id")
                .or_else(|| parse_json_u64(&v, "owning_id"))
                .or_else(|| parse_json_u64(&v, "OWNINGID"))
                .unwrap_or(0);
            let port = v.get_u64("port").unwrap_or(0) as u16;
            let query_port = v.get_u64("query_port").unwrap_or(0) as u16;
            let rcon_port = v.get_u64("rcon_port").map(|p| p as u16);
            let active_mods = decode_u64_array(v.get("active_mods"));
            let rss_mb = v.get_f64("rss_mb").unwrap_or(0.0);
            let boot_ms = v.get_f64("boot_ms").unwrap_or(0.0);
            let engine = v
                .get_str("engine")
                .and_then(HandoverEngine::parse)
                .unwrap_or(HandoverEngine::Rust);
            let mode = v
                .get_str("mode")
                .map(StandbyMode::parse)
                .unwrap_or(StandbyMode::Tick);
            return Ok(Self {
                pid,
                steam_id,
                port,
                query_port,
                rcon_port,
                active_mods,
                rss_mb,
                boot_ms,
                engine,
                mode,
            });
        }

        // Panel KV or legacy single-line `<pid>` format.
        let mut pid: Option<u32> = None;
        let mut steam_id: u64 = 0;
        let mut port: u16 = 0;
        let mut query_port: u16 = 0;
        let mut rcon_port: Option<u16> = None;
        let mut active_mods = Vec::new();
        let mut rss_mb = 0.0;
        let mut boot_ms = 0.0;
        let mut engine = HandoverEngine::Cpp;
        let mut mode = StandbyMode::Tick;

        for line in trimmed.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = t.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                match k {
                    "pid" => pid = v.parse::<u32>().ok().filter(|&p| p > 0),
                    "owning_id" | "steam_id" | "OWNINGID" => {
                        if let Ok(id) = v.parse::<u64>() {
                            steam_id = id;
                        }
                    }
                    "port" => {
                        if let Ok(p) = v.parse::<u16>() {
                            port = p;
                        }
                    }
                    "query_port" => {
                        if let Ok(p) = v.parse::<u16>() {
                            query_port = p;
                        }
                    }
                    "rcon_port" => {
                        if let Ok(p) = v.parse::<u16>() {
                            rcon_port = Some(p);
                        }
                    }
                    "active_mods" => {
                        active_mods = v
                            .split(',')
                            .filter_map(|s| s.trim().parse::<u64>().ok())
                            .collect();
                    }
                    "rss_mb" => {
                        if let Ok(r) = v.parse::<f64>()
                            && r.is_finite()
                        {
                            rss_mb = r;
                        }
                    }
                    "boot_ms" => {
                        if let Ok(b) = v.parse::<f64>()
                            && b.is_finite()
                        {
                            boot_ms = b;
                        }
                    }
                    "engine" => {
                        if let Some(e) = HandoverEngine::parse(v) {
                            engine = e;
                        }
                    }
                    "mode" => mode = StandbyMode::parse(v),
                    _ => {}
                }
            } else if pid.is_none() {
                pid = t.parse::<u32>().ok().filter(|&p| p > 0);
            }
        }

        let pid = pid.ok_or_else(|| format!("ready receipt missing valid pid: '{trimmed}'"))?;
        Ok(Self {
            pid,
            steam_id,
            port,
            query_port,
            rcon_port,
            active_mods,
            rss_mb,
            boot_ms,
            engine,
            mode,
        })
    }
}

/// Receipt written to `hdir/live` once the standby has taken over sockets and loaded fresh state.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveReceipt {
    pub pid: u32,
    pub owning_id: u64,
    pub resume_ms: f64,
    pub port: u16,
    pub query_port: u16,
    pub rcon_port: Option<u16>,
    pub rss_mb: f64,
    pub objects_loaded: usize,
    pub engine: HandoverEngine,
}

impl LiveReceipt {
    pub fn to_json(&self) -> String {
        let mut o = JsonObj::new();
        let oid = self.owning_id.to_string();
        o.u64("pid", u64::from(self.pid))
            .str("owning_id", &oid)
            .str("steam_id", &oid)
            .f64("resume_ms", round2(self.resume_ms))
            .u64("port", u64::from(self.port))
            .u64("query_port", u64::from(self.query_port))
            .opt_u64("rcon_port", self.rcon_port.map(u64::from))
            .f64("rss_mb", round2(self.rss_mb))
            .u64("objects_loaded", self.objects_loaded as u64)
            .str("engine", self.engine.as_str());
        format!("{}\n", o.finish())
    }

    pub fn to_panel_kv(&self) -> String {
        format!(
            "pid={}\nowning_id={}\nresume_ms={:.2}\n",
            self.pid, self.owning_id, self.resume_ms
        )
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty live receipt".into());
        }
        if trimmed.starts_with('{') {
            let v = json::parse(trimmed).map_err(|e| format!("parse live JSON: {e}"))?;
            let pid = v
                .get_u64("pid")
                .and_then(|p| u32::try_from(p).ok())
                .filter(|&p| p > 0)
                .ok_or_else(|| "live JSON missing positive pid".to_string())?;
            let owning_id = parse_json_u64(&v, "owning_id")
                .or_else(|| parse_json_u64(&v, "steam_id"))
                .unwrap_or(0);
            let resume_ms = v.get_f64("resume_ms").unwrap_or(0.0);
            let port = v.get_u64("port").unwrap_or(0) as u16;
            let query_port = v.get_u64("query_port").unwrap_or(0) as u16;
            let rcon_port = v.get_u64("rcon_port").map(|p| p as u16);
            let rss_mb = v.get_f64("rss_mb").unwrap_or(0.0);
            let objects_loaded = v.get_u64("objects_loaded").unwrap_or(0) as usize;
            let engine = v
                .get_str("engine")
                .and_then(HandoverEngine::parse)
                .unwrap_or(HandoverEngine::Rust);
            return Ok(Self {
                pid,
                owning_id,
                resume_ms,
                port,
                query_port,
                rcon_port,
                rss_mb,
                objects_loaded,
                engine,
            });
        }

        let mut pid = None;
        let mut owning_id = 0u64;
        let mut resume_ms = 0.0f64;
        for line in trimmed.lines() {
            if let Some((k, v)) = line.trim().split_once('=') {
                match k.trim() {
                    "pid" => pid = v.trim().parse::<u32>().ok().filter(|&p| p > 0),
                    "owning_id" | "steam_id" => {
                        if let Ok(id) = v.trim().parse::<u64>() {
                            owning_id = id;
                        }
                    }
                    "resume_ms" => {
                        if let Ok(ms) = v.trim().parse::<f64>()
                            && ms.is_finite()
                        {
                            resume_ms = ms;
                        }
                    }
                    _ => {}
                }
            }
        }
        let pid = pid.ok_or_else(|| format!("live receipt missing valid pid: '{trimmed}'"))?;
        Ok(Self {
            pid,
            owning_id,
            resume_ms,
            port: 0,
            query_port: 0,
            rcon_port: None,
            rss_mb: 0.0,
            objects_loaded: 0,
            engine: HandoverEngine::Cpp,
        })
    }
}

/// Decision received by a parked standby server waiting at the gate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateDecision {
    /// Proceed with socket takeover + fresh delta/save load.
    Go {
        /// Optional fresh save path specified inside `go` payload.
        handoff_save: Option<PathBuf>,
        /// Optional fresh save directory for `.arkprofile`/`.arktribe` reload.
        handoff_save_dir: Option<PathBuf>,
    },
    /// Abort cleanly without binding live ports; outgoing server remains authoritative.
    Abort { reason: String },
}

/// Exclusive per-map handover lock (`hdir/handover.lock`), released automatically on drop.
pub struct HandoverLock {
    _file: File,
    path: PathBuf,
}

impl HandoverLock {
    pub fn acquire(hdir: &Path, label: &str) -> Result<Self, String> {
        std::fs::create_dir_all(hdir)
            .map_err(|e| format!("create handover dir {}: {e}", hdir.display()))?;
        let path = hdir.join(HANDOVER_LOCK);
        let file = File::create(&path)
            .map_err(|e| format!("{label}: open {}: {e}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file, path }),
            Err(std::fs::TryLockError::WouldBlock) => {
                Err(format!("{label}: a handover is already running on {}", hdir.display()))
            }
            Err(std::fs::TryLockError::Error(e)) => {
                Err(format!("{label}: lock {}: {e}", path.display()))
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// File-backed standby gate controller used by both the coordinator and the standby worker.
#[derive(Clone, Debug)]
pub struct StandbyGate {
    hdir: PathBuf,
    state: GateState,
    format: WireFormat,
}

impl StandbyGate {
    pub fn new(hdir: impl Into<PathBuf>) -> Self {
        Self {
            hdir: hdir.into(),
            state: GateState::Idle,
            format: WireFormat::Json,
        }
    }

    pub fn with_format(mut self, format: WireFormat) -> Self {
        self.format = format;
        self
    }

    pub fn dir(&self) -> &Path {
        &self.hdir
    }

    pub fn state(&self) -> GateState {
        self.state
    }

    pub fn transition(&mut self, next: GateState) -> Result<(), String> {
        if !self.state.can_transition_to(next) {
            return Err(format!(
                "illegal handover gate transition {} -> {}",
                self.state.as_str(),
                next.as_str()
            ));
        }
        self.state = next;
        Ok(())
    }

    /// Removes stale transient gate files before starting a fresh handover round.
    pub fn clear_artifacts(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.hdir)
            .map_err(|e| format!("create {}: {e}", self.hdir.display()))?;
        for f in [
            STANDBY_REQ,
            PANEL_REQUEST,
            HANDOVER_READY,
            HANDOVER_GO,
            HANDOVER_ABORT,
            HANDOVER_LIVE,
            HANDOVER_ERROR,
            HANDOVER_SWAP,
            HANDOVER_SWAPPED,
            STANDBY_PID,
            RELEASE_SOCKETS_REQ,
            SOCKETS_RELEASED,
        ] {
            let _ = std::fs::remove_file(self.hdir.join(f));
        }
        Ok(())
    }

    /// Coordinator: writes `standby.req` (JSON) AND `request` (`panel` KV) for full
    /// `C++ <-> Rust` interoperability, advancing the gate state to `Warming`.
    pub fn write_standby_request(&mut self, req: &StandbyRequest) -> Result<(), String> {
        self.clear_artifacts()?;
        atomic_write_str(&self.hdir.join(STANDBY_REQ), &req.to_json())?;
        atomic_write_str(&self.hdir.join(PANEL_REQUEST), &req.to_panel_request())?;
        if self.state == GateState::Idle {
            self.state = GateState::Warming;
        }
        Ok(())
    }

    /// Standby worker: publishes `hdir/ready` atomically.
    pub fn write_ready(&mut self, receipt: &ReadyReceipt) -> Result<(), String> {
        let payload = match self.format {
            WireFormat::Json => receipt.to_json(),
            WireFormat::PanelKv => receipt.to_panel_kv(),
        };
        atomic_write_str(&self.hdir.join(HANDOVER_READY), &payload)?;
        atomic_write_str(&self.hdir.join(STANDBY_PID), &format!("{}\n", receipt.pid))?;
        self.state = GateState::Ready;
        Ok(())
    }

    /// Coordinator: waits for `hdir/ready` (or `hdir/error`) up to `timeout`.
    pub fn wait_for_ready(&mut self, timeout: Duration) -> Result<ReadyReceipt, String> {
        let deadline = Instant::now() + timeout;
        let ready_p = self.hdir.join(HANDOVER_READY);
        let err_p = self.hdir.join(HANDOVER_ERROR);
        loop {
            if let Ok(err) = std::fs::read_to_string(&err_p) {
                self.state = GateState::Failed;
                return Err(format!("standby reported error: {}", err.trim()));
            }
            if let Ok(raw) = std::fs::read_to_string(&ready_p)
                && !raw.trim().is_empty()
            {
                let receipt = ReadyReceipt::parse(&raw)?;
                self.state = GateState::Ready;
                return Ok(receipt);
            }
            if Instant::now() >= deadline {
                self.state = GateState::Failed;
                return Err(format!(
                    "standby not ready within {:.1} s in {}",
                    timeout.as_secs_f64(),
                    self.hdir.display()
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Coordinator: authorizes standby cutover by writing `hdir/go` atomically.
    pub fn signal_go(
        &mut self,
        handoff_save: Option<&Path>,
        handoff_save_dir: Option<&Path>,
    ) -> Result<(), String> {
        let mut body = String::from("go\n");
        if let Some(p) = handoff_save {
            body.push_str(&format!("save={}\n", p.display()));
        }
        if let Some(d) = handoff_save_dir {
            body.push_str(&format!("save_dir={}\n", d.display()));
        }
        atomic_write_str(&self.hdir.join(HANDOVER_GO), &body)?;
        self.state = GateState::Swapping;
        Ok(())
    }

    /// Coordinator: aborts the parked standby cleanly (fail-closed rollback).
    pub fn signal_abort(&mut self, reason: &str) -> Result<(), String> {
        let body = if reason.trim().is_empty() {
            "abort\n".to_string()
        } else {
            format!("abort\nreason={}\n", reason.trim())
        };
        atomic_write_str(&self.hdir.join(HANDOVER_ABORT), &body)?;
        self.state = GateState::Aborted;
        Ok(())
    }

    /// Standby worker: blocks until `hdir/go` or `hdir/abort` appears (or timeout expires).
    pub fn wait_for_go_or_abort(&mut self, timeout: Duration) -> Result<GateDecision, String> {
        let deadline = Instant::now() + timeout;
        let go_p = self.hdir.join(HANDOVER_GO);
        let abort_p = self.hdir.join(HANDOVER_ABORT);
        loop {
            if let Ok(raw) = std::fs::read_to_string(&abort_p) {
                self.state = GateState::Aborted;
                let reason = raw
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("reason="))
                    .unwrap_or("aborted by coordinator")
                    .to_string();
                return Ok(GateDecision::Abort { reason });
            }
            if let Ok(raw) = std::fs::read_to_string(&go_p) {
                self.state = GateState::Swapping;
                let mut handoff_save = None;
                let mut handoff_save_dir = None;
                for line in raw.lines() {
                    let t = line.trim();
                    if let Some(v) = t.strip_prefix("save=")
                        && !v.is_empty()
                    {
                        handoff_save = Some(PathBuf::from(v));
                    } else if let Some(v) = t.strip_prefix("save_dir=")
                        && !v.is_empty()
                    {
                        handoff_save_dir = Some(PathBuf::from(v));
                    }
                }
                return Ok(GateDecision::Go {
                    handoff_save,
                    handoff_save_dir,
                });
            }
            if Instant::now() >= deadline {
                self.state = GateState::Failed;
                return Err(format!(
                    "timed out waiting for go/abort after {:.1} s",
                    timeout.as_secs_f64()
                ));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Standby worker: writes `hdir/live` once sockets are bound and state is loaded.
    pub fn write_live(&mut self, receipt: &LiveReceipt) -> Result<(), String> {
        let payload = match self.format {
            WireFormat::Json => receipt.to_json(),
            WireFormat::PanelKv => receipt.to_panel_kv(),
        };
        atomic_write_str(&self.hdir.join(HANDOVER_LIVE), &payload)?;
        self.state = GateState::Live;
        Ok(())
    }

    /// Standby worker: writes `hdir/error` so the coordinator fails closed immediately.
    pub fn write_error(&mut self, msg: &str) -> Result<(), String> {
        atomic_write_str(&self.hdir.join(HANDOVER_ERROR), &format!("{}\n", msg.trim()))?;
        self.state = GateState::Failed;
        Ok(())
    }

    /// Coordinator: waits for `hdir/live` (or `hdir/error`) after signaling `go`.
    pub fn wait_for_live(&mut self, timeout: Duration) -> Result<LiveReceipt, String> {
        let deadline = Instant::now() + timeout;
        let live_p = self.hdir.join(HANDOVER_LIVE);
        let err_p = self.hdir.join(HANDOVER_ERROR);
        loop {
            if let Ok(err) = std::fs::read_to_string(&err_p) {
                self.state = GateState::Failed;
                return Err(format!("standby failed during cutover: {}", err.trim()));
            }
            if let Ok(raw) = std::fs::read_to_string(&live_p)
                && !raw.trim().is_empty()
            {
                let receipt = LiveReceipt::parse(&raw)?;
                self.state = GateState::Live;
                return Ok(receipt);
            }
            if Instant::now() >= deadline {
                self.state = GateState::Failed;
                return Err(format!(
                    "standby did not write live receipt within {:.1} s",
                    timeout.as_secs_f64()
                ));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Live UDP Steam A2S snapshot used to prove `OWNINGID` cutover and active mod advertisement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct A2sProbeResult {
    pub server_name: String,
    pub map_name: String,
    pub game_port: u16,
    pub owning_id: u64,
    pub players: u8,
    pub max_players: u8,
    pub active_mod_rules: Vec<String>,
    pub rules: BTreeMap<String, String>,
}

/// Queries a live server's UDP Steam A2S port (`A2S_INFO` + challenge/response `A2S_RULES`)
/// and extracts `OWNINGID`, `game_port`, map name, and `MOD0_s..MOD<n>_s` rules.
pub fn query_a2s_owning_id(query_addr: SocketAddr, timeout: Duration) -> Result<A2sProbeResult, String> {
    let sock = UdpSocket::bind("127.0.0.1:0").map_err(|e| format!("bind A2S probe socket: {e}"))?;
    sock.set_read_timeout(Some(timeout))
        .map_err(|e| format!("set A2S read timeout: {e}"))?;

    // 1. A2S_INFO query (handling optional anti-reflection challenge packet 'A').
    let info_req = b"\xff\xff\xff\xffTSource Engine Query\0";
    sock.send_to(info_req, query_addr)
        .map_err(|e| format!("send A2S_INFO to {query_addr}: {e}"))?;
    let mut buf = [0u8; 4096];
    let (mut n, _) = sock
        .recv_from(&mut buf)
        .map_err(|e| format!("recv A2S_INFO from {query_addr}: {e}"))?;
    if n >= 9 && buf[..4] == SINGLE_HEADER && buf[4] == b'A' {
        let mut retry = info_req.to_vec();
        retry.extend_from_slice(&buf[5..9]);
        sock.send_to(&retry, query_addr)
            .map_err(|e| format!("resend challenged A2S_INFO: {e}"))?;
        let (n2, _) = sock
            .recv_from(&mut buf)
            .map_err(|e| format!("recv challenged A2S_INFO: {e}"))?;
        n = n2;
    }
    let info = parse_a2s_info(&buf[..n])
        .ok_or_else(|| format!("malformed A2S_INFO reply ({n} B) from {query_addr}"))?;

    // 2. A2S_RULES challenge + reply (supporting Valve FF FF FF FE split packets).
    let mut rules_map = BTreeMap::new();
    let rules_probe = [0xFF, 0xFF, 0xFF, 0xFF, b'V', 0xFF, 0xFF, 0xFF, 0xFF];
    if sock.send_to(&rules_probe, query_addr).is_ok()
        && let Ok((rn, _)) = sock.recv_from(&mut buf)
    {
        let reply_bytes = if rn >= 9 && buf[..4] == SINGLE_HEADER && buf[4] == b'A' {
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
        if let Some(full) = reply_bytes
            && let Some(pairs) = parse_a2s_rules(&full)
        {
            for (k, v) in pairs {
                rules_map.insert(k, v);
            }
        }
    }

    let owning_id = rules_map
        .get("OWNINGID")
        .and_then(|s| s.parse::<u64>().ok())
        .or(info.server_steam_id)
        .unwrap_or(0);

    let mut active_mod_rules = Vec::new();
    for idx in 0..64 {
        let key = format!("MOD{idx}_s");
        if let Some(val) = rules_map.get(&key) {
            active_mod_rules.push(val.clone());
        } else {
            break;
        }
    }

    Ok(A2sProbeResult {
        server_name: info.server_name,
        map_name: info.map_name,
        game_port: info.game_port.unwrap_or(0),
        owning_id,
        players: info.players,
        max_players: info.max_players,
        active_mod_rules,
        rules: rules_map,
    })
}

fn recv_a2s_possibly_split(sock: &UdpSocket, timeout: Duration) -> Result<Vec<u8>, String> {
    let mut buf = [0u8; 4096];
    let (n, _) = sock.recv_from(&mut buf).map_err(|e| e.to_string())?;
    if n >= 4 && buf[..4] == SINGLE_HEADER {
        return Ok(buf[..n].to_vec());
    }
    if n >= 12 && buf[..4] == SPLIT_HEADER {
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
    Err(format!("unexpected A2S reply header ({n} B)"))
}

/// Polls A2S on `query_addr` until `OWNINGID` changes away from `old_owning_id` (and matches
/// `expected_new_owning_id` when supplied), returning `(probe, elapsed_ms)`.
pub fn wait_for_owning_id_cutover(
    query_addr: SocketAddr,
    old_owning_id: u64,
    expected_new_owning_id: Option<u64>,
    timeout: Duration,
) -> Result<(A2sProbeResult, f64), String> {
    let t0 = Instant::now();
    let deadline = t0 + timeout;
    let mut last_err = String::new();
    while Instant::now() < deadline {
        match query_a2s_owning_id(query_addr, Duration::from_millis(150)) {
            Ok(probe) => {
                let flipped = probe.owning_id > 0 && probe.owning_id != old_owning_id;
                let matches_expected = expected_new_owning_id
                    .is_none_or(|want| probe.owning_id == want);
                if flipped && matches_expected {
                    return Ok((probe, t0.elapsed().as_secs_f64() * 1_000.0));
                }
                last_err = format!(
                    "OWNINGID still {} (old={}, want={:?})",
                    probe.owning_id, old_owning_id, expected_new_owning_id
                );
            }
            Err(e) => {
                last_err = e;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(format!(
        "A2S OWNINGID cutover on {query_addr} timed out after {:.1} s ({last_err})",
        timeout.as_secs_f64()
    ))
}

fn parse_json_u64(v: &JsonValue, key: &str) -> Option<u64> {
    match v.get(key)? {
        JsonValue::Str(s) => s.trim().parse::<u64>().ok(),
        JsonValue::Number(_) => v.get_u64(key),
        _ => None,
    }
}

fn encode_u64_array(vals: &[u64]) -> String {
    let mut out = String::from("[");
    for (i, v) in vals.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&v.to_string());
    }
    out.push(']');
    out
}

fn decode_u64_array(val: Option<&JsonValue>) -> Vec<u64> {
    val.and_then(JsonValue::as_array)
        .map(|arr| arr.iter().filter_map(JsonValue::as_u64).collect())
        .unwrap_or_default()
}

fn round2(v: f64) -> f64 {
    if v.is_finite() {
        (v * 100.0).round() / 100.0
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_server_net::a2s::{A2sState, A2sUdpServer};
    use ark_server_net::bitstream::Guid;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_hdir(tag: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "ark-handover-gate-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ready_and_live_receipts_round_trip_json_panel_kv_and_legacy_pid() {
        let ready = ReadyReceipt {
            pid: 4242,
            steam_id: 90200012345678901,
            port: 7777,
            query_port: 27015,
            rcon_port: Some(32330),
            active_mods: vec![731604991, 2016338122, 1404697612],
            rss_mb: 636.42,
            boot_ms: 4990.5,
            engine: HandoverEngine::Rust,
            mode: StandbyMode::Tick,
        };
        let parsed_json = ReadyReceipt::parse(&ready.to_json()).unwrap();
        assert_eq!(parsed_json, ready);
        assert_eq!(parsed_json.owning_id(), Some(90200012345678901));

        // C++ panel KV interop
        let parsed_kv = ReadyReceipt::parse(&ready.to_panel_kv()).unwrap();
        assert_eq!(parsed_kv.pid, 4242);
        assert_eq!(parsed_kv.steam_id, 90200012345678901);
        assert_eq!(parsed_kv.active_mods, vec![731604991, 2016338122, 1404697612]);

        // Legacy C++ arkfix minimal KV and bare PID
        let cpp_kv = ReadyReceipt::parse("pid=9001\nowning_id=90100000000000099\n").unwrap();
        assert_eq!(cpp_kv.pid, 9001);
        assert_eq!(cpp_kv.steam_id, 90100000000000099);
        assert_eq!(cpp_kv.engine, HandoverEngine::Cpp);

        let bare = ReadyReceipt::parse("7777\n").unwrap();
        assert_eq!(bare.pid, 7777);
        assert_eq!(bare.owning_id(), None);

        let live = LiveReceipt {
            pid: 4242,
            owning_id: 90200012345678901,
            resume_ms: 384.25,
            port: 7777,
            query_port: 27015,
            rcon_port: Some(32330),
            rss_mb: 640.1,
            objects_loaded: 58_698,
            engine: HandoverEngine::Rust,
        };
        assert_eq!(LiveReceipt::parse(&live.to_json()).unwrap(), live);
        let live_kv = LiveReceipt::parse(&live.to_panel_kv()).unwrap();
        assert_eq!((live_kv.pid, live_kv.owning_id), (4242, 90200012345678901));
    }

    #[test]
    fn standby_request_bidirectional_cpp_and_rust_round_trip() {
        let dir = tmp_hdir("req");
        let req = StandbyRequest {
            direction: HandoverDirection::CppToRust,
            mode: StandbyMode::Tick,
            map_name: "TheIsland".into(),
            warm_save: Some(dir.join("warm.ark")),
            delta_save: Some(dir.join("delta.ark")),
            full_save: None,
            save_dir: Some(dir.join("SavedArks")),
            port: 17777,
            query_port: 37015,
            rcon_port: Some(42330),
            active_mods: vec![731604991, 2016338122],
            expected_old_owning_id: Some(90100000000000001),
            requested_steam_id: Some(90100000000000002),
            requested_at_unix_ms: 1765700000000,
        };
        let mut gate = StandbyGate::new(&dir);
        gate.write_standby_request(&req).unwrap();
        assert_eq!(gate.state(), GateState::Warming);
        assert!(dir.join(STANDBY_REQ).exists());
        assert!(dir.join(PANEL_REQUEST).exists());

        let loaded = StandbyRequest::load_from_dir_and_env(&dir).unwrap();
        assert_eq!(loaded, req);

        // Panel KV fallback (when C++ panel writes only `request` without `standby.req`)
        let panel_only = StandbyRequest::parse(&req.to_panel_request()).unwrap();
        assert_eq!(panel_only.mode, StandbyMode::Tick);
        assert_eq!(panel_only.warm_save, req.warm_save);
        assert_eq!(panel_only.delta_save, req.delta_save);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handover_lock_prevents_concurrent_handover_and_abort_rolls_back_cleanly() {
        let dir = tmp_hdir("lock-abort");
        let lock1 = HandoverLock::acquire(&dir, "TheIsland").unwrap();
        let err = HandoverLock::acquire(&dir, "TheIsland").err().unwrap();
        assert!(err.contains("already running"), "{err}");
        drop(lock1);
        let _lock2 = HandoverLock::acquire(&dir, "TheIsland").unwrap();

        let mut coord = StandbyGate::new(&dir);
        let mut worker = StandbyGate::new(&dir);
        coord.write_standby_request(&StandbyRequest::default()).unwrap();
        worker
            .write_ready(&ReadyReceipt {
                pid: std::process::id(),
                steam_id: 90100000000000055,
                port: 17777,
                query_port: 37015,
                rcon_port: None,
                active_mods: vec![731604991],
                rss_mb: 120.0,
                boot_ms: 45.0,
                engine: HandoverEngine::Rust,
                mode: StandbyMode::Tick,
            })
            .unwrap();
        let ready = coord.wait_for_ready(Duration::from_secs(1)).unwrap();
        assert_eq!(ready.steam_id, 90100000000000055);
        coord.signal_abort("injected census mismatch").unwrap();
        let decision = worker.wait_for_go_or_abort(Duration::from_secs(1)).unwrap();
        assert_eq!(
            decision,
            GateDecision::Abort {
                reason: "injected census mismatch".into()
            }
        );
        assert_eq!(worker.state(), GateState::Aborted);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a2s_owning_id_cutover_detects_real_udp_steam_id_flip_and_mods() {
        let mods = vec![
            (731604991, Guid([1, 2, 3, 4])),
            (2016338122, Guid([5, 6, 7, 8])),
        ];
        let old_id = 90100000000000101u64;
        let new_id = 90100000000000202u64;
        let mut old_srv = A2sUdpServer::bind(
            "127.0.0.1:0",
            A2sState {
                server_name: "OpenARK Handover Test".into(),
                map_name: "TheIsland".into(),
                game_port: 17777,
                server_steam_id: old_id,
                mods: mods.clone(),
                ..A2sState::default()
            },
        )
        .unwrap();
        let addr = old_srv.local_addr();
        let before = query_a2s_owning_id(addr, Duration::from_secs(1)).unwrap();
        assert_eq!(before.owning_id, old_id);
        assert_eq!(before.active_mod_rules.len(), 2);

        // Close old server socket and immediately bind new server on exact same UDP port with new OWNINGID!
        old_srv.stop();
        drop(old_srv);

        let mut new_srv = A2sUdpServer::bind(
            &addr.to_string(),
            A2sState {
                server_name: "OpenARK Handover Test".into(),
                map_name: "TheIsland".into(),
                game_port: 17777,
                server_steam_id: new_id,
                mods,
                ..A2sState::default()
            },
        )
        .unwrap();

        let (after, ms) =
            wait_for_owning_id_cutover(addr, old_id, Some(new_id), Duration::from_secs(2)).unwrap();
        assert_eq!(after.owning_id, new_id);
        assert_eq!(after.active_mod_rules.len(), 2);
        assert!(ms < 1000.0, "cutover took {ms} ms");
        new_srv.stop();
    }
}

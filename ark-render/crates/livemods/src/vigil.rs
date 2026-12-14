//! Read-only Vigil v1 server telemetry emitter (shadow mode: zero kicks/bans) and async in-game admin commands.
use ark_contracts::kv::json_escape;
use serde_json::Value;
use std::collections::VecDeque;
use std::fmt::Write as FmtWrite;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default loopback endpoint for the local `vigild` daemon on `ssh game-server`.
pub const DEFAULT_ENDPOINT: &str = "127.0.0.1:7780";
pub const DEFAULT_KEY_PATH: &str = "/srv/ark/vigil/server.key";
pub const DEFAULT_ADMIN_TOKEN_PATH: &str = "/srv/ark/vigil/admin.token";
pub const VIGIL_GAME: &str = "ark";
pub const VIGIL_KEY_NAME: &str = "ark";

/// Bounded non-blocking event queue capacity (drops newest on overflow; never blocks game thread).
pub const QUEUE_CAPACITY: usize = 4096;
/// Maximum queued async in-game admin commands.
pub const CMD_QUEUE_CAPACITY: usize = 32;
/// Maximum events drained into a single HTTP batch.
pub const MAX_BATCH_EVENTS: usize = 512;
/// Target batch flush cadence while events are flowing.
pub const FLUSH_INTERVAL: Duration = Duration::from_millis(333);
/// Short loopback timeouts so ingest never stalls shutdown or hot-swap.
pub const INGEST_CONNECT_TIMEOUT: Duration = Duration::from_millis(400);
pub const INGEST_IO_TIMEOUT: Duration = Duration::from_millis(500);
pub const ADMIN_IO_TIMEOUT: Duration = Duration::from_millis(1500);
/// Maximum exponential backoff when `vigild` is unreachable.
pub const MAX_BACKOFF: Duration = Duration::from_secs(15);

// Vigil v1 tick flag bitmask (`protocol.md`).
pub const FLAG_CROUCH: u32 = 1;
pub const FLAG_SWIM: u32 = 2;
pub const FLAG_CLIMB: u32 = 4;
pub const FLAG_MOUNTED: u32 = 8;
pub const FLAG_EXEMPT: u32 = 16;
pub const FLAG_DEAD: u32 = 32;
pub const FLAG_SPECTATOR: u32 = 64;
pub const FLAG_GLIDE: u32 = 128;

// UE4 `EMovementMode` byte values (ASE / UE 4.5).
pub const MOVE_NONE: u8 = 0;
pub const MOVE_WALKING: u8 = 1;
pub const MOVE_NAV_WALKING: u8 = 2;
pub const MOVE_FALLING: u8 = 3;
pub const MOVE_SWIMMING: u8 = 4;
pub const MOVE_FLYING: u8 = 5;
pub const MOVE_CUSTOM: u8 = 6;

/// Runtime configuration loaded from `/srv/ark/vigil/{server.key,admin.token}` (with env fallbacks).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VigilConfig {
    pub endpoint: String,
    pub server: String,
    pub api_key: Option<String>,
    pub admin_token: Option<String>,
}

impl VigilConfig {
    pub fn ingest_enabled(&self) -> bool {
        self.api_key.as_deref().is_some_and(|k| !k.is_empty())
    }

    pub fn admin_enabled(&self) -> bool {
        self.admin_token.as_deref().is_some_and(|t| !t.is_empty())
    }

    pub fn instance_id(&self) -> String {
        vigil_instance_id(&self.server)
    }
}

/// Resolves the Vigil player identifier (`p`).
/// On live maps, strictly requires a non-zero SteamID64. On isolated testmaps (e.g. `--lan`
/// `arkswarm` bots without Steam auth), falls back cleanly to a `testmap:` identifier so
/// end-to-end telemetry can still be verified without ever polluting live map data.
pub fn resolve_player_id(steam64: u64, is_testmap: bool, name: &str, player_id: i64) -> Option<String> {
    if steam64 != 0 {
        return Some(steam64.to_string());
    }
    if !is_testmap {
        return None;
    }
    let clean: String = name
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .take(32)
        .collect();
    if !clean.is_empty() {
        return Some(format!("testmap:{clean}"));
    }
    if player_id > 0 {
        return Some(format!("testmap:{player_id}"));
    }
    None
}

/// Returns `vigild`'s `<key-name>/<server>` instance ID (e.g. `ark/TheIsland`, `ark/vigil-test`).
pub fn vigil_instance_id(server: &str) -> String {
    format!("{VIGIL_KEY_NAME}/{server}")
}

/// Resolves the `server` field sent in Vigil batches so testmaps NEVER mix with live map data.
pub fn resolve_server_name(dir: &Path, testmap_env: Option<&str>, map_env: Option<&str>) -> String {
    if let Some(tm) = testmap_env.map(str::trim).filter(|s| !s.is_empty()) {
        return tm.to_string();
    }
    let dir_s = dir.to_string_lossy();
    if dir_s.contains("/testmaps/") || dir_s.contains("\\testmaps\\") {
        if let Some(name) = dir.file_name().and_then(|s| s.to_str()).map(str::trim).filter(|s| !s.is_empty()) {
            return name.to_string();
        }
    }
    if let Some(m) = map_env.map(str::trim).filter(|s| !s.is_empty()) {
        return m.to_string();
    }
    dir.file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string()
}

/// Strips optional `http://` prefix and trailing slash to produce a `host:port` TCP address.
pub fn normalize_endpoint(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    let stripped = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    if stripped.is_empty() {
        DEFAULT_ENDPOINT.to_string()
    } else {
        stripped.to_string()
    }
}

/// Reads a trimmed non-empty secret from `path`, falling back to `env_value`.
pub fn load_secret(path: &Path, env_value: Option<&str>) -> Option<String> {
    if let Ok(raw) = std::fs::read_to_string(path) {
        let s = raw.trim();
        if !s.is_empty() {
            return Some(s.to_string());
        }
    }
    env_value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Loads `VigilConfig` from default paths + environment variables.
pub fn load_config(dir: &Path) -> VigilConfig {
    let endpoint = std::env::var("VIGIL_ENDPOINT")
        .ok()
        .map(|v| normalize_endpoint(&v))
        .unwrap_or_else(|| DEFAULT_ENDPOINT.to_string());
    let server = resolve_server_name(
        dir,
        std::env::var("ARKFIX_TESTMAP").ok().as_deref(),
        std::env::var("ARKFIX_MAP").ok().as_deref(),
    );
    let api_key = load_secret(
        Path::new(DEFAULT_KEY_PATH),
        std::env::var("VIGIL_API_KEY").ok().as_deref(),
    );
    let admin_token = load_secret(
        Path::new(DEFAULT_ADMIN_TOKEN_PATH),
        std::env::var("VIGIL_ADMIN_TOKEN").ok().as_deref(),
    );
    VigilConfig {
        endpoint,
        server,
        api_key,
        admin_token,
    }
}

/// Pure inputs for computing Vigil v1 tick flags and on-ground boolean.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TickFlagInputs {
    pub alive: bool,
    pub spectator: bool,
    pub is_admin: bool,
    pub crouch: bool,
    pub climbing: bool,
    pub mounted: bool,
    pub ghost: bool,
    pub movement_mode: u8,
}

/// Computes `(f_bitmask, on_ground)` from character/controller state.
/// Guarantees admins who are flying, ghosting, or spectating always receive `FLAG_EXEMPT` (16).
pub fn compute_tick_flags(i: TickFlagInputs) -> (u32, bool) {
    let mut f = 0u32;
    let mut on_ground = false;

    if i.spectator {
        f |= FLAG_SPECTATOR;
        if i.is_admin {
            f |= FLAG_EXEMPT;
        }
        return (f, false);
    }

    if !i.alive {
        f |= FLAG_DEAD;
    }
    if i.crouch {
        f |= FLAG_CROUCH;
    }
    if i.climbing {
        f |= FLAG_CLIMB;
    }
    if i.mounted {
        f |= FLAG_MOUNTED;
    }
    if i.is_admin && i.ghost {
        f |= FLAG_EXEMPT;
    }

    match i.movement_mode {
        MOVE_WALKING | MOVE_NAV_WALKING => on_ground = i.alive,
        MOVE_SWIMMING => f |= FLAG_SWIM,
        MOVE_FLYING => {
            if i.is_admin {
                f |= FLAG_EXEMPT;
            } else {
                f |= FLAG_GLIDE;
            }
        }
        MOVE_CUSTOM => f |= FLAG_CLIMB,
        _ => {}
    }

    (f, on_ground)
}

/// Converts Unreal `FRotator` pitch/yaw (degrees, Z-up, pitch up positive) into a unit forward vector.
pub fn rot_to_dir(pitch_deg: f32, yaw_deg: f32) -> [f32; 3] {
    if !pitch_deg.is_finite() || !yaw_deg.is_finite() {
        return [1.0, 0.0, 0.0];
    }
    let pitch = (pitch_deg as f64).to_radians();
    let yaw = (yaw_deg as f64).to_radians();
    let (sp, cp) = pitch.sin_cos();
    let (sy, cy) = yaw.sin_cos();
    let dx = cp * cy;
    let dy = cp * sy;
    let dz = sp;
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    if len > 1e-6 && len.is_finite() {
        [(dx / len) as f32, (dy / len) as f32, (dz / len) as f32]
    } else {
        [1.0, 0.0, 0.0]
    }
}

#[inline]
fn clean_f32(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
fn clean_f64(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// True for environmental / DoT damage types that should not be emitted as weapon hits.
pub fn is_dot_or_env_damage(dmg_type: &str) -> bool {
    let lower = dmg_type.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    const SKIP: &[&str] = &[
        "starv",
        "dehydrat",
        "drown",
        "fall",
        "fire",
        "burn",
        "bleed",
        "poison",
        "toxic",
        "gas",
        "freeze",
        "cold",
        "heat",
        "hypertherm",
        "hypotherm",
        "radiation",
        "disease",
        "fever",
        "rabies",
        "suffocat",
        "killz",
        "world",
        "env",
    ];
    SKIP.iter().any(|k| lower.contains(k))
}

/// Classifies weapon/damage names for Vigil `hit` events; returns `None` for dino-only or DoT/env damage,
/// and prefixes melee weapons with `"melee:"` per Vigil protocol.
pub fn classify_weapon_for_hit(weapon: &str, dmg_type: &str, riding_dino: bool) -> Option<String> {
    if is_dot_or_env_damage(dmg_type) {
        return None;
    }
    let w = weapon.trim();
    if riding_dino && (w.is_empty() || w.starts_with("riding ")) {
        return None;
    }
    let raw = if !w.is_empty() { w } else { dmg_type.trim() };
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("melee:") {
        return Some(raw.to_string());
    }
    const MELEE: &[&str] = &[
        "fists",
        "fist",
        "punch",
        "melee",
        "sword",
        "pike",
        "spear",
        "club",
        "hatchet",
        "pick",
        "sickle",
        "whip",
        "lance",
        "torch",
        "prod",
        "chainsaw",
    ];
    if MELEE.iter().any(|k| lower.contains(k)) {
        return Some(format!("melee:{raw}"));
    }
    Some(raw.to_string())
}

/// Maps an ARK survivor skeleton bone name to Vigil's hit-group vocabulary.
pub fn hit_group_from_bone(bone: &str) -> Option<&'static str> {
    let b = bone.trim().to_ascii_lowercase();
    if b.is_empty() || b == "none" {
        return None;
    }
    if b.contains("head") || b.contains("neck") || b.contains("jaw") || b.contains("eye") {
        return Some("head");
    }
    if b.contains("arm")
        || b.contains("hand")
        || b.contains("finger")
        || b.contains("thumb")
        || b.contains("elbow")
        || b.contains("clav")
        || b.contains("shoulder")
    {
        return Some("arm");
    }
    if b.contains("thigh")
        || b.contains("calf")
        || b.contains("leg")
        || b.contains("knee")
        || b.contains("foot")
        || b.contains("toe")
        || b.contains("ankle")
    {
        return Some("leg");
    }
    if b.contains("pelvis") || b.contains("hip") || b.contains("spine1") || b.contains("spine_01") || b.contains("stomach") {
        return Some("stomach");
    }
    if b.contains("spine") || b.contains("chest") || b.contains("rib") {
        return Some("chest");
    }
    None
}

/// Vigil v1 telemetry event.
#[derive(Clone, Debug, PartialEq)]
pub enum VigilEvent {
    Join {
        p: String,
        t: f64,
        name: String,
        team: String,
    },
    Leave {
        p: String,
        t: f64,
    },
    Tick {
        p: String,
        t: f64,
        pos: [f32; 3],
        dir: [f32; 3],
        vel: Option<[f32; 3]>,
        g: bool,
        f: u32,
        team: String,
        ping: Option<f32>,
    },
    Spawn {
        p: String,
        t: f64,
    },
    Tp {
        p: String,
        t: f64,
    },
    Shot {
        p: String,
        t: f64,
        w: String,
        dir: Option<[f32; 3]>,
    },
    Hit {
        p: String,
        v: String,
        t: f64,
        w: String,
        dmg: f32,
        dist: f32,
        hg: Option<String>,
    },
    Kill {
        p: String,
        v: String,
        t: f64,
        w: String,
    },
}

fn push_vec3(out: &mut String, v: [f32; 3], prec: usize) {
    let _ = write!(
        out,
        "[{:.prec$},{:.prec$},{:.prec$}]",
        clean_f32(v[0]),
        clean_f32(v[1]),
        clean_f32(v[2]),
        prec = prec,
    );
}

/// Encodes one `VigilEvent` as compact valid JSON using `ark_contracts::kv::json_escape`.
pub fn encode_event(ev: &VigilEvent, out: &mut String) {
    match ev {
        VigilEvent::Join { p, t, name, team } => {
            let _ = write!(
                out,
                "{{\"k\":\"join\",\"p\":\"{}\",\"t\":{:.3},\"name\":\"{}\",\"team\":\"{}\"}}",
                json_escape(p),
                clean_f64(*t),
                json_escape(name),
                json_escape(team),
            );
        }
        VigilEvent::Leave { p, t } => {
            let _ = write!(
                out,
                "{{\"k\":\"leave\",\"p\":\"{}\",\"t\":{:.3}}}",
                json_escape(p),
                clean_f64(*t),
            );
        }
        VigilEvent::Tick { p, t, pos, dir, vel, g, f, team, ping } => {
            let _ = write!(
                out,
                "{{\"k\":\"tick\",\"p\":\"{}\",\"t\":{:.3},\"pos\":",
                json_escape(p),
                clean_f64(*t),
            );
            push_vec3(out, *pos, 1);
            out.push_str(",\"dir\":");
            push_vec3(out, *dir, 4);
            if let Some(v) = vel {
                out.push_str(",\"vel\":");
                push_vec3(out, *v, 1);
            }
            let _ = write!(
                out,
                ",\"g\":{g},\"f\":{f},\"team\":\"{}\"",
                json_escape(team),
            );
            if let Some(ms) = ping.filter(|v| v.is_finite() && *v > 0.0) {
                let _ = write!(out, ",\"ping\":{ms:.1}");
            }
            out.push('}');
        }
        VigilEvent::Spawn { p, t } => {
            let _ = write!(
                out,
                "{{\"k\":\"spawn\",\"p\":\"{}\",\"t\":{:.3}}}",
                json_escape(p),
                clean_f64(*t),
            );
        }
        VigilEvent::Tp { p, t } => {
            let _ = write!(
                out,
                "{{\"k\":\"tp\",\"p\":\"{}\",\"t\":{:.3}}}",
                json_escape(p),
                clean_f64(*t),
            );
        }
        VigilEvent::Shot { p, t, w, dir } => {
            let _ = write!(
                out,
                "{{\"k\":\"shot\",\"p\":\"{}\",\"t\":{:.3},\"w\":\"{}\"",
                json_escape(p),
                clean_f64(*t),
                json_escape(w),
            );
            if let Some(d) = dir {
                out.push_str(",\"dir\":");
                push_vec3(out, *d, 4);
            }
            out.push('}');
        }
        VigilEvent::Hit { p, v, t, w, dmg, dist, hg } => {
            let _ = write!(
                out,
                "{{\"k\":\"hit\",\"p\":\"{}\",\"v\":\"{}\",\"t\":{:.3},\"w\":\"{}\",\"dmg\":{:.1},\"dist\":{:.1}",
                json_escape(p),
                json_escape(v),
                clean_f64(*t),
                json_escape(w),
                clean_f32(*dmg),
                clean_f32(*dist),
            );
            if let Some(group) = hg.as_deref().filter(|s| !s.is_empty()) {
                let _ = write!(out, ",\"hg\":\"{}\"", json_escape(group));
            }
            out.push('}');
        }
        VigilEvent::Kill { p, v, t, w } => {
            let _ = write!(
                out,
                "{{\"k\":\"kill\",\"p\":\"{}\",\"v\":\"{}\",\"t\":{:.3},\"w\":\"{}\"}}",
                json_escape(p),
                json_escape(v),
                clean_f64(*t),
                json_escape(w),
            );
        }
    }
}

/// Encodes a full Vigil v1 `/v1/ingest` batch payload.
pub fn encode_batch(server: &str, events: &[VigilEvent]) -> String {
    let mut out = String::with_capacity(64 + events.len() * 140);
    let _ = write!(
        out,
        "{{\"server\":\"{}\",\"game\":\"{VIGIL_GAME}\",\"events\":[",
        json_escape(server),
    );
    for (i, ev) in events.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        encode_event(ev, &mut out);
    }
    out.push_str("]}");
    out
}

/// Read-only notify action parsed from `vigild` `/v1/ingest` response.
/// Kicks and bans are NEVER represented or executed here (strict shadow mode guarantee).
#[derive(Clone, Debug, PartialEq)]
pub struct NotifyAction {
    pub player: String,
    pub reason: String,
    pub score: f64,
}

/// Parses `/v1/ingest` response actions strictly in read-only mode:
/// returns `(notify_actions, ignored_enforcement_count)`.
pub fn parse_ingest_actions(body: &str) -> (Vec<NotifyAction>, usize) {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return (Vec::new(), 0);
    };
    let Some(actions) = v.get("actions").and_then(|a| a.as_array()) else {
        return (Vec::new(), 0);
    };
    let mut notifies = Vec::new();
    let mut ignored = 0usize;
    for act in actions {
        let what = act.get("do").and_then(|x| x.as_str()).unwrap_or("");
        let player = act.get("p").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let reason = act.get("reason").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let score = act.get("score").and_then(|x| x.as_f64()).unwrap_or(0.0);
        if what == "notify" {
            notifies.push(NotifyAction { player, reason, score });
        } else if !what.is_empty() {
            // Strict read-only shadow mode: never execute kick/ban/probe.
            ignored += 1;
        }
    }
    (notifies, ignored)
}

// ---------------------------------------------------------------------------
// Bounded non-blocking event queue
// ---------------------------------------------------------------------------

/// Fixed-capacity event buffer that drops newest items on overflow without blocking.
#[derive(Debug)]
pub struct BoundedEventQueue {
    cap: usize,
    buf: VecDeque<VigilEvent>,
    dropped: u64,
}

impl BoundedEventQueue {
    pub fn with_capacity(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            buf: VecDeque::with_capacity(cap.min(QUEUE_CAPACITY)),
            dropped: 0,
        }
    }

    pub fn push(&mut self, ev: VigilEvent) -> bool {
        if self.buf.len() >= self.cap {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        self.buf.push_back(ev);
        true
    }

    pub fn drain_up_to(&mut self, max: usize, out: &mut Vec<VigilEvent>) {
        let n = self.buf.len().min(max);
        out.reserve(n);
        for _ in 0..n {
            if let Some(ev) = self.buf.pop_front() {
                out.push(ev);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

// ---------------------------------------------------------------------------
// In-game admin `vigil` command parser, authorization & formatting
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VigilLabel {
    Cheat,
    Clean,
}

impl VigilLabel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cheat => "cheat",
            Self::Clean => "clean",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VigilAdminCmd {
    Status,
    Players,
    Inspect { query: String },
    Label { target: String, label: VigilLabel, note: String },
    Help,
}

/// True if `text` is an in-game `vigil ...` or `arkmods vigil ...` console command.
pub fn is_vigil_command(text: &str) -> bool {
    let t = text.trim();
    let rest = if t.len() >= 8 && t[..8].eq_ignore_ascii_case("arkmods ") {
        t[8..].trim_start()
    } else {
        t
    };
    rest.eq_ignore_ascii_case("vigil")
        || (rest.len() > 5
            && rest[..5].eq_ignore_ascii_case("vigil")
            && rest.as_bytes()[5].is_ascii_whitespace())
}

/// Strict fail-closed admin gate (`players::is_admin(p) == Some(true)`).
pub fn authorize_admin_command(is_admin: Option<bool>) -> bool {
    is_admin == Some(true)
}

/// Parses `vigil status`, `vigil players`, `vigil inspect <steam64|name>`,
/// and `vigil label <steam64> <cheat|clean> [note...]` (with or without `arkmods ` prefix).
pub fn parse_vigil_command(text: &str) -> Option<VigilAdminCmd> {
    if !is_vigil_command(text) {
        return None;
    }
    let t = text.trim();
    let rest = if t.len() >= 8 && t[..8].eq_ignore_ascii_case("arkmods ") {
        t[8..].trim_start()
    } else {
        t
    };
    let after = rest[5..].trim();
    if after.is_empty() {
        return Some(VigilAdminCmd::Status);
    }
    let mut parts = after.split_whitespace();
    let sub = parts.next()?.to_ascii_lowercase();
    match sub.as_str() {
        "status" => Some(VigilAdminCmd::Status),
        "players" | "list" => Some(VigilAdminCmd::Players),
        "inspect" | "check" => {
            let query = after[sub.len()..].trim();
            if query.is_empty() {
                Some(VigilAdminCmd::Help)
            } else {
                Some(VigilAdminCmd::Inspect { query: query.to_string() })
            }
        }
        "label" => {
            let target = parts.next()?;
            let verdict = parts.next()?.to_ascii_lowercase();
            let label = match verdict.as_str() {
                "cheat" | "cheater" => VigilLabel::Cheat,
                "clean" | "legit" => VigilLabel::Clean,
                _ => return Some(VigilAdminCmd::Help),
            };
            let note = parts.collect::<Vec<_>>().join(" ");
            Some(VigilAdminCmd::Label {
                target: target.to_string(),
                label,
                note,
            })
        }
        "help" | "-h" | "--help" => Some(VigilAdminCmd::Help),
        _ => Some(VigilAdminCmd::Help),
    }
}

pub fn help_lines() -> Vec<String> {
    vec![
        "[Vigil] Usage: vigil status | vigil players | vigil inspect <steam64|name> | vigil label <steam64> <cheat|clean> [note]".to_string(),
    ]
}

fn is_steam64_str(s: &str) -> bool {
    s.len() >= 15 && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())
}

/// Resolves a Steam64 ID or player display name against currently online players.
pub fn resolve_player_query(query: &str, online: &[(u64, String)]) -> Option<(String, Option<String>)> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    if is_steam64_str(q) {
        let name = online
            .iter()
            .find(|(id, _)| id.to_string() == q)
            .map(|(_, n)| n.clone());
        return Some((q.to_string(), name));
    }
    let q_low = q.to_ascii_lowercase();
    if let Some((id, name)) = online.iter().find(|(_, n)| n.to_ascii_lowercase() == q_low) {
        return Some((id.to_string(), Some(name.clone())));
    }
    if let Some((id, name)) = online.iter().find(|(_, n)| n.to_ascii_lowercase().contains(&q_low)) {
        return Some((id.to_string(), Some(name.clone())));
    }
    None
}

fn format_uptime(sec: f64) -> String {
    let s = sec.max(0.0) as u64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{}s", s / 60, s % 60)
    } else {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    }
}

pub fn format_status_reply(instance_id: &str, body: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return vec!["[Vigil] status: unreadable response from vigild".to_string()];
    };
    let up = format_uptime(v["uptime_sec"].as_f64().unwrap_or(0.0));
    let enf = v["enforce"].as_str().unwrap_or("off");
    let rec = if v["record"].as_bool().unwrap_or(false) { "on" } else { "off" };
    let players = v["players"].as_u64().unwrap_or(0);
    let review = v["review"].as_u64().unwrap_or(0);
    let flagged = v["flagged"].as_u64().unwrap_or(0);
    let servers = v["servers"].as_array().map(|a| a.len()).unwrap_or(0);

    let mut lines = vec![format!(
        "[Vigil] up {up} | enforce={enf} record={rec} | players={players} ({review} review, {flagged} flagged) | servers={servers}"
    )];
    if let Some(sv) = v["servers"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["id"].as_str() == Some(instance_id)))
    {
        let sp = sv["players"].as_u64().unwrap_or(0);
        let sr = sv["review"].as_u64().unwrap_or(0);
        let sf = sv["flagged"].as_u64().unwrap_or(0);
        lines.push(format!("[Vigil] {instance_id}: {sp} players ({sr} review, {sf} flagged)"));
    }
    lines
}

fn status_rank(st: &str) -> u8 {
    match st {
        "flagged" => 0,
        "review" => 1,
        _ => 2,
    }
}

pub fn format_players_reply(instance_id: &str, body: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return vec!["[Vigil] players: unreadable response from vigild".to_string()];
    };
    let mut rows: Vec<(String, String, String, f64, String)> = Vec::new();
    for sr in v.as_array().into_iter().flatten() {
        for p in sr["players"].as_array().into_iter().flatten() {
            let id = p["id"].as_str().unwrap_or("").to_string();
            let name = p["name"].as_str().unwrap_or("-").to_string();
            let status = p["status"].as_str().unwrap_or("ok").to_string();
            let prob = p["p"].as_f64().unwrap_or(0.0);
            let reason = p["top_reason"].as_str().unwrap_or("").to_string();
            rows.push((id, name, status, prob, reason));
        }
    }
    if rows.is_empty() {
        return vec![format!("[Vigil] {instance_id}: no tracked players yet")];
    }
    rows.sort_by(|a, b| {
        status_rank(&a.2)
            .cmp(&status_rank(&b.2))
            .then_with(|| b.3.total_cmp(&a.3))
    });
    let mut lines = vec![format!("[Vigil] {instance_id} ({} tracked):", rows.len())];
    for (id, name, status, prob, reason) in rows.iter().take(6) {
        let short_reason = if reason.is_empty() {
            String::new()
        } else {
            let r: String = reason.chars().take(48).collect();
            format!(" | {r}")
        };
        lines.push(format!("  {name} ({id}) {status} P={prob:.2}{short_reason}"));
    }
    if rows.len() > 6 {
        lines.push(format!("  ... and {} more (use `ark vigil players`)", rows.len() - 6));
    }
    lines
}

pub fn format_inspect_reply(query: &str, resolved_id: Option<&str>, players_body: &str, account_body: Option<&str>) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(players_body) else {
        return vec!["[Vigil] inspect: unreadable response from vigild".to_string()];
    };
    let q_low = query.trim().to_ascii_lowercase();
    let mut matched: Option<(String, Value)> = None;
    for sr in v.as_array().into_iter().flatten() {
        let srv = sr["server"].as_str().unwrap_or("").to_string();
        for p in sr["players"].as_array().into_iter().flatten() {
            let pid = p["id"].as_str().unwrap_or("");
            let pname = p["name"].as_str().unwrap_or("");
            let is_match = resolved_id.is_some_and(|r| r == pid)
                || pid == query.trim()
                || (!q_low.is_empty() && pname.to_ascii_lowercase() == q_low)
                || (!q_low.is_empty() && pname.to_ascii_lowercase().contains(&q_low));
            if is_match {
                matched = Some((srv.clone(), p.clone()));
                break;
            }
        }
        if matched.is_some() {
            break;
        }
    }

    let mut lines = Vec::new();
    if let Some((srv, p)) = matched {
        let pid = p["id"].as_str().unwrap_or("");
        let name = p["name"].as_str().filter(|s| !s.is_empty()).unwrap_or("-");
        let status = p["status"].as_str().unwrap_or("ok");
        let prob = p["p"].as_f64().unwrap_or(0.0);
        let wins = p["windows"].as_u64().unwrap_or(0);
        let shots = p["shots"].as_u64().unwrap_or(0);
        let hits = p["hits"].as_u64().unwrap_or(0);
        let head = p["head_hits"].as_u64().unwrap_or(0);
        let kills = p["kills"].as_u64().unwrap_or(0);
        let reason = p["top_reason"].as_str().unwrap_or("-");
        lines.push(format!(
            "[Vigil] {name} ({pid}) on {srv}: {status} P={prob:.2} | win={wins} shots={shots} hits={hits} ({head} head) kills={kills}"
        ));
        if !reason.is_empty() && reason != "-" {
            let r: String = reason.chars().take(90).collect();
            lines.push(format!("[Vigil] top reason: {r}"));
        }
    }
    if let Some(ab) = account_body
        && let Ok(acct) = serde_json::from_str::<Value>(ab)
        && acct.is_object()
    {
        let sessions = acct["sessions"].as_u64().unwrap_or(0);
        let review = acct["review"].as_bool().unwrap_or(false);
        let reason = acct["reason"].as_str().unwrap_or("");
        if sessions > 0 {
            let mut s = format!("[Vigil] account: {sessions} sessions");
            if review {
                s.push_str(" (review)");
            }
            if !reason.is_empty() {
                let r: String = reason.chars().take(60).collect();
                let _ = write!(s, " | {r}");
            }
            lines.push(s);
        }
    }
    if lines.is_empty() {
        lines.push(format!("[Vigil] no live or account data found for '{query}'"));
    }
    lines
}

pub fn format_label_reply(player: &str, label: VigilLabel, body: &str) -> Vec<String> {
    if let Ok(v) = serde_json::from_str::<Value>(body)
        && v["ok"].as_bool() == Some(true)
    {
        let windows = v["windows"].as_u64().unwrap_or(0);
        return vec![format!(
            "[Vigil] labeled {player} as {} ({windows} window(s) saved)",
            label.as_str()
        )];
    }
    vec![format!("[Vigil] label failed for {player}: {}", body.trim().chars().take(80).collect::<String>())]
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency HTTP/1.1 client (supports chunked transfer encoding)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// Percent-encodes a query parameter value cleanly (RFC 3986 unreserved characters pass through).
pub fn url_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Decodes HTTP/1.1 chunked transfer-encoding body bytes.
pub fn decode_chunked(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        let Some(rel_end) = raw[i..].windows(2).position(|w| w == b"\r\n") else {
            return Err("malformed chunked response (missing size CRLF)".into());
        };
        let size_line = std::str::from_utf8(&raw[i..i + rel_end]).map_err(|_| "invalid utf8 in chunk size")?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16).map_err(|_| format!("bad chunk size '{size_hex}'"))?;
        i += rel_end + 2;
        if size == 0 {
            break;
        }
        if i + size > raw.len() {
            return Err("truncated chunked body".into());
        }
        out.extend_from_slice(&raw[i..i + size]);
        i += size;
        if raw.get(i..i + 2) == Some(b"\r\n") {
            i += 2;
        }
    }
    Ok(out)
}

/// Parses a raw HTTP/1.1 response (handling both `Content-Length` and `Transfer-Encoding: chunked`).
pub fn parse_http_response(raw: &[u8]) -> Result<HttpResponse, String> {
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("incomplete HTTP response".into());
    };
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| "invalid UTF-8 HTTP header")?;
    let body_bytes = &raw[split + 4..];
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(|| "missing HTTP status code".to_string())?;
    let chunked = head.lines().skip(1).any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let decoded = if chunked {
        decode_chunked(body_bytes)?
    } else {
        body_bytes.to_vec()
    };
    let body = String::from_utf8_lossy(&decoded).into_owned();
    Ok(HttpResponse { status, body })
}

/// Performs a bounded, short-timeout HTTP/1.1 request over `TcpStream` with `Connection: close`.
pub fn http_request(
    endpoint: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<HttpResponse, String> {
    let addr: SocketAddr = endpoint
        .parse()
        .map_err(|e| format!("invalid vigil endpoint '{endpoint}': {e}"))?;
    let mut stream = TcpStream::connect_timeout(&addr, connect_timeout)
        .map_err(|e| format!("connect {endpoint}: {e}"))?;
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));
    let _ = stream.set_nodelay(true);

    let payload = body.unwrap_or("");
    let mut req = String::with_capacity(256 + payload.len());
    let _ = write!(req, "{method} {path} HTTP/1.1\r\nHost: {endpoint}\r\n");
    for (k, v) in headers {
        let _ = write!(req, "{k}: {v}\r\n");
    }
    if body.is_some() {
        let _ = write!(req, "Content-Type: application/json\r\nContent-Length: {}\r\n", payload.len());
    }
    req.push_str("Connection: close\r\n\r\n");
    req.push_str(payload);

    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write {endpoint}: {e}"))?;
    let mut raw = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    const MAX_RESP_BYTES: usize = 256 * 1024;
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let take = n.min(MAX_RESP_BYTES.saturating_sub(raw.len()));
                raw.extend_from_slice(&chunk[..take]);
                if raw.len() >= MAX_RESP_BYTES {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("read {endpoint}: {e}")),
        }
    }
    parse_http_response(&raw)
}

// ---------------------------------------------------------------------------
// Background worker (ingest batching + async admin queries + clean hot-swap join)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct AdminRequest {
    pub pc: usize,
    pub cmd: VigilAdminCmd,
    pub online: Vec<(u64, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminReply {
    pub pc: usize,
    pub lines: Vec<String>,
}

struct SharedState {
    events: BoundedEventQueue,
    admin_reqs: VecDeque<AdminRequest>,
    admin_replies: VecDeque<AdminReply>,
    stop: bool,
}

struct Shared {
    mu: Mutex<SharedState>,
    cv: Condvar,
    batches_sent: AtomicU64,
    events_sent: AtomicU64,
    ingest_errors: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkerStats {
    pub batches_sent: u64,
    pub events_sent: u64,
    pub ingest_errors: u64,
    pub events_dropped: u64,
}

/// Dedicated background thread owning all Vigil HTTP I/O (batch ingest + admin queries).
/// Sleeps completely idle on `Condvar` when queue is empty; joins cleanly on `shutdown()` for hot-swaps.
pub struct VigilWorker {
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
}

impl VigilWorker {
    pub fn spawn(cfg: VigilConfig, flush_interval: Duration) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            mu: Mutex::new(SharedState {
                events: BoundedEventQueue::with_capacity(QUEUE_CAPACITY),
                admin_reqs: VecDeque::with_capacity(CMD_QUEUE_CAPACITY),
                admin_replies: VecDeque::with_capacity(CMD_QUEUE_CAPACITY),
                stop: false,
            }),
            cv: Condvar::new(),
            batches_sent: AtomicU64::new(0),
            events_sent: AtomicU64::new(0),
            ingest_errors: AtomicU64::new(0),
        });
        let bg = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("livemods-vigil".into())
            .spawn(move || worker_loop(cfg, flush_interval, bg))?;
        Ok(Self {
            shared,
            handle: Some(handle),
        })
    }

    /// Non-blocking enqueue from the game thread. Never waits on the mutex; drops on contention or full queue.
    pub fn try_push(&self, ev: VigilEvent) -> bool {
        let Ok(mut g) = self.shared.mu.try_lock() else {
            return false;
        };
        if g.stop {
            return false;
        }
        let was_empty = g.events.is_empty();
        let ok = g.events.push(ev);
        let wake = was_empty || g.events.len() >= MAX_BATCH_EVENTS;
        drop(g);
        if wake {
            self.shared.cv.notify_one();
        }
        ok
    }

    /// Non-blocking admin command enqueue from the game thread.
    pub fn try_push_admin(&self, req: AdminRequest) -> bool {
        let Ok(mut g) = self.shared.mu.try_lock() else {
            return false;
        };
        if g.stop || g.admin_reqs.len() >= CMD_QUEUE_CAPACITY {
            return false;
        }
        g.admin_reqs.push_back(req);
        drop(g);
        self.shared.cv.notify_one();
        true
    }

    /// Non-blocking drain of completed admin command replies on the game thread.
    pub fn try_drain_replies(&self, out: &mut Vec<AdminReply>) {
        let Ok(mut g) = self.shared.mu.try_lock() else {
            return;
        };
        while let Some(r) = g.admin_replies.pop_front() {
            out.push(r);
        }
    }

    pub fn stats(&self) -> WorkerStats {
        let dropped = self
            .shared
            .mu
            .lock()
            .map(|g| g.events.dropped())
            .unwrap_or(0);
        WorkerStats {
            batches_sent: self.shared.batches_sent.load(Ordering::Relaxed),
            events_sent: self.shared.events_sent.load(Ordering::Relaxed),
            ingest_errors: self.shared.ingest_errors.load(Ordering::Relaxed),
            events_dropped: dropped,
        }
    }

    /// Signals the background thread to exit immediately and joins it (hot-swap safe).
    pub fn shutdown(&mut self) {
        {
            let mut g = match self.shared.mu.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            g.stop = true;
            g.events.buf.clear();
            g.admin_reqs.clear();
        }
        self.shared.cv.notify_all();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for VigilWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(cfg: VigilConfig, flush_interval: Duration, shared: Arc<Shared>) {
    let mut batch: Vec<VigilEvent> = Vec::with_capacity(MAX_BATCH_EVENTS);
    let mut backoff = Duration::ZERO;
    let mut next_ingest_at: Option<Instant> = None;
    let mut last_err_log: Option<Instant> = None;

    loop {
        let admin_req = {
            let mut g = match shared.mu.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            loop {
                if g.stop {
                    return;
                }
                if let Some(req) = g.admin_reqs.pop_front() {
                    break Some(req);
                }
                if !g.events.is_empty() && cfg.ingest_enabled() {
                    let now = Instant::now();
                    let due = next_ingest_at.unwrap_or_else(|| {
                        let t = now + flush_interval;
                        next_ingest_at = Some(t);
                        t
                    });
                    if g.events.len() >= MAX_BATCH_EVENTS || now >= due {
                        g.events.drain_up_to(MAX_BATCH_EVENTS, &mut batch);
                        next_ingest_at = None;
                        break None;
                    }
                    let wait_for = due.saturating_duration_since(now);
                    let (ng, _) = match shared.cv.wait_timeout(g, wait_for) {
                        Ok(r) => r,
                        Err(e) => e.into_inner(),
                    };
                    g = ng;
                    continue;
                }
                // Completely idle (0 events, 0 admin commands): park with 0 wakeups until notified.
                next_ingest_at = None;
                g = match shared.cv.wait(g) {
                    Ok(ng) => ng,
                    Err(e) => e.into_inner(),
                };
            }
        };

        if let Some(req) = admin_req {
            let lines = execute_admin_request(&cfg, &req);
            if let Ok(mut g) = shared.mu.lock()
                && !g.stop
                && g.admin_replies.len() < CMD_QUEUE_CAPACITY
            {
                g.admin_replies.push_back(AdminReply { pc: req.pc, lines });
            }
            continue;
        }

        if !batch.is_empty() {
            if let Some(api_key) = cfg.api_key.as_deref() {
                let count = batch.len() as u64;
                let payload = encode_batch(&cfg.server, &batch);
                match http_request(
                    &cfg.endpoint,
                    "POST",
                    "/v1/ingest",
                    &[("X-Api-Key", api_key)],
                    Some(&payload),
                    INGEST_CONNECT_TIMEOUT,
                    INGEST_IO_TIMEOUT,
                ) {
                    Ok(resp) if (200..300).contains(&resp.status) => {
                        shared.batches_sent.fetch_add(1, Ordering::Relaxed);
                        shared.events_sent.fetch_add(count, Ordering::Relaxed);
                        backoff = Duration::ZERO;
                        let (notifies, ignored) = parse_ingest_actions(&resp.body);
                        for n in notifies {
                            eprintln!(
                                "livemods: vigil notify [{}]: player={} score={:.2} reason={}",
                                cfg.instance_id(),
                                n.player,
                                n.score,
                                n.reason
                            );
                        }
                        if ignored > 0 {
                            eprintln!(
                                "livemods: vigil ignored {ignored} non-notify action(s) (read-only shadow mode)"
                            );
                        }
                    }
                    Ok(resp) => {
                        shared.ingest_errors.fetch_add(1, Ordering::Relaxed);
                        backoff = next_backoff(backoff);
                        next_ingest_at = Some(Instant::now() + backoff);
                        log_rate_limited(
                            &mut last_err_log,
                            &format!("HTTP {} from {}/v1/ingest (backoff {}s)", resp.status, cfg.endpoint, backoff.as_secs()),
                        );
                    }
                    Err(e) => {
                        shared.ingest_errors.fetch_add(1, Ordering::Relaxed);
                        backoff = next_backoff(backoff);
                        next_ingest_at = Some(Instant::now() + backoff);
                        log_rate_limited(
                            &mut last_err_log,
                            &format!("ingest failed ({e}; backoff {}s)", backoff.as_secs()),
                        );
                    }
                }
            }
            batch.clear();
        }
    }
}

fn next_backoff(cur: Duration) -> Duration {
    if cur.is_zero() {
        Duration::from_secs(1)
    } else {
        (cur * 2).min(MAX_BACKOFF)
    }
}

fn log_rate_limited(last: &mut Option<Instant>, msg: &str) {
    let now = Instant::now();
    if last.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(30)) {
        *last = Some(now);
        eprintln!("livemods: vigil: {msg}");
    }
}

fn execute_admin_request(cfg: &VigilConfig, req: &AdminRequest) -> Vec<String> {
    if matches!(req.cmd, VigilAdminCmd::Help) {
        return help_lines();
    }
    let Some(token) = cfg.admin_token.as_deref().filter(|t| !t.is_empty()) else {
        return vec!["[Vigil] admin token missing (/srv/ark/vigil/admin.token)".to_string()];
    };
    let auth = format!("Bearer {token}");
    let headers = [("Authorization", auth.as_str())];
    let inst = cfg.instance_id();

    match &req.cmd {
        VigilAdminCmd::Help => help_lines(),
        VigilAdminCmd::Status => {
            match http_request(&cfg.endpoint, "GET", "/v1/status", &headers, None, INGEST_CONNECT_TIMEOUT, ADMIN_IO_TIMEOUT) {
                Ok(r) if (200..300).contains(&r.status) => format_status_reply(&inst, &r.body),
                Ok(r) => vec![format!("[Vigil] status failed (HTTP {})", r.status)],
                Err(e) => vec![format!("[Vigil] vigild unreachable: {e}")],
            }
        }
        VigilAdminCmd::Players => {
            let path = format!("/v1/players?server={}", url_encode_component(&inst));
            match http_request(&cfg.endpoint, "GET", &path, &headers, None, INGEST_CONNECT_TIMEOUT, ADMIN_IO_TIMEOUT) {
                Ok(r) if (200..300).contains(&r.status) => format_players_reply(&inst, &r.body),
                Ok(r) => vec![format!("[Vigil] players failed (HTTP {})", r.status)],
                Err(e) => vec![format!("[Vigil] vigild unreachable: {e}")],
            }
        }
        VigilAdminCmd::Inspect { query } => {
            let resolved = resolve_player_query(query, &req.online);
            let resolved_id = resolved.as_ref().map(|(id, _)| id.as_str());
            let players_path = format!("/v1/players?server={}", url_encode_component(&inst));
            let players_resp = match http_request(
                &cfg.endpoint,
                "GET",
                &players_path,
                &headers,
                None,
                INGEST_CONNECT_TIMEOUT,
                ADMIN_IO_TIMEOUT,
            ) {
                Ok(r) if (200..300).contains(&r.status) => r.body,
                Ok(r) => return vec![format!("[Vigil] inspect failed (HTTP {})", r.status)],
                Err(e) => return vec![format!("[Vigil] vigild unreachable: {e}")],
            };
            let acct_body = resolved_id.and_then(|pid| {
                let apath = format!("/v1/accounts?player={}", url_encode_component(pid));
                http_request(&cfg.endpoint, "GET", &apath, &headers, None, INGEST_CONNECT_TIMEOUT, ADMIN_IO_TIMEOUT)
                    .ok()
                    .filter(|r| (200..300).contains(&r.status))
                    .map(|r| r.body)
            });
            format_inspect_reply(query, resolved_id, &players_resp, acct_body.as_deref())
        }
        VigilAdminCmd::Label { target, label, note } => {
            let player_id = match resolve_player_query(target, &req.online) {
                Some((id, _)) => id,
                None if is_steam64_str(target) => target.clone(),
                None => return vec![format!("[Vigil] unknown player '{target}' (pass Steam64 ID or online name)")],
            };
            let body = format!(
                "{{\"server\":\"{}\",\"player\":\"{}\",\"label\":\"{}\",\"note\":\"{}\"}}",
                json_escape(&inst),
                json_escape(&player_id),
                label.as_str(),
                json_escape(note),
            );
            match http_request(
                &cfg.endpoint,
                "POST",
                "/v1/label",
                &headers,
                Some(&body),
                INGEST_CONNECT_TIMEOUT,
                ADMIN_IO_TIMEOUT,
            ) {
                Ok(r) if (200..300).contains(&r.status) => format_label_reply(&player_id, *label, &r.body),
                Ok(r) => vec![format!("[Vigil] label failed (HTTP {}): {}", r.status, r.body.trim())],
                Err(e) => vec![format!("[Vigil] vigild unreachable: {e}")],
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Linux live server integration (game thread only except VigilWorker)
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
pub use live::{client_command, deactivate, on_hitreg_claim, on_tap, on_teleport, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::players::{self, Player};
    use ark_server_abi::abi::{Regs, TAP_DAMAGE, TAP_DIE};
    use ark_server_abi::offsets::OBJ_NAME;
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{WeakPtr, is_valid_uobj, weak_get};
    use ark_server_abi::world::{actor_location_yaw, actor_root_location};
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::AtomicBool;

    static INGEST_ACTIVE: AtomicBool = AtomicBool::new(false);

    struct KnownPlayer {
        pawn: usize,
        alive: bool,
        last_weapon: usize,
        last_clip: i32,
        last_shot_t: f64,
    }

    struct LiveState {
        cfg: VigilConfig,
        is_testmap: bool,
        worker: Option<VigilWorker>,
        disabled: bool,
        known: HashMap<String, KnownPlayer>,
        pc_to_steam: HashMap<usize, u64>,
        reply_buf: Vec<AdminReply>,
    }

    thread_local! {
        static STATE: RefCell<Option<LiveState>> = const { RefCell::new(None) };
    }

    /// Monotonic OS clock in seconds — continuous across `liblivemods.so` hot-swaps.
    fn monotonic_secs() -> f64 {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        (ts.tv_sec as f64) + (ts.tv_nsec as f64) * 1e-9
    }

    fn init_state(dir: &Path) -> LiveState {
        let cfg = load_config(dir);
        let can_run = cfg.ingest_enabled() || cfg.admin_enabled();
        let mut worker = None;
        let mut disabled = !can_run;
        if can_run {
            match VigilWorker::spawn(cfg.clone(), FLUSH_INTERVAL) {
                Ok(w) => {
                    eprintln!(
                        "livemods: vigil ready (server={}, endpoint=http://{}, ingest={}, admin={}, shadow=read-only)",
                        cfg.instance_id(),
                        cfg.endpoint,
                        cfg.ingest_enabled(),
                        cfg.admin_enabled(),
                    );
                    INGEST_ACTIVE.store(cfg.ingest_enabled(), Ordering::Relaxed);
                    worker = Some(w);
                }
                Err(e) => {
                    eprintln!("livemods: vigil worker spawn failed ({e}); disabled");
                    disabled = true;
                }
            }
        }
        LiveState {
            cfg,
            is_testmap: ark_contracts::paths::is_testmap_env(),
            worker,
            disabled,
            known: HashMap::new(),
            pc_to_steam: HashMap::new(),
            reply_buf: Vec::new(),
        }
    }

    /// Cleanly stops and joins the Vigil background worker before `liblivemods.so` hot-swap.
    pub fn deactivate() {
        INGEST_ACTIVE.store(false, Ordering::Relaxed);
        STATE.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(mut st) = guard.take()
                && let Some(mut worker) = st.worker.take()
            {
                worker.shutdown();
            }
        });
    }

    fn resolve_steam_cached(st: &mut LiveState, gm: usize, p: Player) -> u64 {
        if let Some(&sid) = st.pc_to_steam.get(&p.pc)
            && sid != 0
        {
            return sid;
        }
        let sid = players::steam_id_with_gm(gm, p);
        if sid != 0 {
            st.pc_to_steam.insert(p.pc, sid);
        }
        sid
    }

    fn resolve_steam_from_pc(st: &mut LiveState, pc: usize) -> u64 {
        if pc == 0 {
            return 0;
        }
        if let Some(&sid) = st.pc_to_steam.get(&pc)
            && sid != 0
        {
            return sid;
        }
        if !unsafe { is_valid_uobj(pc) } || !reflect::is_a(pc, "ShooterPlayerController") {
            return 0;
        }
        let state = reflect::get::<usize>(pc, "PlayerState").unwrap_or(0);
        if state == 0 {
            return 0;
        }
        let sid = players::steam_id(Player { state, pc });
        if sid != 0 {
            st.pc_to_steam.insert(pc, sid);
        }
        sid
    }

    fn world_pos_yaw(actor: usize) -> Option<([f32; 3], f32)> {
        let rel = actor_location_yaw(actor);
        let yaw = rel.map_or(0.0, |(_, y)| if y.is_finite() { y } else { 0.0 });
        if let Some(v) = actor_root_location(actor) {
            let arr = [v.x, v.y, v.z];
            if arr.iter().all(|c| c.is_finite()) && (arr[0] != 0.0 || arr[1] != 0.0 || arr[2] != 0.0) {
                return Some((arr, yaw));
            }
        }
        rel.filter(|(p, _)| p.iter().all(|c| c.is_finite()))
    }

    fn view_dir(pc: usize, fallback_yaw: f32) -> [f32; 3] {
        if let Some(rot) = reflect::get::<[f32; 3]>(pc, "ControlRotation")
            && rot[0].is_finite()
            && rot[1].is_finite()
        {
            return rot_to_dir(rot[0], rot[1]);
        }
        rot_to_dir(0.0, fallback_yaw)
    }

    fn weapon_name_of_pawn(pawn: usize) -> String {
        if pawn == 0 || !unsafe { is_valid_uobj(pawn) } {
            return String::new();
        }
        if let Some(w) = reflect::get::<usize>(pawn, "CurrentWeapon").filter(|&w| w != 0 && unsafe { is_valid_uobj(w) }) {
            let cls = reflect::class_name(w);
            if !cls.is_empty() {
                return cls;
            }
        }
        "fists".to_string()
    }

    fn damage_type_name(event: usize) -> String {
        if event == 0 {
            return String::new();
        }
        let class = unsafe { *((event + 0x18) as *const usize) };
        if class == 0 {
            return String::new();
        }
        let n = reflect::name(unsafe { *((class + OBJ_NAME) as *const i32) }).unwrap_or_default();
        n.trim_start_matches("DmgType_").trim_end_matches("_C").to_string()
    }

    fn send_player_reply(p: Player, lines: &[String]) {
        for line in lines {
            let clean: String = line
                .chars()
                .filter(|c| !matches!(c, '\n' | '\r' | '\t') && !c.is_control())
                .take(240)
                .collect();
            let escaped = clean.replace('\\', "\\\\").replace('"', "'");
            if !players::call_on(p.pc, &format!("ClientMessage \"{escaped}\"")) {
                let _ = players::send(p, &format!("vigil_reply {escaped}"));
            }
        }
    }

    /// Runs on every 100 ms `livemods` pass (10 Hz when players are online; 0 work when empty).
    pub fn tick(dir: &Path, gm: usize, on: &[Player], _now: Instant) {
        STATE.with(|cell| {
            let Ok(mut guard) = cell.try_borrow_mut() else { return };
            let st = guard.get_or_insert_with(|| init_state(dir));
            if st.disabled {
                return;
            }

            // Deliver any completed async admin command replies on the game thread.
            if let Some(worker) = st.worker.as_ref() {
                st.reply_buf.clear();
                worker.try_drain_replies(&mut st.reply_buf);
                for rep in st.reply_buf.drain(..) {
                    if let Some(&p) = on.iter().find(|p| p.pc == rep.pc) {
                        send_player_reply(p, &rep.lines);
                    }
                }
            }

            if !st.cfg.ingest_enabled() {
                return;
            }
            if on.is_empty() && st.known.is_empty() {
                return;
            }

            let t = monotonic_secs();
            let mut present: HashSet<String> = HashSet::with_capacity(on.len());
            let mut active_pcs: HashSet<usize> = HashSet::with_capacity(on.len());

            for &p in on {
                active_pcs.insert(p.pc);
                let sid = resolve_steam_cached(st, gm, p);
                let player_name = if sid == 0 && st.is_testmap { players::name(p) } else { String::new() };
                let player_data = if sid == 0 && st.is_testmap { players::player_data_id(p) } else { 0 };
                let Some(pid) = resolve_player_id(sid, st.is_testmap, &player_name, player_data) else {
                    continue;
                };
                present.insert(pid.clone());

                let tribe = players::tribe_id(p);
                let team_str = tribe.to_string();
                let is_admin = players::is_admin(p) == Some(true);
                let (survivor, dino) = p.resolve();
                let survivor = survivor.map_or(0, ark_modkit::Survivor::ptr);
                let pawn = reflect::get::<usize>(p.pc, "Pawn").unwrap_or(0);
                let is_spectator = reflect::get_bool(p.state, "bIsSpectator").unwrap_or(false)
                    || (pawn != 0 && reflect::is_a(pawn, "SpectatorPawn"));
                let dead = survivor == 0 || reflect::get_bool(survivor, "bIsDead").unwrap_or(false);
                let sleeping = survivor != 0 && reflect::get_bool(survivor, "bIsSleeping").unwrap_or(false);
                let alive = !is_spectator && survivor != 0 && !dead && !sleeping;

                let is_new = !st.known.contains_key(&pid);
                if is_new {
                    let name = players::name(p);
                    if let Some(w) = st.worker.as_ref() {
                        w.try_push(VigilEvent::Join {
                            p: pid.clone(),
                            t,
                            name,
                            team: team_str.clone(),
                        });
                        if alive {
                            w.try_push(VigilEvent::Spawn { p: pid.clone(), t });
                        }
                    }
                    st.known.insert(
                        pid.clone(),
                        KnownPlayer {
                            pawn: survivor,
                            alive,
                            last_weapon: 0,
                            last_clip: 0,
                            last_shot_t: 0.0,
                        },
                    );
                } else if let Some(kp) = st.known.get_mut(&pid) {
                    let respawned = (!kp.alive && alive) || (kp.pawn != 0 && survivor != 0 && kp.pawn != survivor);
                    kp.alive = alive;
                    kp.pawn = survivor;
                    if respawned && let Some(w) = st.worker.as_ref() {
                        w.try_push(VigilEvent::Spawn { p: pid.clone(), t });
                    }
                }

                let loc_actor = if dino != 0 {
                    dino
                } else if survivor != 0 {
                    survivor
                } else {
                    pawn
                };
                if loc_actor == 0 || !unsafe { is_valid_uobj(loc_actor) } {
                    continue;
                }
                let Some((pos, fallback_yaw)) = world_pos_yaw(loc_actor) else {
                    continue;
                };
                let dir = view_dir(p.pc, fallback_yaw);

                let cmc = reflect::get::<usize>(loc_actor, "CharacterMovement")
                    .filter(|&m| m != 0 && unsafe { is_valid_uobj(m) });
                let vel = cmc
                    .and_then(|m| reflect::get::<[f32; 3]>(m, "Velocity"))
                    .filter(|v| v.iter().all(|c| c.is_finite()));
                let movement_mode = cmc
                    .and_then(|m| reflect::get::<u8>(m, "MovementMode"))
                    .unwrap_or(MOVE_NONE);

                let crouch = survivor != 0
                    && (reflect::get_bool(survivor, "bIsCrouched").unwrap_or(false)
                        || reflect::get_bool(survivor, "bIsProne").unwrap_or(false));
                let climbing = survivor != 0 && reflect::get_bool(survivor, "bIsClimbing").unwrap_or(false);
                let carried = survivor != 0
                    && (reflect::get_bool(survivor, "bIsCarried").unwrap_or(false)
                        || reflect::get::<WeakPtr>(survivor, "CarryingDino").is_some_and(|w| weak_get(&w) != 0));
                let seated = survivor != 0
                    && reflect::get::<WeakPtr>(survivor, "SeatedStructure").is_some_and(|w| weak_get(&w) != 0);
                let mounted = dino != 0 || carried || seated;
                let ghost = is_admin
                    && survivor != 0
                    && reflect::get_bool(survivor, "bActorEnableCollision") == Some(false);

                let (flags, on_ground) = compute_tick_flags(TickFlagInputs {
                    alive,
                    spectator: is_spectator,
                    is_admin,
                    crouch,
                    climbing,
                    mounted,
                    ghost,
                    movement_mode,
                });

                let ping = reflect::get::<f32>(p.state, "ExactPing")
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .or_else(|| {
                        reflect::get::<u8>(p.state, "Ping")
                            .filter(|&b| b > 0)
                            .map(|b| f32::from(b) * 4.0)
                    });

                if let Some(w) = st.worker.as_ref() {
                    w.try_push(VigilEvent::Tick {
                        p: pid.clone(),
                        t,
                        pos,
                        dir,
                        vel,
                        g: on_ground,
                        f: flags,
                        team: team_str,
                        ping,
                    });
                }

                // Detect weapon shots via clip decrement on live survivor.
                if alive && survivor != 0 && dino == 0 {
                    let cur_w = reflect::get::<usize>(survivor, "CurrentWeapon")
                        .filter(|&w| w != 0 && unsafe { is_valid_uobj(w) })
                        .unwrap_or(0);
                    let cur_clip = if cur_w != 0 {
                        reflect::get::<i32>(cur_w, "CurrentAmmoInClip").unwrap_or(0)
                    } else {
                        0
                    };
                    if let Some(kp) = st.known.get_mut(&pid) {
                        if cur_w != 0 && kp.last_weapon == cur_w {
                            let fired = kp.last_clip - cur_clip;
                            if (1..=10).contains(&fired) {
                                let wname = reflect::class_name(cur_w);
                                kp.last_shot_t = t;
                                if let Some(worker) = st.worker.as_ref() {
                                    for _ in 0..fired {
                                        worker.try_push(VigilEvent::Shot {
                                            p: pid.clone(),
                                            t,
                                            w: wname.clone(),
                                            dir: Some(dir),
                                        });
                                    }
                                }
                            }
                        }
                        kp.last_weapon = cur_w;
                        kp.last_clip = cur_clip;
                    }
                }
            }

            // Emit `leave` for players who disconnected since the previous pass.
            let gone: Vec<String> = st
                .known
                .keys()
                .filter(|pid| !present.contains(*pid))
                .cloned()
                .collect();
            for pid in gone {
                st.known.remove(&pid);
                if let Some(w) = st.worker.as_ref() {
                    w.try_push(VigilEvent::Leave { p: pid, t });
                }
            }
            st.pc_to_steam.retain(|pc, _| active_pcs.contains(pc));
        });
    }

    /// Handles in-game admin-only `vigil <status|players|inspect|label>` commands asynchronously.
    pub fn client_command(dir: &Path, gm: usize, p: Player, on: &[Player], text: &str) {
        if !authorize_admin_command(players::is_admin(p)) {
            eprintln!(
                "livemods: vigil: ignored command from non-admin {} ({:#x}): {text}",
                players::name(p),
                p.pc
            );
            return;
        }
        let Some(cmd) = parse_vigil_command(text) else {
            return;
        };
        if matches!(cmd, VigilAdminCmd::Help) {
            send_player_reply(p, &help_lines());
            return;
        }
        STATE.with(|cell| {
            let Ok(mut guard) = cell.try_borrow_mut() else { return };
            let st = guard.get_or_insert_with(|| init_state(dir));
            if !st.cfg.admin_enabled() {
                send_player_reply(p, &["[Vigil] disabled: missing /srv/ark/vigil/admin.token".to_string()]);
                return;
            }
            let online: Vec<(u64, String)> = on
                .iter()
                .filter_map(|&op| {
                    let sid = resolve_steam_cached(st, gm, op);
                    (sid != 0).then(|| (sid, players::name(op)))
                })
                .collect();
            let req = AdminRequest { pc: p.pc, cmd, online };
            let queued = st.worker.as_ref().is_some_and(|w| w.try_push_admin(req));
            if !queued {
                send_player_reply(p, &["[Vigil] busy; try again in a moment".to_string()]);
            }
        });
    }

    /// Records a legitimate teleport (`tp`) for `p` so Vigil resets movement deltas cleanly.
    pub fn on_teleport(p: Player) {
        if !INGEST_ACTIVE.load(Ordering::Relaxed) {
            return;
        }
        STATE.with(|cell| {
            let Ok(mut guard) = cell.try_borrow_mut() else { return };
            let Some(st) = guard.as_mut() else { return };
            let sid = resolve_steam_from_pc(st, p.pc);
            if sid == 0 {
                return;
            }
            if let Some(w) = st.worker.as_ref() {
                w.try_push(VigilEvent::Tp {
                    p: sid.to_string(),
                    t: monotonic_secs(),
                });
            }
        });
    }

    /// Optional shot tap from `hitreg` for bow/crossbow arrow claims not already emitted by clip delta.
    pub fn on_hitreg_claim(p: Player, weapon_hint: &str) {
        if !INGEST_ACTIVE.load(Ordering::Relaxed) {
            return;
        }
        STATE.with(|cell| {
            let Ok(mut guard) = cell.try_borrow_mut() else { return };
            let Some(st) = guard.as_mut() else { return };
            let sid = resolve_steam_from_pc(st, p.pc);
            if sid == 0 {
                return;
            }
            let pid = sid.to_string();
            let t = monotonic_secs();
            if let Some(kp) = st.known.get_mut(&pid) {
                if (t - kp.last_shot_t).abs() < 0.15 {
                    return;
                }
                kp.last_shot_t = t;
            }
            let dir = view_dir(p.pc, 0.0);
            if let Some(w) = st.worker.as_ref() {
                w.try_push(VigilEvent::Shot {
                    p: pid,
                    t,
                    w: weapon_hint.to_string(),
                    dir: Some(dir),
                });
            }
        });
    }

    /// Receives `TAP_DAMAGE` and `TAP_DIE` from `livemods_tap_v1` to emit PvP `hit` and `kill` events.
    pub fn on_tap(kind: u32, r: &Regs) {
        if !INGEST_ACTIVE.load(Ordering::Relaxed) {
            return;
        }
        if kind != TAP_DAMAGE && kind != TAP_DIE {
            return;
        }
        let victim = r.rdi;
        if victim == 0 || !unsafe { is_valid_uobj(victim) } || !reflect::is_a(victim, "ShooterCharacter") {
            return;
        }
        let attacker_pc = r.rdx;
        if attacker_pc == 0
            || !unsafe { is_valid_uobj(attacker_pc) }
            || !reflect::is_a(attacker_pc, "ShooterPlayerController")
        {
            return;
        }
        let victim_pc = reflect::get::<usize>(victim, "Controller").unwrap_or(0);
        if victim_pc == 0 || victim_pc == attacker_pc {
            return;
        }

        STATE.with(|cell| {
            let Ok(mut guard) = cell.try_borrow_mut() else { return };
            let Some(st) = guard.as_mut() else { return };
            let attacker_sid = resolve_steam_from_pc(st, attacker_pc);
            let victim_sid = resolve_steam_from_pc(st, victim_pc);
            if attacker_sid == 0 || victim_sid == 0 || attacker_sid == victim_sid {
                return;
            }
            let (att_survivor, att_dino) = ark_server_abi::survivor::resolve(attacker_pc);
            let att_survivor = att_survivor.map_or(0, ark_modkit::Survivor::ptr);
            let riding_dino = att_dino != 0;
            let raw_weapon = if riding_dino {
                String::new()
            } else {
                weapon_name_of_pawn(att_survivor)
            };
            let dmg_type = damage_type_name(r.rsi);
            let t = monotonic_secs();

            if kind == TAP_DAMAGE {
                let amount = r.xmm[0][0];
                if !(amount > 0.0) {
                    return;
                }
                let Some(wname) = classify_weapon_for_hit(&raw_weapon, &dmg_type, riding_dino) else {
                    return;
                };
                let dist = match (
                    world_pos_yaw(if att_survivor != 0 { att_survivor } else { victim }),
                    world_pos_yaw(victim),
                ) {
                    (Some((a, _)), Some((b, _))) => {
                        let dx = a[0] - b[0];
                        let dy = a[1] - b[1];
                        let dz = a[2] - b[2];
                        (dx * dx + dy * dy + dz * dz).sqrt()
                    }
                    _ => 0.0,
                };
                if let Some(worker) = st.worker.as_ref() {
                    worker.try_push(VigilEvent::Hit {
                        p: attacker_sid.to_string(),
                        v: victim_sid.to_string(),
                        t,
                        w: wname,
                        dmg: amount,
                        dist,
                        hg: None,
                    });
                }
            } else if kind == TAP_DIE {
                let wname = classify_weapon_for_hit(&raw_weapon, &dmg_type, riding_dino)
                    .unwrap_or_else(|| if dmg_type.is_empty() { "unknown".into() } else { dmg_type });
                if let Some(worker) = st.worker.as_ref() {
                    worker.try_push(VigilEvent::Kill {
                        p: attacker_sid.to_string(),
                        v: victim_sid.to_string(),
                        t,
                        w: wname,
                    });
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn resolves_server_name_isolating_testmaps_from_live_maps() {
        assert_eq!(
            resolve_server_name(Path::new("/srv/ark/maps/TheIsland"), None, Some("TheIsland")),
            "TheIsland"
        );
        assert_eq!(
            resolve_server_name(Path::new("/srv/ark/testmaps/vigil-test"), Some("vigil-test"), Some("TheIsland")),
            "vigil-test"
        );
        assert_eq!(
            resolve_server_name(Path::new("/srv/ark/testmaps/vigil-test"), None, Some("TheIsland")),
            "vigil-test"
        );
        assert_eq!(vigil_instance_id("vigil-test"), "ark/vigil-test");
        assert_eq!(normalize_endpoint("http://127.0.0.1:7780/"), "127.0.0.1:7780");
        assert_eq!(
            resolve_player_id(76561198090749127, false, "Jon", 1),
            Some("76561198090749127".into())
        );
        assert_eq!(resolve_player_id(0, false, "SwarmBot0001", 42), None);
        assert_eq!(
            resolve_player_id(0, true, "SwarmBot0001", 42),
            Some("testmap:SwarmBot0001".into())
        );
        assert_eq!(resolve_player_id(0, true, "", 42), Some("testmap:42".into()));
    }

    #[test]
    fn tick_flags_handle_admin_exempt_riding_dead_spectator_and_movement_modes() {
        // Admin flying gets exempt (16), never glide (128).
        let (f, g) = compute_tick_flags(TickFlagInputs {
            alive: true,
            is_admin: true,
            movement_mode: MOVE_FLYING,
            ..Default::default()
        });
        assert_eq!(f, FLAG_EXEMPT);
        assert!(!g);

        // Admin ghosting while walking gets exempt (16).
        let (f, g) = compute_tick_flags(TickFlagInputs {
            alive: true,
            is_admin: true,
            ghost: true,
            movement_mode: MOVE_WALKING,
            ..Default::default()
        });
        assert_eq!(f, FLAG_EXEMPT);
        assert!(g);

        // Non-admin flying (Tek jetpack / glider) gets glide (128), NOT exempt.
        let (f, g) = compute_tick_flags(TickFlagInputs {
            alive: true,
            is_admin: false,
            movement_mode: MOVE_FLYING,
            ..Default::default()
        });
        assert_eq!(f, FLAG_GLIDE);
        assert!(!g);

        // Riding a dino sets mounted (8), crouching sets crouch (1), swimming sets swim (2).
        let (f, g) = compute_tick_flags(TickFlagInputs {
            alive: true,
            crouch: true,
            mounted: true,
            movement_mode: MOVE_SWIMMING,
            ..Default::default()
        });
        assert_eq!(f, FLAG_CROUCH | FLAG_MOUNTED | FLAG_SWIM);
        assert!(!g);

        // Dead / KO sets dead (32) and on_ground=false.
        let (f, g) = compute_tick_flags(TickFlagInputs {
            alive: false,
            movement_mode: MOVE_WALKING,
            ..Default::default()
        });
        assert_eq!(f, FLAG_DEAD);
        assert!(!g);

        // Admin spectator gets spectator (64) | exempt (16).
        let (f, g) = compute_tick_flags(TickFlagInputs {
            alive: false,
            spectator: true,
            is_admin: true,
            ..Default::default()
        });
        assert_eq!(f, FLAG_SPECTATOR | FLAG_EXEMPT);
        assert!(!g);
    }

    #[test]
    fn encodes_valid_json_batches_with_escaping_and_finite_sanitization() {
        let events = vec![
            VigilEvent::Join {
                p: "76561198090749127".into(),
                t: 12.3456,
                name: "Jon \"Admin\"\\\nBob".into(),
                team: "100001".into(),
            },
            VigilEvent::Tick {
                p: "76561198090749127".into(),
                t: 12.445,
                pos: [1234.56, -987.64, f32::NAN],
                dir: rot_to_dir(0.0, 90.0),
                vel: Some([100.0, 0.0, -5.5]),
                g: true,
                f: FLAG_MOUNTED,
                team: "100001".into(),
                ping: Some(42.3),
            },
            VigilEvent::Tp {
                p: "76561198090749127".into(),
                t: 13.0,
            },
            VigilEvent::Hit {
                p: "76561198090749127".into(),
                v: "76561199000000001".into(),
                t: 13.5,
                w: "melee:WeapSword_C".into(),
                dmg: 95.2,
                dist: 180.0,
                hg: Some("head".into()),
            },
            VigilEvent::Kill {
                p: "76561198090749127".into(),
                v: "76561199000000001".into(),
                t: 13.6,
                w: "WeapRifle_C".into(),
            },
        ];
        let raw = encode_batch("vigil-test", &events);
        let parsed: Value = serde_json::from_str(&raw).expect("valid Vigil batch JSON");
        assert_eq!(parsed["server"], "vigil-test");
        assert_eq!(parsed["game"], "ark");
        let arr = parsed["events"].as_array().unwrap();
        assert_eq!(arr.len(), 5);
        assert_eq!(arr[0]["k"], "join");
        assert_eq!(arr[0]["name"], "Jon \"Admin\"\\\nBob");
        assert_eq!(arr[1]["k"], "tick");
        assert_eq!(arr[1]["pos"][2], 0.0);
        assert_eq!(arr[1]["f"], FLAG_MOUNTED);
        assert_eq!(arr[1]["g"], true);
        assert_eq!(arr[2]["k"], "tp");
        assert_eq!(arr[3]["k"], "hit");
        assert_eq!(arr[3]["w"], "melee:WeapSword_C");
        assert_eq!(arr[3]["hg"], "head");
        assert_eq!(arr[4]["k"], "kill");
    }

    #[test]
    fn weapon_classification_and_read_only_action_filter() {
        assert_eq!(
            classify_weapon_for_hit("WeapSword_C", "Melee", false).as_deref(),
            Some("melee:WeapSword_C")
        );
        assert_eq!(
            classify_weapon_for_hit("WeapOneShotRifle_C", "Bullet", false).as_deref(),
            Some("WeapOneShotRifle_C")
        );
        assert_eq!(classify_weapon_for_hit("", "Fire", false), None);
        assert_eq!(classify_weapon_for_hit("riding Rex", "DinoBite", true), None);
        assert_eq!(hit_group_from_bone("c_head"), Some("head"));
        assert_eq!(hit_group_from_bone("c_spine_02"), Some("chest"));

        let resp = r#"{"ok":true,"actions":[
            {"p":"76561199000000001","do":"notify","reason":"aim anomaly","score":0.82},
            {"p":"76561199000000002","do":"kick","reason":"speed","score":0.99},
            {"p":"76561199000000003","do":"ban","reason":"aimbot","score":0.999}
        ]}"#;
        let (notifies, ignored) = parse_ingest_actions(resp);
        assert_eq!(notifies.len(), 1);
        assert_eq!(notifies[0].player, "76561199000000001");
        assert_eq!(ignored, 2);
    }

    #[test]
    fn bounded_queue_drops_newest_when_full_without_blocking() {
        let mut q = BoundedEventQueue::with_capacity(3);
        for i in 0..5 {
            let ok = q.push(VigilEvent::Tp {
                p: format!("7656119900000000{i}"),
                t: i as f64,
            });
            assert_eq!(ok, i < 3);
        }
        assert_eq!(q.len(), 3);
        assert_eq!(q.dropped(), 2);
        let mut out = Vec::new();
        q.drain_up_to(2, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn parses_vigil_commands_and_enforces_strict_admin_gating() {
        assert!(is_vigil_command("vigil status"));
        assert!(is_vigil_command("arkmods vigil players"));
        assert!(is_vigil_command("VIGIL"));
        assert!(!is_vigil_command("vigilante"));
        assert!(!is_vigil_command("arkmods ping"));

        assert_eq!(parse_vigil_command("vigil"), Some(VigilAdminCmd::Status));
        assert_eq!(parse_vigil_command("vigil status"), Some(VigilAdminCmd::Status));
        assert_eq!(parse_vigil_command("arkmods vigil players"), Some(VigilAdminCmd::Players));
        assert_eq!(
            parse_vigil_command("vigil inspect Jon Doe"),
            Some(VigilAdminCmd::Inspect { query: "Jon Doe".into() })
        );
        assert_eq!(
            parse_vigil_command("vigil label 76561198090749127 clean trusted friend"),
            Some(VigilAdminCmd::Label {
                target: "76561198090749127".into(),
                label: VigilLabel::Clean,
                note: "trusted friend".into(),
            })
        );
        assert_eq!(
            parse_vigil_command("vigil label 76561198090749127 cheat"),
            Some(VigilAdminCmd::Label {
                target: "76561198090749127".into(),
                label: VigilLabel::Cheat,
                note: String::new(),
            })
        );
        assert_eq!(parse_vigil_command("vigil label 123 bogus"), Some(VigilAdminCmd::Help));

        assert!(authorize_admin_command(Some(true)));
        assert!(!authorize_admin_command(Some(false)));
        assert!(!authorize_admin_command(None));
    }

    #[test]
    fn parses_chunked_http_responses() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"ok\":t\r\n4\r\nrue}\r\n0\r\n\r\n";
        let resp = parse_http_response(raw).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, r#"{"ok":true}"#);
    }

    #[test]
    fn worker_flushes_batches_executes_admin_queries_and_joins_cleanly() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::clone(&stop);
        let received = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let received2 = Arc::clone(&received);

        let srv = thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut br = BufReader::new(stream.try_clone().unwrap());
                        let mut req_line = String::new();
                        if br.read_line(&mut req_line).is_err() {
                            continue;
                        }
                        let mut content_len = 0usize;
                        loop {
                            let mut h = String::new();
                            match br.read_line(&mut h) {
                                Ok(0) | Err(_) => break,
                                Ok(_) if h == "\r\n" || h == "\n" => break,
                                Ok(_) => {
                                    if let Some((k, v)) = h.split_once(':')
                                        && k.trim().eq_ignore_ascii_case("content-length")
                                    {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                        let mut body = vec![0u8; content_len];
                        if content_len > 0 {
                            let _ = br.read_exact(&mut body);
                        }
                        let body_str = String::from_utf8_lossy(&body).into_owned();
                        received2.lock().unwrap().push((req_line.trim().to_string(), body_str));

                        let resp_body = if req_line.starts_with("POST /v1/ingest ") {
                            r#"{"ok":true}"#
                        } else if req_line.starts_with("GET /v1/status ") {
                            r#"{"uptime_sec":125,"enforce":"off","record":true,"players":1,"review":0,"flagged":0,"servers":[{"id":"ark/vigil-test","players":1,"review":0,"flagged":0}]}"#
                        } else {
                            r#"{"ok":true,"windows":3}"#
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let cfg = VigilConfig {
            endpoint: addr.to_string(),
            server: "vigil-test".into(),
            api_key: Some("test-key".into()),
            admin_token: Some("test-admin".into()),
        };
        let mut worker = VigilWorker::spawn(cfg, Duration::from_millis(25)).unwrap();

        assert!(worker.try_push(VigilEvent::Join {
            p: "76561199000000001".into(),
            t: 1.0,
            name: "Bot1".into(),
            team: "50001".into(),
        }));
        assert!(worker.try_push_admin(AdminRequest {
            pc: 0x1234,
            cmd: VigilAdminCmd::Status,
            online: vec![(76561199000000001, "Bot1".into())],
        }));

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut replies = Vec::new();
        while Instant::now() < deadline {
            worker.try_drain_replies(&mut replies);
            if !replies.is_empty() && worker.stats().batches_sent >= 1 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        assert!(worker.stats().batches_sent >= 1, "expected ingest batch flush");
        assert_eq!(worker.stats().events_sent, 1);
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].pc, 0x1234);
        assert!(replies[0].lines[0].contains("enforce=off record=on"), "{:?}", replies[0].lines);

        // Hot-swap shutdown must join cleanly & quickly.
        let t0 = Instant::now();
        worker.shutdown();
        assert!(t0.elapsed() < Duration::from_secs(2));

        stop.store(true, Ordering::Relaxed);
        srv.join().unwrap();

        let reqs = received.lock().unwrap();
        assert!(reqs.iter().any(|(l, b)| l.starts_with("POST /v1/ingest ") && b.contains("\"server\":\"vigil-test\"")));
        assert!(reqs.iter().any(|(l, _)| l.starts_with("GET /v1/status ")));
    }
}

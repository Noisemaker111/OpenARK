//! Steam A2S UDP query responder (`A2S_INFO`, `A2S_PLAYER`, `A2S_RULES`) matching ARK: Survival
//! Evolved's server browser format, including per-peer challenge tokens and Valve split-packet
//! fragmentation (`0xFF 0xFF 0xFF 0xFE`).
//!
//! Verified against `installer/src/server_info.rs`, `helpers/steam-content/src/a2s.rs`, and
//! `ark-render/crates/livemods/src/mod_rules.rs`:
//! - `A2S_INFO` (`'T' "Source Engine Query\0"`): responds `'I'`, protocol `0x11`, server name,
//!   map name (`"TheIsland"`), folder (`"ark_survival_evolved"`), game (`"ARK: Survival Evolved"`),
//!   Steam AppID `346110`, players, max_players, bots, server type `'d'`, env `'l'`/`'w'`,
//!   visibility (passworded), VAC, version, EDF (`0x80 | 0x10 | 0x20 | 0x01`: port, SteamID,
//!   keywords, game_id).
//! - `A2S_PLAYER` (`'U' <i32 challenge>`): challenges `-1` or mismatched tokens with `'A' <i32>`;
//!   valid tokens reply `'D'`, player count, then `(index u8, name CStr, score i32, duration f32)`.
//! - `A2S_RULES` (`'V' <i32 challenge>`): challenges `-1` or mismatched tokens with `'A' <i32>`;
//!   valid tokens reply `'E'`, `u16` pair count, then NUL-terminated `key`/`value` pairs including
//!   ARK's standard tags (`OWNINGID`, `OWNINGNAME`, `SESSIONISPVE_i`, `HASACTIVEMODS_i`,
//!   `MOD0_s..MOD<n>_s` formatted as `<id>:<32-hex-GUID>`, `CUSTOMSERVERNAME_s`, `DAYTIME_s`,
//!   `SERVERUSESBATTLEYE_b`, plus optional custom rules like `ARKSTREAM_s`). Replies exceeding
//!   `max_packet_size` (default `1248`) split with Valve's `FF FF FF FE` header.

use crate::bitstream::Guid;
use crate::trace::{NetTraceRecord, NetTraceWriter, TraceDir};
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// ARK: Survival Evolved Steam AppID (346110 > u16::MAX, so A2S_INFO carries 0 in the legacy
/// 16-bit ID slot and the full 64-bit GameID in the EDF `0x01` field).
pub const ARK_STEAM_APP_ID: u64 = 346110;
/// Single-packet header (`FF FF FF FF`).
pub const SINGLE_HEADER: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];
/// Split-packet header (`FF FF FF FE`).
pub const SPLIT_HEADER: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFE];
/// Default max single UDP datagram payload size for A2S split packets.
pub const DEFAULT_A2S_MAX_PACKET: usize = 1248;

/// Player entry advertised in `A2S_PLAYER`.
#[derive(Clone, Debug, PartialEq)]
pub struct A2sPlayer {
    pub name: String,
    pub score: i32,
    pub duration_secs: f32,
}

/// Default ARK server build version advertised in `A2S_INFO` server name (`- (v361.7)`).
pub const ARK_A2S_BUILD_VERSION: &str = "361.7";
/// Default stock Steam `A2S_INFO` version field (`1.0.0.0`).
pub const ARK_A2S_STEAM_VERSION: &str = "1.0.0.0";
/// Default stock `SESSIONFLAGS` value (`683`).
pub const ARK_DEFAULT_SESSION_FLAGS: u32 = 683;

/// Live server snapshot advertised over A2S.
#[derive(Clone, Debug)]
pub struct A2sState {
    pub server_name: String,
    /// Optional ARK build suffix (e.g. `Some("361.7")`), appended in `A2S_INFO` as
    /// `"<server_name> - (v361.7)"` to match stock `ShooterGameServer`.
    pub ark_version: Option<String>,
    pub map_name: String,
    pub folder: String,
    pub game_name: String,
    pub app_id: u64,
    pub game_port: u16,
    pub server_steam_id: u64,
    pub max_players: u8,
    pub bots: u8,
    pub password_protected: bool,
    pub vac_secure: bool,
    pub is_pve: bool,
    pub battleye: bool,
    pub version: String,
    pub day_time: String,
    pub keywords: String,
    /// Optional cluster ID (`ClusterId_s` in `A2S_RULES` when non-empty).
    pub cluster_id: Option<String>,
    /// Stock `GameMode_s` rule (default `"TestGameMode_C"`).
    pub game_mode: String,
    /// Stock `SEARCHKEYWORDS_s` rule (default `"Custom"`).
    pub search_keywords: String,
    /// Stock `MATCHTIMEOUT_f` rule (default `120.0`).
    pub match_timeout: f32,
    /// Stock `SESSIONFLAGS` rule (default `683`).
    pub session_flags: u32,
    /// Stock `Networking_i` rule: `true` -> `"1"` (raw UDP sockets, required for direct UDP),
    /// `false` -> `"0"` (SteamSockets / GameNetworkingSockets).
    pub raw_sockets: bool,
    /// Stock `ALLOWDOWNLOADCHARS_i` rule.
    pub allow_download_chars: bool,
    /// Stock `ALLOWDOWNLOADITEMS_i` rule.
    pub allow_download_items: bool,
    /// Stock `OFFICIALSERVER_i` rule.
    pub official_server: bool,
    /// Stock `LEGACY_i` rule (advertised in both `A2S_INFO` keywords and `A2S_RULES`).
    pub legacy: bool,
    /// Stock `ModId_l` rule (total conversion mod ID, `0` for standard servers).
    pub mod_id_tc: u64,
    /// Optional cap on how many `MOD{i}_s` entries are emitted in `A2S_RULES` (`None` = all mods;
    /// stock `ShooterGameServer` caps at `Some(4)`).
    pub max_advertised_mods: Option<usize>,
    /// Optional OS environment byte override (`b'l'` Linux, `b'w'` Windows); `None` uses host OS.
    pub environment_override: Option<u8>,
    /// Active Workshop mods `(mod_id, guid)` advertised as `MOD0_s`, `MOD1_s`, ...
    pub mods: Vec<(u64, Guid)>,
    /// Extra rules (e.g. `ARKSTREAM_s`, `OPENARK_PAYLOAD_s`, `OPENARK_NATIVE_i`).
    pub extra_rules: BTreeMap<String, String>,
    /// Online players for `A2S_INFO` count and `A2S_PLAYER`.
    pub players: Vec<A2sPlayer>,
    /// Require challenge token on `A2S_INFO` (Steam's anti-reflection mode, default false so
    /// direct clients work; clients sending a challenge token are always validated).
    pub require_info_challenge: bool,
    /// Max UDP packet size before splitting (`A2S_RULES` / `A2S_PLAYER`).
    pub max_packet_size: usize,
    /// When true (seamless handover pause), silently drop all A2S queries so reconnecting
    /// clients wait for the incoming server to bind the query port instead of reading our
    /// dying server's A2S reply.
    pub paused: bool,
}

impl Default for A2sState {
    fn default() -> Self {
        Self {
            server_name: "OpenARK Native Server".into(),
            ark_version: None,
            map_name: "TheIsland".into(),
            folder: "ark_survival_evolved".into(),
            game_name: "ARK: Survival Evolved".into(),
            app_id: ARK_STEAM_APP_ID,
            game_port: 7777,
            server_steam_id: 90100000000000001,
            max_players: 70,
            bots: 0,
            password_protected: false,
            vac_secure: true,
            is_pve: true,
            battleye: false,
            version: ARK_A2S_STEAM_VERSION.into(),
            day_time: "0".into(),
            keywords: String::new(),
            cluster_id: None,
            game_mode: "TestGameMode_C".into(),
            search_keywords: "Custom".into(),
            match_timeout: 120.0,
            session_flags: ARK_DEFAULT_SESSION_FLAGS,
            raw_sockets: true,
            allow_download_chars: true,
            allow_download_items: true,
            official_server: false,
            legacy: false,
            mod_id_tc: 0,
            max_advertised_mods: None,
            environment_override: None,
            mods: Vec::new(),
            extra_rules: BTreeMap::new(),
            players: Vec::new(),
            require_info_challenge: false,
            max_packet_size: DEFAULT_A2S_MAX_PACKET,
            paused: false,
        }
    }
}

impl A2sState {
    /// Builds an `A2sState` pre-configured to match stock Linux `ShooterGameServer` wire output
    /// (including `" - (v361.7)"` name suffix, 4-mod `A2S_RULES` cap, and `Networking_i = 1`).
    pub fn stock_ark(
        server_name: impl Into<String>,
        map_name: impl Into<String>,
        game_port: u16,
        server_steam_id: u64,
    ) -> Self {
        Self {
            server_name: server_name.into(),
            ark_version: Some(ARK_A2S_BUILD_VERSION.into()),
            map_name: map_name.into(),
            game_port,
            server_steam_id,
            max_advertised_mods: Some(4),
            ..Self::default()
        }
    }

    fn open_public_slots(&self) -> u8 {
        self.max_players
            .saturating_sub(self.players.len().min(255) as u8)
    }

    /// Builds the full ARK `A2S_RULES` key-value table matching stock `ShooterGameServer`
    /// (`UpdatePublishedSettings`) + OpenARK's `MOD0_s..MOD<n>_s` convention, sorted ASCII
    /// case-insensitively exactly as Steam's `ISteamGameServer` emits them.
    pub fn build_rules(&self) -> Vec<(String, String)> {
        let mut rules: Vec<(String, String)> = Vec::with_capacity(28 + self.mods.len());
        let open_conn = self.open_public_slots().to_string();
        let steam_id = self.server_steam_id.to_string();

        rules.push(("ALLOWDOWNLOADCHARS_i".into(), if self.allow_download_chars { "1" } else { "0" }.into()));
        rules.push(("ALLOWDOWNLOADITEMS_i".into(), if self.allow_download_items { "1" } else { "0" }.into()));
        if let Some(ref cid) = self.cluster_id
            && !cid.is_empty()
        {
            rules.push(("ClusterId_s".into(), cid.clone()));
        }
        rules.push(("CUSTOMSERVERNAME_s".into(), self.server_name.to_ascii_lowercase()));
        rules.push(("DayTime_s".into(), self.day_time.clone()));
        rules.push(("GameMode_s".into(), self.game_mode.clone()));
        rules.push(("HASACTIVEMODS_i".into(), if self.mods.is_empty() { "0" } else { "1" }.into()));
        rules.push(("LEGACY_i".into(), if self.legacy { "1" } else { "0" }.into()));
        rules.push(("MATCHTIMEOUT_f".into(), format!("{:.6}", self.match_timeout)));

        let mod_limit = self.max_advertised_mods.unwrap_or(self.mods.len());
        for (i, &(id, guid)) in self.mods.iter().take(mod_limit).enumerate() {
            let val = if guid == Guid::ZERO {
                id.to_string()
            } else {
                format!("{id}:{}", guid.to_ark_hex())
            };
            rules.push((format!("MOD{i}_s"), val));
        }

        rules.push(("ModId_l".into(), self.mod_id_tc.to_string()));
        rules.push(("Networking_i".into(), if self.raw_sockets { "1" } else { "0" }.into()));
        rules.push(("NUMOPENPUBCONN".into(), open_conn));
        rules.push(("OFFICIALSERVER_i".into(), if self.official_server { "1" } else { "0" }.into()));
        rules.push(("OWNINGID".into(), steam_id.clone()));
        rules.push(("OWNINGNAME".into(), steam_id.clone()));
        rules.push(("P2PADDR".into(), steam_id));
        rules.push(("P2PPORT".into(), self.game_port.to_string()));
        rules.push(("SEARCHKEYWORDS_s".into(), self.search_keywords.clone()));
        rules.push(("ServerPassword_b".into(), if self.password_protected { "true" } else { "false" }.into()));
        rules.push(("SERVERUSESBATTLEYE_b".into(), if self.battleye { "true" } else { "false" }.into()));
        rules.push(("SESSIONFLAGS".into(), self.session_flags.to_string()));
        rules.push(("SESSIONISPVE_i".into(), if self.is_pve { "1" } else { "0" }.into()));

        for (k, v) in &self.extra_rules {
            if let Some(existing) = rules.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(k)) {
                existing.0 = k.clone();
                existing.1 = v.clone();
            } else {
                rules.push((k.clone(), v.clone()));
            }
        }

        rules.sort_by_key(|a| a.0.to_ascii_lowercase());
        rules
    }

    /// Encodes the single-packet `A2S_INFO` reply (`FF FF FF FF 'I' ...`) matching stock
    /// `ShooterGameServer` byte-for-byte.
    pub fn encode_info(&self) -> Vec<u8> {
        let mut p = Vec::with_capacity(256);
        p.extend_from_slice(&SINGLE_HEADER);
        p.push(b'I');
        p.push(0x11); // Protocol version 17
        let display_name = match &self.ark_version {
            Some(ver) if !ver.is_empty() && !self.server_name.contains(" - (v") => {
                format!("{} - (v{ver})", self.server_name)
            }
            _ => self.server_name.clone(),
        };
        write_cstr(&mut p, &display_name);
        write_cstr(&mut p, &self.map_name);
        write_cstr(&mut p, &self.folder);
        write_cstr(&mut p, &self.game_name);
        let short_id: u16 = u16::try_from(self.app_id).unwrap_or(0);
        p.extend_from_slice(&short_id.to_le_bytes());
        p.push(self.players.len().min(255) as u8);
        p.push(self.max_players);
        p.push(self.bots);
        p.push(b'd'); // Dedicated server
        let env = self.environment_override.unwrap_or(if cfg!(target_os = "windows") { b'w' } else { b'l' });
        p.push(env);
        p.push(u8::from(self.password_protected));
        p.push(u8::from(self.vac_secure));
        write_cstr(&mut p, &self.version);

        // Extra Data Flag (EDF): Port (0x80) | SteamID (0x10) | Keywords (0x20) | GameID (0x01) = 0xB1.
        // Stock SteamGameServer emits a leading comma before `OWNINGID:...` and includes
        // `P2PADDR`, `P2PPORT`, and `LEGACY_i`.
        let keywords = if self.keywords.is_empty() {
            let legacy_i = u8::from(self.legacy);
            format!(
                ",OWNINGID:{},OWNINGNAME:{},NUMOPENPUBCONN:{},P2PADDR:{},P2PPORT:{},LEGACY_i:{}",
                self.server_steam_id,
                self.server_steam_id,
                self.open_public_slots(),
                self.server_steam_id,
                self.game_port,
                legacy_i,
            )
        } else {
            self.keywords.clone()
        };
        let edf: u8 = 0x80 | 0x10 | 0x20 | 0x01;
        p.push(edf);
        p.extend_from_slice(&self.game_port.to_le_bytes());
        p.extend_from_slice(&self.server_steam_id.to_le_bytes());
        write_cstr(&mut p, &keywords);
        p.extend_from_slice(&self.app_id.to_le_bytes());
        p
    }

    /// Encodes the single-packet `A2S_PLAYER` reply (`FF FF FF FF 'D' ...`).
    pub fn encode_players(&self) -> Vec<u8> {
        let mut p = Vec::with_capacity(64 + self.players.len() * 24);
        p.extend_from_slice(&SINGLE_HEADER);
        p.push(b'D');
        p.push(self.players.len().min(255) as u8);
        for (i, pl) in self.players.iter().take(255).enumerate() {
            p.push(i as u8);
            write_cstr(&mut p, &pl.name);
            p.extend_from_slice(&pl.score.to_le_bytes());
            p.extend_from_slice(&pl.duration_secs.to_le_bytes());
        }
        p
    }

    /// Encodes the full `A2S_RULES` payload (`FF FF FF FF 'E' <u16 count> ...`).
    pub fn encode_rules(&self) -> Vec<u8> {
        let rules = self.build_rules();
        let mut p = Vec::with_capacity(256 + rules.len() * 32);
        p.extend_from_slice(&SINGLE_HEADER);
        p.push(b'E');
        p.extend_from_slice(&(rules.len().min(u16::MAX as usize) as u16).to_le_bytes());
        for (k, v) in rules.into_iter().take(u16::MAX as usize) {
            write_cstr(&mut p, &k);
            write_cstr(&mut p, &v);
        }
        p
    }
}

fn write_cstr(buf: &mut Vec<u8>, s: &str) {
    for &b in s.as_bytes() {
        if b != 0 {
            buf.push(b);
        }
    }
    buf.push(0);
}

/// Splits a single-packet A2S reply into Valve `FF FF FF FE` datagrams when it exceeds
/// `max_packet_size`. Compatible with `steam_content::a2s::Split`.
pub fn split_a2s_reply(full: Vec<u8>, max_packet_size: usize, message_id: i32) -> Vec<Vec<u8>> {
    let max_pkt = max_packet_size.max(64);
    if full.len() <= max_pkt {
        return vec![full];
    }
    // 12-byte split header: 4B magic + 4B msg_id + 1B total + 1B part_num + 2B max_size.
    let chunk_cap = max_pkt - 12;
    let total = full.len().div_ceil(chunk_cap);
    let total_u8 = total.min(255) as u8;
    // Clear high bit of message_id (high bit means bzip2 compressed).
    let safe_id = message_id & 0x7FFF_FFFF;
    full.chunks(chunk_cap)
        .take(255)
        .enumerate()
        .map(|(idx, chunk)| {
            let mut pkt = Vec::with_capacity(12 + chunk.len());
            pkt.extend_from_slice(&SPLIT_HEADER);
            pkt.extend_from_slice(&safe_id.to_le_bytes());
            pkt.push(total_u8);
            pkt.push(idx as u8);
            pkt.extend_from_slice(&(max_pkt as u16).to_le_bytes());
            pkt.extend_from_slice(chunk);
            pkt
        })
        .collect()
}

/// Pure packet-level Steam A2S query responder (usable both in tests and live UDP).
pub struct A2sResponder {
    secret: u64,
    next_split_id: AtomicI32,
}

impl A2sResponder {
    pub fn new(secret: u64) -> Self {
        Self { secret, next_split_id: AtomicI32::new(1) }
    }

    /// Computes a deterministic per-peer stateless challenge token valid across a 60-second bucket.
    pub fn challenge_for(&self, peer: SocketAddr, bucket: u64) -> i32 {
        let mut h: u64 = self.secret ^ 0x9E37_79B9_7F4A_7C15;
        match peer.ip() {
            IpAddr::V4(v4) => {
                h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ u64::from(u32::from(v4));
            }
            IpAddr::V6(v6) => {
                let b = v6.octets();
                let lo = u64::from_le_bytes(b[0..8].try_into().unwrap());
                let hi = u64::from_le_bytes(b[8..16].try_into().unwrap());
                h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ lo ^ hi;
            }
        }
        h = h.wrapping_mul(0x94D0_49BB_1331_11EB) ^ u64::from(peer.port()) ^ bucket;
        let token = ((h ^ (h >> 32)) as i32) & 0x7FFF_FFFF;
        if token == 0 || token == -1 { 0x1357_2468 } else { token }
    }

    fn verify_challenge(&self, peer: SocketAddr, token: i32, now_secs: u64) -> bool {
        if token == -1 || token == 0 {
            return false;
        }
        let bucket = now_secs / 60;
        token == self.challenge_for(peer, bucket)
            || (bucket > 0 && token == self.challenge_for(peer, bucket - 1))
    }

    fn challenge_packet(&self, peer: SocketAddr, now_secs: u64) -> Vec<u8> {
        let token = self.challenge_for(peer, now_secs / 60);
        let mut p = Vec::with_capacity(9);
        p.extend_from_slice(&SINGLE_HEADER);
        p.push(b'A');
        p.extend_from_slice(&token.to_le_bytes());
        p
    }

    /// Processes one incoming UDP query packet and returns zero or more UDP reply datagrams.
    pub fn handle(&self, req: &[u8], peer: SocketAddr, state: &A2sState, now_secs: u64) -> Vec<Vec<u8>> {
        if req.len() < 5 || req[..4] != SINGLE_HEADER {
            return Vec::new();
        }
        match req[4] {
            // A2S_INFO: FF FF FF FF 'T' "Source Engine Query\0" [optional 4-byte challenge]
            b'T' => {
                const PREFIX: &[u8] = b"\xff\xff\xff\xffTSource Engine Query\0";
                if !req.starts_with(PREFIX) {
                    return Vec::new();
                }
                let tail = &req[PREFIX.len()..];
                if tail.len() >= 4 {
                    let tok = i32::from_le_bytes(tail[0..4].try_into().unwrap());
                    if !self.verify_challenge(peer, tok, now_secs) {
                        return vec![self.challenge_packet(peer, now_secs)];
                    }
                } else if state.require_info_challenge {
                    return vec![self.challenge_packet(peer, now_secs)];
                }
                vec![state.encode_info()]
            }
            // A2S_PLAYER: FF FF FF FF 'U' <i32 challenge>
            b'U' => {
                if req.len() < 9 {
                    return Vec::new();
                }
                let tok = i32::from_le_bytes(req[5..9].try_into().unwrap());
                if !self.verify_challenge(peer, tok, now_secs) {
                    return vec![self.challenge_packet(peer, now_secs)];
                }
                let msg_id = self.next_split_id.fetch_add(1, Ordering::Relaxed);
                split_a2s_reply(state.encode_players(), state.max_packet_size, msg_id)
            }
            // A2S_RULES: FF FF FF FF 'V' <i32 challenge>
            b'V' => {
                if req.len() < 9 {
                    return Vec::new();
                }
                let tok = i32::from_le_bytes(req[5..9].try_into().unwrap());
                if !self.verify_challenge(peer, tok, now_secs) {
                    return vec![self.challenge_packet(peer, now_secs)];
                }
                let msg_id = self.next_split_id.fetch_add(1, Ordering::Relaxed);
                split_a2s_reply(state.encode_rules(), state.max_packet_size, msg_id)
            }
            _ => Vec::new(),
        }
    }
}

/// Live UDP listener thread serving Steam A2S queries against a shared [`A2sState`].
pub struct A2sUdpServer {
    addr: SocketAddr,
    state: Arc<RwLock<A2sState>>,
    trace: Arc<RwLock<Option<Arc<NetTraceWriter>>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl A2sUdpServer {
    pub fn bind(bind_addr: &str, initial_state: A2sState) -> std::io::Result<Self> {
        let sock = UdpSocket::bind(bind_addr)?;
        sock.set_read_timeout(Some(Duration::from_millis(50)))?;
        let addr = sock.local_addr()?;
        let state = Arc::new(RwLock::new(initial_state));
        let trace: Arc<RwLock<Option<Arc<NetTraceWriter>>>> = Arc::new(RwLock::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let state_bg = Arc::clone(&state);
        let trace_bg = Arc::clone(&trace);
        let stop_bg = Arc::clone(&stop);
        let secret = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let responder = A2sResponder::new(secret ^ 0xA250_5354_4541_4D01);

        let handle = thread::spawn(move || {
            let mut buf = [0u8; 2048];
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok((n, peer)) = sock.recv_from(&mut buf) else {
                    continue;
                };
                let req = &buf[..n];
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let op_name = if req.len() >= 5 && req[..4] == SINGLE_HEADER {
                    match req[4] {
                        b'T' => "A2S_INFO",
                        b'U' => "A2S_PLAYER",
                        b'V' => "A2S_RULES",
                        _ => "A2S_OTHER",
                    }
                } else {
                    "A2S_UNKNOWN"
                };
                let tracer = trace_bg.read().ok().and_then(|g| g.clone());
                if let Some(ref tr) = tracer {
                    tr.record(
                        &NetTraceRecord::new(0.0, TraceDir::In, "a2s")
                            .with_peer(peer)
                            .with_name(op_name)
                            .with_bytes(n)
                            .with_hex_prefix(req, 32),
                    );
                }
                let replies = {
                    let guard = state_bg.read().unwrap();
                    if guard.paused {
                        Vec::new()
                    } else {
                        responder.handle(req, peer, &guard, now)
                    }
                };
                for pkt in replies {
                    let _ = sock.send_to(&pkt, peer);
                    if let Some(ref tr) = tracer {
                        let rep_name = if pkt.len() >= 5 && pkt[..4] == SINGLE_HEADER {
                            match pkt[4] {
                                b'I' => "A2S_INFO_REPLY",
                                b'A' => "A2S_CHALLENGE",
                                b'D' => "A2S_PLAYER_REPLY",
                                b'E' => "A2S_RULES_REPLY",
                                _ => "A2S_REPLY",
                            }
                        } else if pkt.len() >= 4 && pkt[..4] == SPLIT_HEADER {
                            "A2S_SPLIT_REPLY"
                        } else {
                            "A2S_REPLY"
                        };
                        tr.record(
                            &NetTraceRecord::new(0.0, TraceDir::Out, "a2s")
                                .with_peer(peer)
                                .with_name(rep_name)
                                .with_bytes(pkt.len()),
                        );
                    }
                }
            }
        });

        Ok(Self { addr, state, trace, stop, handle: Some(handle) })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn state(&self) -> Arc<RwLock<A2sState>> {
        Arc::clone(&self.state)
    }

    pub fn set_trace(&self, writer: Option<Arc<NetTraceWriter>>) {
        if let Ok(mut guard) = self.trace.write() {
            *guard = writer;
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for A2sUdpServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Client-side A2S response parser (useful for testing and verifying wire compatibility).
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedA2sInfo {
    pub protocol: u8,
    pub server_name: String,
    pub map_name: String,
    pub folder: String,
    pub game_name: String,
    pub app_id: u16,
    pub players: u8,
    pub max_players: u8,
    pub bots: u8,
    pub server_type: u8,
    pub environment: u8,
    pub password_protected: bool,
    pub vac_secure: bool,
    pub version: String,
    pub game_port: Option<u16>,
    pub server_steam_id: Option<u64>,
    pub keywords: Option<String>,
    pub game_id: Option<u64>,
}

pub fn parse_a2s_info(pkt: &[u8]) -> Option<ParsedA2sInfo> {
    let mut d = pkt.strip_prefix(b"\xff\xff\xff\xffI")?;
    let protocol = *d.first()?;
    d = &d[1..];
    let server_name = take_cstr(&mut d)?.to_string();
    let map_name = take_cstr(&mut d)?.to_string();
    let folder = take_cstr(&mut d)?.to_string();
    let game_name = take_cstr(&mut d)?.to_string();
    if d.len() < 9 {
        return None;
    }
    let app_id = u16::from_le_bytes(d[0..2].try_into().ok()?);
    let players = d[2];
    let max_players = d[3];
    let bots = d[4];
    let server_type = d[5];
    let environment = d[6];
    let password_protected = d[7] != 0;
    let vac_secure = d[8] != 0;
    d = &d[9..];
    let version = take_cstr(&mut d)?.to_string();
    let mut game_port = None;
    let mut server_steam_id = None;
    let mut keywords = None;
    let mut game_id = None;
    if let Some(&edf) = d.first() {
        d = &d[1..];
        if (edf & 0x80) != 0 && d.len() >= 2 {
            game_port = Some(u16::from_le_bytes(d[0..2].try_into().ok()?));
            d = &d[2..];
        }
        if (edf & 0x10) != 0 && d.len() >= 8 {
            server_steam_id = Some(u64::from_le_bytes(d[0..8].try_into().ok()?));
            d = &d[8..];
        }
        if (edf & 0x40) != 0 && d.len() >= 2 {
            d = &d[2..];
            let _ = take_cstr(&mut d);
        }
        if (edf & 0x20) != 0 {
            keywords = take_cstr(&mut d).map(str::to_string);
        }
        if (edf & 0x01) != 0 && d.len() >= 8 {
            game_id = Some(u64::from_le_bytes(d[0..8].try_into().ok()?));
        }
    }
    Some(ParsedA2sInfo {
        protocol,
        server_name,
        map_name,
        folder,
        game_name,
        app_id,
        players,
        max_players,
        bots,
        server_type,
        environment,
        password_protected,
        vac_secure,
        version,
        game_port,
        server_steam_id,
        keywords,
        game_id,
    })
}

pub fn parse_a2s_rules(pkt: &[u8]) -> Option<Vec<(String, String)>> {
    let mut d = pkt.strip_prefix(b"\xff\xff\xff\xffE")?;
    if d.len() < 2 {
        return None;
    }
    let count = usize::from(u16::from_le_bytes(d[0..2].try_into().ok()?));
    d = &d[2..];
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let k = take_cstr(&mut d)?.to_string();
        let v = take_cstr(&mut d)?.to_string();
        out.push((k, v));
    }
    Some(out)
}

pub fn parse_a2s_players(pkt: &[u8]) -> Option<Vec<A2sPlayer>> {
    let mut d = pkt.strip_prefix(b"\xff\xff\xff\xffD")?;
    let count = usize::from(*d.first()?);
    d = &d[1..];
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if d.is_empty() {
            return None;
        }
        d = &d[1..]; // index
        let name = take_cstr(&mut d)?.to_string();
        if d.len() < 8 {
            return None;
        }
        let score = i32::from_le_bytes(d[0..4].try_into().ok()?);
        let duration_secs = f32::from_le_bytes(d[4..8].try_into().ok()?);
        d = &d[8..];
        out.push(A2sPlayer { name, score, duration_secs });
    }
    Some(out)
}

/// Reassembles Valve `FF FF FF FE` split A2S packets.
pub fn reassemble_a2s_split(parts: &[Vec<u8>]) -> Option<Vec<u8>> {
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 && parts[0].starts_with(&SINGLE_HEADER) {
        return Some(parts[0].clone());
    }
    let mut expected_id = None;
    let mut total = 0usize;
    let mut slots: Vec<Option<&[u8]>> = Vec::new();
    for p in parts {
        if p.len() < 12 || p[..4] != SPLIT_HEADER {
            return None;
        }
        let id = i32::from_le_bytes(p[4..8].try_into().ok()?);
        if id < 0 {
            return None;
        }
        let t = usize::from(p[8]);
        let n = usize::from(p[9]);
        if t == 0 || n >= t {
            return None;
        }
        match expected_id {
            None => {
                expected_id = Some(id);
                total = t;
                slots = vec![None; t];
            }
            Some(eid) if eid == id && total == t => {}
            _ => return None,
        }
        slots[n] = Some(&p[12..]);
    }
    let mut full = Vec::new();
    for s in slots {
        full.extend_from_slice(s?);
    }
    Some(full)
}

fn take_cstr<'a>(d: &mut &'a [u8]) -> Option<&'a str> {
    let end = d.iter().position(|&b| b == 0)?;
    let s = std::str::from_utf8(&d[..end]).ok()?;
    *d = &d[end + 1..];
    Some(s)
}

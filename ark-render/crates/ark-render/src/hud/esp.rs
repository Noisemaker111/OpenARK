//! Live players map tracking (compiler-checked `ark_contracts::map_social` wire contract,
//! multi-chunk reassembly, 60–144 Hz local replicated pawn fusion, smooth remote dead-reckoning,
//! and clean always-visible through-rocks/ground ARK-native overhead friend blips).

use crate::hud::canvas::{Color, FontKind, MarkerShape, palette};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::pings::format_distance;
use ark_contracts::map_social::{
    FLAG_ALIVE, FLAG_ALLY, FLAG_RIDING, FLAG_SHOULDER_PET, MapMeta, MapPlayersAssembler,
    PlayersVisible, WILD_TEAM_MAX, WirePlayer, decode_mapmeta, decode_mapplayers_chunk,
};
use core::ffi::c_void;
use std::collections::{HashMap, HashSet};

/// Teleport snap threshold (`150 m`): skips interpolation on bed fast-travel or admin TP.
#[allow(dead_code)]
const TELEPORT_SNAP_UU: f32 = 15_000.0;
/// Maximum dead-reckoning extrapolation window between server ticks (`250 ms`).
#[allow(dead_code)]
const MAX_PREDICT_DT_S: f32 = 0.25;
/// Maximum clamped prediction speed (`60 m/s`, covers fast flyers without runaway overshoot).
#[allow(dead_code)]
const MAX_PREDICT_SPEED_UU_S: f32 = 6_000.0;
/// Exponential smoothing convergence rate (`1 - exp(-k * dt)`) for remote server updates.
#[allow(dead_code)]
const SMOOTH_RATE: f32 = 14.0;
/// Maximum proximity fallback radius (`6 m`) when matching local actors without ID/name.
#[allow(dead_code)]
const LOCAL_PROXIMITY_MATCH_UU: f32 = 600.0;
/// Hold local pawn binding briefly so transient single-frame skips don't flicker.
#[allow(dead_code)]
const LOCAL_HOLD_S: f64 = 0.25;

/// Clean soft ARK tribe green (readable through terrain/sky without harsh neon glare).
pub const FRIEND_TRIBE_COLOR: Color = Color::hex(0x6EDB83, 1.0);
/// Clean soft ARK sky-blue for Steam friends & allied tribes.
pub const FRIEND_SKY_COLOR: Color = Color::hex(0x88D8EE, 1.0);
/// Muted neutral stone-white for other non-tribe, non-friend players under `All`.
pub const FRIEND_OTHER_COLOR: Color = Color::hex(0xD4D8DF, 1.0);
/// Subtle muted stone tint for genuinely dead/respawning friends.
pub const FRIEND_DEAD_COLOR: Color = Color::hex(0xB8B2A8, 1.0);

/// Authoritative server player visibility policy (`mapmeta` / `map_policy`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerPlayerVisibility {
    Off,
    Tribe,
    All,
}

impl From<PlayersVisible> for ServerPlayerVisibility {
    fn from(v: PlayersVisible) -> Self {
        match v {
            PlayersVisible::Off => Self::Off,
            PlayersVisible::Tribe => Self::Tribe,
            PlayersVisible::All => Self::All,
        }
    }
}

impl ServerPlayerVisibility {
    pub fn parse(s: &str) -> Self {
        PlayersVisible::parse(s).map_or(Self::Tribe, Self::from)
    }
}

/// Decodes a server `mapmeta <policy>|<is_admin>|<bed_remote_wake>` message via `ark_contracts`.
#[allow(dead_code)]
pub fn decode_mapmeta_msg(arg: &str) -> Option<MapMeta> {
    decode_mapmeta(arg)
}

/// Client-side 3D overhead ESP display preference (can narrow server policy, never expand it).
/// Map and minimap friend visibility are controlled independently via `minimap_layers` and
/// `fullmap_layers`, so toggling this never hides friends on the map or minimap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientPlayerMode {
    Off,
    MapOnly,
    MapAndEsp,
}

impl ClientPlayerMode {
    /// Toggles 3D overhead friend tags (`MapAndEsp` <-> `MapOnly`) without ever entering
    /// legacy `Off` (which previously hid friends on the map & minimap).
    pub fn next(self) -> Self {
        match self {
            Self::MapAndEsp => Self::MapOnly,
            Self::MapOnly | Self::Off => Self::MapAndEsp,
        }
    }

    pub fn esp_enabled(self) -> bool {
        self == Self::MapAndEsp
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::MapAndEsp => "On",
            Self::MapOnly | Self::Off => "Off",
        }
    }

    pub fn wire(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::MapOnly => "map",
            Self::MapAndEsp => "esp",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "none" => Self::Off,
            "map" | "map_only" | "1" => Self::MapOnly,
            _ => Self::MapAndEsp,
        }
    }
}

/// Live connected player entry streamed by `livemods` (`mapplayers` / `plist`) and refined by local pawns.
#[derive(Clone, Debug, PartialEq)]
pub struct LivePlayerEntry {
    pub steam_id: u64,
    pub pid: i64,
    pub name: String,
    pub tribe: String,
    pub tribe_id: i32,
    pub world: [f32; 3],
    pub yaw_deg: f32,
    pub hp_pct: f32,
    pub alive: bool,
    pub riding: bool,
    pub has_shoulder_pet: bool,
    pub is_tribe: bool,
    pub is_ally: bool,
    pub from_local_pawn: bool,
}

impl LivePlayerEntry {
    #[allow(dead_code)]
    pub fn is_friendly(&self, local_tribe_id: i32) -> bool {
        self.is_tribe
            || self.is_ally
            || (local_tribe_id >= WILD_TEAM_MAX && self.tribe_id == local_tribe_id)
    }

    pub fn query_id(&self) -> String {
        if self.steam_id != 0 {
            self.steam_id.to_string()
        } else {
            self.pid.to_string()
        }
    }
}

fn entry_from_wire(w: WirePlayer, local_tribe_id: i32) -> LivePlayerEntry {
    let alive = (w.flags & FLAG_ALIVE) != 0;
    let riding = (w.flags & FLAG_RIDING) != 0;
    let has_shoulder_pet = (w.flags & FLAG_SHOULDER_PET) != 0;
    let is_ally = (w.flags & FLAG_ALLY) != 0;
    let is_tribe = local_tribe_id >= WILD_TEAM_MAX && w.tribe_id == local_tribe_id;
    LivePlayerEntry {
        steam_id: w.steam64,
        pid: w.player_id,
        name: w.name,
        tribe: w.tribe,
        tribe_id: w.tribe_id,
        world: w.pos,
        yaw_deg: w.yaw,
        hp_pct: w.hp_pct as f32,
        alive,
        riding,
        has_shoulder_pet,
        is_tribe,
        is_ally,
        from_local_pawn: false,
    }
}

/// Computed visual style for one friendly overhead ESP marker at `dist_m` metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EspStyle {
    pub dot_radius_px: f32,
    pub font_scale: f32,
    pub alpha: f32,
    pub show_name: bool,
    pub show_distance: bool,
    pub vertical_offset_uu: f32,
}

/// Smoothstep distance-scaling curve: clear through rocks/terrain at mid & long range
/// (staying readable even across the island), while keeping close-range wingman birds
/// (>= 1.2 m) clearly labeled and visible without flickering off.
pub fn friendly_esp_style(dist_m: f32) -> EspStyle {
    let d = dist_m.max(0.0);
    let smooth = |a: f32, b: f32, x: f32| -> f32 {
        let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let near_t = smooth(2.0, 18.0, d);
    let far_t = smooth(40.0, 250.0, d);
    let ultra_t = smooth(600.0, 1800.0, d);

    let dot_radius_px = 3.2 + 1.8 * near_t + 2.5 * far_t - 2.0 * ultra_t;
    let font_scale = 0.58 + 0.24 * near_t + 0.26 * far_t - 0.18 * ultra_t;
    let alpha = 0.72 + 0.24 * near_t - 0.18 * ultra_t;

    EspStyle {
        dot_radius_px,
        font_scale,
        alpha,
        show_name: d >= 1.2,
        show_distance: d >= 10.0,
        vertical_offset_uu: 38.0 + 18.0 * far_t,
    }
}

/// Authoritative policy gate for map/minimap pins.
/// Independent per-map `layers.players` / `layers.tribe` checkboxes control whether friends
/// appear on the minimap or full map; `ClientPlayerMode` only toggles 3D overhead ESP.
#[inline]
pub fn show_players_on_map(server: ServerPlayerVisibility, _client: ClientPlayerMode) -> bool {
    server != ServerPlayerVisibility::Off
}

/// Authoritative policy gate for through-walls overhead ESP.
#[inline]
pub fn show_friendly_esp(server: ServerPlayerVisibility, client: ClientPlayerMode) -> bool {
    server != ServerPlayerVisibility::Off && client == ClientPlayerMode::MapAndEsp
}

/// Decodes one `mapplayers` (canonical `<seq>/<total> steam64|player_id|tribe_id|x|y|z|yaw|hp_pct|flags|name`)
/// or legacy `plist` wire payload into `Vec<LivePlayerEntry>` using the shared `ark_contracts::map_social` contract.
#[allow(dead_code)]
pub fn decode_players_msg(arg: &str, local_tribe_id: i32) -> Vec<LivePlayerEntry> {
    decode_mapplayers_chunk(arg)
        .players
        .into_iter()
        .map(|w| entry_from_wire(w, local_tribe_id))
        .collect()
}

/// Blends smooth 60–144 Hz local replicated pawn coordinates over server-streamed positions when in range.
#[allow(dead_code)]
pub fn merge_local_pawn_position(
    players: &mut [LivePlayerEntry],
    steam_or_pid: u64,
    world: [f32; 3],
    yaw_deg: f32,
) {
    if !world.iter().all(|v| v.is_finite()) {
        return;
    }
    if let Some(p) = players
        .iter_mut()
        .find(|p| (p.steam_id != 0 && p.steam_id == steam_or_pid) || (p.pid > 0 && p.pid as u64 == steam_or_pid))
    {
        p.world = world;
        p.yaw_deg = yaw_deg;
        p.from_local_pawn = true;
    }
}

// ---------------------------------------------------------------------------
// Stateful Friend ESP Tracker: Multi-Chunk Reassembly + 60–144 Hz Local Actor
// Fusion + Smooth Bounded Dead-Reckoning
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PlayerKey {
    Steam(u64),
    Pid(i64),
    NameHash(u64),
}

#[allow(dead_code)]
fn key_for_entry(e: &LivePlayerEntry) -> PlayerKey {
    if e.steam_id != 0 {
        PlayerKey::Steam(e.steam_id)
    } else if e.pid > 0 {
        PlayerKey::Pid(e.pid)
    } else {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for b in e.name.bytes() {
            h ^= u64::from(b.to_ascii_lowercase());
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        PlayerKey::NameHash(h)
    }
}

/// Live replicated `AShooterCharacter` transform & identity sample read on the Game Thread at 60–144 Hz.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub struct LocalPawnSample {
    pub linked_player_id: u64,
    pub name: String,
    pub tribe_id: i32,
    pub world: [f32; 3],
    pub yaw_deg: f32,
    pub head_z_offset_uu: f32,
    pub riding: bool,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
struct TrackedFriend {
    entry: LivePlayerEntry,
    server_pos: [f32; 3],
    server_vel: [f32; 3],
    server_yaw_deg: f32,
    last_server_s: f64,
    smoothed_pos: [f32; 3],
    local_head_z_offset: Option<f32>,
    local_bound_until_s: f64,
    local_updated_this_frame: bool,
}

#[inline]
fn is_near_origin(p: [f32; 3]) -> bool {
    p[0].abs() < 1.0 && p[1].abs() < 1.0 && p[2].abs() < 1.0
}

/// Pure mounted-vs-on-foot head anchor calculation (offline unit-testable).
/// Ensures a friend riding a bird or giant dino always has their overhead blip anchored cleanly
/// above the rider/mount without falling back to local-relative `(0, 0, 0)` or floating so high
/// that steep pitch clips it off-screen.
#[allow(dead_code)]
pub fn compute_mounted_head_position(
    survivor_loc: Option<[f32; 3]>,
    survivor_half_h: f32,
    dino_loc: Option<[f32; 3]>,
    dino_half_h: f32,
) -> Option<([f32; 3], f32)> {
    let sh = if survivor_half_h.is_finite() { survivor_half_h.clamp(40.0, 220.0) } else { 96.0 };
    let dh = if dino_half_h.is_finite() { dino_half_h.clamp(40.0, 1200.0) } else { 140.0 };
    let valid_sl = survivor_loc.filter(|p| p.iter().all(|v| v.is_finite()));
    let valid_dl = dino_loc.filter(|p| p.iter().all(|v| v.is_finite()) && !is_near_origin(*p));
    match (valid_sl, valid_dl) {
        (Some(sl), Some(dl)) => {
            if is_near_origin(sl) {
                let z_off = (dh * 0.8 + 68.0).clamp(115.0, 420.0);
                return Some((dl, z_off));
            }
            let hdist = ((sl[0] - dl[0]).powi(2) + (sl[1] - dl[1]).powi(2)).sqrt();
            if hdist <= 2_500.0 {
                let top_z = (sl[2] + sh + 24.0).max(dl[2] + dh * 0.8 + 36.0);
                let z_off = (top_z - sl[2]).clamp(95.0, 420.0);
                Some((sl, z_off))
            } else {
                let z_off = (dh * 0.8 + 68.0).clamp(115.0, 420.0);
                Some((dl, z_off))
            }
        }
        (Some(sl), None) => Some((sl, (sh + 24.0).clamp(95.0, 220.0))),
        (None, Some(dl)) => Some((dl, (dh * 0.8 + 68.0).clamp(115.0, 420.0))),
        (None, None) => None,
    }
}

#[inline]
fn vec_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[allow(dead_code)]
#[inline]
fn lerp_angle_deg(from: f32, to: f32, alpha: f32) -> f32 {
    let diff = (to - from + 540.0).rem_euclid(360.0) - 180.0;
    (from + diff * alpha).rem_euclid(360.0)
}

/// Complete, self-contained friend tracker for `map/mod.rs`:
/// - Multi-chunk `mapplayers` reassembly without mid-transfer flicker.
/// - `mapmeta` / `map_policy` policy & admin state decoding.
/// - 60–144 Hz local replicated `AShooterCharacter` + `RidingDino` fusion.
/// - Critically-damped interpolation + bounded velocity prediction + teleport snap for distant friends.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct FriendEspTracker {
    assembler: MapPlayersAssembler,
    server_policy: ServerPlayerVisibility,
    server_admin: bool,
    bed_remote_wake: bool,
    tracks: HashMap<PlayerKey, TrackedFriend>,
    order: Vec<PlayerKey>,
    cached_players: Vec<LivePlayerEntry>,
    clock_s: f64,
}

impl Default for FriendEspTracker {
    fn default() -> Self {
        Self {
            assembler: MapPlayersAssembler::default(),
            server_policy: ServerPlayerVisibility::Tribe,
            server_admin: false,
            bed_remote_wake: false,
            tracks: HashMap::new(),
            order: Vec::new(),
            cached_players: Vec::new(),
            clock_s: 0.0,
        }
    }
}

#[allow(dead_code)]
impl FriendEspTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.assembler.reset();
        self.tracks.clear();
        self.order.clear();
        self.cached_players.clear();
        self.server_admin = false;
        self.bed_remote_wake = false;
    }

    pub fn server_policy(&self) -> ServerPlayerVisibility {
        self.server_policy
    }

    pub fn server_admin(&self) -> bool {
        self.server_admin
    }

    pub fn bed_remote_wake(&self) -> bool {
        self.bed_remote_wake
    }

    pub fn players(&self) -> &[LivePlayerEntry] {
        &self.cached_players
    }

    /// Applies a `mapmeta <policy>|<is_admin>|<bed_remote_wake>` server message.
    pub fn on_mapmeta(&mut self, arg: &str) -> bool {
        let Some(meta) = decode_mapmeta(arg) else {
            return false;
        };
        self.server_policy = ServerPlayerVisibility::from(meta.players_visible);
        self.server_admin = meta.is_admin;
        self.bed_remote_wake = meta.bed_remote_wake;
        true
    }

    /// Applies a legacy `map_policy <off|tribe|all>` message.
    pub fn on_map_policy(&mut self, arg: &str) {
        self.server_policy = ServerPlayerVisibility::parse(arg);
    }

    /// Feeds one `mapplayers` (or legacy `plist`) wire payload. Multi-chunk snapshots commit
    /// atomically once all chunks arrive, returning `true` when the roster updated.
    pub fn on_mapplayers(&mut self, arg: &str, local_tribe_id: i32) -> bool {
        let Some(wire_players) = self.assembler.push(arg) else {
            return false;
        };
        let mut next_order = Vec::with_capacity(wire_players.len());
        let mut seen = HashSet::with_capacity(wire_players.len());

        for wp in wire_players {
            let entry = entry_from_wire(wp, local_tribe_id);
            let key = key_for_entry(&entry);
            if !seen.insert(key) {
                continue;
            }
            next_order.push(key);

            if let Some(tr) = self.tracks.get_mut(&key) {
                let dt_srv = (self.clock_s - tr.last_server_s) as f32;
                let jump = vec_dist(entry.world, tr.server_pos);
                if jump > TELEPORT_SNAP_UU {
                    tr.smoothed_pos = entry.world;
                    tr.server_vel = [0.0; 3];
                } else if dt_srv > 0.02 && dt_srv < 1.5 {
                    let mut vx = (entry.world[0] - tr.server_pos[0]) / dt_srv;
                    let mut vy = (entry.world[1] - tr.server_pos[1]) / dt_srv;
                    let mut vz = (entry.world[2] - tr.server_pos[2]) / dt_srv;
                    let spd = (vx * vx + vy * vy + vz * vz).sqrt();
                    if spd > MAX_PREDICT_SPEED_UU_S {
                        let s = MAX_PREDICT_SPEED_UU_S / spd;
                        vx *= s;
                        vy *= s;
                        vz *= s;
                    }
                    tr.server_vel = [
                        0.65 * vx + 0.35 * tr.server_vel[0],
                        0.65 * vy + 0.35 * tr.server_vel[1],
                        0.65 * vz + 0.35 * tr.server_vel[2],
                    ];
                } else {
                    tr.server_vel = [0.0; 3];
                }

                let keep_local = tr.entry.from_local_pawn && self.clock_s <= tr.local_bound_until_s;
                tr.server_pos = entry.world;
                tr.server_yaw_deg = entry.yaw_deg;
                tr.last_server_s = self.clock_s;

                tr.entry.steam_id = entry.steam_id;
                tr.entry.pid = entry.pid;
                if !entry.name.is_empty() {
                    tr.entry.name = entry.name;
                }
                if !entry.tribe.is_empty() {
                    tr.entry.tribe = entry.tribe;
                }
                tr.entry.tribe_id = entry.tribe_id;
                tr.entry.hp_pct = entry.hp_pct;
                tr.entry.alive = entry.alive;
                tr.entry.has_shoulder_pet = entry.has_shoulder_pet;
                tr.entry.is_tribe = entry.is_tribe;
                tr.entry.is_ally = entry.is_ally;
                if !keep_local {
                    tr.entry.riding = entry.riding;
                    tr.entry.world = tr.smoothed_pos;
                }
            } else {
                let pos = entry.world;
                let yaw = entry.yaw_deg;
                self.tracks.insert(
                    key,
                    TrackedFriend {
                        entry,
                        server_pos: pos,
                        server_vel: [0.0; 3],
                        server_yaw_deg: yaw,
                        last_server_s: self.clock_s,
                        smoothed_pos: pos,
                        local_head_z_offset: None,
                        local_bound_until_s: -1.0,
                        local_updated_this_frame: false,
                    },
                );
            }
        }

        self.tracks.retain(|k, _| seen.contains(k));
        self.order = next_order;
        self.rebuild_cache();
        true
    }

    /// Pure offline-testable fusion of 60–144 Hz local replicated `AShooterCharacter` samples
    /// onto tracked friends (matched by `LinkedPlayerDataID` -> `PlayerName` -> 6 m proximity).
    pub fn apply_local_pawns(&mut self, samples: &[LocalPawnSample], local_tribe_id: i32) -> usize {
        if samples.is_empty() || self.tracks.is_empty() {
            return 0;
        }
        let mut claimed: HashSet<PlayerKey> = HashSet::new();
        let mut matched = 0usize;

        for s in samples {
            if !s.world.iter().all(|v| v.is_finite()) {
                continue;
            }
            // 1. Primary match: exact ARK LinkedPlayerDataID == pid.
            let mut target_key = if s.linked_player_id > 0 {
                self.order.iter().copied().find(|k| {
                    !claimed.contains(k)
                        && self
                            .tracks
                            .get(k)
                            .is_some_and(|t| t.entry.pid > 0 && t.entry.pid as u64 == s.linked_player_id)
                })
            } else {
                None
            };
            // 2. Secondary match: case-insensitive PlayerName.
            if target_key.is_none() && !s.name.is_empty() {
                target_key = self.order.iter().copied().find(|k| {
                    !claimed.contains(k)
                        && self
                            .tracks
                            .get(k)
                            .is_some_and(|t| !t.entry.name.is_empty() && t.entry.name.eq_ignore_ascii_case(&s.name))
                });
            }
            // 3. Tertiary match: closest unclaimed player within 6 m (matching tribe if known).
            if target_key.is_none() {
                let mut best: Option<(f32, PlayerKey)> = None;
                for &k in &self.order {
                    if claimed.contains(&k) {
                        continue;
                    }
                    let Some(tr) = self.tracks.get(&k) else { continue };
                    if s.tribe_id >= WILD_TEAM_MAX && tr.entry.tribe_id >= WILD_TEAM_MAX && s.tribe_id != tr.entry.tribe_id {
                        continue;
                    }
                    let d = vec_dist(tr.smoothed_pos, s.world);
                    if d <= LOCAL_PROXIMITY_MATCH_UU && best.is_none_or(|(bd, _)| d < bd) {
                        best = Some((d, k));
                    }
                }
                target_key = best.map(|(_, k)| k);
            }

            if let Some(key) = target_key {
                claimed.insert(key);
                if let Some(tr) = self.tracks.get_mut(&key) {
                    tr.smoothed_pos = s.world;
                    tr.entry.world = s.world;
                    if s.yaw_deg.is_finite() {
                        tr.entry.yaw_deg = s.yaw_deg;
                        tr.server_yaw_deg = s.yaw_deg;
                    }
                    tr.entry.riding = s.riding;
                    tr.entry.from_local_pawn = true;
                    if local_tribe_id >= WILD_TEAM_MAX && s.tribe_id == local_tribe_id {
                        tr.entry.is_tribe = true;
                    }
                    tr.local_head_z_offset = Some(s.head_z_offset_uu.clamp(95.0, 420.0));
                    tr.local_bound_until_s = self.clock_s + LOCAL_HOLD_S;
                    tr.local_updated_this_frame = true;
                    matched += 1;
                }
            }
        }

        if matched > 0 {
            self.rebuild_cache();
        }
        matched
    }

    /// Scans live replicated `AShooterCharacter` actors in `UWorld` on the Game Thread every frame
    /// (60–144 Hz) and fuses their exact transforms and mounted dino clearances onto tracked friends.
    ///
    /// # Safety
    /// Must be called on the Game Thread with a valid `AShooterPlayerController*`.
    pub unsafe fn sync_local_pawns(&mut self, pc: *mut c_void, local_tribe_id: i32) -> usize {
        if self.tracks.is_empty()
            || !self.tracks.values().any(|tr| tr.entry.alive)
            || (pc as usize) < 0x10000
        {
            return 0;
        }
        let samples = unsafe { local_scan::read_local_replicated_pawns(pc) };
        self.apply_local_pawns(&samples, local_tribe_id)
    }

    /// Advances smooth interpolation and bounded velocity dead-reckoning for remote friends.
    /// Call once per frame after `sync_local_pawns`.
    pub fn step_smoothing(&mut self, dt_s: f32) {
        let dt = if dt_s.is_finite() { dt_s.clamp(0.0, 0.1) } else { 0.016 };
        self.clock_s += dt as f64;
        let alpha = 1.0 - (-SMOOTH_RATE * dt).exp();

        for tr in self.tracks.values_mut() {
            if tr.local_updated_this_frame {
                tr.local_updated_this_frame = false;
                continue;
            }
            if self.clock_s > tr.local_bound_until_s {
                tr.entry.from_local_pawn = false;
                tr.local_head_z_offset = None;
            }
            if !tr.entry.from_local_pawn {
                let extrap_dt = ((self.clock_s - tr.last_server_s) as f32).clamp(0.0, MAX_PREDICT_DT_S);
                let target = [
                    tr.server_pos[0] + tr.server_vel[0] * extrap_dt,
                    tr.server_pos[1] + tr.server_vel[1] * extrap_dt,
                    tr.server_pos[2] + tr.server_vel[2] * extrap_dt,
                ];
                if vec_dist(target, tr.smoothed_pos) > TELEPORT_SNAP_UU {
                    tr.smoothed_pos = target;
                } else {
                    tr.smoothed_pos[0] += (target[0] - tr.smoothed_pos[0]) * alpha;
                    tr.smoothed_pos[1] += (target[1] - tr.smoothed_pos[1]) * alpha;
                    tr.smoothed_pos[2] += (target[2] - tr.smoothed_pos[2]) * alpha;
                }
                tr.entry.world = tr.smoothed_pos;
                tr.entry.yaw_deg = lerp_angle_deg(tr.entry.yaw_deg, tr.server_yaw_deg, alpha);
            }
        }
        self.rebuild_cache();
    }

    /// Draws smoothed & locally-fused through-rocks/ground friend blips into `DrawList`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        list: &mut DrawList,
        local_steam_id: u64,
        local_tribe_id: i32,
        cam_loc: [f32; 3],
        vp: &[[f32; 4]; 4],
        client_mode: ClientPlayerMode,
    ) {
        self.draw_with_friends(list, local_steam_id, local_tribe_id, cam_loc, vp, client_mode, &|_| false);
    }

    /// Draws smoothed & locally-fused through-rocks/ground friend blips with live Steam Friends
    /// highlighting (tribe green, Steam friend/ally sky-blue, other players muted neutral).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_with_friends(
        &self,
        list: &mut DrawList,
        local_steam_id: u64,
        local_tribe_id: i32,
        cam_loc: [f32; 3],
        vp: &[[f32; 4]; 4],
        client_mode: ClientPlayerMode,
        is_friend: &dyn Fn(u64) -> bool,
    ) {
        if !show_friendly_esp(self.server_policy, client_mode) {
            return;
        }
        for key in &self.order {
            let Some(tr) = self.tracks.get(key) else { continue };
            draw_one_friend(
                list,
                &tr.entry,
                tr.local_head_z_offset,
                local_steam_id,
                local_tribe_id,
                cam_loc,
                vp,
                self.server_policy,
                is_friend,
            );
        }
    }

    fn rebuild_cache(&mut self) {
        self.cached_players.clear();
        self.cached_players.reserve(self.order.len());
        for key in &self.order {
            if let Some(tr) = self.tracks.get(key) {
                self.cached_players.push(tr.entry.clone());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Live Game Thread `AShooterCharacter` Scanner (PDB-Verified Offsets Only)
// ---------------------------------------------------------------------------

#[allow(dead_code)]
mod local_scan {
    use super::{LocalPawnSample, compute_mounted_head_position};
    use crate::game::field::{
        AActor_RootComponent, AActor_TargetingTeam, ACharacter_CapsuleComponent,
        AShooterCharacter_LinkedPlayerDataID, AShooterCharacter_PlayerName,
        AShooterCharacter_RidingDino, UCapsuleComponent_CapsuleHalfHeight,
        USceneComponent_RelativeRotation, USceneComponent_RelativeScale3D,
    };
    use crate::ue::{FString, TArray, actor_location, pawn_of, read, read_fstring, sym};
    use core::ffi::c_void;
    use std::sync::OnceLock;

    const SYM_GET_WORLD: &str = "?GetWorld@AActor@@UEBAPEAVUWorld@@XZ";
    const SYM_GET_PLAYER_CHAR: &str =
        "?GetPlayerCharacter@AShooterPlayerController@@QEBAPEAVAShooterCharacter@@XZ";
    const SYM_GET_ALL_ACTORS: &str = "?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z";
    const SYM_SHOOTER_CHAR_CLASS: &str = "?StaticClass@AShooterCharacter@@SAPEAVUClass@@XZ";
    const SYM_WEAK_PTR_GET: &str = "?Get@FWeakObjectPtr@@QEBAPEAVUObject@@XZ";
    const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";

    type GetWorldFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
    type GetPlayerCharFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
    type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;
    type GetAllActorsFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut TArray<*mut c_void>);
    type WeakGetFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
    type FreeFn = unsafe extern "system" fn(*mut c_void);

    struct LocalPawnFns {
        get_world: GetWorldFn,
        get_player_char: Option<GetPlayerCharFn>,
        shooter_char_class: StaticClassFn,
        get_all_actors: GetAllActorsFn,
        weak_get: Option<WeakGetFn>,
        free: FreeFn,
    }

    static LOCAL_PAWN_FNS: OnceLock<Option<LocalPawnFns>> = OnceLock::new();

    fn local_pawn_fns() -> Option<&'static LocalPawnFns> {
        LOCAL_PAWN_FNS
            .get_or_init(|| {
                let (Some(gw), Some(cls), Some(get_all), Some(free)) = (
                    sym(SYM_GET_WORLD),
                    sym(SYM_SHOOTER_CHAR_CLASS),
                    sym(SYM_GET_ALL_ACTORS),
                    sym(SYM_FREE),
                ) else {
                    return None;
                };
                Some(unsafe {
                    LocalPawnFns {
                        get_world: std::mem::transmute(gw),
                        get_player_char: sym(SYM_GET_PLAYER_CHAR).map(|a| std::mem::transmute(a)),
                        shooter_char_class: std::mem::transmute(cls),
                        get_all_actors: std::mem::transmute(get_all),
                        weak_get: sym(SYM_WEAK_PTR_GET).map(|a| std::mem::transmute(a)),
                        free: std::mem::transmute(free),
                    }
                })
            })
            .as_ref()
    }

    unsafe fn read_fstring_safe(base: *const c_void, off: usize) -> String {
        let fs = unsafe { &*((base as *const u8).add(off) as *const FString) };
        if (fs.data as usize) < 0x10000 || fs.num <= 1 || fs.num > 128 || fs.max < fs.num || fs.max > 512 {
            return String::new();
        }
        read_fstring(fs)
    }

    unsafe fn actor_capsule_half_height(actor: *const c_void, fallback: f32) -> f32 {
        if (actor as usize) < 0x10000 {
            return fallback;
        }
        let cap: *const c_void = unsafe { read(actor, ACharacter_CapsuleComponent) };
        if (cap as usize) < 0x10000 {
            return fallback;
        }
        let half_h: f32 = unsafe { read(cap, UCapsuleComponent_CapsuleHalfHeight) };
        let scale: [f32; 3] = unsafe { read(cap, USceneComponent_RelativeScale3D) };
        if half_h.is_finite() && half_h > 10.0 && half_h < 2_000.0 && scale[2].is_finite() {
            (half_h * scale[2].abs().clamp(0.1, 10.0)).clamp(30.0, 1_200.0)
        } else {
            fallback
        }
    }

    unsafe fn actor_yaw_deg(actor: *const c_void) -> Option<f32> {
        if (actor as usize) < 0x10000 {
            return None;
        }
        let root: *const c_void = unsafe { read(actor, AActor_RootComponent) };
        if (root as usize) < 0x10000 {
            return None;
        }
        let rot: [f32; 3] = unsafe { read(root, USceneComponent_RelativeRotation) };
        rot[1].is_finite().then_some(rot[1])
    }

    pub(super) unsafe fn read_local_replicated_pawns(pc: *mut c_void) -> Vec<LocalPawnSample> {
        let Some(f) = local_pawn_fns() else {
            return Vec::new();
        };
        let world = unsafe { (f.get_world)(pc) };
        if (world as usize) < 0x10000 {
            return Vec::new();
        }
        let cls = unsafe { (f.shooter_char_class)() };
        if (cls as usize) < 0x10000 {
            return Vec::new();
        }
        let local_pawn = pawn_of(pc) as usize;
        let local_surv = f
            .get_player_char
            .map(|g| unsafe { g(pc) } as usize)
            .filter(|&p| p >= 0x10000)
            .unwrap_or(local_pawn);

        let mut arr = TArray::<*mut c_void>::empty();
        unsafe { (f.get_all_actors)(world, cls, &mut arr) };

        /// `APrimalCharacter::bIsDead` (`+0x08b8`, `UChar:1@bit5`, mask `0x20`, verified in `ShooterGame.pdb`).
        const APRIMAL_CHAR_B_IS_DEAD_OFF: usize = 0x08b8;
        const APRIMAL_CHAR_B_IS_DEAD_MASK: u8 = 0x20;

        let mut out = Vec::new();
        if (arr.data as usize) >= 0x10000 && arr.num > 0 && arr.num <= 256 {
            for i in 0..arr.num as usize {
                let actor = unsafe { *arr.data.add(i) };
                let addr = actor as usize;
                if addr < 0x10000 || addr == local_surv || addr == local_pawn {
                    continue;
                }
                // Never fuse dead survivor corpses/ragdolls onto live friend markers.
                let dead_flags: u8 = unsafe { read(actor, APRIMAL_CHAR_B_IS_DEAD_OFF) };
                if (dead_flags & APRIMAL_CHAR_B_IS_DEAD_MASK) != 0 {
                    continue;
                }
                let surv_loc = actor_location(actor);
                let surv_half_h = unsafe { actor_capsule_half_height(actor, 96.0) };
                let dino = f
                    .weak_get
                    .map(|wg| unsafe { wg((actor as *const u8).add(AShooterCharacter_RidingDino).cast()) })
                    .filter(|&d| (d as usize) >= 0x10000);
                let riding = dino.is_some();
                let dino_loc = dino.and_then(|d| actor_location(d));
                let dino_half_h = dino.map_or(140.0, |d| unsafe { actor_capsule_half_height(d, 140.0) });

                let Some((world_pos, head_z_offset_uu)) =
                    compute_mounted_head_position(surv_loc, surv_half_h, dino_loc, dino_half_h)
                else {
                    continue;
                };
                let yaw_deg = dino
                    .and_then(|d| unsafe { actor_yaw_deg(d) })
                    .or_else(|| unsafe { actor_yaw_deg(actor) })
                    .unwrap_or(0.0);
                let linked_player_id: u64 = unsafe { read(actor, AShooterCharacter_LinkedPlayerDataID) };
                let tribe_id: i32 = unsafe { read(actor, AActor_TargetingTeam) };
                let name = unsafe { read_fstring_safe(actor, AShooterCharacter_PlayerName) };

                out.push(LocalPawnSample {
                    linked_player_id,
                    name,
                    tribe_id,
                    world: world_pos,
                    yaw_deg,
                    head_z_offset_uu,
                    riding,
                });
            }
        }

        if !arr.data.is_null() {
            unsafe { (f.free)(arr.data.cast()) };
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Clean Always-Visible Through-Rocks/Ground Overhead Friend Renderer
// ---------------------------------------------------------------------------

#[inline]
fn project_world_point(world: [f32; 3], vp: &[[f32; 4]; 4], clip_x: f32, clip_y: f32) -> Option<[f32; 2]> {
    let cx = world[0] * vp[0][0] + world[1] * vp[1][0] + world[2] * vp[2][0] + vp[3][0];
    let cy = world[0] * vp[0][1] + world[1] * vp[1][1] + world[2] * vp[2][1] + vp[3][1];
    let cw = world[0] * vp[0][3] + world[1] * vp[1][3] + world[2] * vp[2][3] + vp[3][3];
    if !cw.is_finite() || cw <= 1.0 {
        return None;
    }
    let sx = ((cx / cw) * 0.5 + 0.5) * clip_x;
    let sy = (0.5 - (cy / cw) * 0.5) * clip_y;
    if !sx.is_finite() || !sy.is_finite() {
        return None;
    }
    Some([sx, sy])
}

/// Projects a friend's overhead anchor to screen coordinates, falling back along the rider/mount
/// vertical axis (`head -> mid -> body`) whenever steep camera pitch or flying directly above or
/// beside a bird clips the elevated head anchor off-screen while the rider/bird is still visible.
pub fn project_friend_anchor(
    body_world: [f32; 3],
    head_z_offset: f32,
    vp: &[[f32; 4]; 4],
    clip_x: f32,
    clip_y: f32,
) -> Option<[f32; 2]> {
    if !clip_x.is_finite() || !clip_y.is_finite() || clip_x <= 1.0 || clip_y <= 1.0 {
        return None;
    }
    let z_off = if head_z_offset.is_finite() { head_z_offset.max(0.0) } else { 0.0 };
    let head = [body_world[0], body_world[1], body_world[2] + z_off];
    if let Some([sx, sy]) = project_world_point(head, vp, clip_x, clip_y) {
        if sx >= -24.0 && sx <= clip_x + 24.0 && sy >= -24.0 && sy <= clip_y + 24.0 {
            return Some([sx, sy]);
        }
    }
    let max_x = (clip_x - 16.0).max(16.0);
    let max_y = (clip_y - 16.0).max(22.0);
    for frac in [0.5_f32, 0.0_f32] {
        let pt = [body_world[0], body_world[1], body_world[2] + z_off * frac];
        if let Some([sx, sy]) = project_world_point(pt, vp, clip_x, clip_y) {
            if sx >= 0.0 && sx <= clip_x && sy >= 0.0 && sy <= clip_y {
                return Some([sx.clamp(16.0, max_x), sy.clamp(22.0, max_y)]);
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn draw_one_friend(
    list: &mut DrawList,
    p: &LivePlayerEntry,
    local_head_z_offset: Option<f32>,
    local_steam_id: u64,
    local_tribe_id: i32,
    cam_loc: [f32; 3],
    vp: &[[f32; 4]; 4],
    server_policy: ServerPlayerVisibility,
    is_friend: &dyn Fn(u64) -> bool,
) {
    if local_steam_id != 0 && p.steam_id == local_steam_id {
        return;
    }
    let is_tribe = p.is_tribe || (local_tribe_id >= WILD_TEAM_MAX && p.tribe_id == local_tribe_id);
    let is_steam_friend = p.steam_id != 0 && is_friend(p.steam_id);
    if server_policy == ServerPlayerVisibility::Tribe && !is_tribe && !p.is_ally {
        return;
    }
    // Never draw dead/unspawned bodies through walls in the 3D viewport (they remain on the 2D map roster).
    if !p.alive || !p.world.iter().all(|v| v.is_finite()) {
        return;
    }

    let dist_m = vec_dist(cam_loc, p.world) / 100.0;
    let style = friendly_esp_style(dist_m);
    let head_z_offset = match local_head_z_offset {
        Some(local_z) => local_z + (style.vertical_offset_uu - 38.0).max(0.0),
        None => {
            let base_head = if p.riding { 185.0 } else { 110.0 };
            base_head + style.vertical_offset_uu
        }
    };
    let Some([sx, sy]) = project_friend_anchor(p.world, head_z_offset, vp, list.clip_x, list.clip_y) else {
        return;
    };

    let alpha = if p.alive { style.alpha } else { style.alpha * 0.58 };
    let base_col = if !p.alive {
        FRIEND_DEAD_COLOR
    } else if is_tribe {
        FRIEND_TRIBE_COLOR
    } else if is_steam_friend || p.is_ally {
        FRIEND_SKY_COLOR
    } else {
        FRIEND_OTHER_COLOR
    };
    let marker_col = base_col.with_alpha(alpha);
    let out_col = palette::OUTLINE_DARK.with_alpha(alpha * 0.85);

    // Compact ARK-native diamond pip with 1 px dark outline (zero neon glow blob, zero webpage box!).
    let marker_sz = (style.dot_radius_px * 1.12).clamp(2.4, 8.4);
    list.draw_marker_shape(sx, sy, marker_sz, MarkerShape::Metal, marker_col, out_col);

    if style.show_name && !p.name.is_empty() {
        let label = match (p.alive, style.show_distance) {
            (true, true) => format!("{}  {}", p.name, format_distance(dist_m)),
            (true, false) => p.name.clone(),
            (false, true) => format!("{} (Dead)  {}", p.name, format_distance(dist_m)),
            (false, false) => format!("{} (Dead)", p.name),
        };
        let text_y = (sy - marker_sz - 10.0 * style.font_scale).max(8.0);
        // Pure shadowed ARK HUD text matching native tribe nameplates (always visible through rocks & ground).
        list.draw_styled_text(
            sx,
            text_y,
            &label,
            TextStyle::UiSemiBold,
            FontKind::Small,
            style.font_scale,
            base_col.with_alpha((alpha * 1.04).min(1.0)),
            TextAlign::Center,
            true,
        );
    }
}

/// Projects and draws distance-scaled through-walls friendly overhead ESP into `DrawList`.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub fn draw_friendly_esp(
    list: &mut DrawList,
    players: &[LivePlayerEntry],
    local_steam_id: u64,
    local_tribe_id: i32,
    cam_loc: [f32; 3],
    vp: &[[f32; 4]; 4],
    server_policy: ServerPlayerVisibility,
    client_mode: ClientPlayerMode,
) {
    draw_friendly_esp_with_friends(
        list,
        players,
        local_steam_id,
        local_tribe_id,
        cam_loc,
        vp,
        server_policy,
        client_mode,
        &|_| false,
    );
}

#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub fn draw_friendly_esp_with_friends(
    list: &mut DrawList,
    players: &[LivePlayerEntry],
    local_steam_id: u64,
    local_tribe_id: i32,
    cam_loc: [f32; 3],
    vp: &[[f32; 4]; 4],
    server_policy: ServerPlayerVisibility,
    client_mode: ClientPlayerMode,
    is_friend: &dyn Fn(u64) -> bool,
) {
    if !show_friendly_esp(server_policy, client_mode) {
        return;
    }
    for p in players {
        draw_one_friend(list, p, None, local_steam_id, local_tribe_id, cam_loc, vp, server_policy, is_friend);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud::beacons::tests::mock_vp;
    use crate::hud::draw_cmd::DrawCmd;
    use ark_contracts::map_social::{encode_mapmeta, encode_mapplayers_chunks};

    #[test]
    fn smoothstep_friendly_esp_scales_large_afar_and_tiny_up_close() {
        let s1 = friendly_esp_style(1.0);
        let s3 = friendly_esp_style(3.0);
        let s15 = friendly_esp_style(15.0);
        let s100 = friendly_esp_style(100.0);
        let s350 = friendly_esp_style(350.0);
        let s2000 = friendly_esp_style(2000.0);

        // Point-blank (< 1.2 m): name hidden, dot stays clearly visible.
        assert!(!s1.show_name);
        assert!(!s1.show_distance);
        assert!((s1.dot_radius_px - 3.2).abs() < 0.05);
        assert!((s1.alpha - 0.72).abs() < 0.02);

        // Close-range wingman birds (2-4 m): nameplate stays visible and dot stays readable!
        assert!(s3.show_name);
        assert!(!s3.show_distance);
        assert!(s3.dot_radius_px >= 3.2 && s3.dot_radius_px < 3.6);
        assert!(s3.alpha >= 0.72 && s3.alpha < 0.80);

        // 15 m: name + distance appear, still compact.
        assert!(s15.show_name);
        assert!(s15.show_distance);
        assert!(s15.dot_radius_px > s3.dot_radius_px);
        assert!(s15.font_scale > s3.font_scale);

        // 100 m -> 350 m: grows steadily to peak clarity far away!
        assert!(s100.dot_radius_px > s15.dot_radius_px);
        assert!(s350.dot_radius_px > s100.dot_radius_px);
        assert!((s350.dot_radius_px - 7.5).abs() < 0.05);
        assert!((s350.font_scale - 1.08).abs() < 0.02);
        assert!((s350.alpha - 0.96).abs() < 0.02);

        // Across the map (2 km): still clearly readable through mountains/terrain!
        assert!(s2000.show_name && s2000.show_distance);
        assert!(s2000.alpha >= 0.74);
        assert!(s2000.dot_radius_px >= 4.8);
    }

    #[test]
    fn server_policy_gates_client_visibility_and_decodes_canonical_and_legacy_formats() {
        assert!(!show_players_on_map(ServerPlayerVisibility::Off, ClientPlayerMode::MapAndEsp));
        assert!(!show_friendly_esp(ServerPlayerVisibility::Off, ClientPlayerMode::MapAndEsp));
        // Map/minimap pins are gated ONLY by server policy + per-map layers, NEVER killed by client ESP mode.
        assert!(show_players_on_map(ServerPlayerVisibility::Tribe, ClientPlayerMode::Off));
        assert!(show_players_on_map(ServerPlayerVisibility::Tribe, ClientPlayerMode::MapOnly));
        assert!(show_players_on_map(ServerPlayerVisibility::Tribe, ClientPlayerMode::MapAndEsp));
        assert!(!show_friendly_esp(ServerPlayerVisibility::Tribe, ClientPlayerMode::Off));
        assert!(!show_friendly_esp(ServerPlayerVisibility::Tribe, ClientPlayerMode::MapOnly));
        assert!(show_friendly_esp(ServerPlayerVisibility::Tribe, ClientPlayerMode::MapAndEsp));

        // Toggling ClientPlayerMode cycles cleanly between MapAndEsp <-> MapOnly and never enters Off.
        assert_eq!(ClientPlayerMode::MapAndEsp.next(), ClientPlayerMode::MapOnly);
        assert_eq!(ClientPlayerMode::MapOnly.next(), ClientPlayerMode::MapAndEsp);
        assert_eq!(ClientPlayerMode::Off.next(), ClientPlayerMode::MapAndEsp);
        assert_eq!(ClientPlayerMode::parse("off"), ClientPlayerMode::Off);
        assert_eq!(ClientPlayerMode::parse("map"), ClientPlayerMode::MapOnly);
        assert_eq!(ClientPlayerMode::parse("esp"), ClientPlayerMode::MapAndEsp);

        // Canonical server `mapplayers <seq>/<total> steam64|pid|tribe|x|y|z|yaw|hp|flags|name`
        let p0 = decode_players_msg(
            "1/1 76561198000000002|102|50001|1250|-3400|210|45|95|3|Sismeel",
            50001,
        );
        assert_eq!(p0.len(), 1);
        assert_eq!(p0[0].steam_id, 76561198000000002);
        assert_eq!(p0[0].pid, 102);
        assert_eq!(p0[0].tribe_id, 50001);
        assert_eq!(p0[0].world, [1250.0, -3400.0, 210.0]);
        assert_eq!(p0[0].name, "Sismeel");
        assert!(p0[0].is_tribe && p0[0].alive && p0[0].riding);

        // Legacy `mapplayers` named format
        let p1 = decode_players_msg(
            "76561198000000002|Sam|Apex|50001|1000|-2000|300|45|92|7",
            50001,
        );
        assert_eq!(p1.len(), 1);
        assert_eq!(p1[0].name, "Sam");
        assert!(p1[0].is_tribe && p1[0].alive && p1[0].riding && p1[0].has_shoulder_pet);

        // Legacy `plist` format
        let p2 = decode_players_msg("42|50001|500|600|120|-30|80|1|Kira|Apex", 50001);
        assert_eq!(p2.len(), 1);
        assert_eq!(p2[0].name, "Kira");
        assert_eq!(p2[0].tribe, "Apex");
        assert!(p2[0].is_tribe && p2[0].alive && !p2[0].riding);
    }

    #[test]
    fn tracker_reassembles_chunks_applies_mapmeta_smooths_snaps_and_fuses_local_pawns() {
        let mut tracker = FriendEspTracker::new();
        assert_eq!(tracker.server_policy(), ServerPlayerVisibility::Tribe);

        // 1. Server sends `mapmeta all|1|0` -> unlocks non-tribe friend visibility & admin flag.
        let meta_wire = encode_mapmeta(MapMeta {
            players_visible: PlayersVisible::All,
            is_admin: true,
            bed_remote_wake: false,
        });
        assert!(tracker.on_mapmeta(meta_wire.strip_prefix("mapmeta ").unwrap()));
        assert_eq!(tracker.server_policy(), ServerPlayerVisibility::All);
        assert!(tracker.server_admin());
        assert!(!tracker.bed_remote_wake());

        // 2. Multi-chunk `mapplayers` round-trip (proves Sismeel is NOT put in outer space!).
        let roster: Vec<WirePlayer> = (1..=10)
            .map(|i| WirePlayer {
                steam64: 76561198000000000 + i,
                player_id: 200 + i as i64,
                tribe_id: if i == 1 { 50001 } else { 90000 + i as i32 },
                pos: [5000.0 + i as f32 * 200.0, -1000.0, 220.0],
                yaw: 90.0,
                hp_pct: 100,
                flags: FLAG_ALIVE,
                name: if i == 1 { "Sismeel".into() } else { format!("Friend_{i}") },
                tribe: String::new(),
            })
            .collect();
        let chunks = encode_mapplayers_chunks(&roster, 260);
        assert!(chunks.len() >= 2);

        for (idx, msg) in chunks.iter().enumerate() {
            let committed = tracker.on_mapplayers(msg.strip_prefix("mapplayers ").unwrap(), 50001);
            assert_eq!(committed, idx + 1 == chunks.len());
        }
        assert_eq!(tracker.players().len(), 10);
        assert_eq!(tracker.players()[0].name, "Sismeel");
        assert_eq!(tracker.players()[0].world, [5200.0, -1000.0, 220.0]);

        // 3. Smooth remote interpolation between server ticks (no jarring jump on small movement).
        tracker.step_smoothing(0.1);
        let moved_msg = "1/1 76561198000000001|201|50001|5400|-1000|220|90|100|1|Sismeel";
        assert!(tracker.on_mapplayers(moved_msg, 50001));
        assert_eq!(tracker.players().len(), 1);
        // Right after server update, smoothed_pos hasn't jumped discontinuously yet.
        let before_step = tracker.players()[0].world[0];
        tracker.step_smoothing(0.016);
        let after_one_frame = tracker.players()[0].world[0];
        assert!(after_one_frame > before_step && after_one_frame < 5480.0);

        // 4. Teleport > 150 m snaps immediately instead of sliding across the island.
        let tp_msg = "1/1 76561198000000001|201|50001|35000|-1000|220|90|100|1|Sismeel";
        assert!(tracker.on_mapplayers(tp_msg, 50001));
        assert!((tracker.players()[0].world[0] - 35000.0).abs() < 1.0);

        // 5. 60–144 Hz Local replicated pawn fusion overrides position immediately with exact mount clearance!
        let (mount_pos, mount_head_z) = compute_mounted_head_position(
            Some([35120.0, -980.0, 360.0]),
            96.0,
            Some([35120.0, -980.0, 260.0]),
            340.0,
        )
        .unwrap();
        assert!(
            mount_head_z >= 200.0 && mount_head_z <= 420.0,
            "giant dino clearance must sit cleanly above rider/mount without floating too high, got {mount_head_z}"
        );
        let fused = tracker.apply_local_pawns(
            &[LocalPawnSample {
                linked_player_id: 201,
                name: "Sismeel".into(),
                tribe_id: 50001,
                world: mount_pos,
                yaw_deg: 135.0,
                head_z_offset_uu: mount_head_z,
                riding: true,
            }],
            50001,
        );
        assert_eq!(fused, 1);
        assert!(tracker.players()[0].from_local_pawn);
        assert!(tracker.players()[0].riding);
        assert_eq!(tracker.players()[0].world, mount_pos);

        // 6. Through-rocks/ground draw renders crisp diamond + shadowed name + distance for friend!
        let cam = [30000.0, -980.0, 260.0];
        let vp = mock_vp(cam, 90.0, 16.0 / 9.0);
        let mut list = DrawList::new(1920.0, 1080.0);
        tracker.draw(&mut list, 76561198000000099, 50001, cam, &vp, ClientPlayerMode::MapAndEsp);
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("Sismeel") && text.contains("51 m"))));
        // Verify ZERO dark webpage box rects behind friend nameplates.
        assert!(!list.cmds.iter().any(|c| matches!(c, DrawCmd::Rect { .. })));
    }

    #[test]
    fn bird_steep_angle_projection_falls_back_to_visible_body_and_origin_survivor_uses_dino() {
        // 1. Friend mounted on a bird flying just ahead and high above camera (3 m forward, 1.5 m up):
        // With 90 deg HFOV & 16:9 aspect (fy = 16/9), `head = z + 223` projects far above top edge
        // (sy < -40), while the rider/bird body is still cleanly visible inside the screen!
        let cam = [0.0, 0.0, 0.0];
        let vp = mock_vp(cam, 90.0, 16.0 / 9.0);
        let body = [300.0, 0.0, 140.0];
        let head_z_off = 223.0;
        let head_raw = project_world_point([body[0], body[1], body[2] + head_z_off], &vp, 1920.0, 1080.0).unwrap();
        assert!(head_raw[1] < -40.0, "test precondition: elevated head must clip above screen, got y={}", head_raw[1]);

        let anchored = project_friend_anchor(body, head_z_off, &vp, 1920.0, 1080.0)
            .expect("body/mid fallback must keep steep-angle bird rider visible");
        assert!(anchored[0] >= 16.0 && anchored[0] <= 1904.0);
        assert!(anchored[1] >= 22.0 && anchored[1] <= 1064.0);

        // Drawing the mounted friend at this close steep bird angle emits BOTH diamond pip AND nameplate!
        let bird_friend = LivePlayerEntry {
            steam_id: 76561198000000002,
            pid: 42,
            name: "Shane".into(),
            tribe: "Ours".into(),
            tribe_id: 50001,
            world: body,
            yaw_deg: 0.0,
            hp_pct: 100.0,
            alive: true,
            riding: true,
            has_shoulder_pet: false,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: true,
        };
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_friendly_esp(
            &mut list,
            &[bird_friend],
            76561198000000001,
            50001,
            cam,
            &vp,
            ServerPlayerVisibility::Tribe,
            ClientPlayerMode::MapAndEsp,
        );
        assert!(
            list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Shane")),
            "close-range steep-angle bird rider nameplate must render cleanly"
        );

        // Friend completely behind camera still returns None.
        assert!(project_friend_anchor([-300.0, 0.0, 140.0], head_z_off, &vp, 1920.0, 1080.0).is_none());

        // 2. Attached rider reporting near-origin (0,0,0) falls back cleanly to valid world-space dino_loc.
        let (pos, z_off) = compute_mounted_head_position(
            Some([0.0, 0.0, 0.0]),
            96.0,
            Some([12_000.0, -4_500.0, 1_800.0]),
            90.0,
        )
        .unwrap();
        assert_eq!(pos, [12_000.0, -4_500.0, 1_800.0]);
        assert!(z_off >= 115.0 && z_off <= 420.0);
    }

    #[test]
    fn dead_friends_are_not_drawn_as_through_walls_3d_markers() {
        let cam = [0.0, 0.0, 100.0];
        let vp = crate::hud::beacons::tests::mock_vp(cam, 90.0, 16.0 / 9.0);
        let dead_friend = LivePlayerEntry {
            pid: 7,
            steam_id: 76561198000000007,
            name: "Sismeel".into(),
            tribe_id: 50001,
            tribe: "Tribe".into(),
            world: [4000.0, 0.0, 100.0],
            yaw_deg: 0.0,
            hp_pct: 0.0,
            alive: false,
            riding: false,
            has_shoulder_pet: false,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: false,
        };
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_friendly_esp(
            &mut list,
            &[dead_friend],
            76561198000000001,
            50001,
            cam,
            &vp,
            ServerPlayerVisibility::Tribe,
            ClientPlayerMode::MapAndEsp,
        );
        assert!(list.cmds.is_empty(), "dead friends must not render constant 3D markers");
    }
}

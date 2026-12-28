//! Server-controlled map player/friendly delta streaming (up to 10 Hz moving, zero-alloc idle), skull suicide, admin map teleport, and death waypoint tracking.
use ark_contracts::kv::parse_kv;
pub use ark_contracts::map_social::{
    FLAG_ALIVE, FLAG_ALLY, FLAG_CARRIED, FLAG_RIDING, FLAG_SHOULDER_PET, MapMeta, MAX_WIRE_LEN,
    PlayersVisible, WirePlayer, clean_wire_name,
};
use ark_contracts::paths::LIVE_SETTINGS_KV;
use ark_server_abi::offsets::WILD_TEAM_MAX;
use ark_server_abi::ue::to_world;
use std::path::Path;
pub mod heat;
pub mod tames;

pub const MAP_POLICY_TXT: &str = "map-policy.txt";
pub const SUICIDE_COOLDOWN_MS: u64 = 5_000;
pub const MOVE_EPSILON_UU: f32 = 15.0;
pub const YAW_EPSILON_DEG: f32 = 3.0;
pub const MAX_DEATH_BAGS: usize = 16;
pub const DEATH_BAG_LIFESPAN_S: u64 = 1_800;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BedRemoteWake {
    /// Vanilla policy: alive fast-travel requires standing within 20 m of an owned source bed.
    #[default]
    Off,
    /// Server-assisted safe keep-inventory teleport to `bed_loc + PlayerSpawnLocOffset` (sets bed cooldown).
    Teleport,
}

impl BedRemoteWake {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "false" | "0" | "vanilla" => Some(Self::Off),
            "on" | "true" | "1" | "teleport" | "keep" => Some(Self::Teleport),
            _ => None,
        }
    }

    pub fn is_enabled(self) -> bool {
        matches!(self, Self::Teleport)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MapPolicy {
    pub players_visible: PlayersVisible,
    pub bed_remote_wake: BedRemoteWake,
}

impl MapPolicy {
    /// Parses policy starting from PvE-friendly defaults (`players=all`, `bed_remote_wake=off`),
    /// applying `live-settings.kv` first and then per-map `map-policy.txt` as override.
    pub fn from_sources(live_settings_kv: Option<&str>, map_policy_txt: Option<&str>) -> Self {
        let mut policy = Self::default();
        if let Some(raw) = live_settings_kv {
            policy.apply_kv(raw);
        }
        if let Some(raw) = map_policy_txt {
            policy.apply_kv(raw);
        }
        policy
    }

    fn apply_kv(&mut self, raw: &str) {
        for (k, v) in parse_kv(raw) {
            match k.to_ascii_lowercase().as_str() {
                "players" | "map_players_visible" | "mapplayersvisible" => {
                    if let Some(p) = PlayersVisible::parse(&v) {
                        self.players_visible = p;
                    }
                }
                "bed_remote_wake" | "bedremotewake" | "map_bed_fast_travel" | "mapbedfasttravel" => {
                    if let Some(b) = BedRemoteWake::parse(&v) {
                        self.bed_remote_wake = b;
                    }
                }
                _ => {}
            }
        }
    }
}

/// Loads effective map policy from `<dir>/live-settings.kv` and `<dir>/map-policy.txt`.
pub fn load_policy(dir: &Path) -> MapPolicy {
    let kv = std::fs::read_to_string(dir.join(LIVE_SETTINGS_KV)).ok();
    let pol = std::fs::read_to_string(dir.join(MAP_POLICY_TXT)).ok();
    MapPolicy::from_sources(kv.as_deref(), pol.as_deref())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub steam64: u64,
    pub player_id: i64,
    pub tribe_id: i32,
}

impl Identity {
    pub fn same_player(self, other: Self) -> bool {
        (self.steam64 != 0 && self.steam64 == other.steam64)
            || (self.player_id > 0 && self.player_id == other.player_id)
    }

    pub fn matches_query(self, query: u64) -> bool {
        if query == 0 {
            return false;
        }
        (self.steam64 != 0 && self.steam64 == query)
            || (self.player_id > 0 && self.player_id as u64 == query)
    }
}

/// True when `viewer` may see another player `target` on the map / overhead ESP,
/// accounting for tribe alliances (`FTribeData::TribeAlliances`) under `PlayersVisible::Tribe`.
pub fn can_see_other_or_ally(policy: PlayersVisible, viewer: Identity, target: Identity, is_ally: bool) -> bool {
    if viewer.same_player(target) {
        return false;
    }
    match policy {
        PlayersVisible::Off => false,
        PlayersVisible::Tribe => {
            is_ally || (viewer.tribe_id >= WILD_TEAM_MAX && viewer.tribe_id == target.tribe_id)
        }
        PlayersVisible::All => true,
    }
}

/// True when `viewer` may see another player `target` on the map / overhead ESP.
/// Excludes `viewer` themselves so clients do not receive duplicate self-markers.
pub fn can_see_other(policy: PlayersVisible, viewer: Identity, target: Identity) -> bool {
    can_see_other_or_ally(policy, viewer, target, false)
}

/// True when `viewer` is permitted to inspect `target`'s live loadout and pets/mount.
/// Self-inspection is always allowed; other players follow `map_players_visible`.
pub fn can_inspect(policy: PlayersVisible, viewer: Identity, target: Identity) -> bool {
    viewer.same_player(target) || can_see_other(policy, viewer, target)
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayerSnapshot {
    pub id: Identity,
    pub name: String,
    pub pos: [f32; 3],
    pub yaw: f32,
    pub hp_pct: u8,
    pub flags: u8,
}

impl PlayerSnapshot {
    pub fn to_wire(&self) -> WirePlayer {
        WirePlayer {
            steam64: self.id.steam64,
            player_id: self.id.player_id,
            tribe_id: self.id.tribe_id,
            pos: self.pos,
            yaw: self.yaw,
            hp_pct: self.hp_pct,
            flags: self.flags,
            name: self.name.clone(),
            tribe: String::new(),
        }
    }
}

pub fn player_moved_or_changed(prev: &PlayerSnapshot, cur: &PlayerSnapshot) -> bool {
    if prev.id != cur.id || prev.flags != cur.flags || prev.hp_pct != cur.hp_pct || prev.name != cur.name {
        return true;
    }
    let dx = cur.pos[0] - prev.pos[0];
    let dy = cur.pos[1] - prev.pos[1];
    let dz = cur.pos[2] - prev.pos[2];
    if dx * dx + dy * dy + dz * dz > MOVE_EPSILON_UU * MOVE_EPSILON_UU {
        return true;
    }
    let dyaw = ((cur.yaw - prev.yaw + 540.0).rem_euclid(360.0) - 180.0).abs();
    dyaw > YAW_EPSILON_DEG
}

pub fn list_changed(prev: &[PlayerSnapshot], cur: &[PlayerSnapshot]) -> bool {
    if prev.len() != cur.len() {
        return true;
    }
    prev.iter().zip(cur.iter()).any(|(a, b)| player_moved_or_changed(a, b))
}

pub fn encode_player_entry(p: &PlayerSnapshot) -> String {
    ark_contracts::map_social::encode_player_entry(&p.to_wire())
}

/// Encodes visible players into one or more `mapplayers <seq>/<total> <entries>` messages
/// via the shared `ark_contracts::map_social` wire contract.
pub fn encode_mapplayers_chunks(entries: &[PlayerSnapshot], max_len: usize) -> Vec<String> {
    let wire: Vec<WirePlayer> = entries.iter().map(PlayerSnapshot::to_wire).collect();
    ark_contracts::map_social::encode_mapplayers_chunks(&wire, max_len)
}

pub fn encode_mapmeta(policy: MapPolicy, is_admin: bool) -> String {
    ark_contracts::map_social::encode_mapmeta(MapMeta {
        players_visible: policy.players_visible,
        is_admin,
        bed_remote_wake: policy.bed_remote_wake.is_enabled() || is_admin,
    })
}

pub fn encode_death_wp(id: u32, loc: [f32; 3], has_bag: bool, expires_unix_s: u64) -> String {
    format!(
        "death_wp {id}|{:.0}|{:.0}|{:.0}|{}|{expires_unix_s}",
        loc[0].round(),
        loc[1].round(),
        loc[2].round(),
        u8::from(has_bag),
    )
}

/// Computes Unix expiration timestamp for a death bag using ARK's `NetworkTime`,
/// `DeathCacheCreationTime`, and `DecayDestructionPeriod` when available, falling back
/// safely to `now_unix_s + DEATH_BAG_LIFESPAN_S`.
pub fn compute_bag_expires_unix_s(
    now_unix_s: u64,
    network_time: Option<f64>,
    creation_time: Option<f64>,
    decay_period_s: Option<f32>,
) -> u64 {
    let period = decay_period_s
        .filter(|p| p.is_finite() && *p >= 30.0 && *p <= 604_800.0)
        .map(f64::from)
        .unwrap_or(DEATH_BAG_LIFESPAN_S as f64);
    if let (Some(nt), Some(ct)) = (network_time, creation_time)
        && nt.is_finite()
        && ct.is_finite()
        && ct > 0.0
        && nt >= ct
    {
        let age = nt - ct;
        if age < period * 2.0 {
            let rem = (period - age).max(1.0).round() as u64;
            return now_unix_s.saturating_add(rem);
        }
    }
    now_unix_s.saturating_add(period.round() as u64)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveBagSample {
    pub bag_key: u64,
    pub loc: [f32; 3],
    pub expires_unix_s: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeathBagEntry {
    pub wp_id: u32,
    /// Stable `WeakPtr::key()` of the live `APrimalStructureItemContainer` death cache, or `0` if bagless.
    pub bag_key: u64,
    pub loc: [f32; 3],
    pub expires_unix_s: u64,
    pub dismissed: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PlayerDeathBags {
    pub last_death_time: f64,
    pub bags: Vec<DeathBagEntry>,
}

#[inline]
fn dist_sq3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

impl PlayerDeathBags {
    /// Reconciles tracked entries against all currently alive death cache containers for this player.
    /// Returns `(newly_added_or_upgraded, cleared_wp_ids)` so each bag appears and clears independently.
    pub fn sync_live_bags(
        &mut self,
        live: &[LiveBagSample],
        next_id: &mut u32,
    ) -> (Vec<DeathBagEntry>, Vec<u32>) {
        let mut cleared = Vec::new();
        self.bags.retain(|entry| {
            if entry.bag_key == 0 {
                return true;
            }
            if live.iter().any(|s| s.bag_key == entry.bag_key) {
                true
            } else {
                if !entry.dismissed {
                    cleared.push(entry.wp_id);
                }
                false
            }
        });

        let mut added = Vec::new();
        for sample in live {
            if sample.bag_key == 0 || !sample.loc.iter().all(|v| v.is_finite()) {
                continue;
            }
            if let Some(existing) = self.bags.iter_mut().find(|e| e.bag_key == sample.bag_key) {
                existing.loc = sample.loc;
                existing.expires_unix_s = sample.expires_unix_s;
                continue;
            }
            // Upgrade a nearby bagless death placeholder (within 6 m) once its container spawns.
            if let Some(placeholder) = self
                .bags
                .iter_mut()
                .rev()
                .find(|e| e.bag_key == 0 && dist_sq3(e.loc, sample.loc) <= 600.0 * 600.0)
            {
                placeholder.bag_key = sample.bag_key;
                placeholder.loc = sample.loc;
                placeholder.expires_unix_s = sample.expires_unix_s;
                if !placeholder.dismissed {
                    added.push(placeholder.clone());
                }
                continue;
            }
            let id = *next_id;
            *next_id = next_id.wrapping_add(1).max(1);
            let entry = DeathBagEntry {
                wp_id: id,
                bag_key: sample.bag_key,
                loc: sample.loc,
                expires_unix_s: sample.expires_unix_s,
                dismissed: false,
            };
            self.bags.push(entry.clone());
            added.push(entry);
        }

        while self.bags.len() > MAX_DEATH_BAGS {
            let evicted = self.bags.remove(0);
            if !evicted.dismissed {
                cleared.push(evicted.wp_id);
            }
        }
        (added, cleared)
    }

    /// Records a bagless death marker (e.g. empty inventory or bag not yet spawned) if no tracked
    /// bag already sits within 6 m of `loc`.
    pub fn record_bagless_death(
        &mut self,
        loc: [f32; 3],
        expires_unix_s: u64,
        next_id: &mut u32,
    ) -> Option<DeathBagEntry> {
        if !loc.iter().all(|v| v.is_finite()) || (loc[0] == 0.0 && loc[1] == 0.0 && loc[2] == 0.0) {
            return None;
        }
        if self.bags.iter().any(|e| dist_sq3(e.loc, loc) <= 600.0 * 600.0) {
            return None;
        }
        let id = *next_id;
        *next_id = next_id.wrapping_add(1).max(1);
        let entry = DeathBagEntry {
            wp_id: id,
            bag_key: 0,
            loc,
            expires_unix_s,
            dismissed: false,
        };
        self.bags.push(entry.clone());
        while self.bags.len() > MAX_DEATH_BAGS {
            self.bags.remove(0);
        }
        Some(entry)
    }

    /// Dismisses a single bag by `wp_id` (or all bags if `None`). Live container entries stay
    /// tombstoned (`dismissed = true`) until the bag decomposes so rejoin won't resurrect them.
    pub fn dismiss(&mut self, wp_id: Option<u32>) -> Vec<u32> {
        let mut out = Vec::new();
        self.bags.retain_mut(|entry| {
            let matches = wp_id.is_none_or(|id| entry.wp_id == id);
            if !matches {
                return true;
            }
            if !entry.dismissed {
                out.push(entry.wp_id);
            }
            if entry.bag_key == 0 {
                false
            } else {
                entry.dismissed = true;
                true
            }
        });
        out
    }

    /// Returns all currently active (non-dismissed) death bags for `hello` / rejoin sync.
    pub fn active_entries(&self) -> Vec<DeathBagEntry> {
        self.bags.iter().filter(|e| !e.dismissed).cloned().collect()
    }
}

// ---------------------------------------------------------------------------
// Command parsing, suicide target safety, and admin teleport gating
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum SocialCmd {
    Suicide,
    PlayersReq,
    DeathWpClear { id: Option<u32> },
    AdminTp { target_id: u64 },
    AdminBring { target_id: u64 },
    AdminTpXY { x: f32, y: f32 },
    /// Teleport one of the sender's tribe tames (its map id) to them.
    TameSummon { id: u64 },
    /// The phone opened: send its tracker tier, cooldown and Tracker spots.
    PhoneState,
    /// The phone called a tame: the same summon as `TameSummon`, answered on the phone.
    PhoneSummon { id: u64 },
    /// The map's heatmap asked where the live wild dinos of `species` are (`*`: every species).
    Heat { species: String },
}

pub fn is_social_command(text: &str) -> bool {
    let t = text.trim();
    t == "arkmods suicide"
        || t == "arkmods players_req"
        || t == "arkmods death_wp_clear"
        || t.starts_with("arkmods death_wp_clear ")
        || t.starts_with("arkmods maptp_xy ")
        || t.starts_with("arkmods maptp ")
        || t.starts_with("arkmods admintp ")
        || t.starts_with("arkmods mapbring ")
        || t.starts_with("arkmods adminbring ")
        || t.starts_with("arkmods tamesummon ")
        || t == "arkmods phonestate"
        || t.starts_with("arkmods phonesummon ")
        || t.starts_with("arkmods mapheat ")
}

pub fn parse_social_command(text: &str) -> Option<SocialCmd> {
    let rest = text.trim().strip_prefix("arkmods ")?.trim();
    if rest == "suicide" {
        return Some(SocialCmd::Suicide);
    }
    if rest == "players_req" {
        return Some(SocialCmd::PlayersReq);
    }
    if rest == "phonestate" {
        return Some(SocialCmd::PhoneState);
    }
    if rest == "death_wp_clear" {
        return Some(SocialCmd::DeathWpClear { id: None });
    }
    if let Some(arg) = rest.strip_prefix("death_wp_clear ") {
        let id = arg.trim().parse::<u32>().ok().filter(|&v| v > 0);
        return Some(SocialCmd::DeathWpClear { id });
    }
    let (verb, arg) = rest.split_once(' ')?;
    let arg = arg.trim();
    if verb == "mapheat" {
        return ark_contracts::map_heat::parse_request(arg).map(|species| SocialCmd::Heat { species });
    }
    if verb == "maptp_xy" {
        let mut it = arg.split_whitespace();
        let x = it.next()?.parse::<f32>().ok().filter(|v| v.is_finite() && v.abs() < 1e7)?;
        let y = it.next()?.parse::<f32>().ok().filter(|v| v.is_finite() && v.abs() < 1e7)?;
        if it.next().is_some() {
            return None;
        }
        return Some(SocialCmd::AdminTpXY { x, y });
    }
    if arg.is_empty() || arg.contains(char::is_whitespace) {
        return None;
    }
    let target_id = arg.parse::<u64>().ok().filter(|&v| v > 0)?;
    match verb {
        "maptp" | "admintp" => Some(SocialCmd::AdminTp { target_id }),
        "mapbring" | "adminbring" => Some(SocialCmd::AdminBring { target_id }),
        "tamesummon" => Some(SocialCmd::TameSummon { id: target_id }),
        "phonesummon" => Some(SocialCmd::PhoneSummon { id: target_id }),
        _ => None,
    }
}

/// Pure representation of what a player controller's pawn resolves to when handling `suicide`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PawnResolution {
    /// Controller directly possesses the survivor `AShooterCharacter`.
    Survivor { ptr: usize, is_dead: bool },
    /// Controller currently possesses a mount/dino; `rider` is the resolved `AShooterCharacter` if any.
    Mount { mount_ptr: usize, rider: Option<(usize, bool)> },
    /// Controller has no pawn or a non-character pawn, with optional `LastControlledPlayerCharacter`.
    Other { fallback_survivor: Option<(usize, bool)> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuicideReject {
    Cooldown(u64),
    AlreadyDead,
    NoSurvivor,
}

impl SuicideReject {
    pub fn wire_code(self) -> String {
        match self {
            Self::Cooldown(ms) => format!("cooldown_{}s", (ms + 999) / 1000),
            Self::AlreadyDead => "already_dead".to_string(),
            Self::NoSurvivor => "no_survivor".to_string(),
        }
    }
}

/// Resolves the exact `AShooterCharacter` pointer to kill for `arkmods suicide`.
/// Guarantees that a ridden dino/mount pointer is NEVER returned.
pub fn decide_suicide(
    res: PawnResolution,
    now_ms: u64,
    last_suicide_ms: Option<u64>,
) -> Result<usize, SuicideReject> {
    if let Some(prev) = last_suicide_ms {
        let elapsed = now_ms.saturating_sub(prev);
        if elapsed < SUICIDE_COOLDOWN_MS {
            return Err(SuicideReject::Cooldown(SUICIDE_COOLDOWN_MS - elapsed));
        }
    }
    match res {
        PawnResolution::Survivor { ptr, is_dead } => {
            if ptr == 0 {
                Err(SuicideReject::NoSurvivor)
            } else if is_dead {
                Err(SuicideReject::AlreadyDead)
            } else {
                Ok(ptr)
            }
        }
        PawnResolution::Mount { mount_ptr, rider } => match rider {
            Some((ptr, is_dead)) if ptr != 0 && ptr != mount_ptr => {
                if is_dead {
                    Err(SuicideReject::AlreadyDead)
                } else {
                    Ok(ptr)
                }
            }
            _ => Err(SuicideReject::NoSurvivor),
        },
        PawnResolution::Other { fallback_survivor } => match fallback_survivor {
            Some((ptr, is_dead)) if ptr != 0 => {
                if is_dead {
                    Err(SuicideReject::AlreadyDead)
                } else {
                    Ok(ptr)
                }
            }
            _ => Err(SuicideReject::NoSurvivor),
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TeleportPlan {
    pub dest: [f32; 3],
    pub yaw: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminTpError {
    NotAdmin,
    InvalidTarget,
    SelfTarget,
    TargetNotFound,
    TargetNotAlive,
    TargetNoLocation,
    SenderNotAlive,
}

impl AdminTpError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotAdmin => "not_admin",
            Self::InvalidTarget => "invalid_target",
            Self::SelfTarget => "self_target",
            Self::TargetNotFound => "not_found",
            Self::TargetNotAlive => "target_dead",
            Self::TargetNoLocation => "no_location",
            Self::SenderNotAlive => "sender_dead",
        }
    }
}

/// Fail-closed admin teleport authorization and safe destination offset calculation.
/// Strictly requires `is_admin == Some(true)` (`ABasePlayerController::bCheatEnabled`).
pub fn authorize_admin_tp(
    is_admin: Option<bool>,
    sender: Identity,
    target: Option<Identity>,
    target_alive: bool,
    target_loc: Option<[f32; 3]>,
    target_yaw: f32,
    extra_z: f32,
) -> Result<TeleportPlan, AdminTpError> {
    if is_admin != Some(true) {
        return Err(AdminTpError::NotAdmin);
    }
    let Some(target_id) = target else {
        return Err(AdminTpError::TargetNotFound);
    };
    if target_id.steam64 == 0 && target_id.player_id <= 0 {
        return Err(AdminTpError::InvalidTarget);
    }
    if sender.same_player(target_id) {
        return Err(AdminTpError::SelfTarget);
    }
    if !target_alive {
        return Err(AdminTpError::TargetNotAlive);
    }
    let Some(loc) = target_loc else {
        return Err(AdminTpError::TargetNoLocation);
    };
    if !loc.iter().all(|v| v.is_finite() && v.abs() < 1e7) || !target_yaw.is_finite() {
        return Err(AdminTpError::TargetNoLocation);
    }
    let dest = to_world(loc, target_yaw, [150.0, 0.0, 60.0 + extra_z.max(0.0)]);
    Ok(TeleportPlan { dest, yaw: target_yaw })
}

/// Fail-closed admin click-anywhere map teleport authorization (`arkmods maptp_xy <x> <y>`).
/// Strictly requires `is_admin == Some(true)`. Uses traced ground Z when available, or
/// falls back safely to `+250 uu` above water (`Z=0`) / current player Z.
#[allow(clippy::too_many_arguments)]
pub fn authorize_admin_tp_xy(
    is_admin: Option<bool>,
    sender_alive: bool,
    x: f32,
    y: f32,
    ground_z: Option<f32>,
    fallback_z: f32,
    extra_z: f32,
    yaw: f32,
) -> Result<TeleportPlan, AdminTpError> {
    if is_admin != Some(true) {
        return Err(AdminTpError::NotAdmin);
    }
    if !sender_alive {
        return Err(AdminTpError::SenderNotAlive);
    }
    if !x.is_finite() || !y.is_finite() || x.abs() >= 1e7 || y.abs() >= 1e7 {
        return Err(AdminTpError::InvalidTarget);
    }
    let base_z = match ground_z {
        Some(gz) if gz.is_finite() && gz.abs() < 1e6 => gz + 120.0,
        _ => {
            let safe_fb = if fallback_z.is_finite() && fallback_z.abs() < 1e6 {
                fallback_z.max(0.0)
            } else {
                0.0
            };
            safe_fb + 250.0
        }
    };
    let safe_yaw = if yaw.is_finite() { yaw } else { 0.0 };
    Ok(TeleportPlan { dest: [x, y, base_z + extra_z.max(0.0)], yaw: safe_yaw })
}

#[cfg(target_os = "linux")]
pub use live::{client_command, current_policy, sync_player, tick};
#[cfg(target_os = "linux")]
pub(crate) use live::{first_hit, hit_on, teleport_actor_checked};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::players::{self, Player};
    use ark_contracts::kv::{now_unix_ms, now_unix_s};
    use ark_server_abi::offsets::{EXE_END, TELEPORT_TO, prologue_ok};
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{FRotator, FVector, WeakPtr, is_valid_uobj, read_tarray, weak_get};
    use ark_server_abi::watch::Changed;
    use game_toolkit::ptr::GamePtr;
    use ark_server_abi::world::{
        actor_location_yaw, actor_root_location, call_by_name, for_each_actor_while, game_world, get_world_from_actor,
    };
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::time::{Duration, Instant};

    /// Verified Linux `APrimalCharacter::Suicide()` (`0xa020d0`, vtable `[616]`).
    const LINUX_PRIMAL_CHAR_SUICIDE: usize = 0xa020d0;
    const LINUX_PRIMAL_CHAR_SUICIDE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x53, 0x50, 0x48, 0x89, 0xfb];
    const LINUX_PRIMAL_CHAR_SUICIDE_VSLOT: usize = 616;

    /// Verified Linux `UWorld::LineTraceSingle` (`0x2aad860`), `FCollisionQueryParams` ctor
    /// (`0x2a9d7d0`), and `FCollisionResponseParams::DefaultResponseParam` (`0x5999008`).
    const LINUX_WORLD_LINE_TRACE_SINGLE: usize = 0x2aad860;
    const LINUX_WORLD_LINE_TRACE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x48, 0x83, 0xec, 0x10, 0x0f, 0x28, 0xe0];
    const LINUX_QUERY_PARAMS_CTOR: usize = 0x2a9d7d0;
    const LINUX_QUERY_PARAMS_CTOR_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50];
    const LINUX_DEFAULT_RESPONSE_PARAM: usize = 0x5999008;
    const HIT_IMPACT_POINT_OFF: usize = 0x20;
    /// `FHitResult::Actor` (ShooterGameServer.pdb).
    const HIT_ACTOR_OFF: usize = 0x60;

    /// Verified `FTribeData::TribeAlliances` (+0x70) and `FTribeAlliance` layout (size 72, MembersTribeID +0x28).
    const TRIBE_DATA_ALLIANCES_OFF: usize = 0x70;
    const TRIBE_ALLIANCE_SIZE: usize = 72;
    const TRIBE_ALLIANCE_MEMBERS_ID_OFF: usize = 0x28;

    // Delta-only stream up to 10 Hz (matches livemods' 100 ms pass) so out-of-relevancy
    // friends move smoothly; idle players produce zero wire messages between 5 s keepalives.
    const STREAM_INTERVAL: Duration = Duration::from_millis(100);
    const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
    const BAG_RESCAN_INTERVAL: Duration = Duration::from_secs(2);

    struct ViewerState {
        last_sent: Vec<PlayerSnapshot>,
        last_send_at: Instant,
        last_meta: String,
    }

    struct Live {
        policy_loaded: bool,
        policy: MapPolicy,
        last_stream: Option<Instant>,
        last_bag_rescan: Option<Instant>,
        viewers: HashMap<Player, ViewerState>,
        suicide_last_ms: HashMap<usize, u64>,
        /// Keyed by character data ID (falling back to `pc`) so bags survive reconnects seamlessly.
        deaths: HashMap<u64, PlayerDeathBags>,
        next_death_id: u32,
    }

    impl Default for Live {
        fn default() -> Self {
            Self {
                policy_loaded: false,
                policy: MapPolicy::default(),
                last_stream: None,
                last_bag_rescan: None,
                viewers: HashMap::new(),
                suicide_last_ms: HashMap::new(),
                deaths: HashMap::new(),
                next_death_id: 1,
            }
        }
    }

    thread_local! {
        static LIVE: RefCell<Live> = RefCell::new(Live::default());
    }

    fn ensure_policy(l: &mut Live, dir: &Path, force_reload: bool) -> bool {
        if l.policy_loaded && !force_reload {
            return false;
        }
        l.policy_loaded = true;
        let next = load_policy(dir);
        let changed = next != l.policy;
        l.policy = next;
        changed
    }

    /// Returns the cached active `MapPolicy` (reloading lazily if not yet loaded).
    pub fn current_policy(dir: &Path) -> MapPolicy {
        LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            ensure_policy(&mut l, dir, false);
            l.policy
        })
    }

    fn identity_of(p: Player) -> Identity {
        Identity {
            steam64: players::steam_id(p),
            player_id: players::player_data_id(p),
            tribe_id: players::tribe_id(p),
        }
    }

    fn read_hp_pct(character: usize) -> u8 {
        if !unsafe { is_valid_uobj(character) } {
            return 0;
        }
        let cur = reflect::get::<f32>(character, "ReplicatedCurrentHealth").unwrap_or(0.0);
        let max = reflect::get::<f32>(character, "ReplicatedMaxHealth").unwrap_or(0.0);
        if max > 0.01 {
            return ((cur / max) * 100.0).round().clamp(0.0, 100.0) as u8;
        }
        if let Some(sc) = reflect::get::<usize>(character, "MyCharacterStatusComponent").filter(|&s| s >= 0x10000) {
            let cur_s = reflect::offset(sc, "CurrentStatusValues")
                .map(|o| unsafe { *((sc + o) as *const f32) })
                .unwrap_or(0.0);
            let max_s = reflect::offset(sc, "MaxStatusValues")
                .map(|o| unsafe { *((sc + o) as *const f32) })
                .unwrap_or(0.0);
            if max_s > 0.01 {
                return ((cur_s / max_s) * 100.0).round().clamp(0.0, 100.0) as u8;
            }
        }
        0
    }

    /// Reads world-space location (`ComponentToWorld.Translation` at `+0xe0`) FIRST so mounted,
    /// carried, chair, or raft actors never report local `(0, 0, 0)`, falling back to
    /// `RelativeLocation` only when `ComponentToWorld` is unavailable or uninitialized.
    pub(super) fn world_location_yaw(actor: usize) -> Option<([f32; 3], f32)> {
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

    /// Reads the player's allied tribe IDs from `AShooterPlayerState::MyTribeData.TribeAlliances` (`+0x70`).
    fn allied_tribe_ids(p: Player) -> HashSet<i32> {
        let mut out = HashSet::new();
        if !unsafe { is_valid_uobj(p.state) } {
            return out;
        }
        let Some(td_off) = reflect::offset(p.state, "MyTribeData") else {
            return out;
        };
        let (alliances_ptr, num) = unsafe { read_tarray(p.state + td_off + TRIBE_DATA_ALLIANCES_OFF) };
        if alliances_ptr.is_null() || num == 0 || num > 128 {
            return out;
        }
        for i in 0..num {
            let entry = (alliances_ptr as usize) + i * TRIBE_ALLIANCE_SIZE;
            let (members_ptr, m_num) = unsafe { read_tarray(entry + TRIBE_ALLIANCE_MEMBERS_ID_OFF) };
            if members_ptr.is_null() || m_num == 0 || m_num > 256 {
                continue;
            }
            let ids = members_ptr as *const u32;
            for j in 0..m_num {
                let tid = unsafe { *ids.add(j) } as i32;
                if tid >= WILD_TEAM_MAX {
                    out.insert(tid);
                }
            }
        }
        out
    }

    fn snapshot_player(p: Player) -> Option<PlayerSnapshot> {
        let id = identity_of(p);
        let name = clean_wire_name(&players::name(p), 32);
        let (survivor, dino) = p.resolve();
        let survivor = survivor.map_or(0, ark_modkit::Survivor::ptr);
        let dead = survivor == 0 || reflect::get_bool(survivor, "bIsDead").unwrap_or(false);
        let alive = !dead && survivor != 0;
        let loc_actor = if dino != 0 { dino } else { survivor };
        let (pos, yaw) = if loc_actor != 0 {
            world_location_yaw(loc_actor).unwrap_or(([0.0; 3], 0.0))
        } else {
            let last = reflect::get::<[f32; 3]>(p.pc, "LastDeathLocation").unwrap_or([0.0; 3]);
            (last, 0.0)
        };
        let mut flags = 0u8;
        if alive {
            flags |= FLAG_ALIVE;
        }
        if alive && dino != 0 {
            flags |= FLAG_RIDING;
        }
        if alive {
            let pet = reflect::get::<WeakPtr>(survivor, "MountedDino").map_or(0, |w| weak_get(&w));
            if unsafe { is_valid_uobj(pet) } {
                flags |= FLAG_SHOULDER_PET;
            }
            let carried = reflect::get::<WeakPtr>(survivor, "CarryingDino").map_or(0, |w| weak_get(&w));
            if unsafe { is_valid_uobj(carried) } {
                flags |= FLAG_CARRIED;
            }
        }
        let hp_pct = if alive { read_hp_pct(survivor) } else { 0 };
        Some(PlayerSnapshot { id, name, pos, yaw, hp_pct, flags })
    }

    fn collect_snapshots(on: &[Player]) -> Vec<(Player, PlayerSnapshot)> {
        let mut out = Vec::with_capacity(on.len());
        for &p in on {
            if let Some(snap) = snapshot_player(p) {
                out.push((p, snap));
            }
        }
        out.sort_by_key(|(_, s)| (s.id.steam64, s.id.player_id));
        out
    }

    fn visible_for(
        policy: PlayersVisible,
        viewer: Identity,
        allies: &HashSet<i32>,
        all: &[(Player, PlayerSnapshot)],
    ) -> Vec<PlayerSnapshot> {
        if policy == PlayersVisible::Off {
            return Vec::new();
        }
        all.iter()
            .filter_map(|(_, s)| {
                let is_ally = s.id.tribe_id >= WILD_TEAM_MAX
                    && s.id.tribe_id != viewer.tribe_id
                    && allies.contains(&s.id.tribe_id);
                if !can_see_other_or_ally(policy, viewer, s.id, is_ally) {
                    return None;
                }
                let mut copy = s.clone();
                if is_ally {
                    copy.flags |= FLAG_ALLY;
                }
                Some(copy)
            })
            .collect()
    }

    fn send_meta_if_needed(l: &mut Live, p: Player, force: bool) {
        let meta = encode_mapmeta(l.policy, players::is_admin(p) == Some(true));
        let send_it = match l.viewers.get(&p) {
            Some(v) => force || v.last_meta != meta,
            None => true,
        };
        if send_it {
            players::send(p, &meta);
            let entry = l.viewers.entry(p).or_insert_with(|| ViewerState {
                last_sent: Vec::new(),
                last_send_at: Instant::now() - KEEPALIVE_INTERVAL,
                last_meta: String::new(),
            });
            entry.last_meta = meta;
        }
    }

    fn push_players_to(l: &mut Live, p: Player, all: &[(Player, PlayerSnapshot)], force: bool, now: Instant) {
        send_meta_if_needed(l, p, force);
        let viewer_id = identity_of(p);
        let allies = allied_tribe_ids(p);
        let visible = visible_for(l.policy.players_visible, viewer_id, &allies, all);
        let should_send = match l.viewers.get(&p) {
            None => true,
            Some(v) => {
                force
                    || list_changed(&v.last_sent, &visible)
                    || (!visible.is_empty() && now.duration_since(v.last_send_at) >= KEEPALIVE_INTERVAL)
            }
        };
        if !should_send {
            return;
        }
        for msg in encode_mapplayers_chunks(&visible, MAX_WIRE_LEN) {
            players::send(p, &msg);
        }
        let entry = l.viewers.entry(p).or_insert_with(|| ViewerState {
            last_sent: Vec::new(),
            last_send_at: now,
            last_meta: String::new(),
        });
        entry.last_sent = visible;
        entry.last_send_at = now;
    }

    fn resolve_pawn_for_suicide(pc: usize) -> PawnResolution {
        if !unsafe { is_valid_uobj(pc) } {
            return PawnResolution::Other { fallback_survivor: None };
        }
        let pawn = reflect::get::<usize>(pc, "Pawn").unwrap_or(0);
        if unsafe { is_valid_uobj(pawn) } {
            if reflect::is_a(pawn, "ShooterCharacter") {
                let is_dead = reflect::get_bool(pawn, "bIsDead").unwrap_or(false);
                return PawnResolution::Survivor { ptr: pawn, is_dead };
            }
            if reflect::is_a(pawn, "PrimalDinoCharacter") {
                let survivor = ark_server_abi::survivor::survivor(pc).map_or(0, ark_modkit::Survivor::ptr);
                let rider = (survivor != 0 && survivor != pawn && reflect::is_a(survivor, "ShooterCharacter"))
                    .then(|| (survivor, reflect::get_bool(survivor, "bIsDead").unwrap_or(false)));
                return PawnResolution::Mount { mount_ptr: pawn, rider };
            }
        }
        let last = players::last_controlled_character(pc);
        let fallback_survivor = (last != 0 && reflect::is_a(last, "ShooterCharacter"))
            .then(|| (last, reflect::get_bool(last, "bIsDead").unwrap_or(false)));
        PawnResolution::Other { fallback_survivor }
    }

    fn invoke_primal_suicide(survivor: usize) -> bool {
        if !unsafe { is_valid_uobj(survivor) } || !reflect::is_a(survivor, "ShooterCharacter") {
            return false;
        }
        let vt = unsafe { *(survivor as *const *const usize) };
        let fn_addr = if !vt.is_null() {
            let slot_fn = unsafe { *vt.add(LINUX_PRIMAL_CHAR_SUICIDE_VSLOT) };
            if slot_fn == LINUX_PRIMAL_CHAR_SUICIDE {
                slot_fn
            } else if (0x400000..EXE_END).contains(&slot_fn)
                && unsafe { prologue_ok(slot_fn, LINUX_PRIMAL_CHAR_SUICIDE_PROLOGUE) }
            {
                slot_fn
            } else {
                LINUX_PRIMAL_CHAR_SUICIDE
            }
        } else {
            LINUX_PRIMAL_CHAR_SUICIDE
        };
        if !unsafe { prologue_ok(fn_addr, LINUX_PRIMAL_CHAR_SUICIDE_PROLOGUE) } {
            return false;
        }
        let f: extern "C" fn(usize) = unsafe { std::mem::transmute(fn_addr) };
        f(survivor);
        true
    }

    fn handle_suicide(p: Player) {
        let now = now_unix_ms();
        let last = LIVE.with(|cell| cell.borrow().suicide_last_ms.get(&p.pc).copied());
        let res = resolve_pawn_for_suicide(p.pc);
        let survivor = match decide_suicide(res, now, last) {
            Ok(ptr) => ptr,
            Err(why) => {
                players::send(p, &format!("suicide_res err|{}", why.wire_code()));
                return;
            }
        };
        if !unsafe { is_valid_uobj(survivor) } || !reflect::is_a(survivor, "ShooterCharacter") {
            players::send(p, "suicide_res err|no_survivor");
            return;
        }
        let called_hurt = call_by_name(survivor, "HurtMe 9999999");
        let still_alive = !reflect::get_bool(survivor, "bIsDead").unwrap_or(false);
        let called_fallback = if !called_hurt || still_alive {
            invoke_primal_suicide(survivor)
        } else {
            false
        };
        if called_hurt || called_fallback {
            LIVE.with(|cell| {
                cell.borrow_mut().suicide_last_ms.insert(p.pc, now);
            });
            eprintln!(
                "livemods: map_social: suicide executed for {} (hurt_me={called_hurt}, fallback={called_fallback})",
                players::name(p)
            );
            players::send(p, "suicide_res ok");
        } else {
            players::send(p, "suicide_res err|failed");
        }
    }

    fn teleport_actor(actor: usize, loc: [f32; 3], yaw: f32) -> bool {
        call_teleport_to(actor, loc, yaw, true)
    }

    /// `AActor::TeleportTo` with its blocking-geometry check on: refuses (or nudges out of)
    /// spots where the actor's collision would overlap the world.
    pub(crate) fn teleport_actor_checked(actor: usize, loc: [f32; 3], yaw: f32) -> bool {
        call_teleport_to(actor, loc, yaw, false)
    }

    fn call_teleport_to(actor: usize, loc: [f32; 3], yaw: f32, no_check: bool) -> bool {
        if !unsafe { is_valid_uobj(actor) } {
            return false;
        }
        let f: extern "C" fn(usize, *const FVector, *const FRotator, bool, bool) -> bool =
            unsafe { std::mem::transmute(TELEPORT_TO) };
        let v = FVector { x: loc[0], y: loc[1], z: loc[2] };
        let r = FRotator { pitch: 0.0, yaw, roll: 0.0 };
        f(actor, &v, &r, false, no_check)
    }

    /// Traces straight down from high sky (`Z = +35,000` -> `-15,000`) to find safe ground Z for
    /// click-anywhere admin TP.
    fn find_ground_z(world: usize, x: f32, y: f32) -> Option<f32> {
        trace_ground_z(world, x, y, 35_000.0, -15_000.0)
    }

    /// First ground Z straight down from `top` to `bottom` at (x, y), via Linux
    /// `UWorld::LineTraceSingle` (`0x2aad860`).
    pub(super) fn trace_ground_z(world: usize, x: f32, y: f32, top: f32, bottom: f32) -> Option<f32> {
        first_hit(world, [x, y, top], [x, y, bottom]).map(|p| p[2])
    }

    /// Where a straight line from `from` to `to` first meets terrain, a structure or a body.
    /// `ECC_WorldStatic` (0) finds terrain and structures; `ECC_Visibility` (2) is the fallback.
    pub(crate) fn first_hit(world: usize, from: [f32; 3], to: [f32; 3]) -> Option<[f32; 3]> {
        [0, 2].into_iter().find_map(|channel| hit_on(world, from, to, channel)).map(|(at, _)| at)
    }

    /// The first hit of one collision channel, and the actor it belongs to (0 when it has none).
    pub(crate) fn hit_on(world: usize, from: [f32; 3], to: [f32; 3], channel: i32) -> Option<([f32; 3], usize)> {
        if world < 0x10000
            || !unsafe { prologue_ok(LINUX_WORLD_LINE_TRACE_SINGLE, LINUX_WORLD_LINE_TRACE_PROLOGUE) }
            || !unsafe { prologue_ok(LINUX_QUERY_PARAMS_CTOR, LINUX_QUERY_PARAMS_CTOR_PROLOGUE) }
        {
            return None;
        }
        type ParamsCtorFn = extern "C" fn(*mut u8, u64, bool, usize);
        type LineTraceFn = extern "C" fn(
            usize,
            *mut u8,
            *const FVector,
            *const FVector,
            i32,
            *const u8,
            usize,
            bool,
            f32,
        ) -> bool;

        let params_ctor: ParamsCtorFn = unsafe { std::mem::transmute(LINUX_QUERY_PARAMS_CTOR) };
        let line_trace: LineTraceFn = unsafe { std::mem::transmute(LINUX_WORLD_LINE_TRACE_SINGLE) };

        #[repr(C, align(16))]
        struct ParamsBuf([u8; 128]);
        #[repr(C, align(16))]
        struct HitBuf([u8; 160]);

        let mut params = ParamsBuf([0u8; 128]);
        // Passing IgnoreActor = 0 keeps FCollisionQueryParams heap-free (no destructor needed).
        params_ctor(params.0.as_mut_ptr(), 0, false, 0);

        let start = FVector { x: from[0], y: from[1], z: from[2] };
        let end = FVector { x: to[0], y: to[1], z: to[2] };
        let mut hit = HitBuf([0u8; 160]);
        if !line_trace(world, hit.0.as_mut_ptr(), &start, &end, channel, params.0.as_ptr(), LINUX_DEFAULT_RESPONSE_PARAM, false, 0.0) {
            return None;
        }
        let hit = GamePtr::<u8>::from_ptr(hit.0.as_ptr())?;
        let at = hit.read_at::<[f32; 3]>(HIT_IMPACT_POINT_OFF)?;
        let actor = weak_get(&hit.read_at::<WeakPtr>(HIT_ACTOR_OFF)?);
        (at[2].is_finite() && at[2].abs() < 1e6).then_some((at, actor))
    }

    fn handle_admin_tp_xy(gm: usize, p: Player, x: f32, y: f32) {
        let is_adm = players::is_admin(p);
        let (ssurv, sdino) = p.resolve();
        let ssurv = ssurv.map_or(0, ark_modkit::Survivor::ptr);
        let sender_alive = ssurv != 0 && !reflect::get_bool(ssurv, "bIsDead").unwrap_or(false);
        let actor_to_move = if sdino != 0 { sdino } else { ssurv };
        let (cur_pos, cur_yaw) = if actor_to_move != 0 {
            world_location_yaw(actor_to_move).unwrap_or(([0.0; 3], 0.0))
        } else {
            ([0.0; 3], 0.0)
        };
        let world = if gm >= 0x10000 { unsafe { get_world_from_actor(gm) } } else { game_world() };
        let ground_z = if is_adm == Some(true) && sender_alive {
            find_ground_z(world, x, y)
        } else {
            None
        };
        let extra_z = if sdino != 0 { 160.0 } else { 0.0 };
        let plan = match authorize_admin_tp_xy(is_adm, sender_alive, x, y, ground_z, cur_pos[2], extra_z, cur_yaw) {
            Ok(pl) => pl,
            Err(e) => {
                players::send(p, &format!("maptp_res err|{}", e.as_str()));
                return;
            }
        };
        if teleport_actor(actor_to_move, plan.dest, plan.yaw) {
            crate::vigil::on_teleport(p);
            eprintln!(
                "livemods: map_social: admin {} teleported {} to ({:.0}, {:.0}, {:.0}) [traced={}]",
                players::name(p),
                if sdino != 0 { "mounted" } else { "on-foot" },
                plan.dest[0],
                plan.dest[1],
                plan.dest[2],
                ground_z.is_some(),
            );
            players::send(p, "maptp_res ok|xy");
        } else {
            players::send(p, "maptp_res err|teleport_failed");
        }
    }

    fn handle_admin_tp(p: Player, on: &[Player], target_query: u64, bring: bool) {
        let sender_id = identity_of(p);
        let is_adm = players::is_admin(p);
        let target_player = on.iter().copied().find(|&cand| identity_of(cand).matches_query(target_query));
        let (target_id, target_alive, target_loc, target_yaw) = match target_player {
            Some(tp) => {
                let (tsurv, tdino) = tp.resolve();
                let tsurv = tsurv.map_or(0, ark_modkit::Survivor::ptr);
                let alive = tsurv != 0 && !reflect::get_bool(tsurv, "bIsDead").unwrap_or(false);
                let anchor = if tdino != 0 { tdino } else { tsurv };
                let (loc, yaw) = if anchor != 0 {
                    world_location_yaw(anchor).map(|(l, y)| (Some(l), y)).unwrap_or((None, 0.0))
                } else {
                    (None, 0.0)
                };
                (Some(identity_of(tp)), alive, loc, yaw)
            }
            None => (None, false, None, 0.0),
        };

        let (ssurv, sdino) = p.resolve();
        let ssurv = ssurv.map_or(0, ark_modkit::Survivor::ptr);
        let sender_alive = ssurv != 0 && !reflect::get_bool(ssurv, "bIsDead").unwrap_or(false);
        let (anchor_loc, anchor_yaw, extra_z) = if bring {
            let s_actor = if sdino != 0 { sdino } else { ssurv };
            let (sloc, syaw) = if s_actor != 0 {
                world_location_yaw(s_actor).map(|(l, y)| (Some(l), y)).unwrap_or((None, 0.0))
            } else {
                (None, 0.0)
            };
            (sloc, syaw, 40.0)
        } else {
            let ez = if sdino != 0 { 120.0 } else { 0.0 };
            (target_loc, target_yaw, ez)
        };

        let plan = match authorize_admin_tp(
            is_adm,
            sender_id,
            target_id,
            if bring { sender_alive && target_alive } else { target_alive },
            anchor_loc,
            anchor_yaw,
            extra_z,
        ) {
            Ok(pl) => pl,
            Err(e) => {
                players::send(p, &format!("maptp_res err|{}", e.as_str()));
                return;
            }
        };

        let actor_to_move = if bring {
            let tp = target_player.unwrap();
            let (tsurv, tdino) = tp.resolve();
            let tsurv = tsurv.map_or(0, ark_modkit::Survivor::ptr);
            if tdino != 0 { tdino } else { tsurv }
        } else {
            if !sender_alive {
                players::send(p, &format!("maptp_res err|{}", AdminTpError::SenderNotAlive.as_str()));
                return;
            }
            if sdino != 0 { sdino } else { ssurv }
        };

        if teleport_actor(actor_to_move, plan.dest, plan.yaw) {
            crate::vigil::on_teleport(if bring { target_player.unwrap() } else { p });
            eprintln!(
                "livemods: map_social: admin {} {} target {target_query} -> ({:.0}, {:.0}, {:.0})",
                players::name(p),
                if bring { "brought" } else { "teleported to" },
                plan.dest[0],
                plan.dest[1],
                plan.dest[2],
            );
            players::send(p, &format!("maptp_res ok|{target_query}"));
        } else {
            players::send(p, "maptp_res err|teleport_failed");
        }
    }

    fn death_owner_key(p: Player) -> u64 {
        let cid = players::player_data_id(p);
        if cid > 0 { cid as u64 } else { p.pc as u64 }
    }

    fn world_network_time(world: usize) -> Option<f64> {
        if world < 0x10000 {
            return None;
        }
        let gs = reflect::get::<usize>(world, "GameState").filter(|&g| g >= 0x10000)?;
        if !unsafe { is_valid_uobj(gs) } {
            return None;
        }
        reflect::get::<f64>(gs, "NetworkTime").filter(|t| t.is_finite() && *t > 0.0)
    }

    fn death_bag_has_items(bag: usize) -> bool {
        if !unsafe { is_valid_uobj(bag) } {
            return false;
        }
        let Some(inv) = reflect::get::<usize>(bag, "MyInventoryComponent").filter(|&i| i >= 0x10000) else {
            return true;
        };
        let Some(arr_off) = reflect::offset(inv, "InventoryItems") else {
            return true;
        };
        let (_, num) = unsafe { read_tarray(inv + arr_off) };
        num > 0
    }

    /// Scans `UWorld` for ALL currently alive, non-empty `APrimalStructureItemContainer` death bags
    /// belonging to `char_data_id`.
    fn find_all_death_bags(world: usize, char_data_id: u64, now_s: u64) -> Vec<LiveBagSample> {
        let mut out = Vec::new();
        if world < 0x10000 || char_data_id == 0 {
            return out;
        }
        let net_time = world_network_time(world);
        for_each_actor_while(world, |a| {
            if unsafe { is_valid_uobj(a) }
                && reflect::is_a(a, "PrimalStructureItemContainer")
                && reflect::get::<u64>(a, "DeathCacheCharacterID") == Some(char_data_id)
                && death_bag_has_items(a)
                && let Some((loc, _)) = world_location_yaw(a)
            {
                let created = reflect::get::<f64>(a, "DeathCacheCreationTime");
                let decay = reflect::get::<f32>(a, "DecayDestructionPeriod");
                let expires_unix_s = compute_bag_expires_unix_s(now_s, net_time, created, decay);
                out.push(LiveBagSample {
                    bag_key: ark_server_abi::ue::weak_of(a).key(),
                    loc,
                    expires_unix_s,
                });
                if out.len() >= MAX_DEATH_BAGS {
                    return false;
                }
            }
            true
        });
        out
    }

    /// Scans and pushes ALL active death bags to `p` (used on `hello` / rejoin so reconnects
    /// immediately restore every live unlooted death bag on the map).
    fn sync_player_deaths(l: &mut Live, world: usize, p: Player) {
        let key = death_owner_key(p);
        let char_id = players::player_data_id(p).max(0) as u64;
        let now_s = now_unix_s();
        let last_dt = reflect::get::<f64>(p.pc, "LastDeathTime").unwrap_or(0.0);
        let live_bags = find_all_death_bags(world, char_id, now_s);
        let next_id = &mut l.next_death_id;
        let entry = l.deaths.entry(key).or_default();
        if last_dt.is_finite() && last_dt > entry.last_death_time {
            entry.last_death_time = last_dt;
        }
        let _ = entry.sync_live_bags(&live_bags, next_id);
        for bag in entry.active_entries() {
            players::send(p, &encode_death_wp(bag.wp_id, bag.loc, bag.bag_key != 0, bag.expires_unix_s));
        }
    }

    fn poll_deaths(l: &mut Live, gm: usize, capable: &HashSet<Player>, now: Instant) {
        let world = if gm >= 0x10000 { unsafe { get_world_from_actor(gm) } } else { game_world() };
        let now_s = now_unix_s();
        let allow_rescan = l.last_bag_rescan.is_none_or(|t| now.duration_since(t) >= BAG_RESCAN_INTERVAL);
        let mut did_rescan = false;

        for &p in capable {
            let key = death_owner_key(p);
            let char_id = players::player_data_id(p).max(0) as u64;
            let last_dt = reflect::get::<f64>(p.pc, "LastDeathTime").unwrap_or(0.0);

            // Fast O(1) per-bag liveness check for every tracked live death cache container.
            let mut cleared_ids = Vec::new();
            let mut has_bagless = false;
            let mut died_now = false;
            {
                let entry = l.deaths.entry(key).or_insert_with(|| PlayerDeathBags {
                    last_death_time: last_dt,
                    bags: Vec::new(),
                });
                if last_dt.is_finite() && last_dt > entry.last_death_time + 0.01 {
                    entry.last_death_time = last_dt;
                    died_now = true;
                }
                entry.bags.retain(|b| {
                    if b.bag_key != 0 {
                        let bag_ptr = weak_get(&WeakPtr::from_key(b.bag_key));
                        if bag_ptr == 0 || !death_bag_has_items(bag_ptr) {
                            if !b.dismissed {
                                cleared_ids.push(b.wp_id);
                            }
                            return false;
                        }
                    } else if b.expires_unix_s > 0 && now_s >= b.expires_unix_s {
                        if !b.dismissed {
                            cleared_ids.push(b.wp_id);
                        }
                        return false;
                    } else {
                        has_bagless = true;
                    }
                    true
                });
            }
            for cid in cleared_ids {
                players::send(p, &format!("death_wp_clear {cid}"));
            }

            // Full bag scan ONLY when a player just died OR has a bagless placeholder waiting for its container.
            if died_now || (has_bagless && allow_rescan) {
                did_rescan = true;
                let live_bags = find_all_death_bags(world, char_id, now_s);
                let next_id = &mut l.next_death_id;
                let entry = l.deaths.entry(key).or_default();
                let (added, cleared) = entry.sync_live_bags(&live_bags, next_id);
                for cid in cleared {
                    players::send(p, &format!("death_wp_clear {cid}"));
                }
                for bag in added {
                    players::send(p, &encode_death_wp(bag.wp_id, bag.loc, true, bag.expires_unix_s));
                }
                if died_now {
                    let loc = reflect::get::<[f32; 3]>(p.pc, "LastDeathLocation").unwrap_or([0.0; 3]);
                    let expires = now_s.saturating_add(DEATH_BAG_LIFESPAN_S);
                    if let Some(bagless) = entry.record_bagless_death(loc, expires, next_id) {
                        players::send(p, &encode_death_wp(bagless.wp_id, bagless.loc, false, bagless.expires_unix_s));
                    }
                }
            }
        }
        if did_rescan {
            l.last_bag_rescan = Some(now);
        }
    }

    /// Handles `arkmods suicide`, `maptp`/`admintp`, `maptp_xy`, `mapbring`/`adminbring`, `players_req`, `death_wp_clear`, `tamesummon`, `phonestate`, `phonesummon`.
    pub fn client_command(dir: &Path, gm: usize, p: Player, on: &[Player], text: &str) {
        let Some(cmd) = parse_social_command(text) else {
            eprintln!("livemods: map_social: ignored malformed command: {text}");
            return;
        };
        match cmd {
            SocialCmd::Suicide => handle_suicide(p),
            SocialCmd::PlayersReq => {
                let all = collect_snapshots(on);
                let now = Instant::now();
                LIVE.with(|cell| {
                    let mut l = cell.borrow_mut();
                    ensure_policy(&mut l, dir, false);
                    push_players_to(&mut l, p, &all, true, now);
                });
            }
            SocialCmd::DeathWpClear { id } => {
                let key = death_owner_key(p);
                LIVE.with(|cell| {
                    if let Some(d) = cell.borrow_mut().deaths.get_mut(&key) {
                        d.dismiss(id);
                    }
                });
            }
            SocialCmd::AdminTp { target_id } => handle_admin_tp(p, on, target_id, false),
            SocialCmd::AdminBring { target_id } => handle_admin_tp(p, on, target_id, true),
            SocialCmd::AdminTpXY { x, y } => handle_admin_tp_xy(gm, p, x, y),
            SocialCmd::TameSummon { id } => {
                let res = match super::tames::summon(gm, p, id) {
                    Ok(name) => format!("tamesummon_res ok|{name}"),
                    Err(e) => {
                        eprintln!("livemods: map_social: {} map call for tame {id:#x} refused: {}", players::name(p), e.code());
                        format!("tamesummon_res err|{}", e.code())
                    }
                };
                players::send(p, &res);
            }
            SocialCmd::PhoneState => {
                let state = super::tames::phone_state(p);
                eprintln!("livemods: map_social: {} phone: {state}", players::name(p));
                players::send(p, &state);
            }
            SocialCmd::Heat { species } => super::heat::request(p, species),
            SocialCmd::PhoneSummon { id } => {
                let res = match super::tames::summon(gm, p, id) {
                    Ok(name) => format!("phone_res ok|{name}|{}", super::tames::SUMMON_COOLDOWN_MS / 1000),
                    Err(e) => {
                        eprintln!("livemods: map_social: {} phone call for tame {id:#x} refused: {}", players::name(p), e.code());
                        format!("phone_res err|{}", e.code())
                    }
                };
                players::send(p, &res);
            }
        }
    }

    /// Sends a newly capable client (`hello` / rejoin) policy, visible players, ALL death bags, and its tribe's tames.
    pub fn sync_player(dir: &Path, gm: usize, p: Player, on: &[Player]) {
        let all = collect_snapshots(on);
        let now = Instant::now();
        let world = if gm >= 0x10000 { unsafe { get_world_from_actor(gm) } } else { game_world() };
        LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            ensure_policy(&mut l, dir, false);
            push_players_to(&mut l, p, &all, true, now);
            sync_player_deaths(&mut l, world, p);
            super::tames::sync_player(p);
        });
    }

    /// Runs on livemods' 100 ms pass; streams moving player positions at up to 10 Hz delta-only with zero overhead when map is empty.
    pub fn tick(dir: &Path, gm: usize, on: &[Player], capable: &HashSet<Player>, ch: &Changed) {
        let reload_policy = ch.has(LIVE_SETTINGS_KV) || ch.has(MAP_POLICY_TXT);
        let now = Instant::now();
        LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            let policy_changed = ensure_policy(&mut l, dir, reload_policy);
            if capable.is_empty() || on.is_empty() {
                l.viewers.clear();
                return;
            }
            l.viewers.retain(|p, _| capable.contains(p));
            l.suicide_last_ms.retain(|pc, _| on.iter().any(|p| p.pc == *pc));

            poll_deaths(&mut l, gm, capable, now);
            super::tames::tick(gm, capable, now);
            super::heat::tick(gm, capable, now);

            if !policy_changed && l.last_stream.is_some_and(|t| now.duration_since(t) < STREAM_INTERVAL) {
                return;
            }
            l.last_stream = Some(now);
            let all = collect_snapshots(on);
            for &p in capable {
                push_players_to(&mut l, p, &all, policy_changed, now);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(steam64: u64, player_id: i64, tribe_id: i32) -> Identity {
        Identity { steam64, player_id, tribe_id }
    }

    fn snap(steam64: u64, tribe_id: i32, name: &str, pos: [f32; 3], yaw: f32, flags: u8) -> PlayerSnapshot {
        PlayerSnapshot {
            id: id(steam64, (steam64 % 10_000) as i64, tribe_id),
            name: name.into(),
            pos,
            yaw,
            hp_pct: 95,
            flags,
        }
    }

    #[test]
    fn policy_defaults_to_all_and_respects_live_settings_and_override() {
        let def = MapPolicy::from_sources(None, None);
        assert_eq!(def.players_visible, PlayersVisible::All);
        assert_eq!(def.bed_remote_wake, BedRemoteWake::Off);

        let from_kv = MapPolicy::from_sources(
            Some("map_players_visible=tribe\nbed_remote_wake=true\n"),
            None,
        );
        assert_eq!(from_kv.players_visible, PlayersVisible::Tribe);
        assert_eq!(from_kv.bed_remote_wake, BedRemoteWake::Teleport);

        // map-policy.txt overrides live-settings.kv.
        let overridden = MapPolicy::from_sources(
            Some("map_players_visible=all\nbed_remote_wake=true\n"),
            Some("# per-map override\nplayers=off\nbed_remote_wake=off\n"),
        );
        assert_eq!(overridden.players_visible, PlayersVisible::Off);
        assert_eq!(overridden.bed_remote_wake, BedRemoteWake::Off);
    }

    #[test]
    fn visibility_policy_filters_off_tribe_and_all_correctly() {
        let jon = id(76561198000000001, 101, 100_001);
        let ally = id(76561198000000002, 102, 100_001);
        let other = id(76561198000000003, 103, 200_002);
        let wild_team = id(76561198000000004, 104, 0);

        // Off: hides everyone else from mapplayers, still allows self-inspect.
        assert!(!can_see_other(PlayersVisible::Off, jon, ally));
        assert!(!can_see_other(PlayersVisible::Off, jon, other));
        assert!(!can_inspect(PlayersVisible::Off, jon, ally));
        assert!(can_inspect(PlayersVisible::Off, jon, jon));

        // Tribe: shows same valid tribe only, rejects wild/zero teams and other tribes.
        assert!(can_see_other(PlayersVisible::Tribe, jon, ally));
        assert!(!can_see_other(PlayersVisible::Tribe, jon, other));
        assert!(!can_see_other(PlayersVisible::Tribe, wild_team, id(76561198000000005, 105, 0)));
        assert!(!can_see_other(PlayersVisible::Tribe, jon, jon));
        assert!(can_inspect(PlayersVisible::Tribe, jon, ally));
        assert!(!can_inspect(PlayersVisible::Tribe, jon, other));

        // All: shows every other connected player on PvE cluster.
        assert!(can_see_other(PlayersVisible::All, jon, ally));
        assert!(can_see_other(PlayersVisible::All, jon, other));
        assert!(!can_see_other(PlayersVisible::All, jon, jon));
        assert!(can_inspect(PlayersVisible::All, jon, other));
    }

    #[test]
    fn suicide_resolution_never_kills_ridden_dino_and_enforces_cooldown() {
        let survivor = 0x1000_2000usize;
        let dino = 0x9000_8000usize;

        // Normal on-foot survivor -> kills survivor.
        assert_eq!(
            decide_suicide(PawnResolution::Survivor { ptr: survivor, is_dead: false }, 10_000, None),
            Ok(survivor)
        );
        // Already dead -> rejected.
        assert_eq!(
            decide_suicide(PawnResolution::Survivor { ptr: survivor, is_dead: true }, 10_000, None),
            Err(SuicideReject::AlreadyDead)
        );
        // Riding a dino with resolved rider -> kills rider survivor, NEVER the dino!
        assert_eq!(
            decide_suicide(
                PawnResolution::Mount { mount_ptr: dino, rider: Some((survivor, false)) },
                10_000,
                None
            ),
            Ok(survivor)
        );
        // Riding a dino where rider cannot be resolved -> rejected, NEVER kills the dino!
        assert_eq!(
            decide_suicide(PawnResolution::Mount { mount_ptr: dino, rider: None }, 10_000, None),
            Err(SuicideReject::NoSurvivor)
        );
        // Defensive: even if rider pointer somehow aliases mount_ptr -> rejected!
        assert_eq!(
            decide_suicide(
                PawnResolution::Mount { mount_ptr: dino, rider: Some((dino, false)) },
                10_000,
                None
            ),
            Err(SuicideReject::NoSurvivor)
        );
        // Cooldown enforced for 5 seconds.
        assert_eq!(
            decide_suicide(PawnResolution::Survivor { ptr: survivor, is_dead: false }, 12_500, Some(10_000)),
            Err(SuicideReject::Cooldown(2_500))
        );
        assert_eq!(
            decide_suicide(PawnResolution::Survivor { ptr: survivor, is_dead: false }, 15_000, Some(10_000)),
            Ok(survivor)
        );
    }

    #[test]
    fn admin_teleport_is_strictly_fail_closed_and_computes_safe_offset() {
        let admin = id(76561198000000001, 1, 100_001);
        let target = id(76561198000000002, 2, 100_001);

        // Non-admin (false or None) MUST always be rejected.
        assert_eq!(
            authorize_admin_tp(Some(false), admin, Some(target), true, Some([1000.0, 2000.0, 300.0]), 0.0, 0.0),
            Err(AdminTpError::NotAdmin)
        );
        assert_eq!(
            authorize_admin_tp(None, admin, Some(target), true, Some([1000.0, 2000.0, 300.0]), 0.0, 0.0),
            Err(AdminTpError::NotAdmin)
        );
        // Self-target and dead target rejected even for admins.
        assert_eq!(
            authorize_admin_tp(Some(true), admin, Some(admin), true, Some([0.0; 3]), 0.0, 0.0),
            Err(AdminTpError::SelfTarget)
        );
        assert_eq!(
            authorize_admin_tp(Some(true), admin, Some(target), false, Some([0.0; 3]), 0.0, 0.0),
            Err(AdminTpError::TargetNotAlive)
        );
        assert_eq!(
            authorize_admin_tp(Some(true), admin, None, true, Some([0.0; 3]), 0.0, 0.0),
            Err(AdminTpError::TargetNotFound)
        );

        // Valid admin TP computes +150 forward, +60 up offset.
        let plan = authorize_admin_tp(
            Some(true),
            admin,
            Some(target),
            true,
            Some([1000.0, 2000.0, 300.0]),
            90.0,
            0.0,
        )
        .unwrap();
        assert!((plan.dest[0] - 1000.0).abs() < 1e-3);
        assert!((plan.dest[1] - 2150.0).abs() < 1e-3);
        assert!((plan.dest[2] - 360.0).abs() < 1e-3);
    }

    #[test]
    fn encodes_and_chunks_mapplayers_and_parses_social_commands() {
        assert_eq!(parse_social_command("arkmods suicide"), Some(SocialCmd::Suicide));
        assert_eq!(parse_social_command("arkmods players_req"), Some(SocialCmd::PlayersReq));
        assert_eq!(parse_social_command("arkmods death_wp_clear"), Some(SocialCmd::DeathWpClear { id: None }));
        assert_eq!(
            parse_social_command("arkmods maptp 76561198000000042"),
            Some(SocialCmd::AdminTp { target_id: 76561198000000042 })
        );
        assert_eq!(
            parse_social_command("arkmods admintp 76561198000000042"),
            Some(SocialCmd::AdminTp { target_id: 76561198000000042 })
        );
        assert_eq!(
            parse_social_command("arkmods adminbring 12345"),
            Some(SocialCmd::AdminBring { target_id: 12345 })
        );
        assert!(parse_social_command("arkmods maptp 0").is_none());
        assert!(parse_social_command("arkmods maptp notanumber").is_none());
        assert!(parse_social_command("arkmods suicide extra").is_none());

        // Empty list sends a clearing frame.
        assert_eq!(encode_mapplayers_chunks(&[], MAX_WIRE_LEN), vec!["mapplayers 1/1 "]);

        // Movement delta throttling ignores jitter <= 15 uu, triggers above 15 uu or flag change.
        let a = snap(1, 100_001, "Jon", [100.0, 200.0, 300.0], 45.0, FLAG_ALIVE);
        let b_still = snap(1, 100_001, "Jon", [105.0, 205.0, 300.0], 46.0, FLAG_ALIVE);
        let b_moved = snap(1, 100_001, "Jon", [130.0, 200.0, 300.0], 45.0, FLAG_ALIVE);
        let b_mounted = snap(1, 100_001, "Jon", [100.0, 200.0, 300.0], 45.0, FLAG_ALIVE | FLAG_RIDING);
        assert!(!player_moved_or_changed(&a, &b_still));
        assert!(player_moved_or_changed(&a, &b_moved));
        assert!(player_moved_or_changed(&a, &b_mounted));

        // Chunking splits large player rosters cleanly under max_len.
        let many: Vec<PlayerSnapshot> = (1..=20)
            .map(|i| snap(76561198000000000 + i, 100_001, &format!("Survivor_{i}|\"bad"), [i as f32 * 100.0, 0.0, 0.0], 0.0, FLAG_ALIVE))
            .collect();
        let chunks = encode_mapplayers_chunks(&many, 300);
        assert!(chunks.len() >= 3);
        for (idx, c) in chunks.iter().enumerate() {
            assert!(c.len() <= 300, "chunk {idx} too long: {}", c.len());
            assert!(c.starts_with(&format!("mapplayers {}/{} ", idx + 1, chunks.len())));
            assert!(!c.contains('"'));
        }

        // Round-trip through the shared client reassembler in `ark_contracts::map_social`.
        let mut asm = ark_contracts::map_social::MapPlayersAssembler::default();
        let mut merged = None;
        for c in &chunks {
            merged = asm.push(c.strip_prefix("mapplayers ").unwrap());
        }
        let decoded = merged.expect("all chunks reassembled");
        assert_eq!(decoded.len(), many.len());
        assert_eq!(decoded[0].steam64, many[0].id.steam64);
        assert_eq!(decoded[0].player_id, many[0].id.player_id);
        assert_eq!(decoded[0].tribe_id, many[0].id.tribe_id);
        assert_eq!(decoded[0].pos, many[0].pos);
        assert_eq!(decoded[0].flags, FLAG_ALIVE);
        assert_eq!(decoded[0].name, "Survivor_1bad");

        // Round-trip `mapmeta` through shared contract (admin automatically gets keep-inventory bed teleport).
        let meta_wire = encode_mapmeta(
            MapPolicy {
                players_visible: PlayersVisible::All,
                bed_remote_wake: BedRemoteWake::Off,
            },
            true,
        );
        let parsed_meta = ark_contracts::map_social::decode_mapmeta(&meta_wire).unwrap();
        assert_eq!(parsed_meta.players_visible, PlayersVisible::All);
        assert!(parsed_meta.is_admin);
        assert!(parsed_meta.bed_remote_wake);

        // Non-admin with BedRemoteWake::Off keeps bed_remote_wake=false.
        let non_admin_wire = encode_mapmeta(
            MapPolicy {
                players_visible: PlayersVisible::All,
                bed_remote_wake: BedRemoteWake::Off,
            },
            false,
        );
        let parsed_non_admin = ark_contracts::map_social::decode_mapmeta(&non_admin_wire).unwrap();
        assert!(!parsed_non_admin.is_admin && !parsed_non_admin.bed_remote_wake);
    }

    #[test]
    fn parses_and_authorizes_admin_maptp_xy_and_death_wp_clear_with_id() {
        assert!(is_social_command("arkmods maptp_xy 12500 -43000"));
        assert!(is_social_command("arkmods death_wp_clear 1"));
        assert_eq!(
            parse_social_command("arkmods maptp_xy 12500 -43000"),
            Some(SocialCmd::AdminTpXY { x: 12500.0, y: -43000.0 })
        );
        assert_eq!(parse_social_command("arkmods death_wp_clear 42"), Some(SocialCmd::DeathWpClear { id: Some(42) }));
        assert!(parse_social_command("arkmods maptp_xy 12500").is_none());
        assert!(parse_social_command("arkmods maptp_xy 1 2 3").is_none());
        assert!(parse_social_command("arkmods maptp_xy NaN 0").is_none());
        assert!(is_social_command("arkmods tamesummon 4294967297"));
        assert_eq!(parse_social_command("arkmods tamesummon 4294967297"), Some(SocialCmd::TameSummon { id: 4_294_967_297 }));
        assert!(parse_social_command("arkmods tamesummon 0").is_none());
        assert!(parse_social_command("arkmods tamesummon 1 2").is_none());
        assert!(is_social_command("arkmods phonestate"));
        assert_eq!(parse_social_command("arkmods phonestate"), Some(SocialCmd::PhoneState));
        assert!(is_social_command("arkmods phonesummon 4294967297"));
        assert_eq!(parse_social_command("arkmods phonesummon 4294967297"), Some(SocialCmd::PhoneSummon { id: 4_294_967_297 }));
        assert!(parse_social_command("arkmods phonesummon 0").is_none());

        // Fail-closed: non-admin rejected.
        assert_eq!(
            authorize_admin_tp_xy(Some(false), true, 100.0, 200.0, Some(500.0), 0.0, 0.0, 0.0),
            Err(AdminTpError::NotAdmin)
        );
        assert_eq!(
            authorize_admin_tp_xy(None, true, 100.0, 200.0, Some(500.0), 0.0, 0.0, 0.0),
            Err(AdminTpError::NotAdmin)
        );
        assert_eq!(
            authorize_admin_tp_xy(Some(true), false, 100.0, 200.0, Some(500.0), 0.0, 0.0, 0.0),
            Err(AdminTpError::SenderNotAlive)
        );

        // Traced ground Z adds +120 uu (+ extra_z for mounts).
        let traced = authorize_admin_tp_xy(Some(true), true, 12500.0, -43000.0, Some(800.0), 100.0, 160.0, 45.0).unwrap();
        assert_eq!(traced.dest, [12500.0, -43000.0, 1080.0]);
        assert_eq!(traced.yaw, 45.0);

        // Fallback when ground trace misses: +250 uu above max(0, player Z).
        let fb = authorize_admin_tp_xy(Some(true), true, 1000.0, 2000.0, None, -500.0, 0.0, 90.0).unwrap();
        assert_eq!(fb.dest, [1000.0, 2000.0, 250.0]);

        // Allied tribe visibility under PlayersVisible::Tribe.
        let jon = id(1, 1, 100_001);
        let ally_tribe = id(2, 2, 200_002);
        assert!(!can_see_other_or_ally(PlayersVisible::Tribe, jon, ally_tribe, false));
        assert!(can_see_other_or_ally(PlayersVisible::Tribe, jon, ally_tribe, true));
        assert!(!can_see_other_or_ally(PlayersVisible::Off, jon, ally_tribe, true));
    }

    #[test]
    fn multi_death_bag_tracker_preserves_all_bags_handles_loot_dismiss_and_rejoin() {
        let mut bags = PlayerDeathBags::default();
        let mut next_id = 1u32;
        let now = 1_700_000_000u64;

        // 3 simultaneous live bags all get unique IDs.
        let b1 = LiveBagSample { bag_key: 0x101, loc: [1000.0, 2000.0, 100.0], expires_unix_s: now + 1800 };
        let b2 = LiveBagSample { bag_key: 0x202, loc: [5000.0, -3000.0, 200.0], expires_unix_s: now + 1500 };
        let b3 = LiveBagSample { bag_key: 0x303, loc: [-8000.0, 4000.0, 300.0], expires_unix_s: now + 900 };
        let (added, cleared) = bags.sync_live_bags(&[b1, b2, b3], &mut next_id);
        assert_eq!(added.len(), 3);
        assert!(cleared.is_empty());
        assert_eq!(bags.active_entries().len(), 3);

        // Bag #2 gets looted -> ONLY bag #2 is cleared; bags #1 and #3 remain live!
        let (added2, cleared2) = bags.sync_live_bags(&[b1, b3], &mut next_id);
        assert!(added2.is_empty());
        assert_eq!(cleared2, vec![2]);
        let active = bags.active_entries();
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].wp_id, 1);
        assert_eq!(active[1].wp_id, 3);

        // Player manually dismisses bag #1 -> tombstoned so re-sync on reconnect won't resurrect it!
        assert_eq!(bags.dismiss(Some(1)), vec![1]);
        let (added3, cleared3) = bags.sync_live_bags(&[b1, b3], &mut next_id);
        assert!(added3.is_empty());
        assert!(cleared3.is_empty());
        assert_eq!(bags.active_entries().len(), 1);
        assert_eq!(bags.active_entries()[0].wp_id, 3);

        // Bagless placeholder upgrades cleanly when its container spawns nearby.
        let ph = bags.record_bagless_death([9000.0, 9000.0, 50.0], now + 1800, &mut next_id).unwrap();
        assert_eq!(ph.bag_key, 0);
        let b4 = LiveBagSample { bag_key: 0x404, loc: [9150.0, 9020.0, 50.0], expires_unix_s: now + 1795 };
        let (upgraded, _) = bags.sync_live_bags(&[b1, b3, b4], &mut next_id);
        assert_eq!(upgraded.len(), 1);
        assert_eq!(upgraded[0].wp_id, ph.wp_id);
        assert_eq!(upgraded[0].bag_key, 0x404);

        // Accurate decay expiration from NetworkTime + DeathCacheCreationTime + DecayDestructionPeriod.
        let exp = compute_bag_expires_unix_s(now, Some(10_500.0), Some(10_000.0), Some(1_800.0));
        assert_eq!(exp, now + 1_300);
        // Fallback when timestamps are unavailable.
        assert_eq!(compute_bag_expires_unix_s(now, None, None, None), now + DEATH_BAG_LIFESPAN_S);
    }
}

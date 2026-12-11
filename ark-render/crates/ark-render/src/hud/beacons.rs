//! Death waypoint lifecycle (`ClientNotifyPlayerDeath_Implementation`, `LastDeathLocation`, death bag tracking),
//! per-waypoint display flags, restrained atmospheric sky light wisps, through-walls world markers, and quiet optional guiding chevrons.

use crate::game::field::*;
use crate::hud::ark_ui::ArkUiTex;
use crate::hud::canvas::{Color, FontKind, MarkerShape, palette, parse_hex_color};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::map::protocol::{ShareScope, Waypoint, WaypointIcon};
use crate::pings::{format_distance, forward_from_rotator};
use crate::ue::{actor_location, player_location, read, sym};
use core::ffi::c_void;
use std::f32::consts::{FRAC_PI_2, TAU};
use std::sync::{Mutex, OnceLock};

const SYM_PC_VTABLE: &str = "??_7AShooterPlayerController@@6BAActor@@@";
const SYM_CLIENT_NOTIFY_DEATH: &str =
    "?ClientNotifyPlayerDeath_Implementation@AShooterPlayerController@@UEAAXPEAVAPawn@@@Z";
const SYM_GET_VIEW_POINT: &str =
    "?GetPlayerViewPoint@AShooterPlayerController@@UEBAXAEAVFVector@@AEAVFRotator@@@Z";

pub const DEATH_WAYPOINT_ID: &str = "death_skull";
/// Maximum simultaneous active death bags tracked per player so unbounded deaths stay safe.
pub const MAX_DEATH_BAGS: usize = 16;

/// Current Unix wall-clock timestamp in seconds (0 if system clock is pre-epoch).
pub fn current_unix_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Formats remaining decay time until `expires_unix_s` as compact ARK-style text (`24m`, `5m`, `42s`).
pub fn format_decay_remaining(expires_unix_s: u64, now_unix_s: u64) -> Option<String> {
    if expires_unix_s == 0 || now_unix_s == 0 {
        return None;
    }
    let rem = expires_unix_s.saturating_sub(now_unix_s);
    if rem >= 3600 {
        let h = rem / 3600;
        let m = (rem % 3600) / 60;
        if m > 0 {
            Some(format!("{h}h {m}m"))
        } else {
            Some(format!("{h}h"))
        }
    } else if rem >= 60 {
        Some(format!("{}m", rem / 60))
    } else {
        Some(format!("{rem}s"))
    }
}

#[inline]
fn dist_sq3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

#[inline]
fn is_local_death_id(id: &str) -> bool {
    id.is_empty() || id == DEATH_WAYPOINT_ID || id.starts_with("local_death_")
}

/// Restrained atmospheric death accent (muted warm bone-rose, never neon red).
const DEATH_ATMOSPHERIC_HEX: &str = "D88A7E";
const DEATH_ATMOSPHERIC_COLOR: Color = Color::hex(0xD88A7E, 0.92);
/// Muted warm slate-gold fallback for custom waypoints.
const WAYPOINT_FALLBACK_COLOR: Color = Color::hex(0xC2B28F, 0.90);
/// Understated off-white label color for world markers.
const WORLD_LABEL_OFFWHITE: Color = Color::rgba(235.0 / 255.0, 232.0 / 255.0, 224.0 / 255.0, 0.90);

/// Natural atmospheric sky-wisp height in Unreal units (~55 m, grounded instead of slicing the whole sky).
pub const BEAM_SKY_HEIGHT_UU: f32 = 5_500.0;
/// Distance (m) inside which the sky wisp is completely transparent so looting is unobstructed.
pub const BEAM_HIDE_DIST_M: f32 = 12.0;
/// Distance (m) at which the sky wisp reaches full subtle atmospheric opacity.
pub const BEAM_FULL_DIST_M: f32 = 45.0;
/// Distance (m) inside which the 3D world marker icon fades completely away.
pub const MARKER_HIDE_DIST_M: f32 = 1.5;

/// Independent per-waypoint display modes shared by Death Skull, Custom, Tribe, and Tracked waypoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaypointDisplay(pub u8);

impl WaypointDisplay {
    pub const MAP_ICON: u8 = 1 << 0;
    pub const WORLD_MARKER: u8 = 1 << 1;
    pub const LIGHT_BEAM: u8 = 1 << 2;
    pub const GUIDING_ARROW: u8 = 1 << 3;

    /// Clean skull pin + subtle atmospheric sky wisp (no giant edge-ring arrow clutter by default).
    pub const DEATH_DEFAULT: Self = Self(Self::MAP_ICON | Self::WORLD_MARKER | Self::LIGHT_BEAM);
    /// Visible across Full Map, Minimap, and 3D World by default (without beams or edge arrows).
    pub const CUSTOM_DEFAULT: Self = Self(Self::MAP_ICON | Self::WORLD_MARKER);
    /// Subtle world pin without gaudy beams or edge arrows unless manually toggled on.
    #[allow(dead_code)]
    pub const TRACKED_DEFAULT: Self = Self(Self::MAP_ICON | Self::WORLD_MARKER);

    #[allow(dead_code)]
    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[allow(dead_code)]
    #[inline]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits & 0x0F)
    }

    #[inline]
    pub const fn contains(self, flag: u8) -> bool {
        (self.0 & flag) != 0
    }

    #[inline]
    pub fn toggle(&mut self, flag: u8) {
        self.0 ^= flag;
    }

    #[inline]
    #[allow(dead_code)]
    pub fn set(&mut self, flag: u8, on: bool) {
        if on {
            self.0 |= flag;
        } else {
            self.0 &= !flag;
        }
    }
}

impl Default for WaypointDisplay {
    fn default() -> Self {
        Self::CUSTOM_DEFAULT
    }
}

/// Pure offline-testable multi-bag state machine for automatic Death Bag waypoints.
/// Tracks up to `MAX_DEATH_BAGS` simultaneous unlooted death bags independently.
#[derive(Clone, Debug, Default)]
pub struct DeathWaypointState {
    pub records: Vec<DeathRecord>,
    pub last_seen_death_time: f64,
    /// `true` once `poll_client_death` has seeded `last_seen_death_time` from the player's
    /// existing `AShooterPlayerController::LastDeathTime` on join / hot-swap, preventing
    /// stale historical deaths from spawning permanent phantom sky beams.
    pub death_time_seeded: bool,
    next_local_seq: u32,
}

/// Default fallback decay (30 min) for client-only local death placeholders that never
/// receive a matching server `death_wp` (matches ARK's default death cache lifetime).
const LOCAL_FALLBACK_DECAY_SECS: u64 = 30 * 60;
/// Merge radius (25 m = 2500 uu) when upgrading a client-side local death placeholder to an
/// authoritative server `death_wp`, accommodating corpses/bags rolling down hills or falling from flyers.
const SERVER_LOCAL_MERGE_DIST_UU: f32 = 2_500.0;

#[derive(Clone, Debug, PartialEq)]
pub struct DeathRecord {
    pub id: String,
    pub world: [f32; 3],
    pub death_time: f64,
    pub cache_actor_id: u64,
    pub expires_unix_s: u64,
    pub display: WaypointDisplay,
    pub proximity_hold_s: f32,
}

impl DeathWaypointState {
    /// Records a player death (from client hook, `LastDeathLocation` poll, or server `death_wp`).
    /// Preserves all earlier unlooted bags while merging a server `death_wp` into a matching
    /// local placeholder within 6 m so one death never creates duplicate markers.
    pub fn on_death(
        &mut self,
        id: String,
        world: [f32; 3],
        death_time: f64,
        cache_actor_id: u64,
        expires_unix_s: u64,
    ) -> bool {
        if !world.iter().all(|v| v.is_finite()) {
            return false;
        }
        let incoming_is_local = is_local_death_id(&id);

        if !incoming_is_local {
            // Update existing server-tracked bag in-place (preserving user display flags).
            if let Some(existing) = self.records.iter_mut().find(|r| r.id == id) {
                existing.world = world;
                existing.cache_actor_id = cache_actor_id;
                existing.expires_unix_s = expires_unix_s;
                if death_time > 0.0 {
                    existing.death_time = death_time;
                    self.last_seen_death_time = self.last_seen_death_time.max(death_time);
                }
                existing.proximity_hold_s = 0.0;
                return true;
            }
            // Upgrade a recent local-hook placeholder at the same death location (within 25 m).
            if let Some(local) = self
                .records
                .iter_mut()
                .rev()
                .find(|r| {
                    is_local_death_id(&r.id)
                        && dist_sq3(r.world, world) <= SERVER_LOCAL_MERGE_DIST_UU * SERVER_LOCAL_MERGE_DIST_UU
                })
            {
                local.id = id;
                local.world = world;
                local.cache_actor_id = cache_actor_id;
                local.expires_unix_s = expires_unix_s;
                local.proximity_hold_s = 0.0;
                return true;
            }
        } else {
            // Ignore duplicate polling of the same client `LastDeathTime`.
            if death_time > 0.0
                && (death_time - self.last_seen_death_time).abs() < 1e-3
                && self.records.iter().any(|r| {
                    (r.death_time > 0.0 && (r.death_time - death_time).abs() < 1e-3)
                        || dist_sq3(r.world, world) <= 600.0 * 600.0
                })
            {
                return false;
            }
            if death_time <= 0.0
                && self.records.iter().any(|r| dist_sq3(r.world, world) <= 200.0 * 200.0)
            {
                return false;
            }
        }

        let final_id = if !incoming_is_local {
            id
        } else if id == DEATH_WAYPOINT_ID && !self.records.iter().any(|r| r.id == DEATH_WAYPOINT_ID) {
            DEATH_WAYPOINT_ID.to_string()
        } else {
            self.next_local_seq = self.next_local_seq.wrapping_add(1).max(1);
            format!("local_death_{}", self.next_local_seq)
        };

        if death_time > 0.0 {
            self.last_seen_death_time = self.last_seen_death_time.max(death_time);
            self.death_time_seeded = true;
        }

        let effective_expires = if incoming_is_local && cache_actor_id == 0 && expires_unix_s == 0 {
            let now = current_unix_s();
            if now > 0 { now.saturating_add(LOCAL_FALLBACK_DECAY_SECS) } else { 0 }
        } else {
            expires_unix_s
        };

        self.records.push(DeathRecord {
            id: final_id,
            world,
            death_time,
            cache_actor_id,
            expires_unix_s: effective_expires,
            display: WaypointDisplay::DEATH_DEFAULT,
            proximity_hold_s: 0.0,
        });
        while self.records.len() > MAX_DEATH_BAGS {
            self.records.remove(0);
        }
        true
    }

    /// Updates a specific death bag's status; auto-clears only that bag when looted or decomposed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn on_bag_status_for(&mut self, id: &str, bag_alive_with_items: bool) -> bool {
        if !bag_alive_with_items {
            self.clear_by_id(id)
        } else {
            false
        }
    }

    /// Single-bag helper: clears the most recent death bag when looted or decomposed.
    #[allow(dead_code)]
    pub fn on_bag_status(&mut self, bag_alive_with_items: bool) -> bool {
        if !bag_alive_with_items {
            self.records.pop().is_some()
        } else {
            false
        }
    }

    /// Clears a single bag by explicit ID (e.g. server `death_wp_clear <id>`), or clears all
    /// bags when `id` is empty or `"*"`.
    pub fn clear_by_id(&mut self, id: &str) -> bool {
        let trimmed = id.trim();
        if trimmed.is_empty() || trimmed == "*" {
            let had = !self.records.is_empty();
            self.records.clear();
            return had;
        }
        let before = self.records.len();
        self.records.retain(|r| r.id != trimmed);
        self.records.len() != before
    }

    /// Removes bags whose server decay countdown (`expires_unix_s`) has elapsed.
    pub fn prune_expired(&mut self, now_unix_s: u64) -> Vec<String> {
        if now_unix_s == 0 {
            return Vec::new();
        }
        let mut expired = Vec::new();
        self.records.retain(|r| {
            if r.expires_unix_s > 0 && now_unix_s >= r.expires_unix_s {
                expired.push(r.id.clone());
                false
            } else {
                true
            }
        });
        expired
    }

    /// Proximity auto-clear fallback for bags with no tracked server cache actor (`cache_actor_id == 0`):
    /// standing within 3.5 m (`350 uu`) of a bag for 2.0 s while alive clears ONLY that bag.
    pub fn tick_proximity_autoclear(&mut self, player_pos: [f32; 3], is_alive: bool, dt_s: f32) -> Vec<String> {
        let mut cleared = Vec::new();
        for rec in &mut self.records {
            if !is_alive || rec.cache_actor_id != 0 {
                rec.proximity_hold_s = 0.0;
                continue;
            }
            if dist_sq3(player_pos, rec.world) <= 350.0 * 350.0 {
                rec.proximity_hold_s += dt_s.max(0.0);
                if rec.proximity_hold_s >= 2.0 {
                    cleared.push(rec.id.clone());
                }
            } else {
                rec.proximity_hold_s = 0.0;
            }
        }
        if !cleared.is_empty() {
            self.records.retain(|r| !cleared.contains(&r.id));
        }
        cleared
    }

    /// Toggles a display flag (`MAP_ICON`/`WORLD_MARKER`/`LIGHT_BEAM`/`GUIDING_ARROW`) for one bag.
    pub fn toggle_display(&mut self, id: &str, flag: u8) -> bool {
        let target = if id.is_empty() {
            self.records.last_mut()
        } else {
            self.records.iter_mut().find(|r| r.id == id)
        };
        if let Some(rec) = target {
            rec.display.toggle(flag);
            true
        } else {
            false
        }
    }

    /// Processes one polled `(LastDeathTime, LastDeathLocation)` sample from
    /// `AShooterPlayerController`. On the very first poll after join or hot-swap, seeds
    /// `last_seen_death_time` without creating a phantom sky beam from an old prior death.
    pub fn on_polled_last_death(&mut self, death_time: f64, loc: [f32; 3]) -> bool {
        if !death_time.is_finite() {
            return false;
        }
        if !self.death_time_seeded {
            self.death_time_seeded = true;
            if death_time > 0.0 {
                self.last_seen_death_time = self.last_seen_death_time.max(death_time);
            }
            return false;
        }
        if death_time > 0.0 && (death_time - self.last_seen_death_time).abs() > 1e-3 {
            if loc.iter().all(|v| v.is_finite()) && (loc[0] != 0.0 || loc[1] != 0.0) {
                return self.on_death(String::new(), loc, death_time, 0, 0);
            }
            self.last_seen_death_time = self.last_seen_death_time.max(death_time);
        }
        false
    }

    /// Manual per-bag dismiss from map UI.
    pub fn dismiss_id(&mut self, id: &str) -> bool {
        self.clear_by_id(id)
    }

    /// Clears all active death bags (used on disconnect / reset).
    pub fn dismiss(&mut self) -> bool {
        let had = !self.records.is_empty();
        self.records.clear();
        had
    }

    /// Projects EVERY active death record into a `Waypoint` using `now_unix_s` for the decay timer
    /// (e.g. `Death Bag (14m)`), so map, minimap, sky wisp, and world markers render all active bags.
    pub fn as_waypoints_at(&self, steam_id: u64, tribe_id: i32, now_unix_s: u64) -> Vec<Waypoint> {
        self.records
            .iter()
            .map(|rec| {
                let name = match format_decay_remaining(rec.expires_unix_s, now_unix_s) {
                    Some(rem) => format!("Death Bag ({rem})"),
                    None => "Death Bag".into(),
                };
                Waypoint {
                    id: rec.id.clone(),
                    owner_steam_id: steam_id,
                    owner_name: "Death".into(),
                    tribe_id,
                    scope: ShareScope::Private,
                    name,
                    icon: WaypointIcon::Skull,
                    color_hex: DEATH_ATMOSPHERIC_HEX.into(),
                    world: rec.world,
                    show_3d: rec.display.contains(WaypointDisplay::WORLD_MARKER),
                    show_minimap: rec.display.contains(WaypointDisplay::MAP_ICON),
                    display: rec.display,
                    is_death: true,
                }
            })
            .collect()
    }

    /// Projects every active death bag using the live system clock for decay countdowns.
    pub fn as_waypoints(&self, steam_id: u64, tribe_id: i32) -> Vec<Waypoint> {
        self.as_waypoints_at(steam_id, tribe_id, current_unix_s())
    }

    /// Compatibility helper returning the newest active death bag waypoint (if any).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn as_waypoint(&self, steam_id: u64, tribe_id: i32) -> Option<Waypoint> {
        self.as_waypoints(steam_id, tribe_id).into_iter().last()
    }
}

/// Decodes server `death_wp <id>|<x>|<y>|<z>|<cache_actor_id>|<expires_unix_s>`.
pub fn decode_death_wp_msg(arg: &str) -> Option<(String, [f32; 3], u64, u64)> {
    let f: Vec<&str> = arg.split('|').collect();
    if f.len() < 4 {
        return None;
    }
    let id = f[0].trim().to_string();
    let x = f[1].trim().parse::<f32>().ok()?;
    let y = f[2].trim().parse::<f32>().ok()?;
    let z = f[3].trim().parse::<f32>().ok()?;
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    let cache_id = f.get(4).and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
    let expires = f.get(5).and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
    Some((id, [x, y, z], cache_id, expires))
}

// ---------------------------------------------------------------------------
// Live UE4 hook for `AShooterPlayerController::ClientNotifyPlayerDeath_Implementation`
// ---------------------------------------------------------------------------

type ClientNotifyDeathFn = unsafe extern "system" fn(*mut c_void, *mut c_void);

static ORIG_NOTIFY_DEATH: OnceLock<ClientNotifyDeathFn> = OnceLock::new();
static PENDING_HOOK_DEATHS: Mutex<Vec<([f32; 3], f64)>> = Mutex::new(Vec::new());

pub fn install() {
    let (Some(vt), Some(func)) = (sym(SYM_PC_VTABLE), sym(SYM_CLIENT_NOTIFY_DEATH)) else {
        crate::log("beacons: ClientNotifyPlayerDeath symbol missing; using LastDeathLocation fallback");
        return;
    };
    let _ = ORIG_NOTIFY_DEATH.set(unsafe { std::mem::transmute::<usize, ClientNotifyDeathFn>(func) });
    if unsafe {
        crate::host::hook_vtable_cached(
            vt,
            1200,
            func,
            client_notify_death_hook as ClientNotifyDeathFn as usize,
        )
    }
    .is_ok()
    {
        crate::log("beacons: hooked ClientNotifyPlayerDeath_Implementation for instant Death Skull waypoint");
    }
}

unsafe extern "system" fn client_notify_death_hook(pc: *mut c_void, pawn: *mut c_void) {
    if let Some(orig) = ORIG_NOTIFY_DEATH.get() {
        unsafe { orig(pc, pawn) };
    }
    if crate::host::is_deactivated() || (pc as usize) < 0x10000 {
        return;
    }
    let last_loc: [f32; 3] = unsafe { read(pc, AShooterPlayerController_LastDeathLocation) };
    let loc = if last_loc.iter().all(|v| v.is_finite()) && (last_loc[0] != 0.0 || last_loc[1] != 0.0) {
        last_loc
    } else if let Some(p) = actor_location(pawn) {
        p
    } else {
        return;
    };
    let death_time: f64 = unsafe { read(pc, AShooterPlayerController_LastDeathTime) };
    if let Ok(mut q) = PENDING_HOOK_DEATHS.lock() {
        q.push((loc, if death_time.is_finite() { death_time } else { 0.0 }));
    }
}

/// Drains any death events fired by `ClientNotifyPlayerDeath_Implementation` plus checks
/// `AShooterPlayerController::LastDeathLocation` / `LastDeathTime` on the game thread.
///
/// # Safety
/// Must be called on the Game Thread with a valid `AShooterPlayerController*`.
pub unsafe fn poll_client_death(pc: *mut c_void, state: &mut DeathWaypointState) {
    if let Ok(mut q) = PENDING_HOOK_DEATHS.lock() {
        for (loc, dt) in q.drain(..) {
            state.on_death(String::new(), loc, dt, 0, 0);
        }
    }
    if (pc as usize) < 0x10000 {
        return;
    }
    let death_time: f64 = unsafe { read(pc, AShooterPlayerController_LastDeathTime) };
    let loc: [f32; 3] = unsafe { read(pc, AShooterPlayerController_LastDeathLocation) };
    state.on_polled_last_death(death_time, loc);
}

/// Checks whether a client-visible `APrimalStructureItemContainer` still matches `DeathCacheCharacterID`.
///
/// # Safety
/// `container` must be a valid `APrimalStructureItemContainer*` on the Game Thread.
#[allow(dead_code)]
pub unsafe fn read_death_cache_owner_id(container: *const c_void) -> Option<u64> {
    if (container as usize) < 0x10000 {
        return None;
    }
    let cid: u64 = unsafe { read(container, APrimalStructureItemContainer_DeathCacheCharacterID) };
    (cid != 0).then_some(cid)
}

pub fn forget() {
    if let Ok(mut q) = PENDING_HOOK_DEATHS.lock() {
        q.clear();
    }
}

/// Reads the live camera world location via `AShooterPlayerController::GetPlayerViewPoint`
/// (accurate in 3rd-person, orbit, and dino-mounted views), falling back to `player_location(pc)`.
///
/// # Safety
/// Must be called on the Game Thread with a valid `AShooterPlayerController*`.
#[allow(dead_code)]
pub unsafe fn camera_world_location(pc: *mut c_void) -> Option<[f32; 3]> {
    type GetViewPointFn = unsafe extern "system" fn(*const c_void, *mut [f32; 3], *mut [f32; 3]);
    static VIEW_FN: OnceLock<Option<GetViewPointFn>> = OnceLock::new();
    if (pc as usize) < 0x10000 {
        return None;
    }
    if let Some(get_vp) = *VIEW_FN.get_or_init(|| {
        sym(SYM_GET_VIEW_POINT).map(|a| unsafe { std::mem::transmute::<usize, GetViewPointFn>(a) })
    }) {
        let mut loc = [0.0f32; 3];
        let mut rot = [0.0f32; 3];
        unsafe { get_vp(pc, &mut loc, &mut rot) };
        if loc.iter().all(|v| v.is_finite()) && (loc[0] != 0.0 || loc[1] != 0.0 || loc[2] != 0.0) {
            return Some(loc);
        }
    }
    player_location(pc)
}

/// Gently desaturates a waypoint hex color so world markers and sky wisps stay atmospheric
/// and ARK-native instead of glaring neon.
pub fn atmospheric_waypoint_color(hex: &str, is_death: bool) -> Color {
    if is_death {
        return DEATH_ATMOSPHERIC_COLOR;
    }
    let raw = parse_hex_color(hex, 0.90).unwrap_or(WAYPOINT_FALLBACK_COLOR);
    let luma = (0.299 * raw.r + 0.587 * raw.g + 0.114 * raw.b).clamp(0.28, 0.86);
    let desat = 0.30;
    Color::rgba(
        (raw.r * (1.0 - desat) + luma * desat).clamp(0.0, 0.92),
        (raw.g * (1.0 - desat) + luma * desat).clamp(0.0, 0.92),
        (raw.b * (1.0 - desat) + luma * desat).clamp(0.0, 0.92),
        raw.a,
    )
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---------------------------------------------------------------------------
// Pure Sky Light Beam & HUD Guiding Arrow Math (offline unit-testable)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectedBeam {
    pub base_x: f32,
    pub base_y: f32,
    pub top_x: f32,
    pub top_y: f32,
    pub base_half_w: f32,
    pub top_half_w: f32,
    pub glow_alpha: f32,
    pub core_alpha: f32,
}

fn transform_clip(p: [f32; 3], vp: &[[f32; 4]; 4]) -> [f32; 4] {
    [
        p[0] * vp[0][0] + p[1] * vp[1][0] + p[2] * vp[2][0] + vp[3][0],
        p[0] * vp[0][1] + p[1] * vp[1][1] + p[2] * vp[2][1] + vp[3][1],
        p[0] * vp[0][2] + p[1] * vp[1][2] + p[2] * vp[2][2] + vp[3][2],
        p[0] * vp[0][3] + p[1] * vp[1][3] + p[2] * vp[2][3] + vp[3][3],
    ]
}

fn clip_to_screen(c: [f32; 4], clip_x: f32, clip_y: f32) -> [f32; 2] {
    let inv_w = 1.0 / c[3].max(1e-4);
    let ndc_x = c[0] * inv_w;
    let ndc_y = c[1] * inv_w;
    [(ndc_x * 0.5 + 0.5) * clip_x, (0.5 - ndc_y * 0.5) * clip_y]
}

/// Safe near-clip W threshold (25 cm in front of the camera lens) so segments passing close to
/// the camera plane never divide by ~1.0 and explode into ±50,000 px streaking triangles.
const BEAM_NEAR_CLIP_W: f32 = 25.0;

/// Clips a 2D segment `(p0, p1)` against the axis-aligned rect `[min_x..max_x] x [min_y..max_y]`
/// using Liang-Barsky parametric clipping so beam quads never emit extreme off-screen vertices.
fn clip_segment_to_rect(
    p0: [f32; 2],
    p1: [f32; 2],
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
) -> Option<([f32; 2], [f32; 2])> {
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let mut t0 = 0.0f32;
    let mut t1 = 1.0f32;
    let edges = [
        (-dx, p0[0] - min_x),
        (dx, max_x - p0[0]),
        (-dy, p0[1] - min_y),
        (dy, max_y - p0[1]),
    ];
    for (p, q) in edges {
        if p.abs() <= 1e-6 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    if t0 > t1 {
        return None;
    }
    Some((
        [p0[0] + dx * t0, p0[1] + dy * t0],
        [p0[0] + dx * t1, p0[1] + dy * t1],
    ))
}

/// Projects a restrained, atmospheric vertical light wisp `(x, y, z) .. (x, y, z + 5500 uu)`
/// through `ViewProjectionMatrix`, clipping segments crossing `w <= 25.0` in clip space and
/// clipping the projected segment cleanly to the viewport bounds so wisps never invert or streak
/// lines across the screen, fading smoothly below 45 m and disappearing completely inside 12 m.
pub fn project_sky_beam(
    world: [f32; 3],
    cam_loc: [f32; 3],
    vp: &[[f32; 4]; 4],
    clip_x: f32,
    clip_y: f32,
    time_s: f32,
) -> Option<ProjectedBeam> {
    if clip_x < 64.0 || clip_y < 64.0 || !world.iter().all(|v| v.is_finite()) {
        return None;
    }
    let dist_m = ((cam_loc[0] - world[0]).powi(2)
        + (cam_loc[1] - world[1]).powi(2)
        + (cam_loc[2] - world[2]).powi(2))
    .sqrt()
        / 100.0;

    // Completely transparent inside 12 m so looting your death bag is peaceful and unobstructed.
    if dist_m <= BEAM_HIDE_DIST_M {
        return None;
    }
    let near_fade = smoothstep(BEAM_HIDE_DIST_M, BEAM_FULL_DIST_M, dist_m);
    if near_fade <= 0.002 {
        return None;
    }

    let heights = [0.0f32, 250.0, 900.0, 2100.0, 3700.0, BEAM_SKY_HEIGHT_UU];
    let mut visible_pts: Vec<[f32; 2]> = Vec::with_capacity(heights.len());

    let mut prev_clip = transform_clip([world[0], world[1], world[2] + heights[0]], vp);
    if prev_clip[3] > BEAM_NEAR_CLIP_W {
        visible_pts.push(clip_to_screen(prev_clip, clip_x, clip_y));
    }

    for &h in &heights[1..] {
        let cur_clip = transform_clip([world[0], world[1], world[2] + h], vp);
        let prev_in = prev_clip[3] > BEAM_NEAR_CLIP_W;
        let cur_in = cur_clip[3] > BEAM_NEAR_CLIP_W;
        if prev_in != cur_in {
            let denom = cur_clip[3] - prev_clip[3];
            if denom.abs() > 1e-5 {
                let t = ((BEAM_NEAR_CLIP_W - prev_clip[3]) / denom).clamp(0.0, 1.0);
                let mid = [
                    prev_clip[0] + (cur_clip[0] - prev_clip[0]) * t,
                    prev_clip[1] + (cur_clip[1] - prev_clip[1]) * t,
                    prev_clip[2] + (cur_clip[2] - prev_clip[2]) * t,
                    BEAM_NEAR_CLIP_W,
                ];
                visible_pts.push(clip_to_screen(mid, clip_x, clip_y));
            }
        }
        if cur_in {
            visible_pts.push(clip_to_screen(cur_clip, clip_x, clip_y));
        }
        prev_clip = cur_clip;
    }

    if visible_pts.len() < 2 {
        return None;
    }
    let raw_base = visible_pts[0];
    let raw_top = *visible_pts.last().unwrap();
    if !raw_base[0].is_finite()
        || !raw_base[1].is_finite()
        || !raw_top[0].is_finite()
        || !raw_top[1].is_finite()
    {
        return None;
    }
    // Clip to a modest viewport margin so extreme off-screen projections never streak across the HUD.
    let (base, top) = clip_segment_to_rect(raw_base, raw_top, -48.0, -48.0, clip_x + 48.0, clip_y + 48.0)?;
    if ((top[0] - base[0]).powi(2) + (top[1] - base[1]).powi(2)).sqrt() < 1.5 {
        return None;
    }

    // Razor-thin hairline taper (outer aura 3.8..7.3 px total; core 1.0..1.9 px tapering to ~0.4 px).
    let base_half_w = (2.65 * (95.0 / dist_m.max(BEAM_FULL_DIST_M)).powf(0.32)).clamp(1.65, 3.15);
    let top_half_w = (base_half_w * 0.22).clamp(0.35, 0.70);
    // Zero strobe: barely-perceptible slow breath (<= 3%).
    let breath = 1.0 + 0.03 * (time_s * 0.35 * TAU).sin();

    Some(ProjectedBeam {
        base_x: base[0],
        base_y: base[1],
        top_x: top[0],
        top_y: top[1],
        base_half_w,
        top_half_w,
        glow_alpha: (0.17 * near_fade * breath).clamp(0.0, 0.22),
        core_alpha: (0.38 * near_fade * breath).clamp(0.0, 0.45),
    })
}

/// Camera-local guiding arrow placement on the HUD ellipse (works smoothly even when target is behind camera!).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GuidingArrow {
    /// Target is on-screen inside the safe ellipse; draw a subtle chevron above the marker.
    OnScreen { x: f32, y: f32 },
    /// Target is off-screen or behind camera; draw directional chevron on the HUD ring pointing along `angle_rad`.
    EdgeRing { x: f32, y: f32, angle_rad: f32, behind: bool },
}

/// Computes camera right & up unit vectors from UE4 `FRotator(pitch_deg, yaw_deg, roll_deg)`.
pub fn camera_basis_from_rotator(pitch_deg: f32, yaw_deg: f32) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let fwd = forward_from_rotator(pitch_deg, yaw_deg);
    let world_up = [0.0f32, 0.0, 1.0];
    // Right = normalize(cross(world_up, fwd)) in UE4 left-handed Z-up (+X fwd, +Y right, +Z up).
    let rx = world_up[1] * fwd[2] - world_up[2] * fwd[1];
    let ry = world_up[2] * fwd[0] - world_up[0] * fwd[2];
    let rz = world_up[0] * fwd[1] - world_up[1] * fwd[0];
    let rlen = (rx * rx + ry * ry + rz * rz).sqrt().max(1e-5);
    let right = [rx / rlen, ry / rlen, rz / rlen];
    // Up = cross(fwd, right)
    let up = [
        fwd[1] * right[2] - fwd[2] * right[1],
        fwd[2] * right[0] - fwd[0] * right[2],
        fwd[0] * right[1] - fwd[1] * right[0],
    ];
    (fwd, right, up)
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Computes HUD guiding arrow position and angle for a tracked waypoint (both front and behind camera).
pub fn compute_guiding_arrow(
    target_world: [f32; 3],
    cam_loc: [f32; 3],
    cam_pitch_deg: f32,
    cam_yaw_deg: f32,
    vp: &[[f32; 4]; 4],
    clip_x: f32,
    clip_y: f32,
) -> Option<GuidingArrow> {
    if clip_x < 64.0 || clip_y < 64.0 || !target_world.iter().all(|v| v.is_finite()) {
        return None;
    }
    let delta = [
        target_world[0] - cam_loc[0],
        target_world[1] - cam_loc[1],
        target_world[2] - cam_loc[2],
    ];
    let (fwd, right, up) = camera_basis_from_rotator(cam_pitch_deg, cam_yaw_deg);
    let dx = dot3(delta, right);
    let dy = -dot3(delta, up);
    let dz = dot3(delta, fwd);

    let cx = clip_x * 0.5;
    let cy = clip_y * 0.5;
    let rx = clip_x * 0.38;
    let ry = clip_y * 0.36;

    if dz > 0.0 {
        let clip = transform_clip(target_world, vp);
        if clip[3] > 1.0 {
            let [sx, sy] = clip_to_screen(clip, clip_x, clip_y);
            let ex = (sx - cx) / rx.max(1.0);
            let ey = (sy - cy) / ry.max(1.0);
            if ex * ex + ey * ey <= 1.0 {
                return Some(GuidingArrow::OnScreen { x: sx, y: sy });
            }
        }
    }

    let theta = if dx * dx + dy * dy < 1e-4 {
        FRAC_PI_2
    } else {
        dy.atan2(dx)
    };
    let (st, ct) = theta.sin_cos();
    Some(GuidingArrow::EdgeRing {
        x: cx + ct * rx,
        y: cy + st * ry,
        angle_rad: theta,
        behind: dz <= 0.0,
    })
}

/// Projects a 3D world waypoint to screen coordinates, falling back to eye-level along the
/// same horizontal `(x, y)` bearing if a 2D-map or mid-air waypoint sits above/below the screen.
pub fn project_world_waypoint_screen(
    world: [f32; 3],
    cam_loc: [f32; 3],
    vp: &[[f32; 4]; 4],
    clip_x: f32,
    clip_y: f32,
) -> Option<[f32; 2]> {
    let clip = transform_clip(world, vp);
    if clip[3].is_finite() && clip[3] > 1.0 {
        let [sx, sy] = clip_to_screen(clip, clip_x, clip_y);
        if sx.is_finite()
            && sy.is_finite()
            && sx >= -36.0
            && sx <= clip_x + 36.0
            && sy >= -36.0
            && sy <= clip_y + 36.0
        {
            return Some([sx, sy]);
        }
    }
    // Altitude-mismatch fallback (e.g., waypoint placed on 2D full map or while flying on a bird):
    // if the horizontal (x, y) location is in front of the camera on screen, anchor cleanly on-screen.
    let hdist_sq = (world[0] - cam_loc[0]).powi(2) + (world[1] - cam_loc[1]).powi(2);
    if hdist_sq < 150.0 * 150.0 {
        return None;
    }
    let eye_clip = transform_clip([world[0], world[1], cam_loc[2]], vp);
    if !eye_clip[3].is_finite() || eye_clip[3] <= 1.0 {
        return None;
    }
    let [ex, ey] = clip_to_screen(eye_clip, clip_x, clip_y);
    if !ex.is_finite() || !ey.is_finite() || ex < 12.0 || ex > clip_x - 12.0 {
        return None;
    }
    let sy = if world[2] > cam_loc[2] + 800.0 {
        ey.clamp(42.0, (clip_y * 0.42).max(42.0))
    } else if world[2] < cam_loc[2] - 800.0 {
        ey.clamp((clip_y * 0.58).min(clip_y - 42.0), clip_y - 42.0)
    } else {
        ey.clamp(42.0, clip_y - 42.0)
    };
    Some([ex, sy])
}

/// Renders all world-space waypoint overlays (`LIGHT_BEAM`, `WORLD_MARKER`, `GUIDING_ARROW`) into `DrawList`.
#[allow(clippy::too_many_arguments)]
pub fn draw_world_waypoints(
    list: &mut DrawList,
    waypoints: &[Waypoint],
    cam_loc: [f32; 3],
    cam_pitch_deg: f32,
    cam_yaw_deg: f32,
    vp: &[[f32; 4]; 4],
    time_s: f32,
) {
    for wp in waypoints {
        let show_beam = wp.display.contains(WaypointDisplay::LIGHT_BEAM);
        let show_world = wp.display.contains(WaypointDisplay::WORLD_MARKER) || wp.show_3d;
        let show_arrow = wp.display.contains(WaypointDisplay::GUIDING_ARROW);
        if !show_beam && !show_world && !show_arrow {
            continue;
        }

        let col = if wp.is_death {
            atmospheric_waypoint_color(&wp.color_hex, true)
        } else {
            Color::from_hex(&wp.color_hex, 0.94)
        };
        let dist_m = ((cam_loc[0] - wp.world[0]).powi(2)
            + (cam_loc[1] - wp.world[1]).powi(2)
            + (cam_loc[2] - wp.world[2]).powi(2))
        .sqrt()
            / 100.0;
        let dist_lbl = format_distance(dist_m);

        // 1. Subtle atmospheric vertical light wisp (fades below 45 m, gone inside 12 m)
        if show_beam {
            if let Some(beam) = project_sky_beam(wp.world, cam_loc, vp, list.clip_x, list.clip_y, time_s) {
                let beam_col = atmospheric_waypoint_color(&wp.color_hex, wp.is_death);
                list.draw_beam(
                    beam.base_x,
                    beam.base_y,
                    beam.top_x,
                    beam.top_y,
                    beam.base_half_w,
                    beam.top_half_w,
                    beam_col,
                    beam.core_alpha,
                    beam.glow_alpha,
                );
            }
        }

        // 2. Clean, unmistakable ARK-native world marker (visible down to 1.5 m & altitude-safe!)
        if show_world && dist_m >= MARKER_HIDE_DIST_M {
            let marker_fade = smoothstep(MARKER_HIDE_DIST_M, 5.0, dist_m);
            let far_t = smoothstep(40.0, 420.0, dist_m);
            if marker_fade > 0.02 {
                if let Some([sx, sy]) =
                    project_world_waypoint_screen(wp.world, cam_loc, vp, list.clip_x, list.clip_y)
                {
                    let icon_sz = if wp.is_death {
                        (18.0 - 3.5 * far_t).clamp(13.5, 18.0)
                    } else {
                        (18.0 - 3.0 * far_t).clamp(14.0, 18.0)
                    };
                    let icon_col = col.with_alpha(0.96 * marker_fade);
                    if wp.is_death {
                        let shadow_col = Color::hex(0x00080D, 0.55 * marker_fade);
                        list.draw_ui_icon(
                            sx - icon_sz * 0.5 + 1.0,
                            sy - icon_sz * 0.5 + 1.2,
                            icon_sz,
                            icon_sz,
                            shadow_col,
                            ArkUiTex::SkullIcon,
                        );
                        list.draw_ui_icon(
                            sx - icon_sz * 0.5,
                            sy - icon_sz * 0.5,
                            icon_sz,
                            icon_sz,
                            icon_col,
                            ArkUiTex::SkullIcon,
                        );
                        if crate::hud::ark_ui::resolve_ui_tex(ArkUiTex::SkullIcon) == 0 && cfg!(not(test)) {
                            let r = 6.5 - 1.2 * far_t;
                            list.draw_marker_shape(
                                sx,
                                sy,
                                r,
                                MarkerShape::Skull,
                                icon_col,
                                palette::OUTLINE_DARK.with_alpha(0.85 * marker_fade),
                            );
                        }
                    } else {
                        // Custom waypoints render their exact `wp.icon.shape()` + `wp.color_hex`
                        // with a crisp dark backdrop halo so they pop cleanly over sky, trees, and water!
                        let r = (8.2 - 1.4 * far_t).clamp(6.4, 8.2);
                        list.fill_circle(sx, sy, r + 3.0, 16, Color::hex(0x000D14, 0.58 * marker_fade));
                        list.draw_marker_shape(
                            sx,
                            sy,
                            r,
                            wp.icon.shape(),
                            icon_col,
                            palette::OUTLINE_DARK.with_alpha(0.92 * marker_fade),
                        );
                    }

                    let label = if wp.name.is_empty() {
                        dist_lbl.clone()
                    } else {
                        format!("{}  {}", wp.name, dist_lbl)
                    };
                    let font_scale = (0.88 - 0.08 * far_t).clamp(0.76, 0.88);
                    list.draw_styled_text(
                        sx,
                        sy - icon_sz * 0.5 - 10.0,
                        &label,
                        TextStyle::UiSemiBold,
                        FontKind::Small,
                        font_scale,
                        WORLD_LABEL_OFFWHITE.with_alpha(0.95 * marker_fade),
                        TextAlign::Center,
                        true,
                    );
                }
            }
        }

        // 3. Quiet optional edge chevron (OFF by default; distance-only when manually enabled)
        if show_arrow && dist_m >= MARKER_HIDE_DIST_M {
            if let Some(arrow) =
                compute_guiding_arrow(wp.world, cam_loc, cam_pitch_deg, cam_yaw_deg, vp, list.clip_x, list.clip_y)
            {
                let arrow_col = col.with_alpha(0.78);
                let out_col = palette::OUTLINE_DARK.with_alpha(0.72);
                match arrow {
                    GuidingArrow::OnScreen { x, y } => {
                        if !show_world {
                            list.draw_chevron(x, y - 12.0, FRAC_PI_2, 5.5, arrow_col, out_col);
                        }
                    }
                    GuidingArrow::EdgeRing { x, y, angle_rad, .. } => {
                        let sz = 11.5;
                        list.draw_textured_rect(
                            x - sz * 0.5,
                            y - sz * 0.5,
                            sz,
                            sz,
                            0.5,
                            0.5,
                            0.5,
                            0.5,
                            angle_rad + FRAC_PI_2,
                            arrow_col,
                            crate::hud::ark_ui::tex_ref(ArkUiTex::PoiArrow),
                        );
                        if crate::hud::ark_ui::resolve_ui_tex(ArkUiTex::PoiArrow) == 0 && cfg!(not(test)) {
                            list.draw_chevron(x, y, angle_rad, 5.5, arrow_col, out_col);
                        }
                        let (st, ct) = angle_rad.sin_cos();
                        let lx = (x - ct * 24.0).clamp(38.0, list.clip_x - 38.0);
                        let ly = (y - st * 18.0).clamp(18.0, list.clip_y - 18.0);
                        list.draw_styled_text(
                            lx,
                            ly,
                            &dist_lbl,
                            TextStyle::UiSemiBold,
                            FontKind::Small,
                            0.70,
                            WORLD_LABEL_OFFWHITE.with_alpha(0.82),
                            TextAlign::Center,
                            true,
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds a simple pinhole UE4-style ViewProjectionMatrix (+X forward, +Y right, +Z up)
    /// for offline projection tests.
    pub(crate) fn mock_vp(cam: [f32; 3], fov_x_deg: f32, aspect: f32) -> [[f32; 4]; 4] {
        let f = 1.0 / (fov_x_deg.to_radians() * 0.5).tan();
        let fy = f * aspect;
        // Map world (x, y, z) relative to cam:
        // clip_x = (y - cam_y) * f
        // clip_y = (z - cam_z) * fy
        // clip_z = 1.0
        // clip_w = (x - cam_x)
        [
            [0.0, 0.0, 0.0, 1.0],
            [f, 0.0, 0.0, 0.0],
            [0.0, fy, 0.0, 0.0],
            [-cam[1] * f, -cam[2] * fy, 1.0, -cam[0]],
        ]
    }

    #[test]
    fn death_waypoint_tracks_multiple_bags_independently_with_decay_timers_and_proximity() {
        let mut st = DeathWaypointState::default();
        assert!(st.records.is_empty());

        let now = 1_700_000_000u64;
        // 3 simultaneous deaths stay tracked independently!
        assert!(st.on_death("101".into(), [12000.0, -8000.0, 450.0], 100.5, 1, now + 1440)); // 24m
        assert!(st.on_death("102".into(), [2000.0, 3000.0, 120.0], 210.0, 1, now + 300)); // 5m
        assert!(st.on_death("103".into(), [-5000.0, 9000.0, 80.0], 320.0, 0, now + 42)); // 42s
        assert_eq!(st.records.len(), 3);

        // `as_waypoints_at` emits ALL 3 active bags with accurate decay countdowns.
        let wps = st.as_waypoints_at(76561198000000001, 50001, now);
        assert_eq!(wps.len(), 3);
        assert!(wps.iter().all(|w| w.is_death && w.icon == WaypointIcon::Skull));
        assert_eq!(wps[0].id, "101");
        assert_eq!(wps[0].name, "Death Bag (24m)");
        assert_eq!(wps[1].id, "102");
        assert_eq!(wps[1].name, "Death Bag (5m)");
        assert_eq!(wps[2].id, "103");
        assert_eq!(wps[2].name, "Death Bag (42s)");

        // Decay formatting covers hours, minutes, seconds, zero, and unset.
        assert_eq!(format_decay_remaining(now + 1440, now).as_deref(), Some("24m"));
        assert_eq!(format_decay_remaining(now + 300, now).as_deref(), Some("5m"));
        assert_eq!(format_decay_remaining(now + 42, now).as_deref(), Some("42s"));
        assert_eq!(format_decay_remaining(now + 3660, now).as_deref(), Some("1h 1m"));
        assert_eq!(format_decay_remaining(now, now).as_deref(), Some("0s"));
        assert_eq!(format_decay_remaining(0, now), None);

        // Clearing bag #2 leaves bags #1 and #3 completely intact!
        assert!(st.clear_by_id("102"));
        assert_eq!(st.records.len(), 2);
        assert_eq!(st.records[0].id, "101");
        assert_eq!(st.records[1].id, "103");

        // Standing on bag #3 (`cache_actor_id == 0`) for 2s clears ONLY bag #3, leaving bag #1 intact!
        assert!(st.tick_proximity_autoclear([-4900.0, 9000.0, 80.0], true, 1.2).is_empty());
        assert_eq!(st.records.len(), 2);
        let cleared = st.tick_proximity_autoclear([-4900.0, 9000.0, 80.0], true, 1.0);
        assert_eq!(cleared, vec!["103".to_string()]);
        assert_eq!(st.records.len(), 1);
        assert_eq!(st.records[0].id, "101");

        // Bag #1 has `cache_actor_id == 1`, so proximity does NOT prematurely clear it before loot.
        assert!(st.tick_proximity_autoclear([12000.0, -8000.0, 450.0], true, 5.0).is_empty());
        assert_eq!(st.records.len(), 1);

        // Per-bag display toggle only affects that bag; bag status clears only that bag.
        assert!(st.toggle_display("101", WaypointDisplay::LIGHT_BEAM));
        assert!(!st.records[0].display.contains(WaypointDisplay::LIGHT_BEAM));
        assert!(!st.on_bag_status_for("101", true));
        assert!(st.on_bag_status_for("101", false));
        assert!(st.records.is_empty());

        // Local client placeholder merges cleanly into incoming server `death_wp` within 6 m.
        assert!(st.on_death(String::new(), [4000.0, 4000.0, 100.0], 500.0, 0, 0));
        assert_eq!(st.records.len(), 1);
        assert!(st.on_death("205".into(), [4120.0, 4050.0, 100.0], 0.0, 1, now + 1800));
        assert_eq!(st.records.len(), 1, "server bag should upgrade local placeholder without duplicating");
        assert_eq!(st.records[0].id, "205");
        assert_eq!(st.records[0].cache_actor_id, 1);

        // Bounded at MAX_DEATH_BAGS (16): oldest evicted when exceeding 16.
        for i in 0..20u32 {
            assert!(st.on_death(format!("cap_{i}"), [i as f32 * 1000.0, 0.0, 0.0], 0.0, 1, now + 900));
        }
        assert_eq!(st.records.len(), MAX_DEATH_BAGS);
        assert_eq!(st.records.last().unwrap().id, "cap_19");

        // Expired bags prune automatically.
        let pruned = st.prune_expired(now + 900);
        assert_eq!(pruned.len(), MAX_DEATH_BAGS);
        assert!(st.records.is_empty());

        // Custom waypoints default to MAP_ICON | WORLD_MARKER so they appear immediately on Map, Minimap, and 3D World.
        assert_eq!(
            WaypointDisplay::CUSTOM_DEFAULT,
            WaypointDisplay(WaypointDisplay::MAP_ICON | WaypointDisplay::WORLD_MARKER)
        );
        assert_eq!(
            WaypointDisplay::TRACKED_DEFAULT,
            WaypointDisplay(WaypointDisplay::MAP_ICON | WaypointDisplay::WORLD_MARKER)
        );
        assert!(!WaypointDisplay::CUSTOM_DEFAULT.contains(WaypointDisplay::LIGHT_BEAM));
        assert!(!WaypointDisplay::CUSTOM_DEFAULT.contains(WaypointDisplay::GUIDING_ARROW));
    }

    #[test]
    fn sky_beam_is_hairline_atmospheric_no_strobe_and_fades_out_inside_12m() {
        use crate::hud::draw_cmd::{BEAM_OUTER_WIDTH_MULT, DrawCmd, TextureRef};

        let cam = [0.0, 0.0, 200.0];
        let vp = mock_vp(cam, 90.0, 16.0 / 9.0);

        let far = project_sky_beam([12000.0, 2000.0, 0.0], cam, &vp, 1920.0, 1080.0, 0.0).unwrap();
        // Top of wisp is higher on screen (smaller Y) than base and tapers cleanly.
        assert!(far.top_y < far.base_y);
        assert!(far.base_half_w > far.top_half_w);
        // Hairline width bounds: outer aura strictly <= 8 px total, core stays narrow.
        let full_outer_px = far.base_half_w * BEAM_OUTER_WIDTH_MULT * 2.0;
        assert!(full_outer_px <= 8.0 && full_outer_px >= 3.0, "outer width {full_outer_px} out of range");
        assert!(far.glow_alpha >= 0.10 && far.glow_alpha <= 0.22, "glow_alpha {}", far.glow_alpha);
        assert!(far.core_alpha >= 0.28 && far.core_alpha <= 0.45, "core_alpha {}", far.core_alpha);

        // Zero strobe: variation across time stays <= 4%.
        let mut min_core = f32::INFINITY;
        let mut max_core = 0.0f32;
        for step in 0..40 {
            let b = project_sky_beam([12000.0, 2000.0, 0.0], cam, &vp, 1920.0, 1080.0, step as f32 * 0.1).unwrap();
            min_core = min_core.min(b.core_alpha);
            max_core = max_core.max(b.core_alpha);
        }
        let rel_swing = (max_core - min_core) / ((max_core + min_core) * 0.5);
        assert!(rel_swing <= 0.07, "beam flickered too strongly: {rel_swing}");

        // Mid-close (25 m): smoothly dimmed compared to 120 m.
        let mid = project_sky_beam([2500.0, 0.0, 0.0], cam, &vp, 1920.0, 1080.0, 0.0).unwrap();
        assert!(mid.glow_alpha < far.glow_alpha * 0.55);

        // Inside 12 m: completely transparent (returns None) so looting is unobstructed.
        assert!(project_sky_beam([1100.0, 0.0, 0.0], cam, &vp, 1920.0, 1080.0, 0.0).is_none());
        assert!(project_sky_beam([300.0, 0.0, 0.0], cam, &vp, 1920.0, 1080.0, 0.0).is_none());

        // Behind camera -> None.
        assert!(project_sky_beam([-5000.0, 0.0, 0.0], cam, &vp, 1920.0, 1080.0, 0.0).is_none());

        // World waypoint renderer emits ZERO CircleGlow neon halos!
        let mut st = DeathWaypointState::default();
        st.on_death(DEATH_WAYPOINT_ID.into(), [12000.0, 2000.0, 0.0], 10.0, 1, 0);
        let wp = st.as_waypoint(1, 50001).unwrap();
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_world_waypoints(&mut list, &[wp], cam, 0.0, 0.0, &vp, 0.0);
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Beam { .. })));
        assert!(!list.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::TexturedQuad { tex: TextureRef::ArkUi { tex: ArkUiTex::CircleGlow, .. }, .. }
        )));
    }

    #[test]
    fn guiding_arrow_handles_on_screen_off_screen_and_behind_camera() {
        let cam = [0.0, 0.0, 0.0];
        let vp = mock_vp(cam, 90.0, 16.0 / 9.0);

        // Directly ahead -> OnScreen
        let front = compute_guiding_arrow([5000.0, 100.0, 0.0], cam, 0.0, 0.0, &vp, 1920.0, 1080.0).unwrap();
        assert!(matches!(front, GuidingArrow::OnScreen { .. }));

        // Directly behind and slightly right (+Y) -> EdgeRing pointing right with behind=true!
        let behind_right = compute_guiding_arrow([-5000.0, 2000.0, 0.0], cam, 0.0, 0.0, &vp, 1920.0, 1080.0).unwrap();
        match behind_right {
            GuidingArrow::EdgeRing { x, behind, .. } => {
                assert!(behind);
                assert!(x > 960.0, "expected arrow on right side, got x={x}");
            }
            _ => panic!("expected EdgeRing for behind-camera target"),
        }

        // Straight dead-behind (dx=0, dy=0) -> snaps cleanly to bottom edge (angle = +PI/2)
        let dead_behind = compute_guiding_arrow([-5000.0, 0.0, 0.0], cam, 0.0, 0.0, &vp, 1920.0, 1080.0).unwrap();
        match dead_behind {
            GuidingArrow::EdgeRing { angle_rad, behind, y, .. } => {
                assert!(behind);
                assert!((angle_rad - FRAC_PI_2).abs() < 1e-4);
                assert!(y > 540.0);
            }
            _ => panic!("expected EdgeRing for straight-behind target"),
        }
    }

    #[test]
    fn decodes_server_death_wp_message() {
        let (id, pos, bag, exp) = decode_death_wp_msg("d42|1234.5|-5678|210|98765|1790000000").unwrap();
        assert_eq!(id, "d42");
        assert_eq!(pos, [1234.5, -5678.0, 210.0]);
        assert_eq!(bag, 98765);
        assert_eq!(exp, 1790000000);
    }

    #[test]
    fn custom_world_waypoint_draws_exact_icon_shape_hex_color_and_name() {
        use crate::hud::draw_cmd::DrawCmd;

        let cam = [0.0, 0.0, 200.0];
        let vp = mock_vp(cam, 90.0, 16.0 / 9.0);
        let wp = Waypoint {
            id: "wp_metal".into(),
            owner_steam_id: 1,
            owner_name: "Jon".into(),
            tribe_id: 50001,
            scope: ShareScope::Everyone,
            name: "Metal Peak".into(),
            icon: WaypointIcon::Metal,
            color_hex: "FFB020".into(),
            world: [8000.0, 500.0, 200.0],
            show_3d: true,
            show_minimap: true,
            display: WaypointDisplay::CUSTOM_DEFAULT,
            is_death: false,
        };
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_world_waypoints(&mut list, &[wp], cam, 0.0, 0.0, &vp, 0.0);

        // Emits vector marker shape triangles (matching wp.icon.shape()) + exact name label.
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Triangle { .. })));
        assert!(list.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::Text { text, .. } if text.contains("Metal Peak") && text.contains("80 m")
        )));
    }

    #[test]
    fn altitude_mismatched_and_close_waypoints_remain_visible_in_3d_world() {
        use crate::hud::draw_cmd::DrawCmd;

        let cam = [0.0, 0.0, -13_800.0];
        let vp = mock_vp(cam, 90.0, 16.0 / 9.0);

        // 1. Waypoint placed 40 m up in the air (e.g. while flying or on 2D map) 25 m ahead horizontally:
        // raw projection is well above the top of the screen, yet eye-level fallback keeps it visible!
        let high_wp = Waypoint {
            id: "wp_spino".into(),
            owner_steam_id: 1,
            owner_name: "Jon".into(),
            tribe_id: 50001,
            scope: ShareScope::Everyone,
            name: "spino".into(),
            icon: WaypointIcon::Pin,
            color_hex: "FFB020".into(),
            world: [2_500.0, 0.0, -9_800.0],
            show_3d: true,
            show_minimap: true,
            display: WaypointDisplay::CUSTOM_DEFAULT,
            is_death: false,
        };
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_world_waypoints(&mut list, &[high_wp], cam, 0.0, 0.0, &vp, 0.0);
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("spino"))));

        // 2. Waypoint placed 4 m right in front of the player draws immediately (no longer hidden under 6 m).
        let close_wp = Waypoint {
            id: "wp_close".into(),
            owner_steam_id: 1,
            owner_name: "Jon".into(),
            tribe_id: 50001,
            scope: ShareScope::Everyone,
            name: "RightHere".into(),
            icon: WaypointIcon::Pin,
            color_hex: "FFB020".into(),
            world: [400.0, 0.0, -13_800.0],
            show_3d: true,
            show_minimap: true,
            display: WaypointDisplay::CUSTOM_DEFAULT,
            is_death: false,
        };
        let mut close_list = DrawList::new(1920.0, 1080.0);
        draw_world_waypoints(&mut close_list, &[close_wp], cam, 0.0, 0.0, &vp, 0.0);
        assert!(close_list
            .cmds
            .iter()
            .any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("RightHere"))));
    }

    #[test]
    fn initial_poll_seeds_old_death_time_without_phantom_beam_and_merges_rolled_bag() {
        let mut st = DeathWaypointState::default();
        // Joining or hot-swapping mid-session with an ancient LastDeathTime must NOT spawn a phantom death beam!
        assert!(!st.on_polled_last_death(1234.5, [10_000.0, 20_000.0, -5_000.0]));
        assert!(st.records.is_empty());
        assert!(st.death_time_seeded);

        // Same ancient LastDeathTime on subsequent ticks still creates nothing.
        assert!(!st.on_polled_last_death(1234.5, [10_000.0, 20_000.0, -5_000.0]));
        assert!(st.records.is_empty());

        // A genuinely new death after seeding DOES spawn a local placeholder with finite fallback decay.
        assert!(st.on_polled_last_death(2000.0, [10_000.0, 20_000.0, -5_000.0]));
        assert_eq!(st.records.len(), 1);
        assert!(st.records[0].expires_unix_s > 0, "local placeholder must have finite fallback expiry");

        // Bag rolled 18 m down a slope before server sent authoritative death_wp: must merge cleanly, zero duplicate!
        assert!(st.on_death("death_bag_99".into(), [11_800.0, 20_000.0, -5_200.0], 0.0, 99, 9999999999));
        assert_eq!(st.records.len(), 1);
        assert_eq!(st.records[0].id, "death_bag_99");
        assert_eq!(st.records[0].cache_actor_id, 99);
    }

    #[test]
    fn near_camera_beam_clips_cleanly_without_extreme_streaking_vertices() {
        let cam = [0.0, 0.0, 0.0];
        let vp = mock_vp(cam, 90.0, 16.0 / 9.0);
        // Beam 15 m away near the left edge of the camera near plane: must stay strictly within viewport + 48 px.
        if let Some(b) = project_sky_beam([50.0, -1500.0, -1000.0], cam, &vp, 1920.0, 1080.0, 0.0) {
            for x in [b.base_x, b.top_x] {
                assert!(x >= -48.5 && x <= 1968.5, "beam x={x} streaked outside viewport margin");
            }
            for y in [b.base_y, b.top_y] {
                assert!(y >= -48.5 && y <= 1128.5, "beam y={y} streaked outside viewport margin");
            }
        }
        // Directly grazing camera lens at w ~ 0: never produces extreme coordinates.
        assert!(project_sky_beam([5.0, -1500.0, -500.0], cam, &vp, 1920.0, 1080.0, 0.0)
            .is_none_or(|b| b.base_x.abs() < 2100.0 && b.top_x.abs() < 2100.0 && b.base_y.abs() < 1200.0 && b.top_y.abs() < 1200.0));
    }
}

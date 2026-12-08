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
pub const MARKER_HIDE_DIST_M: f32 = 6.0;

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
    /// Map-only by default so placing map notes stays clutter-free in the 3D world.
    pub const CUSTOM_DEFAULT: Self = Self(Self::MAP_ICON);
    /// Subtle world pin without gaudy beams or edge arrows unless manually toggled on.
    pub const TRACKED_DEFAULT: Self = Self(Self::MAP_ICON | Self::WORLD_MARKER);

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[cfg_attr(not(test), allow(dead_code))]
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

/// Pure offline-testable state machine for the automatic Death Skull waypoint.
#[derive(Clone, Debug, Default)]
pub struct DeathWaypointState {
    pub active: Option<DeathRecord>,
    pub last_seen_death_time: f64,
    pub proximity_hold_s: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeathRecord {
    pub id: String,
    pub world: [f32; 3],
    pub death_time: f64,
    pub cache_actor_id: u64,
    pub expires_unix_s: u64,
    pub display: WaypointDisplay,
}

impl DeathWaypointState {
    /// Records a new player death (from client hook, `LastDeathLocation` poll, or server `death_wp`).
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
        // Ignore duplicate polling of the same timestamp unless a new server cache_actor_id arrives.
        if death_time > 0.0
            && (death_time - self.last_seen_death_time).abs() < 1e-3
            && self.active.as_ref().is_some_and(|a| a.cache_actor_id == cache_actor_id)
        {
            return false;
        }
        if death_time > 0.0 {
            self.last_seen_death_time = death_time;
        }
        self.proximity_hold_s = 0.0;
        let display = self
            .active
            .as_ref()
            .map_or(WaypointDisplay::DEATH_DEFAULT, |a| a.display);
        self.active = Some(DeathRecord {
            id: if id.is_empty() { DEATH_WAYPOINT_ID.into() } else { id },
            world,
            death_time,
            cache_actor_id,
            expires_unix_s,
            display,
        });
        true
    }

    /// Updates death bag state (from server `death_wp_clear` or client `DeathCacheCharacterID` check).
    /// Auto-clears the Death Skull once the bag is looted or decomposed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn on_bag_status(&mut self, bag_alive_with_items: bool) -> bool {
        if !bag_alive_with_items && self.active.is_some() {
            self.active = None;
            self.proximity_hold_s = 0.0;
            return true;
        }
        false
    }

    /// Clears by explicit ID (e.g. server `death_wp_clear <id>`).
    pub fn clear_by_id(&mut self, id: &str) -> bool {
        let matches = self
            .active
            .as_ref()
            .is_some_and(|a| id.is_empty() || a.id == id || id == DEATH_WAYPOINT_ID);
        if matches {
            self.active = None;
            self.proximity_hold_s = 0.0;
            true
        } else {
            false
        }
    }

    /// Proximity auto-clear fallback when no cache actor is tracked (e.g. corpse harvested or offline):
    /// clears once the alive survivor stands within 3.5 m (`350 uu`) for at least 2.0 s.
    pub fn tick_proximity_autoclear(&mut self, player_pos: [f32; 3], is_alive: bool, dt_s: f32) -> bool {
        let Some(rec) = &self.active else {
            self.proximity_hold_s = 0.0;
            return false;
        };
        if !is_alive || rec.cache_actor_id != 0 {
            self.proximity_hold_s = 0.0;
            return false;
        }
        let d2 = (player_pos[0] - rec.world[0]).powi(2)
            + (player_pos[1] - rec.world[1]).powi(2)
            + (player_pos[2] - rec.world[2]).powi(2);
        if d2 <= 350.0 * 350.0 {
            self.proximity_hold_s += dt_s.max(0.0);
            if self.proximity_hold_s >= 2.0 {
                self.active = None;
                self.proximity_hold_s = 0.0;
                return true;
            }
        } else {
            self.proximity_hold_s = 0.0;
        }
        false
    }

    /// Manual dismiss from map UI.
    pub fn dismiss(&mut self) -> bool {
        self.proximity_hold_s = 0.0;
        self.active.take().is_some()
    }

    /// Projects the active death record into a `Waypoint` so map, minimap, beam, and arrow treat it uniformly.
    pub fn as_waypoint(&self, steam_id: u64, tribe_id: i32) -> Option<Waypoint> {
        let rec = self.active.as_ref()?;
        Some(Waypoint {
            id: rec.id.clone(),
            owner_steam_id: steam_id,
            owner_name: "Death".into(),
            tribe_id,
            scope: ShareScope::Private,
            name: "Death".into(),
            icon: WaypointIcon::Skull,
            color_hex: DEATH_ATMOSPHERIC_HEX.into(),
            world: rec.world,
            show_3d: rec.display.contains(WaypointDisplay::WORLD_MARKER),
            show_minimap: rec.display.contains(WaypointDisplay::MAP_ICON),
            display: rec.display,
            is_death: true,
        })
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
            state.on_death(DEATH_WAYPOINT_ID.into(), loc, dt, 0, 0);
        }
    }
    if (pc as usize) < 0x10000 {
        return;
    }
    let death_time: f64 = unsafe { read(pc, AShooterPlayerController_LastDeathTime) };
    if death_time.is_finite() && death_time > 0.0 && (death_time - state.last_seen_death_time).abs() > 1e-3 {
        let loc: [f32; 3] = unsafe { read(pc, AShooterPlayerController_LastDeathLocation) };
        if loc.iter().all(|v| v.is_finite()) && (loc[0] != 0.0 || loc[1] != 0.0) {
            state.on_death(DEATH_WAYPOINT_ID.into(), loc, death_time, 0, 0);
        }
    }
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

/// Projects a restrained, atmospheric vertical light wisp `(x, y, z) .. (x, y, z + 5500 uu)`
/// through `ViewProjectionMatrix`, clipping segments crossing `w <= 1.0` in clip space so wisps
/// never invert, fading smoothly below 45 m and disappearing completely inside 12 m.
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
    if prev_clip[3] > 1.0 {
        visible_pts.push(clip_to_screen(prev_clip, clip_x, clip_y));
    }

    for &h in &heights[1..] {
        let cur_clip = transform_clip([world[0], world[1], world[2] + h], vp);
        let prev_in = prev_clip[3] > 1.0;
        let cur_in = cur_clip[3] > 1.0;
        if prev_in != cur_in {
            let denom = cur_clip[3] - prev_clip[3];
            if denom.abs() > 1e-5 {
                let t = ((1.0 - prev_clip[3]) / denom).clamp(0.0, 1.0);
                let mid = [
                    prev_clip[0] + (cur_clip[0] - prev_clip[0]) * t,
                    prev_clip[1] + (cur_clip[1] - prev_clip[1]) * t,
                    prev_clip[2] + (cur_clip[2] - prev_clip[2]) * t,
                    1.0,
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
    let base = visible_pts[0];
    let top = *visible_pts.last().unwrap();
    if !base[0].is_finite() || !base[1].is_finite() || !top[0].is_finite() || !top[1].is_finite() {
        return None;
    }
    // Reject wisps completely outside the horizontal viewport with modest margin.
    let min_x = base[0].min(top[0]);
    let max_x = base[0].max(top[0]);
    if max_x < -48.0 || min_x > clip_x + 48.0 {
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

        let col = atmospheric_waypoint_color(&wp.color_hex, wp.is_death);
        let dist_m = ((cam_loc[0] - wp.world[0]).powi(2)
            + (cam_loc[1] - wp.world[1]).powi(2)
            + (cam_loc[2] - wp.world[2]).powi(2))
        .sqrt()
            / 100.0;
        let dist_lbl = format_distance(dist_m);

        // 1. Subtle atmospheric vertical light wisp (fades below 45 m, gone inside 12 m)
        if show_beam {
            if let Some(beam) = project_sky_beam(wp.world, cam_loc, vp, list.clip_x, list.clip_y, time_s) {
                list.draw_beam(
                    beam.base_x,
                    beam.base_y,
                    beam.top_x,
                    beam.top_y,
                    beam.base_half_w,
                    beam.top_half_w,
                    col,
                    beam.core_alpha,
                    beam.glow_alpha,
                );
            }
        }

        // 2. Clean, restrained ARK-native world marker (NO additive CircleGlow blob, NO dark pill box!)
        if show_world && dist_m >= MARKER_HIDE_DIST_M {
            let marker_fade = smoothstep(MARKER_HIDE_DIST_M, 18.0, dist_m);
            let far_t = smoothstep(40.0, 420.0, dist_m);
            if marker_fade > 0.02 {
                let clip = transform_clip(wp.world, vp);
                if clip[3] > 1.0 {
                    let [sx, sy] = clip_to_screen(clip, list.clip_x, list.clip_y);
                    if sx >= -36.0 && sx <= list.clip_x + 36.0 && sy >= -36.0 && sy <= list.clip_y + 36.0 {
                        let icon_sz = if wp.is_death {
                            (18.0 - 3.5 * far_t).clamp(13.5, 18.0)
                        } else {
                            (16.0 - 3.0 * far_t).clamp(12.5, 16.0)
                        };
                        let icon_tex = if wp.is_death { ArkUiTex::SkullIcon } else { ArkUiTex::PoiLocation };
                        let shadow_col = Color::hex(0x00080D, 0.55 * marker_fade);
                        let icon_col = col.with_alpha(0.92 * marker_fade);

                        // Subtle dark drop-shadow for contrast against sky/snow (replaces gaudy neon halo).
                        list.draw_ui_icon(
                            sx - icon_sz * 0.5 + 1.0,
                            sy - icon_sz * 0.5 + 1.2,
                            icon_sz,
                            icon_sz,
                            shadow_col,
                            icon_tex,
                        );
                        list.draw_ui_icon(
                            sx - icon_sz * 0.5,
                            sy - icon_sz * 0.5,
                            icon_sz,
                            icon_sz,
                            icon_col,
                            icon_tex,
                        );
                        // Crisp compact vector fallback when cooked textures are absent.
                        if crate::hud::ark_ui::resolve_ui_tex(icon_tex) == 0 && cfg!(not(test)) {
                            let shape = if wp.is_death { MarkerShape::Skull } else { wp.icon.shape() };
                            let r = if wp.is_death { 6.5 - 1.2 * far_t } else { 5.5 - 1.0 * far_t };
                            list.draw_marker_shape(
                                sx,
                                sy,
                                r,
                                shape,
                                icon_col,
                                palette::OUTLINE_DARK.with_alpha(0.85 * marker_fade),
                            );
                        }

                        let label = if wp.name.is_empty() {
                            dist_lbl.clone()
                        } else {
                            format!("{}  {}", wp.name, dist_lbl)
                        };
                        let font_scale = (0.78 - 0.08 * far_t).clamp(0.68, 0.78);
                        list.draw_styled_text(
                            sx,
                            sy - icon_sz * 0.5 - 9.0,
                            &label,
                            TextStyle::UiSemiBold,
                            FontKind::Small,
                            font_scale,
                            WORLD_LABEL_OFFWHITE.with_alpha(0.90 * marker_fade),
                            TextAlign::Center,
                            true,
                        );
                    }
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
    fn death_waypoint_creates_on_death_and_autoclears_when_looted_or_near() {
        let mut st = DeathWaypointState::default();
        assert!(st.active.is_none());

        assert!(st.on_death("death_1".into(), [12000.0, -8000.0, 450.0], 100.5, 999, 1700000000));
        let wp = st.as_waypoint(76561198000000001, 50001).unwrap();
        assert!(wp.is_death);
        assert_eq!(wp.icon, WaypointIcon::Skull);
        assert!(wp.display.contains(WaypointDisplay::MAP_ICON));
        assert!(wp.display.contains(WaypointDisplay::WORLD_MARKER));
        assert!(wp.display.contains(WaypointDisplay::LIGHT_BEAM));
        assert!(!wp.display.contains(WaypointDisplay::GUIDING_ARROW));
        assert_eq!(WaypointDisplay::from_bits(wp.display.bits()), WaypointDisplay::DEATH_DEFAULT);

        // Restrained defaults for custom & tracked waypoints.
        assert_eq!(WaypointDisplay::CUSTOM_DEFAULT, WaypointDisplay(WaypointDisplay::MAP_ICON));
        assert_eq!(
            WaypointDisplay::TRACKED_DEFAULT,
            WaypointDisplay(WaypointDisplay::MAP_ICON | WaypointDisplay::WORLD_MARKER)
        );
        assert!(!WaypointDisplay::TRACKED_DEFAULT.contains(WaypointDisplay::LIGHT_BEAM));
        assert!(!WaypointDisplay::TRACKED_DEFAULT.contains(WaypointDisplay::GUIDING_ARROW));

        // Bag still alive -> stays active; bag looted/destroyed -> auto-clears!
        assert!(!st.on_bag_status(true));
        assert!(st.active.is_some());
        assert!(st.on_bag_status(false));
        assert!(st.active.is_none());

        // No cache actor -> proximity fallback clears after 2s within 3.5m while alive.
        assert!(st.on_death("death_2".into(), [1000.0, 1000.0, 100.0], 200.0, 0, 0));
        assert!(!st.tick_proximity_autoclear([1100.0, 1000.0, 100.0], true, 1.2));
        assert!(st.active.is_some());
        assert!(st.tick_proximity_autoclear([1100.0, 1000.0, 100.0], true, 1.0));
        assert!(st.active.is_none());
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
}

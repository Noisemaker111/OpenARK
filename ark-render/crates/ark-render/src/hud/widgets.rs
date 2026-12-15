//! Live UE4 world state reader and compact WoW-style customizable HUD widgets docked around the minimap.

use crate::game::field::*;
use crate::hud::canvas::{FontKind, palette};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::map::coords::GpsConfig;
use crate::map::settings::WidgetSettings;
use crate::ue::{FString, actor_location, pawn_of, read, read_fstring, sym};
use core::ffi::c_void;
use std::sync::OnceLock;

const SYM_GET_WORLD_SETTINGS: &str = "?GetWorldSettings@UWorld@@QEBAPEAVAWorldSettings@@_N0@Z";
const SYM_GET_DAY_CYCLE: &str = "?GetDayCycleManager@UPrimalGlobals@@SAPEAVADayCycleManager@@PEAVUWorld@@@Z";
const SYM_GET_BIOME: &str = "?GetMyBiomeZoneVolume@APrimalCharacter@@QEAAPEAVABiomeZoneVolume@@XZ";
const SYM_GET_PLAYER_CHAR: &str = "?GetPlayerCharacter@AShooterPlayerController@@QEBAPEAVAShooterCharacter@@XZ";
const SYM_GET_MAP_NAME: &str = "?GetMapName@UWorld@@QEBA?BVFString@@XZ";
const SYM_GET_TEMP: &str = "?GetTemperatureAtLocation@ADayCycleManager@@UEAAMVFVector@@PEAVAPrimalCharacter@@@Z";
const SYM_GET_WORLD: &str = "?GetWorld@AActor@@UEBAPEAVUWorld@@XZ";
const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";

type GetWorldSettingsFn = unsafe extern "system" fn(*mut c_void, bool, bool) -> *mut c_void;
type GetDayCycleFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
type GetBiomeFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
type GetPlayerCharFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
type GetMapNameFn = unsafe extern "system" fn(*mut c_void, *mut FString) -> *mut FString;
type GetTempFn = unsafe extern "system" fn(*mut c_void, *const [f32; 3], *mut c_void) -> f32;
type GetWorldFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type FreeFn = unsafe extern "system" fn(*mut c_void);

struct WorldFns {
    get_world_settings: Option<GetWorldSettingsFn>,
    get_day_cycle: Option<GetDayCycleFn>,
    get_biome: Option<GetBiomeFn>,
    get_player_char: Option<GetPlayerCharFn>,
    get_map_name: Option<GetMapNameFn>,
    get_temp: Option<GetTempFn>,
    get_world: Option<GetWorldFn>,
    free: Option<FreeFn>,
}

static FNS: OnceLock<WorldFns> = OnceLock::new();

pub(crate) fn init() {
    let _ = FNS.get_or_init(|| unsafe {
        WorldFns {
            get_world_settings: sym(SYM_GET_WORLD_SETTINGS).map(|a| std::mem::transmute(a)),
            get_day_cycle: sym(SYM_GET_DAY_CYCLE).map(|a| std::mem::transmute(a)),
            get_biome: sym(SYM_GET_BIOME).map(|a| std::mem::transmute(a)),
            get_player_char: sym(SYM_GET_PLAYER_CHAR).map(|a| std::mem::transmute(a)),
            get_map_name: sym(SYM_GET_MAP_NAME).map(|a| std::mem::transmute(a)),
            get_temp: sym(SYM_GET_TEMP).map(|a| std::mem::transmute(a)),
            get_world: sym(SYM_GET_WORLD).map(|a| std::mem::transmute(a)),
            free: sym(SYM_FREE).map(|a| std::mem::transmute(a)),
        }
    });
}

/// Instant 0 ms snapshot of the live player, clock, weather, biome, GPS bounds, and native map texture.
#[derive(Clone, Debug)]
pub struct WorldHudSnapshot {
    pub map_name: String,
    pub player_pos: [f32; 3],
    pub player_yaw_deg: f32,
    pub camera_pitch_deg: f32,
    pub camera_yaw_deg: f32,
    pub lat: f32,
    pub lon: f32,
    pub gps: GpsConfig,
    pub time_hours: f32,
    pub day_start: f32,
    pub day_end: f32,
    pub day_number: i32,
    pub network_time: f64,
    pub is_raining: bool,
    pub biome_name: String,
    pub temp_c: Option<f32>,
    pub native_map_tex_res: usize,
    pub steam_id: u64,
    pub tribe_id: i32,
    pub is_admin: bool,
}

impl Default for WorldHudSnapshot {
    fn default() -> Self {
        Self {
            map_name: "TheIsland".into(),
            player_pos: [0.0; 3],
            player_yaw_deg: 0.0,
            camera_pitch_deg: 0.0,
            camera_yaw_deg: 0.0,
            lat: 50.0,
            lon: 50.0,
            gps: GpsConfig::default(),
            time_hours: 12.0,
            day_start: 5.5,
            day_end: 21.5,
            day_number: 1,
            network_time: 0.0,
            is_raining: false,
            biome_name: String::new(),
            temp_c: None,
            native_map_tex_res: 0,
            steam_id: 0,
            tribe_id: 0,
            is_admin: false,
        }
    }
}

/// PDB-verified offsets (`ShooterGame.pdb`):
/// - `APlayerCameraManager::CameraCache` (`+0x04e0`) + `FCameraCacheEntry::POV` (`+0x0008`)
///   -> `FMinimalViewInfo::Location` (`+0x04e8`) and `Rotation` (`+0x04f4`).
/// - `APrimalCharacter::bIsDead` (`+0x08b8`, `UChar:1@bit5`, mask `0x20`).
const CAM_CACHE_POV_LOC_OFF: usize = 0x04e8;
const CAM_CACHE_POV_ROT_OFF: usize = 0x04f4;
const APRIMAL_CHAR_B_IS_DEAD_OFF: usize = 0x08b8;
const APRIMAL_CHAR_B_IS_DEAD_MASK: u8 = 0x20;

/// Reads the live camera POV `(location, pitch_deg, yaw_deg)` from
/// `APlayerController::PlayerCameraManager->CameraCache.POV` for accurate 3rd-person and
/// `K`-camera orbit world projection.
///
/// # Safety
/// Must be called on the Game Thread with a valid `AShooterPlayerController*`.
pub unsafe fn read_camera_pov(pc: *mut c_void) -> Option<([f32; 3], f32, f32)> {
    if (pc as usize) < 0x10000 {
        return None;
    }
    let cam_mgr: *const c_void = unsafe { read(pc, APlayerController_PlayerCameraManager) };
    if (cam_mgr as usize) < 0x10000 {
        return None;
    }
    let loc: [f32; 3] = unsafe { read(cam_mgr, CAM_CACHE_POV_LOC_OFF) };
    let rot: [f32; 3] = unsafe { read(cam_mgr, CAM_CACHE_POV_ROT_OFF) };
    if loc.iter().all(|v| v.is_finite())
        && (loc[0] != 0.0 || loc[1] != 0.0 || loc[2] != 0.0)
        && rot[0].is_finite()
        && rot[1].is_finite()
    {
        Some((loc, rot[0], rot[1]))
    } else {
        None
    }
}

/// Returns `true` when the local survivor pawn exists and `APrimalCharacter::bIsDead` (`+0x08b8` bit 5) is clear.
/// Prevents Death Skull proximity auto-clear from deleting the skull while dead on the respawn screen!
///
/// # Safety
/// Must be called on the Game Thread with a valid `AShooterPlayerController*`.
pub unsafe fn is_local_player_alive(pc: *mut c_void) -> bool {
    if !crate::ue::is_shooter_player_controller(pc) {
        return false;
    }
    let pawn = pawn_of(pc);
    let survivor = FNS
        .get()
        .and_then(|f| f.get_player_char)
        .map(|g| unsafe { g(pc) })
        .filter(|p| (*p as usize) >= 0x10000)
        .unwrap_or(pawn);
    if (survivor as usize) < 0x10000 {
        return false;
    }
    let flags: u8 = unsafe { read(survivor, APRIMAL_CHAR_B_IS_DEAD_OFF) };
    (flags & APRIMAL_CHAR_B_IS_DEAD_MASK) == 0
}

/// Pure fallback chain for resolving local `tribe_id` when mounted on a dino or in a tribe.
pub fn resolve_local_tribe_id(
    my_tribe_data_id: i32,
    ps_targeting_team: i32,
    survivor_targeting_team: i32,
    pawn_targeting_team: i32,
) -> i32 {
    for cand in [my_tribe_data_id, ps_targeting_team, survivor_targeting_team, pawn_targeting_team] {
        if cand >= 50_000 {
            return cand;
        }
    }
    0
}

/// Reads the live UE4 world state on the Game Thread in microseconds with zero allocations on hot paths.
///
/// # Safety
/// Must be called on the Game Thread with a valid `AShooterPlayerController*`.
pub unsafe fn read_world_snapshot(pc: *mut c_void) -> Option<WorldHudSnapshot> {
    if !crate::ue::is_shooter_player_controller(pc) {
        return None;
    }
    let f = FNS.get()?;
    let pawn = pawn_of(pc);
    let pos = actor_location(pawn)?;
    if !pos.iter().all(|v| v.is_finite()) {
        return None;
    }

    let mut snap = WorldHudSnapshot { player_pos: pos, ..Default::default() };

    // Instant 0 ms heading from RootComponent->RelativeRotation.Yaw and AController::ControlRotation.Yaw
    let root: *const c_void = unsafe { read(pawn, AActor_RootComponent) };
    if (root as usize) >= 0x10000 {
        let rot: [f32; 3] = unsafe { read(root, USceneComponent_RelativeRotation) };
        if rot[1].is_finite() {
            snap.player_yaw_deg = rot[1];
        }
    }
    let ctrl_rot: [f32; 3] = unsafe { read(pc, AController_ControlRotation) };
    if let Some((_, pitch, yaw)) = unsafe { read_camera_pov(pc) } {
        snap.camera_pitch_deg = pitch;
        snap.camera_yaw_deg = yaw;
    } else {
        snap.camera_pitch_deg = if ctrl_rot[0].is_finite() { ctrl_rot[0] } else { 0.0 };
        snap.camera_yaw_deg = if ctrl_rot[1].is_finite() { ctrl_rot[1] } else { snap.player_yaw_deg };
    }
    let cheat_word: u32 = unsafe { read(pc, ABasePlayerController_bCheatEnabled) };
    snap.is_admin = (cheat_word & ABasePlayerController_bCheatEnabled_MASK) != 0;

    // Live survivor character (needed both for mounted tribe fallback and biome/temperature)
    let survivor = f
        .get_player_char
        .map(|g| unsafe { g(pc) })
        .filter(|p| (*p as usize) >= 0x10000)
        .unwrap_or(pawn);

    // Player identity (Steam64 ID + TribeID) for 4-tier sharing:
    // MyTribeData.TribeID -> ps->TargetingTeam -> survivor->TargetingTeam -> pawn->TargetingTeam
    let ps: *const c_void = unsafe { read(pc, AController_PlayerState) };
    let mut td_id = 0i32;
    let mut ps_team = 0i32;
    if (ps as usize) >= 0x10000 {
        let uid_ptr: *const c_void = unsafe { read(ps, APlayerState_UniqueId) };
        if (uid_ptr as usize) >= 0x10000 {
            snap.steam_id = unsafe { read(uid_ptr, FUniqueNetIdSteamOrEOS_UniqueIdAsUint64) };
        }
        td_id = unsafe { read(ps, AShooterPlayerState_MyTribeData + FTribeData_TribeID) };
        ps_team = unsafe { read(ps, AActor_TargetingTeam) };
    }
    let surv_team = if (survivor as usize) >= 0x10000 {
        unsafe { read::<i32>(survivor, AActor_TargetingTeam) }
    } else {
        0
    };
    let pawn_team = if (pawn as usize) >= 0x10000 {
        unsafe { read::<i32>(pawn, AActor_TargetingTeam) }
    } else {
        0
    };
    snap.tribe_id = resolve_local_tribe_id(td_id, ps_team, surv_team, pawn_team);

    let world = f.get_world.map(|g| unsafe { g(pc) }).unwrap_or(std::ptr::null_mut());
    if (world as usize) >= 0x10000 {
        // Cache normalized map name per UWorld* so we don't allocate + FMemory::Free an FString 60-144x/s.
        static WORLD_MAP_CACHE: std::sync::Mutex<(usize, String)> = std::sync::Mutex::new((0, String::new()));
        let waddr = world as usize;
        let cached_name = WORLD_MAP_CACHE
            .try_lock()
            .ok()
            .and_then(|g| (g.0 == waddr && !g.1.is_empty()).then(|| g.1.clone()));
        if let Some(name) = cached_name {
            snap.map_name = name;
        } else if let (Some(gmn), Some(free)) = (f.get_map_name, f.free) {
            let mut fs = FString::empty();
            unsafe { gmn(world, &mut fs) };
            let name = read_fstring(&fs);
            if !fs.data.is_null() {
                unsafe { free(fs.data as *mut c_void) };
            }
            if !name.is_empty() {
                let norm = normalize_map_name(&name);
                if let Ok(mut g) = WORLD_MAP_CACHE.try_lock() {
                    *g = (waddr, norm.clone());
                }
                snap.map_name = norm;
            }
        }

        // Exact GPS bounds and built-in map texture fallback from APrimalWorldSettings
        if let Some(gws) = f.get_world_settings {
            let ws = unsafe { gws(world, false, true) };
            if (ws as usize) >= 0x10000 {
                let over: u8 = unsafe { read(ws, APrimalWorldSettings_bOverrideLongitudeAndLatitude) };
                if over != 0 {
                    let lon_scale: f32 = unsafe { read(ws, APrimalWorldSettings_LongitudeScale) };
                    let lat_scale: f32 = unsafe { read(ws, APrimalWorldSettings_LatitudeScale) };
                    let lon_origin: f32 = unsafe { read(ws, APrimalWorldSettings_LongitudeOrigin) };
                    let lat_origin: f32 = unsafe { read(ws, APrimalWorldSettings_LatitudeOrigin) };
                    if lon_scale.is_finite()
                        && lat_scale.is_finite()
                        && lon_scale.abs() > 1.0
                        && lat_scale.abs() > 1.0
                    {
                        snap.gps = GpsConfig {
                            lon_origin,
                            lat_origin,
                            lon_scale,
                            lat_scale,
                            uv_min: [0.0, 0.0],
                            uv_max: [100.0, 100.0],
                        };
                    }
                }
                for tex_off in [
                    APrimalWorldSettings_OverrideUIMapTextureFilled,
                    APrimalWorldSettings_OverrideWeaponMapTextureFilled,
                    APrimalWorldSettings_OverrideUIMapTextureEmpty,
                    APrimalWorldSettings_OverrideUIMapTextureSmall,
                ] {
                    let tex: *const c_void = unsafe { read(ws, tex_off) };
                    if (tex as usize) >= 0x10000 {
                        let res: *const c_void = unsafe { read(tex, UTexture_Resource) };
                        if (res as usize) >= 0x10000 {
                            snap.native_map_tex_res = res as usize;
                            break;
                        }
                    }
                }
            }
        }

        // Day number & NetworkTime from AShooterGameState
        let gs: *const c_void = unsafe { read(world, UWorld_GameState) };
        if (gs as usize) >= 0x10000 {
            let day: i32 = unsafe { read(gs, AShooterGameState_DayNumber) };
            if (0..=1_000_000).contains(&day) {
                snap.day_number = day;
            }
            let nt: f64 = unsafe { read(gs, AShooterGameState_NetworkTime) };
            if nt.is_finite() && nt >= 0.0 {
                snap.network_time = nt;
            }
        }

        // Live survivor biome & temperature (reuses `survivor` resolved above)
        if let Some(gb) = f.get_biome {
            let vol = unsafe { gb(survivor) };
            if (vol as usize) >= 0x10000 {
                let bname = read_fstring(unsafe { (vol as *const u8).add(ABiomeZoneVolume_BiomeZoneName) as *const FString });
                if !bname.is_empty() {
                    snap.biome_name = bname;
                }
            }
        }

        if let Some(gdcm) = f.get_day_cycle {
            let dcm = unsafe { gdcm(world) };
            if (dcm as usize) >= 0x10000 {
                let t: f32 = unsafe { read(dcm, ADayCycleManager_CurrentTime) };
                let ds: f32 = unsafe { read(dcm, ADayCycleManager_DayTimeStart) };
                let de: f32 = unsafe { read(dcm, ADayCycleManager_DayTimeEnd) };
                let rain: u8 = unsafe { read(dcm, ADayCycleManager_bIsRaining) };
                if t.is_finite() && (0.0..=24.5).contains(&t) {
                    snap.time_hours = t % 24.0;
                }
                if ds.is_finite() && (0.0..=24.0).contains(&ds) {
                    snap.day_start = ds;
                }
                if de.is_finite() && (0.0..=24.0).contains(&de) {
                    snap.day_end = de;
                }
                snap.is_raining = rain != 0;
                if let Some(gt) = f.get_temp {
                    let temp = unsafe { gt(dcm, &pos, survivor) };
                    if temp.is_finite() && (-150.0..=250.0).contains(&temp) {
                        snap.temp_c = Some(temp);
                    }
                }
            }
        }
    }

    let (lat, lon) = snap.gps.world_to_lat_lon(pos[0], pos[1]);
    snap.lat = lat;
    snap.lon = lon;
    Some(snap)
}

/// Strips PIE/path prefixes (`UEDPIE_0_TheIsland` or `/Game/Maps/TheIsland`) to a clean map name.
pub fn normalize_map_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let stripped = if let Some(rest) = base.strip_prefix("UEDPIE_") {
        rest.split_once('_').map_or(base, |(_, n)| n)
    } else {
        base
    };
    stripped.split('?').next().unwrap_or(stripped).to_string()
}

/// Formats UE4 `CurrentTime` (`0.0..24.0`) into `HH:MM` and daytime label.
#[cfg_attr(not(test), allow(dead_code))]
pub fn format_clock(time_hours: f32, day_start: f32, day_end: f32, day_number: i32, is_raining: bool) -> String {
    let clamped = time_hours.rem_euclid(24.0);
    let total_mins = (clamped * 60.0).floor() as u32;
    let h = (total_mins / 60) % 24;
    let m = total_mins % 60;
    let is_day = clamped >= day_start && clamped < day_end;
    let phase = if is_raining {
        "Rain"
    } else if is_day {
        "Day"
    } else {
        "Night"
    };
    format!("Day {}  {:02}:{:02}  {}", day_number.max(1), h, m, phase)
}

/// Formats `Lat, Lon` plus optional biome & temperature (`°C` or `°F`).
#[cfg_attr(not(test), allow(dead_code))]
pub fn format_coords_biome(
    lat: f32,
    lon: f32,
    biome: &str,
    temp_c: Option<f32>,
    fahrenheit: bool,
    show_biome: bool,
) -> String {
    let mut s = format!("{lat:04.1}, {lon:04.1}");
    if show_biome && !biome.is_empty() {
        let short: String = biome.chars().take(18).collect();
        s.push_str("  ");
        s.push_str(&short);
    }
    if let Some(c) = temp_c {
        if fahrenheit {
            let f = c * 1.8 + 32.0;
            s.push_str(&format!("  {f:.0}F"));
        } else {
            s.push_str(&format!("  {c:.0}C"));
        }
    }
    s
}

/// Formats the single borderless ARK-native HUD telemetry line shown beneath the minimap
/// (e.g. `54.2, 48.7 · Redwoods · 22°C · Day 42 14:30`).
pub fn format_ark_hud_telemetry(snap: &WorldHudSnapshot, widgets: &WidgetSettings) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    if widgets.show_coords {
        parts.push(format!("{:04.1}, {:04.1}", snap.lat, snap.lon));
    }
    if widgets.show_biome && !snap.biome_name.is_empty() {
        let short: String = snap.biome_name.chars().take(18).collect();
        parts.push(short);
    }
    if widgets.show_temp {
        if let Some(c) = snap.temp_c {
            if widgets.use_fahrenheit {
                parts.push(format!("{:.0}°F", c * 1.8 + 32.0));
            } else {
                parts.push(format!("{:.0}°C", c));
            }
        }
    }
    if widgets.show_clock {
        let clamped = snap.time_hours.rem_euclid(24.0);
        let total_mins = (clamped * 60.0).floor() as u32;
        let h = (total_mins / 60) % 24;
        let m = total_mins % 60;
        let day_txt = if snap.is_raining {
            format!("Day {} {:02}:{:02} Rain", snap.day_number.max(1), h, m)
        } else {
            format!("Day {} {:02}:{:02}", snap.day_number.max(1), h, m)
        };
        parts.push(day_txt);
    }
    parts.join(" · ")
}

/// Draws the ultra-clean borderless ARK-HUD shadowed telemetry line beneath the minimap
/// (zero dark rectangle boxes, zero 5-button webpage strip — matches ARK's native H-key HUD).
#[allow(clippy::too_many_arguments)]
pub fn draw_minimap_widgets(
    ctx: &mut DrawList,
    snap: &WorldHudSnapshot,
    widgets: &WidgetSettings,
    map_x: f32,
    map_bottom_y: f32,
    map_w: f32,
) {
    let line = format_ark_hud_telemetry(snap, widgets);
    if !line.is_empty() {
        let text_y = map_bottom_y + 11.0;
        let (est_w, _) = ctx.measure_text(&line, FontKind::Small, 0.74);
        let half_w = est_w * 0.5;
        let min_cx = half_w + 8.0;
        let max_cx = (ctx.clip_x - half_w - 8.0).max(min_cx);
        let center_x = (map_x + map_w * 0.5).clamp(min_cx, max_cx);
        // Single clean borderless ARK HUD shadowed line centered neatly beneath the minimap.
        ctx.draw_styled_text(
            center_x,
            text_y,
            &line,
            TextStyle::HudShadowed,
            FontKind::Small,
            0.74,
            palette::ARK_UI_TEXT,
            TextAlign::Center,
            true,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_map_names_and_formats_clock_and_coords() {
        assert_eq!(normalize_map_name("/Game/Maps/TheIsland"), "TheIsland");
        assert_eq!(normalize_map_name("UEDPIE_0_Ragnarok?listen"), "Ragnarok");
        assert_eq!(format_clock(14.5, 5.5, 21.5, 14, false), "Day 14  14:30  Day");
        assert_eq!(format_clock(23.25, 5.5, 21.5, 2, false), "Day 2  23:15  Night");
        assert_eq!(format_clock(10.0, 5.5, 21.5, 1, true), "Day 1  10:00  Rain");
        assert_eq!(
            format_coords_biome(54.2, 48.7, "Redwoods", Some(22.0), false, true),
            "54.2, 48.7  Redwoods  22C"
        );
        assert_eq!(
            format_coords_biome(54.2, 48.7, "Redwoods", Some(22.0), true, false),
            "54.2, 48.7  72F"
        );
        // Mounted tribe_id fallback prefers MyTribeData -> PlayerState -> Survivor -> Pawn.
        assert_eq!(resolve_local_tribe_id(100_001, 200_002, 300_003, 400_004), 100_001);
        assert_eq!(resolve_local_tribe_id(0, 200_002, 300_003, 400_004), 200_002);
        assert_eq!(resolve_local_tribe_id(0, 0, 300_003, 400_004), 300_003);
        assert_eq!(resolve_local_tribe_id(0, 0, 0, 400_004), 400_004);
        assert_eq!(resolve_local_tribe_id(0, 10, 20, 30), 0);
    }
}

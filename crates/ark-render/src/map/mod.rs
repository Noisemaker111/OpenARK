//! Native custom in-game map, compact top-right minimap, stock `ToggleMap` suppression,
//! walk-while-map-is-open `FWindowsApplication::ProcessMessage` routing, and hot-swap cleanup.

pub mod atlas;
pub mod coords;
pub mod protocol;
pub mod regions;
pub mod settings;
pub mod tiles;
pub mod ui;

use crate::hud::beacons::{
    DeathWaypointState, decode_death_wp_msg, draw_world_waypoints, poll_client_death,
};
use crate::hud::canvas::CanvasCtx;
use crate::hud::draw_cmd::DrawList;
use crate::hud::esp::{
    LivePlayerEntry, ServerPlayerVisibility, decode_players_msg, draw_friendly_esp,
};
use crate::hud::inspect::{InspectChunkAssembler, Preview3DHost, parse_inspect_json};
use crate::hud::modals::{MapBedPin, decode_beds_msg, read_cached_spawn_points};
use crate::hud::widgets::{WorldHudSnapshot, read_world_snapshot};
use crate::map::protocol::{
    DrawStroke, MapEntityPin, Waypoint, decode_draw_msg, decode_entities_msg, decode_waypoint_msg,
    is_steam_friend, load_local_map_data, save_local_map_data,
};
use crate::map::ui::{MapDrawExtras, MapUiState, UiAction, UiEvent};
use crate::ue::sym;
use core::ffi::c_void;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

// PDB-verified symbols & RIP-independent prologues (ShooterGame.exe)
const SYM_TOGGLE_MAP: &str = "?ToggleMap@AShooterPlayerController@@QEAAXXZ";
const PROLOGUE_TOGGLE_MAP: [u8; 20] = [
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x18, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x84,
    0x24, 0x20, 0x01, 0x00, 0x00,
];

const SYM_PROCESS_MESSAGE: &str = "?ProcessMessage@FWindowsApplication@@IEAAHPEAUHWND__@@I_K_J@Z";
const PROLOGUE_PROCESS_MESSAGE: [u8; 16] = [
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41,
    0x57,
];

const SYM_SET_IGNORE_LOOK: &str = "?SetIgnoreLookInput@APlayerController@@UEAAX_N@Z";

type ToggleMapFn = unsafe extern "system" fn(*mut c_void);
type ProcessMessageFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, usize, isize) -> i32;
type SetIgnoreLookFn = unsafe extern "system" fn(*mut c_void, bool);

// Win32 message & key constants
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_MBUTTONUP: u32 = 0x0208;
const WM_MOUSEWHEEL: u32 = 0x020A;

const VK_BACK: usize = 0x08;
const VK_RETURN: usize = 0x0D;
const VK_SHIFT: usize = 0x10;
const VK_MENU: i32 = 0x12; // Alt key
const VK_ESCAPE: usize = 0x1B;
#[cfg(test)]
const VK_SPACE: usize = 0x20;
const VK_LSHIFT: usize = 0xA0;
const VK_RSHIFT: usize = 0xA1;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(vkey: i32) -> i16;
    fn ClipCursor(rect: *const c_void) -> i32;
}

struct HookFns {
    orig_toggle_map: Option<ToggleMapFn>,
    orig_process_msg: Option<ProcessMessageFn>,
    set_ignore_look: Option<SetIgnoreLookFn>,
}

static HOOKS: OnceLock<HookFns> = OnceLock::new();
static ORIG_TOGGLE_MAP_SLOT: AtomicUsize = AtomicUsize::new(0);
static ORIG_PROCESS_MSG_SLOT: AtomicUsize = AtomicUsize::new(0);
static INTERACTIVE_FLAG: AtomicBool = AtomicBool::new(false);
static TEXT_FOCUS_FLAG: AtomicBool = AtomicBool::new(false);

struct MapRuntime {
    ui: MapUiState,
    active_map: String,
    waypoints: Vec<Waypoint>,
    strokes: Vec<DrawStroke>,
    entities: Vec<MapEntityPin>,
    death_state: DeathWaypointState,
    beds: Vec<MapBedPin>,
    has_server_beds: bool,
    live_players: Vec<LivePlayerEntry>,
    server_policy: ServerPlayerVisibility,
    server_admin: bool,
    inspect_assembler: InspectChunkAssembler,
    preview_3d: Preview3DHost,
    events: VecDeque<UiEvent>,
    outbox: VecDeque<String>,
    last_snap: WorldHudSnapshot,
    ignore_look_applied: bool,
    last_pc: usize,
    zoom_in_was_down: bool,
    zoom_out_was_down: bool,
    tab_was_down: bool,
    terrain_key_was_down: bool,
    alt_m_was_down: bool,
    pending_save_settings: bool,
    started_at: Instant,
    last_frame_at: Instant,
}

impl Default for MapRuntime {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            ui: MapUiState::default(),
            active_map: String::new(),
            waypoints: Vec::new(),
            strokes: Vec::new(),
            entities: Vec::new(),
            death_state: DeathWaypointState::default(),
            beds: Vec::new(),
            has_server_beds: false,
            live_players: Vec::new(),
            server_policy: ServerPlayerVisibility::Tribe,
            server_admin: false,
            inspect_assembler: InspectChunkAssembler::default(),
            preview_3d: Preview3DHost::default(),
            events: VecDeque::new(),
            outbox: VecDeque::new(),
            last_snap: WorldHudSnapshot::default(),
            ignore_look_applied: false,
            last_pc: 0,
            zoom_in_was_down: false,
            zoom_out_was_down: false,
            tab_was_down: false,
            terrain_key_was_down: false,
            alt_m_was_down: false,
            pending_save_settings: false,
            started_at: now,
            last_frame_at: now,
        }
    }
}

static RUNTIME: OnceLock<Mutex<MapRuntime>> = OnceLock::new();

fn runtime() -> &'static Mutex<MapRuntime> {
    RUNTIME.get_or_init(|| Mutex::new(MapRuntime::default()))
}

/// True while our interactive full-map cursor is active (used by `pings.rs` to suppress world trace).
pub fn is_interactive_open() -> bool {
    crate::hud::custom_map_ui_enabled() && INTERACTIVE_FLAG.load(Ordering::Acquire)
}

/// Pure policy deciding whether `AShooterPlayerController::ToggleMap` should open our custom
/// full map instead of letting vanilla ARK's `M` map run untouched.
pub fn should_intercept_toggle_map(map_ui_enabled: bool, fullmap_enabled: bool) -> bool {
    map_ui_enabled && fullmap_enabled
}

/// Installs `FWindowsApplication::ProcessMessage` (always needed for `focusfix` Alt-Tab /
/// click-to-focus) and, ONLY when `hud::custom_map_ui_enabled()` is opted in, `ToggleMap` + tiles.
pub fn install() {
    let map_ui = crate::hud::custom_map_ui_enabled();
    if map_ui {
        tiles::init();
    }

    let set_ignore_look = if map_ui {
        sym(SYM_SET_IGNORE_LOOK).map(|a| unsafe { std::mem::transmute(a) })
    } else {
        None
    };

    let orig_toggle_map = if map_ui {
        sym(SYM_TOGGLE_MAP).and_then(|addr| unsafe {
            match crate::host::hook_detour(
                addr,
                &PROLOGUE_TOGGLE_MAP,
                toggle_map_hook as ToggleMapFn as usize,
                &ORIG_TOGGLE_MAP_SLOT,
            ) {
                Ok(tramp) => {
                    crate::log("map: hooked AShooterPlayerController::ToggleMap (paper map suppressed)");
                    Some(std::mem::transmute(tramp))
                }
                Err(e) => {
                    crate::log(&format!("map: ToggleMap detour failed: {e}"));
                    None
                }
            }
        })
    } else {
        None
    };

    let orig_process_msg = sym(SYM_PROCESS_MESSAGE).and_then(|addr| unsafe {
        match crate::host::hook_detour(
            addr,
            &PROLOGUE_PROCESS_MESSAGE,
            process_message_hook as ProcessMessageFn as usize,
            &ORIG_PROCESS_MSG_SLOT,
        ) {
            Ok(tramp) => {
                if map_ui {
                    crate::log("map: hooked FWindowsApplication::ProcessMessage (walk-while-map-open + focusfix active)");
                } else {
                    crate::log("map: hooked FWindowsApplication::ProcessMessage (focusfix active; custom map UI gated off)");
                }
                Some(std::mem::transmute(tramp))
            }
            Err(e) => {
                crate::log(&format!("map: ProcessMessage detour failed: {e}"));
                None
            }
        }
    });

    let _ = HOOKS.set(HookFns { orig_toggle_map, orig_process_msg, set_ignore_look });
}

/// Detour for `AShooterPlayerController::ToggleMap`: opens/closes our transparent custom full map
/// instead of raising the character's hand/paper map when custom full map is enabled.
unsafe extern "system" fn toggle_map_hook(pc: *mut c_void) {
    let cfg = settings::snapshot();
    if !should_intercept_toggle_map(crate::hud::custom_map_ui_enabled(), cfg.fullmap.enabled) {
        if let Some(orig) = HOOKS.get().and_then(|h| h.orig_toggle_map) {
            unsafe { orig(pc) };
        }
        return;
    }
    // Let `Alt+M` cleanly toggle minimap unlock without opening/closing the full map.
    if unsafe { (GetAsyncKeyState(VK_MENU) as u16 & 0x8000) != 0 } {
        return;
    }
    if let Ok(mut rt) = runtime().lock() {
        if rt.ui.minimap_unlocked {
            rt.ui.lock_minimap();
            rt.pending_save_settings = true;
        }
        rt.ui.full_open = !rt.ui.full_open;
        if rt.ui.full_open {
            rt.ui.interactive = cfg.fullmap.open_interactive;
            let [pu, pv] = rt.last_snap.gps.world_to_uv(rt.last_snap.player_pos[0], rt.last_snap.player_pos[1]);
            rt.ui.pan_u = pu;
            rt.ui.pan_v = pv;
            rt.ui.clamp_pan();
        } else {
            rt.ui.interactive = false;
            rt.ui.text_focus = ui::TextFocus::None;
            rt.ui.dragging_pan = false;
            rt.ui.active_stroke.clear();
        }
        sync_atomic_flags(&rt.ui);
    }
}

/// Selective input routing policy (pure function, offline unit-testable).
/// Returns `true` when the message should be consumed by our interactive map UI and NOT forwarded
/// to ARK. Movement & flying keys (`W`, `A`, `S`, `D`, `Space`, `Shift`, `C`, `E`) ALWAYS pass
/// through to ARK whenever no text field has keyboard focus, and nothing is consumed while ARK
/// does not hold Windows foreground focus (prevents stealing click-to-focus after Alt-Tab).
pub fn should_consume_window_message(
    msg: u32,
    wparam: usize,
    interactive_open: bool,
    text_focused: bool,
    has_focus: bool,
) -> bool {
    if !has_focus || !interactive_open {
        return false;
    }
    match msg {
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP
        | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MOUSEWHEEL => true,
        WM_KEYDOWN | WM_KEYUP => {
            if wparam == VK_ESCAPE {
                return true;
            }
            if text_focused {
                return true;
            }
            // Never consume WASD, Space, Shift, C, E, or any movement/flyer controls!
            false
        }
        WM_CHAR => text_focused,
        _ => false,
    }
}

unsafe extern "system" fn process_message_hook(
    this: *mut c_void,
    hwnd: *mut c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> i32 {
    crate::focusfix::note_window(hwnd);
    if msg == crate::focusfix::WM_MOUSEACTIVATE {
        crate::focusfix::on_mouse_activate(hwnd);
    }
    if crate::hud::custom_map_ui_enabled() {
        let interactive = INTERACTIVE_FLAG.load(Ordering::Acquire);
        let text_focus = TEXT_FOCUS_FLAG.load(Ordering::Acquire);
        let has_focus = crate::ue::ark_has_focus();

        if should_consume_window_message(msg, wparam, interactive, text_focus, has_focus) {
            if let Ok(mut rt) = runtime().lock() {
                let lx = (lparam & 0xFFFF) as i16 as f32;
                let ly = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                match msg {
                    WM_MOUSEMOVE => rt.events.push_back(UiEvent::MouseMove { x: lx, y: ly }),
                    WM_LBUTTONDOWN => {
                        let shift = unsafe {
                            (GetAsyncKeyState(VK_SHIFT as i32) as u16 & 0x8000) != 0
                                || (GetAsyncKeyState(VK_LSHIFT as i32) as u16 & 0x8000) != 0
                                || (GetAsyncKeyState(VK_RSHIFT as i32) as u16 & 0x8000) != 0
                        };
                        rt.events.push_back(UiEvent::LeftDown { x: lx, y: ly, shift });
                    }
                    WM_LBUTTONUP => rt.events.push_back(UiEvent::LeftUp { x: lx, y: ly }),
                    WM_RBUTTONDOWN => rt.events.push_back(UiEvent::RightDown { x: lx, y: ly }),
                    WM_MBUTTONDOWN => rt.events.push_back(UiEvent::MiddleDown { x: lx, y: ly }),
                    WM_MOUSEWHEEL => {
                        let delta = ((wparam >> 16) & 0xFFFF) as i16 as i32;
                        let [cx, cy] = rt.ui.cursor;
                        rt.events.push_back(UiEvent::Wheel { x: cx, y: cy, delta });
                    }
                    WM_KEYDOWN => {
                        if wparam == VK_ESCAPE {
                            let was_unlocked = rt.ui.minimap_unlocked;
                            if !rt.ui.handle_escape() {
                                rt.ui.full_open = false;
                                rt.ui.interactive = false;
                                rt.ui.dragging_pan = false;
                                rt.ui.active_stroke.clear();
                            }
                            if was_unlocked && !rt.ui.minimap_unlocked {
                                rt.pending_save_settings = true;
                            }
                            sync_atomic_flags(&rt.ui);
                        } else if wparam == VK_BACK {
                            rt.events.push_back(UiEvent::Backspace);
                        } else if wparam == VK_RETURN {
                            rt.events.push_back(UiEvent::Enter);
                        }
                    }
                    WM_CHAR => {
                        if let Some(ch) = char::from_u32(wparam as u32) {
                            rt.events.push_back(UiEvent::Char(ch));
                        }
                    }
                    _ => {}
                }
            }
            return 0;
        }
    }

    if let Some(orig) = HOOKS.get().and_then(|h| h.orig_process_msg) {
        unsafe { orig(this, hwnd, msg, wparam, lparam) }
    } else {
        0
    }
}

fn sync_atomic_flags(ui: &MapUiState) {
    INTERACTIVE_FLAG.store(ui.is_cursor_active(), Ordering::Release);
    TEXT_FOCUS_FLAG.store(ui.wants_text_input(), Ordering::Release);
}

fn map_data_path(map_name: &str) -> PathBuf {
    crate::exe_dir()
        .join("ark-payload")
        .join("map-data")
        .join(format!("{}.json", tiles::sanitize_map_slug(map_name)))
}

/// Runs every game tick (works both online AND offline/singleplayer) to sync `SetIgnoreLookInput`
/// and handle Zoom In/Out (`[`/`]`, `-`/`=`) and Glance/Interactive (`Tab`) keybinds.
pub fn tick_local(live_pc: Option<*mut c_void>) {
    if !crate::hud::custom_map_ui_enabled() {
        return;
    }
    let Some(pc) = live_pc else {
        if let Ok(mut rt) = runtime().lock() {
            if rt.ui.full_open || rt.ui.minimap_unlocked {
                rt.ui.full_open = false;
                rt.ui.interactive = false;
                rt.ui.lock_minimap();
                sync_atomic_flags(&rt.ui);
            }
            rt.ignore_look_applied = false;
            rt.last_pc = 0;
        }
        return;
    };

    let cfg = settings::snapshot();
    let mut rt = match runtime().lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    rt.last_pc = pc as usize;

    // Sync `SetIgnoreLookInput` ONLY (never `SetIgnoreMoveInput` so WASD/Space/Shift/flying work!).
    let want_ignore_look = rt.ui.is_cursor_active();
    if want_ignore_look != rt.ignore_look_applied {
        if let Some(f) = HOOKS.get().and_then(|h| h.set_ignore_look) {
            unsafe { f(pc, want_ignore_look) };
        }
        if want_ignore_look {
            unsafe { ClipCursor(std::ptr::null()) };
        }
        rt.ignore_look_applied = want_ignore_look;
    }

    if rt.ui.wants_text_input() || !crate::ue::ark_has_focus() {
        return;
    }

    let key_down = |vk: i32| vk > 0 && unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 };

    // Non-conflicting `Alt+M` hotkey to toggle Minimap Unlock / Lock mode.
    let alt_m_down = key_down(VK_MENU) && key_down(b'M' as i32);
    let alt_m_pressed = alt_m_down && !rt.alt_m_was_down;
    rt.alt_m_was_down = alt_m_down;
    if alt_m_pressed {
        if rt.ui.minimap_unlocked {
            rt.ui.lock_minimap();
            rt.pending_save_settings = true;
        } else {
            if !cfg.minimap.enabled {
                settings::update(|s| s.minimap.enabled = true);
            }
            rt.ui.unlock_minimap();
        }
        sync_atomic_flags(&rt.ui);
    }

    // Toggle Interactive Cursor <-> Glance/Walk mode while full map stays open (`Tab`).
    let tab_down = rt.ui.full_open && key_down(cfg.fullmap.interactive_toggle_vk);
    let tab_pressed = tab_down && !rt.tab_was_down;
    rt.tab_was_down = tab_down;
    if tab_pressed {
        rt.ui.interactive = !rt.ui.interactive;
        if !rt.ui.interactive {
            rt.ui.text_focus = ui::TextFocus::None;
            rt.ui.dragging_pan = false;
        }
        sync_atomic_flags(&rt.ui);
    }

    // Quiet `T` hotkey to toggle Stylized / Terrain imagery while the full map is open.
    let t_down = rt.ui.full_open && key_down(b'T' as i32);
    let t_pressed = t_down && !rt.terrain_key_was_down;
    rt.terrain_key_was_down = t_down;
    if t_pressed {
        settings::update(|s| {
            let next = match s.fullmap.imagery {
                settings::MapImageryMode::Stylized => settings::MapImageryMode::Terrain,
                settings::MapImageryMode::Terrain => settings::MapImageryMode::Stylized,
            };
            s.fullmap.imagery = next;
            s.minimap.imagery = next;
        });
    }

    // Zoom In / Zoom Out keybinds (`[` / `]` and `-` / `=`) for Full Map or Minimap.
    let zi = key_down(cfg.fullmap.zoom_in_vk) || key_down(cfg.fullmap.alt_zoom_in_vk);
    let zo = key_down(cfg.fullmap.zoom_out_vk) || key_down(cfg.fullmap.alt_zoom_out_vk);
    let zi_pressed = zi && !rt.zoom_in_was_down;
    let zo_pressed = zo && !rt.zoom_out_was_down;
    rt.zoom_in_was_down = zi;
    rt.zoom_out_was_down = zo;

    if zi_pressed {
        if rt.ui.full_open {
            rt.ui.zoom_fullmap(1.25);
        } else {
            settings::update(|s| s.minimap.zoom = (s.minimap.zoom * 1.25).clamp(1.0, 12.0));
        }
    } else if zo_pressed {
        if rt.ui.full_open {
            rt.ui.zoom_fullmap(0.8);
        } else {
            settings::update(|s| s.minimap.zoom = (s.minimap.zoom * 0.8).clamp(1.0, 12.0));
        }
    }
}

/// Flushes queued `livemods` map wire messages when connected to a cluster server.
pub fn tick_server(mut send: impl FnMut(&str)) {
    if !crate::hud::custom_map_ui_enabled() {
        return;
    }
    let msgs: Vec<String> = match runtime().lock() {
        Ok(mut rt) => rt.outbox.drain(..).collect(),
        Err(_) => return,
    };
    for m in msgs {
        send(&m);
    }
}

/// Handles incoming `livemods` map messages (`mapwp`/`wp_set`, `mapwp_del`/`wp_del`,
/// `mapdraw`/`draw_add`, `mapdraw_del`/`draw_del`, `allies`, `entities`).
pub fn on_message(verb: &str, arg: &str) {
    let mut rt = match runtime().lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    match verb {
        "mapwp" | "wp_set" => {
            if let Some(wp) = decode_waypoint_msg(arg) {
                if let Some(existing) = rt.waypoints.iter_mut().find(|w| w.id == wp.id) {
                    *existing = wp;
                } else {
                    rt.waypoints.push(wp);
                }
            }
        }
        "mapwp_del" | "wp_del" => {
            let id = arg.trim();
            if !id.is_empty() {
                rt.waypoints.retain(|w| w.id != id);
            }
        }
        "mapdraw" | "draw_add" => {
            if let Some(st) = decode_draw_msg(arg) {
                if let Some(existing) = rt.strokes.iter_mut().find(|s| s.id == st.id) {
                    *existing = st;
                } else {
                    rt.strokes.push(st);
                }
            }
        }
        "mapdraw_del" | "draw_del" => {
            let id = arg.trim();
            if !id.is_empty() {
                rt.strokes.retain(|s| s.id != id);
            }
        }
        "allies" | "entities" => {
            rt.entities = decode_entities_msg(arg);
        }
        "death_wp" => {
            if let Some((id, world, bag_id, exp)) = decode_death_wp_msg(arg) {
                rt.death_state.on_death(id, world, 0.0, bag_id, exp);
            }
        }
        "death_wp_clear" => {
            rt.death_state.clear_by_id(arg.trim());
        }
        "mapbeds" | "beds" => {
            rt.beds = decode_beds_msg(arg);
            rt.has_server_beds = true;
        }
        "mapplayers" | "plist" => {
            let local_tribe = rt.last_snap.tribe_id;
            rt.live_players = decode_players_msg(arg, local_tribe);
        }
        "map_policy" => {
            rt.server_policy = ServerPlayerVisibility::parse(arg);
        }
        "admin" => {
            let t = arg.trim();
            rt.server_admin = t == "1" || t.eq_ignore_ascii_case("true");
        }
        "inspect_data" | "inspect_res" => {
            if let Some(loadout) = parse_inspect_json(arg) {
                if loadout.mount.is_some() {
                    rt.ui.inspect.view_mode = crate::hud::inspect::InspectViewMode::Mount;
                }
                rt.ui.inspect.loadout = Some(loadout);
            }
        }
        "inspect_part" => {
            if let Some(joined) = rt.inspect_assembler.push_part(arg) {
                if let Some(loadout) = parse_inspect_json(&joined) {
                    if loadout.mount.is_some() {
                        rt.ui.inspect.view_mode = crate::hud::inspect::InspectViewMode::Mount;
                    }
                    rt.ui.inspect.loadout = Some(loadout);
                }
            }
        }
        _ => {}
    }
}

/// Draws world-space waypoints (light beams, through-walls markers, guiding arrows),
/// distance-scaled friendly ESP, minimap, HUD widgets, full map, and modals inside `AShooterHUD::DrawHUD`.
pub fn draw_on_hud(ctx: &CanvasCtx, pc: *mut c_void) {
    if !crate::hud::custom_map_ui_enabled() {
        return;
    }
    let Some(snap) = (unsafe { read_world_snapshot(pc) }) else {
        return;
    };
    let mut cfg = settings::snapshot();
    let atlas = atlas::get_or_fetch(&snap.map_name);
    let pings = crate::pings::active_pings();

    let mut rt = match runtime().lock() {
        Ok(g) => g,
        Err(_) => return,
    };

    let now = Instant::now();
    let dt_s = now.duration_since(rt.last_frame_at).as_secs_f32().clamp(0.001, 0.1);
    rt.last_frame_at = now;
    let time_s = now.duration_since(rt.started_at).as_secs_f32();

    // Load per-map local waypoints & drawings when entering a new map.
    if rt.active_map != snap.map_name {
        rt.active_map = snap.map_name.clone();
        let (wps, drws) = load_local_map_data(&map_data_path(&snap.map_name));
        rt.waypoints = wps;
        rt.strokes = drws;
        rt.ui.selected_wp_id = None;
        rt.beds.clear();
        rt.has_server_beds = false;
    }
    rt.last_snap = snap.clone();

    // Poll client-side death hook / LastDeathLocation + proximity auto-clear fallback.
    unsafe { poll_client_death(pc, &mut rt.death_state) };
    rt.death_state.tick_proximity_autoclear(snap.player_pos, true, dt_s);

    // Fallback to client `CachedSpawnPointInfos` when server hasn't sent `mapbeds`.
    if !rt.has_server_beds && rt.ui.full_open {
        let cached = unsafe { read_cached_spawn_points(pc, snap.network_time) };
        if !cached.is_empty() {
            rt.beds = cached;
        }
    }

    // Build combined waypoint view including active Death Skull waypoint.
    let mut all_waypoints = rt.waypoints.clone();
    if let Some(death_wp) = rt.death_state.as_waypoint(snap.steam_id, snap.tribe_id) {
        all_waypoints.push(death_wp);
    }

    // Drain queued UI input events on Game Thread.
    let queued: Vec<UiEvent> = rt.events.drain(..).collect();
    let mut actions = Vec::new();
    for ev in queued {
        let MapRuntime { ui, strokes, beds, live_players, .. } = &mut *rt;
        actions.extend(ui.handle_event_with_settings(
            ev,
            &mut cfg,
            &snap,
            &atlas,
            &mut all_waypoints,
            strokes,
            beds,
            live_players,
        ));
    }

    // Sync non-death waypoint mutations back into persistent `rt.waypoints`.
    rt.waypoints = all_waypoints.iter().filter(|w| !w.is_death).cloned().collect();

    let mut persist = false;
    let mut cfg_dirty_mem = false;
    let mut cfg_persist_disk = std::mem::take(&mut rt.pending_save_settings);
    for act in actions {
        match act {
            UiAction::SendWire(msg) => rt.outbox.push_back(msg),
            UiAction::PersistLocalData => persist = true,
            UiAction::QueueWorldPing(pos) => crate::pings::queue_world_ping(pos),
            UiAction::CloseFullMap => {
                rt.ui.full_open = false;
                rt.ui.interactive = false;
                rt.ui.text_focus = ui::TextFocus::None;
                rt.ui.dragging_pan = false;
                rt.ui.active_stroke.clear();
                rt.ui.suicide_modal.cancel();
                rt.ui.bed_modal.close();
                rt.ui.player_menu.close();
            }
            UiAction::ToggleInteractive => {
                rt.ui.interactive = !rt.ui.interactive;
                if !rt.ui.interactive {
                    rt.ui.text_focus = ui::TextFocus::None;
                    rt.ui.dragging_pan = false;
                }
            }
            UiAction::DismissDeathWaypoint => {
                rt.death_state.dismiss();
            }
            UiAction::ToggleDeathDisplay(flag) => {
                if let Some(rec) = &mut rt.death_state.active {
                    rec.display.toggle(flag);
                }
            }
            UiAction::CloseInspect => {
                rt.preview_3d.cleanup();
            }
            UiAction::MinimapSettingsChanged => {
                cfg_dirty_mem = true;
            }
            UiAction::SaveMinimapSettings => {
                cfg_persist_disk = true;
            }
        }
    }
    if cfg_persist_disk {
        settings::save_all(cfg.clone());
    } else if cfg_dirty_mem {
        settings::set_in_memory(cfg.clone());
    }
    sync_atomic_flags(&rt.ui);

    if persist {
        let path = map_data_path(&snap.map_name);
        let my_id = snap.steam_id;
        let local_wps: Vec<Waypoint> = rt.waypoints.iter().filter(|w| w.owner_steam_id == my_id).cloned().collect();
        let local_drws: Vec<DrawStroke> = rt.strokes.iter().filter(|s| s.owner_steam_id == my_id).cloned().collect();
        let _ = save_local_map_data(&path, &local_wps, &local_drws);
    }

    // Re-sync death waypoint into render slice after actions
    all_waypoints.retain(|w| !w.is_death);
    if let Some(death_wp) = rt.death_state.as_waypoint(snap.steam_id, snap.tribe_id) {
        all_waypoints.push(death_wp);
    }

    let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);

    // 1. World-space overlays (behind map panels): vertical sky light beams, world markers, guiding arrows, & friendly ESP
    if let Some(vp) = ctx.view_projection_matrix() {
        draw_world_waypoints(
            &mut list,
            &all_waypoints,
            snap.player_pos,
            snap.camera_pitch_deg,
            snap.camera_yaw_deg,
            &vp,
            time_s,
        );
        draw_friendly_esp(
            &mut list,
            &rt.live_players,
            snap.steam_id,
            snap.tribe_id,
            snap.player_pos,
            &vp,
            rt.server_policy,
            cfg.player_overlay_mode,
        );
    }

    // 2. Minimap, HUD widgets, full map, and modals
    let MapRuntime {
        ui,
        strokes,
        entities,
        beds,
        live_players,
        preview_3d,
        server_policy,
        server_admin,
        ..
    } = &mut *rt;
    let inspect_rt_res = if ui.inspect.open {
        unsafe { tick_inspect_3d_preview(pc, preview_3d, &ui.inspect, dt_s) }
    } else {
        0
    };
    let extras = MapDrawExtras {
        beds,
        live_players,
        server_policy: *server_policy,
        is_admin: *server_admin || snap.is_admin,
        inspect_rt_res,
        force_map_tile_tex: None,
    };
    ui.draw_to_list(
        &mut list,
        &snap,
        &cfg,
        &atlas,
        &pings,
        &all_waypoints,
        strokes,
        entities,
        &extras,
        &is_steam_friend,
    );
    ctx.submit_draw_list(&list);
}

/// Drives the isolated live animated 3D `UPreviewImage` scene on the Game Thread while the
/// Inspect panel is open, resolving the survivor mesh + optional shoulder pet / mount mesh.
///
/// # Safety
/// Must only be called on the Game Thread with a valid `AShooterPlayerController*`.
unsafe fn tick_inspect_3d_preview(
    pc: *mut c_void,
    host: &mut Preview3DHost,
    inspect: &crate::hud::inspect::InspectPanelState,
    dt_s: f32,
) -> usize {
    use crate::game::field::{ACharacter_Mesh, APrimalCharacter_MountedDino, AShooterCharacter_RidingDino};
    type GetWorldFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
    type GetPlayerCharFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
    type WeakGetFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;

    static SYMS: OnceLock<(Option<GetWorldFn>, Option<GetPlayerCharFn>, Option<WeakGetFn>)> = OnceLock::new();
    let &(get_world, get_char, weak_get) = SYMS.get_or_init(|| unsafe {
        (
            sym("?GetWorld@AActor@@UEBAPEAVUWorld@@XZ").map(|a| std::mem::transmute(a)),
            sym("?GetPlayerCharacter@AShooterPlayerController@@QEBAPEAVAShooterCharacter@@XZ")
                .map(|a| std::mem::transmute(a)),
            sym("?Get@FWeakObjectPtr@@QEBAPEAVUObject@@XZ").map(|a| std::mem::transmute(a)),
        )
    });
    let Some(gw) = get_world else {
        return host.render_target_res();
    };
    let world = unsafe { gw(pc) };
    if (world as usize) < 0x10000 {
        return host.render_target_res();
    }
    let survivor = get_char
        .map(|g| unsafe { g(pc) })
        .filter(|p| (*p as usize) >= 0x10000)
        .unwrap_or_else(|| crate::ue::pawn_of(pc));
    if (survivor as usize) < 0x10000 {
        return host.render_target_res();
    }
    let primary_mesh: *mut c_void = unsafe { crate::ue::read(survivor, ACharacter_Mesh) };
    let extra_mesh = weak_get.and_then(|wg| {
        let field_off = if inspect.view_mode == crate::hud::inspect::InspectViewMode::Mount {
            AShooterCharacter_RidingDino
        } else {
            APrimalCharacter_MountedDino
        };
        let dino = unsafe { wg((survivor as *const u8).add(field_off).cast()) };
        if (dino as usize) >= 0x10000 {
            let m: *mut c_void = unsafe { crate::ue::read(dino, ACharacter_Mesh) };
            ((m as usize) >= 0x10000).then_some(m)
        } else {
            None
        }
    });
    unsafe {
        host.update_and_tick(
            world,
            primary_mesh,
            extra_mesh,
            inspect.orbit_yaw_deg,
            inspect.orbit_pitch_deg,
            inspect.zoom_dist,
            dt_s,
        )
    }
}

/// Clears server-session pins & shared items on disconnect.
pub fn forget() {
    crate::hud::beacons::forget();
    if let Ok(mut rt) = runtime().lock() {
        rt.entities.clear();
        rt.beds.clear();
        rt.has_server_beds = false;
        rt.live_players.clear();
        rt.server_admin = false;
        rt.death_state.dismiss();
        rt.preview_3d.cleanup();
        rt.ui.inspect.close();
        rt.ui.suicide_modal.cancel();
        rt.ui.bed_modal.close();
        rt.ui.player_menu.close();
        rt.outbox.clear();
        let my_id = rt.last_snap.steam_id;
        rt.waypoints.retain(|w| w.owner_steam_id == my_id);
        rt.strokes.retain(|s| s.owner_steam_id == my_id);
    }
}

/// Full hot-swap cleanup called in `ark_payload_deactivate_v1`.
/// Restores `SetIgnoreLookInput(false)`, releases `ClipCursor`, cleans up `UPreviewImage`,
/// clears `RF_RootSet` pins on transient map textures, and resets interactive state cleanly.
pub fn on_deactivate() {
    INTERACTIVE_FLAG.store(false, Ordering::Release);
    TEXT_FOCUS_FLAG.store(false, Ordering::Release);
    crate::hud::beacons::forget();
    if let Ok(mut rt) = runtime().lock() {
        if rt.ignore_look_applied && rt.last_pc >= 0x10000 {
            if let Some(f) = HOOKS.get().and_then(|h| h.set_ignore_look) {
                unsafe { f(rt.last_pc as *mut c_void, false) };
            }
        }
        unsafe { ClipCursor(std::ptr::null()) };
        rt.ignore_look_applied = false;
        rt.preview_3d.cleanup();
        rt.ui.full_open = false;
        rt.ui.interactive = false;
        rt.ui.lock_minimap();
        rt.pending_save_settings = false;
        rt.ui.text_focus = ui::TextFocus::None;
        rt.ui.dragging_pan = false;
        rt.ui.active_stroke.clear();
        rt.ui.suicide_modal.cancel();
        rt.ui.bed_modal.close();
        rt.ui.player_menu.close();
        rt.ui.inspect.close();
        rt.events.clear();
        rt.outbox.clear();
    }
    tiles::release_all();
    crate::hud::ark_ui::on_deactivate();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_message_lets_wasd_space_shift_c_pass_through_while_consuming_mouse() {
        // Closed map: nothing consumed.
        assert!(!should_consume_window_message(WM_LBUTTONDOWN, 0, false, false, true));
        assert!(!should_consume_window_message(WM_KEYDOWN, b'W' as usize, false, false, true));

        // Unfocused ARK window: NEVER consume clicks or keys even if interactive map is open!
        assert!(!should_consume_window_message(WM_LBUTTONDOWN, 0, true, false, false));
        assert!(!should_consume_window_message(WM_RBUTTONDOWN, 0, true, false, false));
        assert!(!should_consume_window_message(WM_MOUSEMOVE, 0, true, false, false));
        assert!(!should_consume_window_message(WM_KEYDOWN, VK_ESCAPE, true, false, false));
        assert!(!should_consume_window_message(WM_CHAR, b'a' as usize, true, true, false));

        // Open interactive map (focused, no text box focused): mouse & Escape consumed; movement passes through!
        assert!(should_consume_window_message(WM_MOUSEMOVE, 0, true, false, true));
        assert!(should_consume_window_message(WM_LBUTTONDOWN, 0, true, false, true));
        assert!(should_consume_window_message(WM_RBUTTONDOWN, 0, true, false, true));
        assert!(should_consume_window_message(WM_MOUSEWHEEL, 0, true, false, true));
        assert!(should_consume_window_message(WM_KEYDOWN, VK_ESCAPE, true, false, true));

        for mv in [b'W' as usize, b'A' as usize, b'S' as usize, b'D' as usize, VK_SPACE, VK_SHIFT, VK_LSHIFT, b'C' as usize, b'E' as usize] {
            assert!(!should_consume_window_message(WM_KEYDOWN, mv, true, false, true), "key {mv:#x} must pass through to ARK");
            assert!(!should_consume_window_message(WM_KEYUP, mv, true, false, true), "key up {mv:#x} must pass through to ARK");
        }

        // Open interactive map WITH text focus (search / waypoint rename): text keys consumed.
        assert!(should_consume_window_message(WM_CHAR, b'a' as usize, true, true, true));
        assert!(should_consume_window_message(WM_KEYDOWN, VK_BACK, true, true, true));
    }

    #[test]
    fn incoming_wire_messages_update_waypoints_drawings_and_entities() {
        on_message("wp_set", "wp_test1|76561198000000009|Bob|tribe|metal|FFB020|1000|-2000|300|0|Metal Cave|50001");
        on_message("draw_add", "drw_test1|76561198000000009|Bob|all|52B788|3.0|1000,2000;3000,4000|50001");
        on_message("entities", "Alice|100|200|45|0|tribe;Rex|400|500|0|0|tame;MainBed|0|0|0|0|bed");

        {
            let rt = runtime().lock().unwrap();
            assert!(rt.waypoints.iter().any(|w| w.id == "wp_test1" && w.name == "Metal Cave"));
            assert!(rt.strokes.iter().any(|s| s.id == "drw_test1" && s.points.len() == 2));
            assert_eq!(rt.entities.len(), 3);
        }

        on_message("wp_del", "wp_test1");
        on_message("draw_del", "drw_test1");
        {
            let rt = runtime().lock().unwrap();
            assert!(!rt.waypoints.iter().any(|w| w.id == "wp_test1"));
            assert!(!rt.strokes.iter().any(|s| s.id == "drw_test1"));
        }
        forget();
    }
}

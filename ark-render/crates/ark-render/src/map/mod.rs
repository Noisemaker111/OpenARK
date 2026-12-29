//! Native custom in-game map, compact top-right minimap, Hold-`M` condensed glance map,
//! stock `ToggleMap` suppression, paired-button `FWindowsApplication::ProcessMessage` routing,
//! ARK UI conflict gating, live `FriendEspTracker` wiring, and hot-swap cleanup.

pub mod atlas;
pub mod held;
mod known_notes;
pub mod coords;
pub mod heat;
pub mod protocol;
pub mod regions;
pub mod settings;
pub mod species_icon;
pub mod tames;
pub mod tiles;
pub mod ui;

use crate::game::field::{
    APlayerController_bShowMouseCursor, APlayerController_bShowMouseCursor_MASK, UEngine_GameViewport,
};
use crate::hud::activity::{ActivityKind, ActivityState};
use crate::hud::beacons::{
    DeathWaypointState, WaypointDisplay, camera_world_location, current_unix_s,
    decode_death_wp_msg, draw_world_waypoints, poll_client_death,
};
use crate::hud::canvas::CanvasCtx;
use crate::hud::draw_cmd::DrawList;
use crate::hud::esp::{FriendEspTracker, ServerPlayerVisibility};
use crate::hud::inspect::{InspectChunkAssembler, Preview3DHost, parse_inspect_response};
use crate::hud::modals::{MapBedPin, MapBedsAssembler, read_cached_spawn_points};
use crate::hud::widgets::{WorldHudSnapshot, is_local_player_alive, read_camera_pov, read_world_snapshot};
use crate::map::protocol::{
    DrawStroke, ShareScope, Waypoint, WaypointIcon, decode_draw_msg, decode_waypoint_msg,
    is_steam_friend, load_local_map_data, save_local_map_data,
};
use crate::map::tames::TameRoster;
use crate::map::ui::{MapDrawExtras, MapUiState, UiAction, UiEvent};
use crate::ue::{read, sym};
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
const SYM_GENGINE: &str = "?GEngine@@3PEAVUEngine@@EA";
const SYM_PRIMAL_UI_CLASS: &str = "?StaticClass@UPrimalUI@@SAPEAVUClass@@XZ";
const SYM_IS_ANY_UI_CONSUMING: &str =
    "?IsAnyUIConsumingInput@UShooterGameViewportClient@@QEAAPEAVUPrimalUI@@V?$TSubclassOf@VUPrimalUI@@@@PEAVAShooterPlayerController@@@Z";

type ToggleMapFn = unsafe extern "system" fn(*mut c_void);
type ProcessMessageFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, usize, isize) -> i32;
type SetIgnoreLookFn = unsafe extern "system" fn(*mut c_void, bool);
type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;
type IsAnyUiConsumingFn =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void;

// Win32 message & key constants
const WM_ACTIVATE: u32 = 0x0006;
const WM_SETFOCUS: u32 = 0x0007;
const WM_KILLFOCUS: u32 = 0x0008;
const WM_CANCELMODE: u32 = 0x001F;
const WM_INPUT: u32 = 0x00FF;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
const WM_SYSCHAR: u32 = 0x0106;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_RBUTTONDBLCLK: u32 = 0x0206;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_MBUTTONUP: u32 = 0x0208;
const WM_MBUTTONDBLCLK: u32 = 0x0209;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_XBUTTONDOWN: u32 = 0x020B;
const WM_XBUTTONUP: u32 = 0x020C;
const WM_XBUTTONDBLCLK: u32 = 0x020D;
const WM_MOUSEHWHEEL: u32 = 0x020E;
const WM_CAPTURECHANGED: u32 = 0x0215;

const WA_INACTIVE: usize = 0;

const VK_BACK: usize = 0x08;
const VK_TAB_KEY: usize = 0x09;
const VK_RETURN: usize = 0x0D;
const VK_SHIFT: usize = 0x10;
const VK_CONTROL: i32 = 0x11;
const VK_MENU: i32 = 0x12; // Alt key
const VK_ESCAPE: usize = 0x1B;
#[cfg(test)]
const VK_SPACE: usize = 0x20;
const VK_F4_KEY: usize = 0x73;
const VK_LSHIFT: usize = 0xA0;
const VK_RSHIFT: usize = 0xA1;
const VK_LCONTROL: i32 = 0xA2;
const VK_RCONTROL: i32 = 0xA3;

/// Hold-`M` threshold (ms): tapping `< 240 ms` toggles the full interactive map; holding `>= 240 ms`
/// opens the compact translucent condensed glance map and closes it immediately on key release.
pub const HOLD_GLANCE_MS: u64 = 240;

pub const BTN_LEFT: u8 = 1 << 0;
pub const BTN_RIGHT: u8 = 1 << 1;
pub const BTN_MIDDLE: u8 = 1 << 2;
pub const BTN_X1: u8 = 1 << 3;
pub const BTN_X2: u8 = 1 << 4;

#[repr(C)]
struct WinRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct WinPoint {
    x: i32,
    y: i32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(vkey: i32) -> i16;
    fn ClipCursor(rect: *const c_void) -> i32;
    fn GetClientRect(hwnd: *mut c_void, rect: *mut WinRect) -> i32;
    fn GetCursorPos(pt: *mut WinPoint) -> i32;
    fn ScreenToClient(hwnd: *mut c_void, pt: *mut WinPoint) -> i32;
    fn ClientToScreen(hwnd: *mut c_void, pt: *mut WinPoint) -> i32;
}

/// Confines the OS cursor strictly to ARK's focused client rectangle so opening/closing the map
/// or hot-reloading NEVER leaves the cursor unclipped across multiple monitors (preventing
/// accidental clicks outside ARK / tab-outs). Releases to null only when ARK is unfocused.
fn clip_cursor_to_ark_window() {
    if !crate::ue::ark_has_focus() {
        return;
    }
    let hwnd = crate::focusfix::ark_hwnd();
    if hwnd.is_null() {
        return;
    }
    let mut rc = WinRect { left: 0, top: 0, right: 0, bottom: 0 };
    if unsafe { GetClientRect(hwnd, &mut rc) } == 0 || rc.right <= rc.left || rc.bottom <= rc.top {
        return;
    }
    let mut tl = WinPoint { x: rc.left, y: rc.top };
    let mut br = WinPoint { x: rc.right, y: rc.bottom };
    unsafe {
        if ClientToScreen(hwnd, &mut tl) != 0 && ClientToScreen(hwnd, &mut br) != 0 {
            let screen = WinRect { left: tl.x, top: tl.y, right: br.x, bottom: br.y };
            ClipCursor((&screen as *const WinRect).cast());
        }
    }
}

// ---------------------------------------------------------------------------
// P0-1: Pure Offline-Testable Paired Input Capture State Machine
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum InputDecision {
    Consume(Option<UiEvent>),
    PassThrough,
}

impl InputDecision {
    #[allow(dead_code)]
    pub fn is_consumed(&self) -> bool {
        matches!(self, Self::Consume(_))
    }
}

/// Tracks button and key ownership across press/release boundaries so ARK NEVER receives an
/// unpaired `DOWN`/`UP` or `DBLCLK` (eliminates stuck auto-punching & phantom clicks forever).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputCaptureState {
    pub captured_buttons: u8,
    pub ark_held_buttons: u8,
    pub captured_keys: [u64; 4],
}

impl InputCaptureState {
    pub fn reset(&mut self) {
        self.captured_buttons = 0;
        self.ark_held_buttons = 0;
        self.captured_keys = [0; 4];
    }

    #[inline]
    fn set_key(&mut self, vk: usize, on: bool) {
        if vk < 256 {
            let word = vk >> 6;
            let mask = 1u64 << (vk & 63);
            if on {
                self.captured_keys[word] |= mask;
            } else {
                self.captured_keys[word] &= !mask;
            }
        }
    }

    /// Marks a virtual key consumed by an interactive shortcut (e.g. `Ctrl+Z` / `Ctrl+Y`) so
    /// the matching `WM_KEYUP` is also swallowed and never leaks to ARK.
    pub fn capture_key_shortcut(&mut self, vk: usize) {
        self.set_key(vk, true);
    }

    #[inline]
    fn is_key_captured(&self, vk: usize) -> bool {
        vk < 256 && (self.captured_keys[vk >> 6] & (1u64 << (vk & 63))) != 0
    }

    /// Routes one Win32 message with strict button/key pairing.
    ///
    /// Returns `(decision, cancel_drags)` where `cancel_drags` is `true` on focus-loss/cancel
    /// notifications (`WM_KILLFOCUS`, `WM_ACTIVATE(WA_INACTIVE)`, `WM_CAPTURECHANGED`,
    /// `WM_CANCELMODE`) so the UI clears any active drags immediately.
    #[allow(clippy::too_many_arguments)]
    pub fn route(
        &mut self,
        msg: u32,
        wparam: usize,
        x: f32,
        y: f32,
        shift: bool,
        raw_is_mouse: bool,
        interactive: bool,
        text_focused: bool,
        has_focus: bool,
    ) -> (InputDecision, bool) {
        // Focus loss / capture cancel: clear masks and cancel active UI drags without swallowing msg.
        if msg == WM_KILLFOCUS
            || msg == WM_CAPTURECHANGED
            || msg == WM_CANCELMODE
            || (msg == WM_ACTIVATE && (wparam & 0xFFFF) == WA_INACTIVE)
        {
            self.reset();
            return (InputDecision::PassThrough, true);
        }

        // Raw input: swallow mouse raw input ONLY when interactive AND ARK is not holding any mouse button.
        // Never block raw keyboard input so WASD/Space/Shift/flying stay 100% responsive.
        if msg == WM_INPUT {
            if has_focus && interactive && raw_is_mouse && self.ark_held_buttons == 0 {
                return (InputDecision::Consume(None), false);
            }
            return (InputDecision::PassThrough, false);
        }

        // Mouse button DOWN and DBLCLK (map *DBLCLK identically to *DOWN so rapid double-clicks
        // on our map never leak to UE4 as punches!).
        let down_info: Option<(u8, Option<UiEvent>)> = match msg {
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => Some((BTN_LEFT, Some(UiEvent::LeftDown { x, y, shift }))),
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => Some((BTN_RIGHT, Some(UiEvent::RightDown { x, y }))),
            WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => Some((BTN_MIDDLE, Some(UiEvent::MiddleDown { x, y }))),
            WM_XBUTTONDOWN | WM_XBUTTONDBLCLK => {
                let btn = if ((wparam >> 16) & 0xFFFF) == 2 { BTN_X2 } else { BTN_X1 };
                Some((btn, None))
            }
            _ => None,
        };
        if let Some((btn, ev)) = down_info {
            if has_focus && interactive {
                self.captured_buttons |= btn;
                self.ark_held_buttons &= !btn;
                return (InputDecision::Consume(ev), false);
            } else {
                self.ark_held_buttons |= btn;
                self.captured_buttons &= !btn;
                return (InputDecision::PassThrough, false);
            }
        }

        // Mouse button UP: route STRICTLY by who received the matching DOWN, even if `interactive`
        // or `has_focus` changed mid-hold (e.g., clicking `Close` or `Teleport` on LeftDown!).
        let up_btn: Option<u8> = match msg {
            WM_LBUTTONUP => Some(BTN_LEFT),
            WM_RBUTTONUP => Some(BTN_RIGHT),
            WM_MBUTTONUP => Some(BTN_MIDDLE),
            WM_XBUTTONUP => Some(if ((wparam >> 16) & 0xFFFF) == 2 { BTN_X2 } else { BTN_X1 }),
            _ => None,
        };
        if let Some(btn) = up_btn {
            if (self.captured_buttons & btn) != 0 {
                self.captured_buttons &= !btn;
                let ev = match btn {
                    BTN_LEFT => Some(UiEvent::LeftUp { x, y }),
                    BTN_RIGHT => Some(UiEvent::RightUp { x, y }),
                    _ => None,
                };
                return (InputDecision::Consume(ev), false);
            }
            self.ark_held_buttons &= !btn;
            return (InputDecision::PassThrough, false);
        }

        // Mouse move & wheel
        match msg {
            WM_MOUSEMOVE => {
                if has_focus && interactive {
                    return (InputDecision::Consume(Some(UiEvent::MouseMove { x, y })), false);
                }
                return (InputDecision::PassThrough, false);
            }
            WM_MOUSEWHEEL => {
                if has_focus && interactive {
                    let delta = ((wparam >> 16) & 0xFFFF) as i16 as i32;
                    return (InputDecision::Consume(Some(UiEvent::Wheel { x, y, delta })), false);
                }
                return (InputDecision::PassThrough, false);
            }
            WM_MOUSEHWHEEL => {
                if has_focus && interactive {
                    return (InputDecision::Consume(None), false);
                }
                return (InputDecision::PassThrough, false);
            }
            _ => {}
        }

        // Keyboard DOWN / UP with strict pairing so ARK never sees stuck keys.
        // Never swallow Alt+Tab, Alt+F4, or bare Alt (WM_SYSKEYDOWN) so Windows task switching stays clean.
        if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
            let is_sys_nav = msg == WM_SYSKEYDOWN
                && matches!(wparam, VK_TAB_KEY | VK_F4_KEY | 0x12);
            if !is_sys_nav && should_consume_keydown(wparam, interactive, text_focused, has_focus) {
                self.set_key(wparam, true);
                let ev = if text_focused && wparam == VK_BACK {
                    Some(UiEvent::Backspace)
                } else if text_focused && wparam == VK_RETURN {
                    Some(UiEvent::Enter)
                } else {
                    None
                };
                return (InputDecision::Consume(ev), false);
            }
            return (InputDecision::PassThrough, false);
        }
        if msg == WM_KEYUP || msg == WM_SYSKEYUP {
            if self.is_key_captured(wparam) {
                self.set_key(wparam, false);
                return (InputDecision::Consume(None), false);
            }
            return (InputDecision::PassThrough, false);
        }
        // Silence Windows' default DefWindowProc beep ("ding") on Alt+M minimap unlock shortcut.
        if msg == WM_SYSCHAR {
            if has_focus && matches!(wparam, 0x4D | 0x6D) {
                return (InputDecision::Consume(None), false);
            }
            return (InputDecision::PassThrough, false);
        }
        if msg == WM_CHAR {
            if has_focus && text_focused {
                let ev = char::from_u32(wparam as u32).map(UiEvent::Char);
                return (InputDecision::Consume(ev), false);
            }
            return (InputDecision::PassThrough, false);
        }

        (InputDecision::PassThrough, false)
    }
}

/// Gameplay UI-opening keys that must NOT open ARK menus behind our interactive map
/// (`I` inventory, `F` target inventory, `Enter` chat, `E` use/interact, `L` tribe, `O` drop/emote,
/// `K` orbital cam, `V` crafting) — while `W`, `A`, `S`, `D`, `Space`, `Shift`, `C`, `Ctrl`
/// movement & flying controls ALWAYS pass through!
#[inline]
pub fn is_ark_ui_menu_key(vk: usize) -> bool {
    matches!(
        vk,
        0x0D // Enter (chat)
        | 0x45 // E (use / interact / radial)
        | 0x46 // F (remote inventory)
        | 0x49 // I (inventory)
        | 0x4B // K (orbital cam)
        | 0x4C // L (tribe log)
        | 0x4F // O (menu)
        | 0x56 // V (crafting)
    )
}

#[inline]
fn should_consume_keydown(wparam: usize, interactive: bool, text_focused: bool, has_focus: bool) -> bool {
    if !has_focus {
        return false;
    }
    if text_focused {
        return true;
    }
    if !interactive {
        return false;
    }
    wparam == VK_ESCAPE || is_ark_ui_menu_key(wparam)
}

/// Stateless summary of our selective routing policy (movement keys `WASD`/`Space`/`Shift`/`C`
/// ALWAYS pass through; mouse, `*DBLCLK`, `Escape`, and ARK UI menu keys `I`/`F`/`Enter`/`E`/`L`/`O`
/// are consumed while interactive & focused).
#[allow(dead_code)]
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
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN
        | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MBUTTONDBLCLK
        | WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => true,
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            should_consume_keydown(wparam, interactive_open, text_focused, has_focus)
        }
        WM_CHAR => text_focused,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Hold-`M` Condensed Glance Map State Machine (Pure, Offline Unit-Testable)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapKeyAction {
    None,
    OpenGlance,
    CloseGlance,
    ToggleFull,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MapKeyState {
    down_since_ms: Option<u64>,
    glance_triggered: bool,
    suppress_until_up: bool,
}

impl MapKeyState {
    /// Called when `AShooterPlayerController::ToggleMap` fires on key-down.
    /// - If the full interactive map is already open, closes it immediately and ignores key-repeat
    ///   until `M` is released.
    /// - Otherwise starts timing the press: releasing `< 240 ms` toggles the full map; holding
    ///   `>= 240 ms` opens the compact condensed glance map until `M` is released.
    pub fn on_press(&mut self, now_ms: u64, full_open_not_glance: bool) -> MapKeyAction {
        if self.suppress_until_up || self.down_since_ms.is_some() {
            return MapKeyAction::None;
        }
        if full_open_not_glance {
            self.suppress_until_up = true;
            return MapKeyAction::ToggleFull;
        }
        self.down_since_ms = Some(now_ms);
        self.glance_triggered = false;
        MapKeyAction::None
    }

    /// Polled every tick with live key state (`GetAsyncKeyState(b'M')`).
    pub fn poll(&mut self, now_ms: u64, still_down: bool) -> MapKeyAction {
        if self.suppress_until_up {
            if !still_down {
                self.suppress_until_up = false;
            }
            return MapKeyAction::None;
        }
        let Some(t0) = self.down_since_ms else {
            return MapKeyAction::None;
        };
        if still_down {
            if !self.glance_triggered && now_ms.saturating_sub(t0) >= HOLD_GLANCE_MS {
                self.glance_triggered = true;
                return MapKeyAction::OpenGlance;
            }
            MapKeyAction::None
        } else {
            self.down_since_ms = None;
            if self.glance_triggered {
                self.glance_triggered = false;
                MapKeyAction::CloseGlance
            } else {
                MapKeyAction::ToggleFull
            }
        }
    }

    pub fn reset(&mut self) {
        self.down_since_ms = None;
        self.glance_triggered = false;
        self.suppress_until_up = false;
    }
}

// ---------------------------------------------------------------------------
// P0-8: PDB-Verified ARK UI Conflict Detection
// ---------------------------------------------------------------------------

struct ArkUiQueryFns {
    gengine_ptr: *const *mut c_void,
    primal_ui_class: StaticClassFn,
    is_any_ui_consuming: IsAnyUiConsumingFn,
}
unsafe impl Send for ArkUiQueryFns {}
unsafe impl Sync for ArkUiQueryFns {}

static ARK_UI_QUERY: OnceLock<Option<ArkUiQueryFns>> = OnceLock::new();

fn ark_ui_query_fns() -> Option<&'static ArkUiQueryFns> {
    ARK_UI_QUERY
        .get_or_init(|| {
            let (Some(ge), Some(cls), Some(fn_addr)) = (
                sym(SYM_GENGINE),
                sym(SYM_PRIMAL_UI_CLASS),
                sym(SYM_IS_ANY_UI_CONSUMING),
            ) else {
                return None;
            };
            Some(unsafe {
                ArkUiQueryFns {
                    gengine_ptr: ge as *const *mut c_void,
                    primal_ui_class: std::mem::transmute(cls),
                    is_any_ui_consuming: std::mem::transmute(fn_addr),
                }
            })
        })
        .as_ref()
}

/// Returns `true` whenever native ARK UI (Chat, Inventory, Pause/Esc, Tribe Manager, Radial Wheel,
/// Dino/Structure menu) is actively consuming keyboard/mouse input.
///
/// Calls PDB-verified `UShooterGameViewportClient::IsAnyUIConsumingInput(viewport,
/// UPrimalUI::StaticClass(), pc)` (NEVER passing null for `TSubclassOf<UPrimalUI>`, because
/// `UObjectBaseUtility::IsA(obj, nullptr)` returns `false`) and falls back to `bShowMouseCursor`
/// when our own interactive cursor is not open.
///
/// # Safety
/// Must be called on the Game Thread with a valid `AShooterPlayerController*`.
pub unsafe fn is_ark_ui_consuming_input(pc: *mut c_void) -> bool {
    if (pc as usize) < 0x10000 {
        return false;
    }
    if let Some(q) = ark_ui_query_fns() {
        let engine = unsafe { *q.gengine_ptr };
        if (engine as usize) >= 0x10000 {
            let viewport: *mut c_void = unsafe { read(engine, UEngine_GameViewport) };
            if (viewport as usize) >= 0x10000 {
                let ui_cls = unsafe { (q.primal_ui_class)() };
                if (ui_cls as usize) >= 0x10000 {
                    let active_ui = unsafe { (q.is_any_ui_consuming)(viewport, ui_cls, pc) };
                    if (active_ui as usize) >= 0x10000 {
                        return true;
                    }
                }
            }
        }
    }
    if !is_interactive_open() {
        let flags: u32 = unsafe { read(pc, APlayerController_bShowMouseCursor) };
        if (flags & APlayerController_bShowMouseCursor_MASK) != 0 {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Runtime State & Hooks
// ---------------------------------------------------------------------------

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
    input: InputCaptureState,
    m_key: MapKeyState,
    active_map: String,
    waypoints: Vec<Waypoint>,
    strokes: Vec<DrawStroke>,
    sync_in_progress: bool,
    sync_buf_wps: Vec<Waypoint>,
    sync_buf_strokes: Vec<DrawStroke>,
    has_server_sync: bool,
    hotswap_pill_shown: bool,
    last_loader_update_state: i32,
    tames: TameRoster,
    death_state: DeathWaypointState,
    known_notes: known_notes::KnownNotes,
    held: held::HeldMap,
    beds: Vec<MapBedPin>,
    beds_assembler: MapBedsAssembler,
    has_server_beds: bool,
    esp: FriendEspTracker,
    last_logged_friends_count: Option<usize>,
    last_logged_friends_policy: Option<ServerPlayerVisibility>,
    legacy_admin: bool,
    inspect_assembler: InspectChunkAssembler,
    preview_3d: Preview3DHost,
    events: VecDeque<UiEvent>,
    outbox: VecDeque<String>,
    last_snap: WorldHudSnapshot,
    last_clip: [f32; 2],
    ignore_look_applied: bool,
    ignore_look_pc: usize,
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
            input: InputCaptureState::default(),
            m_key: MapKeyState::default(),
            active_map: String::new(),
            waypoints: Vec::new(),
            strokes: Vec::new(),
            sync_in_progress: false,
            sync_buf_wps: Vec::new(),
            sync_buf_strokes: Vec::new(),
            has_server_sync: false,
            hotswap_pill_shown: false,
            last_loader_update_state: crate::host::UPDATE_IDLE,
            tames: TameRoster::default(),
            death_state: DeathWaypointState::default(),
            known_notes: Default::default(),
            held: Default::default(),
            beds: Vec::new(),
            beds_assembler: MapBedsAssembler::default(),
            has_server_beds: false,
            esp: FriendEspTracker::default(),
            last_logged_friends_count: None,
            last_logged_friends_policy: None,
            legacy_admin: false,
            inspect_assembler: InspectChunkAssembler::default(),
            preview_3d: Preview3DHost::default(),
            events: VecDeque::new(),
            outbox: VecDeque::new(),
            last_snap: WorldHudSnapshot::default(),
            last_clip: [1920.0, 1080.0],
            ignore_look_applied: false,
            ignore_look_pc: 0,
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

/// True while a text input field inside the custom map UI (search, waypoint name) has focus.
pub fn is_text_focused() -> bool {
    crate::hud::custom_map_ui_enabled() && TEXT_FOCUS_FLAG.load(Ordering::Acquire)
}

/// Pure policy deciding whether `AShooterPlayerController::ToggleMap` should open our custom
/// full map instead of letting vanilla ARK's `M` map run untouched.
pub fn should_intercept_toggle_map(map_ui_enabled: bool, fullmap_enabled: bool) -> bool {
    map_ui_enabled && fullmap_enabled
}

/// Scales Win32 client pixel coordinates into `UCanvas` (`ClipX`, `ClipY`) space so clicks align
/// pixel-accurately under Windows DPI scaling and non-native render scales.
fn scale_client_point(hwnd: *mut c_void, lx: f32, ly: f32, clip: [f32; 2]) -> [f32; 2] {
    if !hwnd.is_null() && clip[0] > 1.0 && clip[1] > 1.0 {
        let mut rect = WinRect { left: 0, top: 0, right: 0, bottom: 0 };
        if unsafe { GetClientRect(hwnd, &mut rect) } != 0 {
            let cw = (rect.right - rect.left) as f32;
            let ch = (rect.bottom - rect.top) as f32;
            if cw > 1.0 && ch > 1.0 {
                return [lx * (clip[0] / cw), ly * (clip[1] / ch)];
            }
        }
    }
    [lx, ly]
}

fn seed_cursor_from_os(clip: [f32; 2]) -> Option<[f32; 2]> {
    let hwnd = crate::focusfix::ark_hwnd();
    if hwnd.is_null() {
        return None;
    }
    let mut pt = WinPoint { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut pt) } == 0 || unsafe { ScreenToClient(hwnd, &mut pt) } == 0 {
        return None;
    }
    let [sx, sy] = scale_client_point(hwnd, pt.x as f32, pt.y as f32, clip);
    Some([sx.clamp(0.0, clip[0].max(1.0)), sy.clamp(0.0, clip[1].max(1.0))])
}

/// Starts the map's cursor where the mouse is.
fn seed_cursor(rt: &mut MapRuntime) {
    if let Some(at) = seed_cursor_from_os(rt.last_clip) {
        rt.held.pointer = at;
        rt.ui.cursor = rt.held.to_map(&rt.ui, at);
    }
}

fn close_full_map_runtime(rt: &mut MapRuntime) {
    let inspect_was_open = rt.ui.inspect.open;
    rt.ui.close_full_map();
    if inspect_was_open {
        rt.preview_3d.cleanup();
    }
    sync_atomic_flags(&rt.ui);
}

fn open_full_map_runtime(rt: &mut MapRuntime, cfg: &settings::MapSettings, glance: bool) {
    if rt.ui.minimap_unlocked {
        rt.ui.lock_minimap();
        rt.pending_save_settings = true;
    }
    rt.ui.full_open = true;
    rt.ui.glance_mode = glance;
    rt.ui.interactive = if glance { false } else { cfg.fullmap.open_interactive };
    let [pu, pv] = rt.last_snap.gps.world_to_uv(rt.last_snap.player_pos[0], rt.last_snap.player_pos[1]);
    rt.ui.pan_u = pu;
    rt.ui.pan_v = pv;
    rt.ui.clamp_pan();
    if rt.ui.is_cursor_active() {
        seed_cursor(rt);
    }
    sync_atomic_flags(&rt.ui);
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
                    crate::log("map: hooked FWindowsApplication::ProcessMessage (paired input + focusfix active)");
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

/// Detour for `AShooterPlayerController::ToggleMap`: gates on native ARK UI, ignores `Alt+M`,
/// and feeds `MapKeyState` so quick tap (< 240 ms) toggles full map while hold (>= 240 ms) opens
/// the compact condensed glance map and closes it cleanly on release.
unsafe extern "system" fn toggle_map_hook(pc: *mut c_void) {
    let cfg = settings::snapshot();
    if !should_intercept_toggle_map(crate::hud::custom_map_ui_enabled(), cfg.fullmap.enabled) {
        if let Some(orig) = HOOKS.get().and_then(|h| h.orig_toggle_map) {
            unsafe { orig(pc) };
        }
        return;
    }
    // Never fire our map when native ARK UI or another OpenARK overlay (chat, phone, wheel) has input.
    if unsafe { is_ark_ui_consuming_input(pc) }
        || crate::chat::is_input_open()
        || crate::phone::is_open()
        || crate::wheel::is_open()
    {
        return;
    }
    // Let `Alt+M` cleanly toggle minimap unlock without opening/closing the full map.
    if unsafe { (GetAsyncKeyState(VK_MENU) as u16 & 0x8000) != 0 } {
        return;
    }
    if let Ok(mut rt) = runtime().lock() {
        if rt.ui.wants_text_input() {
            return;
        }
        let now_ms = rt.started_at.elapsed().as_millis() as u64;
        let full_not_glance = rt.ui.full_open && !rt.ui.glance_mode;
        match rt.m_key.on_press(now_ms, full_not_glance) {
            MapKeyAction::ToggleFull => close_full_map_runtime(&mut rt),
            MapKeyAction::OpenGlance => open_full_map_runtime(&mut rt, &cfg, true),
            MapKeyAction::CloseGlance => close_full_map_runtime(&mut rt),
            MapKeyAction::None => {}
        }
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
    // The tame phone takes the Up arrow, and its keys while it is open (phone/mod.rs).
    if crate::hud::custom_map_ui_enabled() && crate::phone::takes_window_message(msg, wparam, lparam) {
        return 0;
    }
    if crate::hud::custom_map_ui_enabled()
        && crate::spell_book::dino_books_enabled()
        && crate::spell_book::takes_window_message(msg, wparam, lparam)
    {
        return 0;
    }
    // Hold-for-wheel takes the R key and, while a wheel is open, the mouse (wheel/input.rs).
    let replay = |w, l| HOOKS.get().and_then(|h| h.orig_process_msg).map(|o| unsafe { o(this, hwnd, WM_KEYDOWN, w, l) });
    if crate::wheel::takes_window_message(msg, wparam, lparam, replay) {
        return 0;
    }
    if crate::hud::custom_map_ui_enabled() {
        let interactive = INTERACTIVE_FLAG.load(Ordering::Acquire);
        let text_focus = TEXT_FOCUS_FLAG.load(Ordering::Acquire);
        let has_focus = crate::ue::ark_has_focus();

        if msg == WM_SETFOCUS {
            clip_cursor_to_ark_window();
        } else if msg == WM_KILLFOCUS || (msg == WM_ACTIVATE && (wparam & 0xFFFF) == WA_INACTIVE) {
            unsafe { ClipCursor(std::ptr::null()) };
        }

        let raw_is_mouse = msg == WM_INPUT && crate::ue::raw_mouse_delta(lparam).is_some();

        if let Ok(mut rt) = runtime().lock() {
            // Keyboard Undo (`Ctrl+Z`) / Redo (`Ctrl+Y` or `Ctrl+Shift+Z`) while interactive full map is open.
            if msg == WM_KEYDOWN
                && has_focus
                && rt.ui.full_open
                && rt.ui.interactive
                && !rt.ui.glance_mode
                && !rt.ui.wants_text_input()
                && (wparam == b'Z' as usize || wparam == b'Y' as usize)
            {
                let ctrl_down = unsafe {
                    (GetAsyncKeyState(VK_CONTROL) as u16 & 0x8000) != 0
                        || (GetAsyncKeyState(VK_LCONTROL) as u16 & 0x8000) != 0
                        || (GetAsyncKeyState(VK_RCONTROL) as u16 & 0x8000) != 0
                };
                if ctrl_down {
                    let shift_down = unsafe {
                        (GetAsyncKeyState(VK_SHIFT as i32) as u16 & 0x8000) != 0
                            || (GetAsyncKeyState(VK_LSHIFT as i32) as u16 & 0x8000) != 0
                            || (GetAsyncKeyState(VK_RSHIFT as i32) as u16 & 0x8000) != 0
                    };
                    rt.input.capture_key_shortcut(wparam);
                    if wparam == b'Y' as usize || shift_down {
                        rt.events.push_back(UiEvent::KeyRedo);
                    } else {
                        rt.events.push_back(UiEvent::KeyUndo);
                    }
                    return 0;
                }
            }

            let (sx, sy) = match msg {
                WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK
                | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN
                | WM_MBUTTONUP | WM_MBUTTONDBLCLK | WM_XBUTTONDOWN | WM_XBUTTONUP
                | WM_XBUTTONDBLCLK => {
                    let raw_x = (lparam & 0xFFFF) as i16 as f32;
                    let raw_y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                    let [cx, cy] = scale_client_point(hwnd, raw_x, raw_y, rt.last_clip);
                    (cx, cy)
                }
                WM_MOUSEWHEEL => (rt.held.pointer[0], rt.held.pointer[1]),
                _ => (0.0, 0.0),
            };
            let shift = if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK) {
                unsafe {
                    (GetAsyncKeyState(VK_SHIFT as i32) as u16 & 0x8000) != 0
                        || (GetAsyncKeyState(VK_LSHIFT as i32) as u16 & 0x8000) != 0
                        || (GetAsyncKeyState(VK_RSHIFT as i32) as u16 & 0x8000) != 0
                }
            } else {
                false
            };

            let (decision, cancel_drags) = rt.input.route(
                msg,
                wparam,
                sx,
                sy,
                shift,
                raw_is_mouse,
                interactive,
                text_focus,
                has_focus,
            );
            if cancel_drags {
                rt.events.push_back(UiEvent::CancelDrags);
            }
            if let InputDecision::Consume(ev) = decision {
                if msg == WM_KEYDOWN && wparam == VK_ESCAPE {
                    let was_unlocked = rt.ui.minimap_unlocked;
                    let was_inspect = rt.ui.inspect.open;
                    if let Some(draft_id) = rt.ui.quick_wp_id.take() {
                        rt.waypoints.retain(|w| w.id != draft_id);
                        rt.ui.text_focus = crate::map::ui::TextFocus::None;
                    } else if !rt.ui.handle_escape() {
                        close_full_map_runtime(&mut rt);
                    } else if was_inspect && !rt.ui.inspect.open {
                        rt.preview_3d.cleanup();
                    }
                    if was_unlocked && !rt.ui.minimap_unlocked {
                        rt.pending_save_settings = true;
                    }
                    sync_atomic_flags(&rt.ui);
                } else if let Some(ev) = ev {
                    rt.events.push_back(ev);
                }
                return 0;
            }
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

/// Runs every game tick (works both online AND offline/singleplayer) to sync `SetIgnoreLookInput`,
/// drive Hold-`M` condensed glance map transitions, gate against native ARK UI, and handle
/// Zoom In/Out (`[`/`]`, `-`/`=`), `T` imagery, `Alt+M` minimap unlock, and `Tab` cursor toggle.
pub fn tick_local(live_pc: Option<*mut c_void>) {
    if !crate::hud::custom_map_ui_enabled() {
        return;
    }
    let Some(pc) = live_pc else {
        if let Ok(mut rt) = runtime().lock() {
            if rt.ui.full_open || rt.ui.minimap_unlocked {
                close_full_map_runtime(&mut rt);
                rt.ui.lock_minimap();
                sync_atomic_flags(&rt.ui);
            }
            rt.input.reset();
            rt.m_key.reset();
            rt.ignore_look_applied = false;
            rt.ignore_look_pc = 0;
        }
        return;
    };

    let cfg = settings::snapshot();
    let ark_ui_open = unsafe { is_ark_ui_consuming_input(pc) };

    let mut rt = match runtime().lock() {
        Ok(g) => g,
        Err(_) => return,
    };

    // If a level transition swapped `pc`, reset ignore-look refcount tracking so the new `pc`
    // starts clean without drifting `IgnoreLookInput`.
    if rt.ignore_look_applied && rt.ignore_look_pc != pc as usize {
        rt.ignore_look_applied = false;
        rt.ignore_look_pc = 0;
    }

    // If native ARK UI (Esc Pause, Inventory, Chat) opened on top of our map, yield cleanly.
    if ark_ui_open && rt.ui.full_open {
        close_full_map_runtime(&mut rt);
        rt.m_key.reset();
    }

    // Sync `SetIgnoreLookInput` ONLY (never `SetIgnoreMoveInput` so WASD/Space/Shift/flying work!).
    // Keep cursor clipped strictly inside ARK's window in both states so closing the map never
    // leaves the mouse free to drift onto another monitor and accidentally tab out.
    let want_ignore_look = rt.ui.is_cursor_active();
    if want_ignore_look != rt.ignore_look_applied {
        if let Some(f) = HOOKS.get().and_then(|h| h.set_ignore_look) {
            unsafe { f(pc, want_ignore_look) };
        }
        clip_cursor_to_ark_window();
        rt.ignore_look_applied = want_ignore_look;
        rt.ignore_look_pc = if want_ignore_look { pc as usize } else { 0 };
    }

    if rt.ui.wants_text_input()
        || !crate::ue::ark_has_focus()
        || ark_ui_open
        || crate::chat::is_input_open()
        || crate::phone::is_open()
        || crate::wheel::is_open()
    {
        rt.m_key.reset();
        return;
    }

    let key_down = |vk: i32| vk > 0 && unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 };

    // Hold-`M` condensed glance map vs quick-tap full map toggle state machine.
    let now_ms = rt.started_at.elapsed().as_millis() as u64;
    let m_down = key_down(b'M' as i32);
    match rt.m_key.poll(now_ms, m_down) {
        MapKeyAction::OpenGlance => open_full_map_runtime(&mut rt, &cfg, true),
        MapKeyAction::CloseGlance => close_full_map_runtime(&mut rt),
        MapKeyAction::ToggleFull => {
            if rt.ui.full_open {
                close_full_map_runtime(&mut rt);
            } else {
                open_full_map_runtime(&mut rt, &cfg, false);
            }
        }
        MapKeyAction::None => {}
    }

    // Non-conflicting `Alt+M` hotkey to toggle Minimap Unlock / Lock mode.
    let alt_m_down = key_down(VK_MENU) && m_down;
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
            if rt.ui.inspect.open {
                rt.preview_3d.cleanup();
            }
            rt.ui.unlock_minimap();
            seed_cursor(&mut rt);
        }
        sync_atomic_flags(&rt.ui);
    }

    // Toggle Interactive Cursor <-> Glance/Walk mode while full map stays open (`Tab`).
    let tab_down = rt.ui.full_open && !rt.ui.glance_mode && key_down(cfg.fullmap.interactive_toggle_vk);
    let tab_pressed = tab_down && !rt.tab_was_down;
    rt.tab_was_down = tab_down;
    if tab_pressed {
        rt.ui.interactive = !rt.ui.interactive;
        if !rt.ui.interactive {
            let was_inspect = rt.ui.inspect.open;
            rt.ui.close_all_modals();
            if was_inspect {
                rt.preview_3d.cleanup();
            }
        } else {
            seed_cursor(&mut rt);
        }
        sync_atomic_flags(&rt.ui);
    }

    // Quiet `T` hotkey to toggle full-map Stylized / Terrain imagery while the full map is open.
    let t_down = rt.ui.full_open && !rt.ui.glance_mode && key_down(b'T' as i32);
    let t_pressed = t_down && !rt.terrain_key_was_down;
    rt.terrain_key_was_down = t_down;
    if t_pressed {
        settings::update(|s| {
            s.fullmap.imagery = match s.fullmap.imagery {
                settings::MapImageryMode::Stylized => settings::MapImageryMode::Terrain,
                settings::MapImageryMode::Terrain => settings::MapImageryMode::Stylized,
            };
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
        if rt.ui.full_open && !rt.ui.glance_mode {
            rt.ui.zoom_fullmap(1.25);
        } else if !rt.ui.full_open {
            settings::update(|s| s.minimap.zoom = (s.minimap.zoom * 1.25).clamp(1.0, 12.0));
        }
    } else if zo_pressed {
        if rt.ui.full_open && !rt.ui.glance_mode {
            rt.ui.zoom_fullmap(0.8);
        } else if !rt.ui.full_open {
            settings::update(|s| s.minimap.zoom = (s.minimap.zoom * 0.8).clamp(1.0, 12.0));
        }
    }
}

/// Queues one `livemods` wire message (sent as `arkmods <msg>` on the next server tick).
pub fn send_wire(msg: String) {
    if let Ok(mut rt) = runtime().lock() {
        rt.outbox.push_back(msg);
    }
}

/// The player's tribe tames as the server last streamed them.
pub fn tames_snapshot() -> Vec<crate::map::tames::MapTame> {
    runtime().lock().map(|rt| rt.tames.tames().to_vec()).unwrap_or_default()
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

fn format_action_toast(verb: &str, arg: &str) -> (String, bool) {
    let trimmed = arg.trim();
    let (status, detail) = trimmed.split_once('|').unwrap_or((trimmed, ""));
    let is_err = !status.eq_ignore_ascii_case("ok");
    let detail = detail.trim();
    let msg = match (verb, is_err) {
        ("bedwake_res", false) => {
            if detail.is_empty() {
                "Teleported to bed".into()
            } else {
                format!("Bed: {detail}")
            }
        }
        ("bedwake_res", true) => format!("Bed failed: {}", if detail.is_empty() { status } else { detail }),
        ("maptp_res", false) => "Teleported".into(),
        ("maptp_res", true) => format!("Teleport failed: {}", if detail.is_empty() { status } else { detail }),
        ("tamesummon_res", false) => format!("{} teleported to you", if detail.is_empty() { "Tame" } else { detail }),
        ("tamesummon_res", true) => format!("Can't bring that tame: {}", summon_error_text(if detail.is_empty() { status } else { detail })),
        ("suicide_res", false) => "Respawning...".into(),
        ("suicide_res", true) => format!("Suicide failed: {}", if detail.is_empty() { status } else { detail }),
        _ => trimmed.to_string(),
    };
    (msg, is_err)
}

/// Plain words for `tamesummon_res err|<code>` (codes from livemods `map_social::tames::SummonError`),
/// the same the phone shows.
fn summon_error_text(code: &str) -> String {
    crate::phone::model::error_text(code)
}

fn log_friends_roster_if_changed(rt: &mut MapRuntime) {
    let count = rt.esp.players().len();
    let policy = rt.esp.server_policy();
    if rt.last_logged_friends_count != Some(count)
        || rt.last_logged_friends_policy != Some(policy)
    {
        rt.last_logged_friends_count = Some(count);
        rt.last_logged_friends_policy = Some(policy);
        crate::log(&format!(
            "map: friends roster updated count={count} policy={policy:?} admin={} bed_wake={}",
            rt.esp.server_admin(),
            rt.esp.bed_remote_wake(),
        ));
    }
}

/// Authoritative snapshot reconciliation: retains ONLY local `ShareScope::Private` waypoints &
/// strokes and replaces all shared (`Tribe` / `Friends` / `Everyone`) entries with the server's
/// authoritative snapshot so server-deleted shared pins NEVER resurrect from stale local caches.
pub fn reconcile_server_snapshot(
    waypoints: &mut Vec<Waypoint>,
    strokes: &mut Vec<DrawStroke>,
    server_wps: Vec<Waypoint>,
    server_strokes: Vec<DrawStroke>,
) {
    waypoints.retain(|w| w.scope == ShareScope::Private);
    for wp in server_wps {
        if let Some(existing) = waypoints.iter_mut().find(|w| w.id == wp.id) {
            *existing = wp;
        } else {
            waypoints.push(wp);
        }
    }
    strokes.retain(|s| s.scope == ShareScope::Private);
    for st in server_strokes {
        if let Some(existing) = strokes.iter_mut().find(|s| s.id == st.id) {
            *existing = st;
        } else {
            strokes.push(st);
        }
    }
}

/// Handles incoming `livemods` map messages (`mapwp_sync_begin`/`mapwp_sync_end`,
/// `mapwp`/`mapwp_sync`/`wp_set`, `mapwp_del`/`wp_del`, `mapdraw`/`mapdraw_sync`/`draw_add`,
/// `mapdraw_del`/`draw_del`, `allies`/`entities`, `mapbeds`, `mapplayers`, `mapmeta`,
/// `map_policy`, `admin`, `bedwake_res`, `suicide_res`, `maptp_res`, `inspect_res`/`inspect_part`,
/// and `server_activity`).
pub fn on_message(verb: &str, arg: &str) {
    if verb == "server_activity" {
        crate::hud::activity::on_server_message(arg);
        return;
    }
    if verb == "phone_res" {
        crate::phone::on_server_reply(arg);
        return;
    }
    let mut rt = match runtime().lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    match verb {
        "mapwp_sync_begin" => {
            rt.sync_in_progress = true;
            rt.sync_buf_wps.clear();
            rt.sync_buf_strokes.clear();
        }
        "mapwp_sync_end" => {
            if rt.sync_in_progress {
                rt.sync_in_progress = false;
                rt.has_server_sync = true;
                let incoming_wps = std::mem::take(&mut rt.sync_buf_wps);
                let incoming_strokes = std::mem::take(&mut rt.sync_buf_strokes);
                let rt_ref = &mut *rt;
                reconcile_server_snapshot(
                    &mut rt_ref.waypoints,
                    &mut rt_ref.strokes,
                    incoming_wps,
                    incoming_strokes,
                );
                if !rt.active_map.is_empty() {
                    let path = map_data_path(&rt.active_map);
                    let local_wps: Vec<Waypoint> = rt
                        .waypoints
                        .iter()
                        .filter(|w| w.scope == ShareScope::Private)
                        .cloned()
                        .collect();
                    let local_drws: Vec<DrawStroke> = rt
                        .strokes
                        .iter()
                        .filter(|s| s.scope == ShareScope::Private)
                        .cloned()
                        .collect();
                    let _ = save_local_map_data(&path, &local_wps, &local_drws);
                }
            }
        }
        "mapwp" | "mapwp_sync" | "wp_set" => {
            if let Some(wp) = decode_waypoint_msg(arg) {
                if rt.sync_in_progress && verb == "mapwp_sync" {
                    if let Some(existing) = rt.sync_buf_wps.iter_mut().find(|w| w.id == wp.id) {
                        *existing = wp;
                    } else {
                        rt.sync_buf_wps.push(wp);
                    }
                } else if let Some(existing) = rt.waypoints.iter_mut().find(|w| w.id == wp.id) {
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
                rt.sync_buf_wps.retain(|w| w.id != id);
            }
        }
        "mapdraw" | "mapdraw_sync" | "draw_add" => {
            if let Some(st) = decode_draw_msg(arg) {
                if rt.sync_in_progress && verb == "mapdraw_sync" {
                    if let Some(existing) = rt.sync_buf_strokes.iter_mut().find(|s| s.id == st.id) {
                        *existing = st;
                    } else {
                        rt.sync_buf_strokes.push(st);
                    }
                } else if let Some(existing) = rt.strokes.iter_mut().find(|s| s.id == st.id) {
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
                rt.sync_buf_strokes.retain(|s| s.id != id);
            }
        }
        "maptames" => {
            rt.tames.on_message(arg);
        }
        "mapheat" => {
            rt.ui.heat.on_message(arg, Instant::now());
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
            if let Some(beds) = rt.beds_assembler.push(arg) {
                rt.beds = beds;
                rt.has_server_beds = true;
            }
        }
        "mapplayers" | "plist" => {
            let local_tribe = rt.last_snap.tribe_id;
            if rt.esp.on_mapplayers(arg, local_tribe) {
                log_friends_roster_if_changed(&mut rt);
            }
        }
        "mapmeta" => {
            if rt.esp.on_mapmeta(arg) {
                log_friends_roster_if_changed(&mut rt);
            }
        }
        "map_policy" => {
            rt.esp.on_map_policy(arg);
            log_friends_roster_if_changed(&mut rt);
        }
        "admin" => {
            let t = arg.trim();
            rt.legacy_admin = t == "1" || t.eq_ignore_ascii_case("true");
        }
        "bedwake_res" | "suicide_res" | "maptp_res" | "tamesummon_res" => {
            let (msg, is_err) = format_action_toast(verb, arg);
            rt.ui.show_toast(msg, is_err);
        }
        "inspect_data" | "inspect_res" => match parse_inspect_response(arg) {
            Ok(loadout) => {
                if loadout.mount.is_some() {
                    rt.ui.inspect.view_mode = crate::hud::inspect::InspectViewMode::Mount;
                }
                rt.ui.inspect.error_msg = None;
                rt.ui.inspect.loadout = Some(loadout);
            }
            Err(err) => {
                rt.ui.inspect.loadout = None;
                rt.ui.inspect.error_msg = Some(err);
            }
        },
        "inspect_part" => {
            if let Some(joined) = rt.inspect_assembler.push_part(arg) {
                match parse_inspect_response(&joined) {
                    Ok(loadout) => {
                        if loadout.mount.is_some() {
                            rt.ui.inspect.view_mode = crate::hud::inspect::InspectViewMode::Mount;
                        }
                        rt.ui.inspect.error_msg = None;
                        rt.ui.inspect.loadout = Some(loadout);
                    }
                    Err(err) => {
                        rt.ui.inspect.loadout = None;
                        rt.ui.inspect.error_msg = Some(err);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Draws world-space waypoints (light beams, through-walls markers, guiding arrows),
/// 60–144 Hz fused & smoothed friendly ESP, minimap, HUD widgets, full/glance map, and modals
/// inside `AShooterHUD::DrawHUD`.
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
    rt.last_clip = [ctx.clip_x, ctx.clip_y];
    rt.ui.tick_toast(dt_s);

    // Load per-map local waypoints & drawings when entering a new map.
    // Never clobber shared items already received from an authoritative server sync!
    if rt.active_map != snap.map_name {
        rt.active_map = snap.map_name.clone();
        let (local_wps, local_drws) = load_local_map_data(&map_data_path(&snap.map_name));
        if rt.has_server_sync || crate::livemods::speaks() {
            for wp in local_wps.into_iter().filter(|w| w.scope == ShareScope::Private) {
                if !rt.waypoints.iter().any(|existing| existing.id == wp.id) {
                    rt.waypoints.push(wp);
                }
            }
            for st in local_drws.into_iter().filter(|s| s.scope == ShareScope::Private) {
                if !rt.strokes.iter().any(|existing| existing.id == st.id) {
                    rt.strokes.push(st);
                }
            }
        } else {
            let mut merged_wps = local_wps;
            for wp in rt.waypoints.drain(..) {
                if let Some(existing) = merged_wps.iter_mut().find(|w| w.id == wp.id) {
                    *existing = wp;
                } else {
                    merged_wps.push(wp);
                }
            }
            let mut merged_drws = local_drws;
            for st in rt.strokes.drain(..) {
                if let Some(existing) = merged_drws.iter_mut().find(|s| s.id == st.id) {
                    *existing = st;
                } else {
                    merged_drws.push(st);
                }
            }
            rt.waypoints = merged_wps;
            rt.strokes = merged_drws;
        }
        rt.ui.selected_wp_id = None;
        rt.ui.redo_strokes.clear();
        rt.ui.hovered_stroke_id = None;
        rt.beds.clear();
        rt.beds_assembler.reset();
        rt.has_server_beds = false;
    }
    rt.last_snap = snap.clone();

    // 60–144 Hz local replicated pawn fusion + critically-damped remote dead-reckoning!
    unsafe { rt.esp.sync_local_pawns(pc, snap.tribe_id) };
    rt.esp.step_smoothing(dt_s);

    // Sync session admin & bed teleport flags into UI state for context menus & bed modal.
    let is_admin = rt.esp.server_admin() || rt.legacy_admin || snap.is_admin;
    rt.ui.is_admin_session = is_admin;
    rt.ui.bed_remote_wake = rt.esp.bed_remote_wake() || is_admin;

    // Poll client-side death hook / LastDeathLocation (merges cleanly into multi-bag server IDs).
    unsafe { poll_client_death(pc, &mut rt.death_state) };
    rt.death_state.prune_expired(current_unix_s());
    let is_alive = unsafe { is_local_player_alive(pc) };
    for cleared_id in rt.death_state.tick_proximity_autoclear(snap.player_pos, is_alive, dt_s) {
        rt.outbox.push_back(format!("death_wp_clear {cleared_id}"));
    }

    // Fallback to client `CachedSpawnPointInfos` when server hasn't sent `mapbeds`.
    if !rt.has_server_beds && rt.ui.full_open {
        let cached = unsafe { read_cached_spawn_points(pc, snap.network_time) };
        if !cached.is_empty() {
            rt.beds = cached;
        }
    }

    // Drain queued UI input events on Game Thread (avoid unnecessary waypoint double-clone when idle).
    let queued: Vec<UiEvent> = rt.events.drain(..).collect();
    if !queued.is_empty() {
        let mut all_wps_edit = rt.waypoints.clone();
        all_wps_edit.extend(rt.death_state.as_waypoints(snap.steam_id, snap.tribe_id));
        let mut actions = Vec::new();
        for mut ev in queued {
            // The mouse moves over the screen; what it points at lies on the held sheet.
            if let Some([x, y]) = ev.position_mut() {
                rt.held.pointer = [*x, *y];
                [*x, *y] = rt.held.to_map(&rt.ui, rt.held.pointer);
            }
            let MapRuntime { ui, strokes, beds, esp, .. } = &mut *rt;
            actions.extend(ui.handle_event_with_settings(
                ev,
                &mut cfg,
                &snap,
                &atlas,
                &mut all_wps_edit,
                strokes,
                beds,
                esp.players(),
            ));
        }
        rt.waypoints = all_wps_edit.into_iter().filter(|w| !w.is_death).collect();

        let mut persist = false;
        let mut cfg_dirty_mem = false;
        let mut cfg_persist_disk = std::mem::take(&mut rt.pending_save_settings);
        for act in actions {
            match act {
                UiAction::SendWire(msg) => rt.outbox.push_back(msg),
                UiAction::PersistLocalData => persist = true,
                UiAction::QueueWorldPing(pos) => crate::pings::queue_world_ping(pos),
                UiAction::CloseFullMap => close_full_map_runtime(&mut rt),
                UiAction::DismissDeathWaypoint(id) => {
                    if rt.death_state.dismiss_id(&id) {
                        rt.outbox.push_back(format!("death_wp_clear {id}"));
                    }
                }
                UiAction::ToggleDeathDisplay(id, flag) => {
                    rt.death_state.toggle_display(&id, flag);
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
            let connected = rt.has_server_sync || crate::livemods::speaks();
            let local_wps: Vec<Waypoint> = rt
                .waypoints
                .iter()
                .filter(|w| {
                    if connected {
                        w.scope == ShareScope::Private
                    } else {
                        w.owner_steam_id == my_id
                    }
                })
                .cloned()
                .collect();
            let local_drws: Vec<DrawStroke> = rt
                .strokes
                .iter()
                .filter(|s| {
                    if connected {
                        s.scope == ShareScope::Private
                    } else {
                        s.owner_steam_id == my_id
                    }
                })
                .cloned()
                .collect();
            let _ = save_local_map_data(&path, &local_wps, &local_drws);
        }
    } else if std::mem::take(&mut rt.pending_save_settings) {
        settings::save_all(cfg.clone());
    }

    // Build render waypoint list: persistent waypoints + ALL active Death Bags + dynamic live tracked player.
    let mut render_waypoints = rt.waypoints.clone();
    render_waypoints.extend(rt.death_state.as_waypoints(snap.steam_id, snap.tribe_id));
    if let Some(track_key) = rt.ui.tracked_player_key {
        let roster = rt.esp.players();
        if let Some(p) = roster
            .iter()
            .find(|p| (p.steam_id != 0 && p.steam_id == track_key) || (p.pid > 0 && p.pid as u64 == track_key))
        {
            render_waypoints.push(Waypoint {
                id: format!("track_{track_key}"),
                owner_steam_id: snap.steam_id,
                owner_name: "Track".into(),
                tribe_id: snap.tribe_id,
                scope: ShareScope::Private,
                name: format!("Track {}", p.name),
                icon: WaypointIcon::Pin,
                color_hex: "88D8EE".into(),
                world: p.world,
                show_3d: true,
                show_minimap: true,
                display: WaypointDisplay(
                    WaypointDisplay::MAP_ICON
                        | WaypointDisplay::WORLD_MARKER
                        | WaypointDisplay::GUIDING_ARROW,
                ),
                is_death: false,
            });
        } else if !roster.is_empty() {
            rt.ui.tracked_player_key = None;
        }
    }

    let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);

    // 1. World-space overlays (behind map panels): sky wisps, world markers, guiding arrows, & 60–144 Hz friend ESP
    if let Some(vp) = ctx.view_projection_matrix() {
        let cam_loc = unsafe {
            read_camera_pov(pc)
                .map(|(loc, _, _)| loc)
                .or_else(|| camera_world_location(pc))
        }
        .unwrap_or(snap.player_pos);

        draw_world_waypoints(
            &mut list,
            &render_waypoints,
            cam_loc,
            snap.camera_pitch_deg,
            snap.camera_yaw_deg,
            &vp,
            time_s,
        );
        rt.esp.draw_with_friends(
            &mut list,
            snap.steam_id,
            snap.tribe_id,
            cam_loc,
            &vp,
            cfg.player_overlay_mode,
            &is_steam_friend,
        );
    }

    // 2. Minimap, HUD widgets, full/glance map, and modals
    let MapRuntime {
        ui,
        strokes,
        tames,
        beds,
        esp,
        preview_3d,
        known_notes,
        held,
        ..
    } = &mut *rt;
    let sheet = held.step(ctx, pc, ui, &cfg, dt_s);
    if ui.full_open {
        // The sheet moves under a mouse that lies still.
        ui.cursor = held.to_map(ui, held.pointer);
    }
    known_notes.refresh(&atlas, ui.notes_showing(&cfg), now);
    let inspect_rt_res = if ui.inspect.open {
        unsafe { tick_inspect_3d_preview(pc, &snap, preview_3d, &ui.inspect, dt_s) }
    } else {
        0
    };
    let extras = MapDrawExtras {
        beds,
        live_players: esp.players(),
        server_policy: esp.server_policy(),
        is_admin,
        inspect_rt_res,
        known_notes: &known_notes.have,
        held: sheet.as_ref(),
        force_map_tile_tex: None,
    };
    ui.draw_to_list(
        &mut list,
        &snap,
        &cfg,
        &atlas,
        &pings,
        &render_waypoints,
        strokes,
        tames.tames(),
        &extras,
        &is_steam_friend,
    );
    let showing = ui.heat_showing(&cfg);
    if let Some(request) = ui.heat.poll(Instant::now(), showing) {
        rt.outbox.push_back(request);
    }

    // 3. Non-invasive top-center cluster & client patch activity pill (drawn even when full map is closed).
    if !rt.hotswap_pill_shown && crate::host::is_hotswap() {
        rt.hotswap_pill_shown = true;
        let ver = crate::host::payload_version();
        if ver > 0 {
            crate::hud::activity::push_local(
                ActivityKind::Payload,
                ActivityState::Done,
                4_000,
                &format!("Client patch v{ver} live"),
            );
        }
    }
    let upd_state = crate::host::poll_update();
    if upd_state != rt.last_loader_update_state {
        rt.last_loader_update_state = upd_state;
        if upd_state == crate::host::UPDATE_CHECKING || upd_state == crate::host::UPDATE_SWAPPING {
            crate::hud::activity::push_local(
                ActivityKind::Payload,
                ActivityState::Active,
                15_000,
                "Updating client patch...",
            );
        }
    }
    crate::hud::activity::draw_global_on_list(&mut list);

    ctx.submit_draw_list(&list);
}

/// Resolves the target `AShooterCharacter*` for 3D Inspect: if inspecting the local player, returns
/// the local survivor; if inspecting ANOTHER player, scans replicated `AShooterCharacter` actors in
/// `UWorld` by `LinkedPlayerDataID` or `PlayerName`, returning `None` when out of replication range
/// (so we NEVER falsely render the local player's body for a remote player!).
///
/// # Safety
/// Must be called on the Game Thread with a valid `world`.
unsafe fn find_inspect_target_actor(
    world: *mut c_void,
    local_snap: &WorldHudSnapshot,
    local_survivor: *mut c_void,
    inspect: &crate::hud::inspect::InspectPanelState,
) -> Option<*mut c_void> {
    use crate::game::field::{AShooterCharacter_LinkedPlayerDataID, AShooterCharacter_PlayerName};
    use crate::ue::{FString, TArray, read_fstring};

    let qid = inspect.target_query_id.trim();
    if qid.is_empty()
        || (local_snap.steam_id != 0 && qid == local_snap.steam_id.to_string())
    {
        return ((local_survivor as usize) >= 0x10000).then_some(local_survivor);
    }
    if (local_survivor as usize) >= 0x10000 {
        let local_pid: u64 = unsafe { read(local_survivor, AShooterCharacter_LinkedPlayerDataID) };
        if local_pid > 0 && qid == local_pid.to_string() {
            return Some(local_survivor);
        }
    }

    type GetAllActorsFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut TArray<*mut c_void>);
    type FreeFn = unsafe extern "system" fn(*mut c_void);
    static SCAN_SYMS: OnceLock<Option<(StaticClassFn, GetAllActorsFn, FreeFn)>> = OnceLock::new();
    let Some(&(cls_fn, get_all, free_fn)) = SCAN_SYMS
        .get_or_init(|| {
            let (Some(c), Some(g), Some(f)) = (
                sym("?StaticClass@AShooterCharacter@@SAPEAVUClass@@XZ"),
                sym("?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z"),
                sym("?Free@FMemory@@SAXPEAX@Z"),
            ) else {
                return None;
            };
            Some(unsafe { (std::mem::transmute(c), std::mem::transmute(g), std::mem::transmute(f)) })
        })
        .as_ref()
    else {
        return None;
    };

    let cls = unsafe { cls_fn() };
    if (cls as usize) < 0x10000 {
        return None;
    }
    let target_pid = qid.parse::<u64>().ok().filter(|&n| n > 0 && n < 1_000_000_000_000);
    let mut arr = TArray::<*mut c_void>::empty();
    unsafe { get_all(world, cls, &mut arr) };

    let mut found: Option<*mut c_void> = None;
    if (arr.data as usize) >= 0x10000 && arr.num > 0 && arr.num <= 256 {
        for i in 0..arr.num as usize {
            let actor = unsafe { *arr.data.add(i) };
            let addr = actor as usize;
            if addr < 0x10000 || addr == (local_survivor as usize) {
                continue;
            }
            let pid: u64 = unsafe { read(actor, AShooterCharacter_LinkedPlayerDataID) };
            if target_pid.is_some_and(|tp| pid == tp) {
                found = Some(actor);
                break;
            }
            if !inspect.target_name.is_empty() {
                let fs = unsafe { &*((actor as *const u8).add(AShooterCharacter_PlayerName) as *const FString) };
                if (fs.data as usize) >= 0x10000 && fs.num > 1 && fs.num <= 128 && fs.max >= fs.num && fs.max <= 512 {
                    let pname = read_fstring(fs);
                    if pname.eq_ignore_ascii_case(&inspect.target_name) {
                        found = Some(actor);
                        break;
                    }
                }
            }
        }
    }
    if (arr.data as usize) >= 0x10000 {
        unsafe { free_fn(arr.data.cast()) };
    }
    found
}

/// Drives the isolated live animated 3D `UPreviewImage` scene on the Game Thread while the
/// Inspect panel is open, resolving the TARGET player's replicated mesh + optional mount/pet mesh.
///
/// # Safety
/// Must only be called on the Game Thread with a valid `AShooterPlayerController*`.
unsafe fn tick_inspect_3d_preview(
    pc: *mut c_void,
    snap: &WorldHudSnapshot,
    host: &mut Preview3DHost,
    inspect: &crate::hud::inspect::InspectPanelState,
    dt_s: f32,
) -> usize {
    use crate::game::field::{ACharacter_Mesh, APrimalCharacter_MountedDino, AShooterCharacter_RidingDino};
    type GetWorldFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
    type WeakGetFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;

    static SYMS: OnceLock<(Option<GetWorldFn>, Option<WeakGetFn>)> = OnceLock::new();
    let &(get_world, weak_get) = SYMS.get_or_init(|| unsafe {
        (
            sym("?GetWorld@AActor@@UEBAPEAVUWorld@@XZ").map(|a| std::mem::transmute(a)),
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
    let local_survivor = crate::ue::player_character(pc)
        .map(ark_modkit::Survivor::ptr)
        .filter(|p| (*p as usize) >= 0x10000)
        .unwrap_or_else(|| crate::ue::pawn_of(pc));

    let Some(target_actor) = (unsafe { find_inspect_target_actor(world, snap, local_survivor, inspect) }) else {
        // Remote player is out of client replication range: show clean silhouette fallback instead of local body!
        host.cleanup();
        return 0;
    };

    let primary_mesh: *mut c_void = unsafe { read(target_actor, ACharacter_Mesh) };
    let extra_mesh = weak_get.and_then(|wg| {
        let field_off = if inspect.view_mode == crate::hud::inspect::InspectViewMode::Mount {
            AShooterCharacter_RidingDino
        } else {
            APrimalCharacter_MountedDino
        };
        let dino = unsafe { wg((target_actor as *const u8).add(field_off).cast()) };
        if (dino as usize) >= 0x10000 {
            let m: *mut c_void = unsafe { read(dino, ACharacter_Mesh) };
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
        rt.tames = TameRoster::default();
        rt.beds.clear();
        rt.beds_assembler.reset();
        rt.has_server_beds = false;
        rt.esp.clear();
        rt.last_logged_friends_count = None;
        rt.last_logged_friends_policy = None;
        rt.legacy_admin = false;
        rt.death_state.dismiss();
        rt.ui.heat = Default::default();
        rt.ui.tracked_player_key = None;
        rt.ui.following_player_id = None;
        rt.ui.redo_strokes.clear();
        rt.ui.hovered_stroke_id = None;
        rt.ui.toast = None;
        rt.input.reset();
        rt.m_key.reset();
        close_full_map_runtime(&mut rt);
        rt.held.drop_it();
        rt.preview_3d.cleanup();
        rt.outbox.clear();
        rt.sync_in_progress = false;
        rt.sync_buf_wps.clear();
        rt.sync_buf_strokes.clear();
        rt.has_server_sync = false;
        rt.waypoints.retain(|w| w.scope == ShareScope::Private);
        rt.strokes.retain(|s| s.scope == ShareScope::Private);
    }
}

/// Opens a quick inline shared waypoint naming box at `world` (triggered by a middle click in the
/// 3D world) without opening the full map. Pressing Enter saves & broadcasts the shared
/// waypoint immediately across minimap, full map, and 3D world; Esc cancels cleanly. False when
/// the custom map UI is off (nothing opened).
pub fn open_quick_waypoint_at(world: [f32; 3], default_name: &str) -> bool {
    if !crate::hud::custom_map_ui_enabled() {
        return false;
    }
    let Ok(mut rt) = runtime().lock() else { return false };
    if let Some(prev_draft) = rt.ui.quick_wp_id.take() {
        rt.waypoints.retain(|w| w.id != prev_draft);
    }
    let snap = rt.last_snap.clone();
    let (lat, lon) = snap.gps.world_to_lat_lon(world[0], world[1]);
    let fallback = if default_name.trim().is_empty() {
        format!("Pin {lat:.0},{lon:.0}")
    } else {
        default_name.trim().to_string()
    };
    let mut wps = std::mem::take(&mut rt.waypoints);
    rt.ui.open_quick_waypoint(world, &fallback, &snap, &mut wps);
    rt.waypoints = wps;
    sync_atomic_flags(&rt.ui);
    true
}

/// Full hot-swap cleanup called in `ark_payload_deactivate_v1`.
/// Restores `SetIgnoreLookInput(false)`, releases `ClipCursor`, cleans up `UPreviewImage`,
/// clears `RF_RootSet` pins on transient map textures, and resets interactive state cleanly.
pub fn on_deactivate() {
    INTERACTIVE_FLAG.store(false, Ordering::Release);
    TEXT_FOCUS_FLAG.store(false, Ordering::Release);
    crate::hud::beacons::forget();
    crate::hud::activity::clear_global();
    if let Ok(mut rt) = runtime().lock() {
        rt.sync_in_progress = false;
        rt.sync_buf_wps.clear();
        rt.sync_buf_strokes.clear();
        rt.has_server_sync = false;
        if rt.ignore_look_applied && rt.ignore_look_pc >= 0x10000 {
            if let Some(f) = HOOKS.get().and_then(|h| h.set_ignore_look) {
                unsafe { f(rt.ignore_look_pc as *mut c_void, false) };
            }
        }
        if crate::ue::ark_has_focus() {
            clip_cursor_to_ark_window();
        } else {
            unsafe { ClipCursor(std::ptr::null()) };
        }
        rt.ignore_look_applied = false;
        rt.ignore_look_pc = 0;
        rt.input.reset();
        rt.m_key.reset();
        rt.preview_3d.cleanup();
        rt.ui.close_full_map();
        rt.held.drop_it();
        rt.ui.lock_minimap();
        rt.ui.tracked_player_key = None;
        rt.ui.following_player_id = None;
        rt.ui.redo_strokes.clear();
        rt.ui.hovered_stroke_id = None;
        rt.ui.toast = None;
        rt.pending_save_settings = false;
        rt.last_logged_friends_count = None;
        rt.last_logged_friends_policy = None;
        rt.events.clear();
        rt.outbox.clear();
    }
    tiles::release_all();
    crate::hud::ark_ui::on_deactivate();
}

#[cfg(test)]
mod tests {
    use super::*;

    static RUNTIME_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn process_message_lets_wasd_space_shift_c_pass_through_while_consuming_mouse_and_ui_keys() {
        // Closed map: nothing consumed.
        assert!(!should_consume_window_message(WM_LBUTTONDOWN, 0, false, false, true));
        assert!(!should_consume_window_message(WM_KEYDOWN, b'W' as usize, false, false, true));

        // Unfocused ARK window: NEVER consume clicks or keys even if interactive map is open!
        assert!(!should_consume_window_message(WM_LBUTTONDOWN, 0, true, false, false));
        assert!(!should_consume_window_message(WM_RBUTTONDOWN, 0, true, false, false));
        assert!(!should_consume_window_message(WM_MOUSEMOVE, 0, true, false, false));
        assert!(!should_consume_window_message(WM_KEYDOWN, VK_ESCAPE, true, false, false));
        assert!(!should_consume_window_message(WM_CHAR, b'a' as usize, true, true, false));

        // Open interactive map (focused, no text box focused): mouse, DBLCLK, Escape, & UI keys consumed; movement passes through!
        assert!(should_consume_window_message(WM_MOUSEMOVE, 0, true, false, true));
        assert!(should_consume_window_message(WM_LBUTTONDOWN, 0, true, false, true));
        assert!(should_consume_window_message(WM_LBUTTONDBLCLK, 0, true, false, true));
        assert!(should_consume_window_message(WM_RBUTTONDBLCLK, 0, true, false, true));
        assert!(should_consume_window_message(WM_MOUSEWHEEL, 0, true, false, true));
        assert!(should_consume_window_message(WM_MOUSEHWHEEL, 0, true, false, true));
        assert!(should_consume_window_message(WM_KEYDOWN, VK_ESCAPE, true, false, true));
        for ui_key in [b'I' as usize, b'F' as usize, VK_RETURN, b'E' as usize, b'L' as usize, b'O' as usize] {
            assert!(
                should_consume_window_message(WM_KEYDOWN, ui_key, true, false, true),
                "ARK UI key {ui_key:#x} must be consumed while map is open"
            );
        }

        for mv in [b'W' as usize, b'A' as usize, b'S' as usize, b'D' as usize, VK_SPACE, VK_SHIFT, VK_LSHIFT, b'C' as usize] {
            assert!(!should_consume_window_message(WM_KEYDOWN, mv, true, false, true), "key {mv:#x} must pass through to ARK");
            assert!(!should_consume_window_message(WM_KEYUP, mv, true, false, true), "key up {mv:#x} must pass through to ARK");
        }

        // Open interactive map WITH text focus (search / waypoint rename): text keys consumed.
        assert!(should_consume_window_message(WM_CHAR, b'a' as usize, true, true, true));
        assert!(should_consume_window_message(WM_KEYDOWN, VK_BACK, true, true, true));
    }

    #[test]
    fn paired_input_capture_prevents_auto_punch_on_dblclk_close_and_ark_held_lmb() {
        let mut st = InputCaptureState::default();

        // 1. Rapid double-click while map open: LBUTTONDBLCLK is consumed as LeftDown, paired UP consumed even after Close!
        let (d1, _) = st.route(WM_LBUTTONDBLCLK, 0, 100.0, 200.0, false, false, true, false, true);
        assert!(matches!(d1, InputDecision::Consume(Some(UiEvent::LeftDown { .. }))));
        assert_eq!(st.captured_buttons, BTN_LEFT);

        // Suppose clicking Close flipped `interactive` to `false` BEFORE LBUTTONUP arrives:
        let (d2, _) = st.route(WM_LBUTTONUP, 0, 100.0, 200.0, false, false, false, false, true);
        assert!(matches!(d2, InputDecision::Consume(Some(UiEvent::LeftUp { .. }))), "paired UP must stay consumed even after Close");
        assert_eq!(st.captured_buttons, 0);

        // 2. Player holds LMB in ARK (harvesting/punching), THEN map opens -> LBUTTONUP MUST still pass through to ARK!
        let (d3, _) = st.route(WM_LBUTTONDOWN, 0, 50.0, 50.0, false, false, false, false, true);
        assert!(!d3.is_consumed());
        assert_eq!(st.ark_held_buttons, BTN_LEFT);
        // While ARK holds LMB, WM_INPUT mouse must NOT be swallowed.
        let (d_raw, _) = st.route(WM_INPUT, 0, 0.0, 0.0, false, true, true, false, true);
        assert!(!d_raw.is_consumed(), "WM_INPUT must pass through while ark_held_buttons != 0");
        // Now LMB is released while map is interactive -> MUST reach ARK so auto-punch stops!
        let (d4, _) = st.route(WM_LBUTTONUP, 0, 50.0, 50.0, false, false, true, false, true);
        assert!(!d4.is_consumed(), "ARK-owned LBUTTONUP must never be swallowed");
        assert_eq!(st.ark_held_buttons, 0);

        // 3. Now ark_held_buttons == 0: WM_INPUT mouse IS consumed while interactive, raw keyboard is NEVER consumed!
        let (d_raw_m, _) = st.route(WM_INPUT, 0, 0.0, 0.0, false, true, true, false, true);
        assert!(d_raw_m.is_consumed(), "mouse WM_INPUT should be consumed when interactive and idle");
        let (d_raw_k, _) = st.route(WM_INPUT, 0, 0.0, 0.0, false, false, true, false, true);
        assert!(!d_raw_k.is_consumed(), "keyboard WM_INPUT must NEVER be consumed");

        // 4. Focus loss clears masks & requests drag cancellation without swallowing WM_KILLFOCUS.
        let _ = st.route(WM_RBUTTONDOWN, 0, 10.0, 10.0, false, false, true, false, true);
        assert_eq!(st.captured_buttons, BTN_RIGHT);
        let (d_rup, _) = st.route(WM_RBUTTONUP, 0, 22.0, 34.0, false, false, true, false, true);
        assert!(matches!(d_rup, InputDecision::Consume(Some(UiEvent::RightUp { .. }))));
        assert_eq!(st.captured_buttons, 0);

        let _ = st.route(WM_RBUTTONDOWN, 0, 10.0, 10.0, false, false, true, false, true);
        assert_eq!(st.captured_buttons, BTN_RIGHT);
        let (d_blur, cancel) = st.route(WM_KILLFOCUS, 0, 0.0, 0.0, false, false, true, false, false);
        assert!(!d_blur.is_consumed());
        assert!(cancel);
        assert_eq!(st.captured_buttons, 0);
        assert_eq!(st.ark_held_buttons, 0);

        // 5. Captured Ctrl+Z / Ctrl+Y shortcut swallows paired WM_KEYUP cleanly.
        st.capture_key_shortcut(b'Z' as usize);
        let (d_zup, _) = st.route(WM_KEYUP, b'Z' as usize, 0.0, 0.0, false, false, true, false, true);
        assert!(d_zup.is_consumed());
        let (d_zup2, _) = st.route(WM_KEYUP, b'Z' as usize, 0.0, 0.0, false, false, true, false, true);
        assert!(!d_zup2.is_consumed());
    }

    #[test]
    fn hold_m_glance_map_and_quick_tap_state_machine_transitions() {
        let mut mk = MapKeyState::default();

        // Quick tap (< 240 ms): opens full interactive map on release.
        assert_eq!(mk.on_press(1000, false), MapKeyAction::None);
        assert_eq!(mk.poll(1120, true), MapKeyAction::None);
        assert_eq!(mk.poll(1180, false), MapKeyAction::ToggleFull);
        assert_eq!(mk.poll(1200, false), MapKeyAction::None);

        // Full map is already open -> pressing M closes immediately and ignores key repeat until release.
        assert_eq!(mk.on_press(2000, true), MapKeyAction::ToggleFull);
        assert_eq!(mk.on_press(2050, false), MapKeyAction::None); // OS repeat ignored
        assert_eq!(mk.poll(2300, true), MapKeyAction::None); // still suppressed while held
        assert_eq!(mk.poll(2350, false), MapKeyAction::None); // released -> ready again

        // Hold M (>= 240 ms) while closed: opens condensed glance map at 240 ms, closes immediately on release!
        assert_eq!(mk.on_press(3000, false), MapKeyAction::None);
        assert_eq!(mk.poll(3200, true), MapKeyAction::None);
        assert_eq!(mk.poll(3240, true), MapKeyAction::OpenGlance);
        assert_eq!(mk.poll(3500, true), MapKeyAction::None); // stays open while held
        assert_eq!(mk.poll(3800, false), MapKeyAction::CloseGlance);
        assert_eq!(mk.poll(3850, false), MapKeyAction::None);
    }

    #[test]
    fn tame_summon_replies_read_as_plain_toasts() {
        assert_eq!(format_action_toast("tamesummon_res", "ok|Blue"), ("Blue teleported to you".to_string(), false));
        assert_eq!(
            format_action_toast("tamesummon_res", "err|no_room"),
            ("Can't bring that tame: no open ground within 100 m of you".to_string(), true)
        );
        assert_eq!(format_action_toast("tamesummon_res", "err|ridden"), ("Can't bring that tame: someone is riding it".to_string(), true));
    }

    #[test]
    fn incoming_wire_messages_update_waypoints_drawings_tames_beds_esp_and_toasts() {
        let _guard = RUNTIME_TEST_LOCK.lock().unwrap();
        forget();
        on_message("mapwp_sync", "wp_test1|76561198000000009|Bob|tribe|metal|FFB020|1000.4|-2000.6|300.0|0|Metal Cave|50001");
        on_message("mapdraw_sync", "drw_test1|76561198000000009|Bob|all|52B788|3.0|1000,2000;3000,4000|50001");
        on_message("maptames", "sp 0|/Game/Rex/Rex_Character_BP.Rex_Character_BP_C|Rex");
        on_message("maptames", "up 7|0|150|1|400|500|0|Big Red;8|0|20|0|10|10|0|");
        on_message("mapbeds", "1/1 42|Main Base|1000|-2000|300|0|0|1");
        on_message("mapmeta", "all|1|1");
        on_message("mapplayers", "1/1 76561198000000002|11|50001|100|200|300|45|95|1|Shane");
        on_message("maptp_res", "ok|xy");

        {
            let rt = runtime().lock().unwrap();
            assert!(rt.waypoints.iter().any(|w| w.id == "wp_test1" && w.name == "Metal Cave"));
            assert!(rt.strokes.iter().any(|s| s.id == "drw_test1" && s.points.len() == 2));
            assert_eq!(rt.tames.tames().iter().map(|t| t.display_name()).collect::<Vec<_>>(), ["Big Red", "Rex"]);
            assert_eq!(rt.beds.len(), 1);
            assert_eq!(rt.beds[0].name, "Main Base");
            assert!(rt.esp.server_admin() && rt.esp.bed_remote_wake());
            assert_eq!(rt.esp.players().len(), 1);
            assert_eq!(rt.esp.players()[0].name, "Shane");
            assert!(rt.ui.toast.as_ref().is_some_and(|(m, err, _)| m == "Teleported" && !err));
        }

        on_message("wp_del", "wp_test1");
        on_message("draw_del", "drw_test1");
        on_message("death_wp", "11|1000|2000|300|1|1900000000");
        on_message("death_wp", "12|-4000|5000|200|1|1900000600");
        on_message("death_wp", "13|9000|-1000|100|1|1900001200");
        {
            let rt = runtime().lock().unwrap();
            assert!(!rt.waypoints.iter().any(|w| w.id == "wp_test1"));
            assert!(!rt.strokes.iter().any(|s| s.id == "drw_test1"));
            assert_eq!(rt.death_state.records.len(), 3);
        }
        on_message("death_wp_clear", "12");
        {
            let rt = runtime().lock().unwrap();
            let ids: Vec<&str> = rt.death_state.records.iter().map(|r| r.id.as_str()).collect();
            assert_eq!(ids, vec!["11", "13"]);
        }
        forget();
    }

    #[test]
    fn mapwp_sync_begin_end_reconciles_to_server_truth_and_preserves_private_pins() {
        let _guard = RUNTIME_TEST_LOCK.lock().unwrap();
        forget();
        // Seed a Private local pin + a stale shared pin that the server deleted while offline.
        on_message(
            "mapwp",
            "priv_1|private|76561198000000001|100001|pin|FFB020|100|200|300|m:3|My Secret Stash",
        );
        on_message(
            "mapwp_sync",
            "stale_shared|tribe|76561198000000001|100001|Jon|400|500|600|5ce1ff|base|Deleted Base|3",
        );
        on_message(
            "mapdraw",
            "priv_drw|private|76561198000000001|100001|FFB020|3.0|1000,1000;2000,2000",
        );
        on_message(
            "mapdraw_sync",
            "stale_drw|all|76561198000000001|100001|Jon|22c55e|3.0|3000,3000;4000,4000",
        );

        // Authoritative snapshot arrives containing ONLY `live_shared` (mask 7 = Map|World|Beam).
        on_message("mapwp_sync_begin", "");
        on_message(
            "mapwp_sync",
            "live_shared|all|76561198000000002|100001|Shane|900|-800|250|5ce1ff|metal|Rich Metal|7",
        );
        on_message("mapwp_sync_end", "");

        {
            let rt = runtime().lock().unwrap();
            assert!(rt.has_server_sync);
            assert!(!rt.sync_in_progress);
            // Private pin and private drawing are preserved untouched!
            assert!(rt.waypoints.iter().any(|w| w.id == "priv_1" && w.scope == ShareScope::Private));
            assert!(rt.strokes.iter().any(|s| s.id == "priv_drw" && s.scope == ShareScope::Private));
            // Server-deleted shared pin & drawing are gone!
            assert!(!rt.waypoints.iter().any(|w| w.id == "stale_shared"));
            assert!(!rt.strokes.iter().any(|s| s.id == "stale_drw"));
            // Authoritative shared pin arrived with exact display_mask = 7 (Map | World | Beam).
            let live = rt.waypoints.iter().find(|w| w.id == "live_shared").expect("live_shared present");
            assert_eq!(
                live.display,
                WaypointDisplay(
                    WaypointDisplay::MAP_ICON | WaypointDisplay::WORLD_MARKER | WaypointDisplay::LIGHT_BEAM
                )
            );
            assert!(live.show_3d && live.show_minimap);
        }

        // `server_activity` routes cleanly into the global activity pill tracker.
        on_message("server_activity", "mod|active|30000|Installing Ultra Stacks...");
        let mut list = DrawList::new(1920.0, 1080.0);
        crate::hud::activity::draw_global_on_list(&mut list);
        assert!(list.cmds.iter().any(|c| matches!(
            c,
            crate::hud::draw_cmd::DrawCmd::Text { text, .. } if text == "Installing Ultra Stacks..."
        )));
        crate::hud::activity::clear_global();
        forget();
    }
}

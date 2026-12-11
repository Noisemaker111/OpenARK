//! Alt-Tab responsiveness & click-to-focus fix: throttled DWM send-message heartbeat during
//! synchronous `GameThread` loads, borderless `WM_MOUSEACTIVATE` foreground restoration, and
//! ARK top-level HWND tracking for focus-aware overlays.

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

pub const WM_MOUSEACTIVATE: u32 = 0x0021;
const PM_NOREMOVE: u32 = 0x0000;
const PM_QS_SENDMESSAGE: u32 = 0x0040_0000;
const GA_ROOT: u32 = 2;
/// Minimum interval (ms) between DWM heartbeats on `GameThread` while stalled/loading.
pub const HEARTBEAT_INTERVAL_MS: u64 = 150;
/// Gap (ms) since last `UGameEngine::Tick` after which `GameThread` counts as stalled.
const TICK_STALL_MS: u64 = 250;

static GAME_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static LAST_TICK_MS: AtomicU64 = AtomicU64::new(0);
static LAST_PUMP_MS: AtomicU64 = AtomicU64::new(0);
static LOADING_DEPTH: AtomicU32 = AtomicU32::new(0);
static ASYNC_LOADING: AtomicBool = AtomicBool::new(false);
static JOIN_ACTIVE: AtomicBool = AtomicBool::new(false);
static DWM_HEARTBEATS: AtomicU64 = AtomicU64::new(0);
static ARK_HWND: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: *mut c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: Point,
}

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn PeekMessageW(
        lp_msg: *mut Msg,
        hwnd: *mut c_void,
        msg_filter_min: u32,
        msg_filter_max: u32,
        remove_msg: u32,
    ) -> i32;
    fn GetForegroundWindow() -> *mut c_void;
    fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
    fn BringWindowToTop(hwnd: *mut c_void) -> i32;
    fn IsIconic(hwnd: *mut c_void) -> i32;
    fn IsWindow(hwnd: *mut c_void) -> i32;
    fn IsWindowVisible(hwnd: *mut c_void) -> i32;
    fn GetAncestor(hwnd: *mut c_void, ga_flags: u32) -> *mut c_void;
    fn GetWindowRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
    fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
}

/// Pure heartbeat gating policy: pumps strictly on `GameThread`, only while loading or stalled,
/// and throttled to at most once every `HEARTBEAT_INTERVAL_MS` (150 ms).
pub(crate) fn should_pump_dwm_heartbeat(
    on_game_thread: bool,
    stalled_or_loading: bool,
    now_ms: u64,
    last_pump_ms: u64,
) -> bool {
    on_game_thread
        && stalled_or_loading
        && now_ms.saturating_sub(last_pump_ms) >= HEARTBEAT_INTERVAL_MS
}

/// Pure click-to-focus policy: forces foreground activation on `WM_MOUSEACTIVATE` when the
/// window handle is valid, not minimized, and does not already own Windows foreground focus.
pub(crate) fn should_force_activate_on_mouse(
    msg: u32,
    hwnd_valid: bool,
    is_foreground: bool,
    is_iconic: bool,
) -> bool {
    msg == WM_MOUSEACTIVATE && hwnd_valid && !is_foreground && !is_iconic
}

/// Records the main / game thread ID on startup (`ark_payload_activate_v1`) and each tick.
pub fn record_game_thread() {
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    if tid != 0 {
        GAME_THREAD_ID.store(tid, Relaxed);
    }
    LAST_TICK_MS.store(crate::diag::elapsed_ms(), Relaxed);
}

pub fn game_thread_id() -> u32 {
    GAME_THREAD_ID.load(Relaxed)
}

#[inline]
pub fn is_game_thread() -> bool {
    let gt = GAME_THREAD_ID.load(Relaxed);
    gt != 0 && gt == unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

pub fn set_async_loading(loading: bool) {
    ASYNC_LOADING.store(loading, Relaxed);
}

pub fn set_join_active(active: bool) {
    JOIN_ACTIVE.store(active, Relaxed);
}

/// RAII scope marking `GameThread` inside a synchronous `LoadGameMods`/`LoadMap`/`Browse` call.
pub struct LoadingScope;

impl LoadingScope {
    pub fn enter() -> Self {
        LOADING_DEPTH.fetch_add(1, Relaxed);
        pump_dwm_heartbeat_if_stalled();
        Self
    }
}

impl Drop for LoadingScope {
    fn drop(&mut self) {
        let prev = LOADING_DEPTH.load(Relaxed);
        if prev > 0 {
            LOADING_DEPTH.fetch_sub(1, Relaxed);
        }
    }
}

/// Pumps sent non-queued Win32 messages (`PM_NOREMOVE | PM_QS_SENDMESSAGE`) at most once every
/// 150 ms strictly on `GameThread` while loading or stalled, keeping Windows DWM from replacing
/// ARK with a `Not Responding` Ghost window without dequeuing any Slate input events.
pub fn pump_dwm_heartbeat_if_stalled() {
    let on_gt = is_game_thread();
    if !on_gt {
        return;
    }
    let now = crate::diag::elapsed_ms();
    let last_tick = LAST_TICK_MS.load(Relaxed);
    let stalled_or_loading = LOADING_DEPTH.load(Relaxed) > 0
        || ASYNC_LOADING.load(Relaxed)
        || JOIN_ACTIVE.load(Relaxed)
        || (last_tick != 0 && now.saturating_sub(last_tick) >= TICK_STALL_MS);
    let last_pump = LAST_PUMP_MS.load(Relaxed);
    if !should_pump_dwm_heartbeat(on_gt, stalled_or_loading, now, last_pump) {
        return;
    }
    LAST_PUMP_MS.store(now, Relaxed);
    let mut msg: Msg = unsafe { std::mem::zeroed() };
    unsafe {
        PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE);
    }
    DWM_HEARTBEATS.fetch_add(1, Relaxed);
}

/// Records ARK's top-level HWND when observed by `FWindowsApplication::ProcessMessage`.
pub fn note_window(hwnd: *mut c_void) {
    if hwnd.is_null() {
        return;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let top = if root.is_null() { hwnd } else { root };
    if unsafe { IsWindowVisible(top) } != 0 {
        ARK_HWND.store(top as usize, Relaxed);
    }
}

/// Returns the last observed visible ARK top-level HWND (or null if none recorded yet).
pub fn ark_hwnd() -> *mut c_void {
    let hwnd = ARK_HWND.load(Relaxed) as *mut c_void;
    if !hwnd.is_null() && unsafe { IsWindow(hwnd) } != 0 {
        hwnd
    } else {
        std::ptr::null_mut()
    }
}

/// Forces borderless `WS_POPUP` ARK to take foreground focus on `WM_MOUSEACTIVATE` when the
/// user clicks back into an unfocused, non-minimized ARK window.
pub fn on_mouse_activate(hwnd: *mut c_void) {
    if hwnd.is_null() {
        return;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let top = if root.is_null() { hwnd } else { root };
    let is_fg = unsafe { GetForegroundWindow() } == top;
    let is_iconic = unsafe { IsIconic(top) } != 0;
    if should_force_activate_on_mouse(WM_MOUSEACTIVATE, !top.is_null(), is_fg, is_iconic) {
        unsafe {
            BringWindowToTop(top);
            SetForegroundWindow(top);
        }
    }
}

/// Returns ARK's active top-level window rectangle `[left, top, right, bottom]` ONLY when
/// ARK currently owns foreground focus and is visible (not minimized). Used by the join
/// progress overlay so it tracks ARK's screen rect and hides immediately on Alt-Tab/minimize.
pub fn ark_focused_window_rect() -> Option<[i32; 4]> {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, &mut pid) };
    if pid != std::process::id() {
        return None;
    }
    let cached = ARK_HWND.load(Relaxed) as *mut c_void;
    let hwnd = if !cached.is_null() && unsafe { IsWindow(cached) } != 0 {
        cached
    } else {
        ARK_HWND.store(fg as usize, Relaxed);
        fg
    };
    if unsafe { IsIconic(hwnd) } != 0 || unsafe { IsWindowVisible(hwnd) } == 0 {
        return None;
    }
    let mut rect = Rect { left: 0, top: 0, right: 0, bottom: 0 };
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return None;
    }
    Some([rect.left, rect.top, rect.right, rect.bottom])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dwm_heartbeat_throttles_to_150ms_and_requires_game_thread_and_stall() {
        assert!(!should_pump_dwm_heartbeat(false, true, 1000, 0));
        assert!(!should_pump_dwm_heartbeat(true, false, 1000, 0));
        assert!(!should_pump_dwm_heartbeat(true, true, 149, 0));
        assert!(should_pump_dwm_heartbeat(true, true, 150, 0));
        assert!(!should_pump_dwm_heartbeat(true, true, 299, 150));
        assert!(should_pump_dwm_heartbeat(true, true, 300, 150));
    }

    #[test]
    fn mouse_activate_forces_foreground_only_when_unfocused_and_not_minimized() {
        assert!(should_force_activate_on_mouse(WM_MOUSEACTIVATE, true, false, false));
        assert!(!should_force_activate_on_mouse(WM_MOUSEACTIVATE, true, true, false));
        assert!(!should_force_activate_on_mouse(WM_MOUSEACTIVATE, true, false, true));
        assert!(!should_force_activate_on_mouse(WM_MOUSEACTIVATE, false, false, false));
        assert!(!should_force_activate_on_mouse(0x0201, true, false, false));
    }
}

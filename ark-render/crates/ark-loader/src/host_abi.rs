//! LoaderHostV1 C-ABI callbacks, UGameEngine::Tick wrapper, update coordinator, and structured hook error logging.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};

use ark_loader_abi::{
    LOADER_ABI_V1, LOADER_VERSION, LoaderHostV1, UPDATE_CHECKING, UPDATE_FAILED, UPDATE_IDLE,
    UPDATE_READY, UPDATE_SWAPPING,
};

use crate::{exe_dir, hook_registry, lifecycle, log, updater};

pub(crate) type EngineTickFn = unsafe extern "system" fn(*mut c_void, f32, bool);

static ORIG_ENGINE_TICK: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ACTIVE_ENGINE_TICK: AtomicUsize = AtomicUsize::new(0);
static ENGINE_TICK_HOOKED: AtomicBool = AtomicBool::new(false);
pub(crate) static ON_DEVICE_CB: AtomicUsize = AtomicUsize::new(0);

pub(crate) static ACTIVE_VERSION: AtomicU64 = AtomicU64::new(0);
static TICKS_SINCE_ACTIVATION: AtomicU64 = AtomicU64::new(0);
static ACTIVATED_AT_MS: AtomicU64 = AtomicU64::new(0);
pub(crate) static PROBE_CONFIRMED: AtomicBool = AtomicBool::new(true);

/// A new payload is confirmed healthy after this many frames and this much time: a crash the
/// swap causes a few seconds later (Stage 86's first RPC) still counts against it.
const PROBE_FRAMES: u64 = 5;
const PROBE_MS: u64 = 10_000;

pub(crate) fn probe_due(ticks: u64, since_ms: u64) -> bool {
    ticks >= PROBE_FRAMES && since_ms >= PROBE_MS
}

/// A payload just activated: its probe counts frames and time from now.
pub(crate) fn start_probe_clock() {
    TICKS_SINCE_ACTIVATION.store(0, Ordering::Release);
    ACTIVATED_AT_MS.store(crate::elapsed_ms(), Ordering::Release);
}

pub(crate) static HAS_PENDING_SWAP: AtomicBool = AtomicBool::new(false);
pub(crate) static UPDATE_STATE: AtomicI32 = AtomicI32::new(UPDATE_IDLE);

/// Pure state machine coordinating concurrent update requests without mutating process globals.
#[derive(Debug, Default)]
pub(crate) struct UpdateCoordinator {
    in_flight: bool,
    queued_wanted: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UpdateDecision {
    Ready,
    /// Updates are disabled (`-arkoffline` / no `-arkupdates`): never fake `UPDATE_READY`.
    Disabled,
    Swapping,
    AlreadyInFlight(i32),
    StartFetch,
}

impl UpdateCoordinator {
    pub(crate) fn request(
        &mut self,
        offline: bool,
        active_version: u64,
        has_pending_swap: bool,
        current_state: i32,
        wanted_version: u64,
    ) -> UpdateDecision {
        // Updates disabled must never read as "up to date": autojoin would proceed onto a
        // server running a newer payload believing the local one satisfied it (Stage 131).
        if offline {
            return UpdateDecision::Disabled;
        }
        if wanted_version > 0 && active_version >= wanted_version {
            return UpdateDecision::Ready;
        }
        if has_pending_swap {
            self.queued_wanted = self.queued_wanted.max(wanted_version);
            return UpdateDecision::Swapping;
        }
        if self.in_flight {
            self.queued_wanted = self.queued_wanted.max(wanted_version);
            return UpdateDecision::AlreadyInFlight(current_state);
        }
        self.in_flight = true;
        UpdateDecision::StartFetch
    }

    pub(crate) fn finish_fetch(&mut self, outcome: i32, active_version: u64) -> Option<u64> {
        self.in_flight = false;
        if outcome == UPDATE_SWAPPING {
            return None;
        }
        let queued = std::mem::take(&mut self.queued_wanted);
        (queued > active_version).then_some(queued)
    }

    pub(crate) fn take_queued_after_swap(&mut self, new_version: u64) -> Option<u64> {
        let queued = std::mem::take(&mut self.queued_wanted);
        (queued > new_version).then_some(queued)
    }
}

pub(crate) static UPDATE_COORD: Mutex<UpdateCoordinator> = Mutex::new(UpdateCoordinator {
    in_flight: false,
    queued_wanted: 0,
});

pub(crate) fn notify_on_device() {
    let cb = ON_DEVICE_CB.load(Ordering::Acquire);
    if cb != 0 {
        let f: unsafe extern "C" fn() = unsafe { std::mem::transmute(cb) };
        unsafe { f() };
    }
}

unsafe extern "C" fn host_hook_detour(
    addr: usize,
    expected: *const u8,
    expected_len: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> i32 {
    let slice = unsafe { std::slice::from_raw_parts(expected, expected_len) };
    match unsafe { hook_registry::hook_detour(addr, slice, replacement, orig_slot) } {
        Ok(_) => 0,
        Err(why) => {
            log(&format!("loader: hook_detour({addr:#x}) failed: {why}"));
            -1
        }
    }
}

unsafe extern "C" fn host_hook_detour_rip(
    addr: usize,
    expected: *const u8,
    expected_len: usize,
    rip_disp_off: usize,
    rip_insn_end: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> i32 {
    let slice = unsafe { std::slice::from_raw_parts(expected, expected_len) };
    match unsafe { hook_registry::hook_detour_rip(addr, slice, rip_disp_off, rip_insn_end, replacement, orig_slot) } {
        Ok(_) => 0,
        Err(why) => {
            log(&format!("loader: hook_detour_rip({addr:#x}) failed: {why}"));
            -1
        }
    }
}

unsafe extern "C" fn host_hook_replace(
    addr: usize,
    expected: *const u8,
    expected_len: usize,
    replacement: usize,
) -> i32 {
    let slice = unsafe { std::slice::from_raw_parts(expected, expected_len) };
    match unsafe { hook_registry::hook_replace(addr, slice, replacement) } {
        Ok(()) => 0,
        Err(why) => {
            log(&format!("loader: hook_replace({addr:#x}) failed: {why}"));
            -1
        }
    }
}

unsafe extern "C" fn host_hook_vtable(
    vt_addr: usize,
    max_slots: usize,
    orig_fn: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> i32 {
    match unsafe { hook_registry::hook_vtable(vt_addr, max_slots, orig_fn, replacement, orig_slot) } {
        Ok(()) => 0,
        Err(why) => {
            log(&format!("loader: hook_vtable({vt_addr:#x}, {orig_fn:#x}) failed: {why}"));
            -1
        }
    }
}

unsafe extern "C" fn host_hook_vtable_slot(
    vt_addr: usize,
    slot: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> i32 {
    match unsafe { hook_registry::hook_vtable_slot(vt_addr, slot, replacement, orig_slot) } {
        Ok(()) => 0,
        Err(why) => {
            log(&format!("loader: hook_vtable_slot({vt_addr:#x}[{slot}]) failed: {why}"));
            -1
        }
    }
}

unsafe extern "C" fn host_patch_bytes_once(
    addr: usize,
    expected: *const u8,
    expected_len: usize,
    replacement: *const u8,
    replacement_len: usize,
) -> i32 {
    let exp = unsafe { std::slice::from_raw_parts(expected, expected_len) };
    let rep = unsafe { std::slice::from_raw_parts(replacement, replacement_len) };
    match unsafe { hook_registry::patch_bytes_once(addr, exp, rep) } {
        Ok(()) => 0,
        Err(why) => {
            log(&format!("loader: patch_bytes_once({addr:#x}) failed: {why}"));
            -1
        }
    }
}

/// Loader-owned `UGameEngine::Tick` wrapper: runs the active payload's tick, confirms
/// boot/swap health after 5 ticks, and performs pending hot-swaps strictly between frames.
unsafe extern "system" fn host_engine_tick(engine: *mut c_void, dt: f32, idle: bool) {
    let cb = ACTIVE_ENGINE_TICK.load(Ordering::Acquire);
    if cb != 0 {
        let f: EngineTickFn = unsafe { std::mem::transmute(cb) };
        unsafe { f(engine, dt, idle) };
    } else {
        let orig = ORIG_ENGINE_TICK.load(Ordering::Acquire);
        if orig != 0 {
            let f: EngineTickFn = unsafe { std::mem::transmute(orig) };
            unsafe { f(engine, dt, idle) };
        }
    }

    // Confirm the payload survived the probe; only mark PROBE_CONFIRMED after persisting
    // pending_probe = 0 so lock contention retries next frame instead of rolling back next launch.
    let ticks = TICKS_SINCE_ACTIVATION.fetch_add(1, Ordering::Relaxed) + 1;
    if !PROBE_CONFIRMED.load(Ordering::Acquire) {
        let since = crate::elapsed_ms().saturating_sub(ACTIVATED_AT_MS.load(Ordering::Acquire));
        if probe_due(ticks, since) {
            if let Ok(mut rt) = lifecycle::runtime().try_lock() {
                if rt.state.pending_probe != 0 || rt.state.probe_strikes != 0 || rt.state.probe_crash != 0 {
                    let confirmed = rt.state.pending_probe;
                    rt.state.pending_probe = 0;
                    rt.state.probe_crash = 0;
                    rt.state.probe_strikes = 0;
                    rt.state.save(&updater::payload_dir(&exe_dir()));
                    log(&format!("loader: payload v{confirmed} confirmed healthy after {ticks} frames, {:.1} s", since as f64 / 1000.0));
                }
                PROBE_CONFIRMED.store(true, Ordering::Release);
            }
        }
    }

    if HAS_PENDING_SWAP.load(Ordering::Acquire) {
        lifecycle::perform_hotswap_between_frames();
    }
}

unsafe extern "C" fn host_register_engine_tick(
    vts: *const usize,
    vts_len: usize,
    orig_tick: usize,
    payload_tick: EngineTickFn,
    orig_slot: *const AtomicUsize,
) -> i32 {
    if !orig_slot.is_null() {
        unsafe { (*orig_slot).store(orig_tick, Ordering::Release) };
    }
    ORIG_ENGINE_TICK.store(orig_tick, Ordering::Release);
    ACTIVE_ENGINE_TICK.store(payload_tick as usize, Ordering::Release);

    if ENGINE_TICK_HOOKED.load(Ordering::Acquire) {
        return 0;
    }

    let vtables = unsafe { std::slice::from_raw_parts(vts, vts_len) };
    let mut patched = 0usize;
    for &vt in vtables {
        if vt == 0 {
            continue;
        }
        let Some(slot) = (0..512).find(|&i| unsafe { *((vt + i * 8) as *const usize) } == orig_tick) else {
            continue;
        };
        if unsafe { hook_registry::patch_vtable_raw(vt, slot, host_engine_tick as EngineTickFn as usize) }.is_ok() {
            patched += 1;
        }
    }
    if patched > 0 {
        ENGINE_TICK_HOOKED.store(true, Ordering::Release);
        0
    } else {
        log("loader: register_engine_tick found no matching vtable slot");
        -1
    }
}

unsafe extern "C" fn host_register_on_device(cb: Option<unsafe extern "C" fn()>) {
    ON_DEVICE_CB.store(cb.map_or(0, |f| f as usize), Ordering::Release);
}

pub(crate) unsafe extern "C" fn host_request_update(wanted_version: u64) -> i32 {
    let decision = {
        let mut coord = UPDATE_COORD.lock().unwrap();
        coord.request(
            !crate::updater::updates_enabled(),
            ACTIVE_VERSION.load(Ordering::Acquire),
            HAS_PENDING_SWAP.load(Ordering::Acquire),
            UPDATE_STATE.load(Ordering::Acquire),
            wanted_version,
        )
    };
    match decision {
        UpdateDecision::Disabled => {
            log("loader: update requested while updates disabled; refusing fake UPDATE_READY");
            UPDATE_STATE.store(UPDATE_FAILED, Ordering::Release);
            return UPDATE_FAILED;
        }
        UpdateDecision::Ready => {
            UPDATE_STATE.store(UPDATE_READY, Ordering::Release);
            return UPDATE_READY;
        }
        UpdateDecision::Swapping => return UPDATE_SWAPPING,
        UpdateDecision::AlreadyInFlight(st) => return st,
        UpdateDecision::StartFetch => {}
    }

    UPDATE_STATE.store(UPDATE_CHECKING, Ordering::Release);
    if std::thread::Builder::new()
        .name("ark-loader-update".into())
        .spawn(move || {
            let outcome = lifecycle::check_remote_for_hotswap(wanted_version);
            if outcome != UPDATE_SWAPPING {
                UPDATE_STATE.store(outcome, Ordering::Release);
            }
            let next = {
                let mut coord = UPDATE_COORD.lock().unwrap();
                coord.finish_fetch(outcome, ACTIVE_VERSION.load(Ordering::Acquire))
            };
            if let Some(queued) = next {
                unsafe { host_request_update(queued) };
            }
        })
        .is_err()
    {
        UPDATE_STATE.store(UPDATE_FAILED, Ordering::Release);
        let _ = UPDATE_COORD.lock().unwrap().finish_fetch(UPDATE_FAILED, ACTIVE_VERSION.load(Ordering::Acquire));
        return UPDATE_FAILED;
    }
    UPDATE_CHECKING
}

unsafe extern "C" fn host_poll_update() -> i32 {
    if HAS_PENDING_SWAP.load(Ordering::Acquire) {
        return UPDATE_SWAPPING;
    }
    let st = UPDATE_STATE.load(Ordering::Acquire);
    // `UPDATE_READY` may only ever mean a real check/swap completed while updates were
    // enabled; never report it in a process where updates are disabled (Stage 131).
    if st == UPDATE_READY && !crate::updater::updates_enabled() {
        return UPDATE_FAILED;
    }
    st
}

unsafe extern "C" fn host_report_player_name(name_utf8: *const u8, name_len: usize) {
    if name_utf8.is_null() || name_len == 0 {
        return;
    }
    let s = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(name_utf8, name_len.min(64)) }).into_owned();
    if let Ok(mut rt) = lifecycle::runtime().try_lock() {
        if rt.player_name != s {
            rt.player_name = s.clone();
            let ver = ACTIVE_VERSION.load(Ordering::Acquire);
            let sha = rt.active_payload.as_ref().map(|p| p.manifest.sha256.clone()).unwrap_or_default();
            updater::report_status_async(exe_dir(), s, LOADER_VERSION, ver, sha, "playing", String::new());
        }
    }
}

unsafe extern "C" fn host_set_carryover_join(data: *const u8, len: usize) {
    if data.is_null() || len == 0 {
        return;
    }
    let s = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(data, len.min(512)) }).into_owned();
    if let Ok(mut rt) = lifecycle::runtime().lock() {
        rt.carryover_join = Some(s);
    }
}

unsafe extern "C" fn host_take_carryover_join(buf: *mut u8, cap: usize) -> usize {
    if buf.is_null() || cap == 0 {
        return 0;
    }
    let Ok(mut rt) = lifecycle::runtime().lock() else { return 0 };
    let Some(s) = rt.carryover_join.take() else { return 0 };
    let bytes = s.as_bytes();
    let n = bytes.len().min(cap);
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, n) };
    n
}

unsafe extern "C" fn host_log(msg_utf8: *const u8, msg_len: usize) {
    if msg_utf8.is_null() || msg_len == 0 {
        return;
    }
    let s = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(msg_utf8, msg_len.min(4096)) });
    log(&s);
}

unsafe extern "C" fn host_elapsed_ms() -> u64 {
    crate::elapsed_ms()
}

/// Static host table updated strictly between frames (after the previous payload deactivated),
/// avoiding leaking a `Box<LoaderHostV1>` on every hot-swap.
static mut ACTIVE_HOST: LoaderHostV1 = LoaderHostV1 {
    abi_version: LOADER_ABI_V1,
    loader_version: LOADER_VERSION,
    payload_version: 0,
    payload_sha256: [0; 65],
    _pad: [0; 7],
    hook_detour_fn: host_hook_detour,
    hook_detour_rip_fn: host_hook_detour_rip,
    hook_replace_fn: host_hook_replace,
    hook_vtable_fn: host_hook_vtable,
    hook_vtable_slot_fn: host_hook_vtable_slot,
    patch_bytes_once_fn: host_patch_bytes_once,
    register_engine_tick_fn: host_register_engine_tick,
    register_on_device_fn: host_register_on_device,
    request_update_fn: host_request_update,
    poll_update_fn: host_poll_update,
    report_player_name_fn: host_report_player_name,
    set_carryover_join_fn: host_set_carryover_join,
    take_carryover_join_fn: host_take_carryover_join,
    log_fn: host_log,
    elapsed_ms_fn: host_elapsed_ms,
};

pub(crate) fn prepare_host(version: u64, sha256: &str) -> *const LoaderHostV1 {
    let mut sha_buf = [0u8; 65];
    let sb = sha256.as_bytes();
    let n = sb.len().min(64);
    sha_buf[..n].copy_from_slice(&sb[..n]);
    unsafe {
        ACTIVE_HOST.payload_version = version;
        ACTIVE_HOST.payload_sha256 = sha_buf;
        std::ptr::addr_of!(ACTIVE_HOST)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_needs_both_frames_and_time() {
        assert!(!probe_due(5, 9_999), "5 fast frames are not enough");
        assert!(!probe_due(4, 60_000), "a stalled loading screen is not enough");
        assert!(probe_due(5, 10_000));
    }

    #[test]
    fn update_coordinator_handles_current_or_newer_and_queues_higher_versions() {
        let mut c = UpdateCoordinator::default();
        assert_eq!(c.request(false, 7, false, UPDATE_IDLE, 7), UpdateDecision::Ready);
        assert_eq!(c.request(false, 7, false, UPDATE_IDLE, 6), UpdateDecision::Ready);
        // Stage 131: offline/disabled must never fake Ready — not for a newer wanted
        // version, and not even when the active version already satisfies the request.
        assert_eq!(c.request(true, 7, false, UPDATE_IDLE, 9), UpdateDecision::Disabled);
        assert_eq!(c.request(true, 7, false, UPDATE_IDLE, 7), UpdateDecision::Disabled);
        assert_eq!(c.request(true, 0, false, UPDATE_IDLE, 0), UpdateDecision::Disabled);

        // Pending swap queues newer requests and preserves max version.
        assert_eq!(c.request(false, 7, true, UPDATE_SWAPPING, 8), UpdateDecision::Swapping);
        assert_eq!(c.request(false, 7, true, UPDATE_SWAPPING, 9), UpdateDecision::Swapping);
        assert_eq!(c.take_queued_after_swap(8), Some(9));
        assert_eq!(c.take_queued_after_swap(9), None);

        // In-flight download queues highest version and emits it on completion.
        assert_eq!(c.request(false, 7, false, UPDATE_IDLE, 8), UpdateDecision::StartFetch);
        assert_eq!(c.request(false, 7, false, UPDATE_CHECKING, 11), UpdateDecision::AlreadyInFlight(UPDATE_CHECKING));
        assert_eq!(c.request(false, 7, false, UPDATE_CHECKING, 10), UpdateDecision::AlreadyInFlight(UPDATE_CHECKING));
        assert_eq!(c.finish_fetch(UPDATE_READY, 7), Some(11));
        assert_eq!(c.finish_fetch(UPDATE_READY, 11), None);
    }
}

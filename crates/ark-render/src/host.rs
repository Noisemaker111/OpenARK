//! Bridge between `ark_payload.dll` (`ark-render`) and `d3d11.dll` (`ark-loader`).
//!
//! All detours, vtable hooks, static byte patches, logging, and `UGameEngine::Tick` go through
//! the loader-owned `LoaderHostV1` table so hot-swapping to a newer signed payload
//! redirects every hook atomically between frames.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

pub use ark_loader_abi::{LoaderHostV1, UPDATE_CHECKING, UPDATE_IDLE, UPDATE_SWAPPING};
#[cfg(test)]
pub use ark_loader_abi::UPDATE_READY;

static CURRENT_HOST: AtomicUsize = AtomicUsize::new(0);
static DEACTIVATED: AtomicBool = AtomicBool::new(false);
static HOOKS_INSTALLED: AtomicU32 = AtomicU32::new(0);
static IS_HOTSWAP: AtomicBool = AtomicBool::new(false);

pub fn set_host(h: *const LoaderHostV1, is_hotswap: bool) {
    CURRENT_HOST.store(h as usize, Ordering::Release);
    DEACTIVATED.store(false, Ordering::Release);
    HOOKS_INSTALLED.store(0, Ordering::Release);
    IS_HOTSWAP.store(is_hotswap, Ordering::Release);
}

#[inline]
pub fn host() -> Option<&'static LoaderHostV1> {
    let p = CURRENT_HOST.load(Ordering::Acquire);
    if p == 0 {
        None
    } else {
        Some(unsafe { &*(p as *const LoaderHostV1) })
    }
}

#[inline]
pub fn is_hotswap() -> bool {
    IS_HOTSWAP.load(Ordering::Acquire)
}

#[inline]
pub fn mark_deactivated() {
    DEACTIVATED.store(true, Ordering::Release);
}

#[inline]
pub fn is_deactivated() -> bool {
    DEACTIVATED.load(Ordering::Acquire)
}

#[inline]
pub fn hooks_installed() -> u32 {
    HOOKS_INSTALLED.load(Ordering::Relaxed)
}

pub fn payload_version() -> u64 {
    host().map_or(0, |h| h.payload_version)
}

pub fn loader_version() -> u32 {
    host().map_or(0, |h| h.loader_version)
}

pub fn elapsed_ms() -> Option<u64> {
    host().map(|h| unsafe { (h.elapsed_ms_fn)() })
}

/// Writes a line through the loader's single synchronized log writer when hosted by `d3d11.dll`.
pub fn log(line: &str) -> bool {
    let Some(h) = host() else {
        return false;
    };
    unsafe { (h.log_fn)(line.as_ptr(), line.len()) };
    true
}

pub unsafe fn hook_detour(
    addr: usize,
    expected: &[u8],
    replacement: usize,
    orig_slot: &AtomicUsize,
) -> Result<usize, &'static str> {
    let h = host().ok_or("no loader host")?;
    let rc = unsafe { (h.hook_detour_fn)(addr, expected.as_ptr(), expected.len(), replacement, orig_slot) };
    if rc == 0 {
        HOOKS_INSTALLED.fetch_add(1, Ordering::Relaxed);
        Ok(orig_slot.load(Ordering::Acquire))
    } else {
        Err("loader hook_detour failed")
    }
}

pub unsafe fn hook_detour_rip(
    addr: usize,
    expected: &[u8],
    rip_disp_off: usize,
    rip_insn_end: usize,
    replacement: usize,
    orig_slot: &AtomicUsize,
) -> Result<usize, &'static str> {
    let h = host().ok_or("no loader host")?;
    let rc = unsafe {
        (h.hook_detour_rip_fn)(
            addr,
            expected.as_ptr(),
            expected.len(),
            rip_disp_off,
            rip_insn_end,
            replacement,
            orig_slot,
        )
    };
    if rc == 0 {
        HOOKS_INSTALLED.fetch_add(1, Ordering::Relaxed);
        Ok(orig_slot.load(Ordering::Acquire))
    } else {
        Err("loader hook_detour_rip failed")
    }
}

pub unsafe fn hook_replace(addr: usize, expected: &[u8], replacement: usize) -> Result<(), &'static str> {
    let h = host().ok_or("no loader host")?;
    let rc = unsafe { (h.hook_replace_fn)(addr, expected.as_ptr(), expected.len(), replacement) };
    if rc == 0 {
        HOOKS_INSTALLED.fetch_add(1, Ordering::Relaxed);
        Ok(())
    } else {
        Err("loader hook_replace failed")
    }
}

pub unsafe fn hook_vtable(
    vt_addr: usize,
    max_slots: usize,
    orig_fn: usize,
    replacement: usize,
    orig_slot: &AtomicUsize,
) -> Result<(), &'static str> {
    let h = host().ok_or("no loader host")?;
    let rc = unsafe { (h.hook_vtable_fn)(vt_addr, max_slots, orig_fn, replacement, orig_slot) };
    if rc == 0 {
        HOOKS_INSTALLED.fetch_add(1, Ordering::Relaxed);
        Ok(())
    } else {
        Err("loader hook_vtable failed")
    }
}

/// Hooks a vtable slot matching `orig_fn` when the caller already caches `orig_fn` itself.
pub unsafe fn hook_vtable_cached(
    vt_addr: usize,
    max_slots: usize,
    orig_fn: usize,
    replacement: usize,
) -> Result<(), &'static str> {
    let h = host().ok_or("no loader host")?;
    let rc = unsafe { (h.hook_vtable_fn)(vt_addr, max_slots, orig_fn, replacement, std::ptr::null()) };
    if rc == 0 {
        HOOKS_INSTALLED.fetch_add(1, Ordering::Relaxed);
        Ok(())
    } else {
        Err("loader hook_vtable failed")
    }
}

pub unsafe fn hook_vtable_slot(
    vt_addr: usize,
    slot: usize,
    replacement: usize,
    orig_slot: &AtomicUsize,
) -> Result<(), &'static str> {
    let h = host().ok_or("no loader host")?;
    let rc = unsafe { (h.hook_vtable_slot_fn)(vt_addr, slot, replacement, orig_slot) };
    if rc == 0 {
        HOOKS_INSTALLED.fetch_add(1, Ordering::Relaxed);
        Ok(())
    } else {
        Err("loader hook_vtable_slot failed")
    }
}

pub unsafe fn patch_bytes_once(addr: usize, expected: &[u8], replacement: &[u8]) -> Result<(), &'static str> {
    let h = host().ok_or("no loader host")?;
    let rc = unsafe {
        (h.patch_bytes_once_fn)(addr, expected.as_ptr(), expected.len(), replacement.as_ptr(), replacement.len())
    };
    if rc == 0 {
        HOOKS_INSTALLED.fetch_add(1, Ordering::Relaxed);
        Ok(())
    } else {
        Err("loader patch_bytes_once failed")
    }
}

pub unsafe fn register_engine_tick(
    vts: &[usize],
    orig_tick: usize,
    payload_tick: unsafe extern "system" fn(*mut c_void, f32, bool),
    orig_slot: &AtomicUsize,
) -> Result<(), &'static str> {
    let h = host().ok_or("no loader host")?;
    let rc = unsafe { (h.register_engine_tick_fn)(vts.as_ptr(), vts.len(), orig_tick, payload_tick, orig_slot) };
    if rc == 0 {
        HOOKS_INSTALLED.fetch_add(1, Ordering::Relaxed);
        Ok(())
    } else {
        Err("loader register_engine_tick failed")
    }
}

pub fn register_on_device(cb: Option<unsafe extern "C" fn()>) {
    if let Some(h) = host() {
        unsafe { (h.register_on_device_fn)(cb) };
    }
}

pub fn request_update(wanted_version: u64) -> i32 {
    host().map_or(UPDATE_IDLE, |h| unsafe { (h.request_update_fn)(wanted_version) })
}

pub fn poll_update() -> i32 {
    host().map_or(UPDATE_IDLE, |h| unsafe { (h.poll_update_fn)() })
}

pub fn report_player_name(name: &str) {
    if let Some(h) = host() {
        if !name.is_empty() {
            unsafe { (h.report_player_name_fn)(name.as_ptr(), name.len()) };
        }
    }
}

pub fn set_carryover_join(line: &str) {
    if let Some(h) = host() {
        if !line.is_empty() {
            unsafe { (h.set_carryover_join_fn)(line.as_ptr(), line.len()) };
        }
    }
}

pub fn take_carryover_join() -> Option<String> {
    let h = host()?;
    let mut buf = [0u8; 512];
    let n = unsafe { (h.take_carryover_join_fn)(buf.as_mut_ptr(), buf.len()) };
    if n == 0 {
        None
    } else {
        Some(String::from_utf8_lossy(&buf[..n]).into_owned())
    }
}

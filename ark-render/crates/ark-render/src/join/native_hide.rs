//! Suppresses ARK's native `"Installing %d Mods (%s)..."` loading-screen text and canvas
//! format string whenever the unified join overlay is active (or `modsync` is downloading).
//!
//! Replaces the competing Steam Workshop polling panel (`mod_panel/model.rs`, deleted in
//! Stage 115.2): one overlay owns all join/mod status, and native text stays hidden for
//! the entire active join (`SyncMods`, `ConnectServer`, `LoadGameData`, `LoadMap`, `Spawning`)
//! so stale `"Installing 1 Mods (Better Map)"` lines can never leak underneath the strip.

use core::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use game_toolkit::call::{GameFn, OrigSlot, fn_addr};
use game_toolkit::ptr::GamePtr;

/// Native `"Installing %d Mods (%s)..."` wide format string in `ShooterGame.exe` (PDB-verified).
const INSTALLING_STR_RVA: u32 = 0x40bb_a58;

const SYM_GET_MOD_DOWNLOAD_STATUS: &str = "?GetModDownloadStatus@SShooterLoadingScreen@@QEBA?AVFText@@XZ";
const SYM_FTEXT_FROM_STRING: &str = "?FromString@FText@@SA?AV1@VFString@@@Z";

/// Detour target `SShooterLoadingScreen::GetModDownloadStatus`:
/// `mov [rsp+10h],rdx; mov [rsp+8],rcx; sub rsp,88h` (shipping exe).
const GET_MOD_DOWNLOAD_STATUS_PROLOGUE: [u8; 17] =
    [0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x88, 0x00, 0x00, 0x00];

type FromStringFn = unsafe extern "system" fn(*mut c_void, *const crate::ue::FString) -> *mut c_void;
type GetModDownloadStatusFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> *mut c_void;

static ENABLED: AtomicBool = AtomicBool::new(false);
static HOOKED: AtomicBool = AtomicBool::new(false);
static STR_PATCHED: AtomicBool = AtomicBool::new(false);
static ORIG_GET_MOD_DOWNLOAD_STATUS: OrigSlot<GetModDownloadStatusFn> = OrigSlot::new();
static FROM_STRING_FN: OnceLock<Option<FromStringFn>> = OnceLock::new();

fn from_string() -> Option<FromStringFn> {
    *FROM_STRING_FN.get_or_init(|| {
        crate::ue::sym(SYM_FTEXT_FROM_STRING)
            .and_then(GameFn::from_addr)
            .map(GameFn::as_fn)
    })
}

/// Pure gating decision: hide native `"Installing N Mods"` whenever OpenARK's unified join
/// coordinator or `modsync` is actively handling a join/mod download.
pub const fn should_hide(enabled: bool, join_active: bool, modsync_downloading: bool) -> bool {
    enabled && (join_active || modsync_downloading)
}

fn hide_active() -> bool {
    should_hide(
        ENABLED.load(Ordering::Acquire),
        super::is_active(),
        crate::modsync::is_downloading(),
    )
}

pub fn install() {
    if !crate::in_shootergame()
        || crate::has_switch("-nomodpanel")
        || crate::has_switch("-noarkjoinoverlay")
        || crate::headless::requested()
        || crate::bench::is_bench_mode()
    {
        return;
    }
    ENABLED.store(true, Ordering::Release);
    if HOOKED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(addr) = crate::ue::sym(SYM_GET_MOD_DOWNLOAD_STATUS) else {
        crate::log("join/native_hide: GetModDownloadStatus symbol missing; native text stays");
        return;
    };
    match unsafe {
        crate::host::hook_detour(
            addr,
            &GET_MOD_DOWNLOAD_STATUS_PROLOGUE,
            fn_addr(get_mod_download_status_hook as GetModDownloadStatusFn),
            ORIG_GET_MOD_DOWNLOAD_STATUS.slot(),
        )
    } {
        Ok(_) => crate::log("join/native_hide: hooked GetModDownloadStatus"),
        Err(e) => {
            HOOKED.store(false, Ordering::Release);
            crate::log(&format!("join/native_hide: GetModDownloadStatus hook failed ({e}); native text stays"));
        }
    }
}

unsafe extern "system" fn get_mod_download_status_hook(this: *mut c_void, ret: *mut c_void) -> *mut c_void {
    if hide_active() {
        if let Some(f) = from_string() {
            // `FText::FromString(FString)` takes the FString by value and frees its FMalloc buffer.
            let empty = crate::ue::OwnedFString::new("").into_by_value();
            unsafe { f(ret, &empty) };
            return ret;
        }
    }
    match ORIG_GET_MOD_DOWNLOAD_STATUS.load() {
        Some(f) => unsafe { f(this, ret) },
        None => ret,
    }
}

/// Synchronizes the canvas format-string patch (`INSTALLING_STR_RVA`) with join activity.
pub fn sync_patch() {
    set_installing_string_hidden(hide_active());
}

/// Blanks or restores the first wide char of `"Installing %d Mods (%s)..."` at `INSTALLING_STR_RVA`,
/// guarded by an exact `"Inst"` prefix check so a game update fails closed.
fn set_installing_string_hidden(hidden: bool) {
    let Some(gp) = GamePtr::<u8>::new(crate::exe_base() + INSTALLING_STR_RVA as usize) else { return };
    let patched = STR_PATCHED.load(Ordering::Acquire);
    if hidden == patched {
        return;
    }
    const EXPECTED: [u16; 4] = [0x49, 0x6e, 0x73, 0x74]; // "Inst"
    let cur: Vec<u16> = (0..4).filter_map(|i| gp.read_at::<u16>(i * 2)).collect();
    let dst = gp.as_mut_ptr();
    if hidden {
        if cur.len() == 4 && cur[..] == EXPECTED[..] && unsafe { crate::ue::patch_bytes(dst, &[0, 0]) } {
            STR_PATCHED.store(true, Ordering::Release);
        }
    } else if cur.len() == 4 && cur[0] == 0 && cur[1..] == EXPECTED[1..] && unsafe { crate::ue::patch_bytes(dst, &[0x49, 0]) } {
        STR_PATCHED.store(false, Ordering::Release);
    }
}

pub fn on_deactivate() {
    ENABLED.store(false, Ordering::Release);
    set_installing_string_hidden(false);
}

#[cfg(test)]
mod tests {
    use super::should_hide;

    #[test]
    fn hides_native_text_whenever_join_or_modsync_is_active() {
        assert!(!should_hide(false, true, true));
        assert!(!should_hide(true, false, false));
        assert!(should_hide(true, true, false));
        assert!(should_hide(true, false, true));
    }
}

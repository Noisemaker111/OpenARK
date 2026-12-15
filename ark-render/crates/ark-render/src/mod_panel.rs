//! In-game mod download panel: same layered-window format as the Tiny streaming
//! panel (`tiny_overlay`), driven by ASE's own Workshop status instead of stream
//! bytes. Works in the full install and in Tiny — it only needs the payload live.
//!
//! Evidence (ShooterGame.pdb via `games/evolved/arkpdb` `pdbscan`, dev copy
//! `~/.openark/ase-dev/ARK`):
//! - The native "Installing %d Mods (%s)…" wide string is at RVA 0x40bba58. The
//!   Slate loading screen builds its text in `SShooterLoadingScreen::GetModDownloadStatus`
//!   (RVA 0x106e120, non-virtual, bound as a delegate in `Construct` 0x106e270) via
//!   `FText::FromString` (0x2225510); the canvas path formats the same string in
//!   `UShooterGameViewportClient::PostRender` (0x1075bc0, `FString::Printf__VA` 0x21e40a0).
//! - Downloads run through Steam: `FSteamWorkshop::GetStatus` (0x3aab510) calls
//!   ISteamUGC slot 30 (+0xF0, `GetItemDownloadInfo`) for got/total bytes and maps
//!   `FInstalledItemInfo` fields to `ModItemStatus` (1 ready, 2-6 progress, 7 failed).
//!   `FOnlineSubsystemSteam::GetModInstallStatus` (0x3a98930) forwards to it;
//!   `modsync` already polls the same vtable entry, so this panel only reads.
//! - `FOnlineSubsystemSteam::SteamWorkshop` is a `TSharedPtr` at +0x108;
//!   `FSteamWorkshop::ServerFoundMods` (`TArray<u64>`) is at +0x68 and
//!   `FSteamWorkshop::GetMod` (0x3aa9ba0) copies an `FInstalledItemInfo`
//!   (224 bytes; `Id` u64 at +0x00, `Title` FString at +0x08).
//!   `FSteamEOSCompositeSubsystem::Steam` (inner Steam subsystem) is also at +0x108.
//!
//! Sampling happens on the game thread (`tiny_overlay::on_game_context`, 500 ms
//! poll) so the engine's own Workshop maps are only touched from the thread that
//! owns them; the overlay thread just reads the model snapshot. All engine
//! pointer work goes through `game_toolkit` (`GamePtr`/`GameFn`/`OrigSlot`).
//!
//! Toggle: `client_options::MOD_PANEL` ("Mod download panel", applies next launch),
//! off with `-nomodpanel`.

pub(crate) mod model;

#[cfg(test)]
mod tests;

use core::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

pub use model::{MAX_ROWS, ModSample, ModView, STATUS_FAILED, STATUS_READY, overall_captions};

use game_toolkit::call::{GameFn, OrigSlot, fn_addr};
use game_toolkit::ptr::GamePtr;
use model::{ModProgressModel as Model, should_hide_native, union_ids};

const STEAM_WORKSHOP_OFF: usize = 0x108;
const SERVER_FOUND_MODS_OFF: usize = 0x68;
const INSTALLED_ITEM_INFO_BYTES: usize = 224;
const INSTALLING_STR_RVA: u32 = 0x40bb_a58;

const SYM_GET_MOD_DOWNLOAD_STATUS: &str = "?GetModDownloadStatus@SShooterLoadingScreen@@QEBA?AVFText@@XZ";
const SYM_FTEXT_FROM_STRING: &str = "?FromString@FText@@SA?AV1@VFString@@@Z";
const SYM_GET_MOD: &str = "?GetMod@FSteamWorkshop@@QEAA_N_KAEAUFInstalledItemInfo@@@Z";
const SYM_ITEM_INFO_DTOR: &str = "??1FInstalledItemInfo@@QEAA@XZ";
/// Detour target is `GetModDownloadStatus`: mov [rsp+10h],rdx; mov [rsp+8],rcx; sub rsp,88h.
// mov [rsp+10h],rdx; mov [rsp+8],rcx; sub rsp,88h (imm32 form, 7 bytes) - read from the shipping exe.
const GET_MOD_DOWNLOAD_STATUS_PROLOGUE: [u8; 17] =
    [0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x88, 0x00, 0x00, 0x00];

const SUBSCRIBE_IMPLS: [&str; 3] = [
    "?SubscribeAndInstall@FSteamEOSCompositeSubsystem@@UEAA_N_K@Z",
    "?SubscribeAndInstall@FOnlineSubsystemSteam@@UEAA_N_K@Z",
    "?SubscribeAndInstall@FOnlineSubsystemEOS@@UEAA_N_K@Z",
];
const STATUS_IMPLS: [&str; 3] = [
    "?GetModInstallStatus@FSteamEOSCompositeSubsystem@@UEAAX_KAEAW4ModItemStatus@@AEA_K2@Z",
    "?GetModInstallStatus@FOnlineSubsystemSteam@@UEAAX_KAEAW4ModItemStatus@@AEA_K2@Z",
    "?GetModInstallStatus@FOnlineSubsystemEOS@@UEAAX_KAEAW4ModItemStatus@@AEA_K2@Z",
];

type StatusFn = unsafe extern "system" fn(*mut c_void, u64, *mut i32, *mut u64, *mut u64);
type GetModFn = unsafe extern "system" fn(*mut c_void, u64, *mut u8) -> bool;
type DtorFn = unsafe extern "system" fn(*mut u8);
type FromStringFn = unsafe extern "system" fn(*mut c_void, *const crate::ue::FString) -> *mut c_void;
type GetModDownloadStatusFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> *mut c_void;

struct Fns {
    get_mod: Option<GetModFn>,
    item_info_dtor: Option<DtorFn>,
    from_string: Option<FromStringFn>,
}

static MODEL: Mutex<Option<Model>> = Mutex::new(None);
static OFFERED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static ENABLED: AtomicBool = AtomicBool::new(false);
static HOOKED: AtomicBool = AtomicBool::new(false);
static ORIG_GET_MOD_DOWNLOAD_STATUS: OrigSlot<GetModDownloadStatusFn> = OrigSlot::new();
static STR_PATCHED: AtomicBool = AtomicBool::new(false);
static FNS: std::sync::OnceLock<Fns> = std::sync::OnceLock::new();
static ARK_IN_STEAM: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

fn ark_in_steam() -> bool {
    *ARK_IN_STEAM.get_or_init(crate::modsync::anon::ark_installed_in_steam)
}

/// Pure decision: Tiny uses its own top join strip for mod downloads, never the Steam
/// Workshop centred panel (which reads 0/0 and stalls when ARK is not installed in Steam).
pub(crate) fn use_tiny_strip_only(owns_join_strip: bool, ark_installed_in_steam: bool) -> bool {
    owns_join_strip || !ark_installed_in_steam
}

fn resolve_fn<F: Copy>(name: &str) -> Option<F> {
    crate::ue::sym(name).and_then(GameFn::from_addr).map(GameFn::as_fn)
}

fn fns() -> &'static Fns {
    FNS.get_or_init(|| Fns {
        get_mod: resolve_fn(SYM_GET_MOD),
        item_info_dtor: resolve_fn(SYM_ITEM_INFO_DTOR),
        from_string: resolve_fn(SYM_FTEXT_FROM_STRING),
    })
}

fn option_on() -> bool {
    ark_contracts::client_options::Options::load().0[ark_contracts::client_options::MOD_PANEL]
}

fn with_model<R>(f: impl FnOnce(&mut Model) -> R) -> Option<R> {
    MODEL.lock().ok()?.as_mut().map(f)
}

/// Starts the panel hooks + window when the user toggle is on. Safe in the full
/// install and in Tiny; never touches the Steam folders.
pub fn start() {
    if !crate::in_shootergame()
        || crate::has_switch("-nomodpanel")
        || crate::headless::requested()
        || crate::bench::is_bench_mode()
        || !option_on()
    {
        return;
    }
    ENABLED.store(true, Ordering::Release);
    let now = crate::diag::elapsed_ms();
    if let Ok(mut g) = MODEL.lock() {
        if g.is_none() {
            *g = Some(Model::new(now));
        }
    }
    install_hook();
    crate::tiny_overlay::window::ensure_thread();
    crate::log("mod_panel: started");
}

fn install_hook() {
    if HOOKED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(addr) = crate::ue::sym(SYM_GET_MOD_DOWNLOAD_STATUS) else {
        crate::log("mod_panel: GetModDownloadStatus symbol missing; native text stays");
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
        Ok(_) => crate::log("mod_panel: hooked GetModDownloadStatus"),
        Err(e) => {
            HOOKED.store(false, Ordering::Release);
            crate::log(&format!("mod_panel: GetModDownloadStatus hook failed ({e}); native text stays"));
        }
    }
}

fn panel_active(now_ms: u64) -> bool {
    !use_tiny_strip_only(crate::tiny_overlay::owns_join_strip(), ark_in_steam())
        && with_model(|m| m.view(now_ms)).flatten().is_some()
}

fn hide_active() -> bool {
    let now = crate::diag::elapsed_ms();
    crate::modsync::is_downloading() || (ENABLED.load(Ordering::Acquire) && panel_active(now))
}

unsafe extern "system" fn get_mod_download_status_hook(this: *mut c_void, ret: *mut c_void) -> *mut c_void {
    if hide_active() {
        if let Some(f) = fns().from_string {
            // `FText::FromString(FString)` takes the string by value: the callee owns and frees
            // its buffer with FMalloc. A static Rust buffer here crashed the loading screen
            // (FMallocBinned::FreeInternal under STextBlock::ComputeDesiredSize, 2026-12-13
            // 14:55 crashstack). By-value means owned: empty text gives no buffer to free.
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

/// Mod ids an install path is about to download (`modsync`); unioned with the
/// engine's own `ServerFoundMods` list at sample time.
pub fn offer_ids(ids: &[u64]) {
    if let Ok(mut g) = OFFERED.lock() {
        for &id in ids {
            if id != 0 && !g.contains(&id) {
                g.push(id);
            }
        }
    }
}

/// Clears mod ids previously offered by `modsync` once the batch finishes.
pub fn clear_offered() {
    if let Ok(mut g) = OFFERED.lock() {
        g.clear();
    }
}

fn vtable_entry(obj: *mut c_void, impls: &[usize]) -> Option<usize> {
    let gp = GamePtr::<c_void>::from_ptr(obj)?;
    let vt_addr = gp.read_at::<usize>(0)?;
    let vt = GamePtr::<usize>::new(vt_addr)?;
    (0..64).filter_map(|i| vt.read_at(i * 8)).find(|f| impls.contains(f))
}

fn impl_addrs(names: &[&str]) -> Vec<usize> {
    let Some(syms) = crate::symbols() else { return Vec::new() };
    let base = crate::exe_base();
    names.iter().filter_map(|n| syms.rva(n)).map(|r| base + r as usize).collect()
}

/// Engine-reported mod ids from `FSteamWorkshop::ServerFoundMods`, when the
/// subsystem is (or wraps) the Steam one. Pointer reads only, game thread.
fn engine_mod_ids(sub: *mut c_void, subscribe_addrs: &[usize]) -> Vec<u64> {
    let Some(ws) = steam_workshop(sub, subscribe_addrs) else { return Vec::new() };
    let Some(ws_gp) = GamePtr::<c_void>::from_ptr(ws) else { return Vec::new() };
    let (Some(data_addr), Some(num)) = (ws_gp.read_at::<usize>(SERVER_FOUND_MODS_OFF), ws_gp.read_at::<i32>(SERVER_FOUND_MODS_OFF + 8)) else {
        return Vec::new();
    };
    if !(1..=4096).contains(&num) {
        return Vec::new();
    }
    let Some(data) = GamePtr::<u64>::new(data_addr) else { return Vec::new() };
    (0..num as usize)
        .filter_map(|i| data.read_at(i * 8))
        .filter(|&id| id != 0 && id < (1u64 << 63))
        .collect()
}

fn steam_workshop(sub: *mut c_void, subscribe_addrs: &[usize]) -> Option<*mut c_void> {
    // FOnlineSubsystemSteam: SteamWorkshop TSharedPtr object at +0x108.
    // FSteamEOSCompositeSubsystem: inner Steam subsystem pointer at +0x108.
    let is_steam = vtable_entry(sub, &subscribe_addrs[1..2]).is_some();
    let owner = if is_steam {
        sub
    } else if vtable_entry(sub, &subscribe_addrs[0..1]).is_some() {
        let sub_gp = GamePtr::<c_void>::from_ptr(sub)?;
        let inner_addr = sub_gp.read_at::<usize>(STEAM_WORKSHOP_OFF)?;
        let inner = GamePtr::<c_void>::new(inner_addr)?.as_mut_ptr();
        if vtable_entry(inner, &subscribe_addrs[1..2]).is_none() {
            return None;
        }
        inner
    } else {
        return None;
    };
    let owner_gp = GamePtr::<c_void>::from_ptr(owner)?;
    let ws_addr = owner_gp.read_at::<usize>(STEAM_WORKSHOP_OFF)?;
    let ws = GamePtr::<c_void>::new(ws_addr)?.as_mut_ptr();
    (!ws.is_null()).then_some(ws)
}

fn mod_title(ws: *mut c_void, id: u64) -> Option<String> {
    let get_mod = fns().get_mod?;
    let mut buf = [0u64; INSTALLED_ITEM_INFO_BYTES / 8];
    let ptr = buf.as_mut_ptr().cast::<u8>();
    if !unsafe { get_mod(ws, id, ptr) } {
        return None;
    }
    let title = (buf[0] == id).then(|| {
        let fs_ptr = unsafe { ptr.add(8) }.cast::<crate::ue::FString>();
        crate::ue::read_fstring(fs_ptr)
    });
    if let Some(d) = fns().item_info_dtor {
        unsafe { d(ptr) };
    }
    title.filter(|t| !t.is_empty())
}

/// Game-thread sample (500 ms, from `tiny_overlay::on_game_poll`).
pub fn on_game_tick(now_ms: u64) {
    if !ENABLED.load(Ordering::Acquire) {
        return;
    }
    // On Tiny, SteamCMD downloads mods and the top join strip displays them; never poll
    // Steam's Workshop status into the centred panel (it reads 0/0 and reports stalled).
    if use_tiny_strip_only(crate::tiny_overlay::owns_join_strip(), ark_in_steam()) {
        sync_native_patch(now_ms);
        return;
    }
    let Some(sub) = crate::modsync::subsystem() else { return };
    let status_addrs = impl_addrs(&STATUS_IMPLS);
    let Some(status_addr) = vtable_entry(sub, &status_addrs) else { return };
    let Some(status) = GameFn::<StatusFn>::from_addr(status_addr).map(GameFn::as_fn) else { return };
    let subscribe_addrs = impl_addrs(&SUBSCRIBE_IMPLS);
    let offered = OFFERED.lock().map(|g| g.clone()).unwrap_or_default();
    let ids = union_ids(&engine_mod_ids(sub, &subscribe_addrs), &offered);
    if ids.is_empty() {
        sync_native_patch(now_ms);
        return;
    }
    let ws = steam_workshop(sub, &subscribe_addrs);
    let mut samples = Vec::with_capacity(ids.len());
    for &id in &ids {
        let (mut st, mut got, mut total) = (0i32, 0u64, 0u64);
        unsafe { status(sub, id, &mut st, &mut got, &mut total) };
        samples.push(ModSample { id, status: st.max(0) as u32, got, total });
    }
    with_model(|m| {
        if let Some(ws) = ws {
            for &id in &ids {
                if let Some(t) = mod_title(ws, id) {
                    m.set_title(id, t);
                }
            }
        }
        m.update(now_ms, &samples);
    });
    sync_native_patch(now_ms);
}

/// True while mods are still downloading (Stage 56: the loading screen is
/// then the mod_download screen). Unlike [`view`] this ignores the panel
/// toggle, so detection works with the panel off too.
pub fn downloading(now_ms: u64) -> bool {
    crate::modsync::is_downloading()
        || (!use_tiny_strip_only(crate::tiny_overlay::owns_join_strip(), ark_in_steam())
            && with_model(|m| m.view(now_ms)).flatten().is_some_and(|v| !v.finished))
}

/// Overlay-thread frame (window thread via `tiny_overlay::window`).
pub fn view(now_ms: u64) -> Option<ModView> {
    if !ENABLED.load(Ordering::Acquire)
        || use_tiny_strip_only(crate::tiny_overlay::owns_join_strip(), ark_in_steam())
    {
        return None;
    }
    with_model(|m| m.view(now_ms)).flatten()
}

fn sync_native_patch(now_ms: u64) {
    let hide = should_hide_native(true, panel_active(now_ms) || crate::modsync::is_downloading());
    set_installing_string_hidden(hide);
}

/// Blank/restore the canvas format string at RVA 0x40bba58 (first wide char only),
/// guarded by an exact prefix check so a game update fails closed (text stays).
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
    if let Ok(mut g) = MODEL.lock() {
        *g = None;
    }
    if let Ok(mut g) = OFFERED.lock() {
        g.clear();
    }
}

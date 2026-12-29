//! Startup mod sync, join mod-status parity, and MainMenu freeze guard on Tiny.
//!
//! 1. `FSteamWorkshop::UpdateItemInstall` (0x3aab860):
//!    - When `Content/Mods/<id>.mod` parses for `id` and `Content/Mods/<id>/mod.info`
//!      exists, mark `RetrievedInfo=1`, `Installed=1`, `HasError=0` and return `false`
//!      ("done") so `FSteamWorkshop::Tick` counts it ready and `GetStatus` reports
//!      `IS_Ready`. Do NOT call `FinializeItemInstall` (0x3aab2b0): disassembly shows
//!      it opens `InfoFilePath` with `CreateFileWriter` to overwrite `<id>.mod`, not
//!      read it.
//!    - On Tiny (ARK not installed in Steam), Steam never downloads Workshop items:
//!      handing an uninstalled Steam subscription (e.g. a user's old Workshop sub not
//!      used by the server) to stock makes `UpdateItemInstall` return `true` every
//!      frame forever, sticking ARK's menu on "Installing 1 Mods (...)" and blocking
//!      the session browser. Returning `false` with `Installed=0` stops that stall
//!      without falsely marking the mod installed.
//! 2. `FSteamWorkshop::GetStatus` (0x3aab510):
//!    - `UEngine::TickWorldTravel` (0x2d7b9a0) checks `GetModInstallStatus(id)` before
//!      advancing a join. If `id` is absent from `FSteamWorkshop::Items` or was already
//!      in `Items` with `Installed=0`, stock returns `IS_None`/`IS_Waiting` and waits
//!      on Steam forever. On Tiny, whenever stock does not return `IS_Ready` (1) and
//!      the mod is complete on disk, answer `IS_Ready` (1) immediately.
//! 3. `UShooterGameInstance::LoadGameMedia` (vtable slot 84 of `UShooterGameInstance`):
//!    - Stock (`UShooterGameInstance::LoadGameMedia` 0xf06340) just calls
//!      `UPrimalGlobals::AsyncLoadGameMedia` (0x825140) on the game singleton, which
//!      async-loads `PrimalGameDataAsset` (+0x38); `FinishedLoadingGameMedia`
//!      (0x825c00) then constructs the object into `PrimalGameData` (+0x28) and sets
//!      `bGameMediaLoaded` (+0x108). On Tiny the load runs synchronously via
//!      `VerifyImport -> LoadPackage -> OpenRead`, freezing the MainMenu game thread
//!      for 74–104 s while mods download.
//!    - `UShooterEngine::LoadGameMods` (0xee62f0) only calls `AsyncLoadGameMedia`
//!      (0xee64d1, then `FlushAsyncLoading`) when `ModList.Num() > 0` (`cmp [rax+8],0`
//!      at 0xee6351); a 0-mod join takes the fallthrough, which never loads the asset,
//!      so `PrimalGameData` stays `NULL` and `AShooterGameState::BeginPlay` crashes.
//!      Therefore the speculative MainMenu call is deferred ONLY while `modsync` is
//!      actively downloading a batch with mods pending — a modded join's
//!      `LoadGameMods` loads the media under the loading screen — and runs stock in
//!      every other case (idle menu, 0-mod join, local `--map`), so nothing ever
//!      enters `BeginPlay` with `PrimalGameData == NULL`. A call deferred during a
//!      download is replayed once the download ends (see `replay_deferred_media`).
//!    - The media is about 29,000 package files, opened one at a time on the game's own
//!      thread. A first open costs up to 10-16 ms on a busy PC, which froze the menu for
//!      57 s and a join for 172 s (Dec 26). On Tiny the menu's call is also held while the
//!      open-ahead workers go over those files (`loadfix::walk_packages`). Browse starts a
//!      held load at once, so a join sees stock's order. The walk itself starts on the first
//!      frame: a join from the app leaves the menu before `LoadGameMedia` is ever called, and
//!      then loaded all of it with nothing opened ahead.
//! 4. `UPrimalGlobals::FinishLoadGameMedia` (0x8256a0): what Join calls to finish that load
//!    before anything is sent to the server. It is profiled as a load, and its files are
//!    opened ahead too.

use core::ffi::c_void;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use game_toolkit::call::{GameFn, OrigSlot};
use game_toolkit::ptr::GamePtr;

const SYM_UPDATE_ITEM_INSTALL: &str = "?UpdateItemInstall@FSteamWorkshop@@AEAA_NAEAUFInstalledItemInfo@@@Z";
const SYM_GET_STATUS: &str = "?GetStatus@FSteamWorkshop@@QEAAX_KAEAW4ModItemStatus@@AEA_K2@Z";
const SYM_VT_GAME_INSTANCE: &str = "??_7UShooterGameInstance@@6BUObject@@@";
const SYM_FINISH_LOAD_GAME_MEDIA: &str = "?FinishLoadGameMedia@UPrimalGlobals@@QEAAXXZ";
/// The package `AsyncLoadGameMedia` loads by name, beside the `PrimalGameDataAsset` ones.
const MESH_BUNDLE: &str = "/Game/PrimalEarth/CoreBlueprints/MESHBUNDLE";
const SLOT_LOAD_GAME_MEDIA: usize = 84; // 0x2A0 / 8 -> UShooterGameInstance::LoadGameMedia (0x00f06340)

const IS_READY: i32 = 1;
/// `FInstalledItemInfo` is 224 bytes; flags follow `ModMetaInfo` (PDB `class FInstalledItemInfo`).
const OFF_ID: usize = 0x00;
const OFF_RETRIEVED_INFO: usize = 0xb8;
const OFF_INSTALLED: usize = 0xba;
const OFF_HAS_ERROR: usize = 0xbb;
/// Detour target prologue: push rbp; push rbx; push rdi; push r13; lea rbp,[rsp-26e8h].
const UPDATE_ITEM_INSTALL_PROLOGUE: [u8; 14] = [0x40, 0x55, 0x53, 0x57, 0x41, 0x55, 0x48, 0x8d, 0xac, 0x24, 0x18, 0xd9, 0xff, 0xff];
/// Detour target prologue (0x3aab510): mov [rsp+18h],rbx; push rbp; push rsi; push rdi; push r12; push r15; sub rsp,40h.
const GET_STATUS_PROLOGUE: [u8; 16] = [0x48, 0x89, 0x5c, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x57, 0x48, 0x83, 0xec, 0x40];

/// Detour target prologue (0x8256a0): mov [rsp+8],rcx; sub rsp,0B8h; mov rax,[rsp+0C0h].
const FINISH_LOAD_GAME_MEDIA_PROLOGUE: [u8; 20] =
    [0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0xb8, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x84, 0x24, 0xc0, 0x00, 0x00, 0x00];

type UpdateItemInstallFn = unsafe extern "system" fn(*mut c_void, *mut u8) -> bool;
type GetStatusFn = unsafe extern "system" fn(*mut c_void, u64, *mut i32, *mut u64, *mut u64);
type LoadGameMediaFn = unsafe extern "system" fn(*mut c_void);

static ORIG: OrigSlot<UpdateItemInstallFn> = OrigSlot::new();
static ORIG_GET_STATUS: OrigSlot<GetStatusFn> = OrigSlot::new();
static ORIG_LOAD_GAME_MEDIA: AtomicUsize = AtomicUsize::new(0);
static ORIG_FINISH_LOAD_GAME_MEDIA: OrigSlot<LoadGameMediaFn> = OrigSlot::new();
static HOOKED: AtomicBool = AtomicBool::new(false);
static LOGGED_READY: AtomicBool = AtomicBool::new(false);
static LOGGED_GET_STATUS: AtomicBool = AtomicBool::new(false);
static LOGGED_DEFERRED_MEDIA: AtomicBool = AtomicBool::new(false);
/// GameInstance `this` of a `LoadGameMedia` call held for a mod download or for the
/// open-ahead walk, replayed by `replay_deferred_media`. 0 = nothing held.
static DEFERRED_MEDIA_THIS: AtomicUsize = AtomicUsize::new(0);
static ARK_IN_STEAM: OnceLock<bool> = OnceLock::new();
/// The core data's files are being opened ahead (once per run).
static MEDIA_WALKED: AtomicBool = AtomicBool::new(false);

fn ark_in_steam() -> bool {
    *ARK_IN_STEAM.get_or_init(super::anon::ark_installed_in_steam)
}

/// What the `UpdateItemInstall` detour does with one `Items` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Complete on disk: set `Installed`, clear `HasError`, report done.
    MarkReady,
    /// Tiny (ARK not in Steam) and absent on disk: Steam will never download it,
    /// so report not-installing (`false`) without marking `Installed=1`.
    SkipOnTiny,
    /// Hand the call to stock unchanged.
    Stock,
}

/// Pure decision: a complete local copy is ready even after a past error flag;
/// an absent item on Tiny skips Steam's stuck installer; full Steam installs stay stock.
pub fn decide(complete_on_disk: bool, ark_installed_in_steam: bool) -> Action {
    if complete_on_disk {
        Action::MarkReady
    } else if !ark_installed_in_steam {
        Action::SkipOnTiny
    } else {
        Action::Stock
    }
}

/// Pure decision for `GetStatus`: a complete local mod always answers `IS_Ready`
/// even when stock `FSteamWorkshop::GetStatus` does not know about it (including
/// full Steam installs with anonymously downloaded mods).
pub fn should_override_status_ready(stock_status: i32, complete_on_disk: bool, _ark_installed_in_steam: bool) -> bool {
    stock_status != IS_READY && complete_on_disk
}

/// Pure decision for speculative MainMenu `LoadGameMedia`: defer while its files are still
/// being opened ahead (`walking`; Browse starts a held load itself), or while `modsync`
/// is actively downloading a batch that has mods pending. A modded join's
/// `UShooterEngine::LoadGameMods` then loads the media itself (`ModList.Num() > 0`),
/// so the MainMenu never freezes for 74–104 s during the download. In every other
/// case — idle menu, a 0-mod join (`pending_mods == 0`), or a local `--map` with no
/// join at all — stock must run: `LoadGameMods` skips `AsyncLoadGameMedia` for
/// 0 mods, so deferring there leaves `UPrimalGlobals::PrimalGameData` `NULL` and
/// crashes `AShooterGameState::BeginPlay`. Fail-open to stock whenever the pending
/// count is not proven nonzero.
pub fn should_defer_menu_media(modsync_downloading: bool, pending_mods: usize, walking: bool) -> bool {
    walking || (modsync_downloading && pending_mods > 0)
}

/// Pure decision for replaying a `LoadGameMedia` call deferred during a download:
/// replay as soon as the deferral reason is gone, so a cancelled modded join can
/// never leave the client media-less for its next (possibly 0-mod) travel.
pub fn should_replay_deferred(deferred: bool, modsync_downloading: bool, pending_mods: usize, walking: bool) -> bool {
    deferred && !should_defer_menu_media(modsync_downloading, pending_mods, walking)
}

/// `/Game/A/B.B` (an asset reference) as the package it is in.
fn package_of(asset: &str) -> Option<String> {
    let package = asset.split('.').next().unwrap_or_default();
    package.starts_with("/Game/").then(|| package.to_string())
}

fn primal_globals() -> Option<GamePtr<c_void>> {
    crate::ue::sym(crate::browserfix::SYM_GENGINE)
        .and_then(GamePtr::<c_void>::new)
        .and_then(|p| GamePtr::<c_void>::new(p.read_at::<usize>(0)?))
        .and_then(|engine| GamePtr::<c_void>::new(engine.read_at::<usize>(crate::game::field::UEngine_GameSingleton)?))
}

/// True once the core game data is in memory. A load with it opens about 4,500 files, one
/// without it about 40,500.
pub(crate) fn game_media_loaded() -> bool {
    primal_globals()
        .and_then(|g| g.read_at::<u8>(crate::game::field::UPrimalGlobals_bGameMediaLoaded))
        .is_some_and(|b| b != 0)
}

/// The packages `AsyncLoadGameMedia` asks for, read from the live game singleton.
fn media_packages() -> Vec<String> {
    use crate::game::field::{UPrimalGlobals_PrimalGameDataAsset, UPrimalGlobals_PrimalGameDataAssetExtended};
    let mut out = vec![MESH_BUNDLE.to_string()];
    let Some(globals) = primal_globals() else { return out };
    let string_at = |addr: usize| GamePtr::<crate::ue::FString>::new(addr).map(|s| crate::ue::read_fstring(s.as_ptr()));
    let base = globals.addr();
    out.extend(string_at(base + UPrimalGlobals_PrimalGameDataAsset).and_then(|s| package_of(&s)));
    let list = base + UPrimalGlobals_PrimalGameDataAssetExtended;
    if let Some((data, num)) = GamePtr::<c_void>::new(list).and_then(|a| Some((a.read_at::<usize>(0)?, a.read_at::<i32>(8)?))) {
        for i in 0..num.clamp(0, 64) as usize {
            out.extend(string_at(data + i * core::mem::size_of::<crate::ue::FString>()).and_then(|s| package_of(&s)));
        }
    }
    out
}

/// `-nomodready` leaves every hook in this module uninstalled, including the
/// `LoadGameMedia` deferral above — stock behaviour throughout.
pub fn hooks_enabled(nomodready: bool) -> bool {
    !nomodready
}

/// True when `Content/Mods/<id>.mod` is a descriptor for `id` (first u64 is the id,
/// as `modsync::mod_file` writes it) and `Content/Mods/<id>/mod.info` is non-empty.
pub fn complete_local_mod_in(mods_dir: &Path, id: u64) -> bool {
    if id == 0 {
        return false;
    }
    let descriptor = mods_dir.join(format!("{id}.mod"));
    let header_ok = std::fs::read(&descriptor)
        .ok()
        .and_then(|b| b.get(0..8).map(|h| u64::from_le_bytes(h.try_into().unwrap()) == id))
        .unwrap_or(false);
    let info_ok = std::fs::metadata(mods_dir.join(id.to_string()).join("mod.info"))
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false);
    header_ok && info_ok
}

pub(crate) fn complete_local_mod(id: u64) -> bool {
    super::mods_dir().is_some_and(|d| complete_local_mod_in(&d, id))
}

/// Live address handed to the loader stub. `fn_addr` over a typed fn-pointer
/// value, never `fn_addr(hook_item)`: `fn_addr` returns 0 for a bare fn item.
fn hook_addr() -> usize {
    game_toolkit::call::fn_addr(update_item_install_hook as UpdateItemInstallFn)
}

fn get_status_hook_addr() -> usize {
    game_toolkit::call::fn_addr(get_status_hook as GetStatusFn)
}

fn load_game_media_hook_addr() -> usize {
    game_toolkit::call::fn_addr(load_game_media_hook as LoadGameMediaFn)
}

/// Fields stock's done paths leave set: `Installed` flips the gate (Tick's counter,
/// `GetStatus` -> IS_Ready); `HasError` clears; `RetrievedInfo` records that the `.mod`
/// is known, as `LoadInstalledMods` does.
const READY_FLAG_WRITES: [(usize, u8); 3] = [(OFF_RETRIEVED_INFO, 1), (OFF_INSTALLED, 1), (OFF_HAS_ERROR, 0)];

/// Replays a `LoadGameMedia` call deferred during a mod download, on the game
/// thread (both callers are game-thread workshop hooks), once no modded download
/// is in flight. Stock's `AsyncLoadGameMedia` guards on `bGameMediaLoaded` /
/// `bStartedAsyncLoad`, so a replay after `LoadGameMods` already loaded the media
/// is a no-op. The exchange-to-0 claims the replay exactly once.
fn replay_deferred_media() {
    if DEFERRED_MEDIA_THIS.load(Ordering::Acquire) != 0
        && should_replay_deferred(true, super::is_downloading(), pending_mods(), crate::loadfix::walking())
    {
        start_held_media();
        crate::loadfix::walk_installed_mods();
    }
}

/// Game thread, each frame: starts a held media load as soon as nothing holds it, then has the
/// installed mods' files opened ahead of a join.
pub(crate) fn on_game_tick() {
    if !MEDIA_WALKED.load(Ordering::Relaxed) && primal_globals().is_some() {
        MEDIA_WALKED.store(true, Ordering::Relaxed);
        if !game_media_loaded() {
            crate::loadfix::walk_packages(&media_packages());
        }
    }
    replay_deferred_media();
}

/// Starts a held `LoadGameMedia` now (a join or a local map begins). No-op when none is held.
pub(crate) fn start_held_media() {
    let this = DEFERRED_MEDIA_THIS.load(Ordering::Acquire);
    if this == 0 {
        return;
    }
    if DEFERRED_MEDIA_THIS.compare_exchange(this, 0, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    if let Some(f) = GameFn::<LoadGameMediaFn>::from_addr(ORIG_LOAD_GAME_MEDIA.load(Ordering::Acquire)) {
        crate::log("modsync: starting the held LoadGameMedia");
        let this_ptr = GamePtr::<c_void>::new(this).map_or(core::ptr::null_mut(), |gp| gp.as_mut_ptr());
        unsafe { f.as_fn()(this_ptr) };
    }
}

/// Mods in the `modsync` batch currently downloading, or 0 when no batch is live
/// (idle menu, 0-mod join — `modsync::start` never creates a batch for 0 mods — or
/// a local `--map`). This is the `ModList.Num()` the engine will travel with.
fn pending_mods() -> usize {
    super::download_progress().map_or(0, |p| p.total)
}

unsafe extern "system" fn update_item_install_hook(workshop: *mut c_void, info: *mut u8) -> bool {
    replay_deferred_media();
    if let Some(gp) = GamePtr::<u8>::from_ptr(info) {
        // Stock early-out: an already-installed entry is done (0x3aab860:
        // `cmp [rbx+0BAh]` -> return false). Checking first also keeps the
        // per-frame disk probe to once per mod.
        if gp.read_at::<u8>(OFF_INSTALLED) == Some(1) {
            return false;
        }
        if let Some(id) = gp.read_at::<u64>(OFF_ID) {
            match decide(complete_local_mod(id), ark_in_steam()) {
                Action::MarkReady => {
                    for (off, val) in READY_FLAG_WRITES {
                        let _ = gp.write_at(off, val);
                    }
                    if !LOGGED_READY.swap(true, Ordering::Relaxed) {
                        crate::log(&format!(
                            "modsync: mod {id} complete on disk; startup sync counts it ready (no Steam copy)"
                        ));
                    }
                    return false;
                }
                Action::SkipOnTiny => {
                    return false;
                }
                Action::Stock => {}
            }
        }
    }
    match ORIG.load() {
        Some(f) => unsafe { f(workshop, info) },
        None => true,
    }
}

unsafe extern "system" fn get_status_hook(
    workshop: *mut c_void,
    id: u64,
    status: *mut i32,
    got: *mut u64,
    total: *mut u64,
) {
    replay_deferred_media();
    if let Some(f) = ORIG_GET_STATUS.load() {
        unsafe { f(workshop, id, status, got, total) };
    }
    if let Some(st_ptr) = GamePtr::<i32>::from_ptr(status) {
        let cur = st_ptr.read_at::<i32>(0).unwrap_or(0);
        if should_override_status_ready(cur, complete_local_mod(id), ark_in_steam()) {
            let _ = st_ptr.write_at(0, IS_READY);
            if !LOGGED_GET_STATUS.swap(true, Ordering::Relaxed) {
                crate::log(&format!(
                    "modsync: GetStatus({id}) stock={cur} -> IS_Ready (complete on disk)"
                ));
            }
        }
    }
}

unsafe extern "system" fn load_game_media_hook(this: *mut c_void) {
    // Hold it during an in-flight modded download: that join's `LoadGameMods`
    // (`ModList.Num() > 0`) loads the media under the loading screen. Hold it too while the
    // workers open its files. Otherwise run stock — a 0-mod `LoadGameMods` never loads it, and
    // a local `--map` has no `LoadGameMods` at all, so this is the only `PrimalGameData` load.
    let walking = crate::loadfix::walk_packages(&media_packages());
    if should_defer_menu_media(super::is_downloading(), pending_mods(), walking) {
        DEFERRED_MEDIA_THIS.store(this.addr(), Ordering::Release);
        if !LOGGED_DEFERRED_MEDIA.swap(true, Ordering::Relaxed) {
            crate::log(if walking {
                "modsync: MainMenu LoadGameMedia held while its files are opened ahead"
            } else {
                "modsync: deferred speculative MainMenu LoadGameMedia during mod download (loaded on mod join)"
            });
        }
        return;
    }
    DEFERRED_MEDIA_THIS.store(0, Ordering::Release);
    if let Some(f) = GameFn::<LoadGameMediaFn>::from_addr(ORIG_LOAD_GAME_MEDIA.load(Ordering::Acquire)) {
        unsafe { f.as_fn()(this) };
    }
}

/// Join finishes the media load here, on the game thread, before it contacts the server.
unsafe extern "system" fn finish_load_game_media_hook(this: *mut c_void) {
    let loaded = GamePtr::<c_void>::from_ptr(this)
        .and_then(|g| g.read_at::<u8>(crate::game::field::UPrimalGlobals_bGameMediaLoaded))
        .is_none_or(|b| b != 0);
    let _scopes = (!loaded).then(|| {
        crate::loadfix::walk_packages(&media_packages());
        (crate::diag::LoadProfileScope::enter("finish_load_game_media"), crate::focusfix::LoadingScope::enter())
    });
    if let Some(f) = ORIG_FINISH_LOAD_GAME_MEDIA.load() {
        unsafe { f(this) };
    }
}

/// Hooks `FSteamWorkshop::UpdateItemInstall`, `FSteamWorkshop::GetStatus`,
/// `UShooterGameInstance::LoadGameMedia` and `UPrimalGlobals::FinishLoadGameMedia`. No-op outside the client, in bench or
/// headless runs without `-arkplayerhooks`, and with `-nomodready`.
pub fn install() {
    if !crate::in_shootergame()
        || !hooks_enabled(crate::has_switch("-nomodready"))
        || crate::bench::skips_player_hooks()
    {
        return;
    }
    if HOOKED.swap(true, Ordering::AcqRel) {
        return;
    }
    install_update_item_install();
    install_get_status();
    install_load_game_media();
    install_finish_load_game_media();
}

fn install_finish_load_game_media() {
    let Some(addr) = crate::ue::sym(SYM_FINISH_LOAD_GAME_MEDIA) else {
        crate::log("modsync: FinishLoadGameMedia symbol missing; a join's media load is not profiled");
        return;
    };
    let replacement = game_toolkit::call::fn_addr(finish_load_game_media_hook as LoadGameMediaFn);
    let hooked = unsafe {
        crate::host::hook_detour(addr, &FINISH_LOAD_GAME_MEDIA_PROLOGUE, replacement, ORIG_FINISH_LOAD_GAME_MEDIA.slot())
    };
    crate::log(match hooked {
        Ok(orig) if orig != 0 => "modsync: FinishLoadGameMedia hooked (a join's media files are opened ahead)",
        _ => "modsync: FinishLoadGameMedia hook failed; a join's media load stays stock",
    });
}

fn install_update_item_install() {
    let Some(addr) = crate::ue::sym(SYM_UPDATE_ITEM_INSTALL) else {
        crate::log("modsync: UpdateItemInstall symbol missing; startup sync stays stock");
        return;
    };
    if GameFn::<UpdateItemInstallFn>::from_addr(addr).is_none() {
        crate::log("modsync: UpdateItemInstall address invalid; startup sync stays stock");
        return;
    }
    let replacement = hook_addr();
    if replacement == 0 {
        crate::log("modsync: UpdateItemInstall hook address is null; startup sync stays stock");
        return;
    }
    match unsafe {
        crate::host::hook_detour(
            addr,
            &UPDATE_ITEM_INSTALL_PROLOGUE,
            replacement,
            ORIG.slot(),
        )
    } {
        Ok(orig) if orig != 0 && ORIG.load().is_some() => {
            crate::log("modsync: UpdateItemInstall hooked (complete local mods count ready)")
        }
        _ => crate::log("modsync: UpdateItemInstall hook gave no trampoline; startup sync stays stock"),
    }
}

fn install_get_status() {
    let Some(addr) = crate::ue::sym(SYM_GET_STATUS) else {
        crate::log("modsync: GetStatus symbol missing; join mod status stays stock");
        return;
    };
    if GameFn::<GetStatusFn>::from_addr(addr).is_none() {
        return;
    }
    let replacement = get_status_hook_addr();
    if replacement == 0 {
        return;
    }
    match unsafe {
        crate::host::hook_detour(
            addr,
            &GET_STATUS_PROLOGUE,
            replacement,
            ORIG_GET_STATUS.slot(),
        )
    } {
        Ok(orig) if orig != 0 && ORIG_GET_STATUS.load().is_some() => {
            crate::log("modsync: GetStatus hooked (complete local mods report IS_Ready)")
        }
        _ => crate::log("modsync: GetStatus hook failed; join mod status stays stock"),
    }
}

fn install_load_game_media() {
    let Some(vt) = crate::ue::sym(SYM_VT_GAME_INSTANCE) else {
        return;
    };
    let replacement = load_game_media_hook_addr();
    if replacement == 0 {
        return;
    }
    match unsafe { crate::host::hook_vtable_slot(vt, SLOT_LOAD_GAME_MEDIA, replacement, &ORIG_LOAD_GAME_MEDIA) } {
        Ok(_) => crate::log("modsync: LoadGameMedia vtable hooked (MainMenu preload held for modded downloads and the open-ahead walk)"),
        Err(e) => crate::log(&format!("modsync: LoadGameMedia vtable hook skipped ({e})")),
    }
}

pub fn on_deactivate() {
    // The next payload does not know about a held load, and nothing else would start it.
    if crate::focusfix::is_game_thread() {
        start_held_media();
    }
    super::clear_live_progress();
    LOGGED_READY.store(false, Ordering::Release);
    LOGGED_GET_STATUS.store(false, Ordering::Release);
    LOGGED_DEFERRED_MEDIA.store(false, Ordering::Release);
    DEFERRED_MEDIA_THIS.store(0, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn complete_mods_dir(with_descriptor: bool, with_info: bool, descriptor_id: u64) -> std::path::PathBuf {
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("ark-modsync-ready-{}-{ns}-{seq}", std::process::id()));
        let mods = root.join("Content").join("Mods");
        std::fs::create_dir_all(mods.join("731604991")).unwrap();
        if with_descriptor {
            let mut f = std::fs::File::create(mods.join("731604991.mod")).unwrap();
            f.write_all(&descriptor_id.to_le_bytes()).unwrap();
            f.write_all(b"descriptor-body").unwrap();
        }
        if with_info {
            std::fs::write(mods.join("731604991").join("mod.info"), b"info").unwrap();
        }
        root
    }

    #[test]
    fn complete_local_mod_needs_matching_descriptor_and_info() {
        let root = complete_mods_dir(true, true, 731604991);
        let mods = root.join("Content").join("Mods");
        assert!(complete_local_mod_in(&mods, 731604991));
        assert!(!complete_local_mod_in(&mods, 0));
        assert!(!complete_local_mod_in(&mods, 1404697612), "unrelated id is not installed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn complete_local_mod_rejects_missing_or_mismatched_pieces() {
        for (descriptor, info, descriptor_id, why) in [
            (false, true, 731604991, "descriptor missing"),
            (true, false, 731604991, "mod.info missing"),
            (true, true, 1404697612, "descriptor names another id"),
            (false, false, 731604991, "both missing"),
        ] {
            let root = complete_mods_dir(descriptor, info, descriptor_id);
            let mods = root.join("Content").join("Mods");
            assert!(!complete_local_mod_in(&mods, 731604991), "{why}");
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn decide_marks_complete_local_copies_ready_and_skips_steam_on_tiny() {
        assert_eq!(decide(true, true), Action::MarkReady);
        assert_eq!(decide(true, false), Action::MarkReady);
        assert_eq!(decide(false, false), Action::SkipOnTiny, "Tiny never waits on Steam for uninstalled subs");
        assert_eq!(decide(false, true), Action::Stock, "full Steam install stays stock");
    }

    #[test]
    fn get_status_overrides_to_ready_when_complete_on_disk() {
        assert!(should_override_status_ready(0, true, false));
        assert!(should_override_status_ready(4, true, false));
        assert!(should_override_status_ready(0, true, true), "full Steam install accepts complete on-disk mod");
        assert!(should_override_status_ready(4, true, true), "full Steam install overrides non-ready status");
        assert!(!should_override_status_ready(IS_READY, true, false), "already ready");
        assert!(!should_override_status_ready(IS_READY, true, true), "already ready on full Steam");
        assert!(!should_override_status_ready(0, false, false), "not on disk");
        assert!(!should_override_status_ready(0, false, true), "incomplete/missing stays stock on full Steam");
    }

    #[test]
    fn menu_media_defers_only_while_modded_download_in_flight() {
        // (b) Modded Tiny join: while mods download, defer — `LoadGameMods`
        // (`ModList.Num() > 0`) loads the media on travel, no MainMenu freeze.
        assert!(should_defer_menu_media(true, 1, false));
        assert!(should_defer_menu_media(true, 8, false));
        // (a) 0-mod join / local `--map TheIsland`: never defer. `LoadGameMods`
        // skips `AsyncLoadGameMedia` when `ModList.Num() == 0`, so stock here is
        // the only load keeping `PrimalGameData` out of `BeginPlay`'s NULL crash —
        // on Tiny (`stream_active`) exactly as on a full install.
        assert!(!should_defer_menu_media(false, 0, false), "idle menu / local map loads stock");
        assert!(!should_defer_menu_media(true, 0, false), "0-mod join loads stock even if a batch flag lingers");
        assert!(!should_defer_menu_media(false, 8, false), "no download in flight: stock loads, nothing to freeze against");
    }

    #[test]
    fn deferred_media_replays_once_download_ends() {
        assert!(!should_replay_deferred(true, true, 3, false), "still downloading: keep deferring");
        assert!(should_replay_deferred(true, false, 0, false), "download over/cancelled: replay stock load");
        assert!(should_replay_deferred(true, true, 0, false), "batch drained to 0 mods: replay stock load");
        assert!(!should_replay_deferred(false, false, 0, false), "nothing was deferred");
    }

    #[test]
    fn menu_media_waits_for_its_files_to_be_opened_ahead() {
        assert!(should_defer_menu_media(false, 0, true));
        assert!(!should_replay_deferred(true, false, 0, true));
        assert!(should_replay_deferred(true, false, 0, false), "the walk is over");
        assert_eq!(
            package_of("/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP.PrimalGameData_BP").as_deref(),
            Some("/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP")
        );
        assert_eq!(package_of(""), None);
    }

    #[test]
    fn nomodready_switch_disables_media_deferral_hooks() {
        // (c) `-nomodready`: `install()` bails via `hooks_enabled`, so no hook in
        // this module — including the media deferral — is ever installed.
        assert!(!hooks_enabled(true));
        assert!(hooks_enabled(false));
    }

    #[test]
    fn hook_addresses_are_real_nonzero_pointers() {
        assert_ne!(hook_addr(), 0, "loader stub must not be armed with a null target");
        assert_eq!(hook_addr(), game_toolkit::call::fn_addr(update_item_install_hook as UpdateItemInstallFn));
        assert_ne!(get_status_hook_addr(), 0);
        assert_ne!(load_game_media_hook_addr(), 0);
    }

    #[test]
    fn ready_flag_writes_match_pdb_layout_and_stock_done_path() {
        assert_eq!(OFF_ID, 0x00);
        assert_eq!(OFF_RETRIEVED_INFO, 0xb8);
        assert_eq!(OFF_INSTALLED, 0xba);
        assert_eq!(OFF_HAS_ERROR, 0xbb);
        assert_eq!(
            READY_FLAG_WRITES,
            [(0xb8, 1u8), (0xba, 1u8), (0xbb, 0u8)],
            "RetrievedInfo=1, Installed=1, HasError=0 — stock's post-finish flags"
        );
    }
}

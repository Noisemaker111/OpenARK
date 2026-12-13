//! Startup mod sync finishes for locally complete mods (Stage 24.4).
//!
//! ASE's menu sync and the session browser gate on one counter: `FSteamWorkshop`
//! `bCurrentlyInstalling` (+0x78), read by `FOnlineSubsystemSteam::IsInstallingAnyMod`
//! (vtable slot 10; `UShooterGameViewportClient::PostRender` RVA 0x1075bc0 draws
//! "Installing %d Mods (%s)" from that count, and `mod_panel` shows the same state).
//! `FSteamWorkshop::Tick` (0x3aabe40) recomputes it every frame: for each `Items`
//! entry, `UpdateItemInstall` returning true adds one.
//!
//! The block (ShooterGame.pdb, `~/.openark/ase-dev/ARK`, via `arkpdb` `pdbscan`):
//! `UpdateItemInstall` (0x3aab860) calls `UGC_GetItemInstallInfo` (0x3aa8650) first.
//! That asks Steam's `ISteamUGC::GetItemInstallInfo` (slot +0xe8) and, with ARK
//! uninstalled in Steam (Tiny), it fails, so `UpdateItemInstall` returns true
//! ("still working") forever. The local-files branch below it
//! (`IsItemInstalledInGame` + `IsUpToDate` -> `Installed = 1` at +0xba) is never
//! reached, `GetStatus` (0x3aab510) never sees `Installed`, and the browser never
//! searches. `LoadInstalledMods` (0x3aa9f40) drops a `*.mod` the same way: it
//! `Emplace`s into `Items` only when `UGC_GetItemInstallInfo` succeeds.
//!
//! Fix: detour `UpdateItemInstall`. When `Content/Mods/<id>.mod` parses for this id
//! and `Content/Mods/<id>/mod.info` exists, run stock's own
//! `FinializeItemInstall` (0x3aab2b0) — the routine every stock done path calls
//! just before `Installed = 1` at +0xba — so the entry's metadata (`Title`,
//! `InstallPath`, `InfoFilePath`, `MapNames`, `Version`, `ModType`, `ModMetaInfo`)
//! is loaded exactly as after a Steam copy. Then set `Installed`, clear
//! `HasError`, set `RetrievedInfo` (+0xb8, as `LoadInstalledMods` at 0x3aa9f40
//! does for every entry it Emplaces), and return false ("done"). Anything not
//! complete on disk goes straight to stock unchanged, so with ARK installed in
//! Steam the behaviour is stock: Steam delivers, the copy runs, `Installed` is set.
//!
//! The 2026-12-12 live crash (Dump779215408.dmp) was NOT this field logic: the
//! exception context is RIP=0 with the return address at
//! `FSteamWorkshop::Tick`+0x1bd (0x3aac00d, right after the `UpdateItemInstall`
//! call at Tick+0x1b8) and R13 holding Tick's own start (0x4c08848 is the
//! `__scrt` thunk below WinMainCRTStartup that Tick was called from). The call
//! jumped to address 0 because `install()` passed
//! `game_toolkit::call::fn_addr(update_item_install_hook)` — `fn_addr` returns 0
//! for a bare fn-item type (its `size_of::<F>()` check fails; only fn-pointer
//! types pass), so the loader stub's target slot was ARMED WITH 0 at hook time
//! and the first Tick call through the detour dereferenced null. The fix is a
//! typed fn-pointer value passed to `fn_addr` (never the bare fn item) plus
//! an install-time assertion that the resolved hook/trampoline addresses are
//! non-zero, so a null target can never be armed.

use core::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use game_toolkit::call::{GameFn, OrigSlot};
use game_toolkit::ptr::GamePtr;

const SYM_UPDATE_ITEM_INSTALL: &str = "?UpdateItemInstall@FSteamWorkshop@@AEAA_NAEAUFInstalledItemInfo@@@Z";
const SYM_FINIALIZE_ITEM_INSTALL: &str = "?FinializeItemInstall@FSteamWorkshop@@AEAA_NAEAUFInstalledItemInfo@@@Z";
/// `FInstalledItemInfo` is 224 bytes; flags follow `ModMetaInfo` (PDB `class FInstalledItemInfo`).
const OFF_ID: usize = 0x00;
const OFF_RETRIEVED_INFO: usize = 0xb8;
const OFF_INSTALLED: usize = 0xba;
const OFF_HAS_ERROR: usize = 0xbb;
/// Detour target prologue: push rbp; push rbx; push rdi; push r13; lea rbp,[rsp-26e8h].
const UPDATE_ITEM_INSTALL_PROLOGUE: [u8; 14] = [0x40, 0x55, 0x53, 0x57, 0x41, 0x55, 0x48, 0x8d, 0xac, 0x24, 0x18, 0xd9, 0xff, 0xff];

type UpdateItemInstallFn = unsafe extern "system" fn(*mut c_void, *mut u8) -> bool;
type FinializeItemInstallFn = unsafe extern "system" fn(*mut c_void, *mut u8) -> bool;

static ORIG: OrigSlot<UpdateItemInstallFn> = OrigSlot::new();
/// Stock `FinializeItemInstall` address (0 until `install()` resolves it).
static FINIALIZE: AtomicUsize = AtomicUsize::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
static LOGGED_READY: AtomicBool = AtomicBool::new(false);

/// What the detour does with one `Items` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Complete on disk: set `Installed`, clear `HasError`, report done.
    MarkReady,
    /// Hand the call to stock unchanged.
    Stock,
}

/// Pure decision: a complete local copy is ready even after a past error flag;
/// anything else is stock's business (Steam download/copy/failure).
pub fn decide(complete_on_disk: bool, _has_error: bool) -> Action {
    if complete_on_disk {
        Action::MarkReady
    } else {
        Action::Stock
    }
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

fn complete_local_mod(id: u64) -> bool {
    super::mods_dir().is_some_and(|d| complete_local_mod_in(&d, id))
}

/// Live address handed to the loader stub. `fn_addr` over a typed fn-pointer
/// value, never `fn_addr(hook_item)`: `fn_addr` returns 0 for a bare fn item
/// (see module docs), which is what armed the 2026-12-12 null call.
fn hook_addr() -> usize {
    game_toolkit::call::fn_addr(update_item_install_hook as UpdateItemInstallFn)
}

/// Fields stock's done paths leave set, applied after `FinializeItemInstall`:
/// the finalizer loaded the metadata from `<id>.mod`; `Installed` flips the
/// gate (Tick's counter, `GetStatus` -> IS_Ready); `HasError` clears;
/// `RetrievedInfo` records that the .mod was read, as `LoadInstalledMods` does.
const READY_FLAG_WRITES: [(usize, u8); 3] = [(OFF_RETRIEVED_INFO, 1), (OFF_INSTALLED, 1), (OFF_HAS_ERROR, 0)];

unsafe extern "system" fn update_item_install_hook(workshop: *mut c_void, info: *mut u8) -> bool {
    if let Some(gp) = GamePtr::<u8>::from_ptr(info) {
        // Stock early-out: an already-installed entry is done (0x3aab860:
        // `cmp [rbx+0BAh]` -> return false). Checking first also keeps the
        // per-frame disk probe and the finalize call to once per mod.
        if gp.read_at::<u8>(OFF_INSTALLED) == Some(1) {
            return false;
        }
        if let (Some(id), Some(has_error)) = (gp.read_at::<u64>(OFF_ID), gp.read_at::<u8>(OFF_HAS_ERROR)) {
            if decide(complete_local_mod(id), has_error != 0) == Action::MarkReady {
                // Stock's own completion setup, exactly as its done paths call
                // it immediately before `Installed = 1`. No-op (false) when
                // InfoFilePath is empty/unreadable; the flags below still apply.
                if let Some(f) = GameFn::<FinializeItemInstallFn>::from_addr(FINIALIZE.load(Ordering::Relaxed)) {
                    let _ = unsafe { f.as_fn()(workshop, info) };
                }
                for (off, val) in READY_FLAG_WRITES {
                    let _ = gp.write_at(off, val);
                }
                if LOGGED_READY.swap(true, Ordering::Relaxed) == false {
                    crate::log(&format!(
                        "modsync: mod {id} complete on disk; startup sync counts it ready (no Steam copy)"
                    ));
                }
                return false;
            }
        }
    }
    match ORIG.load() {
        Some(f) => unsafe { f(workshop, info) },
        None => true,
    }
}

/// Hooks `FSteamWorkshop::UpdateItemInstall` so locally complete subscribed mods
/// finish the startup sync without Steam. No-op outside the client, in bench or
/// headless runs (both have their own mod paths), and with `-nomodready`.
pub fn install() {
    if !crate::in_shootergame()
        || crate::has_switch("-nomodready")
        || crate::headless::requested()
        || crate::bench::is_bench_mode()
    {
        return;
    }
    if HOOKED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(addr) = crate::ue::sym(SYM_UPDATE_ITEM_INSTALL) else {
        crate::log("modsync: UpdateItemInstall symbol missing; startup sync stays stock");
        return;
    };
    if GameFn::<UpdateItemInstallFn>::from_addr(addr).is_none() {
        crate::log("modsync: UpdateItemInstall address invalid; startup sync stays stock");
        return;
    }
    // A null replacement would make the loader stub jump to 0 on the first
    // Tick call (the 2026-12-12 crash). Refuse to arm it.
    let replacement = hook_addr();
    if replacement == 0 {
        crate::log("modsync: UpdateItemInstall hook address is null; startup sync stays stock");
        HOOKED.store(false, Ordering::Release);
        return;
    }
    FINIALIZE.store(
        crate::ue::sym(SYM_FINIALIZE_ITEM_INSTALL).filter(|a| *a != 0).unwrap_or(0),
        Ordering::Relaxed,
    );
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
        _ => {
            HOOKED.store(false, Ordering::Release);
            crate::log("modsync: UpdateItemInstall hook gave no trampoline; startup sync stays stock");
        }
    }
}

pub fn on_deactivate() {
    LOGGED_READY.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn complete_mods_dir(with_descriptor: bool, with_info: bool, descriptor_id: u64) -> std::path::PathBuf {
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("ark-modsync-ready-{}-{ns}", std::process::id()));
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
    fn decide_marks_complete_local_copies_ready_and_leaves_the_rest_to_stock() {
        assert_eq!(decide(true, false), Action::MarkReady);
        assert_eq!(decide(true, true), Action::MarkReady, "past error flag clears once disk is complete");
        assert_eq!(decide(false, false), Action::Stock);
        assert_eq!(decide(false, true), Action::Stock);
    }

    /// Regression for the 2026-12-12 null call: `fn_addr(bare_fn_item)` is 0,
    /// so the stub targeted address 0. The hook address must be a real
    /// fn-pointer cast and never zero.
    #[test]
    fn hook_address_is_a_real_nonzero_pointer() {
        assert_ne!(hook_addr(), 0, "loader stub must not be armed with a null target");
        assert_eq!(hook_addr(), game_toolkit::call::fn_addr(update_item_install_hook as UpdateItemInstallFn));
    }

    /// Flag offsets/writes mirror PDB `FInstalledItemInfo` (224 bytes) and
    /// stock's done paths: `LoadInstalledMods` sets RetrievedInfo (+0xb8) and
    /// Installed (+0xba); every done path clears nothing else, and
    /// `UpdateItemInstall`'s local branch sets only Installed (+0xba) with
    /// HasError (+0xbb) already 0 on that path.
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

//! Built-in OpenARK mods embedded directly in the payload (`999000095` — Dino Books).
//!
//! Why: `999000095` is not on Steam Workshop. It is data-only UE4.5-ARK Blueprints and textures,
//! so embedding it keeps BOTH full Steam and Tiny installs automatically in sync whenever players
//! receive a payload update (or join a server running Dino Books) — zero Workshop errors, zero
//! `ModMisMatch`, and zero changes to how real Steam Workshop mods load.
//!
//! On Tiny, `-ForceModLoading` already loads `Content/Mods/999000095.mod` from disk.
//! On full Steam installs (where `-ForceModLoading` must stay OFF so Steam Workshop mods keep
//! working), two tiny hooks on `FSteamWorkshop::IsSubscribedInSteam` and
//! `FSteamWorkshop::UGC_GetItemInstallInfo` answer *only* for built-in IDs present on disk.

use crate::ue::wide;
use core::ffi::c_void;
use game_toolkit::call::{GameFn, OrigSlot};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub const DINO_BOOKS_MOD_ID: u64 = 999_000_095;

const DINO_BOOKS_DOT_MOD: &[u8] = include_bytes!("../../../../tools/mod/spell-book/dist/999000095.mod");

const DINO_BOOKS_FILES: &[(&str, &[u8])] = &[
    (
        "PrimalItem_DinoBook_Metal.uasset",
        include_bytes!("../../../../tools/mod/spell-book/dist/999000095/PrimalItem_DinoBook_Metal.uasset"),
    ),
    (
        "EngramEntry_DinoBook_Metal.uasset",
        include_bytes!("../../../../tools/mod/spell-book/dist/999000095/EngramEntry_DinoBook_Metal.uasset"),
    ),
    (
        "PrimalItem_DinoBook_Fab.uasset",
        include_bytes!("../../../../tools/mod/spell-book/dist/999000095/PrimalItem_DinoBook_Fab.uasset"),
    ),
    (
        "EngramEntry_DinoBook_Fab.uasset",
        include_bytes!("../../../../tools/mod/spell-book/dist/999000095/EngramEntry_DinoBook_Fab.uasset"),
    ),
    (
        "PrimalItem_DinoBook_Tek.uasset",
        include_bytes!("../../../../tools/mod/spell-book/dist/999000095/PrimalItem_DinoBook_Tek.uasset"),
    ),
    (
        "EngramEntry_DinoBook_Tek.uasset",
        include_bytes!("../../../../tools/mod/spell-book/dist/999000095/EngramEntry_DinoBook_Tek.uasset"),
    ),
    (
        "PrimalGameData_BP_OpenARKSpellBook.uasset",
        include_bytes!("../../../../tools/mod/spell-book/dist/999000095/PrimalGameData_BP_OpenARKSpellBook.uasset"),
    ),
    (
        "T_DinoTome_Metal.uasset",
        include_bytes!("../../../../tools/mod/spell-book/dist/999000095/T_DinoTome_Metal.uasset"),
    ),
    (
        "T_DinoCodex_Fabricator.uasset",
        include_bytes!("../../../../tools/mod/spell-book/dist/999000095/T_DinoCodex_Fabricator.uasset"),
    ),
    (
        "T_DinoGrimoire_Tek.uasset",
        include_bytes!("../../../../tools/mod/spell-book/dist/999000095/T_DinoGrimoire_Tek.uasset"),
    ),
    ("mod.info", include_bytes!("../../../../tools/mod/spell-book/dist/999000095/mod.info")),
    ("modmeta.info", include_bytes!("../../../../tools/mod/spell-book/dist/999000095/modmeta.info")),
];

pub fn is_builtin(id: u64) -> bool {
    id == DINO_BOOKS_MOD_ID
}

fn is_up_to_date(mods_dir: &Path) -> bool {
    let mod_dir = mods_dir.join(DINO_BOOKS_MOD_ID.to_string());
    if std::fs::read(mods_dir.join(format!("{DINO_BOOKS_MOD_ID}.mod"))).ok().as_deref() != Some(DINO_BOOKS_DOT_MOD) {
        return false;
    }
    DINO_BOOKS_FILES
        .iter()
        .all(|(name, bytes)| std::fs::read(mod_dir.join(name)).ok().as_deref() == Some(*bytes))
}

/// Ensures `999000095/` and `999000095.mod` match the embedded bundle on disk, writing atomically
/// with `999000095.mod` last. Returns `Ok(true)` when files were written, `Ok(false)` when current.
pub fn ensure_installed(mods_dir: &Path) -> Result<bool, String> {
    if is_up_to_date(mods_dir) {
        return Ok(false);
    }
    let e = |err: std::io::Error| format!("builtin mod {DINO_BOOKS_MOD_ID}: {err}");
    std::fs::create_dir_all(mods_dir).map_err(e)?;
    let staging = mods_dir.join(format!(".{DINO_BOOKS_MOD_ID}.staging"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(e)?;
    for (name, bytes) in DINO_BOOKS_FILES {
        std::fs::write(staging.join(name), bytes).map_err(|err| {
            let _ = std::fs::remove_dir_all(&staging);
            format!("builtin mod {DINO_BOOKS_MOD_ID} ({name}): {err}")
        })?;
    }
    let dest = mods_dir.join(DINO_BOOKS_MOD_ID.to_string());
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(|err| {
            let _ = std::fs::remove_dir_all(&staging);
            format!("builtin mod {DINO_BOOKS_MOD_ID} remove old: {err}")
        })?;
    }
    std::fs::rename(&staging, &dest).map_err(|err| {
        let _ = std::fs::remove_dir_all(&staging);
        format!("builtin mod {DINO_BOOKS_MOD_ID} rename dir: {err}")
    })?;
    let tmp_mod = mods_dir.join(format!(".{DINO_BOOKS_MOD_ID}.mod.tmp"));
    let dst_mod = mods_dir.join(format!("{DINO_BOOKS_MOD_ID}.mod"));
    std::fs::write(&tmp_mod, DINO_BOOKS_DOT_MOD).map_err(e)?;
    let _ = std::fs::remove_file(&dst_mod);
    std::fs::rename(&tmp_mod, &dst_mod).map_err(|err| {
        let _ = std::fs::remove_file(&tmp_mod);
        format!("builtin mod {DINO_BOOKS_MOD_ID} rename .mod: {err}")
    })?;
    Ok(true)
}

static STAGED: AtomicBool = AtomicBool::new(false);

/// Ensures built-in mod files are staged once per payload generation on both full Steam and Tiny,
/// on a one-shot background thread so the game thread never blocks on disk I/O.
pub fn ensure_on_boot() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(mods_dir) = super::anon::mods_dir_for(&crate::exe_dir()) else {
        return;
    };
    let _ = std::thread::Builder::new().name("ark-builtin-mods".into()).spawn(move || {
        match ensure_installed(&mods_dir) {
            Ok(true) => {
                STAGED.store(true, Ordering::Release);
                crate::log(&format!(
                    "modsync: staged built-in Dino Books mod {DINO_BOOKS_MOD_ID} into {}",
                    mods_dir.display()
                ));
            }
            Ok(false) => {
                STAGED.store(true, Ordering::Release);
            }
            Err(err) => crate::log(&format!("modsync: {err}")),
        }
    });
}

/// Marks a built-in mod ready immediately when a server lists it (never queries Steam/SteamCMD/CDN).
pub fn try_ensure_ready(id: u64) -> bool {
    if !is_builtin(id) {
        return false;
    }
    if STAGED.load(Ordering::Acquire) {
        return true;
    }
    let Some(mods_dir) = super::anon::mods_dir_for(&crate::exe_dir()) else {
        return false;
    };
    match ensure_installed(&mods_dir) {
        Ok(wrote) => {
            STAGED.store(true, Ordering::Release);
            if wrote {
                crate::log(&format!("modsync: refreshed built-in mod {id} before join"));
            }
            true
        }
        Err(err) => {
            crate::log(&format!("modsync: {err}"));
            super::local_mod_installed_in(&mods_dir, id)
        }
    }
}

// ---------------------------------------------------------------------------
// Full-Steam FSteamWorkshop hooks (strictly scoped to built-in OpenARK mod IDs)
// ---------------------------------------------------------------------------

const SYM_IS_SUBSCRIBED: &str = "?IsSubscribedInSteam@FSteamWorkshop@@QEAA_N_K@Z";
const SYM_GET_INSTALL_INFO: &str = "?UGC_GetItemInstallInfo@FSteamWorkshop@@QEAA_N_KAEAVFString@@@Z";
const SYM_FMEMORY_REALLOC: &str = "?Realloc@FMemory@@SAPEAXPEAX_KI@Z";

// Verified in ShooterGame.exe (0x03aab760):
//   mov [rsp+20h],rsi; push r14; sub rsp,20h; cmp byte ptr [rip+0x010c56c0],0
const IS_SUBSCRIBED_PROLOGUE: [u8; 18] = [
    0x48, 0x89, 0x74, 0x24, 0x20, 0x41, 0x56, 0x48, 0x83, 0xec, 0x20, 0x80, 0x3d, 0xc0, 0x56, 0x0c, 0x01, 0x00,
];
// Verified in ShooterGame.exe (0x03aa8650):
//   push rbp; push rbx; push rsi; push rdi; push r14; push r15; lea rbp,[rsp-0B8h]
const GET_INSTALL_INFO_PROLOGUE: [u8; 17] = [
    0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8d, 0xac, 0x24, 0x48, 0xff, 0xff, 0xff,
];

type IsSubscribedFn = unsafe extern "system" fn(*mut c_void, u64) -> bool;
type GetInstallInfoFn = unsafe extern "system" fn(*mut c_void, u64, *mut crate::ue::FString) -> bool;
type ReallocFn = unsafe extern "system" fn(*mut c_void, usize, u32) -> *mut c_void;

static ORIG_IS_SUBSCRIBED: OrigSlot<IsSubscribedFn> = OrigSlot::new();
static ORIG_GET_INSTALL_INFO: OrigSlot<GetInstallInfoFn> = OrigSlot::new();
static HOOKED: AtomicBool = AtomicBool::new(false);

unsafe fn assign_ue_fstring(out: *mut crate::ue::FString, text: &str) -> bool {
    let Some(realloc) = crate::ue::sym(SYM_FMEMORY_REALLOC).and_then(GameFn::<ReallocFn>::from_addr) else {
        return false;
    };
    let w = wide(text);
    let bytes = w.len() * core::mem::size_of::<u16>();
    let prev = unsafe { (*out).data.cast::<c_void>() };
    let buf = unsafe { (realloc.as_fn())(prev, bytes, 2) };
    if buf.is_null() {
        return false;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(w.as_ptr(), buf.cast::<u16>(), w.len());
        (*out).data = buf.cast::<u16>();
        (*out).num = w.len() as i32;
        (*out).max = w.len() as i32;
    }
    true
}

unsafe extern "system" fn is_subscribed_hook(this: *mut c_void, mod_id: u64) -> bool {
    if is_builtin(mod_id) && try_ensure_ready(mod_id) {
        return true;
    }
    ORIG_IS_SUBSCRIBED.load().is_some_and(|f| unsafe { f(this, mod_id) })
}

unsafe extern "system" fn get_install_info_hook(
    this: *mut c_void,
    mod_id: u64,
    out_path: *mut crate::ue::FString,
) -> bool {
    if is_builtin(mod_id)
        && !out_path.is_null()
        && let Some(mods_dir) = super::anon::mods_dir_for(&crate::exe_dir())
        && try_ensure_ready(mod_id)
    {
        let dir = mods_dir.join(mod_id.to_string());
        let dir_str = dir.to_string_lossy().replace('\\', "/");
        if unsafe { assign_ue_fstring(out_path, &dir_str) } {
            return true;
        }
    }
    ORIG_GET_INSTALL_INFO.load().is_some_and(|f| unsafe { f(this, mod_id, out_path) })
}

/// Installs full-Steam `FSteamWorkshop` hooks so built-in mod `999000095` loads from disk
/// without enabling `-ForceModLoading` (keeping stock Steam Workshop behavior untouched).
pub fn install_steam_hooks() {
    if HOOKED.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut ok = 0u32;
    if let Some(addr) = crate::ue::sym(SYM_IS_SUBSCRIBED).filter(|a| GameFn::<IsSubscribedFn>::from_addr(*a).is_some()) {
        let rep = game_toolkit::call::fn_addr(is_subscribed_hook as IsSubscribedFn);
        if rep != 0
            && unsafe { crate::host::hook_detour_rip(addr, &IS_SUBSCRIBED_PROLOGUE, 13, 18, rep, ORIG_IS_SUBSCRIBED.slot()) }.is_ok()
        {
            ok += 1;
        }
    }
    if let Some(addr) = crate::ue::sym(SYM_GET_INSTALL_INFO).filter(|a| GameFn::<GetInstallInfoFn>::from_addr(*a).is_some()) {
        let rep = game_toolkit::call::fn_addr(get_install_info_hook as GetInstallInfoFn);
        if rep != 0
            && unsafe { crate::host::hook_detour(addr, &GET_INSTALL_INFO_PROLOGUE, rep, ORIG_GET_INSTALL_INFO.slot()) }.is_ok()
        {
            ok += 1;
        }
    }
    if ok == 2 {
        crate::log(&format!(
            "modsync: FSteamWorkshop built-in hooks installed (full Steam loads {DINO_BOOKS_MOD_ID} from Content/Mods)"
        ));
    } else {
        crate::log(&format!("modsync: FSteamWorkshop built-in hooks partial ({ok}/2)"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_installed_stages_complete_bundle_and_is_idempotent() {
        let root = std::env::temp_dir().join(format!("openark-builtin-mod-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mods = root.join("ShooterGame/Content/Mods");
        assert!(ensure_installed(&mods).unwrap(), "first call stages all files");
        assert!(super::super::local_mod_installed_in(&mods, DINO_BOOKS_MOD_ID));
        assert!(!ensure_installed(&mods).unwrap(), "second call sees identical bytes");
        // Tamper with a single asset; ensure_installed repairs it cleanly.
        std::fs::write(mods.join(DINO_BOOKS_MOD_ID.to_string()).join("modmeta.info"), b"corrupt").unwrap();
        assert!(ensure_installed(&mods).unwrap(), "corrupt file triggers atomic repair");
        assert_eq!(
            std::fs::read(mods.join(DINO_BOOKS_MOD_ID.to_string()).join("modmeta.info")).unwrap(),
            DINO_BOOKS_FILES.iter().find(|(n, _)| *n == "modmeta.info").unwrap().1
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

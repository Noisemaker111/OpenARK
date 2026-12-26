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
use std::sync::{Mutex, OnceLock};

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

/// The bundle as `Content/Mods/<id>/` holds it.
pub(super) fn bundle() -> Vec<(String, Vec<u8>)> {
    DINO_BOOKS_FILES.iter().map(|(name, bytes)| ((*name).to_string(), bytes.to_vec())).collect()
}

/// The bundle's content hash, the one a server names in `modshown`.
pub(super) fn bundle_hash() -> String {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| ark_contracts::sha256::hash_mod_files(&DINO_BOOKS_MOD_ID.to_string(), DINO_BOOKS_DOT_MOD, DINO_BOOKS_FILES)).clone()
}

/// What [`ensure_installed`] left on disk.
#[derive(Debug, PartialEq, Eq)]
pub enum Installed {
    Current,
    Wrote,
    /// ARK has these files open and Windows refuses to replace them; everything else is written.
    InUse(Vec<String>),
}

static IN_USE: AtomicBool = AtomicBool::new(false);

/// True while some file on disk is still the old one because ARK has it open.
pub(super) fn files_in_use() -> bool {
    IN_USE.load(Ordering::Acquire)
}

/// Puts `bytes` at `path` in one step. `Ok(false)`: already there.
fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<bool> {
    if std::fs::read(path).is_ok_and(|have| have == bytes) {
        return Ok(false);
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(true)
}

/// Makes `999000095/` and `999000095.mod` match the embedded bundle, file by file and
/// `999000095.mod` last. A running game may have some open; those are named, not fatal.
pub fn ensure_installed(mods_dir: &Path) -> Result<Installed, String> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = mods_dir.join(DINO_BOOKS_MOD_ID.to_string());
    std::fs::create_dir_all(&dir).map_err(|e| format!("builtin mod {DINO_BOOKS_MOD_ID}: {e}"))?;
    let dot_mod = format!("{DINO_BOOKS_MOD_ID}.mod");
    let files = DINO_BOOKS_FILES
        .iter()
        .map(|(name, bytes)| (dir.join(name), *name, *bytes))
        .chain([(mods_dir.join(&dot_mod), dot_mod.as_str(), DINO_BOOKS_DOT_MOD)]);
    let (mut wrote, mut in_use) = (false, Vec::new());
    for (path, name, bytes) in files {
        match replace_file(&path, bytes) {
            Ok(new) => wrote |= new,
            Err(_) if path.exists() => in_use.push(name.to_string()),
            Err(e) => return Err(format!("builtin mod {DINO_BOOKS_MOD_ID} ({name}): {e}")),
        }
    }
    for old in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if !DINO_BOOKS_FILES.iter().any(|(name, _)| old.file_name() == *name) {
            wrote |= std::fs::remove_file(old.path()).is_ok();
        }
    }
    IN_USE.store(!in_use.is_empty(), Ordering::Release);
    Ok(match (in_use.is_empty(), wrote) {
        (false, _) => Installed::InUse(in_use),
        (true, true) => Installed::Wrote,
        (true, false) => Installed::Current,
    })
}

static STAGED: AtomicBool = AtomicBool::new(false);

/// Writes the built-in mod files once per payload on both full Steam and Tiny, on a one-shot
/// background thread so the game thread never blocks on disk. A payload that arrived mid-game
/// also shows them (`builtin_reload`).
pub fn ensure_on_boot() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(mods_dir) = super::anon::mods_dir_for(&crate::exe_dir()) else {
        return;
    };
    let fresh_game = !crate::host::is_hotswap();
    let _ = std::thread::Builder::new().name("ark-builtin-mods".into()).spawn(move || {
        if fresh_game {
            game_toolkit::mod_reload::remove_stages(&mods_dir, std::time::Duration::ZERO);
        }
        match ensure_installed(&mods_dir) {
            Ok(Installed::InUse(names)) => {
                crate::log(&format!("modsync: ARK has {} open; written when it closes them", names.join(", ")));
            }
            Ok(done) => {
                STAGED.store(true, Ordering::Release);
                if fresh_game {
                    super::builtin_reload::set_shown(&bundle_hash());
                }
                if done == Installed::Wrote {
                    crate::log(&format!("modsync: staged built-in Dino Books mod {DINO_BOOKS_MOD_ID} into {}", mods_dir.display()));
                }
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
        // Complete, only some of it older: the game can load it.
        Ok(Installed::InUse(_)) => true,
        Ok(done) => {
            STAGED.store(true, Ordering::Release);
            if done == Installed::Wrote {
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
        assert_eq!(ensure_installed(&mods).unwrap(), Installed::Wrote, "first call writes all files");
        assert!(super::super::local_mod_installed_in(&mods, DINO_BOOKS_MOD_ID));
        assert_eq!(ensure_installed(&mods).unwrap(), Installed::Current, "second call sees identical bytes");
        assert_eq!(ark_contracts::sha256::hash_mod_u64(&mods, DINO_BOOKS_MOD_ID).unwrap(), bundle_hash(), "the server hashes the same");
        // Tamper with a single asset; ensure_installed repairs it cleanly.
        std::fs::write(mods.join(DINO_BOOKS_MOD_ID.to_string()).join("modmeta.info"), b"corrupt").unwrap();
        let removed = mods.join(DINO_BOOKS_MOD_ID.to_string()).join("T_Removed.uasset");
        std::fs::write(&removed, b"old").unwrap();
        assert_eq!(ensure_installed(&mods).unwrap(), Installed::Wrote, "corrupt file triggers atomic repair");
        assert!(!removed.exists());
        assert_eq!(
            std::fs::read(mods.join(DINO_BOOKS_MOD_ID.to_string()).join("modmeta.info")).unwrap(),
            DINO_BOOKS_FILES.iter().find(|(n, _)| *n == "modmeta.info").unwrap().1
        );
        let _ = std::fs::remove_dir_all(&root);
    }
    /// ARK keeps a loaded package's file open without letting others replace it.
    #[cfg(windows)]
    #[test]
    fn a_file_the_game_has_open_is_finished_when_it_closes() {
        use std::os::windows::fs::OpenOptionsExt;
        let mods = std::env::temp_dir().join(format!("openark-builtin-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&mods);
        ensure_installed(&mods).unwrap();
        let dir = mods.join(DINO_BOOKS_MOD_ID.to_string());
        for name in ["T_DinoTome_Metal.uasset", "PrimalItem_DinoBook_Tek.uasset"] {
            std::fs::write(dir.join(name), b"last version").unwrap();
        }
        let open = std::fs::OpenOptions::new().read(true).share_mode(1).open(dir.join("T_DinoTome_Metal.uasset")).unwrap();
        assert_eq!(ensure_installed(&mods).unwrap(), Installed::InUse(vec!["T_DinoTome_Metal.uasset".into()]));
        assert_ne!(std::fs::read(dir.join("PrimalItem_DinoBook_Tek.uasset")).unwrap(), b"last version", "the rest is written");
        drop(open);
        assert_eq!(ensure_installed(&mods).unwrap(), Installed::Wrote);
        assert_eq!(ark_contracts::sha256::hash_mod_u64(&mods, DINO_BOOKS_MOD_ID).unwrap(), bundle_hash());
        let _ = std::fs::remove_dir_all(&mods);
    }
}

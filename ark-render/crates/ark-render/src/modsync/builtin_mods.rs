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

// `PACK`: every file of the mod, packed by build.rs into its own section. A release may swap that section in the built
// library (tools/payload-mods.ts), so it is always read from memory, never known at compile time.
include!(concat!(env!("OUT_DIR"), "/mods_pack.rs"));

/// The packed files as (path under `Content/Mods`, bytes).
fn files() -> Result<Vec<(&'static str, &'static [u8])>, String> {
    unpack(core::hint::black_box(&PACK)).ok_or_else(|| format!("builtin mod {DINO_BOOKS_MOD_ID}: damaged mod pack in this payload"))
}

fn unpack(pack: &[u8]) -> Option<Vec<(&str, &[u8])>> {
    let (count, mut rest) = pack.strip_prefix(b"OAMODS01")?.split_first_chunk::<4>()?;
    let mut out = Vec::new();
    for _ in 0..u32::from_le_bytes(*count) {
        let (name_len, r) = rest.split_first_chunk::<4>()?;
        let (len, r) = r.split_first_chunk::<4>()?;
        let (name, r) = r.split_at_checked(u32::from_le_bytes(*name_len) as usize)?;
        let (bytes, r) = r.split_at_checked(u32::from_le_bytes(*len) as usize)?;
        out.push((core::str::from_utf8(name).ok()?, bytes));
        rest = r;
    }
    Some(out)
}

pub fn is_builtin(id: u64) -> bool {
    id == DINO_BOOKS_MOD_ID
}

/// The mod's `.mod` file, and the files of its folder by name.
type Parts = (&'static [u8], Vec<(&'static str, &'static [u8])>);

fn parts() -> Result<Parts, String> {
    let (folder, dot_mod) = (format!("{DINO_BOOKS_MOD_ID}/"), format!("{DINO_BOOKS_MOD_ID}.mod"));
    let files = files()?;
    let dot_mod = files.iter().find(|(name, _)| *name == dot_mod).ok_or_else(|| format!("no {dot_mod} in this payload"))?.1;
    Ok((dot_mod, files.iter().filter_map(|(name, bytes)| Some((name.strip_prefix(folder.as_str())?, *bytes))).collect()))
}

/// The bundle as `Content/Mods/<id>/` holds it.
pub(super) fn bundle() -> Result<Vec<(String, Vec<u8>)>, String> {
    Ok(parts()?.1.into_iter().map(|(name, bytes)| (name.to_string(), bytes.to_vec())).collect())
}

/// The bundle's content hash, the one a server names in `modshown`.
pub(super) fn bundle_hash() -> Result<String, String> {
    static HASH: OnceLock<Result<String, String>> = OnceLock::new();
    HASH.get_or_init(|| parts().map(|(dot_mod, files)| ark_contracts::sha256::hash_mod_files(&DINO_BOOKS_MOD_ID.to_string(), dot_mod, &files))).clone()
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
    let (dot_mod_bytes, bundled) = parts()?;
    let dir = mods_dir.join(DINO_BOOKS_MOD_ID.to_string());
    std::fs::create_dir_all(&dir).map_err(|e| format!("builtin mod {DINO_BOOKS_MOD_ID}: {e}"))?;
    let dot_mod = format!("{DINO_BOOKS_MOD_ID}.mod");
    let files = bundled
        .iter()
        .map(|(name, bytes)| (dir.join(name), *name, *bytes))
        .chain([(mods_dir.join(&dot_mod), dot_mod.as_str(), dot_mod_bytes)]);
    let (mut wrote, mut in_use) = (false, Vec::new());
    for (path, name, bytes) in files {
        match replace_file(&path, bytes) {
            Ok(new) => wrote |= new,
            Err(_) if path.exists() => in_use.push(name.to_string()),
            Err(e) => return Err(format!("builtin mod {DINO_BOOKS_MOD_ID} ({name}): {e}")),
        }
    }
    for old in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if !bundled.iter().any(|(name, _)| old.file_name() == *name) {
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
    if !crate::spell_book::dino_books_enabled() {
        return;
    }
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
                if fresh_game && let Ok(hash) = bundle_hash() {
                    super::builtin_reload::set_shown(&hash);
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
// Full-Steam FSteamWorkshop hooks (built-in mods and complete on-disk Workshop mods)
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

/// Returns the on-disk `<mods_dir>/<mod_id>` path when `mod_id` is already complete on disk,
/// so full-Steam `FSteamWorkshop` hooks accept it without requiring a Workshop subscription.
fn install_dir_on_disk(mods_dir: &Path, mod_id: u64) -> Option<std::path::PathBuf> {
    super::local_mod_installed_in(mods_dir, mod_id).then(|| mods_dir.join(mod_id.to_string()))
}

fn mod_ready_for_steam(mod_id: u64) -> Option<std::path::PathBuf> {
    let mods_dir = super::anon::mods_dir_for(&crate::exe_dir())?;
    if is_builtin(mod_id) {
        return (crate::spell_book::dino_books_enabled() && try_ensure_ready(mod_id))
            .then(|| mods_dir.join(mod_id.to_string()));
    }
    install_dir_on_disk(&mods_dir, mod_id)
}

unsafe extern "system" fn is_subscribed_hook(this: *mut c_void, mod_id: u64) -> bool {
    if mod_ready_for_steam(mod_id).is_some() {
        return true;
    }
    ORIG_IS_SUBSCRIBED.load().is_some_and(|f| unsafe { f(this, mod_id) })
}

unsafe extern "system" fn get_install_info_hook(
    this: *mut c_void,
    mod_id: u64,
    out_path: *mut crate::ue::FString,
) -> bool {
    if !out_path.is_null()
        && let Some(dir) = mod_ready_for_steam(mod_id)
    {
        let dir_str = dir.to_string_lossy().replace('\\', "/");
        if unsafe { assign_ue_fstring(out_path, &dir_str) } {
            return true;
        }
    }
    ORIG_GET_INSTALL_INFO.load().is_some_and(|f| unsafe { f(this, mod_id, out_path) })
}

/// Installs full-Steam `FSteamWorkshop` hooks so built-in mod `999000095` and any Workshop mod
/// already complete on disk load from `Content/Mods` without enabling `-ForceModLoading`.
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
    fn a_cut_off_pack_is_an_error_not_a_missing_file() {
        let mut pack = b"OAMODS01\x01\0\0\0\x01\0\0\0\x02\0\0\0aXY".to_vec();
        assert_eq!(unpack(&pack), Some(vec![("a", &b"XY"[..])]));
        pack.pop();
        assert_eq!(unpack(&pack), None);
        assert_eq!(unpack(b"something else"), None);
    }

    #[test]
    fn unsubscribed_workshop_mod_on_disk_is_accepted_and_missing_falls_back() {
        const WIRELESS_POWER_GEN: u64 = 3_416_351_002;
        const MISSING_MOD: u64 = 731_604_991;
        let root = std::env::temp_dir().join(format!("openark-steam-hook-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mods = root.join("ShooterGame/Content/Mods");
        let mod_dir = mods.join(WIRELESS_POWER_GEN.to_string());
        std::fs::create_dir_all(&mod_dir).unwrap();

        // Incomplete (missing .mod and mod.info) falls back to stock Steam.
        assert_eq!(install_dir_on_disk(&mods, WIRELESS_POWER_GEN), None);
        std::fs::write(mods.join(format!("{WIRELESS_POWER_GEN}.mod")), b"desc").unwrap();
        assert_eq!(install_dir_on_disk(&mods, WIRELESS_POWER_GEN), None, "missing mod.info");

        // Complete on disk returns the exact <mods_dir>/<mod_id> path.
        std::fs::write(mod_dir.join("mod.info"), b"info").unwrap();
        assert_eq!(install_dir_on_disk(&mods, WIRELESS_POWER_GEN), Some(mod_dir));

        // Unrelated missing mod still falls back to stock Steam.
        assert_eq!(install_dir_on_disk(&mods, MISSING_MOD), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_installed_stages_complete_bundle_and_is_idempotent() {
        let root = std::env::temp_dir().join(format!("openark-builtin-mod-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mods = root.join("ShooterGame/Content/Mods");
        assert_eq!(ensure_installed(&mods).unwrap(), Installed::Wrote, "first call writes all files");
        assert!(super::super::local_mod_installed_in(&mods, DINO_BOOKS_MOD_ID));
        assert_eq!(ensure_installed(&mods).unwrap(), Installed::Current, "second call sees identical bytes");
        assert_eq!(ark_contracts::sha256::hash_mod_u64(&mods, DINO_BOOKS_MOD_ID).unwrap(), bundle_hash().unwrap(), "the server hashes the same");
        // Tamper with a single asset; ensure_installed repairs it cleanly.
        std::fs::write(mods.join(DINO_BOOKS_MOD_ID.to_string()).join("modmeta.info"), b"corrupt").unwrap();
        let removed = mods.join(DINO_BOOKS_MOD_ID.to_string()).join("T_Removed.uasset");
        std::fs::write(&removed, b"old").unwrap();
        assert_eq!(ensure_installed(&mods).unwrap(), Installed::Wrote, "corrupt file triggers atomic repair");
        assert!(!removed.exists());
        assert_eq!(
            std::fs::read(mods.join(DINO_BOOKS_MOD_ID.to_string()).join("modmeta.info")).unwrap(),
            files().unwrap().iter().find(|(n, _)| *n == "999000095/modmeta.info").unwrap().1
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
        assert_eq!(ark_contracts::sha256::hash_mod_u64(&mods, DINO_BOOKS_MOD_ID).unwrap(), bundle_hash().unwrap());
        let _ = std::fs::remove_dir_all(&mods);
    }
}

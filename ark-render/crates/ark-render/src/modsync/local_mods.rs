//! Tiny: Workshop mods come from `Content/Mods` on disk, never from Steam subscriptions, so
//! a mod added live (downloaded with SteamCMD, unpacked) mounts and a join finds its mods.
//!
//! Why (ShooterGame.pdb + exe, 2026-12-14): `FSteamWorkshop::LoadInstalledMods` reads every
//! `Content/Mods/*.mod`, but adds one to its installed map only if
//! `UGC_GetItemInstallInfo(id)` (0x3aa8650) says Steam installed it, and
//! `ConvertIdsToModInfos` (0x3aa9000, what the live mount and `UEngine::LoadMap` call) keeps
//! it only if `IsSubscribedInSteam(id)`. With ARK uninstalled in Steam both are no, so the
//! Wine client on testmap lms81 unpacked S+ (2245 files, 3.3 s) and the mount still read
//! "Steam lists only [] of [731604991] as installed". Each of those checks first reads
//! ARK's own `-ForceModLoading` switch (its only 3 readers are `UGC_GetItemInstallInfo`,
//! `ConvertIdsToModInfos` and `GetMods`, all `FSteamWorkshop`), which takes the
//! dedicated-server path: mods are installed from disk.
//!
//! Fix: when ARK is not installed in Steam, add `-ForceModLoading` to the engine's command
//! line (`FCommandLine::Set(Get() + " -ForceModLoading")`). `FParse::Param` reads it per call.
//! A Steam install keeps the stock path.
use crate::ue::{sym, wide, wide_ptr_to_string};
use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;
use std::sync::atomic::{AtomicBool, Ordering};

const SYM_GET: &str = "?Get@FCommandLine@@SAPEB_WXZ";
const SYM_SET: &str = "?Set@FCommandLine@@SA_NPEB_W@Z";
const SYM_INITIALIZED: &str = "?bIsInitialized@FCommandLine@@0_NA";
pub const SWITCH: &str = "-ForceModLoading";
/// `FCommandLine`'s buffer is `TCHAR CmdLine[16384]`; never hand it more.
const MAX_CHARS: usize = 16_383;

/// The engine command line with [`SWITCH`] added, or `None` when it already has it.
pub fn with_switch(cmd: &str) -> Option<String> {
    if ark_loader_abi::shared::has_switch_in(cmd, SWITCH) {
        return None;
    }
    let out = format!("{} {SWITCH}", cmd.trim_end());
    (out.encode_utf16().count() <= MAX_CHARS).then_some(out)
}

/// Game thread, every tick: applies the switch once, after the engine has set its command
/// line (`FCommandLine::Get` before that is a fatal error; the payload attaches earlier and
/// a boot-time call hung the Wine client at boot, Dec 14 2026).
pub fn on_game_tick() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.load(Ordering::Relaxed) || !crate::in_shootergame() {
        return;
    }
    let Some(ready) = sym(SYM_INITIALIZED) else {
        DONE.store(true, Ordering::Relaxed);
        crate::log("modsync: FCommandLine symbols missing; Tiny mods still need Steam to list them");
        return;
    };
    if GamePtr::<u8>::new(ready).and_then(|p| p.read_at::<u8>(0)).unwrap_or(0) == 0 {
        return;
    }
    DONE.store(true, Ordering::Relaxed);
    super::builtin_mods::ensure_on_boot();
    if super::anon::ark_installed_in_steam() {
        super::builtin_mods::install_steam_hooks();
        return;
    }
    type GetFn = unsafe extern "system" fn() -> *const u16;
    type SetFn = unsafe extern "system" fn(*const u16) -> bool;
    let get = sym(SYM_GET).and_then(GameFn::<GetFn>::from_addr).map(GameFn::as_fn);
    let set = sym(SYM_SET).and_then(GameFn::<SetFn>::from_addr).map(GameFn::as_fn);
    let (Some(get), Some(set)) = (get, set) else {
        crate::log("modsync: FCommandLine symbols missing; Tiny mods still need Steam to list them");
        return;
    };
    let Some(cmd) = wide_ptr_to_string(unsafe { get() }, MAX_CHARS) else { return };
    let Some(next) = with_switch(&cmd) else { return };
    let buf = wide(&next);
    let ok = unsafe { set(buf.as_ptr()) };
    crate::log(&format!("modsync: ARK is not installed in Steam; added {SWITCH} so mods load from Content/Mods (ok={ok})"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_the_switch_once() {
        assert_eq!(with_switch("ShooterGame -nosound ").as_deref(), Some("ShooterGame -nosound -ForceModLoading"));
        assert_eq!(with_switch("ShooterGame -forcemodloading"), None, "already there, any case");
        assert_eq!(with_switch(&"x".repeat(MAX_CHARS)), None, "never past FCommandLine's buffer");
    }
}

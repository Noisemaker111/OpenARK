//! `tiny status` and `tiny install`: the GUI's Tiny Install walkthrough
//! (`gui/tiny_walkthrough.rs`) without a window. Status says which Steam step is needed; install
//! runs only when Steam's depot key and ARK's file list are already on this PC (or the full game
//! is installed), and otherwise reports the step instead of opening Steam.
// Mirrors gui/tiny_walkthrough.rs (observe, copy_manifests, download_core, install_job); the GUI
// can switch to these once its current edits land.

use super::{paths, Arg, Command, Ctx};
use crate::bootstrap::{StreamBootstrap, StreamCoreDecision};
use crate::game::{Game, PatchModule};
use crate::patcher::{inspect_status, install_modules, steam_manifest_file_name, steam_origin_url, STEAM_MANIFEST_DIR};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;
use steam_content::{Cdn, Manifest, ManifestFile, SteamRoot, ASE_APP_ID, ASE_DEPOT_ID};

/// ASE DLC map depots whose manifests are copied beside the base one (same list as the GUI).
const DLC_DEPOTS: [u32; 5] = [375_354, 375_357, 473_851, 473_857, 3_537_070];
const STATE_UPDATE_PAUSED: u32 = 0x200;
const FILE_WORKERS: usize = 6;
const CHUNK_THREADS: usize = 4;
const FILE_LIST_MISSING: &str =
    "Steam's file list for ARK is missing. In Steam open ARK > Properties > Installed Files > Verify, then run `OpenARK.exe tiny install` again.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppPresence {
    Absent,
    Downloading,
    Paused,
    FullyInstalled,
}

/// The step the player (or agent) has to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NextStep {
    /// Tiny is installed and runnable.
    Ready,
    /// `tiny install` can run now.
    Install,
    /// Start ARK's download in Steam so Steam writes the depot key and file list.
    UnlockInSteam,
    /// Full ARK is installed but its file list is missing: verify files in Steam.
    VerifyInSteam,
    /// No Steam installation found.
    InstallSteam,
}

#[derive(Debug, Clone, Serialize)]
pub struct SteamSide {
    pub root: PathBuf,
    pub has_key: bool,
    pub manifest_gid: Option<u64>,
    pub app: AppPresence,
}

#[derive(Serialize)]
pub struct TinyStatusOut {
    pub dir: Option<PathBuf>,
    pub dir_error: Option<String>,
    pub installed: bool,
    pub runnable_ready: bool,
    pub missing: Vec<String>,
    pub origin_url: Option<String>,
    pub steam: Option<SteamSide>,
    pub next_step: NextStep,
    /// What to do, in one sentence.
    pub action: String,
}

fn observe(steam: &SteamRoot, tiny: &Path) -> SteamSide {
    let has_key = steam.path().join("config").join("config.vdf").is_file() && steam.has_key(ASE_DEPOT_ID);
    let app = if steam.app_manifest_path(ASE_APP_ID).is_err() {
        AppPresence::Absent
    } else {
        match steam.app_state(ASE_APP_ID) {
            Ok(st) if st.fully_installed() => AppPresence::FullyInstalled,
            Ok(st) if st.state_flags & STATE_UPDATE_PAUSED != 0 => AppPresence::Paused,
            _ => AppPresence::Downloading,
        }
    };
    let depotcache = steam.path().join("depotcache");
    let ours = tiny.join(STEAM_MANIFEST_DIR);
    let has_file = |gid: u64| {
        let name = steam_manifest_file_name(ASE_DEPOT_ID, gid);
        depotcache.join(&name).is_file() || ours.join(&name).is_file()
    };
    let manifest_gid = steam
        .installed_manifest_gid(ASE_APP_ID, ASE_DEPOT_ID)
        .ok()
        .filter(|&g| has_file(g))
        .or_else(|| newest_manifest(&depotcache))
        .or_else(|| newest_manifest(&ours));
    SteamSide { root: steam.path().to_path_buf(), has_key, manifest_gid, app }
}

fn manifests_in(dir: &Path, depot: u32) -> Vec<(u64, SystemTime, PathBuf)> {
    let prefix = format!("{depot}_");
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let gid = name.strip_prefix(&prefix)?.strip_suffix(".manifest")?.parse::<u64>().ok()?;
            let meta = e.metadata().ok().filter(|m| m.is_file())?;
            Some((gid, meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), e.path()))
        })
        .collect()
}

fn newest_manifest(dir: &Path) -> Option<u64> {
    manifests_in(dir, ASE_DEPOT_ID).into_iter().max_by_key(|(_, t, _)| *t).map(|(g, _, _)| g)
}

/// Same rule as the GUI's `first_step`, plus "already ready".
pub fn next_step(ready: bool, steam: Option<&SteamSide>) -> (NextStep, String) {
    let Some(s) = steam else {
        return (NextStep::InstallSteam, "Install Steam and sign in to the account that owns ARK.".into());
    };
    if ready {
        return (NextStep::Ready, "Tiny is ready: `OpenARK.exe launch --tiny` or `OpenARK.exe join <server> --tiny`.".into());
    }
    match (s.app, s.has_key && s.manifest_gid.is_some()) {
        (AppPresence::FullyInstalled, true) => (NextStep::Install, "Run `OpenARK.exe tiny install` (copies the core from the full install).".into()),
        (AppPresence::FullyInstalled, false) => (NextStep::VerifyInSteam, FILE_LIST_MISSING.into()),
        (AppPresence::Downloading | AppPresence::Paused, true) => (
            NextStep::Install,
            "Run `OpenARK.exe tiny install`, then uninstall ARK in Steam (steam://uninstall/346110) to free the download space.".into(),
        ),
        (_, true) => (NextStep::Install, "Run `OpenARK.exe tiny install` (downloads about 0.6 GB from Steam).".into()),
        (_, false) => (
            NextStep::UnlockInSteam,
            "In Steam, start installing ARK (steam://install/346110) until the download begins, then run `OpenARK.exe tiny install`.".into(),
        ),
    }
}

fn tiny_status(ctx: &Ctx) -> TinyStatusOut {
    let st = inspect_status(&ctx.cfg, ctx.game);
    let ready = st.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready);
    let steam = match (&st.steam_root, &st.stream_dir) {
        (Some(root), Some(dir)) => Some(observe(&SteamRoot::at(root.clone()), dir)),
        _ => None,
    };
    let (next, action) = next_step(ready, steam.as_ref());
    TinyStatusOut {
        dir: st.stream_dir.clone(),
        dir_error: st.stream_dir_error.clone(),
        installed: st.stream_installed,
        runnable_ready: ready,
        missing: st.stream_readiness.as_ref().map(|r| r.missing_items.clone()).unwrap_or_default(),
        origin_url: paths::tiny_origin(&st),
        steam,
        next_step: next,
        action,
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct NoArgs {}

pub struct TinyStatus;
impl Command for TinyStatus {
    type Args = NoArgs;
    type Output = TinyStatusOut;
    const NAME: &'static str = "tiny status";
    const SUMMARY: &'static str = "Tiny folder, readiness, Steam key/file list, and the next step needed";
    const ARGS: &'static [Arg] = &[];
    fn run(ctx: &Ctx, _: NoArgs) -> Result<TinyStatusOut, String> {
        Ok(tiny_status(ctx))
    }
}

/// Copy every cached ARK manifest (base + DLC) into `<tiny>/OpenARK/steam/`.
fn copy_manifests(steam: &SteamRoot, tiny: &Path) -> Result<usize, String> {
    let depotcache = steam.path().join("depotcache");
    let dest_dir = tiny.join(STEAM_MANIFEST_DIR);
    let mut written = 0;
    for depot in std::iter::once(ASE_DEPOT_ID).chain(DLC_DEPOTS) {
        for (gid, _, src) in manifests_in(&depotcache, depot) {
            let dest = dest_dir.join(steam_manifest_file_name(depot, gid));
            let len = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
            if len == 0 || std::fs::metadata(&dest).is_ok_and(|m| m.len() == len) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&src) else { continue };
            std::fs::create_dir_all(&dest_dir).map_err(|e| format!("Could not save Steam's file list: {e}"))?;
            let part = dest.with_extension("manifest.part");
            std::fs::write(&part, &bytes)
                .and_then(|_| std::fs::rename(&part, &dest))
                .map_err(|e| format!("Could not save Steam's file list: {e}"))?;
            written += 1;
        }
    }
    Ok(written)
}

/// Copy `ShooterGame/Saved/{Config,LocalProfiles}` (settings, keybinds) from the full install;
/// files already in the Tiny folder are kept.
fn copy_player_settings(game_dir: &Path, tiny: &Path) -> Result<(), String> {
    fn walk(src: &Path, dst: &Path) -> Result<(), String> {
        let Ok(rd) = std::fs::read_dir(src) else { return Ok(()) };
        for e in rd.flatten() {
            let (s, d) = (e.path(), dst.join(e.file_name()));
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(&s, &d)?,
                Ok(t) if t.is_file() && !d.exists() => {
                    std::fs::create_dir_all(dst)
                        .and_then(|_| std::fs::copy(&s, &d))
                        .map_err(|e| format!("Could not copy your settings: {e}"))?;
                }
                _ => {}
            }
        }
        Ok(())
    }
    for sub in ["Config", "LocalProfiles"] {
        let rel = Path::new("ShooterGame").join("Saved").join(sub);
        walk(&game_dir.join(&rel), &tiny.join(&rel))?;
    }
    Ok(())
}

fn safe_rel(name: &str) -> Result<PathBuf, String> {
    let mut out = PathBuf::new();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            p if p == ".." || p.contains(':') || p.contains('\\') => return Err(format!("Unsafe path in Steam's file list: {name}")),
            p => out.push(p),
        }
    }
    (!out.as_os_str().is_empty()).then_some(out).ok_or_else(|| "Empty path in Steam's file list.".into())
}

/// Download the startup core of manifest `gid` from Steam's CDN into a staging folder beside
/// the Tiny folder. Progress goes to stderr (stdout carries the result / the MCP protocol).
fn download_core(steam: &SteamRoot, tiny: &Path, gid: u64) -> Result<(tempfile::TempDir, PathBuf), String> {
    let key = steam.depot_key(ASE_DEPOT_ID).map_err(|_| "Steam hasn't unlocked ARK on this PC.".to_string())?;
    let bytes = std::fs::read(tiny.join(STEAM_MANIFEST_DIR).join(steam_manifest_file_name(ASE_DEPOT_ID, gid)))
        .map_err(|_| FILE_LIST_MISSING.to_string())?;
    let manifest = Manifest::parse(&bytes, Some(&key)).map_err(|e| format!("Steam's file list for ARK is unreadable ({e})."))?;
    if manifest.depot_id != ASE_DEPOT_ID || manifest.gid != gid {
        return Err("Steam's file list doesn't match ARK.".into());
    }
    let files: Vec<&ManifestFile> = manifest
        .files
        .iter()
        .filter(|f| !f.is_dir() && StreamBootstrap::classify_file(Game::Ase, &f.name) == StreamCoreDecision::CopyCore)
        .collect();
    if files.is_empty() {
        return Err("Steam's file list for ARK has no game files.".into());
    }
    let total: u64 = files.iter().map(|f| f.size).sum();
    let staging = tiny
        .parent()
        .filter(|p| std::fs::create_dir_all(p).is_ok())
        .and_then(|p| tempfile::Builder::new().prefix(".openark-tiny-").tempdir_in(p).ok())
        .or_else(|| tempfile::tempdir().ok())
        .ok_or("Cannot create a download folder.")?;
    let root = staging.path().join("ARK");
    let cdn = Cdn::discover().map_err(|e| format!("Steam's download servers are unreachable ({e})."))?;
    let (next, done, finished) = (AtomicUsize::new(0), AtomicU64::new(0), AtomicBool::new(false));
    let first_err: Mutex<Option<String>> = Mutex::new(None);
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut ticks = 0u32;
            while !finished.load(Ordering::Relaxed) {
                std::thread::park_timeout(std::time::Duration::from_millis(500));
                ticks += 1;
                if ticks % 10 == 0 {
                    eprintln!("tiny install: {} / {} MB", done.load(Ordering::Relaxed) >> 20, total >> 20);
                }
            }
        });
        let workers: Vec<_> = (0..FILE_WORKERS.min(files.len()))
            .map(|_| {
                s.spawn(|| loop {
                    if first_err.lock().map_or(true, |g| g.is_some()) {
                        break;
                    }
                    let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                    let r = safe_rel(&file.name).and_then(|rel| {
                        cdn.download_file(ASE_DEPOT_ID, &key, file, &root.join(rel), CHUNK_THREADS)
                            .map_err(|e| format!("Download from Steam failed: {e}"))
                    });
                    match r {
                        Ok(n) => {
                            done.fetch_add(n, Ordering::Relaxed);
                        }
                        Err(e) => {
                            if let Ok(mut g) = first_err.lock() {
                                g.get_or_insert(e);
                            }
                            break;
                        }
                    }
                })
            })
            .collect();
        for w in workers {
            let _ = w.join();
        }
        finished.store(true, Ordering::Relaxed);
    });
    if let Some(e) = first_err.into_inner().unwrap_or(None) {
        return Err(e);
    }
    if !Game::Ase.exe_path(&root).is_file() {
        return Err("Steam download incomplete. Try again.".into());
    }
    Ok((staging, root))
}

#[derive(Serialize)]
pub struct TinyInstallOut {
    pub dir: PathBuf,
    pub origin_url: String,
    pub from_full_install: bool,
    pub manifests_copied: usize,
    pub files_written: usize,
    pub runnable_ready: bool,
}

pub struct TinyInstall;
impl Command for TinyInstall {
    type Args = NoArgs;
    type Output = TinyInstallOut;
    const NAME: &'static str = "tiny install";
    const SUMMARY: &'static str = "Install Tiny without UI when Steam's key and file list are present; otherwise say which Steam step is needed";
    const ARGS: &'static [Arg] = &[];
    fn run(ctx: &Ctx, _: NoArgs) -> Result<TinyInstallOut, String> {
        if crate::steam::process_running(ctx.game.exe_name()) {
            return Err("Close ARK before installing Tiny (`OpenARK.exe stop`).".into());
        }
        let st = inspect_status(&ctx.cfg, ctx.game);
        let tiny = st
            .stream_dir
            .clone()
            .filter(|_| st.stream_dir_valid)
            .ok_or_else(|| st.stream_dir_error.clone().unwrap_or_else(|| "No Tiny folder available.".into()))?;
        let steam_root = st.steam_root.clone().ok_or("Steam isn't installed. Install Steam and sign in first.")?;
        let steam = SteamRoot::at(steam_root);
        let side = observe(&steam, &tiny);
        let (next, action) = next_step(false, Some(&side));
        let gid = match (next, side.manifest_gid) {
            (NextStep::Install, Some(gid)) => gid,
            _ => return Err(format!("Steam step needed ({next:?}): {action}")),
        };
        let manifests_copied = copy_manifests(&steam, &tiny)?;
        if !tiny.join(STEAM_MANIFEST_DIR).join(steam_manifest_file_name(ASE_DEPOT_ID, gid)).is_file() {
            return Err(FILE_LIST_MISSING.into());
        }
        let from_full = side.app == AppPresence::FullyInstalled;
        let url = steam_origin_url(ASE_DEPOT_ID, gid);
        let mut cfg = ctx.cfg.clone();
        cfg.stream_origin_url = Some(url.clone());
        cfg.stream_dir_override = Some(tiny.clone());
        let _staging = if from_full {
            None
        } else {
            let (guard, root) = download_core(&steam, &tiny, gid)?;
            cfg.game_dir_override = Some(root);
            Some(guard)
        };
        let report = install_modules(&cfg, ctx.game, &[PatchModule::Stream])?;
        let ready = report.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready);
        if !ready {
            return Err("Tiny installation incomplete.".into());
        }
        if from_full {
            if let Ok(app) = steam.app_state(ASE_APP_ID) {
                copy_player_settings(&app.install_dir, &tiny)?;
                crate::workshop::copy_mods_to_tiny(&app.install_dir, &tiny)?;
            }
        }
        let mut prefs = paths::read_prefs();
        prefs.tiny_install = true;
        paths::save_prefs(prefs)?;
        paths::remember_tiny_folder(&tiny)?;
        Ok(TinyInstallOut {
            dir: tiny,
            origin_url: url,
            from_full_install: from_full,
            manifests_copied,
            files_written: report.files_written.len(),
            runnable_ready: ready,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn side(app: AppPresence, key: bool, gid: Option<u64>) -> SteamSide {
        SteamSide { root: PathBuf::from("C:/Steam"), has_key: key, manifest_gid: gid, app }
    }

    #[test]
    fn next_step_matches_the_walkthrough() {
        assert_eq!(next_step(false, None).0, NextStep::InstallSteam);
        assert_eq!(next_step(true, Some(&side(AppPresence::Absent, true, Some(1)))).0, NextStep::Ready);
        assert_eq!(next_step(false, Some(&side(AppPresence::Absent, false, None))).0, NextStep::UnlockInSteam);
        assert_eq!(next_step(false, Some(&side(AppPresence::Absent, true, None))).0, NextStep::UnlockInSteam);
        assert_eq!(next_step(false, Some(&side(AppPresence::Absent, true, Some(9)))).0, NextStep::Install);
        assert_eq!(next_step(false, Some(&side(AppPresence::Paused, true, Some(9)))).0, NextStep::Install);
        assert_eq!(next_step(false, Some(&side(AppPresence::FullyInstalled, true, Some(9)))).0, NextStep::Install);
        assert_eq!(next_step(false, Some(&side(AppPresence::FullyInstalled, false, None))).0, NextStep::VerifyInSteam);
        assert!(safe_rel("a/../b").is_err() && safe_rel("C:x").is_err());
        assert_eq!(safe_rel("ShooterGame/Binaries").unwrap(), Path::new("ShooterGame").join("Binaries"));
    }
}

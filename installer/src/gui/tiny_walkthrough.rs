//! Tiny Install walkthrough: get ARK's depot key + manifest from the player's own Steam,
//! then download the startup core from Steam's CDN and launch from OpenARK.
//!
//! Steps (one visible at a time, always with Cancel):
//! 1. Unlock: open `steam://install/346110`; Steam writes the depot key to
//!    `config/config.vdf` and the manifest to `depotcache/` as soon as the download starts.
//!    Every manifest for ARK's depots is copied into `<Tiny>/OpenARK/steam/` the moment it
//!    appears (Steam deletes its copies on uninstall).
//! 2. Stop: open `steam://uninstall/346110`; done when `appmanifest_346110.acf` is gone (or the
//!    download is paused). Never shown when ARK was already fully installed.
//! 3. Install: core files (the same set `StreamBootstrap::classify_file` hydrates) from the CDN,
//!    then `install_modules(Stream)` with origin `steam://depot/346111/<gid>`.
//! 4. Ready: Launch (Home) — or Join continues straight into the server.
//!
//! Steam is watched by the existing 250 ms UI timer (`tick_tiny_walkthrough`); the depot key is
//! only parsed again when `config.vdf` changes, and is never written anywhere by the installer.

use super::library::Event;
use super::*;
use crate::bootstrap::{StreamBootstrap, StreamCoreDecision};
use crate::patcher::{steam_manifest_file_name, steam_origin_url, STEAM_MANIFEST_DIR};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use steam_content::{Cdn, Manifest, ManifestFile, SteamRoot, ASE_APP_ID, ASE_DEPOT_ID};

/// ASE DLC map depots Steam may cache for app 346110 (`steamWinDepotId` in
/// `ark-render/tools/ase-thin-seed.ts`); their manifests are copied beside the base one.
pub(super) const DLC_DEPOTS: [u32; 5] = [375_354, 375_357, 473_851, 473_857, 3_537_070];
/// No install entry, no manifest and no key this long after opening Steam's install page means
/// Steam refused the install: the signed-in account does not own ARK.
/// Step 1 never fails on time (slow players and slow links are fine); after this long with no
/// sign of Steam at all, the status line adds a hint about ownership instead.
pub(super) const OWNERSHIP_HINT_AFTER: Duration = Duration::from_secs(180);
/// Steam `StateFlags` bit `UpdatePaused`.
const STATE_UPDATE_PAUSED: u32 = 0x200;
/// Parallel files during the core download (each file also fetches 4 chunks at once).
const FILE_WORKERS: usize = 6;
const CHUNK_THREADS: usize = 4;

pub(super) const STOPPED_NOTE: &str = "Steam's download is gone and its space is freed. Your ARK key stays in Steam.";
pub(super) const NOT_OWNED: &str = "This Steam account doesn't own ARK. Sign in to the Steam account that owns ARK, then try again.";
pub(super) const FILE_LIST_MISSING: &str =
    "Steam's file list for ARK is missing. In Steam open ARK > Properties > Installed Files > Verify, then try again.";
const CANCELLED: &str = "Tiny Install cancelled.";

/// What the player's Steam shows for ARK right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppPresence {
    /// No `appmanifest_346110.acf` in any library.
    Absent,
    /// Install entry exists and is not complete (downloading, queued or starting).
    Downloading,
    /// Download paused in Steam.
    Paused,
    /// `StateFlags == 4`: the full game is installed.
    FullyInstalled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub has_key: bool,
    /// Gid of a base-depot manifest available locally (Steam's depotcache or our Tiny copy).
    pub manifest_gid: Option<u64>,
    pub app: AppPresence,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// Step 1: waiting for Steam to start ARK's download (key + manifest).
    Unlock,
    /// Step 2: waiting for the player to stop Steam's download.
    StopDownload,
    /// Step 3: downloading the core and installing Tiny. `from_local` = hydrate from a full
    /// local ARK install instead of the CDN. `note` = how step 2 ended.
    Install {
        from_local: bool,
        note: Option<&'static str>,
    },
    /// Path A only (full ARK was installed): Tiny is ready; optionally uninstall the full game
    /// to free `bytes`. Never automatic; "Keep both" moves on.
    FreeSpace { bytes: u64 },
    /// Last step: Tiny installed; Launch. `note` = how the optional uninstall ended.
    Ready { note: Option<&'static str> },
    Failed(String),
}

impl Step {
    /// `(step, of)` shown in the header (failures show no number). Path A (`from_full`, full
    /// ARK already installed) is Install -> Free space -> Launch; path B is the 4-step Steam
    /// walkthrough.
    pub(super) fn number(&self, from_full: bool) -> Option<(u8, u8)> {
        let n = match (self, from_full) {
            (Step::Install { .. }, true) => 1,
            (Step::FreeSpace { .. }, _) => 2,
            (Step::Ready { .. }, true) => 3,
            (Step::Unlock, _) => 1,
            (Step::StopDownload, _) => 2,
            (Step::Install { .. }, false) => 3,
            (Step::Ready { .. }, false) => 4,
            (Step::Failed(_), _) => return None,
        };
        Some((n, if from_full { 3 } else { 4 }))
    }
}

pub(super) const REMOVED_NOTE: &str = "Full ARK removed from Steam. Tiny keeps working: Steam keeps your key.";

/// Step after a successful install. Path A offers the optional uninstall when the full game
/// is still installed and its size is known; everything else goes straight to Launch.
pub(super) fn after_install(from_local: bool, free_bytes: u64, app: AppPresence) -> Step {
    if from_local && free_bytes > 0 && app == AppPresence::FullyInstalled {
        Step::FreeSpace { bytes: free_bytes }
    } else {
        Step::Ready { note: None }
    }
}

/// `SizeOnDisk` from `appmanifest_<app>.acf` text.
pub(super) fn acf_size_on_disk(text: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let mut q = l.split('"').skip(1).step_by(2);
        (q.next()? == "SizeOnDisk").then_some(())?;
        q.next()?.parse().ok()
    })
}

/// Bytes under `dir` (files only, symlinks/junctions not followed).
fn dir_size(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

/// Copy `ShooterGame/Saved/{Config,LocalProfiles}` (settings, keybinds, profiles) from the
/// full install into the Tiny folder. Files already in the Tiny folder are kept.
pub(super) fn copy_player_settings(game_dir: &Path, tiny: &Path) -> Result<usize, String> {
    fn walk(src: &Path, dst: &Path, n: &mut usize) -> Result<(), String> {
        let Ok(rd) = std::fs::read_dir(src) else { return Ok(()) };
        for e in rd.flatten() {
            let (s, d) = (e.path(), dst.join(e.file_name()));
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(&s, &d, n)?,
                Ok(t) if t.is_file() && !d.exists() => {
                    std::fs::create_dir_all(dst).map_err(|e| format!("Could not copy your settings: {e}"))?;
                    std::fs::copy(&s, &d).map_err(|e| format!("Could not copy your settings: {e}"))?;
                    *n += 1;
                }
                _ => {}
            }
        }
        Ok(())
    }
    let mut n = 0;
    for sub in ["Config", "LocalProfiles"] {
        let rel = Path::new("ShooterGame").join("Saved").join(sub);
        walk(&game_dir.join(&rel), &tiny.join(&rel), &mut n)?;
    }
    Ok(n)
}

/// Where the walkthrough starts. A key + manifest already on this PC skips straight to
/// step 3; a full ARK install never sees steps 1-2 (nothing is ever uninstalled).
pub(super) fn first_step(s: &Snapshot) -> Step {
    match (s.app, s.has_key, s.manifest_gid) {
        (AppPresence::FullyInstalled, true, Some(_)) => Step::Install {
            from_local: true,
            note: None,
        },
        (AppPresence::FullyInstalled, _, _) => Step::Failed(FILE_LIST_MISSING.into()),
        (_, true, Some(_)) => Step::Install {
            from_local: false,
            note: None,
        },
        _ => Step::Unlock,
    }
}

/// Next step from what Steam shows now. `waited` = time since the player opened Steam's
/// install page (step 1 only). `None` = stay.
pub(super) fn advance(step: &Step, s: &Snapshot) -> Option<Step> {
    let unlocked = s.has_key && s.manifest_gid.is_some();
    match step {
        Step::Unlock if unlocked => Some(match s.app {
            // A paused download still holds tens of GB of preallocated files: Steam must uninstall it.
            AppPresence::Downloading | AppPresence::Paused => Step::StopDownload,
            AppPresence::Absent => Step::Install {
                from_local: false,
                note: Some(STOPPED_NOTE),
            },
            AppPresence::FullyInstalled => Step::Install {
                from_local: true,
                note: None,
            },
        }),
        Step::StopDownload => match s.app {
            AppPresence::Absent => Some(Step::Install {
                from_local: false,
                note: Some(STOPPED_NOTE),
            }),
            // The player let it finish: use the full install, uninstall nothing.
            AppPresence::FullyInstalled => Some(Step::Install {
                from_local: true,
                note: None,
            }),
            AppPresence::Downloading | AppPresence::Paused => None,
        },
        Step::FreeSpace { .. } if s.app == AppPresence::Absent => Some(Step::Ready {
            note: Some(REMOVED_NOTE),
        }),
        _ => None,
    }
}

/// Download/install progress shared with the job thread.
#[derive(Default)]
pub(super) struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub setting_up: AtomicBool,
    pub cancel: AtomicBool,
    /// Path A: bytes the optional full-ARK uninstall would free (SizeOnDisk + Content/Mods).
    pub free_bytes: AtomicU64,
}

pub(super) struct Walkthrough {
    pub step: Step,
    /// Join target: after step 3 the walkthrough goes straight into this server.
    pub join: Option<Server>,
    pub tiny: PathBuf,
    pub progress: Arc<Progress>,
    /// Path A: full ARK was installed when the walkthrough started.
    pub from_full: bool,
    steam: SteamRoot,
    gid: Option<u64>,
    opened_at: Option<Instant>,
    /// Last thing seen from Steam, for the status line.
    pub last: Option<Snapshot>,
    /// `config.vdf` (mtime, len) -> has_key, so the key file is parsed only when it changes.
    key_cache: Option<(Option<(SystemTime, u64)>, bool)>,
    /// Last progress painted, so the timer repaints only on change.
    painted: (u64, u64, bool),
}

impl Walkthrough {
    pub(super) fn new(steam: SteamRoot, tiny: PathBuf, join: Option<Server>) -> Self {
        Walkthrough {
            step: Step::Unlock,
            join,
            tiny,
            progress: Arc::default(),
            from_full: false,
            steam,
            gid: None,
            opened_at: None,
            last: None,
            key_cache: None,
            painted: (0, 0, false),
        }
    }

    pub(super) fn installing(&self) -> bool {
        matches!(self.step, Step::Install { .. })
    }

    pub(super) fn steam_opened(&self) -> bool {
        self.opened_at.is_some()
    }

    pub(super) fn waited(&self) -> Option<Duration> {
        self.opened_at.map(|t| t.elapsed())
    }

    fn manifest_dir(&self) -> PathBuf {
        self.tiny.join(STEAM_MANIFEST_DIR)
    }

    fn has_key(&mut self) -> bool {
        let cfg = self.steam.path().join("config").join("config.vdf");
        let sig = std::fs::metadata(&cfg).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
        if let Some((seen, has)) = self.key_cache {
            if seen == sig {
                return has;
            }
        }
        let has = sig.is_some() && self.steam.has_key(ASE_DEPOT_ID);
        self.key_cache = Some((sig, has));
        has
    }

    /// Read Steam's current state for ARK (read-only).
    pub(super) fn observe(&mut self) -> Snapshot {
        let has_key = self.has_key();
        let app = if self.steam.app_manifest_path(ASE_APP_ID).is_err() {
            AppPresence::Absent
        } else {
            match self.steam.app_state(ASE_APP_ID) {
                Ok(st) if st.fully_installed() => AppPresence::FullyInstalled,
                Ok(st) if st.state_flags & STATE_UPDATE_PAUSED != 0 => AppPresence::Paused,
                // Unreadable mid-write: treat as still downloading and look again next tick.
                _ => AppPresence::Downloading,
            }
        };
        let depotcache = self.steam.path().join("depotcache");
        let installed = self.steam.installed_manifest_gid(ASE_APP_ID, ASE_DEPOT_ID).ok();
        let ours = self.manifest_dir();
        let has_file = |gid: u64| {
            let name = steam_manifest_file_name(ASE_DEPOT_ID, gid);
            depotcache.join(&name).is_file() || ours.join(&name).is_file()
        };
        let manifest_gid = installed
            .filter(|&g| has_file(g))
            .or_else(|| newest_manifest(&depotcache, ASE_DEPOT_ID))
            .or_else(|| newest_manifest(&ours, ASE_DEPOT_ID));
        Snapshot {
            has_key,
            manifest_gid,
            app,
        }
    }
}

/// Newest (by mtime) `<depot>_<gid>.manifest` in `dir`.
fn newest_manifest(dir: &Path, depot: u32) -> Option<u64> {
    manifests_in(dir, depot)
        .into_iter()
        .max_by_key(|(_, t, _)| *t)
        .map(|(gid, _, _)| gid)
}

/// Every `<depot>_<gid>.manifest` file in `dir` with its mtime.
fn manifests_in(dir: &Path, depot: u32) -> Vec<(u64, SystemTime, PathBuf)> {
    let prefix = format!("{depot}_");
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let gid = name.strip_prefix(&prefix)?.strip_suffix(".manifest")?.parse::<u64>().ok()?;
            let meta = e.metadata().ok().filter(|m| m.is_file())?;
            Some((gid, meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), e.path()))
        })
        .collect()
}

/// Copy every manifest Steam caches for ARK's base + DLC depots into `<tiny>/OpenARK/steam/`
/// (skipping copies that already match in size). Returns how many files were written.
pub(super) fn copy_manifests(steam: &SteamRoot, tiny: &Path) -> Result<usize, String> {
    let depotcache = steam.path().join("depotcache");
    let dest_dir = tiny.join(STEAM_MANIFEST_DIR);
    let mut written = 0;
    for depot in std::iter::once(ASE_DEPOT_ID).chain(DLC_DEPOTS) {
        for (gid, _, src) in manifests_in(&depotcache, depot) {
            let dest = dest_dir.join(steam_manifest_file_name(depot, gid));
            let src_len = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
            if src_len == 0 || std::fs::metadata(&dest).is_ok_and(|m| m.len() == src_len) {
                continue;
            }
            let bytes = match std::fs::read(&src) {
                Ok(b) => b,
                // Steam may still be writing it; the next tick copies it.
                Err(_) => continue,
            };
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

/// Core files to download: exactly what hydration would copy from a full install.
pub(super) fn core_files(manifest: &Manifest) -> Vec<&ManifestFile> {
    manifest
        .files
        .iter()
        .filter(|f| !f.is_dir())
        .filter(|f| StreamBootstrap::classify_file(Game::Ase, &f.name) == StreamCoreDecision::CopyCore)
        .collect()
}

/// A manifest path as a safe relative path (no root, prefix or `..`).
fn safe_rel(name: &str) -> Result<PathBuf, String> {
    let mut out = PathBuf::new();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(format!("Unsafe path in Steam's file list: {name}")),
            p if p.contains(':') || p.contains('\\') => return Err(format!("Unsafe path in Steam's file list: {name}")),
            p => out.push(p),
        }
    }
    if out.as_os_str().is_empty() {
        return Err("Empty path in Steam's file list.".into());
    }
    Ok(out)
}

/// Download the core files of manifest `gid` from Steam's CDN into a private staging folder
/// beside the Tiny folder (same drive), laid out like a game folder. The staging folder is
/// removed when the returned guard drops.
fn download_core(
    steam: &SteamRoot,
    tiny: &Path,
    gid: u64,
    progress: &Progress,
) -> Result<(tempfile::TempDir, PathBuf), String> {
    let key = steam
        .depot_key(ASE_DEPOT_ID)
        .map_err(|_| "Steam hasn't unlocked ARK on this PC. Run Tiny Install again.".to_string())?;
    let path = tiny
        .join(STEAM_MANIFEST_DIR)
        .join(steam_manifest_file_name(ASE_DEPOT_ID, gid));
    let bytes = std::fs::read(&path).map_err(|_| FILE_LIST_MISSING.to_string())?;
    let manifest =
        Manifest::parse(&bytes, Some(&key)).map_err(|e| format!("Steam's file list for ARK is unreadable ({e})."))?;
    if manifest.depot_id != ASE_DEPOT_ID || manifest.gid != gid {
        return Err("Steam's file list doesn't match ARK. Run Tiny Install again.".into());
    }
    let files = core_files(&manifest);
    if files.is_empty() {
        return Err("Steam's file list for ARK has no game files.".into());
    }
    progress.total.store(files.iter().map(|f| f.size).sum(), Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);

    let staging = tiny
        .parent()
        .filter(|p| std::fs::create_dir_all(p).is_ok())
        .and_then(|p| tempfile::Builder::new().prefix(".openark-tiny-").tempdir_in(p).ok())
        .or_else(|| tempfile::tempdir().ok())
        .ok_or("Cannot create a download folder.")?;
    let root = staging.path().join("ARK");
    let cdn = Cdn::discover().map_err(|e| format!("Steam's download servers are unreachable ({e})."))?;

    let next = std::sync::atomic::AtomicUsize::new(0);
    let first_err: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let stop = || progress.cancel.load(Ordering::Relaxed) || first_err.lock().map_or(true, |g| g.is_some());
    std::thread::scope(|s| {
        for _ in 0..FILE_WORKERS.min(files.len()) {
            s.spawn(|| {
                while !stop() {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(file) = files.get(i) else { break };
                    let r = safe_rel(&file.name).and_then(|rel| {
                        cdn.download_file(ASE_DEPOT_ID, &key, file, &root.join(rel), CHUNK_THREADS)
                            .map_err(|e| format!("Download from Steam failed: {e}"))
                    });
                    match r {
                        Ok(n) => {
                            progress.done.fetch_add(n, Ordering::Relaxed);
                        }
                        Err(e) => {
                            if let Ok(mut g) = first_err.lock() {
                                g.get_or_insert(e);
                            }
                            break;
                        }
                    }
                }
            });
        }
    });
    if progress.cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    if let Some(e) = first_err.into_inner().unwrap_or(None) {
        return Err(e);
    }
    if !Game::Ase.exe_path(&root).is_file() {
        return Err("Steam download incomplete. Try again.".into());
    }
    Ok((staging, root))
}

/// The step 3 job: copy manifests, download the core (unless a full install exists), install Tiny.
/// Returns the origin URL written to `ark-stream.json`.
fn install_job(
    mut cfg: PatcherConfig,
    game: Game,
    steam: SteamRoot,
    tiny: PathBuf,
    gid: u64,
    from_local: bool,
    progress: Arc<Progress>,
) -> Result<String, String> {
    if crate::steam::process_running("ShooterGame.exe") {
        return Err("Close ARK before installing Tiny.".into());
    }
    copy_manifests(&steam, &tiny)?;
    let base = tiny
        .join(STEAM_MANIFEST_DIR)
        .join(steam_manifest_file_name(ASE_DEPOT_ID, gid));
    if !base.is_file() {
        return Err(FILE_LIST_MISSING.into());
    }
    let url = steam_origin_url(ASE_DEPOT_ID, gid);
    cfg.stream_origin_url = Some(url.clone());
    let _staging = if from_local {
        None
    } else {
        let (guard, root) = download_core(&steam, &tiny, gid, &progress)?;
        cfg.game_dir_override = Some(root);
        Some(guard)
    };
    progress.setting_up.store(true, Ordering::Relaxed);
    let report = install_modules(&cfg, game, &[PatchModule::Stream])?;
    if !report.stream_readiness.is_some_and(|r| r.runnable_ready) {
        return Err("Tiny installation incomplete.".into());
    }
    if from_local {
        // Path A: settings/keybinds come along before any uninstall is offered, then size
        // what the optional uninstall would free.
        if let Ok(st) = steam.app_state(ASE_APP_ID) {
            copy_player_settings(&st.install_dir, &tiny)?;
            crate::workshop::copy_mods_to_tiny(&st.install_dir, &tiny)?;
            let size_on_disk = steam
                .app_manifest_path(ASE_APP_ID)
                .ok()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|t| acf_size_on_disk(&t))
                .unwrap_or(0);
            let mods = dir_size(&st.install_dir.join("ShooterGame").join("Content").join("Mods"));
            progress.free_bytes.store(size_on_disk + mods, Ordering::Relaxed);
        }
    }
    Ok(url)
}

/// Open a `steam://` link in the Steam client. Never runs in unit tests.
fn open_steam(url: &str) {
    #[cfg(test)]
    {
        let _ = url;
    }
    #[cfg(not(test))]
    unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            wide("open").as_ptr(),
            wide(url).as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOW,
        );
    }
}

impl AppState {
    /// Home Tiny Install, or Join while Tiny is off/not ready: start the walkthrough.
    pub(super) fn begin_tiny_walkthrough(&mut self, join: Option<Server>) {
        self.refresh();
        self.notice = None;
        self.error_message = None;
        let Some(tiny) = self.status.stream_dir.clone().filter(|_| self.status.stream_dir_valid) else {
            self.error_message = Some("Can't create a separate Tiny folder. Check your Steam library.".into());
            return;
        };
        if crate::steam::process_running("ShooterGame.exe") {
            self.error_message = Some("Close ARK before installing Tiny.".into());
            return;
        }
        let Some(steam) = self.status.steam_root.clone() else {
            self.error_message = Some("Steam isn't installed. Install Steam and sign in first.".into());
            return;
        };
        let mut walk = Walkthrough::new(SteamRoot::at(steam), tiny, join);
        let snap = walk.observe();
        walk.gid = snap.manifest_gid;
        walk.from_full = snap.app == AppPresence::FullyInstalled;
        walk.step = first_step(&snap);
        self.tiny_walk = Some(walk);
        self.start_tiny_install_job();
    }

    /// Spawn the step 3 job once the walkthrough reaches it.
    fn start_tiny_install_job(&mut self) {
        let mut cfg = self.current_config();
        let game = self.game;
        let Some(walk) = self.tiny_walk.as_mut() else { return };
        let Step::Install { from_local, .. } = walk.step else { return };
        let Some(gid) = walk.gid else {
            walk.step = Step::Failed(FILE_LIST_MISSING.into());
            return;
        };
        cfg.stream_dir_override = Some(walk.tiny.clone());
        let (steam, tiny, progress) = (walk.steam.clone(), walk.tiny.clone(), walk.progress.clone());
        self.push_job(move || {
            Event::TinyInstalled(install_job(cfg, game, steam, tiny, gid, from_local, progress))
        });
    }

    /// 250 ms timer: watch Steam during steps 1-2, repaint progress during step 3.
    pub(super) fn tick_tiny_walkthrough(&mut self) -> bool {
        let Some(walk) = self.tiny_walk.as_mut() else { return false };
        match walk.step {
            Step::Unlock | Step::StopDownload => {
                // Copy manifests the moment Steam writes them: step 2 deletes Steam's copies.
                if let Err(e) = copy_manifests(&walk.steam, &walk.tiny) {
                    crate::app_crash::note(format!("tiny step failed: {e}"));
                    walk.step = Step::Failed(e);
                    return true;
                }
                let snap = walk.observe();
                if snap.manifest_gid.is_some() {
                    walk.gid = snap.manifest_gid;
                }
                walk.last = Some(snap);
                let Some(next) = advance(&walk.step, &snap) else { return false };
                // The moment ARK is unlocked, put Steam's Uninstall prompt in front of the player:
                // Steam has already started reserving tens of GB for the download.
                if next == Step::StopDownload {
                    walk.opened_at = Some(Instant::now());
                    open_steam(&format!("steam://uninstall/{ASE_APP_ID}"));
                }
                crate::app_crash::note(format!("tiny step {:?} -> {next:?}", walk.step));
                walk.step = next;
                self.start_tiny_install_job();
                true
            }
            Step::Install { .. } => {
                let p = &walk.progress;
                let now = (
                    p.done.load(Ordering::Relaxed),
                    p.total.load(Ordering::Relaxed),
                    p.setting_up.load(Ordering::Relaxed),
                );
                let changed = now != walk.painted;
                walk.painted = now;
                changed
            }
            Step::FreeSpace { .. } => {
                // Path A: say so when the player's optional Steam uninstall is done.
                let snap = walk.observe();
                let Some(next) = advance(&walk.step, &snap) else { return false };
                crate::app_crash::note(format!("tiny step {:?} -> {next:?}", walk.step));
                walk.step = next;
                true
            }
            Step::Ready { .. } | Step::Failed(_) => false,
        }
    }

    /// Path A "Keep both": skip the optional uninstall.
    pub(super) fn tiny_walk_keep_both(&mut self) {
        if let Some(walk) = self.tiny_walk.as_mut().filter(|w| matches!(w.step, Step::FreeSpace { .. })) {
            walk.step = Step::Ready { note: None };
        }
    }

    /// The walkthrough's main button for the current step.
    pub(super) fn tiny_walk_action(&mut self) {
        let Some(walk) = self.tiny_walk.as_mut() else { return };
        match walk.step {
            Step::Unlock if walk.steam_opened() => {
                // Next: look at Steam now; if ARK is still locked, bring Steam's Install page back.
                self.tick_tiny_walkthrough();
                if let Some(walk) = self.tiny_walk.as_mut().filter(|w| w.step == Step::Unlock) {
                    walk.opened_at = Some(Instant::now());
                    open_steam(&format!("steam://install/{ASE_APP_ID}"));
                }
            }
            Step::Unlock => {
                walk.opened_at = Some(Instant::now());
                open_steam(&format!("steam://install/{ASE_APP_ID}"));
            }
            Step::StopDownload | Step::FreeSpace { .. } => {
                walk.opened_at = Some(Instant::now());
                open_steam(&format!("steam://uninstall/{ASE_APP_ID}"))
            }
            Step::Install { .. } => {}
            Step::Ready { .. } => {
                self.tiny_walk = None;
                self.prepare_menu();
            }
            Step::Failed(_) => {
                let join = walk.join.take();
                self.tiny_walk = None;
                self.begin_tiny_walkthrough(join);
            }
        }
    }

    /// Cancel: stop watching (and stop a running download between files). Steam is left as is.
    pub(super) fn cancel_tiny_walkthrough(&mut self) {
        if let Some(walk) = self.tiny_walk.take() {
            walk.progress.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Step 3 finished (job result).
    pub(super) fn tiny_install_finished(&mut self, result: Result<String, String>) {
        self.busy_message = None;
        self.refresh();
        if self.tiny_walk.is_none() {
            // Cancelled while the job was running.
            if result.is_ok() {
                self.remember_tiny_folder();
                self.notice = Some("Tiny installed.".into());
            }
            return;
        }
        if result.is_ok() {
            self.error_message = None;
            self.prefs.tiny_install = true;
            self.save_preferences();
            self.remember_tiny_folder();
        }
        let Some(walk) = self.tiny_walk.as_mut() else { return };
        match result {
            Ok(url) => {
                match walk.join.take() {
                    Some(server) => {
                        self.tiny_walk = None;
                        let password = self.password.clone();
                        match self.launch(Some(&server), &password, Some(&url)) {
                            Ok(l) => self.launched_with(Some(&server), l),
                            Err(e) => self.error_message = Some(e),
                        }
                    }
                    None => {
                        let from_local = matches!(walk.step, Step::Install { from_local: true, .. });
                        let free = walk.progress.free_bytes.load(Ordering::Relaxed);
                        let app = walk.observe().app;
                        walk.step = after_install(from_local, free, app);
                    }
                }
            }
            Err(e) if e == CANCELLED => self.tiny_walk = None,
            Err(e) => walk.step = Step::Failed(e),
        }
    }

    /// `--screenshot` proof of one walkthrough step (`OPENARK_GUI_TINY_STEP`=1..4 for path B,
    /// a1..a3 for path A, fail): uses
    /// the given (fake) Steam root and never starts a job or opens Steam.
    pub(super) fn screenshot_tiny_step(&mut self, which: &str) {
        let tiny = self
            .status
            .stream_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(r"C:\Games\ARK (Stream)"));
        let steam = SteamRoot::at(self.status.steam_root.clone().unwrap_or_default());
        let mut walk = Walkthrough::new(steam, tiny, None);
        walk.step = match which {
            "1" => Step::Unlock,
            "2" => Step::StopDownload,
            "3" => {
                walk.progress.total.store(412_000_000, Ordering::Relaxed);
                walk.progress.done.store(148_000_000, Ordering::Relaxed);
                Step::Install {
                    from_local: false,
                    note: Some(STOPPED_NOTE),
                }
            }
            "4" => Step::Ready { note: None },
            "a1" => {
                walk.progress.setting_up.store(true, Ordering::Relaxed);
                Step::Install {
                    from_local: true,
                    note: None,
                }
            }
            "a2" => Step::FreeSpace {
                bytes: 352_400_000_000,
            },
            "a3" => Step::Ready {
                note: Some(REMOVED_NOTE),
            },
            _ => Step::Failed(NOT_OWNED.into()),
        };
        walk.from_full = which.starts_with('a');
        if which == "1" {
            walk.opened_at = Some(Instant::now());
        }
        self.tiny_walk = Some(walk);
    }
}

#[cfg(test)]
mod tests;

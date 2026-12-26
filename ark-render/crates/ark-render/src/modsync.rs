//! Before a join, gets the client the exact mods the server runs, through the game's own
//! Workshop code, so `open <ip>` never lands on a server whose mods the client lacks.
//!
//! The server lists its mods in its Steam rules (`MOD0_s = <id>:<hash>`, `MOD1_s`, ...,
//! answered on the Query Port). For each one the client calls the online subsystem's
//! `SubscribeAndInstall` (what the in-game server browser uses: Steam subscribes,
//! downloads, and `FSteamWorkshop` copies it into `Content\Mods`) and waits on
//! `GetModInstallStatus` until every mod reads `IS_Ready`. Both are virtual methods of
//! `IOnlineSubsystem`; their slots are found by matching the PDB's function addresses
//! in the live object's vtable, so a patch that moves them changes nothing here.
//!
//! When Steam won't download (ARK not installed in Steam, e.g. Tiny), [`anon`] fetches the
//! mods with anonymous SteamCMD and unpacks them into this game's `Content\Mods` instead.
//!
//! Everything that touches the network (DNS, the rules and info queries) runs on a background thread through [`lookup`]; the game thread only reads its result.
pub mod anon;
pub mod modinfo;
pub mod ready;
pub mod builtin_mods;
pub mod builtin_reload;
pub mod local_mods;
pub mod rejoin;
mod unpack;
pub mod workshop_cdn;
pub use unpack::*;
#[cfg(test)]
use unpack::{Z_SIGNATURE, fstring};
use ark_contracts::join::{ModItemPhase, ModItemProgress, ModSyncSummary, ModTransferSource};
use core::ffi::c_void;
use std::collections::{HashMap, HashSet};
use std::net::{SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type GetSubsystem = unsafe extern "system" fn(*const u64) -> *mut c_void;
type Subscribe = unsafe extern "system" fn(*mut c_void, u64) -> bool;
type Status = unsafe extern "system" fn(*mut c_void, u64, *mut i32, *mut u64, *mut u64);

const IS_READY: i32 = 1;
const IS_FAILED: i32 = 7;
/// Without any download progress for this long, Steam isn't going to deliver; the join
/// goes ahead and the server's own mod check says what is missing.
const STALL: Duration = Duration::from_secs(180);
/// How long Workshop files must stay unchanged (when Steam doesn't report `got >= total`)
/// before our in-game unpacker reads them.
const UNPACK_STABLE_DELAY: Duration = Duration::from_millis(1500);
/// Throttle for probing Steam's Workshop directory from the game thread.
const UNPACK_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Maximum retries if an in-game unpack hits a transient I/O error (e.g. Steam finishing a write).
const UNPACK_MAX_RETRIES: u8 = 3;
const UNPACK_RETRY_BACKOFF: Duration = Duration::from_secs(2);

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
pub const SYM_GET_SUBSYSTEM: &str = "?Get@IOnlineSubsystem@@SAPEAV1@AEBVFName@@@Z";

enum UnpackState {
    Pending,
    Done(usize),
    Err(String),
}

#[derive(Default)]
struct UnpackTracker {
    job: Option<Arc<Mutex<UnpackState>>>,
    retries: u8,
    retry_after: Option<Instant>,
    last_probe: Option<Instant>,
    /// Last observed `(file_count, total_bytes, mod_info_len)` and when it first stabilized.
    stable_sig: Option<((usize, u64, u64), Instant)>,
}

/// Steam downloading and installing a set of mods through the game's own Workshop code,
/// polled from the game thread, with an in-game pure-Rust `.z` fallback unpacker because
/// ARK's built-in `FSteamWorkshop` only unpacks downloaded Workshop mods on the Main Menu.
/// On Tiny (`workshop_cdn::is_available()`), missing mods mount directly from Valve's
/// SteamPipe CDN with no SteamCMD and no duplicate `mod-cache` copy.
pub struct Install {
    pub mods: Vec<u64>,
    wanted: Vec<AdvertisedMod>,
    subsystem: *mut c_void,
    status: Status,
    started: Instant,
    progress: (Instant, u64, usize),
    unpacks: HashMap<u64, UnpackTracker>,
    did_unpack: bool,
    /// ARK has a FullyInstalled appmanifest, so Steam is expected to deliver Workshop items.
    ark_in_steam: bool,
    /// Direct Valve SteamPipe CDN mounter (Tiny streaming installs only).
    workshop_cdn: Option<workshop_cdn::Job>,
    /// Anonymous SteamCMD run for the mods Steam is not delivering (non-Tiny fallback).
    anon: Option<anon::Job>,
    /// Mods already verified ready on disk (avoids re-reading `.mod` files at 60 Hz).
    ready_ids: HashSet<u64>,
    /// Mods for which a background mod-cache store was already spawned on the Steam path.
    cache_seeded: HashSet<u64>,
    /// Throttle for re-probing disk `mod_ready` on pending mods from the game thread.
    last_disk_probe: Option<Instant>,
    /// Latest structured summary fed directly into [`crate::join::on_mod_summary`].
    last_summary: Option<ModSyncSummary>,
}
unsafe impl Send for Install {}

pub enum Progress {
    Waiting { ready: usize, downloaded: usize, bytes: u64, unpacking: bool },
    Ready { seconds: f64 },
    Failed(String),
}

/// Live download/unpack state of an active `modsync` batch, read by `tiny_overlay/strip`
/// and `mod_panel` so Tiny displays real bytes, speed, and unpack progress on one panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DownloadProgress {
    /// Mods fully unpacked and ready on disk (or reported ready by Steam).
    pub ready: usize,
    /// Mods downloaded so far (`>= ready` while SteamCMD downloads/unpacks).
    pub downloaded: usize,
    /// Total mods required by this server.
    pub total: usize,
    /// Exact bytes downloaded so far across SteamCMD `downloads/`/`temp/`/`content/` or Steam.
    pub bytes: u64,
    /// True while SteamCMD has finished downloading and is unpacking `.z` trees into `Content/Mods`.
    pub unpacking: bool,
}

static LIVE_PROGRESS: Mutex<Option<DownloadProgress>> = Mutex::new(None);
static LIVE_SUMMARY: Mutex<Option<ModSyncSummary>> = Mutex::new(None);

pub fn download_progress() -> Option<DownloadProgress> {
    LIVE_PROGRESS.lock().ok().and_then(|g| *g)
}

pub fn live_summary() -> Option<ModSyncSummary> {
    LIVE_SUMMARY.lock().ok().and_then(|g| g.clone())
}

pub fn is_downloading() -> bool {
    LIVE_PROGRESS.lock().ok().is_some_and(|g| g.is_some())
        || LIVE_SUMMARY.lock().ok().is_some_and(|g| g.is_some())
}

pub(crate) fn clear_live_progress() {
    if let Ok(mut g) = LIVE_PROGRESS.lock() {
        *g = None;
    }
    if let Ok(mut g) = LIVE_SUMMARY.lock() {
        *g = None;
    }
}

fn set_live_progress(p: Option<DownloadProgress>) {
    if let Ok(mut g) = LIVE_PROGRESS.lock() {
        *g = p;
    }
}

fn set_live_summary(s: Option<ModSyncSummary>) {
    if let Ok(mut g) = LIVE_SUMMARY.lock() {
        *g = s;
    }
}

/// Pure view of an active mod-sync batch used to project a typed [`ModSyncSummary`]
/// for [`crate::join::on_mod_summary`].
#[derive(Clone, Debug, Default)]
pub struct ModBatchView<'a> {
    pub mods: &'a [u64],
    pub ready_ids: Option<&'a HashSet<u64>>,
    pub wcdn_ids: &'a [u64],
    pub wcdn_bytes: u64,
    pub wcdn_failed: &'a [(u64, String)],
    pub anon_ids: &'a [u64],
    pub anon_bytes: u64,
    pub anon_unpacking: bool,
    pub anon_failed: &'a [(u64, String)],
    /// Per-mod Steam Workshop status: `(got_bytes, total_bytes, unpacking_locally, failed)`.
    pub steam_items: Option<&'a HashMap<u64, (u64, u64, bool, bool)>>,
}

/// Projects the active mod-sync batch (Workshop CDN, SteamCMD, Steam Workshop, or already ready)
/// into the single [`ModSyncSummary`] contract consumed by `JoinCoordinator::on_mod_summary()`.
pub fn build_mod_summary(view: &ModBatchView<'_>) -> ModSyncSummary {
    let has_steam = view.steam_items.is_some_and(|m| !m.is_empty());
    let batch_source = if !view.wcdn_ids.is_empty() {
        ModTransferSource::StreamOnDemand
    } else if !view.anon_ids.is_empty() {
        ModTransferSource::SteamCmd
    } else if has_steam {
        ModTransferSource::SteamWorkshop
    } else {
        ModTransferSource::AlreadyReady
    };

    let mut wcdn_bytes_assigned = false;
    let mut anon_bytes_assigned = false;
    let mut items = Vec::with_capacity(view.mods.len());
    let mut ready = 0u32;

    for &id in view.mods {
        let in_wcdn = view.wcdn_ids.contains(&id);
        let in_anon = view.anon_ids.contains(&id);
        let steam = view.steam_items.and_then(|m| m.get(&id).copied());
        let source = if in_wcdn {
            ModTransferSource::StreamOnDemand
        } else if in_anon {
            ModTransferSource::SteamCmd
        } else if steam.is_some() {
            ModTransferSource::SteamWorkshop
        } else {
            ModTransferSource::AlreadyReady
        };

        let mut bytes_done = 0u64;
        let mut bytes_total = None;
        let mut error = None;

        if in_wcdn && !wcdn_bytes_assigned {
            bytes_done = view.wcdn_bytes;
            wcdn_bytes_assigned = true;
        } else if in_anon && !anon_bytes_assigned {
            bytes_done = view.anon_bytes;
            anon_bytes_assigned = true;
        }

        let phase = if let Some((_, why)) = view.wcdn_failed.iter().find(|(mid, _)| *mid == id) {
            error = Some(why.clone());
            ModItemPhase::Failed
        } else if let Some((_, why)) = view.anon_failed.iter().find(|(mid, _)| *mid == id) {
            error = Some(why.clone());
            ModItemPhase::Failed
        } else if view.ready_ids.is_some_and(|r| r.contains(&id)) {
            ready += 1;
            ModItemPhase::Ready
        } else if in_wcdn {
            ModItemPhase::Downloading
        } else if in_anon {
            if view.anon_unpacking {
                ModItemPhase::Unpacking
            } else {
                ModItemPhase::Downloading
            }
        } else if let Some((got, total, unp, failed)) = steam {
            bytes_done = got;
            bytes_total = (total > 0).then_some(total);
            if failed {
                ModItemPhase::Failed
            } else if unp {
                ModItemPhase::Unpacking
            } else {
                ModItemPhase::Downloading
            }
        } else {
            ModItemPhase::Queued
        };

        items.push(ModItemProgress {
            id,
            title: String::new(),
            source,
            phase,
            bytes_done,
            bytes_total,
            error,
        });
    }

    ModSyncSummary {
        ready,
        total: items.len() as u32,
        source: batch_source,
        items,
    }
}

/// Candidate Steam `steamapps` folders derived from `ShooterGame\Binaries\Win64` (5 ancestors
/// up -> `<SteamLib>\steamapps`) plus the default primary Steam install fallback.
pub fn workshop_steamapps_dirs(exe_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(steamapps) = exe_dir.ancestors().nth(5) {
        out.push(steamapps.to_path_buf());
    }
    let fallback = PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps");
    if !out
        .iter()
        .any(|p| p.to_string_lossy().eq_ignore_ascii_case(&fallback.to_string_lossy()))
    {
        out.push(fallback);
    }
    out
}

fn find_workshop_mod_dir(exe_dir: &Path, id: u64) -> Option<(PathBuf, PathBuf)> {
    let id_s = id.to_string();
    for steamapps in workshop_steamapps_dirs(exe_dir) {
        let mod_dir = steamapps.join("workshop").join("content").join("346110").join(&id_s);
        if mod_dir.join("WindowsNoEditor").join("mod.info").is_file()
            || mod_dir.join("LinuxNoEditor").join("mod.info").is_file()
        {
            return Some((steamapps, mod_dir));
        }
    }
    None
}

fn has_active_steam_download(steamapps: &Path, id: u64) -> bool {
    let dl_dir = steamapps
        .join("workshop")
        .join("downloads")
        .join("346110")
        .join(id.to_string());
    std::fs::read_dir(dl_dir).is_ok_and(|mut it| it.next().is_some())
}

fn workshop_tree_fingerprint(mod_dir: &Path) -> Option<(usize, u64, u64)> {
    let src = ["WindowsNoEditor", "LinuxNoEditor"]
        .iter()
        .map(|d| mod_dir.join(d))
        .find(|p| p.join("mod.info").is_file())?;
    let info_len = std::fs::metadata(src.join("mod.info")).ok()?.len();
    let mut files = 0usize;
    let mut total_bytes = 0u64;
    let mut stack = vec![src];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".tmp") || name.ends_with(".part") {
                return None;
            }
            let ft = entry.file_type().ok()?;
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                files += 1;
                total_bytes = total_bytes.saturating_add(entry.metadata().ok()?.len());
            }
        }
    }
    Some((files, total_bytes, info_len))
}

fn mods_dir() -> Option<PathBuf> {
    anon::mods_dir_for(&crate::exe_dir())
}

pub fn local_mod_installed_in(mods_dir: &Path, id: u64) -> bool {
    mods_dir.join(format!("{id}.mod")).is_file()
        && mods_dir.join(id.to_string()).join("mod.info").is_file()
}

fn local_mod_installed(id: u64) -> bool {
    mods_dir().is_some_and(|d| local_mod_installed_in(&d, id))
}

pub use steam_content::modcache::AdvertisedMod;

/// True when the wanted mod is already usable locally (Stage 59): a complete
/// pair whose descriptor GUID matches the server's advertised hash. An empty
/// hash (live adds carry ids only) falls back to presence. Pure disk reads —
/// a repeat join with unchanged mods takes this path and downloads nothing.
pub fn mod_ready_in(mods_dir: &Path, want: &AdvertisedMod) -> bool {
    local_mod_installed_in(mods_dir, want.id)
        && steam_content::modcache::version_ok(
            &want.hash,
            steam_content::modcache::mods_dir_guid(mods_dir, want.id).as_deref(),
        )
}

fn mod_ready(want: &AdvertisedMod) -> bool {
    mods_dir().is_some_and(|d| mod_ready_in(&d, want))
}

impl Install {
    /// Asks Steam for every mod in `mods` (already installed ones come back ready), or,
    /// with ARK not installed in Steam, starts an anonymous SteamCMD run for the missing ones.
    /// `wanted` carries each mod's advertised GUID hash (Stage 59): only a mod
    /// absent or at the wrong version is fetched, and the persistent mod cache
    /// serves a previously fetched version before any network. Newly landed
    /// pairs seed that cache for later folders and joins.
    pub fn start(mods: Vec<u64>, wanted: Vec<AdvertisedMod>) -> Result<Install, String> {
        let subsystem = subsystem().ok_or("no online subsystem")?;
        let syms = crate::symbols().ok_or("no symbols")?;
        let base = crate::exe_base();
        let addrs = |names: &[&str]| names.iter().filter_map(|n| syms.rva(n)).map(|r| base + r as usize).collect::<Vec<_>>();
        let (Some(sub), Some(stat)) = (vtable_fn(subsystem, &addrs(&SUBSCRIBE_IMPLS)), vtable_fn(subsystem, &addrs(&STATUS_IMPLS))) else {
            return Err("SubscribeAndInstall/GetModInstallStatus not in the subsystem's vtable".into());
        };
        let (subscribe, status): (Subscribe, Status) = unsafe { (std::mem::transmute(sub), std::mem::transmute(stat)) };
        let ark_in_steam = anon::ark_installed_in_steam();
        let mut ready_ids = HashSet::new();
        let mut missing = Vec::new();
        for w in &wanted {
            if builtin_mods::try_ensure_ready(w.id) || mod_ready(w) {
                ready_ids.insert(w.id);
            } else {
                missing.push(w.clone());
            }
        }
        let mut workshop_cdn = None;
        let mut anon = None;
        let mut steam_ids = Vec::new();
        if !missing.is_empty() && workshop_cdn::is_available() {
            // Tiny streaming install: mount missing Workshop mods directly from Valve's CDN
            // (no SteamCMD, no duplicate mod-cache copy; files materialize once as UE4 reads them).
            crate::log("modsync: Tiny streaming active — mounting missing Workshop mods directly from Valve CDN");
            workshop_cdn = mods_dir().map(|d| workshop_cdn::Job::spawn(missing, d));
        } else if !missing.is_empty() && anon::use_steamcmd(ark_in_steam, Duration::ZERO) {
            // Steam skips Workshop downloads for an app it has not installed; don't queue them there.
            // `anon::Job::spawn` restores any cached versions off the game thread before calling SteamCMD.
            crate::log("modsync: ARK is not installed in Steam, so Steam won't download Workshop mods");
            anon = mods_dir().map(|d| anon::Job::spawn(missing, d));
        } else if !missing.is_empty() {
            // Persistent mod cache (Stage 59): restore cached versions off the game thread
            // (through `anon::Job` which skips SteamCMD when all items are cached) and ask Steam
            // only for mods not in cache.
            let cache_root = steam_content::modcache::mod_cache_root();
            let mut cached = Vec::new();
            for w in missing {
                if steam_content::modcache::cache_pair_ready(&cache_root, w.id, &w.hash) {
                    cached.push(w);
                } else {
                    steam_ids.push(w.id);
                }
            }
            if !cached.is_empty() {
                anon = mods_dir().map(|d| anon::Job::spawn(cached, d));
            }
            for &id in &steam_ids {
                if !rejoin::ours(|| unsafe { subscribe(subsystem, id) }) {
                    crate::log(&format!("modsync: SubscribeAndInstall({id}) refused"));
                }
            }
        }
        if !steam_ids.is_empty() {
            crate::mod_panel::offer_ids(&steam_ids);
        }
        let now = Instant::now();
        Ok(Install {
            mods,
            wanted,
            subsystem,
            status,
            started: now,
            progress: (now, 0, ready_ids.len()),
            unpacks: HashMap::new(),
            did_unpack: false,
            ark_in_steam,
            workshop_cdn,
            anon,
            ready_ids,
            cache_seeded: HashSet::new(),
            last_disk_probe: None,
            last_summary: None,
        })
    }

    /// The anonymous run's verdict for `id`: `Some(true)` still working, `Some(false)`
    /// finished without it (the caller fails), `None` when the run does not cover `id`.
    fn anon_busy(&self, snap: Option<&anon::Snapshot>, id: u64) -> Option<bool> {
        let job = self.anon.as_ref().filter(|j| j.ids.contains(&id))?;
        let s = snap?;
        let _ = job;
        Some(!s.finished && s.elapsed < anon::LIMIT)
    }

    /// The anonymous run's failure, if it finished with one or ran past [`anon::LIMIT`].
    fn anon_failure(&mut self, snap: Option<&anon::Snapshot>) -> Option<String> {
        let s = snap?;
        if s.finished && !s.installed.is_empty() {
            self.did_unpack = true;
        }
        if let Some((id, why)) = s.failed.first() {
            return Some(format!("SteamCMD could not install mod {id}: {why}"));
        }
        (!s.finished && s.elapsed >= anon::LIMIT)
            .then(|| format!("SteamCMD still downloading after {} s ({} done)", anon::LIMIT.as_secs(), s.downloaded))
    }

    fn workshop_cdn_busy(&self, snap: Option<&workshop_cdn::Snapshot>, id: u64) -> Option<bool> {
        let _job = self.workshop_cdn.as_ref().filter(|j| j.ids.contains(&id))?;
        let s = snap?;
        Some(!s.finished && s.elapsed < workshop_cdn::LIMIT)
    }

    fn workshop_cdn_failure(&mut self, snap: Option<&workshop_cdn::Snapshot>) -> Option<String> {
        let s = snap?;
        if s.finished && !s.installed.is_empty() {
            self.did_unpack = true;
        }
        if let Some((id, why)) = s.failed.first() {
            return Some(format!("Workshop CDN could not mount mod {id}: {why}"));
        }
        (!s.finished && s.elapsed >= workshop_cdn::LIMIT).then(|| {
            format!(
                "Workshop CDN still mounting after {} s ({} done)",
                workshop_cdn::LIMIT.as_secs(),
                s.downloaded
            )
        })
    }

    fn seed_cache_async(&mut self, id: u64) {
        // Tiny keeps one unpacked copy in Content/Mods (materialized as read); never create mod-cache.
        if workshop_cdn::is_available() {
            return;
        }
        if !self.cache_seeded.insert(id) {
            return;
        }
        let Some(dir) = mods_dir() else { return };
        let root = steam_content::modcache::mod_cache_root();
        let _ = std::thread::Builder::new().name("ark-modcache-store".into()).spawn(move || {
            let _ = steam_content::modcache::store_cache_pair(&dir, id, &root);
        });
    }

    fn capture_summary(
        &mut self,
        wcdn_snap: Option<&workshop_cdn::Snapshot>,
        anon_snap: Option<&anon::Snapshot>,
        steam_items: &HashMap<u64, (u64, u64, bool, bool)>,
    ) -> ModSyncSummary {
        let wcdn_ids = self.workshop_cdn.as_ref().map_or(&[][..], |j| j.ids.as_slice());
        let anon_ids = self.anon.as_ref().map_or(&[][..], |j| j.ids.as_slice());
        let summary = build_mod_summary(&ModBatchView {
            mods: &self.mods,
            ready_ids: Some(&self.ready_ids),
            wcdn_ids,
            wcdn_bytes: wcdn_snap.map_or(0, |s| s.bytes),
            wcdn_failed: wcdn_snap.map_or(&[][..], |s| s.failed.as_slice()),
            anon_ids,
            anon_bytes: anon_snap.map_or(0, |s| s.bytes),
            anon_unpacking: anon_snap.is_some_and(|s| s.unpacking),
            anon_failed: anon_snap.map_or(&[][..], |s| s.failed.as_slice()),
            steam_items: Some(steam_items),
        });
        self.last_summary = Some(summary.clone());
        summary
    }

    pub fn last_summary(&self) -> Option<ModSyncSummary> {
        self.last_summary.clone()
    }

    pub fn poll(&mut self) -> Progress {
        let now = Instant::now();
        let (mut ready, mut any_unpacking) = (0usize, false);
        let mut steam_items: HashMap<u64, (u64, u64, bool, bool)> = HashMap::new();
        let wcdn_snap = self.workshop_cdn.as_ref().map(|j| j.snapshot());
        if let Some(why) = self.workshop_cdn_failure(wcdn_snap.as_ref()) {
            let _ = self.capture_summary(wcdn_snap.as_ref(), None, &steam_items);
            return Progress::Failed(why);
        }
        if let Some(s) = wcdn_snap.as_ref() {
            for &id in &s.installed {
                if self.ready_ids.insert(id) {
                    self.did_unpack = true;
                }
            }
        }
        let anon_snap = self.anon.as_ref().map(|j| j.snapshot());
        if let Some(why) = self.anon_failure(anon_snap.as_ref()) {
            let _ = self.capture_summary(wcdn_snap.as_ref(), anon_snap.as_ref(), &steam_items);
            return Progress::Failed(why);
        }
        if let Some(s) = anon_snap.as_ref() {
            for &id in &s.installed {
                if self.ready_ids.insert(id) {
                    self.did_unpack = true;
                    self.cache_seeded.insert(id); // anon::Job seeds the cache off-thread.
                }
            }
        }
        let probe_disk = self.last_disk_probe.is_none_or(|t| now.duration_since(t) >= UNPACK_POLL_INTERVAL)
            || anon_snap.as_ref().is_some_and(|s| s.finished)
            || wcdn_snap.as_ref().is_some_and(|s| s.finished);
        if probe_disk {
            self.last_disk_probe = Some(now);
        }
        let mut on_steam = Vec::new();
        // Anonymous SteamCMD / Workshop CDN bytes for the progress line: `GetModInstallStatus`
        // stays 0 for Tiny fetches.
        let bg_bytes = wcdn_snap.as_ref().map_or(0, |s| s.bytes) + anon_snap.as_ref().map_or(0, |s| s.bytes);
        let mut bytes = bg_bytes;
        for &id in &self.mods.clone() {
            if self.ready_ids.contains(&id) {
                ready += 1;
                continue;
            }
            match self.workshop_cdn_busy(wcdn_snap.as_ref(), id) {
                Some(true) => {
                    any_unpacking = true;
                    continue;
                }
                Some(false) => {
                    return Progress::Failed(format!("Workshop CDN finished without mounting mod {id}"));
                }
                None => {}
            }
            if probe_disk {
                let want = self
                    .wanted
                    .iter()
                    .find(|w| w.id == id)
                    .cloned()
                    .unwrap_or_else(|| AdvertisedMod::bare(id));
                if mod_ready(&want) {
                    if self.unpacks.remove(&id).is_some_and(|t| t.job.is_some()) {
                        self.did_unpack = true;
                    }
                    self.ready_ids.insert(id);
                    self.seed_cache_async(id);
                    ready += 1;
                    continue;
                }
            }
            match self.anon_busy(anon_snap.as_ref(), id) {
                Some(true) => {
                    any_unpacking = true;
                    continue;
                }
                Some(false) => return Progress::Failed(format!("SteamCMD finished without installing mod {id}")),
                None => {}
            }
            let (mut st, mut got, mut total) = (0i32, 0u64, 0u64);
            unsafe { (self.status)(self.subsystem, id, &mut st, &mut got, &mut total) };
            let on_steam_path = self.anon.as_ref().is_none_or(|j| !j.ids.contains(&id))
                && self.workshop_cdn.as_ref().is_none_or(|j| !j.ids.contains(&id));
            if on_steam_path {
                bytes += got;
            }
            if st == IS_READY {
                self.ready_ids.insert(id);
                ready += 1;
                continue;
            }
            if st == IS_FAILED {
                if on_steam_path {
                    steam_items.insert(id, (got, total, false, true));
                }
                let _ = self.capture_summary(wcdn_snap.as_ref(), anon_snap.as_ref(), &steam_items);
                return Progress::Failed(format!("Steam failed to install mod {id}"));
            }
            on_steam.push(id);
            let unpacking_now = self.unpacks.get(&id).is_some_and(|t| t.job.is_some());
            if on_steam_path {
                steam_items.insert(id, (got, total, unpacking_now, false));
            }

            let tracker = self.unpacks.entry(id).or_default();
            if let Some(job) = tracker.job.clone() {
                let state = job.lock().ok().map(|g| match &*g {
                    UnpackState::Pending => Ok(None),
                    UnpackState::Done(n) => Ok(Some(*n)),
                    UnpackState::Err(e) => Err(e.clone()),
                });
                match state {
                    Some(Ok(None)) => {
                        any_unpacking = true;
                        continue;
                    }
                    Some(Ok(Some(_files))) => {
                        tracker.job = None;
                        self.did_unpack = true;
                        if local_mod_installed(id) {
                            ready += 1;
                            continue;
                        }
                        // Unexpected: unpack returned Ok but files aren't visible yet; retry below.
                        tracker.retries += 1;
                        if tracker.retries >= UNPACK_MAX_RETRIES {
                            return Progress::Failed(format!(
                                "unpacked Workshop mod {id} but Content/Mods/{id}.mod is missing"
                            ));
                        }
                        tracker.retry_after = Some(now + UNPACK_RETRY_BACKOFF);
                        tracker.stable_sig = None;
                        any_unpacking = true;
                        continue;
                    }
                    Some(Err(msg)) => {
                        tracker.job = None;
                        tracker.retries += 1;
                        if tracker.retries >= UNPACK_MAX_RETRIES {
                            return Progress::Failed(format!(
                                "failed to unpack Workshop mod {id} after {} attempts: {msg}",
                                tracker.retries
                            ));
                        }
                        crate::log(&format!(
                            "modsync: unpack of mod {id} failed (attempt {}/{}): {msg}; retrying in {} s",
                            tracker.retries,
                            UNPACK_MAX_RETRIES,
                            UNPACK_RETRY_BACKOFF.as_secs()
                        ));
                        tracker.retry_after = Some(now + UNPACK_RETRY_BACKOFF);
                        tracker.stable_sig = None;
                        any_unpacking = true;
                        continue;
                    }
                    None => {
                        any_unpacking = true;
                        continue;
                    }
                }
            }

            if tracker.retry_after.is_some_and(|until| now < until) {
                any_unpacking = true;
                continue;
            }
            if tracker.last_probe.is_some_and(|t| now.duration_since(t) < UNPACK_POLL_INTERVAL) {
                continue;
            }
            tracker.last_probe = Some(now);

            let exe_dir = crate::exe_dir();
            let Some((steamapps, mod_dir)) = find_workshop_mod_dir(&exe_dir, id) else {
                tracker.stable_sig = None;
                continue;
            };
            if has_active_steam_download(&steamapps, id) {
                tracker.stable_sig = None;
                continue;
            }
            let Some(sig) = workshop_tree_fingerprint(&mod_dir) else {
                tracker.stable_sig = None;
                continue;
            };
            let stable_since = match tracker.stable_sig {
                Some((prev, since)) if prev == sig => since,
                _ => {
                    tracker.stable_sig = Some((sig, now));
                    now
                }
            };
            let steam_done = total > 0 && got >= total;
            let stable_ready = now.duration_since(stable_since) >= UNPACK_STABLE_DELAY;
            if !(steam_done || stable_ready) {
                continue;
            }
            let Some(dst_mods_dir) = mods_dir() else {
                continue;
            };
            let state = Arc::new(Mutex::new(UnpackState::Pending));
            tracker.job = Some(Arc::clone(&state));
            tracker.retry_after = None;
            any_unpacking = true;
            if let Some(entry) = steam_items.get_mut(&id) {
                entry.2 = true;
            }
            std::thread::spawn(move || {
                let t0 = Instant::now();
                let res = unpack_workshop_mod(&mod_dir, &dst_mods_dir, id);
                let ms = t0.elapsed().as_millis();
                if let Ok(mut g) = state.lock() {
                    match res {
                        Ok(files) => {
                            crate::log(&format!(
                                "modsync: unpacked Workshop mod {id} ({files} files) in-game in {ms} ms"
                            ));
                            *g = UnpackState::Done(files);
                        }
                        Err(err) => {
                            *g = UnpackState::Err(err);
                        }
                    }
                }
            });
        }
        let _ = self.capture_summary(wcdn_snap.as_ref(), anon_snap.as_ref(), &steam_items);
        if ready == self.mods.len() {
            return Progress::Ready { seconds: self.started.elapsed().as_secs_f64() };
        }
        if any_unpacking || bytes != self.progress.1 || ready != self.progress.2 {
            self.progress = (now, bytes, ready);
        } else if self.workshop_cdn.is_none()
            && self.anon.is_none()
            && !on_steam.is_empty()
            && anon::use_steamcmd(self.ark_in_steam, self.progress.0.elapsed())
        {
            crate::log(&format!("modsync: Steam delivered nothing for {} s; switching to SteamCMD", self.progress.0.elapsed().as_secs()));
            // Same wanted list (with hashes), filtered to what Steam missed.
            let fallback: Vec<AdvertisedMod> = on_steam
                .iter()
                .map(|&id| {
                    self.wanted
                        .iter()
                        .find(|w| w.id == id)
                        .cloned()
                        .unwrap_or_else(|| AdvertisedMod::bare(id))
                })
                .collect();
            self.anon = mods_dir().map(|d| anon::Job::spawn(fallback, d));
            self.progress = (now, bytes, ready);
        } else if self.progress.0.elapsed() >= STALL {
            return Progress::Failed(format!(
                "no download progress for {} s ({ready}/{} ready)",
                STALL.as_secs(),
                self.mods.len()
            ));
        }
        let bg_downloaded = wcdn_snap.as_ref().map_or(0, |s| s.downloaded)
            + anon_snap.as_ref().map_or(0, |s| s.downloaded);
        let bg_total = self.workshop_cdn.as_ref().map_or(0, |j| j.ids.len())
            + self.anon.as_ref().map_or(0, |j| j.ids.len());
        let pre_ready = self.mods.len().saturating_sub(bg_total);
        let downloaded = ready.max((pre_ready + bg_downloaded).min(self.mods.len()));
        let unpacking = anon_snap.as_ref().is_some_and(|s| s.unpacking);
        Progress::Waiting { ready, downloaded, bytes, unpacking }
    }
}

pub fn join(ids: &[u64]) -> String {
    ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
}

/// The default online subsystem (Steam, or Steam+EOS).
pub fn subsystem() -> Option<*mut c_void> {
    let syms = crate::symbols()?;
    let get: GetSubsystem = unsafe { std::mem::transmute(crate::exe_base() + syms.rva(SYM_GET_SUBSYSTEM)? as usize) };
    let none = 0u64; // NAME_None: the default subsystem.
    let s = unsafe { get(&none) };
    (!s.is_null()).then_some(s)
}

struct Sync {
    server: SocketAddrV4,
    mods: Vec<u64>,
    wanted: Vec<AdvertisedMod>,
    install: Option<Install>,
    last_logged: (u64, usize),
}

static STATE: Mutex<Option<Sync>> = Mutex::new(None);

/// What a background lookup found out about a server before joining it.
#[derive(Clone)]
pub enum Lookup {
    Pending,
    /// The server answered on its Query Port.
    Ready(Server),
    /// No answer: join with the address as given and let the server say what's wrong.
    Unreachable,
}

#[derive(Clone)]
pub struct Server {
    /// The join address with the host name resolved, query options kept.
    pub resolved: String,
    pub game: SocketAddrV4,
    pub mods: Vec<u64>,
    /// Mods with advertised GUID hashes, same order as `mods` (Stage 59).
    pub advertised: Vec<AdvertisedMod>,
    pub owning_id: Option<u64>,
    /// Payload version advertised by our server in A2S_RULES (`ARKPAYLOAD_i`), if any.
    pub wanted_payload: Option<u64>,
}

type Slot = Arc<Mutex<Lookup>>;
static LOOKUPS: Mutex<Vec<((String, u16), Slot)>> = Mutex::new(Vec::new());

/// Drops any cached answer for `addr` (e.g. server handover: a new server process gets a
/// new Steam ID, so the old server's answer must never be reused).
pub fn forget(addr: &str, qport: u16) {
    let resolved = resolve(addr);
    let ip = resolved.split('?').next().and_then(|hp| hp.parse::<SocketAddrV4>().ok());
    if let Ok(mut all) = LOOKUPS.lock() {
        all.retain(|(k, _)| *k != (addr.to_string(), qport));
    }
    if let Ok(mut good) = LAST_GOOD.lock() {
        good.retain(|(k, s)| *k != (addr.to_string(), qport) && ip.map_or(true, |g| s.game != g));
    }
}

/// Asks `addr` again: a website click or a reconnect reads the server's current Steam ID
/// and mods instead of an earlier lookup's (the ID changes when the server restarts).
pub fn refresh(addr: &str, qport: u16) {
    if let Ok(mut all) = LOOKUPS.lock() {
        all.retain(|(k, _)| *k != (addr.to_string(), qport));
    }
    let _ = lookup(addr, qport);
}

/// The last answer each server gave. A rejoin whose fresh query gets no reply (seen while
/// the server list floods the network) uses it: the Steam ID only changes on a server restart.
static LAST_GOOD: Mutex<Vec<((String, u16), Server)>> = Mutex::new(Vec::new());

/// What `addr` answered last time, for a rejoin that shouldn't wait on a new answer.
pub fn last_good(addr: &str, qport: u16) -> Option<Server> {
    let key = (addr.to_string(), qport);
    LAST_GOOD.lock().ok()?.iter().find(|(k, _)| *k == key).map(|(_, s)| s.clone())
}

/// The newest Steam ID the server at `game` gave, read when the engine asks for the join
/// ticket (a round trip after `open`), so a join that started on an earlier answer signs
/// for the ID the refresh just brought back.
pub fn owner_of(game: SocketAddrV4) -> Option<u64> {
    LAST_GOOD.lock().ok()?.iter().rev().find(|(_, s)| s.game == game).and_then(|(_, s)| s.owning_id)
}

/// The server at `addr` (`host:port[?options]`, or `host:0` to resolve the game port
/// from A2S_INFO on `qport`), looked up once per address on a background thread;
/// `Pending` until it answers or gives up (a few seconds).
pub fn lookup(addr: &str, qport: u16) -> Lookup {
    let key = (addr.to_string(), qport);
    let Ok(mut all) = LOOKUPS.lock() else { return Lookup::Unreachable };
    if let Some(i) = all.iter().position(|(k, _)| *k == key) {
        let found = all[i].1.lock().map(|l| l.clone()).unwrap_or(Lookup::Unreachable);
        // A lost UDP reply must not stick: the next join attempt asks again.
        if matches!(found, Lookup::Unreachable) {
            all.remove(i);
        }
        return found;
    }
    let slot: Slot = Arc::new(Mutex::new(Lookup::Pending));
    all.push((key, slot.clone()));
    let addr = addr.to_string();
    std::thread::spawn(move || {
        let mut found = query(&addr, qport);
        if let Ok(mut good) = LAST_GOOD.lock() {
            let key = (addr.clone(), qport);
            match &found {
                Lookup::Ready(s) => {
                    good.retain(|(k, _)| *k != key);
                    good.push((key, s.clone()));
                }
                Lookup::Unreachable => {
                    if let Some((_, s)) = good.iter().find(|(k, _)| *k == key) {
                        crate::log(&format!("modsync: {addr} gave no answer; using its last answer (Steam ID {:?})", s.owning_id));
                        found = Lookup::Ready(s.clone());
                    }
                }
                Lookup::Pending => {}
            }
        }
        if let Ok(mut l) = slot.lock() {
            *l = found;
        }
    });
    Lookup::Pending
}

fn query(addr: &str, qport: u16) -> Lookup {
    let resolved = resolve(addr);
    let Some(mut game) = resolved.split('?').next().and_then(|hp| hp.parse::<SocketAddrV4>().ok()) else {
        crate::log(&format!("modsync: can't resolve {}", addr.split('?').next().unwrap_or("")));
        return Lookup::Unreachable;
    };
    let q = SocketAddrV4::new(*game.ip(), qport);
    let (info, rules) = ask(q);
    // No A2S_INFO or no Steam ID yet (e.g. a server right after handover): retry instead of
    // opening with a missing/stale login ticket that the server refuses.
    let Some(info) = info.filter(|i| i.owning_id.is_some()) else {
        crate::log(&format!("modsync: {q} has no OWNINGID yet; retrying"));
        return Lookup::Unreachable;
    };
    let resolved = if game.port() == 0 {
        let Some(port) = info.game_port else {
            crate::log(&format!("modsync: {q} A2S_INFO gave no game port"));
            return Lookup::Unreachable;
        };
        game.set_port(port);
        match resolved.split_once('?') {
            Some((_, rest)) => format!("{game}?{rest}"),
            None => game.to_string(),
        }
    } else {
        resolved
    };
    // Rules lost but the server answered: its mods from the last answer, if any.
    let (mods, advertised, wanted_payload) = match rules {
        Some(r) => (r.mods, r.advertised, r.wanted_payload),
        None => {
            let prev = last_good(addr, qport);
            let adv = prev.as_ref().map(|s| s.advertised.clone()).unwrap_or_else(|| {
                crate::log(&format!("modsync: {q} sent no rules; joining without a mod check"));
                vec![]
            });
            let ids: Vec<u64> = adv.iter().map(|m| m.id).collect();
            (ids, adv, prev.and_then(|s| s.wanted_payload))
        }
    };
    let owning_id = info.owning_id;
    if let Some(wanted) = wanted_payload {
        let cur = crate::host::payload_version();
        if wanted > cur {
            crate::log(&format!("modsync: payload mismatch for {game} — have v{cur}, server wants v{wanted}"));
            crate::hud::activity::push_local(
                crate::hud::activity::ActivityKind::Payload,
                crate::hud::activity::ActivityState::Active,
                15_000,
                &format!("Payload mismatch: have v{cur}, server wants v{wanted} — updating OpenARK to v{wanted}..."),
            );
        }
    }
    Lookup::Ready(Server { resolved, game, mods, advertised, owning_id, wanted_payload })
}

/// `addr` with its host name replaced by the IPv4 address, query options kept.
fn resolve(addr: &str) -> String {
    use std::net::{SocketAddr, ToSocketAddrs};
    let (host_port, rest) = match addr.split_once('?') {
        Some((hp, q)) => (hp, Some(q)),
        None => (addr, None),
    };
    let ip = host_port.to_socket_addrs().ok().and_then(|mut it| it.find(|a| matches!(a, SocketAddr::V4(_)))).map(|a| a.to_string());
    match (ip, rest) {
        (Some(ip), Some(q)) => format!("{ip}?{q}"),
        (Some(ip), None) => ip,
        (None, _) => addr.to_string(),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct A2sInfo {
    pub owning_id: Option<u64>,
    pub game_port: Option<u16>,
}

/// Parses an A2S_INFO reply (`FF FF FF FF 'I' ...`) for the server's Steam ID
/// (`OWNINGID:` in EDF keywords) and game port (binary EDF `0x80` port, or `P2PPORT:` fallback).
pub fn parse_a2s_info(reply: &[u8]) -> Option<A2sInfo> {
    if reply.len() < 7 || reply[0..4] != [0xFF, 0xFF, 0xFF, 0xFF] || reply[4] != b'I' {
        return None;
    }
    // Skip header (5), protocol (1), 4 NUL-terminated strings (name, map, folder, game),
    // u16 appid (2), 7 fixed bytes (players, max, bots, type, env, vis, vac),
    // and 1 NUL-terminated version string.
    let mut i = 6usize;
    for _ in 0..4 {
        let nul = reply.get(i..)?.iter().position(|&b| b == 0)?;
        i += nul + 1;
    }
    i = i.checked_add(2 + 7)?;
    let nul = reply.get(i..)?.iter().position(|&b| b == 0)?;
    i += nul + 1;

    let mut game_port = None;
    if let Some(&edf) = reply.get(i) {
        i += 1;
        if (edf & 0x80) != 0 && i + 2 <= reply.len() {
            let p = u16::from_le_bytes([reply[i], reply[i + 1]]);
            if p != 0 {
                game_port = Some(p);
            }
        }
    }

    let text = String::from_utf8_lossy(reply);
    let owning_id = text.find("OWNINGID:").and_then(|pos| {
        text[pos + "OWNINGID:".len()..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()
            .ok()
    });
    if game_port.is_none() {
        game_port = text.find("P2PPORT:").and_then(|pos| {
            text[pos + "P2PPORT:".len()..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .ok()
        });
    }
    Some(A2sInfo { owning_id, game_port })
}

/// A2S_INFO (Steam ID, game port) and A2S_RULES (mods) from `q`, asked together over one
/// socket and resent every `RESEND` until both answer or `GIVE_UP`. UDP replies get dropped
/// while the server list floods the network; one socket keeps one route open, and asking
/// both at once costs one round trip instead of two in a row.
fn ask(q: SocketAddrV4) -> (Option<A2sInfo>, Option<A2sRules>) {
    let t0 = Instant::now();
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return (None, None) };
    let mut info_req: Vec<u8> = vec![0xFF, 0xFF, 0xFF, 0xFF, 0x54];
    info_req.extend_from_slice(b"Source Engine Query\0");
    let mut rules_req = [0xFF, 0xFF, 0xFF, 0xFF, b'V', 0xFF, 0xFF, 0xFF, 0xFF];
    let (mut info, mut rules, mut sends) = (None::<A2sInfo>, None::<A2sRules>, 0);
    let mut split = steam_content::a2s::Split::default();
    let mut buf = [0u8; 8192];
    let info_ready = |i: &Option<A2sInfo>| i.as_ref().is_some_and(|x| x.owning_id.is_some());
    while (!info_ready(&info) || rules.is_none()) && t0.elapsed() < GIVE_UP {
        if !info_ready(&info) {
            let _ = sock.send_to(&info_req, q);
        }
        if rules.is_none() {
            let _ = sock.send_to(&rules_req, q);
        }
        sends += 1;
        let resend_at = Instant::now() + RESEND;
        while !info_ready(&info) || rules.is_none() {
            let left = resend_at.saturating_duration_since(Instant::now());
            if left.is_zero() || sock.set_read_timeout(Some(left)).is_err() {
                break;
            }
            let Ok((n, from)) = sock.recv_from(&mut buf) else { break };
            if from != std::net::SocketAddr::V4(q) || n < 5 {
                continue;
            }
            // A rules reply too big for one packet (a server advertising many mods).
            if buf[..4] == steam_content::a2s::SPLIT_HEADER {
                if let steam_content::a2s::Feed::Complete(full) = split.feed(&buf[..n]) {
                    if full.get(4) == Some(&b'E') {
                        rules = Some(parse_rules_ext(&full));
                    }
                }
                continue;
            }
            match buf[4] {
                // A challenge: both requests go again with it, now.
                0x41 if n >= 9 => {
                    info_req.truncate(25);
                    info_req.extend_from_slice(&buf[5..9]);
                    rules_req[5..9].copy_from_slice(&buf[5..9]);
                    if !info_ready(&info) {
                        let _ = sock.send_to(&info_req, q);
                    }
                    if rules.is_none() {
                        let _ = sock.send_to(&rules_req, q);
                    }
                }
                b'I' => info = parse_a2s_info(&buf[..n]),
                b'E' => rules = Some(parse_rules_ext(&buf[..n])),
                _ => {}
            }
        }
    }
    let took = t0.elapsed().as_secs_f32();
    if !info_ready(&info) || rules.is_none() || sends > 1 {
        crate::log(&format!(
            "modsync: {q} answered info={} owner={} rules={} after {sends} sends ({took:.1} s)",
            info.is_some(),
            info.as_ref().and_then(|i| i.owning_id).is_some(),
            rules.is_some()
        ));
    }
    (info, rules)
}

const RESEND: Duration = Duration::from_millis(300);
const GIVE_UP: Duration = Duration::from_secs(5);

#[derive(Debug, Default, PartialEq, Eq)]
pub struct A2sRules {
    pub mods: Vec<u64>,
    /// Each mod with its advertised GUID hash (Stage 59), in load order.
    pub advertised: Vec<AdvertisedMod>,
    pub wanted_payload: Option<u64>,
}

/// Parses mod ids (in load order, `MOD0_s` first) and optional advertised client payload
/// version (`ARKPAYLOAD_i`) from an A2S_RULES reply.
pub fn parse_rules_ext(reply: &[u8]) -> A2sRules {
    if reply.len() < 7 || reply[4] != b'E' {
        return A2sRules::default();
    }
    let parts: Vec<&[u8]> = reply[7..].split(|&b| b == 0).collect();
    let mut mods: Vec<(usize, AdvertisedMod)> = Vec::new();
    let mut wanted_payload = None;
    for kv in parts.chunks_exact(2) {
        let Ok(k) = std::str::from_utf8(kv[0]) else { continue };
        let Ok(v) = std::str::from_utf8(kv[1]) else { continue };
        if k.eq_ignore_ascii_case(crate::ue::win::ARKPAYLOAD_I_KEY)
            || k.eq_ignore_ascii_case(crate::ue::win::ARKPAYLOAD_S_KEY)
        {
            if let Ok(ver) = v.trim().trim_start_matches('v').parse::<u64>() {
                if ver > 0 {
                    wanted_payload = Some(ver);
                }
            }
            continue;
        }
        if let Some(n) = k.strip_prefix("MOD").and_then(|s| s.strip_suffix("_s")).and_then(|s| s.parse::<usize>().ok()) {
            let (id_s, hash) = v.split_once(':').unwrap_or((v, ""));
            if let Some(id) = id_s.parse::<u64>().ok().filter(|&id| id > 0) {
                mods.push((n, AdvertisedMod::new(id, hash)));
            }
        }
    }
    mods.sort_by_key(|(n, _)| *n);
    A2sRules {
        mods: mods.iter().map(|(_, m)| m.id).collect(),
        advertised: mods.into_iter().map(|(_, m)| m).collect(),
        wanted_payload,
    }
}

/// The mod ids in an A2S_RULES reply, in load order (`MOD0_s` first).
#[cfg(test)]
pub fn parse_rules(reply: &[u8]) -> Vec<u64> {
    parse_rules_ext(reply).mods
}

fn vtable_fn(obj: *mut c_void, impls: &[usize]) -> Option<usize> {
    let vt = unsafe { *(obj as *const *const usize) };
    (0..64).map(|i| unsafe { *vt.add(i) }).position(|f| impls.contains(&f)).map(|i| unsafe { *vt.add(i) })
}

/// True once the client has every mod `server` runs, or when Steam stopped delivering
/// (then the join goes ahead anyway). Called each game tick from the join until it says
/// true; the first call starts the downloads.
pub fn ready(server: &Server) -> bool {
    let Ok(mut g) = STATE.lock() else { return true };
    let mods = wanted_mods(&server.mods, &rejoin::extra_for(server.game));
    let wanted = wanted_advertised(&server.advertised, &rejoin::extra_for(server.game));
    if g.as_ref().is_none_or(|s| s.server != server.game || s.mods != mods || s.wanted != wanted) {
        let install = start(server.game, &mods, &wanted);
        *g = Some(Sync { server: server.game, mods, wanted, install, last_logged: (u64::MAX, 0) });
    }
    let s = g.as_mut().unwrap();
    let Some(install) = s.install.as_mut() else { return true };
    match install.poll() {
        Progress::Ready { seconds } => {
            if let Some(summary) = install.last_summary() {
                crate::join::on_mod_summary(summary);
            }
            set_live_progress(None);
            set_live_summary(None);
            crate::mod_panel::clear_offered();
            let mod_ids = install.mods.clone();
            let n = mod_ids.len();
            if install.did_unpack {
                if let Some(sub) = subsystem() {
                    crate::livemods::refresh_steam_workshop(sub);
                }
            }
            crate::log(&format!("modsync: all {n} server mods ready ({seconds:.1} s)"));
            crate::loadfix::invalidate_file_index();
            // Connecting takes seconds; the mods' files are opened meanwhile.
            crate::loadfix::trigger_mod_prewarm(&mod_ids);
            crate::diag::event("modsync_ready", &format!("all {n} server mods ready in {seconds:.1} s"), &format!("\"seconds\":{seconds:.1}"));
            s.install = None;
            true
        }
        Progress::Failed(why) => {
            if let Some(summary) = install.last_summary() {
                crate::join::on_mod_summary(summary);
            }
            set_live_progress(None);
            set_live_summary(None);
            crate::mod_panel::clear_offered();
            crate::log(&format!("modsync: {why}; joining anyway"));
            crate::diag::event("modsync_failed", &why, "");
            s.install = None;
            true
        }
        Progress::Waiting { ready, downloaded, bytes, unpacking } => {
            let total = install.mods.len();
            let mb = bytes / 1_048_576;
            let count_shown = if unpacking { ready } else { downloaded };
            set_live_progress(Some(DownloadProgress { ready, downloaded, total, bytes, unpacking }));
            if let Some(summary) = install.last_summary() {
                set_live_summary(Some(summary.clone()));
                crate::join::on_mod_summary(summary);
            }
            if (mb, count_shown) != s.last_logged {
                let verb = if unpacking { "unpacked" } else { "downloaded" };
                crate::log(&format!("modsync: {count_shown}/{total} mods {verb}, {mb} MB downloaded"));
                crate::diag::event("modsync_progress", &format!("{count_shown}/{total} {verb}, {mb} MB"), &format!("\"ready\":{ready},\"downloaded\":{downloaded},\"mb\":{mb}"));
                s.last_logged = (mb, count_shown);
            }
            false
        }
    }
}

/// The server's advertised mods in load order, then any mod an earlier join to it asked
/// for that the list left out ([`rejoin`]).
pub fn wanted_mods(advertised: &[u64], extra: &[u64]) -> Vec<u64> {
    let mut out = advertised.to_vec();
    out.extend(extra.iter().filter(|id| !advertised.contains(id)));
    out
}

/// The advertised mods with GUID hashes (Stage 59), plus hash-less extras an
/// earlier join asked for, in the same load order as [`wanted_mods`].
pub fn wanted_advertised(advertised: &[AdvertisedMod], extra: &[u64]) -> Vec<AdvertisedMod> {
    let mut out = advertised.to_vec();
    out.extend(extra.iter().filter(|id| !advertised.iter().any(|m| m.id == **id)).map(|&id| AdvertisedMod::bare(id)));
    out
}

fn start(game: SocketAddrV4, mods: &[u64], wanted: &[AdvertisedMod]) -> Option<Install> {
    if mods.is_empty() {
        crate::log(&format!("modsync: {game} runs no mods"));
        return None;
    }
    let list = join(mods);
    crate::log(&format!("modsync: {game} runs {} mods [{list}]; making sure they are installed", mods.len()));
    crate::diag::event("modsync_start", &list, "");
    Install::start(mods.to_vec(), wanted.to_vec()).map_err(|e| crate::log(&format!("modsync: {e}; joining without a mod check"))).ok()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod summary_tests {
    use super::*;

    #[test]
    fn build_mod_summary_projects_workshop_cdn_steamcmd_and_steam_workshop() {
        let ready = HashSet::from([101u64]);
        let wcdn_summary = build_mod_summary(&ModBatchView {
            mods: &[101, 202, 303],
            ready_ids: Some(&ready),
            wcdn_ids: &[101, 202, 303],
            wcdn_bytes: 256 * 1024,
            wcdn_failed: &[(303, "manifest 404".into())],
            ..Default::default()
        });
        assert_eq!(wcdn_summary.source, ModTransferSource::StreamOnDemand);
        assert_eq!(wcdn_summary.ready, 1);
        assert_eq!(wcdn_summary.total, 3);
        assert_eq!(wcdn_summary.items[0].phase, ModItemPhase::Ready);
        assert_eq!(wcdn_summary.items[1].phase, ModItemPhase::Downloading);
        assert_eq!(wcdn_summary.items[2].phase, ModItemPhase::Failed);
        assert_eq!(wcdn_summary.items[2].error.as_deref(), Some("manifest 404"));
        assert_eq!(wcdn_summary.items.iter().map(|i| i.bytes_done).sum::<u64>(), 256 * 1024);

        let mut steam_items = HashMap::new();
        steam_items.insert(404, (50_000, 100_000, false, false));
        steam_items.insert(505, (200_000, 200_000, true, false));
        let steam_summary = build_mod_summary(&ModBatchView {
            mods: &[404, 505],
            steam_items: Some(&steam_items),
            ..Default::default()
        });
        assert_eq!(steam_summary.source, ModTransferSource::SteamWorkshop);
        assert_eq!(steam_summary.items[0].phase, ModItemPhase::Downloading);
        assert_eq!(steam_summary.items[0].bytes_total, Some(100_000));
        assert_eq!(steam_summary.items[1].phase, ModItemPhase::Unpacking);
        assert_eq!(steam_summary.items.iter().map(|i| i.bytes_done).sum::<u64>(), 250_000);
    }
}

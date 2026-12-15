//! Anonymous SteamCMD fallback for [`super::Install`]: when Steam will not download a
//! Workshop item (ARK not installed in Steam, as with Tiny: Steam skips Workshop downloads
//! for uninstalled apps, `appworkshop_346110.acf` stays `NeedsDownload 1`), the payload runs
//! the same `+login anonymous +workshop_download_item` batch the installer runs at join
//! time (`steam_content::steamcmd`, shared with installer/) on a background thread and
//! unpacks each tree into this game's own `Content/Mods`.
//!
//! Measured 2026-12-13: a live add of S+ (731604991) on Tiny with ARK uninstalled waited
//! 180 s on `SubscribeAndInstall` with 0 bytes and the server aborted the mount.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// With ARK installed, how long Steam may sit at zero progress before SteamCMD takes over
/// (well under modsync's 180 s stall, so the fallback has time to finish).
pub const STEAM_GRACE: Duration = Duration::from_secs(45);
/// SteamCMD gives no byte progress, so a run is only bounded by this (S+ ~ 1 min).
pub const LIMIT: Duration = Duration::from_secs(15 * 60);

/// True when Steam can be expected to download Workshop items for ASE: the app has an
/// `appmanifest_346110.acf` with the FullyInstalled bit (4) set. Tiny players with ARK
/// uninstalled read false (no manifest, or `StateFlags 0`/`SizeOnDisk 0`).
pub fn ark_installed_in_steam() -> bool {
    steam_content::SteamRoot::discover()
        .and_then(|s| s.app_state(steam_content::ASE_APP_ID))
        .is_ok_and(|a| installed_flags(a.state_flags))
}

fn installed_flags(state_flags: u32) -> bool {
    state_flags & 4 != 0
}

/// Whether to stop waiting on Steam and fetch anonymously now.
pub fn use_steamcmd(ark_in_steam: bool, steam_idle: Duration) -> bool {
    !ark_in_steam || steam_idle >= STEAM_GRACE
}

/// `Content/Mods` of the running game: `<root>/ShooterGame/Binaries/Win64` ->
/// `<root>/ShooterGame/Content/Mods` (Tiny's own folder, never the Steam install).
pub fn mods_dir_for(exe_dir: &Path) -> Option<PathBuf> {
    let sg = exe_dir.parent()?.parent()?;
    Some(sg.join("Content").join("Mods"))
}

#[derive(Default)]
struct State {
    downloaded: usize,
    unpacking: bool,
    /// On-disk bytes of the SteamCMD trees so far (walked by the watcher thread across
    /// `downloads/`, `temp/`, and `content/`): SteamCMD gives no byte progress and the
    /// game's `GetModInstallStatus` reads 0 for anonymous downloads.
    bytes: u64,
    installed: Vec<u64>,
    failed: Vec<(u64, String)>,
    finished: bool,
}

/// Total size of every file under `dir` (0 when missing/unreadable).
fn dir_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&p) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(m) = e.metadata() {
                total += m.len();
            }
        }
    }
    total
}

/// Total bytes on disk across SteamCMD's staging (`downloads/`, `temp/`) and finished
/// (`content/`) trees for `ids`. Takes `max(content, downloads + temp)` per id so bytes
/// count live during download without double-counting when SteamCMD moves files to `content/`.
pub(crate) fn steamcmd_batch_bytes(dir: &Path, ids: &[u64]) -> u64 {
    let workshop = dir.join("steamapps").join("workshop");
    let dl_root = workshop.join("downloads").join("346110");
    let tmp_root = workshop.join("temp").join("346110");
    let mut total = 0u64;
    for &id in ids {
        let id_s = id.to_string();
        let content = dir_bytes(&steam_content::steamcmd::content_dir(dir, id));
        let staged = dir_bytes(&dl_root.join(&id_s)).saturating_add(dir_bytes(&tmp_root.join(&id_s)));
        total = total.saturating_add(content.max(staged));
    }
    // Include any top-level staging files SteamCMD writes directly inside `downloads/346110`.
    if let Ok(rd) = std::fs::read_dir(&dl_root) {
        for e in rd.flatten() {
            if let Ok(m) = e.metadata() {
                if m.is_file() {
                    total = total.saturating_add(m.len());
                }
            }
        }
    }
    total
}

/// Counts how many items in `ids` have newly completed in SteamCMD's `content/346110/<id>`
/// (excluding any id in `pre_existing` that already had a tree before SteamCMD started, and
/// any id with an active staging dir in `downloads/`). Windows SteamCMD block-buffers piped
/// stdout so `Success. Downloaded item` lines arrive late; watching newly-finished `content/`
/// trees lets the strip advance `1/8 -> 2/8 -> ...` in real time.
pub(crate) fn steamcmd_done_count(dir: &Path, ids: &[u64], pre_existing: &std::collections::HashSet<u64>) -> usize {
    let dl_root = dir.join("steamapps").join("workshop").join("downloads").join("346110");
    ids.iter()
        .filter(|&&id| {
            let active_dl = std::fs::read_dir(dl_root.join(id.to_string())).is_ok_and(|mut it| it.next().is_some());
            !pre_existing.contains(&id) && !active_dl && steam_content::steamcmd::tree_ready(dir, id)
        })
        .count()
}

/// One background SteamCMD batch + unpack.
pub struct Job {
    pub ids: Vec<u64>,
    _wanted: Vec<super::AdvertisedMod>,
    started: Instant,
    state: Arc<Mutex<State>>,
}

pub struct Snapshot {
    pub downloaded: usize,
    pub unpacking: bool,
    pub bytes: u64,
    pub installed: Vec<u64>,
    pub failed: Vec<(u64, String)>,
    pub finished: bool,
    pub elapsed: Duration,
}

impl Job {
    pub fn spawn(wanted: Vec<super::AdvertisedMod>, mods_dir: PathBuf) -> Job {
        let ids: Vec<u64> = wanted.iter().map(|w| w.id).collect();
        let state = Arc::new(Mutex::new(State::default()));
        let (st, thread_wanted, watcher_ids) = (state.clone(), wanted.clone(), ids.clone());
        crate::log(&format!("modsync: downloading [{}] anonymously with SteamCMD into {}", super::join(&ids), mods_dir.display()));
        std::thread::spawn(move || {
            let t0 = Instant::now();
            let dir = steam_content::steamcmd::steamcmd_dir();
            // Restore any already-cached mod versions off the game thread before invoking SteamCMD.
            let cache_root = steam_content::modcache::mod_cache_root();
            let mut installed = Vec::new();
            let mut to_download = Vec::new();
            for w in &thread_wanted {
                if steam_content::modcache::cache_pair_ready(&cache_root, w.id, &w.hash)
                    && steam_content::modcache::install_cache_pair(&cache_root, w.id, &w.hash, &mods_dir)
                {
                    crate::log(&format!("modsync: mod {} restored from the mod cache (version {}), no download", w.id, w.hash));
                    installed.push(w.id);
                    if let Ok(mut g) = st.lock() {
                        g.downloaded += 1;
                        g.installed.push(w.id);
                    }
                } else {
                    to_download.push(w.clone());
                }
            }
            if to_download.is_empty() {
                if let Ok(mut g) = st.lock() {
                    g.finished = true;
                }
                return;
            }
            let dl_ids: Vec<u64> = to_download.iter().map(|w| w.id).collect();
            let cached_count = installed.len();
            let pre_existing: std::collections::HashSet<u64> = dl_ids
                .iter()
                .copied()
                .filter(|&id| steam_content::steamcmd::tree_ready(&dir, id))
                .collect();
            // Byte & mod-count progress for the join overlay: SteamCMD streams no sizes and
            // block-buffers piped stdout on Windows, so walk downloads/, temp/, and content/
            // every 500 ms until the batch finishes.
            {
                let (sst, dirs, ids2, dl_ids2, pre2) = (st.clone(), dir.clone(), watcher_ids.clone(), dl_ids.clone(), pre_existing);
                std::thread::spawn(move || loop {
                    let total = steamcmd_batch_bytes(&dirs, &ids2);
                    let done = cached_count + steamcmd_done_count(&dirs, &dl_ids2, &pre2);
                    if let Ok(mut g) = sst.lock() {
                        if total > g.bytes {
                            g.bytes = total;
                        }
                        if done > g.downloaded {
                            g.downloaded = done;
                        }
                        if g.finished {
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(500));
                });
            }
            // Version-aware (Stage 59): a cached tree already at the advertised
            // GUID is reused with no SteamCMD run and no bytes.
            let versions: Vec<(u64, String)> = to_download.iter().map(|w| (w.id, w.hash.clone())).collect();
            let cb_done = std::sync::atomic::AtomicUsize::new(0);
            let trees = steam_content::steamcmd::download_batch_versions(&dir, &versions, &|id| {
                crate::log(&format!("modsync: SteamCMD downloaded mod {id} ({:.1} s)", t0.elapsed().as_secs_f64()));
                let done = cached_count + cb_done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if let Ok(mut g) = st.lock() {
                    g.downloaded = g.downloaded.max(done);
                }
            });
            if let Ok(mut g) = st.lock() {
                g.unpacking = true;
            }
            let (newly_installed, failed) = match trees {
                Ok(trees) => install_trees_with(&trees, &dl_ids, &mods_dir, |id| {
                    if let Ok(mut g) = st.lock() {
                        if !g.installed.contains(&id) {
                            g.installed.push(id);
                        }
                    }
                }),
                Err(e) => (vec![], dl_ids.iter().map(|&id| (id, e.clone())).collect()),
            };
            installed.extend(newly_installed.iter().copied());
            crate::log(&format!(
                "modsync: SteamCMD run done in {:.1} s: installed [{}], failed {:?}",
                t0.elapsed().as_secs_f64(),
                super::join(&installed),
                failed
            ));
            if let Ok(mut g) = st.lock() {
                g.unpacking = false;
                g.installed = installed;
                g.failed = failed;
                g.finished = true;
            }
            // Seed the persistent mod cache in the background so the join starts immediately
            // and the game thread never stalls copying unpacked mod files.
            if !newly_installed.is_empty() {
                let mods_dir_bg = mods_dir.clone();
                let _ = std::thread::Builder::new().name("ark-modcache-store".into()).spawn(move || {
                    for id in newly_installed {
                        let _ = steam_content::modcache::store_cache_pair(&mods_dir_bg, id, &cache_root);
                    }
                });
            }
        });
        Job { ids, started: Instant::now(), state, _wanted: wanted }
    }

    pub fn snapshot(&self) -> Snapshot {
        let g = self.state.lock().unwrap_or_else(|p| p.into_inner());
        Snapshot {
            downloaded: g.downloaded,
            unpacking: g.unpacking,
            bytes: g.bytes,
            installed: g.installed.clone(),
            failed: g.failed.clone(),
            finished: g.finished,
            elapsed: self.started.elapsed(),
        }
    }
}

/// Unpacks every downloaded tree into `mods_dir`; ids SteamCMD did not deliver fail.
pub fn install_trees_with(
    trees: &BTreeMap<u64, PathBuf>,
    ids: &[u64],
    mods_dir: &Path,
    mut on_unpacked: impl FnMut(u64),
) -> (Vec<u64>, Vec<(u64, String)>) {
    let (mut ok, mut bad) = (vec![], vec![]);
    for &id in ids {
        let Some(tree) = trees.get(&id) else {
            bad.push((id, "SteamCMD did not download it (no Success line)".to_string()));
            continue;
        };
        match super::unpack_workshop_mod(tree, mods_dir, id) {
            Ok(files) => {
                crate::log(&format!("modsync: unpacked mod {id} ({files} files) into {}", mods_dir.display()));
                ok.push(id);
                on_unpacked(id);
            }
            Err(e) => bad.push((id, format!("unpack: {e}"))),
        }
    }
    (ok, bad)
}

#[cfg(test)]
pub fn install_trees(trees: &BTreeMap<u64, PathBuf>, ids: &[u64], mods_dir: &Path) -> (Vec<u64>, Vec<(u64, String)>) {
    install_trees_with(trees, ids, mods_dir, |_| {})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_without_ark_in_steam_goes_straight_to_steamcmd() {
        assert!(use_steamcmd(false, Duration::ZERO));
        assert!(!use_steamcmd(true, Duration::from_secs(10)));
        assert!(use_steamcmd(true, STEAM_GRACE));
        assert!(STEAM_GRACE < Duration::from_secs(180), "fallback must start before modsync's stall");
        // appmanifest StateFlags: 4 installed, 6 installed + update pending, 0/1026 not installed.
        assert!(installed_flags(4) && installed_flags(6));
        assert!(!installed_flags(0) && !installed_flags(1026));
    }

    #[test]
    fn unpack_target_is_the_running_games_own_content_mods() {
        let exe = Path::new(r"C:\Tiny\ShooterGame\Binaries\Win64");
        assert_eq!(mods_dir_for(exe), Some(PathBuf::from(r"C:\Tiny\ShooterGame\Content\Mods")));
    }

    #[test]
    fn steamcmd_batch_bytes_tracks_downloads_temp_and_content_without_double_counting() {
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("openark-anon-bytes-{}-{ns}", std::process::id()));
        let dl1 = root.join("steamapps/workshop/downloads/346110/111");
        let tmp1 = root.join("steamapps/workshop/temp/346110/111");
        let content1 = steam_content::steamcmd::content_dir(&root, 111);
        let content2 = steam_content::steamcmd::content_dir(&root, 222);
        std::fs::create_dir_all(&dl1).unwrap();
        std::fs::create_dir_all(&tmp1).unwrap();
        std::fs::create_dir_all(&content2).unwrap();
        // Mod 111 actively downloading into downloads/ + temp/, mod 222 already moved to content/.
        std::fs::write(dl1.join("chunk.bin"), vec![0u8; 4_000]).unwrap();
        std::fs::write(tmp1.join("part.bin"), vec![0u8; 1_000]).unwrap();
        std::fs::write(content2.join("done.bin"), vec![0u8; 9_000]).unwrap();
        assert_eq!(steamcmd_batch_bytes(&root, &[111, 222]), 14_000);
        // Once mod 111 is also in content/ (same size), max(content, staged) avoids double counting.
        std::fs::create_dir_all(&content1).unwrap();
        std::fs::write(content1.join("final.bin"), vec![0u8; 5_000]).unwrap();
        assert_eq!(steamcmd_batch_bytes(&root, &[111, 222]), 14_000);
        // Unrelated mod id is excluded.
        let other = steam_content::steamcmd::content_dir(&root, 999);
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("other.bin"), vec![0u8; 50_000]).unwrap();
        assert_eq!(steamcmd_batch_bytes(&root, &[111, 222]), 14_000);
        // Done count only counts trees with mod.info and no active downloads/ dir.
        let win2 = content2.join("WindowsNoEditor");
        std::fs::create_dir_all(&win2).unwrap();
        std::fs::write(win2.join("mod.info"), b"info").unwrap();
        let win1 = content1.join("WindowsNoEditor");
        std::fs::create_dir_all(&win1).unwrap();
        std::fs::write(win1.join("mod.info"), b"info").unwrap();
        let empty = std::collections::HashSet::new();
        assert_eq!(steamcmd_done_count(&root, &[111, 222], &empty), 1, "111 still has active downloads/ dir");
        std::fs::remove_dir_all(&dl1).unwrap();
        assert_eq!(steamcmd_done_count(&root, &[111, 222], &empty), 2, "both complete once downloads/ cleared");
        let pre = std::collections::HashSet::from([222u64]);
        assert_eq!(steamcmd_done_count(&root, &[111, 222], &pre), 1, "pre-existing tree excluded until updated");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn steamcmd_tree_unpacks_into_mods_dir_and_missing_ids_fail() {
        let root = std::env::temp_dir().join(format!("openark-anon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sc = root.join("steamcmd");
        let tree = steam_content::steamcmd::content_dir(&sc, 731604991);
        let src = tree.join("WindowsNoEditor");
        std::fs::create_dir_all(&src).unwrap();
        // mod.info: FString name, 0 maps.
        let mut info = 3u32.to_le_bytes().to_vec();
        info.extend_from_slice(b"S+\0");
        info.extend_from_slice(&0u32.to_le_bytes());
        std::fs::write(src.join("mod.info"), &info).unwrap();
        std::fs::write(src.join("PrimalGameData_BP_SPlus.uasset"), b"data").unwrap();
        assert!(steam_content::steamcmd::tree_ready(&sc, 731604991));

        let mods = root.join("Tiny").join("ShooterGame").join("Content").join("Mods");
        let trees = BTreeMap::from([(731604991u64, tree)]);
        let (ok, bad) = install_trees(&trees, &[731604991, 42], &mods);
        assert_eq!(ok, vec![731604991]);
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].0, 42);
        assert!(super::super::local_mod_installed_in(&mods, 731604991));
        assert!(mods.join("731604991").join("PrimalGameData_BP_SPlus.uasset").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Real network: bootstraps SteamCMD into a fresh folder, downloads S+ anonymously and
    /// unpacks it, through the same `Job` the game runs.
    /// `cargo.exe test --lib --profile fast -p ark-render live_steamcmd -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_steamcmd_job_installs_structures_plus() {
        let root = std::env::temp_dir().join(format!("openark-anon-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // SAFETY: this ignored test runs alone.
        unsafe { std::env::set_var("OPENARK_STEAMCMD_DIR", root.join("steamcmd")) };
        let mods = root.join("Mods");
        let job = Job::spawn(vec![super::super::AdvertisedMod::bare(731604991)], mods.clone());
        let s = loop {
            let s = job.snapshot();
            if s.finished || s.elapsed > LIMIT {
                break s;
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        unsafe { std::env::remove_var("OPENARK_STEAMCMD_DIR") };
        let bytes: u64 = walk(&mods.join("731604991"));
        println!("S+ via SteamCMD: installed {:?}, failed {:?}, {:.1} s, {:.1} MB unpacked", s.installed, s.failed, s.elapsed.as_secs_f64(), bytes as f64 / 1e6);
        assert_eq!(s.installed, vec![731604991]);
        assert!(super::super::local_mod_installed_in(&mods, 731604991));
        let _ = std::fs::remove_dir_all(&root);

        fn walk(p: &Path) -> u64 {
            std::fs::read_dir(p).map_or(0, |rd| {
                rd.flatten().map(|e| if e.path().is_dir() { walk(&e.path()) } else { e.metadata().map_or(0, |m| m.len()) }).sum()
            })
        }
    }
}

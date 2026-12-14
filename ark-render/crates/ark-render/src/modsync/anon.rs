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
    /// On-disk bytes of the SteamCMD trees so far (walked by the watcher thread): SteamCMD
    /// gives no byte progress and the game's `GetModInstallStatus` reads 0 for anonymous
    /// downloads, which made a real 87 s S+ fetch report "0 MB downloaded" (Dec 13 rig run).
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

/// One background SteamCMD batch + unpack.
pub struct Job {
    pub ids: Vec<u64>,
    _wanted: Vec<super::AdvertisedMod>,
    started: Instant,
    state: Arc<Mutex<State>>,
}

pub struct Snapshot {
    pub downloaded: usize,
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
        let (st, list, thread_wanted, watcher_ids) = (state.clone(), ids.clone(), wanted.clone(), ids.clone());
        crate::log(&format!("modsync: downloading [{}] anonymously with SteamCMD into {}", super::join(&ids), mods_dir.display()));
        std::thread::spawn(move || {
            let t0 = Instant::now();
            let dir = steam_content::steamcmd::steamcmd_dir();
            // Byte progress for the join overlay: SteamCMD streams no sizes, so walk the
            // content trees until the batch finishes (reads only; the trees are writes).
            {
                let (sst, dirs, ids2) = (st.clone(), dir.clone(), watcher_ids.clone());
                std::thread::spawn(move || loop {
                    let done = dir_bytes(&steam_content::steamcmd::content_dir(&dirs, ids2.first().copied().unwrap_or(0)));
                    let mut total = done;
                    for &id in ids2.iter().skip(1) {
                        total += dir_bytes(&steam_content::steamcmd::content_dir(&dirs, id));
                    }
                    if let Ok(mut g) = sst.lock() {
                        if total > g.bytes {
                            g.bytes = total;
                        }
                        if g.finished {
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_secs(2));
                });
            }
            // Version-aware (Stage 59): a cached tree already at the advertised
            // GUID is reused with no SteamCMD run and no bytes.
            let versions: Vec<(u64, String)> = thread_wanted.iter().map(|w| (w.id, w.hash.clone())).collect();
            let trees = steam_content::steamcmd::download_batch_versions(&dir, &versions, &|id| {
                crate::log(&format!("modsync: SteamCMD downloaded mod {id} ({:.1} s)", t0.elapsed().as_secs_f64()));
                if let Ok(mut g) = st.lock() {
                    g.downloaded += 1;
                }
            });
            let (installed, failed) = match trees {
                Ok(trees) => install_trees(&trees, &list, &mods_dir),
                Err(e) => (vec![], list.iter().map(|&id| (id, e.clone())).collect()),
            };
            crate::log(&format!(
                "modsync: SteamCMD run done in {:.1} s: installed [{}], failed {:?}",
                t0.elapsed().as_secs_f64(),
                super::join(&installed),
                failed
            ));
            if let Ok(mut g) = st.lock() {
                g.installed = installed;
                g.failed = failed;
                g.finished = true;
            }
        });
        Job { ids, started: Instant::now(), state, _wanted: wanted }
    }

    pub fn snapshot(&self) -> Snapshot {
        let g = self.state.lock().unwrap_or_else(|p| p.into_inner());
        Snapshot {
            downloaded: g.downloaded,
            bytes: g.bytes,
            installed: g.installed.clone(),
            failed: g.failed.clone(),
            finished: g.finished,
            elapsed: self.started.elapsed(),
        }
    }
}

/// Unpacks every downloaded tree into `mods_dir`; ids SteamCMD did not deliver fail.
pub fn install_trees(trees: &BTreeMap<u64, PathBuf>, ids: &[u64], mods_dir: &Path) -> (Vec<u64>, Vec<(u64, String)>) {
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
            }
            Err(e) => bad.push((id, format!("unpack: {e}"))),
        }
    }
    (ok, bad)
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

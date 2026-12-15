//! Direct Valve SteamPipe CDN Workshop mod mounter for Tiny (Stage 114.1).
//!
//! Replaces anonymous SteamCMD (`anon.rs`) on Tiny installs:
//! 1. One unauthenticated `GetPublishedFileDetails` POST resolves all missing mod IDs to
//!    their current SteamPipe manifest GIDs (~300 ms).
//! 2. One anonymous Steam WebSocket CM session fetches the shared depot `346110` decryption
//!    key (held in memory only) and pipelines `GetManifestRequestCode` for every needed GID.
//! 3. In parallel across missing mods, fetches each SteamPipe manifest from Valve's public
//!    CDN, keeps only `WindowsNoEditor/` (ignoring `LinuxNoEditor/` and `.uncompressed_size`),
//!    fetches ONLY `mod.info` and `modmeta.info` (~500 B per mod), verifies the GUID against
//!    the server's advertised A2S hash, writes `<id>/mod.info`, `<id>/modmeta.info`, and
//!    `<id>.mod`, caches the compact Windows-only manifest under `<tiny>/OpenARK/mod-stream/`,
//!    and mounts the [`WorkshopMod`] into the active Tiny [`OriginClient`].
//! 4. UE4 then streams `.uasset` blocks on demand during `LoadGameMods` via `file_index.rs ->
//!    stream_file.rs`, and `materialize.rs` unpacks each opened file once to `Content/Mods/<id>/`.
//!    SteamCMD and `%LOCALAPPDATA%\OpenARK\mod-cache` are never created or touched.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ark_stream::workshop_origin::cache::{
    CachedWorkshopMod, cache_dir, extract_windows_entries, find_cached_mod, save_cached_mod,
};
use ark_stream::workshop_origin::{
    DEFAULT_WORKSHOP_MEMO_BYTES, LazyWorkshopCdnFetcher, WorkshopChunkMemo, WorkshopMod,
};
use steam_content::modcache::{AdvertisedMod, modmeta_guid, mods_dir_guid, version_ok};
use steam_content::{Cdn, DepotKey, Manifest, WORKSHOP_DEPOT_ID};

/// Upper bound for the manifest + descriptor mount phase (normally 1-4 s for 8 mods).
pub const LIMIT: Duration = Duration::from_secs(120);
const MAX_PARALLEL_MODS: usize = 8;

/// True on Tiny streaming installs, where Workshop mods stream directly from Valve's CDN
/// instead of running SteamCMD. Full Steam installs keep Steam's own Workshop path.
pub fn is_available() -> bool {
    crate::loadfix::stream_file::is_active()
}

/// Tiny root folder derived from `Content/Mods` (`<root>/ShooterGame/Content/Mods` -> `<root>`).
pub fn tiny_root_from_mods_dir(mods_dir: &Path) -> Option<PathBuf> {
    mods_dir.ancestors().nth(3).map(Path::to_path_buf)
}

#[derive(Default)]
struct State {
    downloaded: usize,
    bytes: u64,
    installed: Vec<u64>,
    failed: Vec<(u64, String)>,
    finished: bool,
}

/// One background Workshop CDN manifest + descriptor mount batch (drop-in for `anon::Job` on Tiny).
pub struct Job {
    pub ids: Vec<u64>,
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
    pub fn spawn(wanted: Vec<AdvertisedMod>, mods_dir: PathBuf) -> Self {
        let ids: Vec<u64> = wanted.iter().map(|w| w.id).collect();
        let state = Arc::new(Mutex::new(State::default()));
        let st = Arc::clone(&state);
        crate::log(&format!(
            "modsync: mounting [{}] from Valve SteamPipe CDN into {}",
            crate::modsync::join(&ids),
            mods_dir.display()
        ));
        std::thread::spawn(move || {
            let t0 = Instant::now();
            let (installed, failed, wire_bytes) = mount_batch(&wanted, &mods_dir, &st);
            if !installed.is_empty() {
                crate::loadfix::file_index::invalidate_file_index();
            }
            let secs = t0.elapsed().as_secs_f64();
            crate::log(&format!(
                "modsync: workshop CDN mount done in {secs:.2} s ({:.1} KiB manifests+descriptors): mounted [{}], failed {:?}",
                wire_bytes as f64 / 1024.0,
                crate::modsync::join(&installed),
                failed,
            ));
            crate::diag::event(
                "workshop_cdn_mount",
                "workshop CDN mount finished",
                &format!(
                    "\"elapsed_ms\":{:.1},\"mounted\":{},\"failed\":{},\"wire_bytes\":{}",
                    secs * 1000.0,
                    installed.len(),
                    failed.len(),
                    wire_bytes,
                ),
            );
            if let Ok(mut g) = st.lock() {
                g.bytes = wire_bytes;
                g.installed = installed;
                g.failed = failed;
                g.finished = true;
            }
        });
        Self {
            ids,
            started: Instant::now(),
            state,
        }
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

/// Writes ONLY `<id>/mod.info`, optional `<id>/modmeta.info`, and `<id>.mod` (atomically last)
/// into `mods_dir`. If `mods_dir/<id>/` already exists with a mismatched GUID (older version),
/// clears stale unpacked files inside it so they cannot shadow the new streamed version.
pub fn write_mod_descriptors(
    mods_dir: &Path,
    id: u64,
    info: &[u8],
    meta: Option<&[u8]>,
    new_guid: &str,
) -> Result<(), String> {
    let e = |err: std::io::Error| format!("mod {id}: {err}");
    std::fs::create_dir_all(mods_dir).map_err(e)?;
    let dot_mod = crate::modsync::mod_file(id, info, meta).map_err(|m| format!("mod {id}: {m}"))?;

    let mod_dir = mods_dir.join(id.to_string());
    if mod_dir.exists() {
        let prev_guid = mods_dir_guid(mods_dir, id);
        if !version_ok(new_guid, prev_guid.as_deref()) {
            std::fs::remove_dir_all(&mod_dir).map_err(e)?;
        }
    }
    std::fs::create_dir_all(&mod_dir).map_err(e)?;
    std::fs::write(mod_dir.join("mod.info"), info).map_err(e)?;
    if let Some(m) = meta {
        std::fs::write(mod_dir.join("modmeta.info"), m).map_err(e)?;
    } else {
        let _ = std::fs::remove_file(mod_dir.join("modmeta.info"));
    }

    let dot_mod_path = mods_dir.join(format!("{id}.mod"));
    let tmp = mods_dir.join(format!(".{id}.mod.tmp"));
    std::fs::write(&tmp, dot_mod).map_err(e)?;
    if dot_mod_path.exists() {
        let _ = std::fs::remove_file(&dot_mod_path);
    }
    if let Err(err) = std::fs::rename(&tmp, &dot_mod_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("mod {id}: {err}"));
    }
    Ok(())
}

fn mount_batch(
    wanted: &[AdvertisedMod],
    mods_dir: &Path,
    state: &Mutex<State>,
) -> (Vec<u64>, Vec<(u64, String)>, u64) {
    let ids: Vec<u64> = wanted.iter().map(|w| w.id).collect();
    let fail_all = |why: String| -> (Vec<u64>, Vec<(u64, String)>, u64) {
        (vec![], ids.iter().map(|&id| (id, why.clone())).collect(), 0)
    };

    let details = match steam_content::get_published_file_details(&ids) {
        Ok(d) => d,
        Err(e) => return fail_all(format!("GetPublishedFileDetails failed: {e}")),
    };
    let gids: HashMap<u64, u64> = details.iter().map(|d| (d.id, d.manifest_gid)).collect();
    let manifest_cache_dir = tiny_root_from_mods_dir(mods_dir).map(|r| cache_dir(&r));

    // Reuse any cached manifest whose GID already matches the latest published GID.
    let mut pre_cached: HashMap<u64, CachedWorkshopMod> = HashMap::new();
    let mut need_manifest_gids: Vec<u64> = Vec::new();
    for w in wanted {
        let Some(&gid) = gids.get(&w.id) else { continue };
        let hit = manifest_cache_dir
            .as_deref()
            .and_then(|dir| find_cached_mod(dir, w.id, None))
            .filter(|c| c.gid == gid);
        if let Some(c) = hit {
            pre_cached.insert(w.id, c);
        } else {
            need_manifest_gids.push(gid);
        }
    }

    let (key, codes) = if need_manifest_gids.is_empty() {
        match steam_content::fetch_workshop_depot_key() {
            Ok(k) => (Arc::new(k), HashMap::new()),
            Err(e) => return fail_all(format!("anonymous CM depot key failed: {e}")),
        }
    } else {
        match steam_content::fetch_workshop_depot_access(&need_manifest_gids) {
            Ok((k, c)) => (Arc::new(k), c),
            Err(e) => return fail_all(format!("anonymous CM session failed: {e}")),
        }
    };

    let cdn = match Cdn::discover() {
        Ok(c) => Arc::new(c),
        Err(e) => return fail_all(format!("Steam CDN discovery failed: {e}")),
    };
    let fetcher = Arc::new(LazyWorkshopCdnFetcher::with_ready(Arc::clone(&cdn), Arc::clone(&key)));
    let shared_memo = Arc::new(WorkshopChunkMemo::new(fetcher, DEFAULT_WORKSHOP_MEMO_BYTES));

    let results: Vec<Mutex<Option<(u64, Result<u64, String>)>>> =
        wanted.iter().map(|_| Mutex::new(None)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..wanted.len().min(MAX_PARALLEL_MODS) {
            s.spawn(|| loop {
                let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(want) = wanted.get(idx) else { break };
                let res = prepare_one(
                    want,
                    gids.get(&want.id).copied(),
                    pre_cached.get(&want.id).cloned(),
                    &codes,
                    &cdn,
                    &key,
                    &shared_memo,
                    mods_dir,
                    manifest_cache_dir.as_deref(),
                );
                if let Ok(wire) = &res {
                    if let Ok(mut g) = state.lock() {
                        g.downloaded += 1;
                        g.bytes += *wire;
                    }
                }
                if let Ok(mut slot) = results[idx].lock() {
                    *slot = Some((want.id, res));
                }
            });
        }
    });

    let mut installed = Vec::new();
    let mut failed = Vec::new();
    let mut total_wire = 0u64;
    for slot in results {
        let Some((id, res)) = slot.into_inner().ok().flatten() else {
            continue;
        };
        match res {
            Ok(wire) => {
                total_wire += wire;
                installed.push(id);
            }
            Err(why) => failed.push((id, why)),
        }
    }
    (installed, failed, total_wire)
}

#[allow(clippy::too_many_arguments)]
fn prepare_one(
    want: &AdvertisedMod,
    gid: Option<u64>,
    cached_in: Option<CachedWorkshopMod>,
    codes: &HashMap<u64, u64>,
    cdn: &Cdn,
    key: &DepotKey,
    memo: &Arc<WorkshopChunkMemo>,
    mods_dir: &Path,
    manifest_cache_dir: Option<&Path>,
) -> Result<u64, String> {
    let id = want.id;
    let gid = gid.ok_or_else(|| format!("mod {id}: missing manifest GID"))?;
    let mut wire_bytes = 0u64;

    let mut cached = if let Some(c) = cached_in {
        c
    } else {
        let &code = codes
            .get(&gid)
            .ok_or_else(|| format!("mod {id} gid {gid}: missing manifest request code"))?;
        let raw_manifest = cdn
            .fetch_manifest(WORKSHOP_DEPOT_ID, gid, code)
            .map_err(|e| format!("mod {id} gid {gid} manifest fetch: {e}"))?;
        wire_bytes += raw_manifest.len() as u64;
        let manifest = Manifest::parse(&raw_manifest, Some(key))
            .map_err(|e| format!("mod {id} gid {gid} manifest parse: {e}"))?;
        extract_windows_entries(id, gid, String::new(), &manifest.files)
            .ok_or_else(|| format!("mod {id} gid {gid}: manifest has no WindowsNoEditor/mod.info"))?
    };

    let fetch_entry = |sub_lower: &str, wire: &mut u64| -> Result<Option<Vec<u8>>, String> {
        let Some(entry) = cached
            .entries
            .iter()
            .find(|e| e.rel_subpath.eq_ignore_ascii_case(sub_lower))
        else {
            return Ok(None);
        };
        let chunks: Vec<steam_content::Chunk> = entry.chunks.iter().map(|c| c.to_chunk()).collect();
        let mf = steam_content::ManifestFile {
            name: entry.rel_subpath.clone(),
            size: entry.manifest_size,
            flags: 0,
            sha_content: Vec::new(),
            chunks,
        };
        let mut raw = Vec::with_capacity(mf.size as usize);
        for ch in &mf.chunks {
            let plain = cdn.fetch_plain_chunk(WORKSHOP_DEPOT_ID, key, ch).map_err(|e| {
                format!("mod {id} file {} chunk {}: {e}", mf.name, ch.id_hex())
            })?;
            *wire += ch.compressed_len as u64;
            raw.extend_from_slice(&plain);
        }
        raw.truncate(mf.size as usize);
        Ok(Some(raw))
    };

    let info = fetch_entry("mod.info", &mut wire_bytes)?
        .ok_or_else(|| format!("mod {id} gid {gid}: missing mod.info in manifest"))?;
    let meta = fetch_entry("modmeta.info", &mut wire_bytes)?;
    let got_guid = meta.as_deref().and_then(modmeta_guid).unwrap_or_default();
    if !want.hash.is_empty() && !version_ok(&want.hash, (!got_guid.is_empty()).then_some(got_guid.as_str())) {
        return Err(format!(
            "mod {id} gid {gid}: Workshop GUID {got_guid:?} != server GUID {}",
            want.hash
        ));
    }
    cached.guid = got_guid.clone();

    if let Some(dir) = manifest_cache_dir {
        let _ = save_cached_mod(dir, &cached);
    }
    let file_count = cached.entries.len();
    let wmod = Arc::new(WorkshopMod::from_cached(cached, Arc::clone(memo)));
    // Mount the virtual overlay BEFORE writing `<id>.mod`, so the mod's files are
    // already streamable the instant anything sees `<id>.mod` on disk.
    if !crate::loadfix::stream_file::mount_workshop_mod(wmod) {
        return Err(format!("mod {id}: Tiny streaming client is not active"));
    }
    write_mod_descriptors(mods_dir, id, &info, meta.as_deref(), &got_guid)?;
    crate::log(&format!(
        "modsync: mod {id} gid={gid} ready ({file_count} streamed files, {:.1} KiB metadata)",
        wire_bytes as f64 / 1024.0
    ));
    Ok(wire_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fstr(b: &mut Vec<u8>, s: &str) {
        b.extend_from_slice(&((s.len() + 1) as u32).to_le_bytes());
        b.extend_from_slice(s.as_bytes());
        b.push(0);
    }

    #[test]
    fn write_mod_descriptors_clears_stale_files_only_on_guid_change() {
        let root = std::env::temp_dir().join(format!("openark-wcdn-desc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mods = root.join("ShooterGame").join("Content").join("Mods");
        assert_eq!(tiny_root_from_mods_dir(&mods), Some(root.clone()));

        let mut info = Vec::new();
        fstr(&mut info, "TestMod");
        info.extend_from_slice(&0u32.to_le_bytes());
        let mut meta_v1 = 1u32.to_le_bytes().to_vec();
        fstr(&mut meta_v1, "GUID");
        fstr(&mut meta_v1, "11111111111111111111111111111111");
        let mut meta_v2 = 1u32.to_le_bytes().to_vec();
        fstr(&mut meta_v2, "GUID");
        fstr(&mut meta_v2, "22222222222222222222222222222222");

        write_mod_descriptors(&mods, 731604991, &info, Some(&meta_v1), "11111111111111111111111111111111").unwrap();
        let asset = mods.join("731604991").join("KeepMe.uasset");
        std::fs::write(&asset, b"v1-bytes").unwrap();

        // Same GUID preserves materialized assets on disk.
        write_mod_descriptors(&mods, 731604991, &info, Some(&meta_v1), "11111111111111111111111111111111").unwrap();
        assert!(asset.is_file(), "same GUID must keep materialized files");

        // Changed GUID wipes stale unpacked files so old assets never shadow new streamed ones.
        write_mod_descriptors(&mods, 731604991, &info, Some(&meta_v2), "22222222222222222222222222222222").unwrap();
        assert!(!asset.exists(), "changed GUID must remove stale files");
        assert!(mods.join("731604991.mod").is_file());
        assert_eq!(
            mods_dir_guid(&mods, 731604991).as_deref(),
            Some("22222222222222222222222222222222")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

//! `ark-stream tiny-disk`: what a Tiny folder holds on disk, and the one-copy cleanup the
//! client runs at launch (`OriginClient::dedupe_local_copies`), runnable by hand on a copy.
//!
//! ```text
//! ark-stream tiny-disk --tiny "<ARK (Stream)>" [--cache DIR] [--apply] [--json]
//! ark-stream tiny-disk --tiny "<ARK (Stream)>" --cold-copy <DIR>
//! ```
//! `--cold-copy` writes a Tiny as a fresh install has it: the install's own files (its receipt)
//! and every other file except the ones the Steam catalog serves and Workshop mods, with an empty download cache (per-map cold join measurements,
//! `tools/tiny-joins.ts`). It opens a throwaway empty cache, never the folder's own.
//! Without `--apply` it only reports: install files (not in the Steam catalog), unpacked
//! catalog files, the cache file (allocated and logical bytes, live blocks) and how much of
//! the cache duplicates unpacked files. `--apply` then runs the launch cleanup and reports
//! again. Opening the cache is the game's own open: a catalog that no longer matches resets
//! it, so point `--cache` at a copy when the folder is someone's real install.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::origin::{DedupeStats, OriginClient, OriginClientConfig, OriginSource};

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct TinyDisk {
    /// Files on disk that the Steam catalog does not serve (exe, dlls, configs, manifests).
    pub install_files: u64,
    pub install_bytes: u64,
    /// Catalog files sitting unpacked at their real path (full size).
    pub unpacked_files: u64,
    pub unpacked_bytes: u64,
    /// The download cache file: bytes it takes on disk, its logical length, and live blocks.
    pub cache_allocated: u64,
    pub cache_logical: u64,
    pub cache_files: u64,
    pub cache_blocks: u64,
    pub cache_wire_bytes: u64,
    /// Cached files that are also unpacked: the second copy.
    pub duplicate_files: u64,
    pub duplicate_wire_bytes: u64,
}

fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            walk(&e.path(), out);
        } else if ft.is_file() {
            out.push((e.path(), e.metadata().map(|m| m.len()).unwrap_or(0)));
        }
    }
}

/// Counts a Tiny folder against the client's catalog and cache.
pub fn audit(client: &OriginClient, tiny_root: &Path, cache_file: &Path) -> TinyDisk {
    let mut d = TinyDisk::default();
    let mut files = Vec::new();
    walk(tiny_root, &mut files);
    let mut unpacked: HashMap<u32, ()> = HashMap::new();
    for (path, len) in files {
        if in_cache_dir(&path, cache_file.parent().unwrap_or(tiny_root)) {
            continue;
        }
        match catalog_id(client, &path) {
            Some(fid) if client.file_size_of(fid) == Some(len) => {
                d.unpacked_files += 1;
                d.unpacked_bytes += len;
                unpacked.insert(fid, ());
            }
            _ => {
                d.install_files += 1;
                d.install_bytes += len;
            }
        }
    }
    d.cache_logical = std::fs::metadata(cache_file).map(|m| m.len()).unwrap_or(0);
    d.cache_allocated = client.measure_disk_bytes_on_fs();
    for (fid, blocks, wire) in client.cached_files() {
        d.cache_files += 1;
        d.cache_blocks += blocks;
        d.cache_wire_bytes += wire;
        if unpacked.contains_key(&fid) {
            d.duplicate_files += 1;
            d.duplicate_wire_bytes += wire;
        }
    }
    d
}

fn in_cache_dir(path: &Path, cache_dir: &Path) -> bool {
    path.parent().is_some_and(|p| p == cache_dir || p.ends_with("ark-stream-cache"))
}

fn catalog_id(client: &OriginClient, path: &Path) -> Option<u32> {
    client.file_id(&path.to_string_lossy().replace('/', "\\"))
}

/// Copies every non-catalog file of `tiny_root` to `dst` (an empty or missing folder) and makes
/// an empty `ark-stream-cache`. Returns (files, bytes) copied.
pub fn cold_copy(client: &OriginClient, tiny_root: &Path, dst: &Path) -> std::io::Result<(u64, u64)> {
    let mut files = Vec::new();
    walk(tiny_root, &mut files);
    // The files a Tiny install puts on disk up front (its receipt), catalog files included.
    let receipt: std::collections::HashSet<String> = std::fs::read(tiny_root.join(".ark-patcher-stream.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["files"].as_object().map(|m| m.keys().map(|k| k.to_ascii_lowercase()).collect()))
        .unwrap_or_default();
    let own_cache = tiny_root.join("ShooterGame/Binaries/Win64/ark-stream-cache");
    let (mut n, mut bytes) = (0u64, 0u64);
    for (path, len) in files {
        let rel = path.strip_prefix(tiny_root).map_err(std::io::Error::other)?;
        let installed = receipt.contains(&rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase());
        if in_cache_dir(&path, &own_cache) || (!installed && catalog_id(client, &path).is_some()) {
            continue;
        }
        // Workshop mods come from steamcmd after a join, not with a fresh install.
        if rel.starts_with("ShooterGame/Content/Mods") {
            continue;
        }
        let to = dst.join(rel);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&path, &to)?;
        n += 1;
        bytes += len;
    }
    std::fs::create_dir_all(dst.join("ShooterGame/Binaries/Win64/ark-stream-cache"))?;
    Ok((n, bytes))
}

/// The Steam origin and cache dir the payload would use for this Tiny folder.
fn connect(tiny_root: &Path, cache: &Path) -> Result<Arc<OriginClient>, String> {
    let win64 = tiny_root.join("ShooterGame/Binaries/Win64");
    let cfg_text = std::fs::read_to_string(win64.join("ark-stream.json")).map_err(|e| format!("ark-stream.json: {e}"))?;
    let cfg: serde_json::Value = serde_json::from_str(&cfg_text).map_err(|e| e.to_string())?;
    let url = cfg["origin_url"].as_str().ok_or("ark-stream.json has no origin_url")?;
    let origin = ark_contracts::stream_origin::SteamDepotOrigin::parse(url).ok_or(format!("bad origin {url}"))?;
    let src: Arc<dyn OriginSource> = Arc::new(crate::steam_origin::SteamOrigin::open(tiny_root, origin)?);
    OriginClient::connect(OriginClientConfig {
        server_addr: url.to_string(),
        base_dir: Some(win64.to_string_lossy().replace('/', "\\")),
        disk_cache_dir: Some(cache.to_path_buf()),
        enable_bg_prefetch: false,
        source: Some(src),
        ..Default::default()
    })
    .map_err(|e| e.to_string())
}

pub fn run_cli(args: &[String]) {
    let mut tiny = None;
    let mut cache = None;
    let mut cold = None;
    let (mut apply, mut json) = (false, false);
    let mut i = 0;
    while i < args.len() {
        match (args[i].as_str(), args.get(i + 1)) {
            ("--tiny", Some(v)) => (tiny, i) = (Some(PathBuf::from(v)), i + 1),
            ("--cache", Some(v)) => (cache, i) = (Some(PathBuf::from(v)), i + 1),
            ("--cold-copy", Some(v)) => (cold, i) = (Some(PathBuf::from(v)), i + 1),
            ("--apply", _) => apply = true,
            ("--json", _) => json = true,
            _ => {}
        }
        i += 1;
    }
    let Some(tiny) = tiny else {
        eprintln!("usage: ark-stream tiny-disk --tiny <ARK (Stream) folder> [--cache DIR] [--apply] [--json]");
        std::process::exit(2);
    };
    if let Some(dst) = cold {
        let scratch = std::env::temp_dir().join(format!("ark-tiny-disk-{}", std::process::id()));
        let result = connect(&tiny, &scratch).and_then(|c| {
            let r = cold_copy(&c, &tiny, &dst).map_err(|e| e.to_string());
            c.shutdown();
            r
        });
        let _ = std::fs::remove_dir_all(&scratch);
        match result {
            Ok((n, bytes)) => println!("{{\"files\":{n},\"bytes\":{bytes},\"dst\":{:?}}}", dst.display().to_string()),
            Err(e) => {
                eprintln!("tiny-disk --cold-copy: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    let cache = cache.unwrap_or_else(|| tiny.join("ShooterGame/Binaries/Win64/ark-stream-cache"));
    let cache_file = cache.join(crate::origin::L2_RING_FILE_NAME);
    let client = match connect(&tiny, &cache) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("tiny-disk: {e}");
            std::process::exit(1);
        }
    };
    let before = audit(&client, &tiny, &cache_file);
    let mut cleanup: Option<(DedupeStats, f64)> = None;
    let mut after = None;
    if apply {
        let t0 = std::time::Instant::now();
        let s = client.dedupe_local_copies(&tiny);
        cleanup = Some((s, t0.elapsed().as_secs_f64() * 1000.0));
        after = Some(audit(&client, &tiny, &cache_file));
    }
    client.shutdown();
    if json {
        let v = serde_json::json!({
            "before": before,
            "cleanup": cleanup.map(|(s, ms)| serde_json::json!({
                "files": s.files, "blocks": s.blocks, "wire_bytes": s.wire_bytes,
                "punched_bytes": s.punched_bytes, "ms": ms,
            })),
            "after": after,
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return;
    }
    let gib = |b: u64| b as f64 / (1u64 << 30) as f64;
    let show = |label: &str, d: &TinyDisk| {
        println!(
            "{label}: install {:.2} GiB ({} files), unpacked {:.2} GiB ({} files), cache {:.2} GiB on disk ({:.2} logical, {} files, {:.2} GiB live), duplicated {:.2} GiB ({} files), total {:.2} GiB",
            gib(d.install_bytes), d.install_files, gib(d.unpacked_bytes), d.unpacked_files,
            gib(d.cache_allocated), gib(d.cache_logical), d.cache_files, gib(d.cache_wire_bytes),
            gib(d.duplicate_wire_bytes), d.duplicate_files,
            gib(d.install_bytes + d.unpacked_bytes + d.cache_allocated),
        )
    };
    show("before", &before);
    if let (Some((s, ms)), Some(a)) = (cleanup, after) {
        println!("cleanup: dropped {} file(s), {} blocks, {:.2} GiB in {ms:.0} ms", s.files, s.blocks, gib(s.wire_bytes));
        show("after", &a);
    }
}

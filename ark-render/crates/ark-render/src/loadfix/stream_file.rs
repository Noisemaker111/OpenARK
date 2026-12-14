//! Opt-in live asset-streaming IFileHandle (FStreamFileHandle) backed by ark_stream::origin.
//!
//! Activated ONLY when configured via sibling ark-stream.json, -arkstream[=<url>], or
//! ARK_STREAM_URL=<url> (crate::stream_config), so standard local/perf-only installs pay a
//! single predicted-not-taken AtomicBool::load(Relaxed) (0 overhead).
//!
//! When active, any asset missing from the local thin install (ShooterGame/Content,
//! ShooterGame/SeekFreeContent, Engine/Content, etc.) is served transparently via the
//! verified 7-slot MSVC x64 IFileHandle vtable, backed by a bounded L1 RAM + L2 Zstd sparse
//! disk LRU cache and [!CanSee]-prioritized predictive spatial prefetch fed from
//! crate::vis_oracle. Submodules: handle (UE4 vtable), transport (pooled WinHTTP),
//! prefetch (spatial/thrash/telemetry).

mod handle;
mod prefetch;
mod transport;

#[cfg(test)]
mod bench;
#[cfg(test)]
mod tests;

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use ark_stream::http_origin::HttpRangeTransport;
use ark_stream::origin::{DirChild, OriginClient, OriginClientConfig, OriginClientMetrics};

pub(crate) use handle::{FStreamFileHandle, live_handle_count};
#[allow(unused_imports)]
pub use prefetch::{StreamThrashTracker, on_game_context, score_sublevel_for_prefetch, tick_spatial_prefetch};
#[allow(unused_imports)]
pub(crate) use prefetch::record_stream_read_outcome;
pub(crate) use transport::WinHttpRangeTransport;

// ---------------------------------------------------------------------------
// Opt-in global streaming client lifecycle (0 overhead when disabled)
// ---------------------------------------------------------------------------

static STREAM_ACTIVE: AtomicBool = AtomicBool::new(false);
static STREAM_CLIENT: OnceLock<Arc<OriginClient>> = OnceLock::new();
static LAST_MILESTONE_MAP: OnceLock<Mutex<String>> = OnceLock::new();
static LOGGED_MENU: AtomicBool = AtomicBool::new(false);
static LOGGED_SPAWN: AtomicBool = AtomicBool::new(false);

/// Whether `loadfix.stream_file` is enabled in Layer-4 `opt_registry` (including transitive
/// `loadfix` dependency).
#[inline]
pub(crate) fn opt_enabled() -> bool {
    crate::opt_registry::is_enabled(crate::opt_registry::ids::LOADFIX_STREAM_FILE)
}

#[inline]
pub fn is_active() -> bool {
    STREAM_ACTIVE.load(Ordering::Relaxed)
}

#[cfg(test)]
fn resolve_stream_url_from(cmd_switch: Option<String>, env_val: Option<String>) -> Option<String> {
    for candidate in [cmd_switch, env_val].into_iter().flatten() {
        let t = candidate.trim();
        if !t.is_empty() && !t.eq_ignore_ascii_case("off") && !t.eq_ignore_ascii_case("0") {
            return Some(t.to_string());
        }
    }
    None
}

/// Connects to the opt-in `ark-stream` origin server using resolved settings from
/// `crate::stream_config` (`ark-stream.json` / env / CLI). Returns immediately when disabled.
pub(super) fn install_with_settings(settings: &crate::stream_config::ResolvedStreamSettings) {
    if !opt_enabled() {
        return;
    }
    if STREAM_CLIENT.get().is_some() {
        STREAM_ACTIVE.store(true, Ordering::Release);
        return;
    }

    let server_url = settings.origin_url.clone();
    let cache_dir = settings.cache_dir.clone();
    let max_ram_mb = settings.max_ram_mb;
    let exe_dir = crate::exe_dir();
    let base_dir = exe_dir.to_string_lossy().replace('/', "\\");
    let http_transport: Option<Arc<dyn HttpRangeTransport>> =
        if server_url.trim().starts_with("https://") {
            Some(Arc::new(WinHttpRangeTransport::new()))
        } else {
            None
        };
    let source = match steam_source(&server_url, &exe_dir) {
        Ok(s) => s,
        Err(msg) => {
            crate::log(&format!("ark-stream: {msg}"));
            crate::diag::event("stream_failed", &msg, "\"origin\":\"steam\"");
            return;
        }
    };

    // Tiny (Steam origin): what the game loads is the game. Every block it reads is written
    // into its file in the Tiny folder (`ark_stream::origin::mirror`), and only blocks it reads
    // are fetched: no read-ahead, no prefetch.
    let mirror_root = mirror_root(&server_url, &exe_dir);
    let speculate = mirror_root.is_none();
    let cfg = OriginClientConfig {
        server_addr: server_url.clone(),
        base_dir: Some(base_dir),
        disk_cache_dir: Some(cache_dir.clone()),
        max_ram_bytes: max_ram_mb.saturating_mul(1024 * 1024),
        read_ahead_blocks: if speculate { 8 } else { 0 },
        enable_bg_prefetch: speculate,
        http_transport,
        source,
        mirror_root,
        ..Default::default()
    };

    let t0 = std::time::Instant::now();
    match OriginClient::connect(cfg) {
        Ok(client) => {
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            keep_what_it_loads(&client);
            let m = client.metrics();
            let _ = STREAM_CLIENT.set(client);
            STREAM_ACTIVE.store(true, Ordering::Release);
            crate::log(&format!(
                "ark-stream: connected to {server_url} in {ms:.1} ms ({} virtual files, catalog {:.1} KiB wire, L1={} MiB RAM, keep downloads [restored={} blks, recover={}] @ {})",
                m.catalog_files,
                m.catalog_wire_bytes as f64 / 1024.0,
                max_ram_mb,
                m.l2_restored_blocks,
                m.l2_corrupt_recoveries,
                cache_dir.display(),
            ));
            crate::diag::event(
                "stream_connected",
                "ark-stream connected",
                &format!(
                    "\"catalog_files\":{},\"catalog_wire_bytes\":{},\"connect_ms\":{:.1},\"keep_downloads\":true,\"ram_cap_mb\":{},\"l2_restored_blocks\":{},\"l2_corrupt_recoveries\":{}",
                    m.catalog_files, m.catalog_wire_bytes, ms, max_ram_mb, m.l2_restored_blocks, m.l2_corrupt_recoveries
                ),
            );
        }
        Err(e) => {
            crate::log(&format!(
                "ark-stream: failed to connect to {server_url}: {e} (falling back to local disk)"
            ));
        }
    }
}

/// The Tiny folder for a Steam origin (`-noarkmirror` or `ARK_NO_MIRROR` turn the mirror off for A/B runs).
fn mirror_root(url: &str, exe_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let off = crate::has_switch("-noarkmirror") || std::env::var_os("ARK_NO_MIRROR").is_some();
    if !url.trim().starts_with("steam://") || off || !crate::in_shootergame() {
        return None;
    }
    ark_stream::steam_origin::tiny_root_from_exe_dir(exe_dir)
}

static ROOT_LOWER: OnceLock<String> = OnceLock::new();

/// A file just became complete at its real path: the directory index now answers it from disk.
fn on_file_local(lower_rel: &str) {
    let root = ROOT_LOWER.get().map(String::as_str).unwrap_or_default();
    if !root.is_empty() {
        super::file_index::note_local_file(&format!("{root}\\{}", lower_rel.replace('/', "\\")));
    }
}

/// Blocks an older client parked in the packed cache move into their files and the packed cache
/// is deleted (`OriginClient::move_cache_into_mirror`), on a background thread: until a block
/// is moved the game still reads it from the packed cache. Jon's TheIsland state: 30,761 blocks
/// of 6,544 files moved, 23.11 GiB cache deleted, 32 s. A hot-swapped generation skips the move:
/// the previous generation still reads that cache.
fn keep_what_it_loads(client: &Arc<OriginClient>) {
    if client.mirror_stats().is_none() {
        return;
    }
    if let Some(root) = ark_stream::steam_origin::tiny_root_from_exe_dir(&crate::exe_dir()) {
        let _ = ROOT_LOWER.set(root.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase());
    }
    client.on_file_local(on_file_local);
    if crate::host::is_hotswap() {
        return;
    }
    let client = Arc::clone(client);
    let _ = std::thread::Builder::new().name("ark-stream-move".into()).spawn(move || move_cache(&client));
}

fn move_cache(client: &OriginClient) {
    let t0 = std::time::Instant::now();
    let s = client.move_cache_into_mirror();
    if s == ark_stream::origin::MoveStats::default() {
        return;
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    crate::log(&format!(
        "ark-stream: keeps what it loads: {} block(s) of {} file(s) moved from the packed cache into their files, {} duplicate block(s) dropped, {:.2} GiB packed cache deleted, in {ms:.0} ms",
        s.blocks, s.files, s.duplicate_blocks, s.ring_bytes_freed as f64 / (1u64 << 30) as f64,
    ));
    crate::diag::event(
        "stream_mirror_move",
        "packed cache moved into files",
        &format!(
            "\"files\":{},\"blocks\":{},\"duplicate_blocks\":{},\"ring_bytes_freed\":{},\"ms\":{ms:.0}",
            s.files, s.blocks, s.duplicate_blocks, s.ring_bytes_freed
        ),
    );
}

// DEAD-END (Stage 95, Dec 14 2026): background workers unpacked whole files the game opened.
// They fetched every unread byte (Jon's first TheIsland session opened 39 GB, the game read
// 12.3 GiB, the cache grew 12.5 -> 23.1 GiB) and the cache kept a second copy (65 GiB folder).
// Unpacking only fully read files from the cache still parked part-read files in the packed
// cache. Replaced by writing each read block straight into its file (`origin/mirror.rs`).

/// `steam://depot/<depot>/<gid>` -> the Steam-CDN source (key read from the local Steam client,
/// held in memory only). Other URLs -> `None` (HTTP/TCP origin). Errors are the plain player
/// message and fail closed: streaming stays off.
fn steam_source(
    url: &str,
    exe_dir: &std::path::Path,
) -> Result<Option<Arc<dyn ark_stream::origin::OriginSource>>, String> {
    use ark_contracts::stream_origin::SteamDepotOrigin;
    use ark_stream::steam_origin::{SteamOrigin, TINY_STEAM_KEY_MESSAGE, tiny_root_from_exe_dir};
    if !url.trim().starts_with("steam://") {
        return Ok(None);
    }
    let origin = SteamDepotOrigin::parse(url)
        .ok_or_else(|| format!("{TINY_STEAM_KEY_MESSAGE} (bad origin {url:?})"))?;
    let root = tiny_root_from_exe_dir(exe_dir)
        .ok_or_else(|| format!("{TINY_STEAM_KEY_MESSAGE} (no Tiny folder above {})", exe_dir.display()))?;
    let t0 = std::time::Instant::now();
    let src = SteamOrigin::open(&root, origin)?;
    crate::log(&format!(
        "ark-stream: Steam origin {} ready in {:.0} ms (depots {:?})",
        origin.url(),
        t0.elapsed().as_secs_f64() * 1000.0,
        src.depots()
    ));
    Ok(Some(Arc::new(src)))
}

#[inline]
fn client() -> Option<&'static Arc<OriginClient>> {
    if !is_active() {
        return None;
    }
    STREAM_CLIENT.get()
}

pub(crate) fn file_exists(norm_path: &str) -> bool {
    client().is_some_and(|c| c.file_exists(norm_path))
}

pub(crate) fn dir_exists(norm_path: &str) -> bool {
    client().is_some_and(|c| c.dir_exists(norm_path))
}

pub(crate) fn file_size(norm_path: &str) -> Option<i64> {
    let c = client()?;
    let sz = c.file_size(norm_path);
    (sz >= 0).then_some(sz)
}

pub(crate) fn get_timestamp(norm_path: &str) -> Option<i64> {
    client()?.get_timestamp(norm_path)
}

pub(crate) fn list_dir(norm_dir: &str) -> Option<&'static [DirChild]> {
    client()?.list_dir(norm_dir)
}

pub(crate) fn prefetch_mod_ids(mod_ids: &[u64]) {
    if let Some(c) = client() {
        let _ = c.prefetch_mod_ids(mod_ids);
    }
}

pub(crate) fn open_read(norm_path: &str) -> *mut c_void {
    let Some(c) = client() else {
        return std::ptr::null_mut();
    };
    match c.open_read(norm_path) {
        Some(fh) => FStreamFileHandle::into_raw_with_hash(fh, handle::fnv1a_path_hash(norm_path)),
        None => std::ptr::null_mut(),
    }
}

/// Live counters + what the game opened last, for the Tiny loading panel (any thread, non-blocking).
pub(crate) struct LiveSnapshot {
    pub counters: ark_stream::origin::LiveStreamCounters,
    pub last_path: Option<String>,
    pub last_umap: Option<String>,
}

pub(crate) fn live_snapshot() -> Option<LiveSnapshot> {
    let c = client()?;
    Some(LiveSnapshot {
        counters: c.live_counters(),
        last_path: c.last_opened_path().map(str::to_string),
        last_umap: c.last_opened_umap().map(str::to_string),
    })
}

#[allow(dead_code)]
pub fn metrics() -> Option<OriginClientMetrics> {
    client().map(|c| c.metrics())
}

/// Hands the client to the next payload generation (`OriginClient::drain_for_handoff`): UE4's
/// linkers and async IO thread keep reading handles this generation opened, and during the swap
/// the loader keeps this generation's VFS stubs live until the new one re-hooks them, so reads
/// and opens must keep working. Never `shutdown()` here: that fails every later cache miss and
/// UE4 serializes the unfilled buffer ("Bad name index", Tiny Dec 13 2026).
fn hand_off_client(c: &OriginClient, live_handles: usize) -> String {
    let l2 = c.drain_for_handoff();
    format!(
        "ark-stream: handed off for hot-swap ({live_handles} live handle(s) keep reading; L2 {}, L1 {} MiB, no prefetch)",
        if l2 { "read-only" } else { "off" },
        ark_stream::origin::HANDOFF_RAM_BYTES / (1024 * 1024),
    )
}

/// Logs final streaming telemetry and hands the client off on payload deactivation.
pub(super) fn on_deactivate() {
    use prefetch::{EVICTION_GEN, THRASH_TRACKER, log_milestone};
    if !is_active() {
        return;
    }
    let map = LAST_MILESTONE_MAP
        .get()
        .and_then(|m| m.lock().ok().map(|s| s.clone()))
        .unwrap_or_default();
    log_milestone("final", &map);
    if let Some(tt) = THRASH_TRACKER.get() {
        if let Ok(mut g) = tt.lock() {
            let probe = g.build_probe(true, crate::diag::elapsed_ms());
            crate::invariants::publish_stream_thrash(probe);
            g.reset();
        }
    }
    EVICTION_GEN.store(0, Ordering::Relaxed);
    // STREAM_ACTIVE stays set: this generation's VFS hooks may still run until the loader
    // retargets them, and they must keep answering from the stream, not the bare Tiny disk.
    if let Some(c) = STREAM_CLIENT.get() {
        crate::log(&hand_off_client(c, live_handle_count()));
    }
}

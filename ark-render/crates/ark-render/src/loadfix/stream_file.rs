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
mod materialize;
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

    let cfg = OriginClientConfig {
        server_addr: server_url.clone(),
        base_dir: Some(base_dir),
        disk_cache_dir: Some(cache_dir.clone()),
        max_ram_bytes: max_ram_mb.saturating_mul(1024 * 1024),
        read_ahead_blocks: 8,
        enable_bg_prefetch: true,
        http_transport,
        source,
        ..Default::default()
    };

    let t0 = std::time::Instant::now();
    match OriginClient::connect(cfg) {
        Ok(client) => {
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            one_copy_on_disk(&client, &exe_dir);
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

/// Before the game reads anything: drop cached blocks of files already unpacked and give the
/// freed cache space back (`OriginClient::dedupe_local_copies`), then unpack every file the
/// game reads in full from here on. A hot-swapped generation skips the cleanup: the previous
/// generation still reads this cache with its own index.
fn one_copy_on_disk(client: &Arc<OriginClient>, exe_dir: &std::path::Path) {
    client.on_file_complete(materialize::on_file_complete);
    if crate::host::is_hotswap() || crate::has_switch("-noarkmaterialize") {
        return;
    }
    let Some(root) = ark_stream::steam_origin::tiny_root_from_exe_dir(exe_dir) else { return };
    let t0 = std::time::Instant::now();
    let s = client.dedupe_local_copies(&root);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let gib = |b: u64| b as f64 / (1u64 << 30) as f64;
    crate::log(&format!(
        "ark-stream: one copy on disk: {} unpacked file(s) dropped from the download cache ({} blocks, {:.2} GiB), cache on disk {:.2} -> {:.2} GiB in {ms:.0} ms",
        s.files, s.blocks, gib(s.wire_bytes), gib(s.allocated_before), gib(s.allocated_after),
    ));
    crate::diag::event(
        "stream_dedupe",
        "one copy on disk",
        &format!(
            "\"files\":{},\"blocks\":{},\"wire_bytes\":{},\"punched_bytes\":{},\"cache_before\":{},\"cache_after\":{},\"ms\":{ms:.0}",
            s.files, s.blocks, s.wire_bytes, s.punched_bytes, s.allocated_before, s.allocated_after
        ),
    );
}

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
        // A file the game reads in full is unpacked when its last handle closes
        // (`materialize::on_file_complete`), not here: an open alone reads nothing.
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
    materialize::stop();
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

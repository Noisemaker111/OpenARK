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
mod ready;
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
pub(crate) use prefetch::{log_stage_snapshot, quick_io_stats, record_stream_read_outcome};
pub(crate) use transport::WinHttpRangeTransport;

// ---------------------------------------------------------------------------
// Opt-in global streaming client lifecycle (0 overhead when disabled)
// ---------------------------------------------------------------------------

static STREAM_ACTIVE: AtomicBool = AtomicBool::new(false);
static STREAM_CLIENT: ready::ReadyCell<Arc<OriginClient>> = ready::ReadyCell::new();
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
///
/// At launch the connect runs here (before `WinMain`, no thread may be waited on). On a hot-swap
/// it runs on a background thread ([`ready`]): the VFS hooks this generation installs right
/// after are live at once and wait for the client only when a call needs the stream.
pub(super) fn install_with_settings(settings: &crate::stream_config::ResolvedStreamSettings) {
    if !opt_enabled() {
        return;
    }
    if STREAM_CLIENT.get().is_some() {
        STREAM_ACTIVE.store(true, Ordering::Release);
        return;
    }
    let settings = settings.clone();
    let background = crate::host::is_hotswap();
    let t0 = std::time::Instant::now();
    STREAM_CLIENT.start(&STREAM_ACTIVE, background, move || {
        let client = connect_client(&settings);
        if background {
            crate::log(&format!(
                "ark-stream: background connect {} in {:.0} ms (game thread never waited on it)",
                if client.is_some() { "ready" } else { "failed" },
                ready::ms_since(t0)
            ));
        }
        client
    });
}

/// How long a VFS call waits for a hot-swap's background connect (it takes ~1.5 s on Tiny).
const CONNECT_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

fn connect_client(settings: &crate::stream_config::ResolvedStreamSettings) -> Option<Arc<OriginClient>> {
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
            return None;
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
            remount_cached_workshop_mods(&client, &exe_dir);
            let m = client.metrics();
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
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
            Some(client)
        }
        Err(e) => {
            crate::log(&format!(
                "ark-stream: failed to connect to {server_url}: {e} (falling back to local disk)"
            ));
            None
        }
    }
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

/// The client if it is connected. Never blocks: for telemetry, prefetch hints and UI.
#[inline]
fn client() -> Option<&'static Arc<OriginClient>> {
    if !is_active() {
        return None;
    }
    STREAM_CLIENT.get()
}

/// The client, waiting for a hot-swap's background connect if it is still running. For calls
/// whose answer must be right (VFS hooks, materialize, Workshop mounts): during a swap stock
/// code reading Tiny's missing files crashed UE4 ("Bad name index", Dec 13 2026).
#[inline]
fn client_wait() -> Option<&'static Arc<OriginClient>> {
    if !is_active() {
        return None;
    }
    STREAM_CLIENT.get().or_else(|| STREAM_CLIENT.wait(CONNECT_WAIT))
}

pub(crate) fn file_exists(norm_path: &str) -> bool {
    client_wait().is_some_and(|c| c.file_exists(norm_path))
}

pub(crate) fn dir_exists(norm_path: &str) -> bool {
    client_wait().is_some_and(|c| c.dir_exists(norm_path))
}

pub(crate) fn file_size(norm_path: &str) -> Option<i64> {
    let c = client_wait()?;
    let sz = c.file_size(norm_path);
    (sz >= 0).then_some(sz)
}

pub(crate) fn get_timestamp(norm_path: &str) -> Option<i64> {
    client_wait()?.get_timestamp(norm_path)
}

pub(crate) fn list_dir(norm_dir: &str) -> Option<Vec<DirChild>> {
    client_wait()?.list_dir_merged(norm_dir)
}

/// Mounts a streamed Workshop mod overlay into the active Tiny [`OriginClient`].
pub(crate) fn mount_workshop_mod(m: Arc<ark_stream::workshop_origin::WorkshopMod>) -> bool {
    let Some(c) = client_wait() else { return false };
    c.mount_workshop_mod(m);
    true
}

#[allow(dead_code)]
pub(crate) fn unmount_workshop_mod(mod_id: u64) {
    if let Some(c) = client_wait() {
        c.unmount_workshop_mod(mod_id);
    }
}

#[allow(dead_code)]
pub(crate) fn workshop_mod_mounted(mod_id: u64) -> bool {
    client_wait().is_some_and(|c| c.workshop_mod_mounted(mod_id))
}

#[allow(dead_code)]
pub(crate) fn workshop_stats() -> Option<ark_stream::workshop_origin::WorkshopOverlayStats> {
    client().map(|c| c.workshop_stats())
}

/// On boot (Join 2+), remounts any Workshop mod whose compact manifest cache sits under
/// `<tiny>/OpenARK/mod-stream/` and whose GUID matches `Content/Mods/<id>.mod`.
/// Makes 0 network calls: materialized files read from NVMe, unopened files stay streamable.
fn remount_cached_workshop_mods(client: &OriginClient, exe_dir: &std::path::Path) {
    use ark_stream::workshop_origin::{
        DEFAULT_WORKSHOP_MEMO_BYTES, LazyWorkshopCdnFetcher, WorkshopChunkMemo, WorkshopMod, cache,
    };
    let Some(root) = ark_stream::steam_origin::tiny_root_from_exe_dir(exe_dir) else { return };
    let dir = cache::cache_dir(&root);
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    let mods_dir = root.join("ShooterGame").join("Content").join("Mods");
    let lazy_memo = Arc::new(WorkshopChunkMemo::new(
        Arc::new(LazyWorkshopCdnFetcher::lazy()),
        DEFAULT_WORKSHOP_MEMO_BYTES,
    ));
    let mut mounted = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".wmod.zst") {
            continue;
        }
        let Ok(cached) = cache::load_cached_mod(&e.path()) else { continue };
        let on_disk_guid = steam_content::modcache::mods_dir_guid(&mods_dir, cached.mod_id);
        let descriptor_ok = mods_dir.join(format!("{}.mod", cached.mod_id)).is_file();
        if !descriptor_ok || !steam_content::modcache::version_ok(&cached.guid, on_disk_guid.as_deref()) {
            continue;
        }
        let id = cached.mod_id;
        client.mount_workshop_mod(Arc::new(WorkshopMod::from_cached(cached, Arc::clone(&lazy_memo))));
        mounted.push(id);
    }
    if !mounted.is_empty() {
        mounted.sort_unstable();
        crate::log(&format!(
            "ark-stream: remounted {} cached Workshop mod(s) {:?} from disk (0 network)",
            mounted.len(),
            mounted
        ));
    }
}

pub(crate) fn prefetch_mod_ids(mod_ids: &[u64]) {
    if let Some(c) = client() {
        let _ = c.prefetch_mod_ids(mod_ids);
    }
}

pub(crate) fn open_read(norm_path: &str) -> *mut c_void {
    let Some(c) = client_wait() else {
        return std::ptr::null_mut();
    };
    match c.open_read(norm_path) {
        Some(fh) => {
            // Keep every file the game loads unpacked on disk (materialize.rs): the
            // background workers write it to its real mirror path, after which the
            // directory index serves it as a plain local file at NVMe speed.
            materialize::enqueue(norm_path);
            FStreamFileHandle::into_raw_with_hash(fh, handle::fnv1a_path_hash(norm_path))
        }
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
        last_path: c.live_last_opened_path(),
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
    // A swap that lands while the previous swap's background connect still runs: that client
    // must exist and freeze its L2 before the next generation opens L2 (one writer).
    if STREAM_CLIENT.is_pending() {
        let t0 = std::time::Instant::now();
        let ok = STREAM_CLIENT.wait(CONNECT_WAIT).is_some();
        crate::log(&format!(
            "ark-stream: swap during this generation's background connect; waited {:.0} ms for it ({})",
            ready::ms_since(t0),
            if ok { "connected" } else if STREAM_CLIENT.is_pending() { "STILL CONNECTING: two L2 writers possible" } else { "failed" },
        ));
    }
    // STREAM_ACTIVE stays set: this generation's VFS hooks may still run until the loader
    // retargets them, and they must keep answering from the stream, not the bare Tiny disk.
    if let Some(c) = STREAM_CLIENT.get() {
        crate::log(&hand_off_client(c, live_handle_count()));
    }
}

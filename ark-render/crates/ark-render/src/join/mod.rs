//! Single join pipeline owner in the client payload (Stage 115.2).
//!
//! One [`JoinCoordinator`](coordinator::JoinCoordinator) owns all join state from server lookup
//! (or Tiny boot) through `InWorld` / `Failed`, one off-thread 1 Hz [`publisher`] keeps
//! `<win64>/openark-join-state.json` and `ark-render-diag.jsonl` live across multi-minute
//! blocking `LoadGameMods` / `LoadMap` calls, one set of PDB-verified vtable [`hooks`] feeds
//! the coordinator, [`native_hide`] suppresses ARK's stale `"Installing N Mods"` string for
//! the entire active join, and the single in-game overlay (`tiny_overlay::window`) renders
//! purely from `JoinSnapshot` for both Tiny and Full installs.

pub mod coordinator;
pub mod hooks;
pub mod native_hide;
pub mod publisher;
pub mod stuck;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use ark_contracts::join::{
    FailureKind, InstallMode, JoinFailure, JoinSnapshot, JoinSource, JoinStage, ModSyncSummary, StageSubstate,
};

use crate::join_overlay::{FailureContext, JoinPhaseMilestones};
use crate::tiny_overlay::{StageSizes, sizes};
use coordinator::{JoinCoordinator, OverlayState, TelemetrySample};

pub use coordinator::{classify_engine_failure, is_menu_map, is_terminal_failure};

static COORDINATOR: OnceLock<Mutex<JoinCoordinator>> = OnceLock::new();
static SIZES_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static SPAWN_CTX: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn default_sizes_path() -> PathBuf {
    crate::exe_dir().join(sizes::FILE_NAME)
}

fn coordinator() -> &'static Mutex<JoinCoordinator> {
    COORDINATOR.get_or_init(|| {
        let mode = if crate::loadfix::stream_file::is_active() {
            InstallMode::Tiny
        } else {
            InstallMode::Full
        };
        let path = SIZES_PATH
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(default_sizes_path);
        let stage_sizes = StageSizes::load(&path);
        let now_ms = crate::diag::elapsed_ms();
        let unix_ms = now_unix_ms();
        let mut c = JoinCoordinator::new(
            mode,
            std::process::id(),
            crate::host::payload_version(),
            now_ms,
            unix_ms,
            stage_sizes,
        );
        if let Some(prev) = publisher::read_persisted_state() {
            if c.adopt_persisted(prev, now_ms, unix_ms) {
                crate::log(&format!(
                    "join: adopted persisted state join_id={} stage={}",
                    c.snapshot().join_id,
                    c.stage().as_str()
                ));
            }
        }
        Mutex::new(c)
    })
}

fn with_coord<R>(f: impl FnOnce(&mut JoinCoordinator) -> R) -> Option<R> {
    let res = coordinator().lock().ok().map(|mut c| {
        let out = f(&mut c);
        let active = c.is_active();
        crate::focusfix::set_join_active(active);
        (out, c.has_pending_edges())
    });
    match res {
        Some((out, wake_now)) => {
            if wake_now {
                publisher::wake();
            }
            Some(out)
        }
        None => None,
    }
}

/// Installs the 4 PDB-verified vtable hooks (`Browse`, `LoadGameMods`, `LoadMap`, `NotifyControlMessage`).
pub fn install() {
    hooks::install();
}

/// Starts the coordinator, native-text suppressor, 1 Hz off-thread publisher, and the one
/// unified in-game overlay window (identical on Tiny and Full installs).
pub fn start(cache_dir: Option<&Path>) {
    if !crate::in_shootergame() || crate::host::is_deactivated() {
        return;
    }
    let path = cache_dir
        .map(|d| d.join(sizes::FILE_NAME))
        .unwrap_or_else(default_sizes_path);
    if let Ok(mut g) = SIZES_PATH.lock() {
        *g = Some(path);
    }
    // Force coordinator init now (adopting any persisted hot-swap / App LaunchGame snapshot).
    let _ = coordinator();
    native_hide::install();
    publisher::start();

    if !crate::headless::requested()
        && !crate::bench::is_bench_mode()
        && !crate::has_switch("-noarkjoinoverlay")
        && !crate::has_switch("-notinyoverlay")
    {
        crate::tiny_overlay::window::ensure_thread();
    }
}

pub fn on_deactivate() {
    crate::tiny_overlay::window::stop_thread();
    publisher::stop();
    native_hide::on_deactivate();
    crate::focusfix::set_join_active(false);
}

pub fn snapshot() -> JoinSnapshot {
    coordinator()
        .lock()
        .ok()
        .map(|c| c.snapshot().clone())
        .unwrap_or_default()
}

pub fn overlay_state(now_ms: u64) -> Option<OverlayState> {
    coordinator().lock().ok().and_then(|c| c.overlay_state(now_ms))
}

pub fn is_active() -> bool {
    COORDINATOR
        .get()
        .and_then(|m| m.try_lock().ok())
        .is_some_and(|c| c.is_active())
}

pub fn is_syncing_mods() -> bool {
    crate::modsync::is_downloading()
        || COORDINATOR
            .get()
            .and_then(|m| m.try_lock().ok())
            .is_some_and(|c| c.stage() == JoinStage::SyncMods)
}

pub fn last_milestones() -> Option<JoinPhaseMilestones> {
    COORDINATOR
        .get()
        .and_then(|m| m.lock().ok())
        .and_then(|c| c.last_milestones())
}

pub(crate) fn last_spawn_context() -> Option<String> {
    SPAWN_CTX.lock().ok().and_then(|g| g.clone())
}

pub(crate) fn tick_sample(now_ms: u64, now_unix_ms: u64, sample: TelemetrySample) -> (JoinSnapshot, Vec<JoinSnapshot>) {
    match coordinator().lock() {
        Ok(mut c) => {
            c.sample(now_ms, now_unix_ms, sample);
            let edges = c.drain_edges();
            (c.snapshot().clone(), edges)
        }
        Err(_) => (JoinSnapshot::default(), Vec::new()),
    }
}

pub(crate) fn save_sizes_if_dirty() {
    let dirty = COORDINATOR
        .get()
        .and_then(|m| m.lock().ok())
        .and_then(|mut c| c.take_dirty_sizes());
    let Some(stage_sizes) = dirty else { return };
    let path = SIZES_PATH
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(default_sizes_path);
    if let Err(e) = stage_sizes.save(&path) {
        crate::log(&format!("join: could not save {}: {e}", path.display()));
    }
}

// ---------------------------------------------------------------------------
// Public event entry points called from hooks, autojoin, bench, diag, modsync
// ---------------------------------------------------------------------------

pub fn on_querying_server(target: &str, source: JoinSource, expected_map: Option<&str>) {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    with_coord(|c| c.on_querying_server(target, source, expected_map, now_ms, unix_ms));
}

pub fn on_handover_waiting(target: &str) {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    with_coord(|c| c.on_handover_waiting(target, now_ms, unix_ms));
}

pub fn on_updating_payload() {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    with_coord(|c| c.on_updating_payload(now_ms, unix_ms));
}

pub fn on_downloading_mods(ready: usize, total: usize, mb: u64) {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    with_coord(|c| c.on_downloading_mods(ready, total, mb, now_ms, unix_ms));
}

#[allow(dead_code)]
pub fn on_mod_summary(summary: ModSyncSummary) {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    with_coord(|c| c.on_mod_summary(summary, now_ms, unix_ms));
}

pub fn on_connect_open_sent(target: &str, source: JoinSource) {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    with_coord(|c| c.on_connecting(target, source, StageSubstate::ConnectOpenSent, now_ms, unix_ms));
}

pub fn on_connecting(target: &str, source: JoinSource, substate: StageSubstate) {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    with_coord(|c| c.on_connecting(target, source, substate, now_ms, unix_ms));
}

pub fn on_connect_substate(substate: StageSubstate) {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    with_coord(|c| c.on_connect_substate(substate, now_ms, unix_ms));
}

pub fn on_load_game_data(mod_count: usize, mod_ids: &[u64]) {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    with_coord(|c| c.on_load_game_data(mod_count, mod_ids, now_ms, unix_ms));
}

pub fn on_load_map(map: &str) {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    with_coord(|c| c.on_load_map(map, now_ms, unix_ms));
}

pub fn on_spawning(map: &str) {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    with_coord(|c| c.on_spawning(map, now_ms, unix_ms));
}

pub fn on_join_failed(kind: FailureKind, summary: &str, next_step: &str) {
    let failure = JoinFailure {
        kind,
        stage: JoinStage::Idle,
        summary: summary.to_string(),
        detail: None,
        next_step: next_step.to_string(),
        engine_code: None,
        exit_code: None,
        crash_files: Vec::new(),
        frames: Vec::new(),
    };
    let _ = on_failure(failure);
}

/// Records a terminal join failure in the coordinator, flushes `openark-join-state.json`
/// immediately, wakes the publisher, and returns legacy [`FailureContext`] for `diag/failures.rs`.
pub fn on_failure(failure: JoinFailure) -> FailureContext {
    crate::loadfix::set_mem_cache_enabled(false);
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    let (before, after, milestones) = match coordinator().lock() {
        Ok(mut c) => {
            let before = c.on_failure(failure, now_ms, unix_ms);
            crate::focusfix::set_join_active(false);
            (before, c.snapshot().clone(), c.last_milestones())
        }
        Err(_) => (JoinSnapshot::default(), JoinSnapshot::default(), None),
    };
    let _ = publisher::write_snapshot_atomic(&publisher::state_file_path(), &after);
    publisher::wake();

    let (mods_state, mods_ready, mods_total, mods_mb) = match &before.mods {
        Some(m) => {
            let mb = if before.stage == JoinStage::SyncMods {
                before.progress.bytes_done / 1_048_576
            } else {
                0
            };
            (
                format!("{}/{} ({})", m.ready, m.total, m.source.as_str()),
                m.ready as usize,
                m.total as usize,
                mb,
            )
        }
        None => ("none".to_string(), 0, 0, 0),
    };
    let (wire, served) = crate::loadfix::stream_file::quick_io_stats().unwrap_or((0, 0));
    let fs_read = crate::loadfix::file_index_stats().total_bytes_read;
    FailureContext {
        stage: before.stage.as_str(),
        map: before.map.unwrap_or_default(),
        elapsed_ms: after.elapsed_ms,
        stage_ms: before.stage_elapsed_ms,
        bytes_read: fs_read.max(served).max(before.totals.served_bytes),
        stream_wire_bytes: wire.max(before.totals.network_bytes),
        stream_rate_bps: before.progress.net_bps.max(before.progress.read_bps),
        mods_state,
        mods_ready,
        mods_total,
        mods_mb,
        milestones,
    }
}

pub fn on_game_context(map: &str, loading: bool, has_pawn: bool, net_mode: Option<i32>, has_controller: bool, spawn_ui_visible: bool) {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    crate::focusfix::set_async_loading(loading);
    if has_pawn {
        crate::loadfix::set_mem_cache_enabled(false);
    } else if !loading && is_menu_map(map) {
        crate::loadfix::trigger_menu_prewarm();
    }
    update_spawn_ctx(net_mode, has_controller, spawn_ui_visible);
    let became_in_world = with_coord(|c| {
        let was = c.stage();
        c.on_game_context(map, loading, has_pawn, has_controller, spawn_ui_visible, now_ms, unix_ms);
        was != JoinStage::InWorld && c.stage() == JoinStage::InWorld
    })
    .unwrap_or(false);
    if became_in_world {
        let snap = snapshot();
        let _ = publisher::write_snapshot_atomic(&publisher::state_file_path(), &snap);
        save_sizes_if_dirty();
    }
}

pub fn on_game_poll(map: &str, loading: bool, has_pawn: bool, net_mode: Option<i32>, has_controller: bool, spawn_ui_visible: bool) {
    let (now_ms, unix_ms) = (crate::diag::elapsed_ms(), now_unix_ms());
    update_spawn_ctx(net_mode, has_controller, spawn_ui_visible);
    if let Ok(mut c) = coordinator().lock() {
        let before = c.stage();
        let before_sub = c.snapshot().substate;
        c.on_game_poll(map, loading, has_pawn, has_controller, spawn_ui_visible, now_ms, unix_ms);
        if c.stage() != before || c.snapshot().substate != before_sub {
            publisher::wake();
        }
    }
    native_hide::sync_patch();
}

fn update_spawn_ctx(net_mode: Option<i32>, has_controller: bool, spawn_ui_visible: bool) {
    if let Ok(mut g) = SPAWN_CTX.lock() {
        let mode_s = match net_mode {
            Some(0) => "standalone",
            Some(1) => "dedicated",
            Some(2) => "listen",
            Some(3) => "client",
            _ => "none",
        };
        *g = Some(format!(
            "net_mode={mode_s} has_controller={has_controller} spawn_ui={spawn_ui_visible}"
        ));
    }
}

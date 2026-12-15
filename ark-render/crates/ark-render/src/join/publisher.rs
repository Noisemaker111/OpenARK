//! Off-thread 1 Hz join-state publisher (`openark-join-pub`).
//!
//! Runs independently of `GameThread` so `<win64>/openark-join-state.json`, the 20 Hz
//! in-game overlay, and `ark-render-diag.jsonl` (`join_stage` on every edge + `join_progress`
//! every 15 s) stay continuously live with real byte/asset rates, ETAs, and stuck frames
//! throughout multi-minute synchronous `LoadGameMods` and `LoadMap` calls.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ark_contracts::join::{
    DIAG_KIND_JOIN_PROGRESS, DIAG_KIND_JOIN_STAGE, JOIN_STATE_FILE, JoinSnapshot, JoinStage, StageSubstate,
    display_line,
};

use super::coordinator::TelemetrySample;
use crate::tiny_overlay::Counters;

/// Periodic snapshot publish interval while a join/boot is active (1 Hz).
const PUBLISH_INTERVAL: Duration = Duration::from_secs(1);
/// Periodic `join_progress` diag line cadence while active (15 s per Stage 115 design).
const PROGRESS_DIAG_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Default)]
struct WakeState {
    stop: bool,
    wake_seq: u64,
}

static STARTED: AtomicBool = AtomicBool::new(false);
static WAKE: OnceLock<(Mutex<WakeState>, Condvar)> = OnceLock::new();
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

fn wake_pair() -> &'static (Mutex<WakeState>, Condvar) {
    WAKE.get_or_init(|| (Mutex::new(WakeState::default()), Condvar::new()))
}

/// Wakes the publisher immediately after a stage, substate, or failure transition.
pub fn wake() {
    let (lock, cv) = wake_pair();
    if let Ok(mut g) = lock.lock() {
        g.wake_seq = g.wake_seq.saturating_add(1);
        cv.notify_all();
    }
}

pub fn state_file_path() -> PathBuf {
    crate::exe_dir().join(JOIN_STATE_FILE)
}

/// Reads `<win64>/openark-join-state.json` if present and valid (for hot-swap/app handoff).
pub fn read_persisted_state() -> Option<JoinSnapshot> {
    let bytes = std::fs::read(state_file_path()).ok()?;
    serde_json::from_slice::<JoinSnapshot>(&bytes).ok()
}

/// Atomically writes `snap` to `path` via sibling `.tmp` + rename.
pub fn write_snapshot_atomic(path: &Path, snap: &JoinSnapshot) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec(snap).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &json)?;
    std::fs::rename(&tmp, path)
}

pub fn start() {
    if !crate::in_shootergame() || crate::host::is_deactivated() {
        return;
    }
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let handle = std::thread::Builder::new()
        .name("openark-join-pub".into())
        .spawn(publisher_loop);
    match handle {
        Ok(h) => {
            if let Ok(mut g) = THREAD.lock() {
                *g = Some(h);
            }
        }
        Err(_) => {
            STARTED.store(false, Ordering::Release);
        }
    }
}

pub fn stop() {
    if let Some((lock, cv)) = WAKE.get() {
        if let Ok(mut g) = lock.lock() {
            g.stop = true;
            cv.notify_all();
        }
    }
    if let Some(h) = THREAD.lock().ok().and_then(|mut g| g.take()) {
        let _ = h.join();
    }
    // Persist the latest snapshot once more before hot-swap unload.
    let snap = super::snapshot();
    if !snap.join_id.is_empty() || snap.stage != JoinStage::Idle {
        let _ = write_snapshot_atomic(&state_file_path(), &snap);
    }
    super::save_sizes_if_dirty();
}

fn sample_os_io_and_ram() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessIoCounters, IO_COUNTERS};
    let mut io: IO_COUNTERS = unsafe { core::mem::zeroed() };
    unsafe { GetProcessIoCounters(GetCurrentProcess(), &mut io) };
    let mut mem: PROCESS_MEMORY_COUNTERS = unsafe { core::mem::zeroed() };
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut mem, core::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32) };
    (io.ReadTransferCount, (mem.PagefileUsage / 1_048_576) as u64)
}

fn collect_sample(now_ms: u64, prev_counters: Counters) -> TelemetrySample {
    let stream = crate::loadfix::stream_file::live_snapshot();
    let counters = stream
        .as_ref()
        .map(|s| Counters::from_live(&s.counters, prev_counters))
        .unwrap_or(prev_counters);
    let last_path = stream.as_ref().and_then(|s| s.last_path.clone());
    let last_umap = stream
        .as_ref()
        .and_then(|s| s.last_umap.as_ref().map(|p| (s.counters.umap_opens, p.clone())));
    let fi = crate::loadfix::file_index_stats();
    let (os_read_bytes, ram_mb) = sample_os_io_and_ram();
    let last_tick = crate::bench::probe::last_tick_ms();
    let gt_quiet_ms = if last_tick == 0 { now_ms } else { now_ms.saturating_sub(last_tick) };
    let mod_dl = crate::modsync::download_progress();
    let mod_summary = crate::modsync::live_summary();

    let mut top_frames = crate::diag::loadprofile::current_top_frames(8);
    if top_frames.is_empty() {
        top_frames = crate::bench::probe::latest_stuck_frames();
    }

    TelemetrySample {
        counters,
        os_read_bytes: os_read_bytes.max(fi.total_bytes_read),
        assets_opened: fi.assets_opened,
        ram_mb,
        gt_quiet_ms,
        last_path,
        last_umap,
        mod_dl,
        mod_summary,
        missing_mod_id: None,
        spawn_context: super::last_spawn_context(),
        top_frames,
        handover_timeout_secs: Some(ark_contracts::handover::FREEZE_LIMIT_SECS + 5),
    }
}

fn publisher_loop() {
    let (lock, cv) = wake_pair();
    let mut last_seq_written: u64 = 0;
    let mut last_progress_diag = Instant::now();
    let mut last_counters = Counters::default();
    let mut seen_wake: u64 = 0;
    let path = state_file_path();

    loop {
        {
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if guard.stop || crate::host::is_deactivated() {
                break;
            }
            if guard.wake_seq == seen_wake {
                let (g2, _) = cv
                    .wait_timeout(guard, PUBLISH_INTERVAL)
                    .unwrap_or_else(|e| e.into_inner());
                if g2.stop || crate::host::is_deactivated() {
                    break;
                }
                seen_wake = g2.wake_seq;
            } else {
                seen_wake = guard.wake_seq;
            }
        }

        let now_ms = crate::diag::elapsed_ms();
        let now_unix_ms = super::now_unix_ms();
        let sample = collect_sample(now_ms, last_counters);
        last_counters = sample.counters;

        let (snap, edges) = super::tick_sample(now_ms, now_unix_ms, sample);
        super::save_sizes_if_dirty();
        super::native_hide::sync_patch();

        for edge in &edges {
            emit_diag_snapshot(DIAG_KIND_JOIN_STAGE, edge);
            if matches!(
                edge.stage,
                JoinStage::ConnectServer
                    | JoinStage::LoadGameData
                    | JoinStage::LoadMap
                    | JoinStage::Spawning
                    | JoinStage::InWorld
                    | JoinStage::Failed
            ) {
                let map = edge.map.as_deref().unwrap_or("");
                crate::loadfix::stream_file::log_stage_snapshot(edge.stage.as_str(), map);
            }
        }

        if !edges.is_empty() {
            last_progress_diag = Instant::now();
        } else if snap.stage.is_active() && last_progress_diag.elapsed() >= PROGRESS_DIAG_INTERVAL {
            emit_diag_snapshot(DIAG_KIND_JOIN_PROGRESS, &snap);
            last_progress_diag = Instant::now();
        }

        let should_write = !edges.is_empty()
            || (snap.stage.is_active() && snap.seq != last_seq_written)
            || (snap.stage.is_terminal() && snap.seq != last_seq_written);
        if should_write {
            if let Err(e) = write_snapshot_atomic(&path, &snap) {
                crate::log(&format!("join/publisher: write {} failed: {e}", path.display()));
            } else {
                last_seq_written = snap.seq;
            }
        }
    }
}

/// Emits a structured `join_stage` or `join_progress` line into `ark-render-diag.jsonl`.
///
/// Includes both the canonical Stage 115 fields (`join_id`, `seq`, `stage`, `substate`,
/// `elapsed_ms`, `stage_elapsed_ms`, `bytes_done`, `bytes_expected`, `read_bps`, `net_bps`,
/// `eta_secs`, `assets_opened`, `ram_mb`, `gt_quiet_ms`) and the Stage 111 keys
/// (`stage_ms`, `bytes_read`, `stream_wire_bytes`, `stream_rate_bps`, `mods_ready`,
/// `mods_total`, `mods_mb`) for rolling compatibility until Stage 115.3 ships.
pub fn emit_diag_snapshot(kind: &str, snap: &JoinSnapshot) {
    let msg = display_line(snap);
    let p = &snap.progress;
    let esc = crate::diag::json_escape;
    let mut extra = format!(
        "\"join_id\":\"{}\",\"seq\":{},\"stage\":\"{}\",\"elapsed_ms\":{},\"stage_elapsed_ms\":{},\"stage_ms\":{},\"bytes_done\":{},\"bytes_read\":{},\"stream_wire_bytes\":{},\"read_bps\":{},\"net_bps\":{},\"stream_rate_bps\":{},\"assets_opened\":{},\"ram_mb\":{},\"gt_quiet_ms\":{}",
        esc(&snap.join_id),
        snap.seq,
        snap.stage.as_str(),
        snap.elapsed_ms,
        snap.stage_elapsed_ms,
        snap.stage_elapsed_ms,
        p.bytes_done,
        snap.totals.served_bytes.max(p.bytes_done),
        snap.totals.network_bytes,
        p.read_bps,
        p.net_bps,
        p.net_bps,
        snap.totals.assets_opened.max(p.items_done),
        snap.totals.ram_mb,
        snap.totals.gt_quiet_ms,
    );
    if snap.substate != StageSubstate::None {
        extra.push_str(&format!(",\"substate\":\"{}\"", snap.substate.as_str()));
    }
    if let Some(exp) = p.bytes_expected {
        extra.push_str(&format!(",\"bytes_expected\":{exp}"));
    }
    if let Some(exp_i) = p.items_expected {
        extra.push_str(&format!(",\"items_expected\":{exp_i}"));
    }
    if let Some(eta) = p.eta_secs {
        extra.push_str(&format!(",\"eta_secs\":{eta}"));
    }
    if let Some(map) = snap.map.as_deref().filter(|m| !m.is_empty()) {
        extra.push_str(&format!(",\"map\":\"{}\"", esc(map)));
    }
    if let Some(m) = &snap.mods {
        let mb = if snap.stage == JoinStage::SyncMods { p.bytes_done / 1_048_576 } else { 0 };
        extra.push_str(&format!(
            ",\"mods_ready\":{},\"mods_total\":{},\"mods_mb\":{},\"mod_source\":\"{}\"",
            m.ready,
            m.total,
            mb,
            m.source.as_str(),
        ));
    }
    if let Some(st) = &snap.stuck {
        extra.push_str(&format!(
            ",\"stuck\":\"{}\",\"stuck_quiet_secs\":{}",
            st.reason.as_str(),
            st.quiet_secs,
        ));
    }
    if let Some(f) = &snap.failure {
        extra.push_str(&format!(
            ",\"failure_kind\":\"{}\",\"failed\":true",
            f.kind.as_str(),
        ));
    }
    if kind == DIAG_KIND_JOIN_PROGRESS {
        extra.push_str(",\"pending\":true");
    }
    crate::diag::event(kind, &msg, &extra);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::join::{JOIN_STATE_SCHEMA, JoinOwner, JoinSource};

    #[test]
    fn write_snapshot_atomic_round_trips_join_snapshot() {
        let dir = std::env::temp_dir().join(format!("openark-join-pub-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(JOIN_STATE_FILE);
        let snap = JoinSnapshot {
            schema: JOIN_STATE_SCHEMA,
            join_id: "j-test-1".into(),
            seq: 42,
            owner: JoinOwner::Payload,
            source: JoinSource::AppButton,
            stage: JoinStage::LoadGameData,
            map: Some("TheIsland".into()),
            ..Default::default()
        };
        write_snapshot_atomic(&path, &snap).expect("atomic write");
        let parsed: JoinSnapshot = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(parsed, snap);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

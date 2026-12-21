//! Live join observer reading `<win64>/openark-join-state.json` (Stage 115.3).
//!
//! Single truth consumer for the OpenARK app footer, CLI `game status`, `game join`, and
//! `game events`:
//! - Primary source: `<win64>/openark-join-state.json` (or `%LOCALAPPDATA%\OpenARK\openark-join-state.json`
//!   before `<win64>` exists during `SetupTiny`), watched via `ReadDirectoryChangesW`
//!   (`game_watch::dir_watcher`) and reconciled with OS process liveness + UE4 crash files
//!   (`ark_contracts::join::reconcile_process` + `game_watch::crash`).
//! - Zero latching: whenever a newer `join_id` or newer non-terminal stage arrives, any prior
//!   `Failed` / `Crashed` / `Closed` state clears immediately.
//! - Legacy compatibility: falls back to `game_watch::Watch` / `game_watch::snapshot_from_files`
//!   ONLY when `openark-join-state.json` is absent (older payload builds).

use crate::game_watch::events::{from_diag, EventStream as LegacyEventStream};
use crate::game_watch::{self, crash, Poll, Stage as LegacyStage, Watch as LegacyWatch, WatchConfig};
use ark_contracts::agent_ui::AgentEvent;
use ark_contracts::join::{
    clean_map_name, detect_stuck, display_line, display_title, reconcile_process, FailureKind, InstallMode,
    JoinFailure, JoinOwner, JoinSnapshot, JoinSource, JoinStage, ModSyncSummary, ModTransferSource, ProgressMetric,
    StageSubstate, StuckProbe, JOIN_STATE_FILE, JOIN_STATE_SCHEMA,
};
use serde::Serialize;
use serde_json::Value;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Crash files may land a few seconds before a join's start timestamp is stamped.
const CRASH_SINCE_SLACK_MS: u64 = 5_000;
/// Fallback crash window when a snapshot has `started_unix_ms == 0`.
const FALLBACK_CRASH_WINDOW: Duration = Duration::from_secs(120);

static JOIN_ID_COUNTER: AtomicU64 = AtomicU64::new(1);
static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Configuration for [`JoinObserver`] and one-shot [`snapshot_from_files`].
#[derive(Debug, Clone)]
pub struct ObserverConfig {
    /// `<install>/ShooterGame/Binaries/Win64` holding `openark-join-state.json` and `ark-render-diag.jsonl`.
    pub win64: PathBuf,
    /// Steam library `steamapps` folders (used only by legacy `game_watch` fallback).
    pub steamapps_dirs: Vec<PathBuf>,
    /// Optional pre-launch app state file (`%LOCALAPPDATA%\OpenARK\openark-join-state.json`)
    /// used when `win64` does not exist yet (e.g. during `SetupTiny`).
    pub app_state_file: Option<PathBuf>,
}

impl ObserverConfig {
    pub fn from_win64(win64: PathBuf) -> Self {
        ObserverConfig {
            win64,
            steamapps_dirs: Vec::new(),
            app_state_file: None,
        }
    }

    pub fn watch_config(&self) -> WatchConfig {
        WatchConfig {
            win64: self.win64.clone(),
            steamapps_dirs: self.steamapps_dirs.clone(),
        }
    }
}

impl From<WatchConfig> for ObserverConfig {
    fn from(cfg: WatchConfig) -> Self {
        ObserverConfig {
            win64: cfg.win64,
            steamapps_dirs: cfg.steamapps_dirs,
            app_state_file: None,
        }
    }
}

/// Unified status returned by [`JoinObserver::poll`] and CLI `game status`.
///
/// When `typed == true`, `line` and `title` are exact outputs of [`display_line`] and
/// [`display_title`] over `snapshot`, matching the in-game overlay byte-for-byte.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ObservedStatus {
    /// True when backed by `openark-join-state.json` or an app-published [`JoinSnapshot`];
    /// false when fallen back to legacy `game_watch` replay.
    pub typed: bool,
    pub running: bool,
    /// One-line human status (`display_line(&snapshot)` when `typed == true`).
    pub line: String,
    /// Short title (`display_title(&snapshot)` when `typed == true`).
    pub title: String,
    #[serde(flatten)]
    pub snapshot: JoinSnapshot,
    /// Symbolizable UE4 crash details when a crash dump/stack was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crash: Option<game_watch::Crash>,
    /// Legacy `game_watch::Snapshot`, populated only when `typed == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub legacy: Option<game_watch::Snapshot>,
}

impl ObservedStatus {
    pub fn idle() -> Self {
        let snapshot = JoinSnapshot {
            schema: JOIN_STATE_SCHEMA,
            stage: JoinStage::Idle,
            ..Default::default()
        };
        ObservedStatus {
            typed: false,
            running: false,
            line: "ARK is closed.".into(),
            title: display_title(&snapshot),
            snapshot,
            crash: None,
            legacy: Some(game_watch::Snapshot::idle()),
        }
    }

    pub fn from_typed(snapshot: JoinSnapshot, running: bool, crash: Option<game_watch::Crash>) -> Self {
        let line = display_line(&snapshot);
        let title = display_title(&snapshot);
        ObservedStatus {
            typed: true,
            running,
            line,
            title,
            snapshot,
            crash,
            legacy: None,
        }
    }

    pub fn from_legacy(legacy: game_watch::Snapshot) -> Self {
        let snapshot = legacy_to_join_snapshot(&legacy);
        let running = legacy.running;
        let line = legacy.display_line();
        let title = display_title(&snapshot);
        let crash = legacy.crash.clone();
        ObservedStatus {
            typed: false,
            running,
            line,
            title,
            snapshot,
            crash,
            legacy: Some(legacy),
        }
    }

    /// True when the status should be highlighted as a warning/error in the app footer.
    pub fn is_warning_or_error(&self) -> bool {
        if self.typed {
            matches!(self.snapshot.stage, JoinStage::Failed | JoinStage::Crashed) || self.snapshot.stuck.is_some()
        } else {
            self.legacy.as_ref().is_some_and(|l| {
                matches!(l.stage, LegacyStage::Error | LegacyStage::Crashed) || l.mods_stalled
            })
        }
    }

    /// Recompute `line`, `title`, and `snapshot.failure` after `self.crash` is symbolized.
    pub fn refresh_after_symbolize(&mut self) {
        if let Some(c) = self.crash.as_ref() {
            if self.typed && self.snapshot.stage == JoinStage::Crashed {
                let stage = self.snapshot.failure.as_ref().map_or(JoinStage::Crashed, |f| f.stage);
                let exit_code = self.snapshot.failure.as_ref().and_then(|f| f.exit_code);
                self.snapshot.failure = Some(crash_to_join_failure(c, stage, exit_code));
                self.line = display_line(&self.snapshot);
                self.title = display_title(&self.snapshot);
            } else if let Some(leg) = self.legacy.as_mut() {
                leg.crash = Some(c.clone());
                if leg.stage == LegacyStage::Crashed {
                    leg.line = format!("ARK crashed: {}.", c.headline());
                    self.line = leg.display_line();
                }
            }
        }
    }
}

/// `<win64>/openark-join-state.json`.
pub fn state_file_path(win64: &Path) -> PathBuf {
    win64.join(JOIN_STATE_FILE)
}

/// `%LOCALAPPDATA%\OpenARK\openark-join-state.json` (used before `<win64>` exists).
pub fn app_state_file_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OpenARK").join(JOIN_STATE_FILE))
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Allocate a unique join identifier for an app-initiated join (`SetupTiny` / `LaunchGame`).
pub fn new_join_id() -> String {
    let seq = JOIN_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("j-{:x}-{:x}-{seq}", now_unix_ms(), std::process::id())
}

#[derive(Debug)]
enum ReadState {
    Absent,
    Ready(JoinSnapshot),
    TransientError,
}

fn read_state_file(path: &Path) -> ReadState {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<JoinSnapshot>(&bytes) {
            Ok(snap) => ReadState::Ready(snap),
            Err(_) => ReadState::TransientError,
        },
        Err(e) if e.kind() == ErrorKind::NotFound => ReadState::Absent,
        Err(_) => ReadState::TransientError,
    }
}

/// Read and parse a [`JoinSnapshot`] file if it exists and is valid JSON.
pub fn read_snapshot_file(path: &Path) -> Option<JoinSnapshot> {
    match read_state_file(path) {
        ReadState::Ready(s) => Some(s),
        ReadState::Absent | ReadState::TransientError => None,
    }
}

/// Atomically write `snap` to `path` via a sibling temp file + rename.
pub fn write_snapshot_file(path: &Path, snap: &JoinSnapshot) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create join state dir: {e}"))?;
    }
    let bytes = serde_json::to_vec(snap).map_err(|e| format!("Could not serialize join snapshot: {e}"))?;
    let n = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}.{n}.tmp", std::process::id()));
    std::fs::write(&tmp, &bytes).map_err(|e| format!("Could not write join state temp file: {e}"))?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Could not replace join state file: {e}"));
    }
    Ok(())
}

/// Append a scrubbed pre-launch `JoinSnapshot` into the app diagnostics trail (`app.log`),
/// and wake the diagnostics background thread immediately on `stuck`, `failed`, or `crashed`.
pub fn record_app_join_diag(snap: &JoinSnapshot, is_progress: bool) {
    let mut clean = snap.clone();
    clean.target_address = None;
    if let Some(f) = clean.failure.as_mut() {
        f.crash_files.clear();
    }
    if let Ok(json) = serde_json::to_string(&clean) {
        let tag = if is_progress { "JOIN_PROGRESS" } else { "JOIN_STAGE" };
        crate::app_crash::note(format!("{tag} {json}"));
    }
    if snap.stuck.is_some() || matches!(snap.stage, JoinStage::Failed | JoinStage::Crashed) {
        crate::diagnostics::wake_background();
    }
}

/// Convert a UE4 [`game_watch::Crash`] into the shared contract's [`JoinFailure`].
pub fn crash_to_join_failure(c: &game_watch::Crash, stage: JoinStage, exit_code: Option<i64>) -> JoinFailure {
    let crash_files: Vec<String> = [&c.dump, &c.crashstack]
        .into_iter()
        .flatten()
        .map(|p| p.display().to_string())
        .collect();
    let frames: Vec<String> = c.frames.iter().map(crash::Frame::label).collect();
    JoinFailure {
        kind: FailureKind::GameCrashed,
        stage,
        summary: c.headline(),
        detail: c.exception.clone(),
        next_step: "Close ARK's crash window and launch again. If it repeats, run `OpenARK.exe game crash`.".into(),
        engine_code: c.exception_code.map(|code| format!("{code:#010X}")),
        exit_code,
        crash_files,
        frames,
    }
}

/// Project a legacy [`game_watch::Snapshot`] into a [`JoinSnapshot`] for uniform consumers
/// when `openark-join-state.json` is absent (older payload compatibility).
pub fn legacy_to_join_snapshot(s: &game_watch::Snapshot) -> JoinSnapshot {
    let stage = match s.stage {
        LegacyStage::Idle => JoinStage::Idle,
        LegacyStage::Starting => JoinStage::LaunchGame,
        LegacyStage::PayloadLoaded | LegacyStage::Menu => JoinStage::BootGame,
        LegacyStage::InstallingMods => JoinStage::SyncMods,
        LegacyStage::Joining => JoinStage::ConnectServer,
        LegacyStage::LoadingMap => JoinStage::LoadMap,
        LegacyStage::InGame => JoinStage::InWorld,
        LegacyStage::Closed => JoinStage::Closed,
        LegacyStage::Error => JoinStage::Failed,
        LegacyStage::Crashed => JoinStage::Crashed,
    };
    let install_mode = match s.install.as_deref() {
        Some("full") => InstallMode::Full,
        _ => InstallMode::Tiny,
    };
    let owner = match s.stage {
        LegacyStage::Idle | LegacyStage::Starting => JoinOwner::App,
        _ => JoinOwner::Payload,
    };
    let mods = match (s.mods_ready, s.mods_total) {
        (Some(r), Some(t)) => Some(ModSyncSummary {
            ready: r as u32,
            total: t as u32,
            source: ModTransferSource::SteamWorkshop,
            items: Vec::new(),
        }),
        _ => None,
    };
    let progress = ProgressMetric {
        bytes_done: s.stream_bytes.unwrap_or(0),
        read_bps: s.stream_speed_bps.unwrap_or(0),
        items_done: s.stream_files.unwrap_or(0),
        ..Default::default()
    };
    let failure = match s.stage {
        LegacyStage::Crashed => s
            .crash
            .as_ref()
            .map(|c| crash_to_join_failure(c, stage, s.exit_code))
            .or_else(|| {
                Some(JoinFailure {
                    kind: FailureKind::GameCrashed,
                    stage,
                    summary: s.line.clone(),
                    detail: s.detail.clone(),
                    next_step: s.next_step.clone().unwrap_or_default(),
                    exit_code: s.exit_code,
                    ..Default::default()
                })
            }),
        LegacyStage::Error => Some(JoinFailure {
            kind: FailureKind::Unknown,
            stage,
            summary: s.error.clone().unwrap_or_else(|| s.line.clone()),
            detail: s.detail.clone(),
            next_step: s.next_step.clone().unwrap_or_default(),
            exit_code: s.exit_code,
            ..Default::default()
        }),
        LegacyStage::Closed if s.exit_code.is_some_and(|c| c != 0) || s.error.is_some() => Some(JoinFailure {
            kind: FailureKind::ProcessExited,
            stage,
            summary: s.error.clone().unwrap_or_else(|| s.line.clone()),
            detail: s.detail.clone(),
            next_step: s.next_step.clone().unwrap_or_default(),
            exit_code: s.exit_code,
            ..Default::default()
        }),
        _ => None,
    };
    let elapsed_ms = s.started_secs_ago.unwrap_or(0).saturating_mul(1000);
    JoinSnapshot {
        schema: JOIN_STATE_SCHEMA,
        owner,
        install_mode,
        pid: s.pid,
        payload_version: s.payload_version,
        target_label: s.target.clone().unwrap_or_default(),
        map: s.map.clone(),
        stage,
        elapsed_ms,
        stage_elapsed_ms: elapsed_ms,
        progress,
        mods,
        failure,
        ..Default::default()
    }
}

/// Decide whether `incoming` should replace `prev` without ever latching stale failures.
fn should_accept_snapshot(prev: &JoinSnapshot, incoming: &JoinSnapshot) -> bool {
    if incoming.join_id != prev.join_id {
        if !incoming.join_id.is_empty() {
            // Different join_id: always clear a prior terminal state when a non-terminal join arrives,
            // or accept any newer/concurrent timestamped join.
            return (prev.stage.is_terminal() && !incoming.stage.is_terminal())
                || incoming.updated_unix_ms >= prev.updated_unix_ms
                || incoming.started_unix_ms >= prev.started_unix_ms;
        }
        // Incoming has empty join_id: still accept if non-terminal replaces terminal or newer.
        return (prev.stage.is_terminal() && !incoming.stage.is_terminal())
            || incoming.updated_unix_ms > prev.updated_unix_ms
            || incoming.seq > prev.seq;
    }

    // Same join_id:
    if prev.stage.is_terminal() && !incoming.stage.is_terminal() {
        return true;
    }
    if incoming.seq > prev.seq {
        return true;
    }
    if incoming.updated_unix_ms > prev.updated_unix_ms {
        return true;
    }
    if incoming.owner == JoinOwner::Payload && prev.owner == JoinOwner::App {
        return true;
    }
    incoming.seq == prev.seq && incoming != prev
}

fn since_for_snapshot(snap: &JoinSnapshot, fallback: SystemTime) -> SystemTime {
    if snap.started_unix_ms > 0 {
        let ms = snap.started_unix_ms.saturating_sub(CRASH_SINCE_SLACK_MS);
        UNIX_EPOCH + Duration::from_millis(ms)
    } else {
        fallback
    }
}

fn apply_launch_stuck(snap: &mut JoinSnapshot, running: bool, now_unix_ms: u64) {
    if snap.stage == JoinStage::LaunchGame && snap.owner == JoinOwner::App {
        if snap.started_unix_ms > 0 {
            snap.elapsed_ms = now_unix_ms.saturating_sub(snap.started_unix_ms);
        }
        if snap.stage_started_unix_ms > 0 {
            snap.stage_elapsed_ms = now_unix_ms.saturating_sub(snap.stage_started_unix_ms);
        }
        if snap.stuck.is_none() {
            snap.stuck = detect_stuck(
                snap,
                &StuckProbe {
                    process_alive: running,
                    ..Default::default()
                },
            );
        }
    }
}

/// One-shot status read for CLI `OpenARK.exe game status`.
///
/// Reads `<win64>/openark-join-state.json` (or `cfg.app_state_file` when `<win64>` has no state
/// file yet), reconciles with OS process liveness + UE4 crash files, and falls back to legacy
/// `game_watch::snapshot_from_files` ONLY when `openark-join-state.json` is absent.
pub fn snapshot_from_files(cfg: &ObserverConfig, pid: Option<u32>, running: bool) -> ObservedStatus {
    snapshot_from_files_at(cfg, pid, running, now_unix_ms())
}

pub fn snapshot_from_files_at(
    cfg: &ObserverConfig,
    pid: Option<u32>,
    running: bool,
    now_ms: u64,
) -> ObservedStatus {
    let win64_state = state_file_path(&cfg.win64);
    let chosen: Option<(JoinSnapshot, PathBuf)> = match read_state_file(&win64_state) {
        ReadState::Ready(s) => Some((s, win64_state)),
        ReadState::Absent | ReadState::TransientError => cfg
            .app_state_file
            .as_ref()
            .and_then(|p| read_snapshot_file(p).map(|s| (s, p.clone()))),
    };

    let Some((mut raw, state_path)) = chosen else {
        let legacy = game_watch::snapshot_from_files(&cfg.watch_config(), pid, running);
        return ObservedStatus::from_legacy(legacy);
    };

    if running && raw.pid.is_none() {
        raw.pid = pid;
    }

    let file_mtime = std::fs::metadata(&state_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.checked_sub(FALLBACK_CRASH_WINDOW))
        .unwrap_or(UNIX_EPOCH);
    let since = since_for_snapshot(&raw, file_mtime);
    let crash_report = crash::logs_dir(&cfg.win64).and_then(|logs| crash::read_crash(&logs, since, None));
    let crash_failure = crash_report
        .as_ref()
        .map(|c| crash_to_join_failure(c, raw.stage, None));

    let mut reconciled = reconcile_process(Some(raw), running, None, crash_failure, now_ms);
    apply_launch_stuck(&mut reconciled, running, now_ms);
    let attach_crash = (reconciled.stage == JoinStage::Crashed).then_some(crash_report).flatten();
    ObservedStatus::from_typed(reconciled, running, attach_crash)
}

/// Incremental join observer for the OpenARK app GUI, CLI `game join`, and `game events`.
pub struct JoinObserver {
    cfg: ObserverConfig,
    pid: Option<u32>,
    legacy: LegacyWatch,
    /// Last raw snapshot accepted from disk or from the app (`SetupTiny` / `LaunchGame`).
    last_raw: Option<JoinSnapshot>,
    /// Pre-launch snapshot owned by the app (`owner == App`).
    app_snap: Option<JoinSnapshot>,
    /// Terminal `(join_id, seq)` already on disk when a live follow started (ignored so an old
    /// failure from a previous join never aborts a newly started join).
    ignored_terminal: Option<(String, u64)>,
    /// Crash files older than this belong to earlier joins.
    since: SystemTime,
    crash: Option<game_watch::Crash>,
    crash_seen: Option<(Option<PathBuf>, Option<PathBuf>, u64)>,
    #[cfg(windows)]
    dir_watchers: Vec<crate::game_watch::dir_watcher::DirWatcher>,
}

impl JoinObserver {
    pub fn new(
        cfg: ObserverConfig,
        pid: Option<u32>,
        install: Option<&str>,
        target: Option<String>,
    ) -> Self {
        let legacy = LegacyWatch::new(cfg.watch_config(), pid, install, target);
        JoinObserver {
            cfg,
            pid,
            legacy,
            last_raw: None,
            app_snap: None,
            ignored_terminal: None,
            since: SystemTime::now(),
            crash: None,
            crash_seen: None,
            #[cfg(windows)]
            dir_watchers: Vec::new(),
        }
    }

    pub fn set_pid(&mut self, pid: u32) {
        self.pid = Some(pid);
        self.legacy.set_pid(pid);
    }

    pub fn set_win64(&mut self, win64: PathBuf) {
        if win64 != self.cfg.win64 {
            self.cfg.win64 = win64.clone();
            self.legacy.set_win64(win64);
            self.crash = None;
            self.crash_seen = None;
        }
    }

    /// How many `ReadDirectoryChangesW` wake-up threads this observer runs.
    #[cfg(all(test, windows))]
    pub(crate) fn watching(&self) -> usize {
        self.dir_watchers.len()
    }

    pub fn win64(&self) -> &Path {
        &self.cfg.win64
    }

    pub fn mark_running(&mut self) {
        self.legacy.mark_running();
    }

    pub fn mark_joining(&mut self) {
        self.legacy.mark_joining();
    }

    /// Ignore a pre-existing terminal snapshot currently sitting in `openark-join-state.json`
    /// until a newer `join_id`, newer `seq`, or non-terminal stage arrives.
    pub fn ignore_prior_terminal(&mut self) {
        if let Some(s) = read_snapshot_file(&state_file_path(&self.cfg.win64)) {
            if s.stage.is_terminal() {
                self.ignored_terminal = Some((s.join_id, s.seq));
            }
        }
    }

    /// Publish an App-owned pre-launch snapshot (`SetupTiny` or `LaunchGame`) into this observer
    /// and persist it atomically to `<win64>/openark-join-state.json` (or `app_state_file` before
    /// `<win64>` exists).
    pub fn publish_app_snapshot(&mut self, mut snap: JoinSnapshot) {
        if snap.schema == 0 {
            snap.schema = JOIN_STATE_SCHEMA;
        }
        if snap.updated_unix_ms == 0 {
            snap.updated_unix_ms = now_unix_ms();
        }
        if self.last_raw.as_ref().is_none_or(|prev| prev.join_id != snap.join_id) {
            self.since = since_for_snapshot(&snap, SystemTime::now());
            self.crash = None;
            self.crash_seen = None;
        }
        self.ignored_terminal = None;
        self.app_snap = Some(snap.clone());
        self.last_raw = Some(snap.clone());

        let target = if self.cfg.win64.is_dir() {
            Some(state_file_path(&self.cfg.win64))
        } else {
            self.cfg.app_state_file.clone()
        };
        if let Some(path) = target {
            let _ = write_snapshot_file(&path, &snap);
        }
    }

    /// Clear any active App-owned snapshot (e.g. when `SetupTiny` is cancelled).
    pub fn clear_app_snapshot(&mut self) {
        self.app_snap = None;
        if self.last_raw.as_ref().is_some_and(|s| s.owner == JoinOwner::App) {
            self.last_raw = None;
        }
        if let Some(path) = self.cfg.app_state_file.as_ref() {
            if read_snapshot_file(path).is_some_and(|s| s.owner == JoinOwner::App) {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// Feed recorded legacy diag lines (used by `--screenshot` proof states).
    pub fn feed_legacy_lines(&mut self, lines: &[&str], now: Instant) {
        self.legacy.feed_lines(lines, now);
    }

    /// Start `ReadDirectoryChangesW` watchers for `openark-join-state.json`, `ark-render-diag.jsonl`,
    /// `crash-breadcrumb.txt`, and `Saved/Logs/*.{dmp,crashstack}`.
    #[cfg(windows)]
    pub fn start_watching<F: Fn() + Send + Sync + 'static>(&mut self, on_change: F) {
        use crate::game_watch::dir_watcher::DirWatcher;

        let on_change = std::sync::Arc::new(on_change);
        let mut watchers = Vec::new();
        if self.cfg.win64.is_dir() {
            let wake = on_change.clone();
            watchers.push(DirWatcher::start(
                &self.cfg.win64,
                is_win64_watched_file,
                move || wake(),
            ));
        }
        if let Some(logs) = crash::logs_dir(&self.cfg.win64).filter(|p| p.is_dir()) {
            let wake = on_change.clone();
            watchers.push(DirWatcher::start(&logs, crash::is_crash_file, move || wake()));
        }
        if let Some(app_dir) = self
            .cfg
            .app_state_file
            .as_ref()
            .and_then(|p| p.parent())
            .filter(|d| d.is_dir() && *d != self.cfg.win64.as_path())
        {
            let wake = on_change;
            watchers.push(DirWatcher::start(app_dir, is_state_file_name, move || wake()));
        }
        self.dir_watchers = watchers;
    }

    #[cfg(not(windows))]
    pub fn start_watching<F: Fn() + Send + Sync + 'static>(&mut self, _on_change: F) {}

    /// Poll `openark-join-state.json` (with legacy fallback only when absent) and reconcile with
    /// process liveness + UE4 crashes.
    pub fn poll(&mut self, proc: Poll, now: Instant) -> ObservedStatus {
        self.poll_at(proc, now, now_unix_ms())
    }

    pub fn poll_at(&mut self, proc: Poll, now: Instant, now_ms: u64) -> ObservedStatus {
        self.poll_lines_at(proc, now, now_ms).0
    }

    /// [`Self::poll`] plus newly appended lines from `ark-render-diag.jsonl`.
    pub fn poll_lines(&mut self, proc: Poll, now: Instant) -> (ObservedStatus, Vec<Value>) {
        self.poll_lines_at(proc, now, now_unix_ms())
    }

    pub fn poll_lines_at(&mut self, proc: Poll, now: Instant, now_ms: u64) -> (ObservedStatus, Vec<Value>) {
        let win64_state = state_file_path(&self.cfg.win64);
        let disk = read_state_file(&win64_state);

        let disk_absent = matches!(disk, ReadState::Absent);
        let disk_snap = match disk {
            ReadState::Ready(s) => {
                let ignored = self
                    .ignored_terminal
                    .as_ref()
                    .is_some_and(|(id, seq)| *id == s.join_id && *seq == s.seq && s.stage.is_terminal());
                if ignored {
                    None
                } else {
                    self.ignored_terminal = None;
                    Some(s)
                }
            }
            ReadState::Absent => None,
            ReadState::TransientError => {
                // Keep our cached typed snapshot across a transient write/rename glitch.
                None
            }
        };

        let app_disk_snap = if disk_snap.is_none() {
            self.cfg
                .app_state_file
                .as_ref()
                .and_then(|p| read_snapshot_file(p))
        } else {
            None
        };

        let incoming = disk_snap.or(app_disk_snap);

        if let Some(inc) = incoming {
            let accept = match &self.last_raw {
                None => true,
                Some(prev) => should_accept_snapshot(prev, &inc),
            };
            if accept {
                let new_join = self.last_raw.as_ref().is_none_or(|p| p.join_id != inc.join_id);
                if new_join {
                    self.since = since_for_snapshot(&inc, SystemTime::now());
                    self.crash = None;
                    self.crash_seen = None;
                }
                if inc.owner == JoinOwner::Payload {
                    self.app_snap = None;
                }
                self.last_raw = Some(inc);
            }
        } else if disk_absent && self.app_snap.is_none() && self.last_raw.is_none() {
            // `openark-join-state.json` is absent and no App snapshot is active -> legacy fallback.
            let (legacy_snap, lines) = self.legacy.poll_lines(proc, now);
            return (ObservedStatus::from_legacy(legacy_snap), lines);
        }

        // Typed mode: still drain new diag lines for `game events` without letting legacy state win.
        let lines = self.legacy.drain_diag_lines(now);
        let Some(mut raw) = self.last_raw.clone().or_else(|| self.app_snap.clone()) else {
            let (legacy_snap, more) = self.legacy.poll_lines(proc, now);
            let mut all = lines;
            all.extend(more);
            return (ObservedStatus::from_legacy(legacy_snap), all);
        };

        if proc.running && raw.pid.is_none() {
            raw.pid = self.pid;
        }
        self.scan_crash();
        let crash_failure = self
            .crash
            .as_ref()
            .map(|c| crash_to_join_failure(c, raw.stage, proc.exit_code));
        let mut reconciled = reconcile_process(Some(raw), proc.running, proc.exit_code, crash_failure, now_ms);
        apply_launch_stuck(&mut reconciled, proc.running, now_ms);
        let attach_crash = (reconciled.stage == JoinStage::Crashed)
            .then(|| self.crash.clone())
            .flatten();
        (ObservedStatus::from_typed(reconciled, proc.running, attach_crash), lines)
    }

    fn scan_crash(&mut self) {
        let Some(logs) = crash::logs_dir(&self.cfg.win64) else { return };
        let (stack, dump) = crash::newest_files(&logs, self.since);
        if stack.is_none() && dump.is_none() {
            return;
        }
        let len = |p: &Option<(PathBuf, SystemTime)>| {
            p.as_ref()
                .and_then(|(p, _)| std::fs::metadata(p).ok())
                .map_or(0, |m| m.len())
        };
        let key = (
            stack.as_ref().map(|s| s.0.clone()),
            dump.as_ref().map(|d| d.0.clone()),
            len(&stack) + len(&dump),
        );
        if self.crash_seen.as_ref() == Some(&key) {
            return;
        }
        if let Some(c) = crash::read_crash(&logs, self.since, self.legacy.exe_base()) {
            self.crash = Some(c);
            self.crash_seen = Some(key);
        }
    }
}

#[cfg(windows)]
fn is_state_file_name(name: &str) -> bool {
    name.eq_ignore_ascii_case(JOIN_STATE_FILE)
}

#[cfg(windows)]
fn is_win64_watched_file(name: &str) -> bool {
    name.eq_ignore_ascii_case(JOIN_STATE_FILE)
        || name.eq_ignore_ascii_case(game_watch::DIAG_LOG)
        || name.eq_ignore_ascii_case(game_watch::CRASH_BREADCRUMB)
}

/// Unified agent event stream backed by [`JoinObserver`] + `ark-render-diag.jsonl`.
///
/// Emits diag events (`screen`, `dialog`, `join_stage`, `connected`, `disconnected`, `mods`, ...)
/// plus live stage/stuck/crash/closed transitions from `openark-join-state.json`. Falls back to
/// legacy `game_watch::events::EventStream` when `openark-join-state.json` is absent.
pub struct JoinEventStream {
    observer: JoinObserver,
    legacy_stream: LegacyEventStream,
    last_typed_key: Option<(String, JoinStage, StageSubstate, bool)>,
    used_typed: bool,
}

impl JoinEventStream {
    pub fn new(cfg: ObserverConfig, pid: Option<u32>) -> Self {
        let mut observer = JoinObserver::new(cfg.clone(), pid, None, None);
        observer.mark_running();
        let legacy_stream = LegacyEventStream::new(cfg.watch_config(), pid);
        JoinEventStream {
            observer,
            legacy_stream,
            last_typed_key: None,
            used_typed: false,
        }
    }

    pub fn observer_mut(&mut self) -> &mut JoinObserver {
        &mut self.observer
    }

    pub fn poll(&mut self, proc: Poll, now: Instant) -> (ObservedStatus, Vec<AgentEvent>) {
        self.poll_at(proc, now, now_unix_ms())
    }

    pub fn poll_at(&mut self, proc: Poll, now: Instant, now_ms: u64) -> (ObservedStatus, Vec<AgentEvent>) {
        let state_exists = state_file_path(self.observer.win64()).is_file();
        if !self.used_typed && !state_exists {
            let (legacy_snap, evs) = self.legacy_stream.poll(proc, now);
            return (ObservedStatus::from_legacy(legacy_snap), evs);
        }
        self.used_typed = true;
        let (status, lines) = self.observer.poll_lines_at(proc, now, now_ms);
        let mut out: Vec<AgentEvent> = lines.iter().filter_map(from_diag).collect();

        let key = (
            status.snapshot.join_id.clone(),
            status.snapshot.stage,
            status.snapshot.substate,
            status.snapshot.stuck.is_some(),
        );
        if self.last_typed_key.as_ref() != Some(&key) {
            self.last_typed_key = Some(key);
            let already_has_stage = out.iter().any(|e| {
                e.kind == "join_stage" && e.value.as_deref() == Some(status.snapshot.stage.as_str())
            });
            if let Some(ev) = status_to_agent_event(&status, already_has_stage) {
                out.push(ev);
            }
        }
        (status, out)
    }
}

fn status_to_agent_event(status: &ObservedStatus, already_has_stage: bool) -> Option<AgentEvent> {
    let snap = &status.snapshot;
    let map = snap
        .map
        .as_deref()
        .map(clean_map_name)
        .filter(|m| !m.is_empty());
    let base = AgentEvent {
        map,
        ready: snap.mods.as_ref().map(|m| m.ready as u64),
        total: snap.mods.as_ref().map(|m| m.total as u64),
        ..AgentEvent::default()
    };
    match snap.stage {
        JoinStage::Crashed => Some(AgentEvent {
            kind: "crash".into(),
            text: Some(
                status
                    .crash
                    .as_ref()
                    .map_or_else(|| status.line.clone(), crate::game_watch::events::crash_text),
            ),
            ..base
        }),
        JoinStage::Closed => Some(AgentEvent {
            kind: "closed".into(),
            value: snap.failure.as_ref().and_then(|f| f.exit_code).map(|c| c.to_string()),
            text: Some(status.line.clone()),
            ..base
        }),
        JoinStage::Idle => None,
        stage if !already_has_stage => Some(AgentEvent {
            kind: "join_stage".into(),
            value: Some(stage.as_str().into()),
            text: Some(status.line.clone()),
            ..base
        }),
        _ => None,
    }
}

/// Recent session events from `ark-render-diag.jsonl` (now including typed `join_stage` lines),
/// plus the live `openark-join-state.json` stage if not already reflected in the tail.
pub fn recent_events(cfg: &ObserverConfig, max: usize) -> Vec<AgentEvent> {
    let mut all = crate::game_watch::events::recent(&cfg.watch_config(), max);
    if let Some(snap) = read_snapshot_file(&state_file_path(&cfg.win64)) {
        if snap.stage != JoinStage::Idle {
            let already = all
                .last()
                .is_some_and(|e| e.kind == "join_stage" && e.value.as_deref() == Some(snap.stage.as_str()));
            if !already {
                let status = ObservedStatus::from_typed(snap, true, None);
                if let Some(ev) = status_to_agent_event(&status, false) {
                    all.push(ev);
                    if all.len() > max {
                        let drop_n = all.len() - max;
                        all.drain(..drop_n);
                    }
                }
            }
        }
    }
    all
}

/// Build a pre-launch [`JoinSnapshot`] for `LaunchGame` (`owner = App`).
pub fn build_launch_snapshot(
    join_id: String,
    seq: u64,
    started_unix_ms: u64,
    now_ms: u64,
    install_mode: InstallMode,
    source: JoinSource,
    pid: Option<u32>,
    target_label: String,
    target_address: Option<String>,
    map: Option<String>,
    completed_stages: Vec<ark_contracts::join::StageTiming>,
) -> JoinSnapshot {
    JoinSnapshot {
        schema: JOIN_STATE_SCHEMA,
        join_id,
        seq,
        owner: JoinOwner::App,
        source,
        install_mode,
        pid,
        target_label,
        target_address,
        map,
        stage: JoinStage::LaunchGame,
        substate: StageSubstate::None,
        started_unix_ms,
        stage_started_unix_ms: now_ms,
        updated_unix_ms: now_ms,
        elapsed_ms: now_ms.saturating_sub(started_unix_ms),
        stage_elapsed_ms: 0,
        completed_stages,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::join::{compute_progress, ModItemPhase, ModItemProgress, StuckInfo, StuckReason};
    use std::io::Write;
    use std::sync::mpsc;

    fn game_status_text(v: &Value) -> String {
        let entry = crate::api::COMMANDS
            .iter()
            .find(|c| c.name == "game status")
            .expect("game status registered in COMMANDS");
        entry.text(v)
    }

    const MIB: u64 = 1024 * 1024;

    fn make_load_game_data_snapshot(join_id: &str, seq: u64, updated_ms: u64) -> JoinSnapshot {
        let mut progress = ProgressMetric {
            bytes_done: 1_505 * MIB,
            bytes_expected: Some(4_608 * MIB),
            bytes_from_network: 1_505 * MIB,
            read_bps: 23 * MIB,
            net_bps: 23 * MIB,
            items_done: 9_800,
            items_expected: Some(30_800),
            items_per_sec: 120.0,
            expected_is_estimate: true,
            ..Default::default()
        };
        compute_progress(&mut progress, false);
        JoinSnapshot {
            schema: JOIN_STATE_SCHEMA,
            join_id: join_id.into(),
            seq,
            owner: JoinOwner::Payload,
            source: JoinSource::AppButton,
            install_mode: InstallMode::Tiny,
            pid: Some(4242),
            payload_version: Some(1018),
            target_label: "The Island".into(),
            target_address: Some("203.0.113.166:7777".into()),
            map: Some("TheIsland".into()),
            stage: JoinStage::LoadGameData,
            substate: StageSubstate::None,
            started_unix_ms: updated_ms.saturating_sub(180_000),
            stage_started_unix_ms: updated_ms.saturating_sub(45_000),
            updated_unix_ms: updated_ms,
            elapsed_ms: 180_000,
            stage_elapsed_ms: 45_000,
            progress,
            mods: Some(ModSyncSummary {
                ready: 8,
                total: 8,
                source: ModTransferSource::SteamCmd,
                items: vec![ModItemProgress {
                    id: 731604991,
                    title: "Structures Plus".into(),
                    source: ModTransferSource::SteamCmd,
                    phase: ModItemPhase::Ready,
                    bytes_done: 50 * MIB,
                    bytes_total: Some(50 * MIB),
                    error: None,
                }],
            }),
            stuck: None,
            failure: None,
            completed_stages: Vec::new(),
            totals: Default::default(),
        }
    }

    /// Prove (a): wrong-password `Failed(InvalidPassword)` clears immediately when a second join starts.
    #[test]
    fn wrong_password_failure_clears_immediately_on_second_join() {
        let dir = tempfile::tempdir().unwrap();
        let win64 = dir.path().join("ShooterGame/Binaries/Win64");
        std::fs::create_dir_all(&win64).unwrap();
        let state_path = state_file_path(&win64);

        let failed = JoinSnapshot {
            schema: JOIN_STATE_SCHEMA,
            join_id: "join-1".into(),
            seq: 5,
            owner: JoinOwner::Payload,
            source: JoinSource::AppButton,
            install_mode: InstallMode::Tiny,
            pid: Some(1234),
            target_label: "The Island".into(),
            map: Some("TheIsland".into()),
            stage: JoinStage::Failed,
            started_unix_ms: 10_000,
            stage_started_unix_ms: 14_000,
            updated_unix_ms: 14_000,
            elapsed_ms: 4_000,
            failure: Some(JoinFailure {
                kind: FailureKind::InvalidPassword,
                stage: JoinStage::ConnectServer,
                summary: "Invalid Server Password".into(),
                detail: Some("Empty Password Field".into()),
                next_step: "Re-enter the server password and press Join again.".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        write_snapshot_file(&state_path, &failed).unwrap();

        let cfg = ObserverConfig::from_win64(win64.clone());
        let mut obs = JoinObserver::new(cfg.clone(), Some(1234), Some("tiny"), Some("TheIsland".into()));
        let s1 = obs.poll_at(Poll { running: true, exit_code: None }, Instant::now(), 14_500);
        assert!(s1.typed);
        assert_eq!(s1.snapshot.stage, JoinStage::Failed);
        assert_eq!(s1.snapshot.failure.as_ref().map(|f| f.kind), Some(FailureKind::InvalidPassword));
        assert!(s1.is_warning_or_error());
        assert_eq!(s1.line, display_line(&failed));

        // Second join starts with a fresh join_id: prior InvalidPassword clears immediately.
        let second = JoinSnapshot {
            schema: JOIN_STATE_SCHEMA,
            join_id: "join-2".into(),
            seq: 1,
            owner: JoinOwner::Payload,
            source: JoinSource::AppButton,
            install_mode: InstallMode::Tiny,
            pid: Some(1234),
            target_label: "The Island".into(),
            map: Some("TheIsland".into()),
            stage: JoinStage::QueryServer,
            started_unix_ms: 15_000,
            stage_started_unix_ms: 15_000,
            updated_unix_ms: 15_000,
            ..Default::default()
        };
        write_snapshot_file(&state_path, &second).unwrap();

        let s2 = obs.poll_at(Poll { running: true, exit_code: None }, Instant::now(), 15_200);
        assert!(s2.typed);
        assert_eq!(s2.snapshot.join_id, "join-2");
        assert_eq!(s2.snapshot.stage, JoinStage::QueryServer);
        assert!(s2.snapshot.failure.is_none(), "old error must clear immediately: {s2:?}");
        assert!(!s2.is_warning_or_error());
        assert_eq!(s2.line, display_line(&second));

        // One-shot CLI `game status` also reads the new join with zero stale failure.
        let one_shot = snapshot_from_files_at(&cfg, Some(1234), true, 15_200);
        assert_eq!(one_shot.snapshot.join_id, "join-2");
        assert_eq!(one_shot.snapshot.stage, JoinStage::QueryServer);
        assert!(one_shot.snapshot.failure.is_none());

        // Same-join_id non-terminal update also clears prior Failed without latching.
        let failed2 = JoinSnapshot {
            join_id: "join-3".into(),
            seq: 5,
            started_unix_ms: 15_500,
            stage_started_unix_ms: 16_000,
            updated_unix_ms: 16_000,
            ..failed
        };
        write_snapshot_file(&state_path, &failed2).unwrap();
        let s3 = obs.poll_at(Poll { running: true, exit_code: None }, Instant::now(), 16_100);
        assert_eq!(s3.snapshot.stage, JoinStage::Failed);
        let recovered = JoinSnapshot {
            join_id: "join-3".into(),
            seq: 6,
            stage: JoinStage::ConnectServer,
            substate: StageSubstate::ConnectOpenSent,
            updated_unix_ms: 16_500,
            failure: None,
            ..failed2
        };
        write_snapshot_file(&state_path, &recovered).unwrap();
        let s4 = obs.poll_at(Poll { running: true, exit_code: None }, Instant::now(), 16_600);
        assert_eq!(s4.snapshot.stage, JoinStage::ConnectServer);
        assert!(s4.snapshot.failure.is_none());
    }

    /// Prove (b): `game status` JSON/text and app footer text match the snapshot's stage, bytes,
    /// rate, and ETA byte-for-byte (both byte-bound cold Tiny and asset-bound warm loads).
    #[test]
    fn game_status_json_text_and_app_footer_match_snapshot_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let win64 = dir.path().join("ShooterGame/Binaries/Win64");
        std::fs::create_dir_all(&win64).unwrap();
        let snap = make_load_game_data_snapshot("join-parity", 12, 200_000);
        write_snapshot_file(&state_file_path(&win64), &snap).unwrap();

        let cfg = ObserverConfig::from_win64(win64.clone());
        let status = snapshot_from_files_at(&cfg, Some(4242), true, 200_100);
        let expected_line = display_line(&snap);
        let expected_title = display_title(&snap);

        assert!(status.typed);
        assert_eq!(status.line, expected_line);
        assert_eq!(status.title, expected_title);
        assert_eq!(status.snapshot.stage, JoinStage::LoadGameData);
        assert_eq!(status.snapshot.progress.bytes_done, snap.progress.bytes_done);
        assert_eq!(status.snapshot.progress.bytes_expected, snap.progress.bytes_expected);
        assert_eq!(status.snapshot.progress.read_bps, snap.progress.read_bps);
        assert_eq!(status.snapshot.progress.eta_secs, snap.progress.eta_secs);

        // `game status --json`
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["line"].as_str(), Some(expected_line.as_str()));
        assert_eq!(json["stage"].as_str(), Some("load_game_data"));
        assert_eq!(json["progress"]["bytes_done"].as_u64(), Some(snap.progress.bytes_done));
        assert_eq!(json["progress"]["bytes_expected"].as_u64(), snap.progress.bytes_expected);
        assert_eq!(json["progress"]["read_bps"].as_u64(), Some(snap.progress.read_bps));
        assert_eq!(json["progress"]["eta_secs"].as_u64(), snap.progress.eta_secs);

        // `game status` text
        let cli_text = game_status_text(&json);
        let first_line = cli_text.lines().next().unwrap_or("");
        assert_eq!(first_line, expected_line, "CLI line 1 must match display_line byte-for-byte");
        assert!(cli_text.contains("stage: load_game_data · running: yes"), "{cli_text}");
        assert!(cli_text.contains("23.0 MB/s"), "{cli_text}");
        assert!(cli_text.contains("left"), "{cli_text}");

        // App footer text
        #[cfg(windows)]
        {
            let (footer_text, is_warning) =
                crate::gui::status_footer_line(None, None, Some(&status), None, "", false);
            assert_eq!(footer_text, expected_line, "app footer must match display_line byte-for-byte");
            assert!(!is_warning);
        }

        // Warm asset-bound snapshot (0 stream bytes, driven by assets/s) also matches byte-for-byte.
        let mut warm_prog = ProgressMetric {
            bytes_done: 0,
            bytes_expected: Some(2_960 * MIB),
            read_bps: 0,
            items_done: 6_000,
            items_expected: Some(12_000),
            items_per_sec: 200.0,
            ..Default::default()
        };
        compute_progress(&mut warm_prog, false);
        let warm = JoinSnapshot {
            stage: JoinStage::LoadMap,
            progress: warm_prog,
            seq: 13,
            updated_unix_ms: 210_000,
            ..snap
        };
        write_snapshot_file(&state_file_path(&win64), &warm).unwrap();
        let warm_status = snapshot_from_files_at(&cfg, Some(4242), true, 210_100);
        let warm_expected = display_line(&warm);
        assert_eq!(warm_status.line, warm_expected);
        let warm_json = serde_json::to_value(&warm_status).unwrap();
        assert_eq!(game_status_text(&warm_json).lines().next(), Some(warm_expected.as_str()));
        #[cfg(windows)]
        {
            let (footer_text, _) =
                crate::gui::status_footer_line(None, None, Some(&warm_status), None, "", false);
            assert_eq!(footer_text, warm_expected);
        }
    }

    /// Prove (c): missing `openark-join-state.json` cleanly falls back to legacy `game_watch`,
    /// and once `openark-join-state.json` appears the observer switches to typed snapshots.
    #[test]
    fn missing_state_file_falls_back_to_legacy_game_watch() {
        let dir = tempfile::tempdir().unwrap();
        let win64 = dir.path().join("ShooterGame/Binaries/Win64");
        std::fs::create_dir_all(&win64).unwrap();
        let diag = win64.join(game_watch::DIAG_LOG);
        let mut f = std::fs::File::create(&diag).unwrap();
        writeln!(f, r#"{{"t_ms":100,"kind":"payload_loaded","version":1015}}"#).unwrap();
        writeln!(f, r#"{{"t_ms":2000,"kind":"heartbeat","map":"TheIsland","loading":true,"in_body":false}}"#).unwrap();
        writeln!(
            f,
            r#"{{"t_ms":4000,"kind":"stream_stats","milestone":"streaming","map":"TheIsland","wire_fetched_bytes":12000000,"files_opened":250}}"#
        )
        .unwrap();
        drop(f);

        let cfg = ObserverConfig::from_win64(win64.clone());
        let one_shot = snapshot_from_files(&cfg, Some(99), true);
        assert!(!one_shot.typed, "must fall back to legacy when openark-join-state.json is absent");
        assert!(one_shot.legacy.is_some());
        assert_eq!(one_shot.legacy.as_ref().unwrap().stage, LegacyStage::LoadingMap);
        assert_eq!(one_shot.snapshot.stage, JoinStage::LoadMap);
        assert_eq!(one_shot.snapshot.map.as_deref(), Some("TheIsland"));
        let cli_text = game_status_text(&serde_json::to_value(&one_shot).unwrap());
        assert!(cli_text.contains("Loading TheIsland"), "{cli_text}");

        // Incremental observer also falls back when absent, then switches to typed when written.
        let mut obs = JoinObserver::new(cfg, Some(99), Some("tiny"), Some("TheIsland".into()));
        let s_leg = obs.poll(Poll { running: true, exit_code: None }, Instant::now());
        assert!(!s_leg.typed);

        let typed_snap = make_load_game_data_snapshot("join-new", 1, 300_000);
        write_snapshot_file(&state_file_path(&win64), &typed_snap).unwrap();
        let s_typed = obs.poll_at(Poll { running: true, exit_code: None }, Instant::now(), 300_100);
        assert!(s_typed.typed);
        assert_eq!(s_typed.line, display_line(&typed_snap));
    }

    /// Prove (d): `SetupTiny` and `LaunchGame` snapshots (`owner = App`) flow through the same
    /// observer, detect `PayloadNotLoaded` after 30 s, and hand off seamlessly to `Payload`.
    #[test]
    fn setup_tiny_and_launch_game_flow_into_observer_and_handoff_to_payload() {
        let dir = tempfile::tempdir().unwrap();
        let win64 = dir.path().join("ShooterGame/Binaries/Win64");
        let app_state = dir.path().join("OpenARK/openark-join-state.json");
        let cfg = ObserverConfig {
            win64: win64.clone(),
            steamapps_dirs: Vec::new(),
            app_state_file: Some(app_state.clone()),
        };
        let mut obs = JoinObserver::new(cfg.clone(), None, Some("tiny"), Some("TheIsland".into()));

        // 1. SetupTiny before <win64> exists -> persisted to app_state_file, not marked Closed.
        let mut setup_prog = ProgressMetric {
            bytes_done: 148 * MIB,
            bytes_expected: Some(412 * MIB),
            read_bps: 25 * MIB,
            ..Default::default()
        };
        compute_progress(&mut setup_prog, false);
        let setup_snap = JoinSnapshot {
            schema: JOIN_STATE_SCHEMA,
            join_id: "j-setup-1".into(),
            seq: 1,
            owner: JoinOwner::App,
            source: JoinSource::AppButton,
            install_mode: InstallMode::Tiny,
            target_label: "The Island".into(),
            map: Some("TheIsland".into()),
            stage: JoinStage::SetupTiny,
            substate: StageSubstate::TinyDownloadCore,
            started_unix_ms: 100_000,
            stage_started_unix_ms: 100_000,
            updated_unix_ms: 106_000,
            elapsed_ms: 6_000,
            stage_elapsed_ms: 6_000,
            progress: setup_prog,
            ..Default::default()
        };
        obs.publish_app_snapshot(setup_snap.clone());
        assert!(app_state.is_file(), "SetupTiny before win64 exists writes app_state_file");

        let s_setup = obs.poll_at(Poll { running: false, exit_code: None }, Instant::now(), 106_500);
        assert!(s_setup.typed);
        assert_eq!(s_setup.snapshot.stage, JoinStage::SetupTiny);
        assert_eq!(s_setup.snapshot.owner, JoinOwner::App);
        assert_eq!(s_setup.line, display_line(&setup_snap));
        // CLI one-shot also sees SetupTiny via app_state_file.
        let cli_setup = snapshot_from_files_at(&cfg, None, false, 106_500);
        assert_eq!(cli_setup.snapshot.stage, JoinStage::SetupTiny);
        assert_eq!(cli_setup.line, display_line(&setup_snap));

        // 2. Tiny created <win64>, app publishes LaunchGame on the same join_id.
        std::fs::create_dir_all(&win64).unwrap();
        let launch_snap = build_launch_snapshot(
            "j-setup-1".into(),
            2,
            100_000,
            120_000,
            InstallMode::Tiny,
            JoinSource::AppButton,
            Some(5555),
            "The Island".into(),
            None,
            Some("TheIsland".into()),
            vec![ark_contracts::join::StageTiming {
                stage: JoinStage::SetupTiny,
                duration_ms: 20_000,
                bytes_served: 412 * MIB,
                bytes_network: 412 * MIB,
                assets_opened: 0,
            }],
        );
        obs.set_pid(5555);
        obs.publish_app_snapshot(launch_snap.clone());
        assert!(state_file_path(&win64).is_file(), "LaunchGame writes <win64>/openark-join-state.json");

        let s_launch = obs.poll_at(Poll { running: true, exit_code: None }, Instant::now(), 121_000);
        assert_eq!(s_launch.snapshot.stage, JoinStage::LaunchGame);
        assert!(s_launch.snapshot.stuck.is_none());

        // If ARK stays alive >30 s without payload attaching, PayloadNotLoaded stuck fires.
        let s_stuck = obs.poll_at(Poll { running: true, exit_code: None }, Instant::now(), 155_000);
        assert_eq!(
            s_stuck.snapshot.stuck.as_ref().map(|s| s.reason),
            Some(StuckReason::PayloadNotLoaded)
        );
        assert!(s_stuck.is_warning_or_error());

        // 3. Payload attaches and takes ownership.
        let payload_snap = make_load_game_data_snapshot("j-setup-1", 3, 156_000);
        write_snapshot_file(&state_file_path(&win64), &payload_snap).unwrap();
        let s_payload = obs.poll_at(Poll { running: true, exit_code: None }, Instant::now(), 156_100);
        assert_eq!(s_payload.snapshot.owner, JoinOwner::Payload);
        assert_eq!(s_payload.snapshot.stage, JoinStage::LoadGameData);
        assert!(s_payload.snapshot.stuck.is_none());
        assert_eq!(s_payload.line, display_line(&payload_snap));
    }

    /// `ignore_prior_terminal` prevents a pre-existing `Failed` snapshot on disk from aborting
    /// a newly started `game join` before the payload writes the new join's snapshot.
    #[test]
    fn ignore_prior_terminal_waits_for_fresh_join() {
        let dir = tempfile::tempdir().unwrap();
        let win64 = dir.path().join("ShooterGame/Binaries/Win64");
        std::fs::create_dir_all(&win64).unwrap();
        let old_fail = JoinSnapshot {
            schema: JOIN_STATE_SCHEMA,
            join_id: "old-join".into(),
            seq: 9,
            owner: JoinOwner::Payload,
            stage: JoinStage::Failed,
            updated_unix_ms: 10_000,
            failure: Some(JoinFailure {
                kind: FailureKind::InvalidPassword,
                stage: JoinStage::ConnectServer,
                summary: "Invalid Server Password".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        write_snapshot_file(&state_file_path(&win64), &old_fail).unwrap();

        let mut obs = JoinObserver::new(ObserverConfig::from_win64(win64.clone()), Some(77), None, None);
        obs.mark_running();
        obs.ignore_prior_terminal();
        let s1 = obs.poll_at(Poll { running: true, exit_code: None }, Instant::now(), 11_000);
        assert_ne!(s1.snapshot.stage, JoinStage::Failed, "stale failure must not abort new join");

        let fresh = make_load_game_data_snapshot("new-join", 1, 12_000);
        write_snapshot_file(&state_file_path(&win64), &fresh).unwrap();
        let s2 = obs.poll_at(Poll { running: true, exit_code: None }, Instant::now(), 12_100);
        assert!(s2.typed);
        assert_eq!(s2.snapshot.join_id, "new-join");
        assert_eq!(s2.snapshot.stage, JoinStage::LoadGameData);
    }

    /// `JoinEventStream` emits `join_stage`, `crash`, and `closed` from `openark-join-state.json`
    /// and reconciles process exit / UE4 crashes.
    #[test]
    fn join_event_stream_emits_typed_stages_and_reconciles_exit() {
        let dir = tempfile::tempdir().unwrap();
        let win64 = dir.path().join("ShooterGame/Binaries/Win64");
        std::fs::create_dir_all(&win64).unwrap();

        let snap = make_load_game_data_snapshot("ev-1", 1, 50_000);
        write_snapshot_file(&state_file_path(&win64), &snap).unwrap();

        let mut stream = JoinEventStream::new(ObserverConfig::from_win64(win64.clone()), Some(42));
        let (st1, evs1) = stream.poll_at(Poll { running: true, exit_code: None }, Instant::now(), 50_100);
        assert!(st1.typed);
        assert_eq!(evs1.len(), 1);
        assert_eq!(evs1[0].kind, "join_stage");
        assert_eq!(evs1[0].value.as_deref(), Some("load_game_data"));
        assert_eq!(evs1[0].text.as_deref(), Some(display_line(&snap).as_str()));

        // Stuck transition emits a fresh join_stage event with the stuck summary.
        let mut stuck_snap = snap.clone();
        stuck_snap.seq = 2;
        stuck_snap.updated_unix_ms = 85_000;
        stuck_snap.stuck = Some(StuckInfo {
            reason: StuckReason::LoadStalled,
            quiet_secs: 35,
            summary: "Load stalled in load_game_data for 35s".into(),
            next_step: "Restart ARK if loading does not resume".into(),
            top_frames: vec!["ShooterGame.exe+0x1234".into()],
        });
        write_snapshot_file(&state_file_path(&win64), &stuck_snap).unwrap();
        let (_, evs2) = stream.poll_at(Poll { running: true, exit_code: None }, Instant::now(), 85_100);
        assert_eq!(evs2.len(), 1);
        assert_eq!(evs2[0].kind, "join_stage");
        assert!(evs2[0].text.as_deref().unwrap_or("").contains("Load stalled"));

        // Process exits unexpectedly -> reconcile_process produces Closed and emits `closed`.
        let (st3, evs3) = stream.poll_at(Poll { running: false, exit_code: Some(1) }, Instant::now(), 86_000);
        assert_eq!(st3.snapshot.stage, JoinStage::Closed);
        assert_eq!(evs3.len(), 1);
        assert_eq!(evs3[0].kind, "closed");
        assert_eq!(evs3[0].value.as_deref(), Some("1"));
    }

    #[cfg(windows)]
    #[test]
    fn dir_watcher_wakes_on_join_state_file_write() {
        let dir = tempfile::tempdir().unwrap();
        let win64 = dir.path().join("ShooterGame/Binaries/Win64");
        std::fs::create_dir_all(&win64).unwrap();
        let mut obs = JoinObserver::new(ObserverConfig::from_win64(win64.clone()), Some(1), None, None);
        let (tx, rx) = mpsc::channel();
        obs.start_watching(move || {
            let _ = tx.send(());
        });
        // File changes made before the watcher thread posts ReadDirectoryChangesW
        // are unobservable, and that thread's startup is not schedulable under
        // parallel-load CPU saturation — a blind sleep therefore flakes. Re-pulse
        // the state file until the watcher wakes us (or the deadline passes):
        // once armed, the next pulse is guaranteed to be seen.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut seq = 1u64;
        let mut woke = false;
        while Instant::now() < deadline {
            let snap = make_load_game_data_snapshot("wake-1", seq, 90_000);
            seq += 1;
            write_snapshot_file(&state_file_path(&win64), &snap).unwrap();
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(()) => {
                    woke = true;
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(
            woke,
            "ReadDirectoryChangesW should wake on openark-join-state.json write"
        );
    }
}


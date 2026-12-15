//! game_watch.rs — live Launch/Join status for one ARK run.
//!
//! Three truth sources, no guessing:
//! - the ShooterGame process itself (poll supplies `running` + `exit_code`),
//! - `<install>/ShooterGame/Binaries/Win64/ark-render-diag.jsonl` (the payload's
//!   `diag::event` bus: `payload_loaded`, `heartbeat` with map/loading/in_body,
//!   `modsync_*`, `stream_stats`, `travel_failure`/`net_failure`, …),
//! - `crash-breadcrumb.txt` beside the diag log when the game dies badly,
//! - UE4's own crash files in `Saved/Logs` (`*.dmp`, `*.crashstack`; see [`crash`]),
//!   which turn the run into [`Stage::Crashed`] with the top frames as RVAs.
//!
//! [`Watch`] is the incremental model the GUI drives: it is seeded at the diag
//! file's current end (only this run's events count), then each poll drains new
//! lines. [`snapshot_from_files`] replays the tail of the file for one-shot
//! CLI/agent reads (`OpenARK.exe game status`) and lands on the same model.
//! Poll stays cheap (offset read + a scrubbed sample list), so the GUI's 250 ms
//! timer backstop can call it freely; a ReadDirectoryChangesW thread wakes the
//! window sooner when the diag file changes.

use serde::Serialize;
use serde_json::Value;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

pub const DIAG_LOG: &str = "ark-render-diag.jsonl";
pub const CRASH_BREADCRUMB: &str = "crash-breadcrumb.txt";
/// Diag has gone quiet this long while ARK should be talking (heartbeat is 10 s).
pub const STALE_DIAG_SECS: u64 = 30;
/// No mod/stream progress for this long while installing mods counts as stalled.
pub const MODS_STALL_SECS: u64 = 20;
/// No payload event at all this long after launch counts as "never answered".
pub const STARTING_TIMEOUT_SECS: u64 = 90;
/// How much of the diag tail a one-shot snapshot replays.
const TAIL_BYTES: u64 = 4 << 20;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    #[default]
    Idle,
    Starting,
    PayloadLoaded,
    Menu,
    InstallingMods,
    Joining,
    LoadingMap,
    InGame,
    Closed,
    Error,
    Crashed,
}

impl Stage {
    pub fn key(self) -> &'static str {
        match self {
            Stage::Idle => "idle",
            Stage::Starting => "starting",
            Stage::PayloadLoaded => "payload_loaded",
            Stage::Menu => "menu",
            Stage::InstallingMods => "installing_mods",
            Stage::Joining => "joining",
            Stage::LoadingMap => "loading_map",
            Stage::InGame => "in_game",
            Stage::Closed => "closed",
            Stage::Error => "error",
            Stage::Crashed => "crashed",
        }
    }
}

/// One user-facing status snapshot. `line` is the short status; `next_step`
/// says what to do when something is wrong or stuck (empty/`None` when fine).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    pub stage: Stage,
    pub pid: Option<u32>,
    pub running: bool,
    pub install: Option<String>,
    pub target: Option<String>,
    pub started_secs_ago: Option<u64>,
    pub map: Option<String>,
    pub payload_version: Option<u64>,
    pub mods_ready: Option<u64>,
    pub mods_total: Option<u64>,
    pub mods_mb: Option<u64>,
    pub mods_stalled: bool,
    pub stream_bytes: Option<u64>,
    pub stream_speed_bps: Option<u64>,
    pub stream_files: Option<u64>,
    pub diag_age_secs: Option<u64>,
    pub exit_code: Option<i64>,
    pub error: Option<String>,
    pub next_step: Option<String>,
    pub line: String,
    pub detail: Option<String>,
    /// UE4 crash report (frames as module+RVA; named when symbolized by a CLI caller).
    pub crash: Option<Crash>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Snapshot {
            stage: Stage::Idle,
            pid: None,
            running: false,
            install: None,
            target: None,
            started_secs_ago: None,
            map: None,
            payload_version: None,
            mods_ready: None,
            mods_total: None,
            mods_mb: None,
            mods_stalled: false,
            stream_bytes: None,
            stream_speed_bps: None,
            stream_files: None,
            diag_age_secs: None,
            exit_code: None,
            error: None,
            next_step: None,
            line: "ARK is closed.".into(),
            detail: None,
            crash: None,
        }
    }
}

impl Snapshot {
    pub fn idle() -> Self {
        Self::default()
    }

    /// Short single status for the GUI message line.
    pub fn display_line(&self) -> String {
        match &self.next_step {
            Some(next) if matches!(self.stage, Stage::Error | Stage::Crashed) || self.mods_stalled => format!("{} Next: {}", self.line, next),
            _ => self.line.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct WatchConfig {
    /// `<install>/ShooterGame/Binaries/Win64` holding the diag log.
    pub win64: PathBuf,
    /// Every `steamapps` folder to check for in-flight Workshop downloads.
    pub steamapps_dirs: Vec<PathBuf>,
}

/// What one poll knows about the game process.
#[derive(Debug, Clone, Copy)]
pub struct Poll {
    pub running: bool,
    pub exit_code: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GameError {
    message: String,
    next_step: String,
}

pub struct Watch {
    cfg: WatchConfig,
    pid: Option<u32>,
    install: Option<String>,
    target: Option<String>,
    started_at: Instant,
    offset: u64,
    partial: Vec<u8>,
    last_diag_at: Instant,
    last_progress_at: Instant,
    progress_seen: bool,
    saw_diag: bool,
    stage: Stage,
    map: Option<String>,
    payload_version: Option<u64>,
    mods_ready: Option<u64>,
    mods_total: Option<u64>,
    mods_mb: Option<u64>,
    mod_ids: Vec<u64>,
    error: Option<GameError>,
    closed: bool,
    exit_code: Option<i64>,
    // Stream samples for a simple speed (last ~20 s of wire bytes).
    stream_at: Instant,
    stream_bytes: Option<u64>,
    stream_files: Option<u64>,
    samples: Vec<(Instant, u64)>,
    last_kind: Option<String>,
    /// Crash files older than this belong to earlier runs.
    since: SystemTime,
    /// ShooterGame.exe image base from the payload's `boot` event.
    exe_base: Option<u64>,
    crash: Option<Crash>,
    /// Crash files already read (re-read only when one appears or grows).
    crash_seen: Option<(Option<PathBuf>, Option<PathBuf>, u64)>,
    #[cfg(windows)]
    dir_watcher: Vec<DirWatcher>,
}

impl Watch {
    /// Start watching a launch that just happened. Seeded at the diag file's
    /// current end, so events from earlier runs never leak into this one.
    pub fn new(cfg: WatchConfig, pid: Option<u32>, install: Option<&str>, target: Option<String>) -> Self {
        let now = Instant::now();
        let offset = diag_len(&cfg.win64).unwrap_or(0);
        Watch {
            cfg,
            pid,
            install: install.map(str::to_string),
            target,
            started_at: now,
            offset,
            partial: Vec::new(),
            last_diag_at: now,
            last_progress_at: now,
            progress_seen: false,
            saw_diag: false,
            stage: Stage::Starting,
            map: None,
            payload_version: None,
            mods_ready: None,
            mods_total: None,
            mods_mb: None,
            mod_ids: Vec::new(),
            error: None,
            closed: false,
            exit_code: None,
            stream_at: now,
            stream_bytes: None,
            stream_files: None,
            samples: Vec::new(),
            last_kind: None,
            since: SystemTime::now(),
            exe_base: None,
            crash: None,
            crash_seen: None,
            #[cfg(windows)]
            dir_watcher: Vec::new(),
        }
    }

    pub fn set_pid(&mut self, pid: u32) {
        self.pid = Some(pid);
    }

    /// Point at a different install folder (and re-seed to its diag end).
    pub fn set_win64(&mut self, win64: PathBuf) {
        if win64 != self.cfg.win64 {
            self.cfg.win64 = win64;
            self.offset = diag_len(&self.cfg.win64).unwrap_or(0);
            self.partial.clear();
        }
    }

    pub fn win64(&self) -> &Path {
        &self.cfg.win64
    }

    /// Feed recorded diag lines (unit tests, `--screenshot` proof states).
    pub fn feed_lines(&mut self, lines: &[&str], now: Instant) {
        for line in lines {
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                self.apply(&v, now);
            }
        }
        if !lines.is_empty() {
            self.saw_diag = true;
            self.last_diag_at = now;
        }
    }

    /// Drain new diag lines, fold in the process state, return the snapshot.
    pub fn poll(&mut self, proc: Poll, now: Instant) -> Snapshot {
        self.poll_lines(proc, now).0
    }

    /// [`Self::poll`] plus the diag lines it folded in (`game events` turns them into events).
    pub fn poll_lines(&mut self, proc: Poll, now: Instant) -> (Snapshot, Vec<Value>) {
        self.scan_crash();
        if self.closed {
            if self.exit_code.is_none() {
                if let Some(code) = proc.exit_code {
                    self.exit_code = Some(code);
                }
            }
            return (self.snapshot(proc.running, now), Vec::new());
        }
        let lines = self.read_new_events(now);
        for ev in &lines {
            self.apply(ev, now);
        }
        if !proc.running {
            self.closed = true;
            self.exit_code = proc.exit_code;
            return (self.snapshot(false, now), lines);
        }
        (self.snapshot(true, now), lines)
    }

    /// Drain new diag lines from disk without changing legacy stage state (used by `JoinObserver`
    /// when `openark-join-state.json` owns the stage model and `EventStream` still wants diag lines).
    pub(crate) fn drain_diag_lines(&mut self, now: Instant) -> Vec<Value> {
        self.read_new_events(now)
    }

    fn read_new_events(&mut self, now: Instant) -> Vec<Value> {
        let path = self.cfg.win64.join(DIAG_LOG);
        let Ok(mut f) = File::open(&path) else { return Vec::new() };
        let Ok(len) = f.metadata().map(|m| m.len()) else { return Vec::new() };
        if len < self.offset {
            // Truncated/rotated under us: start over from the top.
            self.offset = 0;
            self.partial.clear();
        }
        if len == self.offset {
            return Vec::new();
        }
        if f.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut buf = Vec::new();
        if f.read_to_end(&mut buf).is_err() {
            return Vec::new();
        }
        self.offset = len;
        buf = [self.partial.drain(..).collect::<Vec<u8>>(), buf].concat();
        let mut out = Vec::new();
        let mut start = 0;
        for i in 0..buf.len() {
            if buf[i] == b'\n' {
                if let Ok(v) = serde_json::from_slice::<Value>(&buf[start..i]) {
                    out.push(v);
                }
                start = i + 1;
            }
        }
        self.partial = buf[start..].to_vec();
        if !out.is_empty() {
            self.saw_diag = true;
            self.last_diag_at = now;
        }
        out
    }

    fn apply(&mut self, ev: &Value, now: Instant) {
        let kind = ev["kind"].as_str().unwrap_or("");
        self.last_kind = (!kind.is_empty()).then(|| kind.to_string());
        let msg = ev["msg"].as_str().unwrap_or("").trim().to_string();
        let num = |k: &str| ev[k].as_u64();
        match kind {
            "payload_loaded" | "payload_offline" => {
                self.payload_version = num("version").or_else(|| num("active_version")).or(self.payload_version);
                self.error = None;
                if self.stage == Stage::Starting || self.stage == Stage::Error {
                    self.stage = Stage::PayloadLoaded;
                }
            }
            "payload_none" => {
                self.soft_error(
                    "The OpenARK patch did not load; ARK started without it.",
                    "Run `OpenARK.exe repair`, then launch again.",
                );
            }
            "payload_refused" => {
                self.soft_error(
                    format!("The OpenARK patch was refused: {msg}"),
                    "Run `OpenARK.exe repair`, then launch again.",
                );
            }
            "payload_rollback" => {
                self.soft_error(
                    format!("The patch crashed on startup and rolled back: {msg}"),
                    "Launch again. If it keeps happening, run `OpenARK.exe repair`.",
                );
            }
            "exception" if !msg.is_empty() => {
                // First-chance: many are handled by the game. Record, don't latch.
                self.soft_error(
                    format!("ARK hit an error: {msg}"),
                    "If ARK closes, launch again. If it keeps crashing, send `OpenARK.exe logs`.",
                );
            }
            "exit_requested" => {
                self.soft_error(
                    format!("ARK is shutting down: {msg}"),
                    "If this wasn't you closing ARK, launch again and watch for the cause.",
                );
            }
            "modsync_start" => {
                let ids: Vec<u64> = msg.split(',').filter_map(|s| s.trim().parse().ok()).collect();
                if !ids.is_empty() {
                    self.mod_ids = ids;
                    self.mods_total = Some(self.mod_ids.len() as u64);
                }
                self.mods_ready = Some(0);
                self.mods_mb = Some(0);
                self.stage = Stage::InstallingMods;
                self.error = None;
                self.last_progress_at = now;
                self.progress_seen = true;
            }
            "modsync_progress" => {
                if let Some(r) = num("ready") {
                    self.mods_ready = Some(r);
                }
                if let Some(mb) = num("mb") {
                    self.mods_mb = Some(mb);
                }
                if let Some((r, t)) = msg.split_whitespace().next().and_then(|s| s.split_once('/')) {
                    if self.mods_total.is_none() {
                        self.mods_total = t.parse().ok();
                    }
                    if self.mods_ready.is_none() {
                        self.mods_ready = r.parse().ok();
                    }
                }
                if self.mods_total.is_some() {
                    self.stage = Stage::InstallingMods;
                }
                self.last_progress_at = now;
                self.progress_seen = true;
            }
            // A future payload build may report mods exactly like this.
            "mods" => {
                if let Some(r) = num("ready") {
                    self.mods_ready = Some(r);
                }
                if let Some(t) = num("total") {
                    self.mods_total = Some(t);
                }
                if let Some(mb) = num("mb") {
                    self.mods_mb = Some(mb);
                }
                if self.mods_total.is_some() {
                    self.stage = Stage::InstallingMods;
                    self.last_progress_at = now;
                    self.progress_seen = true;
                }
            }
            "modsync_ready" => {
                self.mods_ready = self.mods_total.or(self.mods_ready);
                if self.stage == Stage::InstallingMods {
                    self.stage = Stage::Joining;
                }
                self.last_progress_at = now;
                self.progress_seen = true;
            }
            "modsync_failed" => {
                self.soft_error(
                    format!("Mod download did not finish: {msg}"),
                    "Steam may still be downloading these mods. Check Steam > Downloads, then launch again.",
                );
                if self.stage == Stage::InstallingMods {
                    self.stage = Stage::Joining;
                }
            }
            "stream_failed" => {
                self.soft_error(
                    format!("Tiny streaming failed: {msg}"),
                    "Check your connection, then launch again. If it keeps failing, run `OpenARK.exe logs`.",
                );
            }
            "travel_failure" | "net_failure" => {
                let ty = ev["type"].as_str().unwrap_or("");
                let (why, next) = join_failure(ty, &msg);
                self.stage = Stage::Error;
                self.error = Some(GameError { message: why, next_step: next });
            }
            // `arkjoin_ipc*`: the agent/app handoff reached the game and it opened the address.
            // A new join always clears a prior terminal join error (never latch across joins).
            "join" | "arkjoin_ipc" | "arkjoin_ipc_received" => {
                if self.stage != Stage::InGame {
                    self.stage = Stage::Joining;
                    self.error = None;
                }
            }
            "stream_connected" => {
                if let Some(bytes) = num("catalog_wire_bytes") {
                    self.stream_bytes = Some(bytes);
                    self.samples.clear();
                    self.samples.push((now, bytes));
                    self.stream_at = now;
                }
            }
            "stream_stats" => {
                let milestone = ev["milestone"].as_str().unwrap_or("");
                if let Some(map) = clean_map(ev["map"].as_str()) {
                    self.map = Some(map);
                }
                if let Some(wire) = num("wire_fetched_bytes") {
                    self.stream_bytes = Some(wire);
                    self.samples.push((now, wire));
                    self.samples.retain(|(t, _)| now.duration_since(*t) <= Duration::from_secs(20));
                    self.stream_at = now;
                }
                if let Some(files) = num("files_opened") {
                    self.stream_files = Some(files);
                }
                match milestone {
                    "world_spawn" => {
                        self.stage = Stage::InGame;
                        self.last_progress_at = now;
                    }
                    "main_menu" if self.stage != Stage::InGame && self.stage != Stage::Error => {
                        if self.stage != Stage::InstallingMods && self.stage != Stage::Joining {
                            self.stage = Stage::Menu;
                        }
                    }
                    _ if self.stage == Stage::LoadingMap || self.stage == Stage::Joining => {
                        self.last_progress_at = now;
                    }
                    _ => {}
                }
            }
            "heartbeat" => self.apply_heartbeat(ev, now),
            "boot" | "payload_boot" => {
                if let Some(base) = num("exe_base").filter(|b| *b != 0) {
                    self.exe_base = Some(base);
                }
            }
            _ => self.apply_agent(kind, ev),
        }
    }

    fn apply_heartbeat(&mut self, ev: &Value, now: Instant) {
        let _ = now;
        let Some(map) = clean_map(ev["map"].as_str()) else { return };
        let loading = ev["loading"].as_bool().unwrap_or(false);
        let in_body = ev["in_body"].as_bool().unwrap_or(false);
        let menu = is_menu_map(&map);
        self.map = Some(map.clone());
        if self.stage == Stage::Closed {
            return;
        }
        if self.stage == Stage::Error {
            // Stay on the error while sitting at MainMenu, but clear immediately once a new join
            // starts loading a real map or enters a world.
            if !menu && (loading || in_body) {
                self.error = None;
            } else {
                return;
            }
        }
        self.stage = match (loading, in_body, menu) {
            (false, true, false) => Stage::InGame,
            (true, _, false) => {
                if self.stage == Stage::InstallingMods {
                    Stage::InstallingMods
                } else {
                    Stage::LoadingMap
                }
            }
            (false, _, _) | (true, _, true) => {
                if matches!(self.stage, Stage::InstallingMods | Stage::Joining | Stage::LoadingMap) {
                    self.stage
                } else {
                    Stage::Menu
                }
            }
        };
    }

    fn soft_error(&mut self, message: impl Into<String>, next_step: impl Into<String>) {
        self.error = Some(GameError { message: message.into(), next_step: next_step.into() });
    }

    fn steam_downloading_mods(&self) -> bool {
        self.mod_ids.iter().any(|id| {
            self.cfg.steamapps_dirs.iter().any(|apps| {
                let dl = apps.join("workshop").join("downloads").join("346110").join(id.to_string());
                std::fs::read_dir(&dl).is_ok_and(|mut it| it.next().is_some())
            })
        })
    }

    fn snapshot(&self, running: bool, now: Instant) -> Snapshot {
        let mut s = Snapshot {
            pid: self.pid,
            running,
            install: self.install.clone(),
            target: self.target.clone(),
            started_secs_ago: Some(now.saturating_duration_since(self.started_at).as_secs()),
            map: self.map.clone(),
            payload_version: self.payload_version,
            mods_ready: self.mods_ready,
            mods_total: self.mods_total,
            mods_mb: self.mods_mb,
            stream_bytes: self.stream_bytes,
            stream_files: self.stream_files,
            diag_age_secs: Some(now.saturating_duration_since(self.last_diag_at).as_secs()),
            exit_code: self.exit_code,
            ..Snapshot::idle()
        };
        s.stream_speed_bps = stream_speed(&self.samples);
        let stage = if self.crash.is_some() {
            Stage::Crashed
        } else if self.closed {
            Stage::Closed
        } else {
            effective_stage(self.stage, self.saw_diag, now.saturating_duration_since(self.started_at))
        };
        s.stage = stage;
        let (line, detail, next) = build_lines(self, stage, now);
        s.line = line;
        s.detail = detail;
        if let Some(e) = &self.error {
            s.error = Some(e.message.clone());
            s.next_step = Some(e.next_step.clone());
        }
        if let Some(next) = next {
            s.next_step = Some(next);
        }
        if stage == Stage::InstallingMods {
            s.mods_stalled = self.mods_stalled_now(now);
        }
        s.crash = self.crash.clone();
        s
    }

    /// Pick up UE4 crash files written since this run started. Cheap: one directory
    /// listing; files are re-read only when a new one appears or the newest grows.
    fn scan_crash(&mut self) {
        let Some(logs) = crash::logs_dir(&self.cfg.win64) else { return };
        let (stack, dump) = crash::newest_files(&logs, self.since);
        if stack.is_none() && dump.is_none() {
            return;
        }
        let len = |p: &Option<(PathBuf, SystemTime)>| {
            p.as_ref().and_then(|(p, _)| std::fs::metadata(p).ok()).map_or(0, |m| m.len())
        };
        let key = (stack.as_ref().map(|s| s.0.clone()), dump.as_ref().map(|d| d.0.clone()), len(&stack) + len(&dump));
        if self.crash_seen.as_ref() == Some(&key) {
            return;
        }
        if let Some(c) = crash::read_crash(&logs, self.since, self.exe_base) {
            self.crash = Some(c);
            self.crash_seen = Some(key);
        }
    }

    /// Crash files newer than `since` count for this run (one-shot replays set it to
    /// the session start; the GUI watch keeps its launch time).
    pub fn set_since(&mut self, since: SystemTime) {
        self.since = since;
        self.crash_seen = None;
    }

    pub fn crash(&self) -> Option<&Crash> {
        self.crash.as_ref()
    }

    pub fn exe_base(&self) -> Option<u64> {
        self.exe_base
    }

    /// The model is following a join that was just sent (CLI `game join`).
    pub fn mark_joining(&mut self) {
        self.saw_diag = true;
        if matches!(self.stage, Stage::Starting | Stage::PayloadLoaded | Stage::Menu) {
            self.stage = Stage::Joining;
        }
    }

    /// The model is following a game that already answered its pipe (it is past startup).
    pub fn mark_running(&mut self) {
        self.saw_diag = true;
        if self.stage == Stage::Starting {
            self.stage = Stage::PayloadLoaded;
        }
    }
}

impl Watch {
    /// Current snapshot without reading new diag lines (after a poll).
    pub fn current(&self, running: bool) -> Snapshot {
        self.snapshot(running, Instant::now())
    }

    /// Start the ReadDirectoryChangesW wake-up thread for the diag folder.
    /// `on_change` runs on the watcher thread (post a window message there).
    #[cfg(windows)]
    pub fn start_watching<F: Fn() + Send + Sync + 'static>(&mut self, on_change: F) {
        let on_change = std::sync::Arc::new(on_change);
        let diag_wake = on_change.clone();
        self.dir_watcher = vec![DirWatcher::start(&self.cfg.win64, |n| n == DIAG_LOG || n == CRASH_BREADCRUMB, move || diag_wake())];
        if let Some(logs) = crash::logs_dir(&self.cfg.win64) {
            self.dir_watcher.push(DirWatcher::start(&logs, crash::is_crash_file, move || on_change()));
        }
    }

    #[cfg(not(windows))]
    pub fn start_watching<F: Fn() + Send + Sync + 'static>(&mut self, _on_change: F) {}
}

fn effective_stage(stage: Stage, saw_diag: bool, elapsed: Duration) -> Stage {
    if stage == Stage::Starting && !saw_diag && elapsed >= Duration::from_secs(STARTING_TIMEOUT_SECS) {
        return Stage::Error;
    }
    stage
}

/// Pure line-building so the model, the CLI text and the GUI all say the same thing.
fn build_lines(w: &Watch, stage: Stage, now: Instant) -> (String, Option<String>, Option<String>) {
    let elapsed = now.saturating_duration_since(w.started_at).as_secs();
    let target = w.target.as_deref().unwrap_or("");
    let map = w.map.as_deref().unwrap_or("");
    let stale = now.saturating_duration_since(w.last_diag_at) >= Duration::from_secs(STALE_DIAG_SECS);
    match stage {
        Stage::Idle => ("ARK is closed.".into(), None, None),
        Stage::Starting => {
            if !w.saw_diag && elapsed >= STARTING_TIMEOUT_SECS {
                return (
                    "ARK did not answer after starting.".into(),
                    Some(format!("No word from ARK for over {STARTING_TIMEOUT_SECS} s.")),
                    Some(
                        "Check the ARK window. If nothing opened, close ARK, make sure Steam finished downloading any mods, then launch again."
                            .into(),
                    ),
                );
            }
            let line = format!("Starting ARK… ({elapsed} s)");
            let detail = match (&w.install, target) {
                (Some(i), t) if !t.is_empty() => Some(format!("Launching {t} · {i} install")),
                (Some(i), _) => Some(format!("{i} install")),
                (None, t) if !t.is_empty() => Some(t.to_string()),
                _ => None,
            };
            (line, detail, None)
        }
        Stage::PayloadLoaded => {
            let ver = w.payload_version.map(|v| format!(" (v{v})")).unwrap_or_default();
            (
                format!("OpenARK patch loaded{ver}. Starting ARK…"),
                None,
                None,
            )
        }
        Stage::Menu => {
            let line = if target.is_empty() {
                "ARK is at the menu.".to_string()
            } else {
                format!("ARK is at the menu, joining {target}…")
            };
            (line, None, None)
        }
        Stage::InstallingMods => {
            let ready = w.mods_ready.unwrap_or(0);
            let total = w.mods_total.unwrap_or(0);
            let mb = w.mods_mb.unwrap_or(0);
            let quiet = now.saturating_duration_since(w.last_progress_at).as_secs();
            let stalled = w.mods_stalled_now(now);
            let line = if total > 0 {
                format!("Installing mods: {ready}/{total} ready · {mb} MB downloaded")
            } else {
                format!("Installing mods… {mb} MB downloaded")
            };
            if stalled {
                let downloading = w.steam_downloading_mods();
                let detail = if downloading {
                    format!("Steam is still downloading these mods (no new data for {quiet} s).")
                } else {
                    format!("No new mod data for {quiet} s.")
                };
                (
                    line,
                    Some(detail),
                    Some(if downloading {
                        "Wait for Steam > Downloads to finish, then launch again.".into()
                    } else {
                        // Steam never downloads Workshop mods while ARK is uninstalled in Steam (Tiny).
                        "Steam isn't downloading them. Close ARK and press Join again: OpenARK installs the server's mods itself."
                            .into()
                    }),
                )
            } else {
                (line, None, None)
            }
        }
        Stage::Joining => {
            let what = if !map.is_empty() {
                map.to_string()
            } else if !target.is_empty() {
                target.to_string()
            } else {
                "the server".to_string()
            };
            (format!("Joining {what}…"), None, None)
        }
        Stage::LoadingMap => {
            let what = if map.is_empty() { "the map".to_string() } else { map.to_string() };
            let mut line = format!("Loading {what}…");
            let mut detail = None;
            if let Some(bytes) = w.stream_bytes {
                line.push_str(&format!(" {} streamed", crate::bootstrap::format_compact_size(bytes)));
            }
            if let Some(speed) = stream_speed(&w.samples) {
                if speed > 0 {
                    detail = Some(format!("{} at {}", crate::bootstrap::format_compact_size(w.stream_bytes.unwrap_or(0)), speed_text(speed)));
                }
            }
            (line, detail, None)
        }
        Stage::InGame => {
            let what = if map.is_empty() { "ARK".to_string() } else { map.to_string() };
            let mut line = format!("In game on {what}.");
            if let Some(bytes) = w.stream_bytes {
                line.push_str(&format!(" {} streamed", crate::bootstrap::format_compact_size(bytes)));
            }
            if stale {
                line.push_str(&format!(" (no update from ARK for {} s)", now.saturating_duration_since(w.last_diag_at).as_secs()));
            }
            let detail = match &w.error {
                Some(e) => Some(e.message.clone()),
                None if stale => Some("ARK may be frozen. Check the game window.".into()),
                _ => None,
            };
            let next = if stale {
                Some("If the game looks frozen, close ARK and launch again.".into())
            } else {
                None
            };
            (line, detail, next)
        }
        Stage::Closed => {
            let mut line = "ARK closed.".to_string();
            let mut next = None;
            match w.exit_code {
                Some(0) => {}
                Some(code) => {
                    line = format!("ARK closed (exit code {code}).");
                    next = Some("Launch again. If it keeps crashing, run `OpenARK.exe logs` and send the output.".to_string());
                }
                None => {
                    if w.error.is_some() {
                        next = Some("Launch again. If it keeps happening, run `OpenARK.exe logs`.".to_string());
                    }
                }
            }
            let mut detail = w.error.as_ref().map(|e| e.message.clone());
            if let Some(reason) = read_breadcrumb(&w.cfg.win64) {
                detail = Some(match detail {
                    Some(d) => format!("{d} Last step before closing: {reason}"),
                    None => format!("Last step before closing: {reason}"),
                });
            }
            (line, detail, next)
        }
        Stage::Crashed => {
            let c = w.crash.as_ref();
            let line = format!("ARK crashed: {}.", c.map(Crash::headline).unwrap_or_else(|| "fatal error".into()));
            let detail = c.map(|c| {
                let files: Vec<String> = [&c.crashstack, &c.dump]
                    .into_iter()
                    .flatten()
                    .map(|p| p.display().to_string())
                    .collect();
                format!("{} Crash files: {}", w.error.as_ref().map(|e| e.message.as_str()).unwrap_or(""), files.join(", "))
                    .trim()
                    .to_string()
            });
            (
                line,
                detail,
                Some("Close ARK's crash window and launch again. If it repeats, run `OpenARK.exe game crash` and send the output.".into()),
            )
        }
        Stage::Error => match &w.error {
            Some(e) => (e.message.clone(), None, Some(e.next_step.clone())),
            None => (
                "ARK did not answer after starting.".into(),
                None,
                Some("Check the ARK window, then launch again.".into()),
            ),
        },
    }
}

impl Watch {
    fn mods_stalled_now(&self, now: Instant) -> bool {
        self.progress_seen
            && now.saturating_duration_since(self.last_progress_at) >= Duration::from_secs(MODS_STALL_SECS)
    }
}

fn speed_text(bps: u64) -> String {
    format!("{}/s", crate::bootstrap::format_compact_size(bps))
}

fn stream_speed(samples: &[(Instant, u64)]) -> Option<u64> {
    let (first_t, first_b) = samples.first()?;
    let (last_t, last_b) = samples.last()?;
    let secs = last_t.saturating_duration_since(*first_t).as_secs_f64();
    if secs < 1.0 || last_b <= first_b {
        return None;
    }
    Some(((last_b - first_b) as f64 / secs) as u64)
}

fn join_failure(ty: &str, msg: &str) -> (String, String) {
    let why = format!("Join failed: {ty}: {msg}");
    let next = match ty {
        "ModDLCNotInstalled" | "ModMisMatch" => {
            "Close ARK, let Steam finish downloading the server's mods (Steam > Downloads), then join again.".to_string()
        }
        "ConnectionTimeout" | "ConnectionLost" => {
            "Check the server is online and your connection is up, then try joining again. `OpenARK.exe servers` shows live player counts.".to_string()
        }
        "OutdatedClient" | "BuildIdMismatch" => {
            "The server runs a different ARK version. Update ARK in Steam, then join again.".to_string()
        }
        "NoLevel" | "LoadMapFailure" | "PackageMissing" | "PackageVersion" => {
            "The map could not be loaded. Close ARK and try again; if it keeps failing, verify ARK in Steam (Properties > Files > Verify).".to_string()
        }
        _ => "Close ARK and try joining again. Run `OpenARK.exe logs` for the full detail.".to_string(),
    };
    (why.trim_end().to_string(), next)
}

fn is_menu_map(map: &str) -> bool {
    map.is_empty()
        || map.eq_ignore_ascii_case("MainMenu")
        || map.eq_ignore_ascii_case("ShooterEntry")
        || map.eq_ignore_ascii_case("Entry")
}

fn clean_map(map: Option<&str>) -> Option<String> {
    let m = map?.trim();
    // Diag maps arrive as bare names or UE paths (/Game/Maps/TheIsland?…).
    let bare = m.rsplit('/').next().unwrap_or(m);
    let bare = bare.split('?').next().unwrap_or(bare).trim();
    (!bare.is_empty()).then(|| bare.to_string())
}

fn diag_len(win64: &Path) -> Option<u64> {
    std::fs::metadata(win64.join(DIAG_LOG)).ok().map(|m| m.len())
}

/// First useful line of `crash-breadcrumb.txt` (bounded), if the game left one.
pub fn read_breadcrumb(win64: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(win64.join(CRASH_BREADCRUMB)).ok()?;
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let cut: String = line.chars().take(300).collect();
    Some(cut)
}

pub mod crash;
pub mod events;
mod replay;
pub use crash::{Crash, Frame, Symbolizer};
pub use replay::snapshot_from_files;

#[cfg(windows)]
pub(crate) mod dir_watcher;
#[cfg(windows)]
use dir_watcher::DirWatcher;

#[cfg(test)]
mod tests;

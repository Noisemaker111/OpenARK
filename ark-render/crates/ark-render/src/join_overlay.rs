//! Off-thread 8-phase join progress overlay (`UpdateLayeredWindow` pill) and PDB-verified
//! engine/net vtable hooks (`Browse`, `LoadGameMods`, `LoadMap`, `NotifyControlMessage`).
//!
//! Renders on a dedicated lightweight Win32 thread at ~12.5 Hz so the progress pill, live
//! asset counter, and elapsed timer stay smooth even while `GameThread` is 100% blocked
//! inside synchronous `LoadGameMods` / `LoadMap`. Click-through, non-activating, tracks
//! ARK's window rect, hides immediately on Alt-Tab/minimize, and cleans up on hot-swap.

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;

use crate::ue::{FString, read_fstring, wide};

// PDB-verified vtable symbols & slots (`ShooterGame.exe`)
const SYM_VT_SHOOTER_ENGINE: &str = "??_7UShooterEngine@@6BUObject@@@";
const SLOT_LOAD_GAME_MODS: usize = 70;
const SLOT_BROWSE: usize = 129;
const SLOT_LOAD_MAP: usize = 130;

const SYM_VT_PENDING_NET_GAME: &str = "??_7UPendingNetGame@@6BFNetworkNotify@@@";
const SLOT_NOTIFY_CONTROL_MESSAGE: usize = 3;

// PDB-verified `FURL` field offsets (`pdbscan client class FURL`)
const FURL_HOST_OFF: usize = 0x10;
const FURL_MAP_OFF: usize = 0x28;

// UE4 `NMT_*` control message IDs
const NMT_WELCOME: u8 = 1;
const NMT_CHALLENGE: u8 = 3;
const NMT_MOD_LIST: u8 = 18;

const FAILURE_SHOW_MS: u64 = 5_000;
const IN_BODY_HIDE_MS: u64 = 2_000;
const MENU_HIDE_MS: u64 = 3_000;

type BrowseFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> i32;
type LoadGameModsFn = unsafe extern "system" fn(*mut c_void, *const c_void, bool) -> bool;
type LoadMapFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void, *mut c_void) -> bool;
type NotifyControlMsgFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u8, *mut c_void);

static ORIG_BROWSE: AtomicUsize = AtomicUsize::new(0);
static ORIG_LOAD_GAME_MODS: AtomicUsize = AtomicUsize::new(0);
static ORIG_LOAD_MAP: AtomicUsize = AtomicUsize::new(0);
static ORIG_NOTIFY_CTRL_MSG: AtomicUsize = AtomicUsize::new(0);

// ---------------------------------------------------------------------------
// Pure, unit-tested 8-phase JoinPhaseMachine + telemetry milestones
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinPhase {
    Idle,
    QueryingServer,
    UpdatingPatch,
    DownloadingMods { ready: usize, total: usize, mb: u64 },
    Connecting,
    SigningSteamTicket,
    LoadingMods { mod_count: usize },
    LoadingMap,
    Spawning,
    Failed { reason: String },
}

impl JoinPhase {
    pub fn stage_key(&self) -> &'static str {
        match self {
            JoinPhase::Idle => "idle",
            JoinPhase::QueryingServer => "querying",
            JoinPhase::UpdatingPatch => "updating_patch",
            JoinPhase::DownloadingMods { .. } => "downloading_mods",
            JoinPhase::Connecting => "connecting",
            JoinPhase::SigningSteamTicket => "steam_ticket",
            JoinPhase::LoadingMods { .. } => "loading_mods",
            JoinPhase::LoadingMap => "loading_map",
            JoinPhase::Spawning => "spawning",
            JoinPhase::Failed { .. } => "failed",
        }
    }
}

/// Recorded join-stage transition emitted to `ark-render-diag.jsonl` outside the lock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageTransition {
    pub stage: &'static str,
    pub prev_stage: Option<&'static str>,
    pub prev_ms: u64,
    pub elapsed_ms: u64,
    pub map: String,
    pub note: String,
    pub milestones: Option<JoinPhaseMilestones>,
}

/// Per-phase durations (ms) recorded across the latest join attempt for session reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JoinPhaseMilestones {
    pub query_ms: u64,
    pub update_ms: u64,
    pub modsync_ms: u64,
    pub connect_ms: u64,
    pub steam_ticket_ms: u64,
    pub load_mods_ms: u64,
    pub load_map_ms: u64,
    pub spawn_ms: u64,
    pub total_ms: u64,
    pub map: String,
    pub failed: bool,
}

impl JoinPhaseMilestones {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"map\":\"{}\",\"query_ms\":{},\"update_ms\":{},\"modsync_ms\":{},\"connect_ms\":{},\"steam_ticket_ms\":{},\"load_mods_ms\":{},\"load_map_ms\":{},\"spawn_ms\":{},\"total_ms\":{},\"failed\":{}}}",
            crate::diag::json_escape(&self.map),
            self.query_ms,
            self.update_ms,
            self.modsync_ms,
            self.connect_ms,
            self.steam_ticket_ms,
            self.load_mods_ms,
            self.load_map_ms,
            self.spawn_ms,
            self.total_ms,
            self.failed,
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OverlayView {
    pub phase_num: u8,
    pub title: String,
    pub detail: String,
    pub elapsed_text: String,
    pub is_error: bool,
    pub progress: f32,
}

pub struct JoinPhaseMachine {
    phase: JoinPhase,
    target: String,
    map_name: String,
    join_started_ms: Option<u64>,
    phase_entered_ms: u64,
    hide_after_ms: Option<u64>,
    assets_baseline: u64,
    mods_ready: usize,
    mods_total: usize,
    mods_mb: u64,
    mods_loaded: usize,
    current_milestones: JoinPhaseMilestones,
    last_completed: Option<JoinPhaseMilestones>,
    pending_transitions: Vec<StageTransition>,
}

impl Default for JoinPhaseMachine {
    fn default() -> Self {
        Self {
            phase: JoinPhase::Idle,
            target: String::new(),
            map_name: String::new(),
            join_started_ms: None,
            phase_entered_ms: 0,
            hide_after_ms: None,
            assets_baseline: 0,
            mods_ready: 0,
            mods_total: 0,
            mods_mb: 0,
            mods_loaded: 0,
            current_milestones: JoinPhaseMilestones::default(),
            last_completed: None,
            pending_transitions: Vec::new(),
        }
    }
}

/// Snapshot of a pending or failed join for 10 s pending pulses and unified `join_failure` events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingJoinInfo {
    pub stage: &'static str,
    pub map: String,
    pub elapsed_ms: u64,
    pub stage_ms: u64,
    pub mods_state: String,
    pub mods_ready: usize,
    pub mods_total: usize,
    pub mods_mb: u64,
    pub milestones: Option<JoinPhaseMilestones>,
}

/// Full join-failure context captured before the machine flips to `Failed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureContext {
    pub stage: &'static str,
    pub map: String,
    pub elapsed_ms: u64,
    pub stage_ms: u64,
    pub bytes_read: u64,
    pub stream_wire_bytes: u64,
    pub stream_rate_bps: u64,
    pub mods_state: String,
    pub mods_ready: usize,
    pub mods_total: usize,
    pub mods_mb: u64,
    pub milestones: Option<JoinPhaseMilestones>,
}

/// Tracks stream wire-byte rate across samples so a sudden failure still knows the last rate.
#[derive(Clone, Debug, Default)]
pub struct StreamRateTracker {
    prev_ms: u64,
    prev_wire: u64,
    last_rate_bps: u64,
    initialized: bool,
}

impl StreamRateTracker {
    pub fn sample(&mut self, now_ms: u64, wire_bytes: u64) -> u64 {
        if !self.initialized || wire_bytes < self.prev_wire {
            self.initialized = true;
            self.prev_ms = now_ms;
            self.prev_wire = wire_bytes;
            return self.last_rate_bps;
        }
        let dt = now_ms.saturating_sub(self.prev_ms);
        if dt >= 500 {
            let dw = wire_bytes.saturating_sub(self.prev_wire);
            self.last_rate_bps = dw.saturating_mul(1_000) / dt;
            self.prev_ms = now_ms;
            self.prev_wire = wire_bytes;
        }
        self.last_rate_bps
    }
}

impl JoinPhaseMachine {
    pub fn drain_transitions(&mut self) -> Vec<StageTransition> {
        std::mem::take(&mut self.pending_transitions)
    }

    pub fn mods_state_label(&self) -> String {
        match &self.phase {
            JoinPhase::DownloadingMods { ready, total, mb } => format!("downloading {ready}/{total} ({mb} MB)"),
            JoinPhase::LoadingMods { mod_count } if *mod_count > 0 => format!("loading {mod_count} mods"),
            JoinPhase::LoadingMods { .. } if self.mods_total > 0 => format!("loading {} mods", self.mods_total),
            _ if self.mods_loaded > 0 => format!("loaded {} mods", self.mods_loaded),
            _ if self.mods_total > 0 => {
                if self.mods_ready >= self.mods_total {
                    format!("{}/{} ready", self.mods_ready, self.mods_total)
                } else {
                    format!("{}/{} ({} MB)", self.mods_ready, self.mods_total, self.mods_mb)
                }
            }
            _ => "none".to_string(),
        }
    }

    /// Pending join snapshot while actively joining (not yet in-world or hiding).
    pub fn pending_info(&self, now_ms: u64) -> Option<PendingJoinInfo> {
        if !self.is_active() || self.hide_after_ms.is_some() {
            return None;
        }
        let elapsed_ms = self.join_started_ms.map_or(0, |t0| now_ms.saturating_sub(t0));
        let stage_ms = now_ms.saturating_sub(self.phase_entered_ms);
        Some(PendingJoinInfo {
            stage: self.phase.stage_key(),
            map: self.map_name.clone(),
            elapsed_ms,
            stage_ms,
            mods_state: self.mods_state_label(),
            mods_ready: self.mods_ready,
            mods_total: self.mods_total.max(self.mods_loaded),
            mods_mb: self.mods_mb,
            milestones: None,
        })
    }

    fn accumulate_current_phase(&mut self, now_ms: u64) {
        let dt = now_ms.saturating_sub(self.phase_entered_ms);
        match self.phase {
            JoinPhase::QueryingServer => self.current_milestones.query_ms += dt,
            JoinPhase::UpdatingPatch => self.current_milestones.update_ms += dt,
            JoinPhase::DownloadingMods { .. } => self.current_milestones.modsync_ms += dt,
            JoinPhase::Connecting => self.current_milestones.connect_ms += dt,
            JoinPhase::SigningSteamTicket => self.current_milestones.steam_ticket_ms += dt,
            JoinPhase::LoadingMods { .. } => self.current_milestones.load_mods_ms += dt,
            JoinPhase::LoadingMap => self.current_milestones.load_map_ms += dt,
            JoinPhase::Spawning => self.current_milestones.spawn_ms += dt,
            JoinPhase::Idle | JoinPhase::Failed { .. } => {}
        }
    }

    fn begin_or_advance(&mut self, next: JoinPhase, now_ms: u64, reset_timer: bool) {
        let (prev_stage, prev_ms) = if reset_timer || matches!(self.phase, JoinPhase::Idle | JoinPhase::Failed { .. }) {
            self.join_started_ms = Some(now_ms);
            self.current_milestones = JoinPhaseMilestones::default();
            self.map_name.clear();
            self.mods_ready = 0;
            self.mods_total = 0;
            self.mods_mb = 0;
            self.mods_loaded = 0;
            (None, 0)
        } else {
            let prev = self.phase.stage_key();
            let dt = now_ms.saturating_sub(self.phase_entered_ms);
            self.accumulate_current_phase(now_ms);
            if matches!(self.phase, JoinPhase::DownloadingMods { .. }) && self.mods_total > 0 {
                self.mods_ready = self.mods_total;
            }
            (Some(prev), dt)
        };
        let stage = next.stage_key();
        let note = match &next {
            JoinPhase::LoadingMods { mod_count } if *mod_count > 0 => format!("{mod_count} mods"),
            JoinPhase::DownloadingMods { total, .. } if *total > 0 => format!("{total} mods"),
            _ => String::new(),
        };
        let elapsed_ms = self.join_started_ms.map_or(0, |t0| now_ms.saturating_sub(t0));
        self.pending_transitions.push(StageTransition {
            stage,
            prev_stage,
            prev_ms,
            elapsed_ms,
            map: self.map_name.clone(),
            note,
            milestones: None,
        });
        self.phase = next;
        self.phase_entered_ms = now_ms;
        self.hide_after_ms = None;
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.phase, JoinPhase::Idle | JoinPhase::Failed { .. })
    }

    pub fn on_querying_server(&mut self, target: &str, now_ms: u64) {
        let clean = target.split('?').next().unwrap_or(target).trim();
        if !clean.is_empty() {
            self.target = clean.to_string();
        }
        if matches!(self.phase, JoinPhase::QueryingServer) {
            self.hide_after_ms = None;
            return;
        }
        self.begin_or_advance(JoinPhase::QueryingServer, now_ms, true);
    }

    pub fn on_updating_patch(&mut self, now_ms: u64) {
        if matches!(self.phase, JoinPhase::UpdatingPatch) {
            self.hide_after_ms = None;
            return;
        }
        self.begin_or_advance(JoinPhase::UpdatingPatch, now_ms, false);
    }

    pub fn on_downloading_mods(&mut self, ready: usize, total: usize, mb: u64, now_ms: u64) {
        if let JoinPhase::DownloadingMods { .. } = self.phase {
            self.mods_ready = ready;
            self.mods_total = total;
            self.mods_mb = mb;
            self.phase = JoinPhase::DownloadingMods { ready, total, mb };
            self.hide_after_ms = None;
            return;
        }
        self.begin_or_advance(JoinPhase::DownloadingMods { ready, total, mb }, now_ms, false);
        self.mods_ready = ready;
        self.mods_total = total;
        self.mods_mb = mb;
    }

    pub fn on_connecting(&mut self, target: &str, now_ms: u64) {
        let clean = target.split('?').next().unwrap_or(target).trim();
        if !clean.is_empty() {
            self.target = clean.to_string();
        }
        if matches!(self.phase, JoinPhase::Connecting) {
            self.hide_after_ms = None;
            return;
        }
        let reset = matches!(self.phase, JoinPhase::Idle | JoinPhase::Failed { .. } | JoinPhase::Spawning);
        self.begin_or_advance(JoinPhase::Connecting, now_ms, reset);
    }

    pub fn on_signing_steam_ticket(&mut self, now_ms: u64) {
        if matches!(self.phase, JoinPhase::SigningSteamTicket) {
            self.hide_after_ms = None;
            return;
        }
        self.begin_or_advance(JoinPhase::SigningSteamTicket, now_ms, false);
    }

    pub fn on_loading_mods(&mut self, mod_count: usize, assets_opened_now: u64, now_ms: u64) {
        if let JoinPhase::LoadingMods { mod_count: prev } = self.phase {
            if mod_count > 0 {
                self.mods_loaded = mod_count;
                if self.mods_total == 0 {
                    self.mods_total = mod_count;
                }
                if prev == 0 {
                    self.phase = JoinPhase::LoadingMods { mod_count };
                }
            }
            self.hide_after_ms = None;
            return;
        }
        self.assets_baseline = assets_opened_now;
        self.begin_or_advance(JoinPhase::LoadingMods { mod_count }, now_ms, false);
        if mod_count > 0 {
            self.mods_loaded = mod_count;
            if self.mods_total == 0 {
                self.mods_total = mod_count;
            }
        }
    }

    pub fn on_loading_map(&mut self, map: &str, assets_opened_now: u64, now_ms: u64) {
        let clean = clean_map_name(map);
        if !clean.is_empty() {
            self.map_name = clean.clone();
            self.current_milestones.map = clean;
        }
        if matches!(self.phase, JoinPhase::LoadingMap) {
            self.hide_after_ms = None;
            return;
        }
        self.assets_baseline = assets_opened_now;
        self.begin_or_advance(JoinPhase::LoadingMap, now_ms, false);
    }

    pub fn on_spawning(&mut self, map: &str, now_ms: u64) {
        let clean = clean_map_name(map);
        if !clean.is_empty() {
            self.map_name = clean.clone();
            self.current_milestones.map = clean;
        }
        if matches!(self.phase, JoinPhase::Spawning) {
            return;
        }
        self.begin_or_advance(JoinPhase::Spawning, now_ms, false);
    }

    pub fn on_failed(&mut self, reason: &str, now_ms: u64) {
        let _ = self.fail_and_snapshot(reason, now_ms, true);
    }

    pub fn fail_and_snapshot(&mut self, reason: &str, now_ms: u64, emit_transition: bool) -> PendingJoinInfo {
        let active_stage = self.phase.stage_key();
        let prev_stage = (!matches!(self.phase, JoinPhase::Idle | JoinPhase::Failed { .. })).then_some(active_stage);
        let stage_ms = prev_stage.map_or(0, |_| now_ms.saturating_sub(self.phase_entered_ms));
        let mods_state = self.mods_state_label();
        let (mods_ready, mods_total, mods_mb) = (self.mods_ready, self.mods_total.max(self.mods_loaded), self.mods_mb);
        self.accumulate_current_phase(now_ms);
        let elapsed_ms = self.join_started_ms.map_or(0, |t0| now_ms.saturating_sub(t0));
        if self.join_started_ms.is_some() {
            self.current_milestones.total_ms = elapsed_ms;
            self.current_milestones.failed = true;
            self.last_completed = Some(self.current_milestones.clone());
        }
        let short = truncate_reason(reason, 64);
        if emit_transition {
            self.pending_transitions.push(StageTransition {
                stage: "failed",
                prev_stage,
                prev_ms: stage_ms,
                elapsed_ms,
                map: self.map_name.clone(),
                note: short.clone(),
                milestones: self.last_completed.clone(),
            });
        }
        let map = self.map_name.clone();
        let milestones = self.last_completed.clone();
        self.phase = JoinPhase::Failed { reason: short };
        self.phase_entered_ms = now_ms;
        self.hide_after_ms = Some(now_ms.saturating_add(FAILURE_SHOW_MS));
        PendingJoinInfo {
            stage: prev_stage.unwrap_or("idle"),
            map,
            elapsed_ms,
            stage_ms,
            mods_state,
            mods_ready,
            mods_total,
            mods_mb,
            milestones,
        }
    }

    /// Processes periodic `poll_diag_context` updates (`in_body` and return-to-MainMenu auto-hide).
    pub fn on_game_context(&mut self, map: &str, loading: bool, in_body: bool, now_ms: u64) {
        if in_body {
            if self.is_active() && self.hide_after_ms.is_none() {
                if !map.is_empty() && !is_menu_map(map) {
                    let clean = clean_map_name(map);
                    self.map_name = clean.clone();
                    self.current_milestones.map = clean;
                }
                let prev_stage = Some(self.phase.stage_key());
                let prev_ms = now_ms.saturating_sub(self.phase_entered_ms);
                self.accumulate_current_phase(now_ms);
                let elapsed_ms = self.join_started_ms.map_or(0, |t0| now_ms.saturating_sub(t0));
                if self.join_started_ms.is_some() {
                    self.current_milestones.total_ms = elapsed_ms;
                    self.current_milestones.failed = false;
                    self.last_completed = Some(self.current_milestones.clone());
                }
                self.pending_transitions.push(StageTransition {
                    stage: "in_world",
                    prev_stage,
                    prev_ms,
                    elapsed_ms,
                    map: self.map_name.clone(),
                    note: String::new(),
                    milestones: self.last_completed.clone(),
                });
                if !matches!(self.phase, JoinPhase::Spawning) {
                    self.phase = JoinPhase::Spawning;
                    self.phase_entered_ms = now_ms;
                }
                self.hide_after_ms = Some(now_ms.saturating_add(IN_BODY_HIDE_MS));
            }
            return;
        }
        // Returned to MainMenu while not loading and no pre-connect phase is active -> hide after 3 s.
        if !loading && is_menu_map(map) {
            let post_connect = matches!(
                self.phase,
                JoinPhase::LoadingMods { .. } | JoinPhase::LoadingMap | JoinPhase::Spawning
            );
            if post_connect && self.hide_after_ms.is_none() {
                self.hide_after_ms = Some(now_ms.saturating_add(MENU_HIDE_MS));
            }
        }
    }

    pub fn last_milestones(&self) -> Option<&JoinPhaseMilestones> {
        self.last_completed.as_ref()
    }

    /// Read-only copy for the Tiny top strip; `None` when idle or past its hide time.
    pub fn snapshot(&self, now_ms: u64) -> Option<crate::tiny_overlay::JoinSnapshot> {
        let gone = matches!(self.phase, JoinPhase::Idle) || self.hide_after_ms.is_some_and(|t| now_ms >= t);
        let started_ms = self.join_started_ms.unwrap_or(self.phase_entered_ms);
        (!gone).then(|| crate::tiny_overlay::JoinSnapshot { phase: self.phase.clone(), target: self.target.clone(), map: self.map_name.clone(), started_ms, hide_at_ms: self.hide_after_ms })
    }

    pub fn render_view(&mut self, now_ms: u64, live_assets_opened: u64, prewarm_completed: u64) -> Option<OverlayView> {
        if matches!(self.phase, JoinPhase::Idle) {
            return None;
        }
        if let Some(hide_at) = self.hide_after_ms {
            if now_ms >= hide_at {
                self.phase = JoinPhase::Idle;
                self.hide_after_ms = None;
                return None;
            }
        }
        let elapsed_s = self
            .join_started_ms
            .map_or(0, |t0| now_ms.saturating_sub(t0) / 1000);
        let elapsed_text = format!("{:02}:{:02}", elapsed_s / 60, elapsed_s % 60);
        let delta_files = live_assets_opened.saturating_sub(self.assets_baseline);
        let map_disp = if self.map_name.is_empty() { "world" } else { self.map_name.as_str() };

        let (phase_num, title, detail, is_error, progress) = match &self.phase {
            JoinPhase::Idle => return None,
            JoinPhase::QueryingServer => (
                1,
                "Querying server...".to_string(),
                if self.target.is_empty() {
                    "Checking A2S server info & mod list".to_string()
                } else {
                    self.target.clone()
                },
                false,
                0.10,
            ),
            JoinPhase::UpdatingPatch => (
                2,
                "Updating JonsPatch...".to_string(),
                "Downloading & verifying signed update".to_string(),
                false,
                0.22,
            ),
            JoinPhase::DownloadingMods { ready, total, mb } => {
                let frac = if *total > 0 { (*ready as f32 / *total as f32).clamp(0.0, 1.0) } else { 0.5 };
                (
                    3,
                    format!("Downloading mods ({ready}/{total}, {mb} MB)..."),
                    "Steam Workshop sync".to_string(),
                    false,
                    0.25 + frac * 0.15,
                )
            }
            JoinPhase::Connecting => (
                4,
                "Connecting to server...".to_string(),
                if self.target.is_empty() {
                    "Opening network handshake".to_string()
                } else {
                    self.target.clone()
                },
                false,
                0.45,
            ),
            JoinPhase::SigningSteamTicket => (
                5,
                "Signing Steam auth ticket...".to_string(),
                "Authenticating session with server".to_string(),
                false,
                0.55,
            ),
            JoinPhase::LoadingMods { mod_count } => {
                let mut d = if *mod_count > 0 {
                    format!("{mod_count} mods | {delta_files} files opened")
                } else {
                    format!("{delta_files} files opened")
                };
                if prewarm_completed > 0 {
                    d.push_str(&format!(" | {prewarm_completed} warmed"));
                }
                (6, "Loading mods & game data...".to_string(), d, false, 0.70)
            }
            JoinPhase::LoadingMap => {
                let d = if delta_files > 0 {
                    format!("{delta_files} assets opened")
                } else {
                    "Streaming map packages".to_string()
                };
                (7, format!("Loading map ({map_disp})..."), d, false, 0.85)
            }
            JoinPhase::Spawning => (
                8,
                format!("Spawning into {map_disp}..."),
                if self.hide_after_ms.is_some() {
                    "Connected".to_string()
                } else {
                    "Waiting for survivor pawn".to_string()
                },
                false,
                0.96,
            ),
            JoinPhase::Failed { reason } => (
                0,
                format!("Join failed: {reason}"),
                "Returning to menu".to_string(),
                true,
                1.0,
            ),
        };

        Some(OverlayView {
            phase_num,
            title,
            detail,
            elapsed_text,
            is_error,
            progress,
        })
    }
}

pub(crate) fn clean_map_name(raw: &str) -> String {
    let base = raw.split('?').next().unwrap_or(raw).trim();
    let leaf = base.rsplit(['/', '\\']).next().unwrap_or(base).trim();
    leaf.strip_suffix(".umap").unwrap_or(leaf).to_string()
}

pub(crate) fn is_menu_map(map: &str) -> bool {
    let clean = clean_map_name(map);
    clean.is_empty()
        || clean.eq_ignore_ascii_case("MainMenu")
        || clean.eq_ignore_ascii_case("ShooterEntry")
}

fn truncate_reason(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

// ---------------------------------------------------------------------------
// Global machine + public event entry points wired from engine & modsync hooks
// ---------------------------------------------------------------------------

static MACHINE: OnceLock<Mutex<JoinPhaseMachine>> = OnceLock::new();
static RATE_TRACKER: Mutex<StreamRateTracker> = Mutex::new(StreamRateTracker {
    prev_ms: 0,
    prev_wire: 0,
    last_rate_bps: 0,
    initialized: false,
});

const PENDING_PULSE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
static PULSE_STARTED: AtomicBool = AtomicBool::new(false);
static PULSE_STOP: OnceLock<(Mutex<bool>, std::sync::Condvar)> = OnceLock::new();
static PULSE_THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

fn pulse_signal() -> &'static (Mutex<bool>, std::sync::Condvar) {
    PULSE_STOP.get_or_init(|| (Mutex::new(false), std::sync::Condvar::new()))
}

fn sample_io(now_ms: u64) -> (u64, u64, u64) {
    let fs_read = crate::loadfix::file_index_stats().total_bytes_read;
    let (wire, served) = crate::loadfix::stream_file::quick_io_stats().unwrap_or((0, 0));
    let bytes_read = fs_read.max(served);
    let rate_bps = RATE_TRACKER
        .lock()
        .map(|mut t| t.sample(now_ms, wire))
        .unwrap_or(0);
    (bytes_read, wire, rate_bps)
}

fn emit_pending_pulse() {
    let now_ms = crate::diag::elapsed_ms();
    let Some(info) = machine().lock().ok().and_then(|m| m.pending_info(now_ms)) else {
        return;
    };
    let (bytes_read, wire, rate_bps) = sample_io(now_ms);
    let mut msg = format!(
        "pending {} ({:.1}s in stage, {:.1}s total, read {:.1} MB, stream {:.2} MB/s, mods {})",
        info.stage,
        info.stage_ms as f64 / 1000.0,
        info.elapsed_ms as f64 / 1000.0,
        bytes_read as f64 / 1_048_576.0,
        rate_bps as f64 / 1_048_576.0,
        info.mods_state,
    );
    if !info.map.is_empty() {
        msg = format!("pending {} {} ({:.1}s in stage, {:.1}s total, read {:.1} MB, stream {:.2} MB/s, mods {})",
            info.stage,
            info.map,
            info.stage_ms as f64 / 1000.0,
            info.elapsed_ms as f64 / 1000.0,
            bytes_read as f64 / 1_048_576.0,
            rate_bps as f64 / 1_048_576.0,
            info.mods_state,
        );
    }
    let mut extra = format!(
        "\"stage\":\"{}\",\"pending\":true,\"elapsed_ms\":{},\"stage_ms\":{},\"bytes_read\":{},\"stream_wire_bytes\":{},\"stream_rate_bps\":{},\"mods_state\":\"{}\",\"mods_ready\":{},\"mods_total\":{},\"mods_mb\":{}",
        info.stage,
        info.elapsed_ms,
        info.stage_ms,
        bytes_read,
        wire,
        rate_bps,
        crate::diag::json_escape(&info.mods_state),
        info.mods_ready,
        info.mods_total,
        info.mods_mb,
    );
    if !info.map.is_empty() {
        extra.push_str(&format!(",\"map\":\"{}\"", crate::diag::json_escape(&info.map)));
    }
    crate::diag::event("join_stage", &msg, &extra);
}

/// Off-thread 10 s pulse while a join is pending: keeps logging even when GameThread and RHI
/// are blocked inside synchronous `LoadGameMods` / `LoadMap` or a pending network timeout.
fn ensure_pending_pulse_thread() {
    if crate::host::is_deactivated() || PULSE_STARTED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let handle = std::thread::Builder::new()
        .name("openark-join-pulse".into())
        .spawn(|| {
            let (lock, cv) = pulse_signal();
            let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut last_pulse = std::time::Instant::now();
            loop {
                if *stopped || crate::host::is_deactivated() {
                    break;
                }
                let wait_for = PENDING_PULSE_INTERVAL.saturating_sub(last_pulse.elapsed());
                let (guard, _) = cv.wait_timeout(stopped, wait_for).unwrap_or_else(|e| e.into_inner());
                stopped = guard;
                if *stopped || crate::host::is_deactivated() {
                    break;
                }
                if last_pulse.elapsed() < PENDING_PULSE_INTERVAL {
                    continue;
                }
                last_pulse = std::time::Instant::now();
                drop(stopped);
                emit_pending_pulse();
                stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
            }
        })
        .ok();
    if let (Some(h), Ok(mut slot)) = (handle, PULSE_THREAD.lock()) {
        *slot = Some(h);
    }
}

fn machine() -> &'static Mutex<JoinPhaseMachine> {
    MACHINE.get_or_init(|| Mutex::new(JoinPhaseMachine::default()))
}

fn emit_transition(tr: &StageTransition) {
    let now_ms = crate::diag::elapsed_ms();
    let (bytes_read, wire, rate_bps) = sample_io(now_ms);
    let mut msg = String::from(tr.stage);
    if !tr.map.is_empty() {
        msg.push(' ');
        msg.push_str(&tr.map);
    }
    if !tr.note.is_empty() {
        msg.push_str(": ");
        msg.push_str(&tr.note);
    }
    if let Some(prev) = tr.prev_stage {
        msg.push_str(&format!(" (prev {prev} {:.1}s, total {:.1}s)", tr.prev_ms as f64 / 1000.0, tr.elapsed_ms as f64 / 1000.0));
    }
    let mut extra = format!(
        "\"stage\":\"{}\",\"elapsed_ms\":{},\"prev_ms\":{},\"bytes_read\":{},\"stream_wire_bytes\":{},\"stream_rate_bps\":{}",
        tr.stage, tr.elapsed_ms, tr.prev_ms, bytes_read, wire, rate_bps,
    );
    if let Some(prev) = tr.prev_stage {
        extra.push_str(&format!(",\"prev_stage\":\"{prev}\""));
    }
    if !tr.map.is_empty() {
        extra.push_str(&format!(",\"map\":\"{}\"", crate::diag::json_escape(&tr.map)));
    }
    if let Some(ms) = &tr.milestones {
        extra.push_str(&format!(
            ",\"query_ms\":{},\"update_ms\":{},\"modsync_ms\":{},\"connect_ms\":{},\"steam_ticket_ms\":{},\"load_mods_ms\":{},\"load_map_ms\":{},\"spawn_ms\":{},\"total_ms\":{},\"failed\":{}",
            ms.query_ms, ms.update_ms, ms.modsync_ms, ms.connect_ms, ms.steam_ticket_ms,
            ms.load_mods_ms, ms.load_map_ms, ms.spawn_ms, ms.total_ms, ms.failed,
        ));
    }
    crate::diag::event("join_stage", &msg, &extra);
    if matches!(tr.stage, "connecting" | "loading_mods" | "loading_map" | "spawning" | "in_world" | "failed") {
        crate::loadfix::stream_file::log_stage_snapshot(tr.stage, &tr.map);
    }
}

fn with_machine(f: impl FnOnce(&mut JoinPhaseMachine)) {
    let (active, transitions) = if let Ok(mut m) = machine().lock() {
        f(&mut m);
        let active = m.is_active();
        crate::focusfix::set_join_active(active);
        (active, m.drain_transitions())
    } else {
        (false, Vec::new())
    };
    if active {
        ensure_pending_pulse_thread();
    }
    for tr in transitions {
        emit_transition(&tr);
    }
}

pub fn on_querying_server(target: &str) {
    let now = crate::diag::elapsed_ms();
    with_machine(|m| m.on_querying_server(target, now));
}

pub fn on_updating_patch() {
    let now = crate::diag::elapsed_ms();
    with_machine(|m| m.on_updating_patch(now));
}

pub fn on_downloading_mods(ready: usize, total: usize, mb: u64) {
    let now = crate::diag::elapsed_ms();
    with_machine(|m| m.on_downloading_mods(ready, total, mb, now));
}

pub fn on_connecting(target: &str) {
    let now = crate::diag::elapsed_ms();
    with_machine(|m| m.on_connecting(target, now));
}

pub fn on_signing_steam_ticket() {
    let now = crate::diag::elapsed_ms();
    with_machine(|m| m.on_signing_steam_ticket(now));
}

pub fn on_loading_mods(mod_count: usize) {
    let now = crate::diag::elapsed_ms();
    let opened = crate::loadfix::file_index_stats().assets_opened;
    with_machine(|m| m.on_loading_mods(mod_count, opened, now));
}

pub fn on_loading_map(map: &str) {
    let (now, opened) = (crate::diag::elapsed_ms(), crate::loadfix::file_index_stats().assets_opened);
    with_machine(|m| m.on_loading_map(map, opened, now));
    crate::tiny_overlay::on_load_map(map); // the Tiny panel's map step starts here too
}

pub fn on_spawning(map: &str) {
    let now = crate::diag::elapsed_ms();
    with_machine(|m| m.on_spawning(map, now));
}

pub fn on_join_failed(reason: &str) {
    crate::loadfix::set_mem_cache_enabled(false);
    let now = crate::diag::elapsed_ms();
    with_machine(|m| m.on_failed(reason, now));
}

/// Captures the active join stage, timings, I/O totals, stream rate and mods state BEFORE
/// flipping to `Failed`, so `diag::failures` emits one complete `net_failure`/`travel_failure` event.
pub fn on_join_failed_context(reason: &str) -> FailureContext {
    crate::loadfix::set_mem_cache_enabled(false);
    let now = crate::diag::elapsed_ms();
    let info = if let Ok(mut m) = machine().lock() {
        let info = m.fail_and_snapshot(reason, now, false);
        crate::focusfix::set_join_active(false);
        info
    } else {
        PendingJoinInfo {
            stage: "idle",
            map: String::new(),
            elapsed_ms: 0,
            stage_ms: 0,
            mods_state: "none".into(),
            mods_ready: 0,
            mods_total: 0,
            mods_mb: 0,
            milestones: None,
        }
    };
    let (bytes_read, stream_wire_bytes, stream_rate_bps) = sample_io(now);
    crate::loadfix::stream_file::log_stage_snapshot("failed", &info.map);
    FailureContext {
        stage: info.stage,
        map: info.map,
        elapsed_ms: info.elapsed_ms,
        stage_ms: info.stage_ms,
        bytes_read,
        stream_wire_bytes,
        stream_rate_bps,
        mods_state: info.mods_state,
        mods_ready: info.mods_ready,
        mods_total: info.mods_total,
        mods_mb: info.mods_mb,
        milestones: info.milestones,
    }
}

pub fn on_game_context(map: &str, loading: bool, in_body: bool) {
    let now = crate::diag::elapsed_ms();
    crate::focusfix::set_async_loading(loading);
    if in_body {
        // Player spawned into the world: evict the loading RAM cache to 0 MB during gameplay.
        crate::loadfix::set_mem_cache_enabled(false);
    } else if !loading && is_menu_map(map) {
        crate::loadfix::trigger_menu_prewarm();
    }
    with_machine(|m| m.on_game_context(map, loading, in_body, now));
}

pub fn last_milestones() -> Option<JoinPhaseMilestones> {
    machine().lock().ok().and_then(|m| m.last_milestones().cloned())
}

pub fn snapshot(now_ms: u64) -> Option<crate::tiny_overlay::JoinSnapshot> {
    machine().lock().ok().and_then(|m| m.snapshot(now_ms))
}

// ---------------------------------------------------------------------------
// PDB-verified vtable slot hooks (`LoaderHostV1`, zero inline detours)
// ---------------------------------------------------------------------------

unsafe fn read_furl_host_map(url: *mut c_void) -> (String, String) {
    if (url as usize) < 0x10000 {
        return (String::new(), String::new());
    }
    let host = read_fstring(unsafe { (url as *const u8).add(FURL_HOST_OFF).cast::<FString>() });
    let map = read_fstring(unsafe { (url as *const u8).add(FURL_MAP_OFF).cast::<FString>() });
    (host, map)
}

unsafe extern "system" fn browse_hook(
    this: *mut c_void,
    world_ctx: *mut c_void,
    url: *mut c_void,
    error: *mut c_void,
) -> i32 {
    let (host, map) = unsafe { read_furl_host_map(url) };
    if !host.is_empty() {
        crate::loadfix::set_mem_cache_enabled(true);
        on_connecting(&host);
    } else if !map.is_empty() && !is_menu_map(&map) {
        crate::loadfix::set_mem_cache_enabled(true);
        on_loading_map(&map);
    }
    let _profile = crate::diag::LoadProfileScope::enter(&format!("browse:{host}"));
    let _scope = crate::focusfix::LoadingScope::enter();
    let orig = ORIG_BROWSE.load(std::sync::atomic::Ordering::Acquire);
    if orig != 0 {
        let f: BrowseFn = unsafe { std::mem::transmute(orig) };
        unsafe { f(this, world_ctx, url, error) }
    } else {
        0
    }
}

unsafe extern "system" fn load_game_mods_hook(
    this: *mut c_void,
    mods_tarray: *const c_void,
    b_send_net_keep_alive: bool,
) -> bool {
    let fingerprints = unsafe { crate::loadfix::mod_cache::extract_mod_fingerprints(mods_tarray) };
    let mod_count = fingerprints.as_ref().map_or_else(
        || {
            if (mods_tarray as usize) >= 0x10000 {
                unsafe { *((mods_tarray as *const u8).add(8) as *const i32) }.max(0) as usize
            } else {
                0
            }
        },
        Vec::len,
    );

    if let Some(ref mods) = fingerprints {
        if unsafe { crate::loadfix::mod_cache::try_skip_same_mods(this, mods) } {
            return true;
        }
        if !mods.is_empty() {
            crate::loadfix::set_mem_cache_enabled(true);
            let mod_ids: Vec<u64> = mods.iter().map(|m| m.id).collect();
            crate::loadfix::trigger_mod_prewarm(&mod_ids);
        }
    }

    let prev_map = machine()
        .lock()
        .ok()
        .and_then(|m| matches!(m.phase, JoinPhase::LoadingMap).then(|| m.map_name.clone()))
        .filter(|s| !s.is_empty());

    on_loading_mods(mod_count);
    let _profile = crate::diag::LoadProfileScope::enter("load_game_mods");
    let _scope = crate::focusfix::LoadingScope::enter();
    let orig = ORIG_LOAD_GAME_MODS.load(std::sync::atomic::Ordering::Acquire);
    let ok = if orig != 0 {
        let f: LoadGameModsFn = unsafe { std::mem::transmute(orig) };
        unsafe { f(this, mods_tarray, b_send_net_keep_alive) }
    } else {
        false
    };

    if ok {
        if let Some(mods) = fingerprints.filter(|m| !m.is_empty()) {
            unsafe { crate::loadfix::mod_cache::record_loaded_mods(this, mods) };
        } else {
            crate::loadfix::mod_cache::invalidate();
        }
        // If `LoadGameMods` ran nested inside `LoadMap`, restore `LoadingMap` so the strip
        // does not stay on "Loading N mods" while the map continues loading.
        if let Some(map) = prev_map {
            on_loading_map(&map);
        }
    } else {
        crate::loadfix::mod_cache::invalidate();
    }
    ok
}

unsafe extern "system" fn load_map_hook(
    this: *mut c_void,
    world_ctx: *mut c_void,
    url: *mut c_void,
    pending: *mut c_void,
    error: *mut c_void,
) -> bool {
    let (_host, map) = unsafe { read_furl_host_map(url) };
    let real_map = !map.is_empty() && !is_menu_map(&map);
    if real_map {
        crate::loadfix::set_mem_cache_enabled(true);
        on_loading_map(&map);
    }
    let _profile = crate::diag::LoadProfileScope::enter(&format!("load_map:{map}"));
    let _scope = crate::focusfix::LoadingScope::enter();
    let orig = ORIG_LOAD_MAP.load(std::sync::atomic::Ordering::Acquire);
    // A handover's reconnect reloads the same map: its assets stay loaded across the GC.
    let ok = crate::loadfix::keep_world::load_map(real_map, &map, [this, world_ctx, url, pending].map(|p| p as usize), || {
        orig != 0 && unsafe { std::mem::transmute::<usize, LoadMapFn>(orig)(this, world_ctx, url, pending, error) }
    });
    if ok && real_map {
        on_spawning(&map);
    }
    ok
}

unsafe extern "system" fn notify_control_msg_hook(
    this: *mut c_void,
    conn: *mut c_void,
    msg_type: u8,
    bunch: *mut c_void,
) {
    match msg_type {
        NMT_CHALLENGE => on_signing_steam_ticket(),
        NMT_MOD_LIST => on_loading_mods(0),
        NMT_WELCOME => on_connecting("Server accepted connection"),
        _ => {}
    }
    let orig = ORIG_NOTIFY_CTRL_MSG.load(std::sync::atomic::Ordering::Acquire);
    if orig != 0 {
        let f: NotifyControlMsgFn = unsafe { std::mem::transmute(orig) };
        unsafe { f(this, conn, msg_type, bunch) };
    }
}

pub fn install() {
    if !crate::in_shootergame() || crate::has_switch("-noarkjoinoverlay") {
        return;
    }
    let mut hooked = 0usize;
    if let Some(vt) = crate::ue::sym(SYM_VT_SHOOTER_ENGINE) {
        if unsafe { crate::host::hook_vtable_slot(vt, SLOT_BROWSE, browse_hook as BrowseFn as usize, &ORIG_BROWSE) }.is_ok() {
            hooked += 1;
        }
        if unsafe { crate::host::hook_vtable_slot(vt, SLOT_LOAD_GAME_MODS, load_game_mods_hook as LoadGameModsFn as usize, &ORIG_LOAD_GAME_MODS) }.is_ok() {
            hooked += 1;
        }
        if unsafe { crate::host::hook_vtable_slot(vt, SLOT_LOAD_MAP, load_map_hook as LoadMapFn as usize, &ORIG_LOAD_MAP) }.is_ok() {
            hooked += 1;
        }
    }
    if let Some(vt) = crate::ue::sym(SYM_VT_PENDING_NET_GAME) {
        if unsafe { crate::host::hook_vtable_slot(vt, SLOT_NOTIFY_CONTROL_MESSAGE, notify_control_msg_hook as NotifyControlMsgFn as usize, &ORIG_NOTIFY_CTRL_MSG) }.is_ok() {
            hooked += 1;
        }
    }
    crate::log(&format!("join_overlay: hooked {hooked}/4 vtable slots"));
}

// ---------------------------------------------------------------------------
// Dedicated Win32 Layered Window thread (~12.5 Hz, UpdateLayeredWindow)
// ---------------------------------------------------------------------------

const PILL_W: i32 = 380;
const PILL_H: i32 = 60;

static OVERLAY_STARTED: AtomicBool = AtomicBool::new(false);
static OVERLAY_STOP_EVENT: AtomicUsize = AtomicUsize::new(0);
static OVERLAY_THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

/// Starts the dedicated Win32 layered-window thread once (called from `engine_tick`, outside `DllMain`).
pub fn ensure_window_thread() {
    if !crate::in_shootergame()
        || crate::headless::requested()
        || crate::bench::is_bench_mode()
        || crate::has_switch("-noarkjoinoverlay")
        || crate::host::is_deactivated()
    {
        return;
    }
    if OVERLAY_STARTED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let stop_ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if stop_ev.is_null() {
        OVERLAY_STARTED.store(false, std::sync::atomic::Ordering::Release);
        return;
    }
    OVERLAY_STOP_EVENT.store(stop_ev as usize, std::sync::atomic::Ordering::Release);
    let ev_val = stop_ev as usize;
    match std::thread::Builder::new()
        .name("ark-join-overlay".into())
        .spawn(move || overlay_thread_main(ev_val as *mut c_void))
    {
        Ok(h) => {
            if let Ok(mut g) = OVERLAY_THREAD.lock() {
                *g = Some(h);
            }
        }
        Err(_) => {
            unsafe { CloseHandle(stop_ev) };
            OVERLAY_STOP_EVENT.store(0, std::sync::atomic::Ordering::Release);
            OVERLAY_STARTED.store(false, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Cleanly signals and joins the overlay window thread and destroys all Win32 resources on hot-swap.
pub fn on_deactivate() {
    let ev = OVERLAY_STOP_EVENT.load(std::sync::atomic::Ordering::Acquire) as *mut c_void;
    if !ev.is_null() {
        unsafe { SetEvent(ev) };
    }
    let handle = OVERLAY_THREAD.lock().ok().and_then(|mut g| g.take());
    if let Some(h) = handle {
        let _ = h.join();
    }
    let ev = OVERLAY_STOP_EVENT.swap(0, std::sync::atomic::Ordering::AcqRel) as *mut c_void;
    if !ev.is_null() {
        unsafe { CloseHandle(ev) };
    }
    if let Some((lock, cv)) = PULSE_STOP.get() {
        if let Ok(mut stop) = lock.lock() {
            *stop = true;
            cv.notify_all();
        }
    }
    if let Some(h) = PULSE_THREAD.lock().ok().and_then(|mut g| g.take()) {
        let _ = h.join();
    }
    crate::focusfix::set_join_active(false);
}

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: *mut c_void,
    h_icon: *mut c_void,
    h_cursor: *mut c_void,
    hbr_background: *mut c_void,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: *mut c_void,
}

#[repr(C)]
struct Point { x: i32, y: i32 }

#[repr(C)]
struct Size { cx: i32, cy: i32 }

#[repr(C)]
struct Rect { left: i32, top: i32, right: i32, bottom: i32 }

#[repr(C)]
struct Msg {
    hwnd: *mut c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: Point,
}

#[repr(C)]
struct BlendFunction { blend_op: u8, blend_flags: u8, source_constant_alpha: u8, alpha_format: u8 }

#[repr(C)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(sec: *const c_void, manual_reset: i32, initial: i32, name: *const u16) -> *mut c_void;
    fn SetEvent(h: *mut c_void) -> i32;
    fn CloseHandle(h: *mut c_void) -> i32;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassExW(wc: *const WndClassExW) -> u16;
    fn UnregisterClassW(class_name: *const u16, hinst: *mut c_void) -> i32;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: *mut c_void,
        menu: *mut c_void,
        hinst: *mut c_void,
        param: *mut c_void,
    ) -> *mut c_void;
    fn DestroyWindow(hwnd: *mut c_void) -> i32;
    fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wp: usize, lp: isize) -> isize;
    fn ShowWindow(hwnd: *mut c_void, cmd: i32) -> i32;
    fn SetWindowPos(hwnd: *mut c_void, after: *mut c_void, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    fn PeekMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn MsgWaitForMultipleObjects(count: u32, handles: *const *mut c_void, wait_all: i32, ms: u32, wake_mask: u32) -> u32;
    fn UpdateLayeredWindow(
        hwnd: *mut c_void,
        hdc_dst: *mut c_void,
        ppt_dst: *const Point,
        psize: *const Size,
        hdc_src: *mut c_void,
        ppt_src: *const Point,
        cr_key: u32,
        pblend: *const BlendFunction,
        dw_flags: u32,
    ) -> i32;
    fn DrawTextW(hdc: *mut c_void, text: *const u16, count: i32, rect: *mut Rect, format: u32) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(
        hdc: *mut c_void,
        pbmi: *const BitmapInfo,
        usage: u32,
        ppv_bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, obj: *mut c_void) -> *mut c_void;
    fn DeleteObject(obj: *mut c_void) -> i32;
    fn CreateFontW(
        height: i32,
        width: i32,
        esc: i32,
        orient: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_prec: u32,
        clip_prec: u32,
        quality: u32,
        pitch_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn GdiFlush() -> i32;
}

unsafe extern "system" fn overlay_wnd_proc(hwnd: *mut c_void, msg: u32, wp: usize, lp: isize) -> isize {
    const WM_MOUSEACTIVATE: u32 = 0x0021;
    const MA_NOACTIVATE: isize = 3;
    if msg == WM_MOUSEACTIVATE {
        return MA_NOACTIVATE;
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

struct DibSurface {
    dc: *mut c_void,
    bmp: *mut c_void,
    old_bmp: *mut c_void,
    bits: *mut u32,
    w: i32,
    h: i32,
}

impl DibSurface {
    unsafe fn new(w: i32, h: i32) -> Option<Self> {
        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        if dc.is_null() {
            return None;
        }
        let bmi = BitmapInfo {
            header: BitmapInfoHeader {
                bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                bi_width: w,
                bi_height: -h, // top-down DIB
                bi_planes: 1,
                bi_bit_count: 32,
                bi_compression: 0, // BI_RGB
                bi_size_image: 0,
                bi_x_pels_per_meter: 0,
                bi_y_pels_per_meter: 0,
                bi_clr_used: 0,
                bi_clr_important: 0,
            },
            colors: [0],
        };
        let mut raw_bits: *mut c_void = std::ptr::null_mut();
        let bmp = unsafe { CreateDIBSection(dc, &bmi, 0, &mut raw_bits, std::ptr::null_mut(), 0) };
        if bmp.is_null() || raw_bits.is_null() {
            if !bmp.is_null() {
                unsafe { DeleteObject(bmp) };
            }
            unsafe { DeleteDC(dc) };
            return None;
        }
        let old_bmp = unsafe { SelectObject(dc, bmp) };
        Some(Self { dc, bmp, old_bmp, bits: raw_bits.cast(), w, h })
    }

    fn pixels_mut(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_bmp);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

#[inline]
fn premul_bgra(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let af = a as u32;
    let rp = (r as u32 * af + 127) / 255;
    let gp = (g as u32 * af + 127) / 255;
    let bp = (b as u32 * af + 127) / 255;
    (af << 24) | (rp << 16) | (gp << 8) | bp
}

#[inline]
fn blend_over(dst: u32, r: u8, g: u8, b: u8, a: u8) -> u32 {
    if a == 0 {
        return dst;
    }
    if a == 255 {
        return premul_bgra(r, g, b, 255);
    }
    let sa = a as u32;
    let inv = 255 - sa;
    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let sr = (r as u32 * sa + 127) / 255;
    let sg = (g as u32 * sa + 127) / 255;
    let sb = (b as u32 * sa + 127) / 255;
    let oa = sa + (da * inv + 127) / 255;
    let or = sr + (dr * inv + 127) / 255;
    let og = sg + (dg * inv + 127) / 255;
    let ob = sb + (db * inv + 127) / 255;
    (oa.min(255) << 24) | (or.min(255) << 16) | (og.min(255) << 8) | ob.min(255)
}

fn paint_pill_bg(buf: &mut [u32], w: i32, h: i32, view: &OverlayView, anim_phase: f32) {
    buf.fill(0);
    let radius = 10.0f32;
    let border_rgb: (u8, u8, u8) = if view.is_error { (0x9C, 0x32, 0x3E) } else { (0x2A, 0x36, 0x47) };
    let accent_rgb: (u8, u8, u8) = if view.is_error { (0xE0, 0x4F, 0x5F) } else { (0xE8, 0xA3, 0x28) };
    let surface_px = premul_bgra(0x0D, 0x12, 0x19, 236);
    let border_px = premul_bgra(border_rgb.0, border_rgb.1, border_rgb.2, 245);

    // Rounded pill surface + 1 px border
    for y in 0..h {
        let fy = y as f32 + 0.5;
        for x in 0..w {
            let fx = x as f32 + 0.5;
            let cx = fx.clamp(radius, w as f32 - radius);
            let cy = fy.clamp(radius, h as f32 - radius);
            let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            if dist <= radius {
                let px = if dist >= radius - 1.2 { border_px } else { surface_px };
                buf[(y * w + x) as usize] = px;
            }
        }
    }

    // Pulsing indicator dot on the left
    let dot_cx = 20.0f32;
    let dot_cy = 23.0f32;
    let pulse = 0.65 + 0.35 * (anim_phase * std::f32::consts::TAU).sin().abs();
    let dot_a = (pulse * 255.0) as u8;
    for y in 15..31 {
        for x in 12..28 {
            let d = ((x as f32 + 0.5 - dot_cx).powi(2) + (y as f32 + 0.5 - dot_cy).powi(2)).sqrt();
            if d <= 5.2 {
                let cov = ((5.2 - d).clamp(0.0, 1.0) * dot_a as f32) as u8;
                let idx = (y * w + x) as usize;
                buf[idx] = blend_over(buf[idx], accent_rgb.0, accent_rgb.1, accent_rgb.2, cov);
            }
        }
    }

    // Bottom progress track + filled bar + smooth sliding highlight
    let bar_x0 = 14;
    let bar_x1 = w - 14;
    let bar_w = (bar_x1 - bar_x0).max(1);
    let bar_y0 = h - 8;
    let bar_y1 = h - 4;
    let fill_x1 = bar_x0 + ((bar_w as f32) * view.progress.clamp(0.05, 1.0)) as i32;
    let shimmer_x = bar_x0 + ((bar_w as f32) * (anim_phase % 1.0)) as i32;
    for y in bar_y0..bar_y1 {
        for x in bar_x0..bar_x1 {
            let idx = (y * w + x) as usize;
            if x < fill_x1 {
                let near_shimmer = !view.is_error && (x - shimmer_x).abs() < 18;
                let (r, g, b) = if near_shimmer { (0xFF, 0xCC, 0x66) } else { accent_rgb };
                buf[idx] = blend_over(buf[idx], r, g, b, 235);
            } else {
                buf[idx] = blend_over(buf[idx], 0x22, 0x2C, 0x3A, 200);
            }
        }
    }
}

unsafe fn composite_gdi_text(
    surface: &mut DibSurface,
    scratch: &mut DibSurface,
    font: *mut c_void,
    text: &str,
    mut rect: Rect,
    flags: u32,
    rgb: (u8, u8, u8),
) {
    if text.is_empty() || font.is_null() {
        return;
    }
    scratch.pixels_mut().fill(0);
    let old_font = unsafe { SelectObject(scratch.dc, font) };
    unsafe {
        SetBkMode(scratch.dc, 1); // TRANSPARENT
        SetTextColor(scratch.dc, 0x00FF_FFFF);
    }
    let wtext = wide(text);
    unsafe {
        DrawTextW(scratch.dc, wtext.as_ptr(), (wtext.len().saturating_sub(1)) as i32, &mut rect, flags);
        SelectObject(scratch.dc, old_font);
        GdiFlush();
    }
    let w = surface.w;
    let h = surface.h;
    let x0 = rect.left.clamp(0, w);
    let x1 = rect.right.clamp(0, w);
    let y0 = rect.top.clamp(0, h);
    let y1 = rect.bottom.clamp(0, h);
    let src = scratch.pixels_mut();
    let dst = surface.pixels_mut();
    for y in y0..y1 {
        let row = (y * w) as usize;
        for x in x0..x1 {
            let idx = row + x as usize;
            let px = src[idx];
            let r = ((px >> 16) & 0xFF) as u8;
            let g = ((px >> 8) & 0xFF) as u8;
            let b = (px & 0xFF) as u8;
            let alpha = r.max(g).max(b);
            if alpha > 0 {
                dst[idx] = blend_over(dst[idx], rgb.0, rgb.1, rgb.2, alpha);
            }
        }
    }
}

const DT_RIGHT: u32 = 0x0002;
const DT_VCENTER: u32 = 0x0004;
const DT_SINGLELINE: u32 = 0x0020;
/// Prevents Win32 `DrawTextW` from treating `&` as an accelerator mnemonic underline (`_`).
pub(crate) const DT_NOPREFIX: u32 = 0x0800;
const DT_END_ELLIPSIS: u32 = 0x8000;
pub(crate) const OVERLAY_TEXT_FLAGS: u32 = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX;
pub(crate) const OVERLAY_ELAPSED_FLAGS: u32 = DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_NOPREFIX;

fn overlay_thread_main(stop_event: *mut c_void) {
    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_LAYERED: u32 = 0x0008_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const SW_HIDE: i32 = 0;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const HWND_TOPMOST: *mut c_void = -1isize as *mut c_void;
    const ULW_ALPHA: u32 = 0x0000_0002;
    const AC_SRC_OVER: u8 = 0;
    const AC_SRC_ALPHA: u8 = 1;
    const QS_ALLINPUT: u32 = 0x04FF;
    const WAIT_OBJECT_0: u32 = 0;
    const PM_REMOVE: u32 = 0x0001;

    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let class_str = format!("ArkJoinOverlayV1_{}", crate::host::payload_version());
    let class_w = wide(&class_str);
    let title_w = wide("JonsPatch Join Progress");
    let wc = WndClassExW {
        cb_size: std::mem::size_of::<WndClassExW>() as u32,
        style: 0,
        lpfn_wnd_proc: overlay_wnd_proc,
        cb_cls_extra: 0,
        cb_wnd_extra: 0,
        h_instance: hinst,
        h_icon: std::ptr::null_mut(),
        h_cursor: std::ptr::null_mut(),
        hbr_background: std::ptr::null_mut(),
        lpsz_menu_name: std::ptr::null(),
        lpsz_class_name: class_w.as_ptr(),
        h_icon_sm: std::ptr::null_mut(),
    };
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        return;
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class_w.as_ptr(),
            title_w.as_ptr(),
            WS_POPUP,
            0,
            0,
            PILL_W,
            PILL_H,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        unsafe { UnregisterClassW(class_w.as_ptr(), hinst) };
        return;
    }

    let Some(mut surface) = (unsafe { DibSurface::new(PILL_W, PILL_H) }) else {
        unsafe {
            DestroyWindow(hwnd);
            UnregisterClassW(class_w.as_ptr(), hinst);
        }
        return;
    };
    let Some(mut scratch) = (unsafe { DibSurface::new(PILL_W, PILL_H) }) else {
        unsafe {
            DestroyWindow(hwnd);
            UnregisterClassW(class_w.as_ptr(), hinst);
        }
        return;
    };

    let face = wide("Segoe UI");
    let font_title = unsafe { CreateFontW(-15, 0, 0, 0, 600, 0, 0, 0, 0, 0, 0, 4, 0, face.as_ptr()) };
    let font_detail = unsafe { CreateFontW(-12, 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 4, 0, face.as_ptr()) };

    let mut visible = false;
    let mut tick_idx: u64 = 0;

    loop {
        let handles = [stop_event];
        let wait = unsafe { MsgWaitForMultipleObjects(1, handles.as_ptr(), 0, 80, QS_ALLINPUT) };
        if wait == WAIT_OBJECT_0 || crate::host::is_deactivated() {
            break;
        }
        // Drain any Win32 window messages without blocking.
        let mut msg: Msg = unsafe { std::mem::zeroed() };
        while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if crate::host::is_deactivated() {
            break;
        }

        // Poll loader update state passively in case an update is running mid-join.
        let upd = crate::host::poll_update();
        if matches!(upd, crate::host::UPDATE_CHECKING | crate::host::UPDATE_SWAPPING) {
            on_updating_patch();
        }

        let now = crate::diag::elapsed_ms();
        let fstats = crate::loadfix::file_index_stats();
        let view = machine()
            .lock()
            .ok()
            .and_then(|mut m| m.render_view(now, fstats.assets_opened, fstats.prewarm_completed))
            .filter(|_| !crate::tiny_overlay::owns_join_strip()); // Tiny draws its own top strip
        let ark_rect = crate::focusfix::ark_focused_window_rect();

        match (view, ark_rect) {
            (Some(v), Some([left, top, right, _bottom])) => {
                tick_idx = tick_idx.wrapping_add(1);
                let anim = (tick_idx as f32) * 0.04;
                paint_pill_bg(surface.pixels_mut(), PILL_W, PILL_H, &v, anim);
                let title_rgb = if v.is_error { (0xFF, 0xB8, 0xBE) } else { (0xE8, 0xEE, 0xF5) };
                unsafe {
                    composite_gdi_text(
                        &mut surface,
                        &mut scratch,
                        font_title,
                        &v.title,
                        Rect { left: 34, top: 10, right: PILL_W - 64, bottom: 32 },
                        OVERLAY_TEXT_FLAGS,
                        title_rgb,
                    );
                    composite_gdi_text(
                        &mut surface,
                        &mut scratch,
                        font_detail,
                        &v.elapsed_text,
                        Rect { left: PILL_W - 60, top: 10, right: PILL_W - 14, bottom: 32 },
                        OVERLAY_ELAPSED_FLAGS,
                        (0xE8, 0xA3, 0x28),
                    );
                    composite_gdi_text(
                        &mut surface,
                        &mut scratch,
                        font_detail,
                        &v.detail,
                        Rect { left: 34, top: 31, right: PILL_W - 14, bottom: 48 },
                        OVERLAY_TEXT_FLAGS,
                        (0x9A, 0xA9, 0xBC),
                    );
                }

                let ark_w = (right - left).max(PILL_W);
                let dst_x = left + (ark_w - PILL_W) / 2;
                let dst_y = top + 28;
                let pt_dst = Point { x: dst_x, y: dst_y };
                let pt_src = Point { x: 0, y: 0 };
                let sz = Size { cx: PILL_W, cy: PILL_H };
                let blend = BlendFunction {
                    blend_op: AC_SRC_OVER,
                    blend_flags: 0,
                    source_constant_alpha: 255,
                    alpha_format: AC_SRC_ALPHA,
                };
                unsafe {
                    UpdateLayeredWindow(
                        hwnd,
                        std::ptr::null_mut(),
                        &pt_dst,
                        &sz,
                        surface.dc,
                        &pt_src,
                        0,
                        &blend,
                        ULW_ALPHA,
                    );
                    SetWindowPos(hwnd, HWND_TOPMOST, dst_x, dst_y, PILL_W, PILL_H, SWP_NOACTIVATE | SWP_NOSIZE);
                    if !visible {
                        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        visible = true;
                    }
                }
            }
            _ => {
                if visible {
                    unsafe { ShowWindow(hwnd, SW_HIDE) };
                    visible = false;
                }
            }
        }
    }

    unsafe {
        if !font_title.is_null() {
            DeleteObject(font_title);
        }
        if !font_detail.is_null() {
            DeleteObject(font_detail);
        }
        DestroyWindow(hwnd);
        UnregisterClassW(class_w.as_ptr(), hinst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_phase_machine_walks_all_8_phases_and_auto_hides_after_in_body() {
        let mut m = JoinPhaseMachine::default();
        assert!(m.render_view(0, 0, 0).is_none());

        // Phase 1: Querying server
        m.on_querying_server("77.216.152.253:7777?Password=secret", 1_000);
        let v1 = m.render_view(1_500, 0, 0).unwrap();
        assert_eq!(v1.phase_num, 1);
        assert_eq!(v1.title, "Querying server...");
        assert_eq!(v1.detail, "77.216.152.253:7777");

        // Phase 2: Updating JonsPatch
        m.on_updating_patch(2_000);
        let v2 = m.render_view(2_500, 0, 0).unwrap();
        assert_eq!(v2.phase_num, 2);
        assert_eq!(v2.title, "Updating JonsPatch...");

        // Phase 3: Downloading mods
        m.on_downloading_mods(2, 5, 148, 3_000);
        let v3 = m.render_view(4_000, 0, 0).unwrap();
        assert_eq!(v3.phase_num, 3);
        assert_eq!(v3.title, "Downloading mods (2/5, 148 MB)...");

        // Phase 4: Connecting
        m.on_connecting("77.216.152.253:7777", 5_000);
        let v4 = m.render_view(5_500, 0, 0).unwrap();
        assert_eq!(v4.phase_num, 4);
        assert_eq!(v4.title, "Connecting to server...");

        // Phase 5: Signing Steam auth ticket
        m.on_signing_steam_ticket(6_000);
        let v5 = m.render_view(6_200, 0, 0).unwrap();
        assert_eq!(v5.phase_num, 5);
        assert_eq!(v5.title, "Signing Steam auth ticket...");

        // Phase 6: Loading mods & game data (live asset counter)
        m.on_loading_mods(4, 100, 7_000);
        let v6 = m.render_view(12_000, 350, 120).unwrap();
        assert_eq!(v6.phase_num, 6);
        assert_eq!(v6.title, "Loading mods & game data...");
        assert!(v6.detail.contains("250 files opened"));
        assert!(v6.detail.contains("120 warmed"));
        assert_eq!(v6.elapsed_text, "00:11");

        // Phase 7: Loading map
        m.on_loading_map("/Game/Maps/TheIslandSubMaps/TheIsland?listen", 350, 15_000);
        let v7 = m.render_view(20_000, 480, 120).unwrap();
        assert_eq!(v7.phase_num, 7);
        assert_eq!(v7.title, "Loading map (TheIsland)...");
        assert!(v7.detail.contains("130 assets opened"));

        // Phase 8: Spawning
        m.on_spawning("TheIsland", 25_000);
        let v8 = m.render_view(26_000, 480, 120).unwrap();
        assert_eq!(v8.phase_num, 8);
        assert_eq!(v8.title, "Spawning into TheIsland...");

        // Player enters body -> milestones recorded, stays visible for 2 s, then hides!
        m.on_game_context("TheIsland", false, true, 27_000);
        assert!(m.render_view(28_999, 480, 120).is_some());
        assert!(m.render_view(29_000, 480, 120).is_none());

        let ms = m.last_milestones().unwrap().clone();
        assert_eq!(ms.map, "TheIsland");
        assert_eq!(ms.query_ms, 1_000);
        assert_eq!(ms.update_ms, 1_000);
        assert_eq!(ms.modsync_ms, 2_000);
        assert_eq!(ms.connect_ms, 1_000);
        assert_eq!(ms.steam_ticket_ms, 1_000);
        assert_eq!(ms.load_mods_ms, 8_000);
        assert_eq!(ms.load_map_ms, 10_000);
        assert_eq!(ms.spawn_ms, 2_000);
        assert_eq!(ms.total_ms, 26_000);
        assert!(!ms.failed);

        let trs = m.drain_transitions();
        let stages: Vec<&str> = trs.iter().map(|t| t.stage).collect();
        assert_eq!(
            stages,
            ["querying", "updating_patch", "downloading_mods", "connecting", "steam_ticket", "loading_mods", "loading_map", "spawning", "in_world"]
        );
        let done = trs.last().unwrap();
        assert_eq!((done.prev_stage, done.prev_ms, done.elapsed_ms), (Some("spawning"), 2_000, 26_000));
        assert_eq!(done.milestones.as_ref(), Some(&ms));
    }

    #[test]
    fn join_phase_machine_shows_failure_for_5s_and_hides_on_menu_return_after_3s() {
        let mut m = JoinPhaseMachine::default();
        m.on_connecting("1.2.3.4:7777", 10_000);
        m.on_failed("ConnectionTimeout: Timed out waiting for server", 15_000);
        let vf = m.render_view(19_999, 0, 0).unwrap();
        assert!(vf.is_error);
        assert!(vf.title.starts_with("Join failed: ConnectionTimeout"));
        assert!(m.render_view(20_000, 0, 0).is_none());
        assert!(m.last_milestones().unwrap().failed);

        // Return to MainMenu after loading without in_body -> auto-hides after 3 s
        m.on_loading_map("Ragnarok", 0, 30_000);
        m.on_game_context("MainMenu", false, false, 35_000);
        assert!(m.render_view(37_999, 0, 0).is_some());
        assert!(m.render_view(38_000, 0, 0).is_none());
    }

    #[test]
    fn pending_info_failure_snapshot_and_rate_tracker_preserve_context() {
        let mut m = JoinPhaseMachine::default();
        m.on_downloading_mods(3, 8, 210, 1_000);
        m.on_connecting("1.2.3.4:7777", 11_000);
        m.on_loading_map("TheIsland", 0, 15_000);
        let p = m.pending_info(25_000).unwrap();
        assert_eq!((p.stage, p.map.as_str(), p.elapsed_ms, p.stage_ms), ("loading_map", "TheIsland", 24_000, 10_000));
        assert_eq!((p.mods_state.as_str(), p.mods_ready, p.mods_total, p.mods_mb), ("8/8 ready", 8, 8, 210));

        let f = m.fail_and_snapshot("ConnectionLost: connection to the host has been lost", 35_000, false);
        assert_eq!((f.stage, f.map.as_str(), f.elapsed_ms, f.stage_ms), ("loading_map", "TheIsland", 34_000, 20_000));
        assert_eq!(f.mods_state, "8/8 ready");
        assert!(f.milestones.as_ref().is_some_and(|ms| ms.failed && ms.total_ms == 34_000 && ms.load_map_ms == 20_000));
        assert!(m.pending_info(36_000).is_none());

        let mut rt = StreamRateTracker::default();
        assert_eq!(rt.sample(1_000, 1_000_000), 0);
        assert_eq!(rt.sample(3_000, 5_000_000), 2_000_000); // 4 MB / 2 s
        // Sub-500 ms sample right at failure preserves the last measured rate.
        assert_eq!(rt.sample(3_050, 5_000_000), 2_000_000);
    }

    #[test]
    fn overlay_text_flags_include_dt_noprefix_for_ampersands() {
        assert_eq!(DT_NOPREFIX, 0x0800);
        assert_ne!(OVERLAY_TEXT_FLAGS & DT_NOPREFIX, 0);
        assert_ne!(OVERLAY_ELAPSED_FLAGS & DT_NOPREFIX, 0);
    }
}

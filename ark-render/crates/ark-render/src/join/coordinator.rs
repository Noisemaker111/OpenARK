//! Single owner of join state in the payload (`JoinCoordinator`).
//!
//! Pure, deterministic state machine with zero global state and zero OS calls so every
//! transition, dual-unit ETA calculation, cold baseline, warm disk fallback, stuck edge,
//! and terminal failure can be unit-tested cleanly.

use std::collections::VecDeque;

use ark_contracts::join::{
    FailureKind, InstallMode, JOIN_STATE_SCHEMA, JoinFailure, JoinOwner, JoinRequest, JoinSnapshot, JoinSource,
    JoinStage, ModItemPhase, ModItemProgress, ModSyncSummary, ModTransferSource, ProgressMetric, StageSubstate,
    StageTiming, StreamTotals, canonical_map_key, clean_map_name, cold_baseline, compute_progress,
};

use super::stuck::{QuietSample, StuckTracker};
use crate::join_overlay::JoinPhaseMilestones;
use crate::tiny_overlay::{Counters, FADE_MS, HOLD_MS, StageSizes, map_key_of_umap, short_asset_path};

/// How long a failure banner stays visible before fading out in-game (ms).
pub const FAILURE_HOLD_MS: u64 = 5_000;
/// Returning to MainMenu while not loading after entering a post-connect stage hides after this grace.
pub const MENU_GRACE_MS: u64 = 10_000;
/// A game-thread world poll this recent means the live 3D world is on screen.
pub const WORLD_FRESH_MS: u64 = 1_500;
/// Trailing rate window for load bytes/assets (5 s per design section 1).
const LOAD_RATE_WINDOW_MS: u64 = 5_000;
/// Trailing rate window for boot/mod download bytes (3 s per design section 1).
const FAST_RATE_WINDOW_MS: u64 = 3_000;

/// Trailing-window monotonic counter rate meter (bytes/s or items/s).
#[derive(Clone, Debug)]
pub struct RateMeter {
    window_ms: u64,
    samples: VecDeque<(u64, u64)>,
}

impl RateMeter {
    pub fn new(window_ms: u64) -> Self {
        Self { window_ms, samples: VecDeque::new() }
    }

    pub fn push(&mut self, now_ms: u64, value: u64) {
        if self.samples.back().is_some_and(|&(t, _)| t >= now_ms) {
            if let Some(last) = self.samples.back_mut() {
                last.1 = value;
            }
        } else {
            self.samples.push_back((now_ms, value));
        }
        while self.samples.len() > 2 && self.samples.front().is_some_and(|&(t, _)| now_ms.saturating_sub(t) > self.window_ms) {
            self.samples.pop_front();
        }
    }

    pub fn per_sec(&self) -> f64 {
        match (self.samples.front(), self.samples.back()) {
            (Some(&(t0, v0)), Some(&(t1, v1))) if t1 > t0 => v1.saturating_sub(v0) as f64 * 1000.0 / (t1 - t0) as f64,
            _ => 0.0,
        }
    }
}

/// Live telemetry sample polled off-thread by the 1 Hz publisher.
#[derive(Clone, Debug, Default)]
pub struct TelemetrySample {
    pub counters: Counters,
    pub os_read_bytes: u64,
    pub assets_opened: u64,
    pub ram_mb: u64,
    pub gt_quiet_ms: u64,
    pub last_path: Option<String>,
    pub last_umap: Option<(u64, String)>,
    pub mod_dl: Option<crate::modsync::DownloadProgress>,
    pub mod_summary: Option<ModSyncSummary>,
    pub missing_mod_id: Option<u64>,
    pub spawn_context: Option<String>,
    pub top_frames: Vec<String>,
    pub handover_timeout_secs: Option<u64>,
}

/// Overlay-specific metadata accompanying `JoinSnapshot` for rendering & fade timing.
#[derive(Clone, Debug)]
pub struct OverlayState {
    pub snap: JoinSnapshot,
    pub alpha: f32,
    pub compact: bool,
    pub boot_just_finished: bool,
    pub boot_elapsed_s: u64,
    pub boot_bytes: u64,
}

/// Pure coordinator owning the single [`JoinSnapshot`].
pub struct JoinCoordinator {
    pid: u32,
    payload_version: u64,
    install_mode: InstallMode,
    join_counter: u64,
    snap: JoinSnapshot,
    sizes: StageSizes,
    sizes_dirty: bool,
    /// Monotonic `diag::elapsed_ms()` timestamps for durations and overlay fades.
    join_started_ms: u64,
    stage_started_ms: u64,
    /// Counters at the start of the whole join and at the start of the current stage.
    join_base: Counters,
    stage_base: Counters,
    last_counters: Counters,
    join_assets_base: u64,
    stage_assets_base: u64,
    last_assets: u64,
    last_os_read: u64,
    umap_seq: u64,
    /// Active stage's `stage-sizes.json` key (fixed when the stage starts).
    stage_size_key: Option<String>,
    /// Loaded mod count / IDs for `LoadGameData` sizing and titles.
    loaded_mod_count: u32,
    loaded_mod_ids: Vec<u64>,
    /// The core game data was already in memory when this load began.
    core_loaded: bool,
    /// Rate meters.
    read_rate: RateMeter,
    net_rate: RateMeter,
    asset_rate: RateMeter,
    mod_rate: RateMeter,
    /// Stuck detector.
    stuck: StuckTracker,
    /// World liveness from 500 ms game-thread polls.
    world_tick_ms: Option<u64>,
    /// In-game overlay fade schedule (does NOT alter `snap.stage` on disk!).
    overlay_hide_after_ms: Option<u64>,
    /// Tiny boot completion slim confirmation (`"Main menu ready"`).
    boot_done_at_ms: Option<u64>,
    boot_done_elapsed_s: u64,
    boot_done_bytes: u64,
    /// Pending edge snapshots to emit as `join_stage` + flush to disk immediately.
    pending_edges: Vec<JoinSnapshot>,
    /// Cached legacy milestones for `timeline.rs` / `diag/report.rs` until Stage 115.5.
    last_completed_milestones: Option<JoinPhaseMilestones>,
}

impl JoinCoordinator {
    pub fn new(
        install_mode: InstallMode,
        pid: u32,
        payload_version: u64,
        now_ms: u64,
        now_unix_ms: u64,
        sizes: StageSizes,
    ) -> Self {
        let initial_stage = if install_mode == InstallMode::Tiny { JoinStage::BootGame } else { JoinStage::Idle };
        let mut this = Self {
            pid,
            payload_version,
            install_mode,
            join_counter: 0,
            snap: JoinSnapshot {
                schema: JOIN_STATE_SCHEMA,
                join_id: String::new(),
                seq: 0,
                owner: JoinOwner::Payload,
                source: JoinSource::LocalLaunch,
                install_mode,
                pid: Some(pid),
                payload_version: Some(payload_version),
                stage: JoinStage::Idle,
                started_unix_ms: now_unix_ms,
                stage_started_unix_ms: now_unix_ms,
                updated_unix_ms: now_unix_ms,
                ..Default::default()
            },
            sizes,
            sizes_dirty: false,
            join_started_ms: now_ms,
            stage_started_ms: now_ms,
            join_base: Counters::default(),
            stage_base: Counters::default(),
            last_counters: Counters::default(),
            join_assets_base: 0,
            stage_assets_base: 0,
            last_assets: 0,
            last_os_read: 0,
            umap_seq: 0,
            stage_size_key: None,
            loaded_mod_count: 0,
            loaded_mod_ids: Vec::new(),
            core_loaded: false,
            read_rate: RateMeter::new(LOAD_RATE_WINDOW_MS),
            net_rate: RateMeter::new(LOAD_RATE_WINDOW_MS),
            asset_rate: RateMeter::new(LOAD_RATE_WINDOW_MS),
            mod_rate: RateMeter::new(FAST_RATE_WINDOW_MS),
            stuck: StuckTracker::default(),
            world_tick_ms: None,
            overlay_hide_after_ms: None,
            boot_done_at_ms: None,
            boot_done_elapsed_s: 0,
            boot_done_bytes: 0,
            pending_edges: Vec::new(),
            last_completed_milestones: None,
        };
        if initial_stage == JoinStage::BootGame {
            this.snap.join_id = this.next_join_id(now_unix_ms);
            this.enter_stage(JoinStage::BootGame, StageSubstate::None, now_ms, now_unix_ms, false);
        }
        this
    }

    /// Adopts an existing `openark-join-state.json` across a hot-swap or App -> Payload handoff
    /// when it belongs to this process (or an active App `LaunchGame`), preserving `join_id`,
    /// `started_unix_ms`, `seq`, and `completed_stages`.
    pub fn adopt_persisted(&mut self, prev: JoinSnapshot, now_ms: u64, now_unix_ms: u64) -> bool {
        let same_pid = prev.pid == Some(self.pid);
        let app_handoff = prev.owner == JoinOwner::App && prev.stage == JoinStage::LaunchGame && (same_pid || prev.pid.is_none());
        if !(same_pid && prev.stage.is_active()) && !app_handoff {
            return false;
        }
        self.snap.join_id = if prev.join_id.is_empty() { self.next_join_id(now_unix_ms) } else { prev.join_id };
        self.snap.seq = prev.seq.saturating_add(1);
        self.snap.owner = JoinOwner::Payload;
        self.snap.source = prev.source;
        self.snap.pid = Some(self.pid);
        self.snap.payload_version = Some(self.payload_version);
        self.snap.target_label = prev.target_label;
        self.snap.target_address = prev.target_address;
        self.snap.map = prev.map;
        self.snap.started_unix_ms = if prev.started_unix_ms > 0 { prev.started_unix_ms } else { now_unix_ms };
        self.snap.completed_stages = prev.completed_stages;
        self.snap.mods = prev.mods;
        self.snap.failure = None;
        self.snap.stuck = None;
        self.snap.updated_unix_ms = now_unix_ms;
        self.snap.elapsed_ms = now_unix_ms.saturating_sub(self.snap.started_unix_ms);
        self.join_started_ms = now_ms.saturating_sub(self.snap.elapsed_ms);

        let next_stage = if prev.stage == JoinStage::LaunchGame {
            if self.install_mode == InstallMode::Tiny { JoinStage::BootGame } else { JoinStage::QueryServer }
        } else {
            prev.stage
        };
        let next_sub = if prev.stage == JoinStage::LaunchGame { StageSubstate::None } else { prev.substate };
        // Clear any initial `BootGame` from `new()` so `enter_stage` does not push a bogus 0 ms stage.
        self.snap.stage = JoinStage::Idle;
        self.enter_stage(next_stage, next_sub, now_ms, now_unix_ms, false);
        true
    }

    fn next_join_id(&mut self, now_unix_ms: u64) -> String {
        self.join_counter = self.join_counter.saturating_add(1);
        format!("j-{}-{}-{}", self.pid, now_unix_ms, self.join_counter)
    }

    pub fn snapshot(&self) -> &JoinSnapshot {
        &self.snap
    }

    pub fn stage(&self) -> JoinStage {
        self.snap.stage
    }

    pub fn is_active(&self) -> bool {
        self.snap.stage.is_active()
    }

    pub fn has_pending_edges(&self) -> bool {
        !self.pending_edges.is_empty()
    }

    pub fn drain_edges(&mut self) -> Vec<JoinSnapshot> {
        std::mem::take(&mut self.pending_edges)
    }

    pub fn take_dirty_sizes(&mut self) -> Option<StageSizes> {
        std::mem::take(&mut self.sizes_dirty).then(|| self.sizes.clone())
    }

    pub fn last_milestones(&self) -> Option<JoinPhaseMilestones> {
        self.last_completed_milestones.clone()
    }

    pub fn world_on_screen(&self, now_ms: u64) -> bool {
        self.world_tick_ms.is_some_and(|t| now_ms.saturating_sub(t) <= WORLD_FRESH_MS)
    }

    /// Starts a brand-new join attempt (fresh `join_id`, clears any old failure/stuck/timings).
    fn begin_new_join(
        &mut self,
        source: JoinSource,
        target: &str,
        expected_map: Option<&str>,
        now_ms: u64,
        now_unix_ms: u64,
    ) {
        let (addr, label) = clean_target(target);
        self.snap.join_id = self.next_join_id(now_unix_ms);
        self.snap.owner = JoinOwner::Payload;
        self.snap.source = source;
        self.snap.pid = Some(self.pid);
        self.snap.payload_version = Some(self.payload_version);
        if !label.is_empty() {
            self.snap.target_label = label;
            self.snap.target_address = Some(addr);
        }
        self.snap.map = expected_map.map(clean_map_name).filter(|m| !m.is_empty());
        self.snap.started_unix_ms = now_unix_ms;
        self.snap.elapsed_ms = 0;
        self.snap.mods = None;
        self.snap.stuck = None;
        self.snap.failure = None;
        self.snap.completed_stages.clear();
        self.join_started_ms = now_ms;
        self.join_base = self.last_counters;
        self.join_assets_base = self.last_assets;
        self.loaded_mod_count = 0;
        self.loaded_mod_ids.clear();
        self.overlay_hide_after_ms = None;
        self.boot_done_at_ms = None;
    }

    fn stage_delta_counters(&self) -> Counters {
        Counters {
            served: self.last_counters.served.saturating_sub(self.stage_base.served),
            from_origin: self.last_counters.from_origin.saturating_sub(self.stage_base.from_origin),
            network: self.last_counters.network.saturating_sub(self.stage_base.network),
        }
    }

    fn stage_delta_assets(&self) -> u64 {
        self.last_assets.saturating_sub(self.stage_assets_base)
    }

    fn finalize_current_stage(&mut self, now_ms: u64, record_size: bool) {
        if !self.snap.stage.is_active() {
            return;
        }
        let dur_ms = now_ms.saturating_sub(self.stage_started_ms);
        let used = self.stage_delta_counters();
        let assets = self.stage_delta_assets();
        let bytes_served = if self.snap.stage == JoinStage::SyncMods {
            self.snap.progress.bytes_done
        } else {
            used.served
        };
        let bytes_network = if self.snap.stage == JoinStage::SyncMods {
            self.snap.progress.bytes_from_network
        } else {
            used.from_origin.min(used.served)
        };
        self.snap.completed_stages.push(StageTiming {
            stage: self.snap.stage,
            duration_ms: dur_ms,
            bytes_served,
            bytes_network,
            assets_opened: assets,
        });
        if record_size {
            if let Some(key) = self.stage_size_key.take() {
                if self.snap.stage == JoinStage::SyncMods {
                    if bytes_served >= crate::tiny_overlay::sizes::MIN_EXPECTED_BYTES {
                        self.sizes.record_with_assets(&key, bytes_served, 0, dur_ms);
                        self.sizes_dirty = true;
                    }
                } else if bytes_served > 0 || assets > 0 {
                    self.sizes.record_with_assets(&key, bytes_served, assets, dur_ms);
                    self.sizes_dirty = true;
                }
            }
        } else {
            self.stage_size_key = None;
        }
    }

    fn compute_stage_key(&self, stage: JoinStage) -> Option<String> {
        match stage {
            JoinStage::BootGame => Some("boot".to_string()),
            JoinStage::LoadGameData => Some(gamedata_size_key(&self.loaded_mod_ids, self.loaded_mod_count, self.core_loaded)),
            JoinStage::LoadMap => self
                .snap
                .map
                .as_deref()
                .and_then(|m| {
                    canonical_map_key(m)
                        .map(str::to_string)
                        .or_else(|| {
                            let c = clean_map_name(m).to_ascii_lowercase();
                            (!c.is_empty()).then_some(c)
                        })
                })
                .map(|k| format!("map:{k}")),
            JoinStage::SyncMods => (!self.snap.target_label.is_empty()).then(|| format!("moddl:{}", self.snap.target_label)),
            _ => None,
        }
    }

    fn resolve_expected(&self, stage: JoinStage, key: Option<&str>) -> (Option<u64>, Option<u64>, bool) {
        if let Some(k) = key {
            let exp_bytes = self.sizes.expected(k);
            let exp_assets = self.sizes.expected_assets(k);
            if exp_bytes.is_some() || exp_assets.is_some() {
                return (exp_bytes, exp_assets, false);
            }
        }
        // First cold run: use shipped cold baselines (marked as estimate).
        if let Some((b, a)) = cold_baseline(stage, self.snap.map.as_deref()) {
            let bytes = (self.install_mode == InstallMode::Tiny).then_some(b);
            return (bytes, Some(a), true);
        }
        (None, None, false)
    }

    fn enter_stage(
        &mut self,
        next: JoinStage,
        substate: StageSubstate,
        now_ms: u64,
        now_unix_ms: u64,
        record_prev: bool,
    ) {
        if self.snap.stage.is_active() {
            self.finalize_current_stage(now_ms, record_prev);
        }
        self.snap.stage = next;
        self.snap.substate = substate;
        self.snap.stage_started_unix_ms = now_unix_ms;
        self.snap.updated_unix_ms = now_unix_ms;
        self.snap.elapsed_ms = now_ms.saturating_sub(self.join_started_ms);
        self.snap.stage_elapsed_ms = 0;
        self.snap.stuck = None;
        if next.is_active() {
            self.snap.failure = None;
        }
        self.stage_started_ms = now_ms;
        self.stage_base = self.last_counters;
        self.stage_assets_base = self.last_assets;
        let window = match next {
            JoinStage::BootGame | JoinStage::SyncMods => FAST_RATE_WINDOW_MS,
            _ => LOAD_RATE_WINDOW_MS,
        };
        self.read_rate = RateMeter::new(window);
        self.net_rate = RateMeter::new(window);
        self.asset_rate = RateMeter::new(window);
        self.mod_rate = RateMeter::new(FAST_RATE_WINDOW_MS);

        let key = self.compute_stage_key(next);
        let (bytes_expected, items_expected, expected_is_estimate) = self.resolve_expected(next, key.as_deref());
        self.stage_size_key = key;
        self.snap.progress = ProgressMetric {
            bytes_expected,
            items_expected,
            expected_is_estimate,
            ..Default::default()
        };
        compute_progress(&mut self.snap.progress, next == JoinStage::InWorld);

        let q = QuietSample {
            stream_served: self.last_counters.served,
            os_read_bytes: self.last_os_read,
            assets_opened: self.last_assets,
            ..Default::default()
        };
        self.stuck.reset_for_stage(next, substate, now_ms, &q);
        self.bump_and_record_edge(now_unix_ms);
    }

    fn set_substate(&mut self, substate: StageSubstate, now_ms: u64, now_unix_ms: u64) {
        if self.snap.substate == substate {
            return;
        }
        self.snap.substate = substate;
        self.snap.stuck = None;
        self.stuck.on_substate(substate, now_ms);
        self.bump_and_record_edge(now_unix_ms);
    }

    fn bump_and_record_edge(&mut self, now_unix_ms: u64) {
        self.snap.updated_unix_ms = now_unix_ms;
        self.snap.seq = self.snap.seq.saturating_add(1);
        self.pending_edges.push(self.snap.clone());
    }

    // -----------------------------------------------------------------------
    // Stage transition events from hooks, autojoin, modsync, failures, probe
    // -----------------------------------------------------------------------

    /// Unified join intake: adopts a typed [`JoinRequest`] from `openark-join-request.json`,
    /// the agent pipe, Steam `+connect`, handover reconnect, or a legacy shim.
    ///
    /// Preserves `join_id`, `started_unix_ms`, and `completed_stages` when `req.join_id` matches
    /// the already-adopted snapshot (e.g. `SetupTiny` -> `LaunchGame` -> `BootGame` -> `QueryServer`,
    /// or a missing-mod retry on the same join). Otherwise starts a fresh join adopting `req.join_id`.
    pub fn on_join_request(&mut self, req: &JoinRequest, now_ms: u64, now_unix_ms: u64) {
        let (addr, clean_label) = clean_target(&req.address);
        let label = if !req.server_label.trim().is_empty() {
            req.server_label.trim().to_string()
        } else {
            clean_label
        };
        let expected_map = req
            .expected_map
            .as_deref()
            .map(clean_map_name)
            .filter(|m| !m.is_empty());
        let incoming_id = req.join_id.trim();
        let same_join = !incoming_id.is_empty() && self.snap.join_id == incoming_id;
        let substate = if req.source == JoinSource::HandoverReconnect {
            StageSubstate::HandoverWaitingNewOwner
        } else {
            StageSubstate::None
        };

        if same_join && self.snap.stage == JoinStage::QueryServer {
            if !label.is_empty() {
                self.snap.target_label = label;
            }
            if !addr.is_empty() {
                self.snap.target_address = Some(addr);
            }
            if let Some(m) = expected_map {
                self.snap.map = Some(m);
            }
            self.snap.source = req.source;
            self.overlay_hide_after_ms = None;
            if substate != StageSubstate::None {
                self.set_substate(substate, now_ms, now_unix_ms);
            }
            return;
        }

        if same_join {
            self.snap.owner = JoinOwner::Payload;
            self.snap.source = req.source;
            self.snap.pid = Some(self.pid);
            self.snap.payload_version = Some(self.payload_version);
            if !label.is_empty() {
                self.snap.target_label = label;
            }
            if !addr.is_empty() {
                self.snap.target_address = Some(addr);
            }
            if let Some(m) = expected_map {
                self.snap.map = Some(m);
            }
            if req.started_unix_ms > 0
                && (self.snap.started_unix_ms == 0 || req.started_unix_ms < self.snap.started_unix_ms)
            {
                self.snap.started_unix_ms = req.started_unix_ms;
                self.snap.elapsed_ms = now_unix_ms.saturating_sub(self.snap.started_unix_ms);
                self.join_started_ms = now_ms.saturating_sub(self.snap.elapsed_ms);
            }
            self.snap.stuck = None;
            self.snap.failure = None;
            self.overlay_hide_after_ms = None;
            self.boot_done_at_ms = None;
            let record_prev = self.snap.stage == JoinStage::BootGame;
            self.enter_stage(JoinStage::QueryServer, substate, now_ms, now_unix_ms, record_prev);
        } else {
            let record_boot = self.snap.stage == JoinStage::BootGame;
            if record_boot {
                self.finalize_current_stage(now_ms, true);
            }
            let carried_boot = if record_boot {
                self.snap.completed_stages.clone()
            } else {
                Vec::new()
            };
            self.begin_new_join(req.source, &req.address, expected_map.as_deref(), now_ms, now_unix_ms);
            if !incoming_id.is_empty() {
                self.snap.join_id = incoming_id.to_string();
            }
            if !label.is_empty() {
                self.snap.target_label = label;
            }
            if req.started_unix_ms > 0 {
                self.snap.started_unix_ms = req.started_unix_ms;
                self.snap.elapsed_ms = now_unix_ms.saturating_sub(req.started_unix_ms);
                self.join_started_ms = now_ms.saturating_sub(self.snap.elapsed_ms);
            }
            if !carried_boot.is_empty() {
                self.snap.completed_stages = carried_boot;
            }
            self.snap.stage = JoinStage::Idle;
            self.enter_stage(JoinStage::QueryServer, substate, now_ms, now_unix_ms, false);
        }
    }

    #[cfg(test)]
    pub fn on_querying_server(&mut self, target: &str, source: JoinSource, expected_map: Option<&str>, now_ms: u64, now_unix_ms: u64) {
        if self.snap.stage == JoinStage::QueryServer {
            let (addr, label) = clean_target(target);
            if !label.is_empty() && self.snap.target_label != label {
                self.snap.target_label = label;
                self.snap.target_address = Some(addr);
            }
            self.overlay_hide_after_ms = None;
            return;
        }
        self.begin_new_join(source, target, expected_map, now_ms, now_unix_ms);
        self.enter_stage(JoinStage::QueryServer, StageSubstate::None, now_ms, now_unix_ms, false);
    }

    pub fn on_handover_waiting(&mut self, target: &str, now_ms: u64, now_unix_ms: u64) {
        if self.snap.stage != JoinStage::QueryServer {
            self.begin_new_join(JoinSource::HandoverReconnect, target, None, now_ms, now_unix_ms);
            self.enter_stage(JoinStage::QueryServer, StageSubstate::HandoverWaitingNewOwner, now_ms, now_unix_ms, false);
        } else {
            self.set_substate(StageSubstate::HandoverWaitingNewOwner, now_ms, now_unix_ms);
        }
    }

    pub fn on_updating_payload(&mut self, now_ms: u64, now_unix_ms: u64) {
        if self.snap.stage == JoinStage::UpdatePayload {
            self.overlay_hide_after_ms = None;
            return;
        }
        if !self.snap.stage.is_active() || self.snap.stage == JoinStage::BootGame {
            self.begin_new_join(JoinSource::AppButton, "", None, now_ms, now_unix_ms);
        }
        self.enter_stage(JoinStage::UpdatePayload, StageSubstate::None, now_ms, now_unix_ms, true);
    }

    /// Structured mod progress intake fed directly from `modsync` (Workshop CDN, SteamCMD,
    /// mod cache, or Steam Workshop).
    pub fn on_mod_summary(&mut self, summary: ModSyncSummary, now_ms: u64, now_unix_ms: u64) {
        if summary.total > 0 && summary.ready < summary.total && self.snap.stage != JoinStage::SyncMods {
            if !self.snap.stage.is_active() || self.snap.stage == JoinStage::BootGame {
                self.begin_new_join(JoinSource::AppButton, "", None, now_ms, now_unix_ms);
            }
            self.enter_stage(JoinStage::SyncMods, StageSubstate::None, now_ms, now_unix_ms, true);
        }
        let sum_done: u64 = summary.items.iter().map(|i| i.bytes_done).sum();
        let all_totals_known = !summary.items.is_empty() && summary.items.iter().all(|i| i.bytes_total.is_some());
        if all_totals_known {
            let sum_total: u64 = summary.items.iter().filter_map(|i| i.bytes_total).sum();
            if sum_total > 0 {
                self.snap.progress.bytes_expected = Some(sum_total);
                self.snap.progress.expected_is_estimate = false;
            }
        }
        if sum_done > 0 {
            self.snap.progress.bytes_done = self.snap.progress.bytes_done.max(sum_done);
            self.snap.progress.bytes_from_network = self.snap.progress.bytes_done;
        }
        self.snap.progress.items_done = summary.ready as u64;
        if summary.total > 0 {
            self.snap.progress.items_expected = Some(summary.total as u64);
        }
        let any_unpacking = summary.items.iter().any(|i| i.phase == ModItemPhase::Unpacking);
        if summary.ready < summary.total {
            self.overlay_hide_after_ms = None;
            if summary.source == ModTransferSource::StreamOnDemand {
                self.snap.progress.current_item = Some("Mounting Workshop mods (streaming)".to_string());
            } else if any_unpacking {
                self.snap.progress.current_item = Some("Unpacking mods".to_string());
            } else if self.snap.progress.bytes_done == 0 {
                self.snap.progress.current_item = Some(format!("Starting {}...", summary.source.display_name()));
            } else {
                self.snap.progress.current_item = None;
            }
        } else {
            self.snap.progress.current_item = None;
        }
        self.snap.mods = Some(summary);
    }

    pub fn on_connecting(&mut self, target: &str, source: JoinSource, substate: StageSubstate, now_ms: u64, now_unix_ms: u64) {
        let (addr, label) = clean_target(target);
        let reset = matches!(
            self.snap.stage,
            JoinStage::Idle | JoinStage::BootGame | JoinStage::InWorld | JoinStage::Failed | JoinStage::Crashed | JoinStage::Closed
        );
        if reset {
            self.begin_new_join(source, target, None, now_ms, now_unix_ms);
        } else if !label.is_empty() && !label.contains(' ') {
            self.snap.target_label = label;
            self.snap.target_address = Some(addr);
        }
        if self.snap.stage == JoinStage::ConnectServer {
            if substate != StageSubstate::None {
                self.set_substate(substate, now_ms, now_unix_ms);
            }
            self.overlay_hide_after_ms = None;
            return;
        }
        // If leaving SyncMods, mark all mods ready in the summary.
        if self.snap.stage == JoinStage::SyncMods {
            if let Some(m) = self.snap.mods.as_mut() {
                m.ready = m.total;
                for item in &mut m.items {
                    item.phase = ModItemPhase::Ready;
                }
            }
        }
        self.enter_stage(JoinStage::ConnectServer, substate, now_ms, now_unix_ms, true);
    }

    pub fn on_connect_substate(&mut self, substate: StageSubstate, now_ms: u64, now_unix_ms: u64) {
        if self.snap.stage != JoinStage::ConnectServer {
            if !self.snap.stage.is_active() || self.snap.stage == JoinStage::BootGame {
                self.begin_new_join(JoinSource::InGameBrowser, "", None, now_ms, now_unix_ms);
            }
            self.enter_stage(JoinStage::ConnectServer, substate, now_ms, now_unix_ms, true);
        } else {
            self.set_substate(substate, now_ms, now_unix_ms);
        }
    }

    pub fn on_load_game_data(&mut self, mod_count: usize, mod_ids: &[u64], core_loaded: bool, now_ms: u64, now_unix_ms: u64) {
        if self.snap.stage == JoinStage::LoadGameData {
            if mod_count > 0 {
                self.loaded_mod_count = mod_count as u32;
            }
            if !mod_ids.is_empty() {
                self.loaded_mod_ids = mod_ids.to_vec();
            }
            self.overlay_hide_after_ms = None;
            return;
        }
        if !self.snap.stage.is_active() || self.snap.stage == JoinStage::BootGame {
            self.begin_new_join(JoinSource::LocalLaunch, "", None, now_ms, now_unix_ms);
        }
        if mod_count > 0 {
            self.loaded_mod_count = mod_count as u32;
        }
        if !mod_ids.is_empty() {
            self.loaded_mod_ids = mod_ids.to_vec();
        }
        self.core_loaded = core_loaded;
        if self.loaded_mod_count > 0 {
            let m = self.snap.mods.get_or_insert_with(|| ModSyncSummary {
                ready: self.loaded_mod_count,
                total: self.loaded_mod_count,
                source: ModTransferSource::AlreadyReady,
                items: Vec::new(),
            });
            m.total = m.total.max(self.loaded_mod_count);
            m.ready = m.total;
            for item in &mut m.items {
                item.phase = ModItemPhase::Ready;
            }
        }
        self.enter_stage(JoinStage::LoadGameData, StageSubstate::None, now_ms, now_unix_ms, true);
    }

    pub fn on_load_map(&mut self, map: &str, now_ms: u64, now_unix_ms: u64) {
        let clean = clean_map_name(map);
        if clean.is_empty() || is_menu_map(&clean) {
            return;
        }
        let same_map = self
            .snap
            .map
            .as_deref()
            .is_some_and(|m| map_eq(m, &clean));
        if self.snap.stage == JoinStage::LoadMap && same_map {
            self.overlay_hide_after_ms = None;
            return;
        }
        if !self.snap.stage.is_active() || self.snap.stage == JoinStage::BootGame {
            let record_boot = false; // direct map launch never records boot bytes
            let _ = record_boot;
            self.begin_new_join(JoinSource::LocalLaunch, "", Some(&clean), now_ms, now_unix_ms);
        } else {
            self.snap.map = Some(clean.clone());
        }
        self.enter_stage(JoinStage::LoadMap, StageSubstate::None, now_ms, now_unix_ms, true);
    }

    pub fn on_spawning(&mut self, map: &str, now_ms: u64, now_unix_ms: u64) {
        let clean = clean_map_name(map);
        if !clean.is_empty() && !is_menu_map(&clean) {
            self.snap.map = Some(clean);
        }
        if self.snap.stage == JoinStage::Spawning {
            return;
        }
        if !self.snap.stage.is_active() {
            return;
        }
        self.enter_stage(JoinStage::Spawning, StageSubstate::SpawnWaitingPawn, now_ms, now_unix_ms, true);
    }

    pub fn on_failure(&mut self, mut failure: JoinFailure, now_ms: u64, now_unix_ms: u64) -> JoinSnapshot {
        let prev_stage = if self.snap.stage.is_active() { self.snap.stage } else { JoinStage::Idle };
        if failure.stage == JoinStage::Idle {
            failure.stage = prev_stage;
        }
        let before = self.snap.clone();
        self.finalize_current_stage(now_ms, false);
        self.snap.stage = JoinStage::Failed;
        self.snap.substate = StageSubstate::None;
        self.snap.stuck = None;
        self.snap.failure = Some(failure);
        self.snap.elapsed_ms = now_ms.saturating_sub(self.join_started_ms);
        self.snap.stage_elapsed_ms = 0;
        self.snap.stage_started_unix_ms = now_unix_ms;
        self.snap.progress.fraction = Some(1.0);
        self.snap.progress.eta_secs = None;
        self.overlay_hide_after_ms = Some(now_ms.saturating_add(FAILURE_HOLD_MS + FADE_MS));
        self.last_completed_milestones = Some(self.build_milestones(true));
        self.bump_and_record_edge(now_unix_ms);
        before
    }

    /// Game-thread context change (`bench::probe::poll_diag_context`).
    pub fn on_game_context(
        &mut self,
        map: &str,
        loading: bool,
        has_pawn: bool,
        has_controller: bool,
        spawn_ui_visible: bool,
        now_ms: u64,
        now_unix_ms: u64,
    ) {
        let clean = clean_map_name(map);
        let menu = is_menu_map(&clean);

        if has_pawn && !menu && !clean.is_empty() {
            self.world_tick_ms = Some(now_ms);
            self.snap.map = Some(clean);
            if self.snap.stage.is_active() {
                self.finish_in_world(now_ms, now_unix_ms);
            }
            return;
        }

        // BootGame completes once MainMenu is up and not loading.
        if self.snap.stage == JoinStage::BootGame && menu && !loading && !clean.is_empty() {
            let boot_elapsed = now_ms.saturating_sub(self.stage_started_ms) / 1000;
            let boot_bytes = self.stage_delta_counters().served;
            self.finalize_current_stage(now_ms, true);
            self.snap.stage = JoinStage::Idle;
            self.snap.substate = StageSubstate::None;
            self.snap.stuck = None;
            self.snap.progress.fraction = Some(1.0);
            self.snap.progress.eta_secs = Some(0);
            self.boot_done_at_ms = Some(now_ms);
            self.boot_done_elapsed_s = boot_elapsed;
            self.boot_done_bytes = boot_bytes;
            self.bump_and_record_edge(now_unix_ms);
            return;
        }

        // Non-menu map reached without a pawn: either LoadingMap or Spawning (character creation / waiting pawn).
        if !menu && !clean.is_empty() {
            self.snap.map = Some(clean.clone());
            if !loading {
                if matches!(
                    self.snap.stage,
                    JoinStage::BootGame | JoinStage::ConnectServer | JoinStage::LoadGameData | JoinStage::LoadMap
                ) {
                    let sub = if spawn_ui_visible || has_controller {
                        StageSubstate::SpawnCharacterCreation
                    } else {
                        StageSubstate::SpawnWaitingPawn
                    };
                    self.enter_stage(JoinStage::Spawning, sub, now_ms, now_unix_ms, true);
                } else if self.snap.stage == JoinStage::Spawning {
                    let sub = if spawn_ui_visible || has_controller {
                        StageSubstate::SpawnCharacterCreation
                    } else {
                        StageSubstate::SpawnWaitingPawn
                    };
                    self.set_substate(sub, now_ms, now_unix_ms);
                }
            }
            return;
        }

        // Returned to MainMenu after LoadGameData / LoadMap / Spawning with nothing loading -> cancelled/aborted.
        if menu && !loading && !clean.is_empty() {
            let post_connect = matches!(
                self.snap.stage,
                JoinStage::LoadGameData | JoinStage::LoadMap | JoinStage::Spawning
            );
            if post_connect && now_ms.saturating_sub(self.stage_started_ms) >= MENU_GRACE_MS {
                self.snap.stage = JoinStage::Idle;
                self.snap.substate = StageSubstate::None;
                self.snap.stuck = None;
                self.overlay_hide_after_ms = None;
                self.bump_and_record_edge(now_unix_ms);
            }
        }
    }

    /// Periodic 500 ms game-thread poll (`bench::probe::poll_diag_context`).
    pub fn on_game_poll(
        &mut self,
        map: &str,
        loading: bool,
        has_pawn: bool,
        has_controller: bool,
        spawn_ui_visible: bool,
        now_ms: u64,
        now_unix_ms: u64,
    ) {
        let clean = clean_map_name(map);
        let menu = is_menu_map(&clean);
        if has_pawn && !menu && !clean.is_empty() {
            self.world_tick_ms = Some(now_ms);
            if self.snap.stage.is_active() {
                self.snap.map = Some(clean);
                self.finish_in_world(now_ms, now_unix_ms);
            }
            return;
        }
        if self.snap.stage == JoinStage::Spawning && !menu && !loading {
            if spawn_ui_visible || has_controller {
                self.set_substate(StageSubstate::SpawnCharacterCreation, now_ms, now_unix_ms);
            }
        }
    }

    fn finish_in_world(&mut self, now_ms: u64, now_unix_ms: u64) {
        self.finalize_current_stage(now_ms, true);
        self.snap.stage = JoinStage::InWorld;
        self.snap.substate = StageSubstate::None;
        self.snap.stuck = None;
        self.snap.failure = None;
        self.snap.elapsed_ms = now_ms.saturating_sub(self.join_started_ms);
        self.snap.stage_elapsed_ms = 0;
        self.snap.stage_started_unix_ms = now_unix_ms;
        self.snap.progress.fraction = Some(1.0);
        self.snap.progress.eta_secs = Some(0);
        self.update_totals_from_counters(self.snap.totals.ram_mb, 0);
        self.overlay_hide_after_ms = Some(now_ms.saturating_add(HOLD_MS + FADE_MS));
        self.last_completed_milestones = Some(self.build_milestones(false));
        self.bump_and_record_edge(now_unix_ms);
    }

    /// 1 Hz off-thread publisher tick: updates counters, real byte/asset rates, ETA, and stuck state.
    pub fn sample(&mut self, now_ms: u64, now_unix_ms: u64, s: TelemetrySample) {
        self.last_counters = s.counters;
        self.last_assets = s.assets_opened;
        self.last_os_read = s.os_read_bytes;

        // Detect a direct non-menu `.umap` open through the stream VFS if LoadMap hook didn't fire first.
        if let Some((seq, path)) = &s.last_umap {
            let fresh = *seq != self.umap_seq;
            self.umap_seq = *seq;
            if fresh {
                if let Some(key) = map_key_of_umap(path) {
                    let already = self.snap.stage == JoinStage::LoadMap
                        && self.snap.map.as_deref().is_some_and(|m| map_eq(m, &key));
                    if !already && matches!(self.snap.stage, JoinStage::Idle | JoinStage::BootGame) {
                        self.on_load_map(&key, now_ms, now_unix_ms);
                    }
                }
            }
        }

        // Feed live modsync progress if available and not yet supplied as a full ModSyncSummary.
        if let Some(summary) = s.mod_summary {
            self.on_mod_summary(summary, now_ms, now_unix_ms);
        } else if let Some(dl) = s.mod_dl {
            self.apply_live_mod_dl(dl, now_ms, now_unix_ms);
        }

        self.update_totals_from_counters(s.ram_mb, s.gt_quiet_ms);

        if !self.snap.stage.is_active() {
            self.snap.updated_unix_ms = now_unix_ms;
            return;
        }

        self.snap.updated_unix_ms = now_unix_ms;
        self.snap.elapsed_ms = now_ms.saturating_sub(self.join_started_ms);
        self.snap.stage_elapsed_ms = now_ms.saturating_sub(self.stage_started_ms);

        match self.snap.stage {
            JoinStage::BootGame | JoinStage::LoadGameData | JoinStage::LoadMap => {
                let delta = self.stage_delta_counters();
                let assets_delta = self.stage_delta_assets();
                let from_steam = delta.from_origin.min(delta.served);
                let from_disk = delta.served.saturating_sub(from_steam);

                self.read_rate.push(now_ms, delta.served);
                self.net_rate.push(now_ms, delta.network);
                self.asset_rate.push(now_ms, assets_delta);

                self.snap.progress.bytes_done = delta.served;
                self.snap.progress.bytes_from_network = from_steam;
                self.snap.progress.bytes_from_disk = from_disk;
                self.snap.progress.read_bps = self.read_rate.per_sec().max(0.0) as u64;
                self.snap.progress.net_bps = self.net_rate.per_sec().max(0.0) as u64;
                self.snap.progress.items_done = assets_delta;
                self.snap.progress.items_per_sec = self.asset_rate.per_sec().max(0.0) as f32;
                if let Some(path) = s.last_path.as_deref() {
                    self.snap.progress.current_item = Some(short_asset_path(path));
                }
                compute_progress(&mut self.snap.progress, false);
            }
            JoinStage::SyncMods => {
                self.mod_rate.push(now_ms, self.snap.progress.bytes_done);
                let bps = self.mod_rate.per_sec().max(0.0) as u64;
                self.snap.progress.read_bps = bps;
                self.snap.progress.net_bps = bps;
                compute_progress(&mut self.snap.progress, false);
            }
            _ => {}
        }

        // Detection-only stuck evaluation.
        let (mod_bytes, mod_files, mod_status_sig) = self.mod_quiet_signals(s.mod_dl);
        let q = QuietSample {
            stream_served: self.last_counters.served,
            os_read_bytes: self.last_os_read,
            assets_opened: self.last_assets,
            mod_bytes,
            mod_files,
            mod_status_sig,
            missing_mod_id: s.missing_mod_id,
            spawn_context: s.spawn_context,
            top_frames: s.top_frames,
            handover_timeout_secs: s.handover_timeout_secs,
        };
        let next_stuck = self.stuck.evaluate(&self.snap, now_ms, &q);
        let stuck_changed = match (&self.snap.stuck, &next_stuck) {
            (None, Some(_)) | (Some(_), None) => true,
            (Some(a), Some(b)) => a.reason != b.reason,
            (None, None) => false,
        };
        self.snap.stuck = next_stuck;
        self.snap.seq = self.snap.seq.saturating_add(1);
        if stuck_changed {
            self.pending_edges.push(self.snap.clone());
        }
    }

    fn apply_live_mod_dl(&mut self, dl: crate::modsync::DownloadProgress, now_ms: u64, now_unix_ms: u64) {
        let source = if self.install_mode == InstallMode::Tiny {
            ModTransferSource::SteamCmd
        } else {
            ModTransferSource::SteamWorkshop
        };
        if self.snap.stage != JoinStage::SyncMods && dl.total > 0 {
            if !self.snap.stage.is_active() || self.snap.stage == JoinStage::BootGame {
                self.begin_new_join(JoinSource::AppButton, "", None, now_ms, now_unix_ms);
            }
            self.enter_stage(JoinStage::SyncMods, StageSubstate::None, now_ms, now_unix_ms, true);
        }
        let phase = if dl.unpacking { ModItemPhase::Unpacking } else { ModItemPhase::Downloading };
        let items = (0..dl.total)
            .map(|i| {
                let p = if i < dl.ready {
                    ModItemPhase::Ready
                } else if i < dl.downloaded {
                    ModItemPhase::Unpacking
                } else {
                    phase
                };
                ModItemProgress {
                    id: 0,
                    title: String::new(),
                    source,
                    phase: p,
                    bytes_done: 0,
                    bytes_total: None,
                    error: None,
                }
            })
            .collect();
        self.snap.mods = Some(ModSyncSummary {
            ready: dl.ready as u32,
            total: dl.total as u32,
            source,
            items,
        });
        self.snap.progress.bytes_done = self.snap.progress.bytes_done.max(dl.bytes);
        self.snap.progress.bytes_from_network = self.snap.progress.bytes_done;
        self.snap.progress.items_done = if dl.unpacking { dl.ready as u64 } else { dl.downloaded as u64 };
        if dl.total > 0 {
            self.snap.progress.items_expected = Some(dl.total as u64);
        }
        if dl.unpacking {
            self.snap.progress.current_item = Some("Unpacking mods".to_string());
        } else if dl.bytes == 0 {
            self.snap.progress.current_item = Some(format!("Starting {}...", source.display_name()));
        } else {
            self.snap.progress.current_item = None;
        }
    }

    fn mod_quiet_signals(&self, dl: Option<crate::modsync::DownloadProgress>) -> (u64, u64, u64) {
        let mut bytes = self.snap.progress.bytes_done;
        let mut files = self.snap.progress.items_done;
        let mut sig = 0u64;
        if let Some(m) = &self.snap.mods {
            let item_bytes: u64 = m.items.iter().map(|i| i.bytes_done).sum();
            bytes = bytes.max(item_bytes);
            files = files.max(m.ready as u64);
            sig = (m.ready as u64) << 32 | (m.total as u64);
            for item in &m.items {
                sig = sig.wrapping_mul(31).wrapping_add(item.phase as u64);
            }
        }
        if let Some(d) = dl {
            bytes = bytes.max(d.bytes);
            files = files.max(d.ready as u64);
            sig ^= ((d.ready as u64) << 32) ^ ((d.downloaded as u64) << 16) ^ (d.unpacking as u64);
        }
        (bytes, files, sig)
    }

    fn update_totals_from_counters(&mut self, ram_mb: u64, gt_quiet_ms: u64) {
        let served = self.last_counters.served.saturating_sub(self.join_base.served);
        let from_steam = self.last_counters.from_origin.saturating_sub(self.join_base.from_origin).min(served);
        let network = self.last_counters.network.saturating_sub(self.join_base.network);
        self.snap.totals = StreamTotals {
            served_bytes: served,
            from_steam_bytes: from_steam,
            from_disk_bytes: served.saturating_sub(from_steam),
            network_bytes: network,
            assets_opened: self.last_assets.saturating_sub(self.join_assets_base),
            ram_mb,
            gt_quiet_ms,
        };
    }

    /// Snapshot + fade/compact presentation state for the 20 Hz in-game overlay.
    pub fn overlay_state(&self, now_ms: u64) -> Option<OverlayState> {
        let world_up = self.world_on_screen(now_ms);
        // Tiny boot-done brief confirmation ("Main menu ready") for 1.4 s.
        if self.snap.stage == JoinStage::Idle {
            let done_at = self.boot_done_at_ms?;
            let since = now_ms.saturating_sub(done_at);
            if since >= HOLD_MS + FADE_MS {
                return None;
            }
            let alpha = if since <= HOLD_MS { 1.0 } else { 1.0 - (since - HOLD_MS) as f32 / FADE_MS as f32 };
            return Some(OverlayState {
                snap: self.snap.clone(),
                alpha: alpha.clamp(0.0, 1.0),
                compact: true,
                boot_just_finished: true,
                boot_elapsed_s: self.boot_done_elapsed_s,
                boot_bytes: self.boot_done_bytes,
            });
        }

        if matches!(self.snap.stage, JoinStage::Crashed | JoinStage::Closed) {
            return None;
        }

        let alpha = match self.overlay_hide_after_ms {
            Some(hide_at) => {
                if now_ms >= hide_at {
                    return None;
                }
                let rem = hide_at.saturating_sub(now_ms);
                (rem as f32 / FADE_MS as f32).min(1.0)
            }
            None => 1.0,
        };

        let mut snap = self.snap.clone();
        if snap.stage.is_active() {
            snap.elapsed_ms = now_ms.saturating_sub(self.join_started_ms);
            snap.stage_elapsed_ms = now_ms.saturating_sub(self.stage_started_ms);
        }
        let compact = snap.stage == JoinStage::InWorld
            || world_up
            || (snap.stage == JoinStage::Spawning && snap.substate == StageSubstate::SpawnCharacterCreation);
        Some(OverlayState {
            snap,
            alpha: alpha.clamp(0.0, 1.0),
            compact,
            boot_just_finished: false,
            boot_elapsed_s: 0,
            boot_bytes: 0,
        })
    }

    /// Projects `completed_stages` into legacy `JoinPhaseMilestones` (kept until Stage 115.5).
    fn build_milestones(&self, failed: bool) -> JoinPhaseMilestones {
        let mut ms = JoinPhaseMilestones {
            map: self.snap.map.clone().unwrap_or_default(),
            total_ms: self.snap.elapsed_ms,
            failed,
            ..Default::default()
        };
        for st in &self.snap.completed_stages {
            match st.stage {
                JoinStage::QueryServer => ms.query_ms += st.duration_ms,
                JoinStage::UpdatePayload => ms.update_ms += st.duration_ms,
                JoinStage::SyncMods => ms.modsync_ms += st.duration_ms,
                JoinStage::ConnectServer => ms.connect_ms += st.duration_ms,
                JoinStage::LoadGameData => ms.load_mods_ms += st.duration_ms,
                JoinStage::LoadMap => ms.load_map_ms += st.duration_ms,
                JoinStage::Spawning => ms.spawn_ms += st.duration_ms,
                _ => {}
            }
        }
        ms
    }
}

/// Classifies an engine `net_failure` or `travel_failure` into a typed [`JoinFailure`].
pub fn classify_engine_failure(event_kind: &str, code: i32, kname: &str, reason: &str) -> JoinFailure {
    let lower = reason.to_ascii_lowercase();
    let klower = kname.to_ascii_lowercase();
    let (kind, summary, next_step) = if lower.contains("password") {
        (
            FailureKind::InvalidPassword,
            "Invalid server password".to_string(),
            "Check the server password and try joining again".to_string(),
        )
    } else if lower.contains("removed from") || lower.contains("friends list") || lower.contains("exclusive server") {
        (
            FailureKind::RemovedFromFriends,
            "Removed from this server's friends list".to_string(),
            "Ask the server owner to allow you again".to_string(),
        )
    } else if kname == "ServerAtCapacity" || lower.contains("server full") || lower.contains("server is full") {
        (
            FailureKind::ServerFull,
            "Server is full".to_string(),
            "Wait for a slot to open or try another map".to_string(),
        )
    } else if matches!(kname, "ModMisMatch" | "ModDLCNotInstalled" | "TotalConversionIDMismatch")
        || (lower.contains("mod") && (lower.contains("mismatch") || lower.contains("not installed")))
    {
        (
            FailureKind::ModMismatch,
            "Server mod mismatch".to_string(),
            "Retry the join so OpenARK can sync the required mods".to_string(),
        )
    } else if matches!(kname, "OutdatedClient" | "OutdatedServer" | "BuildIdMismatch")
        || lower.contains("outdated")
        || lower.contains("version mismatch")
    {
        (
            FailureKind::OutdatedClient,
            "Game version mismatch with server".to_string(),
            "Update ARK or join a server matching your client version".to_string(),
        )
    } else if kname == "ConnectionTimeout" || lower.contains("timed out") || lower.contains("timeout") {
        (
            FailureKind::ConnectionTimeout,
            "Connection to server timed out".to_string(),
            "Check that the server is online and try joining again".to_string(),
        )
    } else if kname == "ConnectionLost" || lower.contains("connection to the host has been lost") || lower.contains("lost connection") {
        (
            FailureKind::ConnectionLost,
            "Connection to server lost".to_string(),
            "Rejoin the server; check your connection if it keeps dropping".to_string(),
        )
    } else if event_kind == "travel_failure"
        || matches!(kname, "NoLevel" | "LoadMapFailure" | "PackageMissing" | "PackageVersion")
    {
        (
            FailureKind::LoadFailed,
            if reason.trim().is_empty() {
                format!("Map load failed ({kname})")
            } else {
                truncate(reason, 72)
            },
            "Retry the join or verify the map/mod files".to_string(),
        )
    } else if klower.contains("pendingconnectionfailure") && !reason.trim().is_empty() {
        (
            FailureKind::Unknown,
            truncate(reason, 72),
            "Check server status and try joining again".to_string(),
        )
    } else {
        let sum = if reason.trim().is_empty() {
            kname.to_string()
        } else {
            truncate(&format!("{kname}: {reason}"), 72)
        };
        (
            FailureKind::Unknown,
            sum,
            "Try joining again or inspect OpenARK logs".to_string(),
        )
    };

    JoinFailure {
        kind,
        stage: JoinStage::Idle,
        summary,
        detail: (!reason.trim().is_empty()).then(|| reason.trim().to_string()),
        next_step,
        engine_code: Some(format!("{event_kind}:{kname}:{code}")),
        exit_code: None,
        crash_files: Vec::new(),
        frames: Vec::new(),
    }
}

/// True when a server failure is terminal and must never be blindly retried even in bench mode.
pub const fn is_terminal_failure(kind: FailureKind) -> bool {
    matches!(
        kind,
        FailureKind::InvalidPassword
            | FailureKind::RemovedFromFriends
            | FailureKind::ServerFull
            | FailureKind::ModMismatch
            | FailureKind::ModSyncFailed
            | FailureKind::OutdatedClient
            | FailureKind::LoadFailed
            | FailureKind::Cancelled
    )
}

pub fn is_menu_map(map: &str) -> bool {
    let clean = clean_map_name(map);
    clean.is_empty() || clean.eq_ignore_ascii_case("MainMenu") || clean.eq_ignore_ascii_case("ShooterEntry")
}

fn map_eq(a: &str, b: &str) -> bool {
    match (canonical_map_key(a), canonical_map_key(b)) {
        (Some(ka), Some(kb)) => ka == kb,
        _ => clean_map_name(a).eq_ignore_ascii_case(&clean_map_name(b)),
    }
}

fn clean_target(raw: &str) -> (String, String) {
    let addr = raw.split('?').next().unwrap_or(raw).trim().to_string();
    let label = addr.strip_suffix(":0").unwrap_or(&addr).to_string();
    (addr, label)
}

fn truncate(s: &str, max: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= max {
        t.to_string()
    } else {
        let mut out: String = t.chars().take(max.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

/// Deterministic `stage-sizes.json` key for `LoadGameData` based on the loaded mod set.
pub fn gamedata_size_key(mod_ids: &[u64], mod_count: u32, core_loaded: bool) -> String {
    let mods = if !mod_ids.is_empty() {
        let mut sorted = mod_ids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for id in &sorted {
            for b in id.to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        format!("gamedata:{}:{h:08x}", sorted.len())
    } else if mod_count > 0 {
        format!("gamedata:n{mod_count}")
    } else {
        "gamedata:0".to_string()
    };
    if core_loaded { mods } else { format!("{mods}:cold") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::join::display_line;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn cold_tiny_join_walks_truthful_stages_with_baselines_and_records_sizes() {
        let mut c = JoinCoordinator::new(InstallMode::Tiny, 4242, 100, 0, 1_700_000_000_000, StageSizes::default());
        assert_eq!(c.stage(), JoinStage::BootGame);
        assert!(c.snapshot().progress.expected_is_estimate);
        assert_eq!(c.snapshot().progress.bytes_expected, Some(235 * MIB));

        // Boot reaches MainMenu -> records boot size & transitions to Idle with brief confirmation.
        c.sample(
            5_000,
            1_700_000_005_000,
            TelemetrySample {
                counters: Counters { served: 220 * MIB, from_origin: 200 * MIB, network: 90 * MIB },
                assets_opened: 210,
                ..Default::default()
            },
        );
        c.on_game_context("MainMenu", false, false, false, false, 6_000, 1_700_000_006_000);
        assert_eq!(c.stage(), JoinStage::Idle);
        let sizes = c.take_dirty_sizes().expect("boot size recorded");
        assert_eq!(sizes.get("boot").unwrap().bytes, 220 * MIB);
        assert_eq!(sizes.get("boot").unwrap().assets, 210);
        assert!(c.overlay_state(6_500).unwrap().boot_just_finished);
        assert!(c.overlay_state(8_000).is_none());

        // Start server join -> QueryServer -> SyncMods -> ConnectServer -> LoadGameData -> LoadMap -> Spawning -> InWorld.
        c.on_querying_server("203.0.113.166:0", JoinSource::AppButton, None, 10_000, 1_700_000_010_000);
        let jid = c.snapshot().join_id.clone();
        assert!(!jid.is_empty());
        assert_eq!(c.stage(), JoinStage::QueryServer);
        assert_eq!(c.snapshot().target_label, "203.0.113.166");

        let summary = ModSyncSummary {
            ready: 2,
            total: 8,
            source: ModTransferSource::StreamOnDemand,
            items: (0..8)
                .map(|i| ModItemProgress {
                    id: 100 + i,
                    title: String::new(),
                    source: ModTransferSource::StreamOnDemand,
                    phase: if i < 2 { ModItemPhase::Ready } else { ModItemPhase::Downloading },
                    bytes_done: if i == 0 { 120 * MIB } else { 0 },
                    bytes_total: None,
                    error: None,
                })
                .collect(),
        };
        c.on_mod_summary(summary, 12_000, 1_700_000_012_000);
        assert_eq!(c.stage(), JoinStage::SyncMods);
        assert_eq!(c.snapshot().mods.as_ref().unwrap().total, 8);
        assert_eq!(c.snapshot().mods.as_ref().unwrap().source, ModTransferSource::StreamOnDemand);

        c.on_connecting("203.0.113.166:7777", JoinSource::AppButton, StageSubstate::ConnectOpenSent, 20_000, 1_700_000_020_000);
        assert_eq!(c.stage(), JoinStage::ConnectServer);
        assert_eq!(c.snapshot().substate, StageSubstate::ConnectOpenSent);

        c.on_connect_substate(StageSubstate::ConnectTicketSigned, 21_000, 1_700_000_021_000);
        c.on_connect_substate(StageSubstate::ConnectModList, 22_000, 1_700_000_022_000);
        // NMT_MOD_LIST stays in ConnectServer until LoadGameMods actually runs!
        assert_eq!(c.stage(), JoinStage::ConnectServer);
        assert_eq!(c.snapshot().substate, StageSubstate::ConnectModList);

        // LoadGameMods enters LoadGameData (Step 3: Game Data, NOT Mods!) with shipped cold baseline ~4.5 GB.
        let mod_ids = [101, 202, 303, 404, 505, 606, 707, 808];
        c.on_load_game_data(8, &mod_ids, false, 25_000, 1_700_000_025_000);
        assert_eq!(c.stage(), JoinStage::LoadGameData);
        assert!(c.snapshot().progress.expected_is_estimate);
        assert_eq!(c.snapshot().progress.bytes_expected, Some(4_608 * MIB));

        // Stream 1.5 GB over 5 s -> real rate and ETA!
        c.sample(
            26_000,
            1_700_000_026_000,
            TelemetrySample {
                counters: Counters { served: 220 * MIB + 1_000 * MIB, from_origin: 1_200 * MIB, network: 600 * MIB },
                assets_opened: 10_210,
                ..Default::default()
            },
        );
        c.sample(
            30_000,
            1_700_000_030_000,
            TelemetrySample {
                counters: Counters { served: 220 * MIB + 1_500 * MIB, from_origin: 1_700 * MIB, network: 900 * MIB },
                assets_opened: 15_210,
                last_path: Some("ShooterGame/Content/PrimalEarth/Dinos/Rex/Rex.uasset".into()),
                ..Default::default()
            },
        );
        assert!(c.snapshot().progress.read_bps > 100 * MIB);
        assert!(c.snapshot().progress.eta_secs.is_some());
        let line = display_line(c.snapshot());
        assert!(line.contains("Loading game data & 8 mods"), "got: {line}");
        assert!(line.contains("left"), "got: {line}");

        // LoadMap -> Spawning -> InWorld.
        c.on_load_map("/Game/Maps/TheIslandSubMaps/TheIsland", 100_000, 1_700_000_100_000);
        assert_eq!(c.stage(), JoinStage::LoadMap);
        assert_eq!(c.snapshot().map.as_deref(), Some("TheIsland"));
        assert_eq!(c.snapshot().join_id, jid);

        c.on_spawning("TheIsland", 140_000, 1_700_000_140_000);
        assert_eq!(c.stage(), JoinStage::Spawning);
        assert_eq!(c.snapshot().substate, StageSubstate::SpawnWaitingPawn);

        c.on_game_context("TheIsland", false, true, true, false, 143_000, 1_700_000_143_000);
        assert_eq!(c.stage(), JoinStage::InWorld);
        assert_eq!(c.snapshot().progress.fraction, Some(1.0));
        assert_eq!(c.snapshot().progress.eta_secs, Some(0));
        assert!(c.overlay_state(143_500).unwrap().compact);
        assert!(c.overlay_state(145_000).is_none());
        // Snapshot itself stays InWorld after overlay fades!
        assert_eq!(c.stage(), JoinStage::InWorld);
    }

    #[test]
    fn warm_run_switches_to_asset_eta_when_stream_bytes_are_zero() {
        let mut sizes = StageSizes::default();
        sizes.record_with_assets(&gamedata_size_key(&[1, 2], 2, true), 0, 30_000, 12_000);
        let mut c = JoinCoordinator::new(InstallMode::Tiny, 99, 100, 0, 1_000, sizes);
        c.on_load_game_data(2, &[1, 2], true, 1_000, 2_000);
        assert_eq!(c.snapshot().progress.bytes_expected, None);
        assert_eq!(c.snapshot().progress.items_expected, Some(30_000));
        assert!(!c.snapshot().progress.expected_is_estimate);

        c.sample(2_000, 3_000, TelemetrySample { assets_opened: 5_000, ..Default::default() });
        c.sample(6_000, 7_000, TelemetrySample { assets_opened: 15_000, ..Default::default() });
        assert!(c.snapshot().progress.items_per_sec >= 2000.0);
        assert_eq!(c.snapshot().progress.eta_secs, Some(6));
        let line = display_line(c.snapshot());
        assert!(line.contains("assets"), "got: {line}");
        assert!(line.contains("left"), "got: {line}");
    }

    /// Dec 26: a first load of 40,500 files was measured against a warm one of 4,547 and read
    /// "almost done" from its fifth second.
    #[test]
    fn a_first_load_is_not_measured_against_a_warm_one() {
        let mut sizes = StageSizes::default();
        sizes.record_with_assets(&gamedata_size_key(&[1, 2], 2, true), 0, 4_547, 41_000);
        let expected = |sizes: &StageSizes, core_loaded| {
            let mut c = JoinCoordinator::new(InstallMode::Tiny, 99, 100, 0, 1_000, sizes.clone());
            c.on_load_game_data(2, &[1, 2], core_loaded, 1_000, 2_000);
            (c.snapshot().progress.items_expected, c.snapshot().progress.expected_is_estimate)
        };
        assert_eq!(expected(&sizes, true), (Some(4_547), false));
        let (items, estimate) = expected(&sizes, false);
        assert!(estimate && items > Some(20_000), "{items:?}");
        sizes.record_with_assets(&gamedata_size_key(&[1, 2], 2, false), 0, 40_571, 75_000);
        assert_eq!(expected(&sizes, false), (Some(40_571), false));
        assert_eq!(expected(&sizes, true), (Some(4_547), false));
    }

    #[test]
    fn wrong_password_fails_immediately_and_new_join_clears_failure() {
        let mut c = JoinCoordinator::new(InstallMode::Tiny, 7, 100, 0, 1_000, StageSizes::default());
        c.on_querying_server("203.0.113.166:7777", JoinSource::AppButton, None, 1_000, 2_000);
        let j1 = c.snapshot().join_id.clone();
        c.on_connecting("203.0.113.166:7777", JoinSource::AppButton, StageSubstate::ConnectOpenSent, 2_000, 3_000);

        let f = classify_engine_failure("net_failure", 5, "FailureReceived", "Invalid Server Password");
        assert_eq!(f.kind, FailureKind::InvalidPassword);
        assert!(is_terminal_failure(f.kind));

        let removed = classify_engine_failure(
            "net_failure",
            5,
            "FailureReceived",
            ark_contracts::friends::MSG_REMOVED,
        );
        assert_eq!(removed.kind, FailureKind::RemovedFromFriends);
        assert!(is_terminal_failure(removed.kind));

        let full = classify_engine_failure("net_failure", 5, "FailureReceived", ark_contracts::friends::MSG_SERVER_FULL);
        assert_eq!(full.kind, FailureKind::ServerFull);
        assert!(is_terminal_failure(full.kind));

        c.on_failure(f, 3_000, 4_000);
        assert_eq!(c.stage(), JoinStage::Failed);
        assert_eq!(c.snapshot().failure.as_ref().unwrap().kind, FailureKind::InvalidPassword);

        // Starting a new join allocates a fresh join_id and immediately clears the old error.
        c.on_querying_server("203.0.113.166:7777", JoinSource::AppButton, None, 4_000, 5_000);
        assert_ne!(c.snapshot().join_id, j1);
        assert_eq!(c.stage(), JoinStage::QueryServer);
        assert!(c.snapshot().failure.is_none());
    }

    #[test]
    fn hotswap_adopts_active_join_without_resetting_id_or_timer() {
        let mut c1 = JoinCoordinator::new(InstallMode::Tiny, 555, 10, 0, 100_000, StageSizes::default());
        c1.on_querying_server("203.0.113.166:7777", JoinSource::AppButton, Some("TheIsland"), 1_000, 101_000);
        c1.on_load_game_data(8, &[1, 2, 3], false, 5_000, 105_000);
        let saved = c1.snapshot().clone();

        let mut c2 = JoinCoordinator::new(InstallMode::Tiny, 555, 11, 6_000, 106_000, StageSizes::default());
        assert!(c2.adopt_persisted(saved.clone(), 6_000, 106_000));
        assert_eq!(c2.snapshot().join_id, saved.join_id);
        assert_eq!(c2.snapshot().started_unix_ms, saved.started_unix_ms);
        assert_eq!(c2.stage(), JoinStage::LoadGameData);
        assert_eq!(c2.snapshot().payload_version, Some(11));
        assert!(c2.snapshot().seq > saved.seq);
    }

    #[test]
    fn join_request_preserves_app_join_id_from_setup_tiny_through_in_world() {
        // App completed SetupTiny and published LaunchGame with join_id "j-app-99".
        let app_snap = JoinSnapshot {
            schema: JOIN_STATE_SCHEMA,
            join_id: "j-app-99".into(),
            seq: 5,
            owner: JoinOwner::App,
            source: JoinSource::AppButton,
            install_mode: InstallMode::Tiny,
            pid: Some(4242),
            target_label: "The Island".into(),
            target_address: Some("203.0.113.166:7777".into()),
            map: Some("TheIsland".into()),
            stage: JoinStage::LaunchGame,
            started_unix_ms: 1_700_000_000_000,
            completed_stages: vec![StageTiming {
                stage: JoinStage::SetupTiny,
                duration_ms: 12_000,
                bytes_served: 324 * MIB,
                bytes_network: 324 * MIB,
                assets_opened: 0,
            }],
            ..Default::default()
        };
        let mut c = JoinCoordinator::new(InstallMode::Tiny, 4242, 100, 100, 1_700_000_015_000, StageSizes::default());
        assert!(c.adopt_persisted(app_snap, 100, 1_700_000_015_000));
        assert_eq!(c.snapshot().join_id, "j-app-99");
        assert_eq!(c.stage(), JoinStage::BootGame);

        // Payload reads openark-join-request.json carrying the exact same join_id.
        let req = JoinRequest {
            schema: JOIN_STATE_SCHEMA,
            join_id: "j-app-99".into(),
            source: JoinSource::AppButton,
            server_label: "The Island".into(),
            address: "203.0.113.166:7777".into(),
            query_port: 27015,
            expected_map: Some("TheIsland".into()),
            password: Some("pw".into()),
            started_unix_ms: 1_700_000_000_000,
        };
        c.on_join_request(&req, 2_000, 1_700_000_017_000);
        assert_eq!(c.snapshot().join_id, "j-app-99");
        assert_eq!(c.stage(), JoinStage::QueryServer);
        assert_eq!(c.snapshot().started_unix_ms, 1_700_000_000_000);
        assert_eq!(c.snapshot().completed_stages.len(), 2);
        assert_eq!(c.snapshot().completed_stages[0].stage, JoinStage::SetupTiny);
        assert_eq!(c.snapshot().completed_stages[1].stage, JoinStage::BootGame);

        // Workshop CDN modsync feeds directly into on_mod_summary on the same join_id.
        let ready_set = std::collections::HashSet::from([731604991]);
        let summary = crate::modsync::build_mod_summary(&crate::modsync::ModBatchView {
            mods: &[731604991, 1404697612],
            ready_ids: Some(&ready_set),
            wcdn_ids: &[731604991, 1404697612],
            wcdn_bytes: 512 * 1024,
            ..Default::default()
        });
        c.on_mod_summary(summary, 3_000, 1_700_000_018_000);
        assert_eq!(c.stage(), JoinStage::SyncMods);
        assert_eq!(c.snapshot().join_id, "j-app-99");
        assert_eq!(c.snapshot().mods.as_ref().unwrap().ready, 1);
        assert_eq!(c.snapshot().mods.as_ref().unwrap().total, 2);
        assert_eq!(c.snapshot().mods.as_ref().unwrap().source, ModTransferSource::StreamOnDemand);
        assert_eq!(c.snapshot().progress.bytes_done, 512 * 1024);

        // Pipe Join while ARK is running starts a fresh join_id and clears any prior state.
        let pipe_req = JoinRequest {
            schema: JOIN_STATE_SCHEMA,
            join_id: "j-pipe-100".into(),
            source: JoinSource::AgentPipe,
            server_label: "Ragnarok".into(),
            address: "203.0.113.166:7783".into(),
            query_port: 27018,
            expected_map: Some("Ragnarok".into()),
            password: None,
            started_unix_ms: 1_700_000_050_000,
        };
        c.on_join_request(&pipe_req, 50_000, 1_700_000_050_000);
        assert_eq!(c.snapshot().join_id, "j-pipe-100");
        assert_eq!(c.stage(), JoinStage::QueryServer);
        assert_eq!(c.snapshot().source, JoinSource::AgentPipe);
        assert_eq!(c.snapshot().map.as_deref(), Some("Ragnarok"));
        assert!(c.snapshot().completed_stages.is_empty());
    }
}

//! Pure quiet-time tracker feeding `ark_contracts::join::detect_stuck`.
//!
//! Detection only: names what is quiet and why (with sampler top frames when blocked),
//! never enforces caps, sleeps, or retries.

use ark_contracts::join::{JoinSnapshot, JoinStage, StageSubstate, StuckInfo, StuckProbe, detect_stuck, game_is_loading};

/// Live counter values observed on one publisher tick.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuietSample {
    pub stream_served: u64,
    pub os_read_bytes: u64,
    pub assets_opened: u64,
    pub mod_bytes: u64,
    pub mod_files: u64,
    pub mod_status_sig: u64,
    pub missing_mod_id: Option<u64>,
    pub spawn_context: Option<String>,
    pub top_frames: Vec<String>,
    pub handover_timeout_secs: Option<u64>,
}

/// Tracks the last timestamp each progress signal actually moved, so `detect_stuck`
/// sees real quiet durations across blocking GameThread loads.
#[derive(Clone, Debug, Default)]
pub struct StuckTracker {
    stage: JoinStage,
    substate: StageSubstate,
    stage_entered_ms: u64,
    substate_entered_ms: u64,
    last_stream: (u64, u64),
    last_os_read: (u64, u64),
    last_assets: (u64, u64),
    last_mod_bytes: (u64, u64),
    last_mod_files: (u64, u64),
    last_mod_status: (u64, u64),
    initialized: bool,
}

impl StuckTracker {
    pub fn reset_for_stage(&mut self, stage: JoinStage, substate: StageSubstate, now_ms: u64, sample: &QuietSample) {
        self.stage = stage;
        self.substate = substate;
        self.stage_entered_ms = now_ms;
        self.substate_entered_ms = now_ms;
        self.last_stream = (sample.stream_served, now_ms);
        self.last_os_read = (sample.os_read_bytes, now_ms);
        self.last_assets = (sample.assets_opened, now_ms);
        self.last_mod_bytes = (sample.mod_bytes, now_ms);
        self.last_mod_files = (sample.mod_files, now_ms);
        self.last_mod_status = (sample.mod_status_sig, now_ms);
        self.initialized = true;
    }

    pub fn on_substate(&mut self, substate: StageSubstate, now_ms: u64) {
        if self.substate != substate {
            self.substate = substate;
            self.substate_entered_ms = now_ms;
        }
    }

    /// Updates quiet clocks from `sample` and returns any active [`StuckInfo`].
    pub fn evaluate(&mut self, snap: &JoinSnapshot, now_ms: u64, sample: &QuietSample) -> Option<StuckInfo> {
        if !snap.stage.is_active() {
            self.initialized = false;
            return None;
        }
        if !self.initialized || self.stage != snap.stage {
            self.reset_for_stage(snap.stage, snap.substate, now_ms, sample);
            return None;
        }
        if self.substate != snap.substate {
            self.on_substate(snap.substate, now_ms);
        }
        // A frozen game has sent nothing: the server's clock runs only while the game does.
        if game_is_loading(snap) {
            self.substate_entered_ms = now_ms;
        }

        let bump = |slot: &mut (u64, u64), val: u64| {
            if val != slot.0 {
                *slot = (val, now_ms);
            }
        };
        bump(&mut self.last_stream, sample.stream_served);
        bump(&mut self.last_os_read, sample.os_read_bytes);
        bump(&mut self.last_assets, sample.assets_opened);
        bump(&mut self.last_mod_bytes, sample.mod_bytes);
        bump(&mut self.last_mod_files, sample.mod_files);
        bump(&mut self.last_mod_status, sample.mod_status_sig);

        let quiet_s = |since: u64| now_ms.saturating_sub(since) / 1000;
        let probe = StuckProbe {
            process_alive: true,
            io_quiet_secs: 0,
            stream_quiet_secs: quiet_s(self.last_stream.1),
            os_read_quiet_secs: quiet_s(self.last_os_read.1),
            assets_quiet_secs: quiet_s(self.last_assets.1),
            mod_bytes_quiet_secs: quiet_s(self.last_mod_bytes.1),
            mod_files_quiet_secs: quiet_s(self.last_mod_files.1),
            mod_status_quiet_secs: quiet_s(self.last_mod_status.1),
            substate_quiet_secs: quiet_s(self.substate_entered_ms),
            handover_timeout_secs: sample.handover_timeout_secs,
            last_error: None,
            missing_mod_id: sample.missing_mod_id,
            spawn_context: sample.spawn_context.clone(),
            top_frames: sample.top_frames.clone(),
        };
        detect_stuck(snap, &probe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::join::{ModSyncSummary, ModTransferSource, StuckReason};

    /// Dec 26: Join sat in the game's own file load for 172 s and blamed the server at 20 s.
    #[test]
    fn a_frozen_game_is_not_reported_as_a_silent_server() {
        let mut tracker = StuckTracker::default();
        let mut snap = JoinSnapshot {
            stage: JoinStage::ConnectServer,
            substate: StageSubstate::ConnectOpenSent,
            ..Default::default()
        };
        let mut s = QuietSample::default();
        assert!(tracker.evaluate(&snap, 1_000, &s).is_none());
        for sec in 2..=173u64 {
            snap.totals.gt_quiet_ms = (sec - 1) * 1000;
            s.assets_opened = sec;
            assert!(tracker.evaluate(&snap, sec * 1000, &s).is_none(), "blamed the server at {sec} s");
        }
        // The game runs again: only now does the server have 20 s to answer.
        snap.totals.gt_quiet_ms = 10;
        assert!(tracker.evaluate(&snap, 174_000, &s).is_none());
        assert!(tracker.evaluate(&snap, 192_000, &s).is_none());
        let stuck = tracker.evaluate(&snap, 194_000, &s).expect("a server that never answers is still reported");
        assert_eq!(stuck.reason, StuckReason::HandshakeTimeout);
    }

    #[test]
    fn a_join_whose_file_load_stops_is_a_stalled_load() {
        let mut tracker = StuckTracker::default();
        let mut snap = JoinSnapshot { stage: JoinStage::ConnectServer, substate: StageSubstate::ConnectOpenSent, ..Default::default() };
        let s = QuietSample { assets_opened: 7, ..Default::default() };
        assert!(tracker.evaluate(&snap, 1_000, &s).is_none());
        snap.totals.gt_quiet_ms = 40_000;
        assert_eq!(tracker.evaluate(&snap, 41_000, &s).expect("stalled").reason, StuckReason::LoadStalled);
    }

    #[test]
    fn load_game_data_not_stuck_while_assets_or_os_reads_advance() {
        let mut tracker = StuckTracker::default();
        let mut snap = JoinSnapshot {
            stage: JoinStage::LoadGameData,
            stage_elapsed_ms: 0,
            ..Default::default()
        };
        let mut s = QuietSample { stream_served: 100, os_read_bytes: 500, assets_opened: 10, ..Default::default() };
        assert!(tracker.evaluate(&snap, 1_000, &s).is_none());

        // Stream stays flat (warm disk load), but assets keep opening -> never stuck!
        s.assets_opened = 50;
        snap.stage_elapsed_ms = 25_000;
        assert!(tracker.evaluate(&snap, 26_000, &s).is_none());

        s.assets_opened = 120;
        snap.stage_elapsed_ms = 55_000;
        assert!(tracker.evaluate(&snap, 56_000, &s).is_none());

        // Now all three stop for 30 s -> LoadStalled with frames.
        s.top_frames = vec!["UShooterEngine::LoadGameMods".into()];
        snap.stage_elapsed_ms = 86_000;
        let stuck = tracker.evaluate(&snap, 86_000, &s).expect("must detect LoadStalled");
        assert_eq!(stuck.reason, StuckReason::LoadStalled);
        assert_eq!(stuck.top_frames, vec!["UShooterEngine::LoadGameMods".to_string()]);
    }

    #[test]
    fn sync_mods_stalls_only_when_bytes_files_and_status_all_quiet() {
        let mut tracker = StuckTracker::default();
        let snap = JoinSnapshot {
            stage: JoinStage::SyncMods,
            mods: Some(ModSyncSummary {
                ready: 2,
                total: 8,
                source: ModTransferSource::SteamCmd,
                items: Vec::new(),
            }),
            ..Default::default()
        };
        let mut s = QuietSample { mod_bytes: 1_000, mod_files: 2, mod_status_sig: 1, ..Default::default() };
        assert!(tracker.evaluate(&snap, 0, &s).is_none());

        // Bytes flat during unpacking, but ready count advances -> not stalled.
        s.mod_files = 3;
        assert!(tracker.evaluate(&snap, 25_000, &s).is_none());

        // Quiet 30 s after last move -> ModDownloadStalled.
        let stuck = tracker.evaluate(&snap, 55_000, &s).expect("must detect ModDownloadStalled");
        assert_eq!(stuck.reason, StuckReason::ModDownloadStalled);
        assert!(stuck.summary.contains("SteamCMD"), "got: {}", stuck.summary);
    }

    #[test]
    fn spawn_character_creation_is_never_flagged_stuck() {
        let mut tracker = StuckTracker::default();
        let snap = JoinSnapshot {
            stage: JoinStage::Spawning,
            substate: StageSubstate::SpawnCharacterCreation,
            stage_elapsed_ms: 120_000,
            ..Default::default()
        };
        let s = QuietSample::default();
        assert!(tracker.evaluate(&snap, 0, &s).is_none());
        assert!(tracker.evaluate(&snap, 120_000, &s).is_none());
    }
}

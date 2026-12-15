//! Thin compatibility shim forwarding legacy `join_overlay::*` call sites (`modsync`,
//! `browserfix/rows`, `timeline`, `diag/report`) directly into [`crate::join`].
//!
//! All join state, 1 Hz publishing, vtable hooks, and overlay rendering now live in
//! `crate::join` + `crate::tiny_overlay` (Stage 115.2). The old `JoinPhaseMachine`, fake
//! progress fractions, and duplicate 630-line Win32 pill window are deleted.

use ark_contracts::join::{JoinSource, JoinStage, StageSubstate};

/// Legacy phase enum kept solely for `modsync/rejoin.rs` until Stage 114.1 / 115.5.
#[allow(dead_code)]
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

/// Legacy snapshot view kept solely for `modsync/rejoin.rs::connecting()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejoinSnapshot {
    pub phase: JoinPhase,
    pub hide_at_ms: Option<u64>,
}

/// Per-phase durations (ms) projected from `JoinSnapshot.completed_stages` for `timeline.rs`
/// and `diag/report.rs` until Stage 115.5 switches them directly to `JoinSnapshot`.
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

/// Full join-failure context returned to `diag/failures.rs` for legacy `net_failure`/`travel_failure` lines.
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

pub fn on_downloading_mods(ready: usize, total: usize, mb: u64) {
    crate::join::on_downloading_mods(ready, total, mb);
}

pub fn on_connecting(target: &str) {
    crate::join::on_connecting(target, JoinSource::InGameBrowser, StageSubstate::ConnectOpenSent);
}

pub fn last_milestones() -> Option<JoinPhaseMilestones> {
    crate::join::last_milestones()
}

/// Read-only phase projection for `modsync/rejoin.rs::connecting()`.
pub fn snapshot(_now_ms: u64) -> Option<RejoinSnapshot> {
    let snap = crate::join::snapshot();
    let phase = match snap.stage {
        JoinStage::Idle | JoinStage::BootGame | JoinStage::SetupTiny | JoinStage::LaunchGame => return None,
        JoinStage::QueryServer => JoinPhase::QueryingServer,
        JoinStage::UpdatePayload => JoinPhase::UpdatingPatch,
        JoinStage::SyncMods => {
            let (ready, total) = snap.mods.as_ref().map_or((0, 0), |m| (m.ready as usize, m.total as usize));
            JoinPhase::DownloadingMods { ready, total, mb: snap.progress.bytes_done / 1_048_576 }
        }
        JoinStage::ConnectServer => {
            if snap.substate == StageSubstate::ConnectTicketSigned {
                JoinPhase::SigningSteamTicket
            } else {
                JoinPhase::Connecting
            }
        }
        JoinStage::LoadGameData => {
            let mod_count = snap.mods.as_ref().map_or(0, |m| m.total as usize);
            JoinPhase::LoadingMods { mod_count }
        }
        JoinStage::LoadMap => JoinPhase::LoadingMap,
        JoinStage::Spawning => JoinPhase::Spawning,
        JoinStage::InWorld => return None,
        JoinStage::Failed | JoinStage::Crashed | JoinStage::Closed => return None,
    };
    Some(RejoinSnapshot { phase, hide_at_ms: None })
}

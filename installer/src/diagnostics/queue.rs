//! Diagnostics state on disk (`%LOCALAPPDATA%\OpenARK\diagnostics.json`): consent, the random
//! install id, per-install read cursors, the outgoing queue and the send history that rate-limits it.
//! Pure logic here (no I/O besides load/save) so batching and limits are unit-tested.

use ark_contracts::diag_report::{DiagReport, MAX_EVENTS, MAX_REPORT_BYTES};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Routine batch send cadence (60 s while something changed; 0 sends when idle).
pub const MIN_SEND_GAP_SECS: u64 = 60;
/// Urgent events (switch-on, crash, error, freeze, stuck stage) send at once, with a 5 s burst floor.
pub const MIN_URGENT_GAP_SECS: u64 = 5;
/// Daily send cap: 24 h × 60/h routine + 360 urgent bursts (sized from measured 1 h sessions).
pub const MAX_SENDS_PER_DAY: usize = 1_800;
/// Reports kept while offline (~1 h of routine batches); the oldest are dropped first.
pub const MAX_QUEUED: usize = 64;
/// A batch report is filled up to this size, leaving room under the panel's cap.
const FILL_BYTES: usize = MAX_REPORT_BYTES * 3 / 4;
const DAY: u64 = 86_400;

/// Per-install join/mod progress state carried across 5 s collection ticks for stuck-stage detection
/// and fallback join-failure context.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct StageWatch {
    pub stage: String,
    pub map: Option<String>,
    pub join_started_at: u64,
    pub entered_at: u64,
    pub last_progress_at: u64,
    pub stuck_reported_at: u64,
    pub mods_active: bool,
    pub mods_ready: u64,
    pub mods_total: u64,
    pub mods_mb: u64,
    pub mods_stalled_at: u64,
    pub last_bytes_read: u64,
    pub last_stream_wire: u64,
    pub last_stream_rate_bps: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagState {
    pub enabled: bool,
    /// `dr-` + 16 random hex, made at first opt-in.
    pub install_id: String,
    /// Diag-log byte offset per install folder (local only, never sent).
    pub cursors: BTreeMap<String, u64>,
    /// Newest crash already handled per install folder (unix secs).
    pub crash_after: BTreeMap<String, u64>,
    /// Byte offset into `%LOCALAPPDATA%\OpenARK\app.log` (local only, never sent).
    pub app_log_cursor: Option<u64>,
    /// Per-install running join/mods state for stuck-stage detection and failure context.
    pub stage_state: BTreeMap<String, StageWatch>,
    pub queue: Vec<DiagReport>,
    /// Unix secs of sends in the last 24 h.
    pub sent_at: Vec<u64>,
    pub last_attempt: u64,
    pub last_error: Option<String>,
    pub sent_total: u64,
}

fn size<T: Serialize>(v: &T) -> usize {
    serde_json::to_vec(v).map_or(usize::MAX, |b| b.len())
}

impl DiagState {
    /// Batch: events join the newest queued report of the same install/mode/payload while it
    /// stays under the event and size caps; otherwise a new report is queued.
    pub fn enqueue(&mut self, report: DiagReport) {
        let mut pending: std::collections::VecDeque<_> = report.events.into_iter().collect();
        let template = DiagReport { events: Vec::new(), ..report };
        if let Some(last) = self.queue.last_mut().filter(|l| {
            l.mode == template.mode && l.payload_version == template.payload_version && l.payload_sha == template.payload_sha
        }) {
            let mut cur_bytes = size(last);
            while let Some(ev) = pending.front() {
                if last.events.len() >= MAX_EVENTS {
                    break;
                }
                let add = size(ev).saturating_add(1);
                if cur_bytes.saturating_add(add) > FILL_BYTES {
                    break;
                }
                cur_bytes = cur_bytes.saturating_add(add);
                last.events.push(pending.pop_front().expect("checked front"));
            }
        }
        let header_bytes = size(&template);
        while !pending.is_empty() {
            let mut part = template.clone();
            let mut cur_bytes = header_bytes;
            while let Some(ev) = pending.front() {
                if part.events.len() >= MAX_EVENTS {
                    break;
                }
                let add = size(ev).saturating_add(1);
                if !part.events.is_empty() && cur_bytes.saturating_add(add) > FILL_BYTES {
                    break;
                }
                cur_bytes = cur_bytes.saturating_add(add);
                part.events.push(pending.pop_front().expect("checked front"));
            }
            self.queue.push(part);
        }
        let over = self.queue.len().saturating_sub(MAX_QUEUED);
        self.queue.drain(..over);
    }

    pub fn queued_events(&self) -> usize {
        self.queue.iter().map(|r| r.events.len()).sum()
    }

    pub fn sends_last_day(&self, now: u64) -> usize {
        self.sent_at.iter().filter(|&&t| t + DAY > now).count()
    }

    pub fn has_urgent(&self) -> bool {
        self.queue
            .iter()
            .any(|r| r.is_urgent() || r.events.iter().any(super::collect::is_join_event_urgent))
    }

    pub fn min_gap(&self) -> u64 {
        if self.has_urgent() { MIN_URGENT_GAP_SECS } else { MIN_SEND_GAP_SECS }
    }

    /// How many queued reports may go now: 0 inside the send gap (5 s urgent, 60 s routine),
    /// else what is left of the daily budget.
    pub fn send_budget(&self, now: u64) -> usize {
        if self.queue.is_empty() {
            return 0;
        }
        let gap = self.min_gap();
        if self.last_attempt != 0 && now < self.last_attempt + gap {
            return 0;
        }
        MAX_SENDS_PER_DAY.saturating_sub(self.sends_last_day(now)).min(self.queue.len())
    }

    /// Seconds until a send is allowed again (0 = now).
    pub fn wait_secs(&self, now: u64) -> u64 {
        let gap = (self.last_attempt + self.min_gap()).saturating_sub(now);
        if self.sends_last_day(now) < MAX_SENDS_PER_DAY {
            return if self.last_attempt == 0 { 0 } else { gap };
        }
        let oldest = self.sent_at.iter().filter(|&&t| t + DAY > now).min().copied().unwrap_or(now);
        gap.max((oldest + DAY).saturating_sub(now))
    }

    /// Call after sending the first `sent` queued reports (possibly fewer than attempted).
    pub fn record_attempt(&mut self, sent: usize, error: Option<String>, now: u64) {
        let sent = sent.min(self.queue.len());
        self.queue.drain(..sent);
        self.sent_at.retain(|&t| t + DAY > now);
        self.sent_at.extend(std::iter::repeat_n(now, sent));
        self.sent_total += sent as u64;
        self.last_attempt = now;
        self.last_error = error;
    }

    /// Consent withdrawn: forget everything that was waiting to go.
    pub fn turn_off(&mut self) {
        self.enabled = false;
        self.queue.clear();
        self.cursors.clear();
        self.crash_after.clear();
        self.app_log_cursor = None;
        self.stage_state.clear();
        self.last_error = None;
    }
}

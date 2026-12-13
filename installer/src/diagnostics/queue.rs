//! Diagnostics state on disk (`%LOCALAPPDATA%\OpenARK\diagnostics.json`): consent, the random
//! install id, per-install read cursors, the outgoing queue and the send history that rate-limits it.
//! Pure logic here (no I/O besides load/save) so batching and limits are unit-tested.

use ark_contracts::diag_report::{DiagReport, MAX_EVENTS, MAX_REPORT_BYTES};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// At most one send attempt per minute (`send-now` included).
pub const MIN_SEND_GAP_SECS: u64 = 60;
/// At most this many reports leave this PC per 24 h.
pub const MAX_SENDS_PER_DAY: usize = 24;
/// Reports kept while offline; the oldest are dropped first.
pub const MAX_QUEUED: usize = 16;
/// A batch report is filled up to this size, leaving room under the panel's cap.
const FILL_BYTES: usize = MAX_REPORT_BYTES * 3 / 4;
const DAY: u64 = 86_400;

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
    pub queue: Vec<DiagReport>,
    /// Unix secs of sends in the last 24 h.
    pub sent_at: Vec<u64>,
    pub last_attempt: u64,
    pub last_error: Option<String>,
    pub sent_total: u64,
}

fn size(r: &DiagReport) -> usize {
    serde_json::to_vec(r).map_or(usize::MAX, |v| v.len())
}

impl DiagState {
    /// Batch: events join the newest queued report of the same install/mode/payload while it
    /// stays under the event and size caps; otherwise a new report is queued.
    pub fn enqueue(&mut self, mut report: DiagReport) {
        if let Some(last) = self.queue.last_mut().filter(|l| {
            l.mode == report.mode && l.payload_version == report.payload_version && l.payload_sha == report.payload_sha
        }) {
            while !report.events.is_empty() && last.events.len() < MAX_EVENTS {
                last.events.push(report.events.remove(0));
                if size(last) > FILL_BYTES {
                    report.events.insert(0, last.events.pop().expect("just pushed"));
                    break;
                }
            }
        }
        while !report.events.is_empty() {
            let mut part = DiagReport { events: Vec::new(), ..report.clone() };
            while !report.events.is_empty() && part.events.len() < MAX_EVENTS {
                part.events.push(report.events.remove(0));
                if part.events.len() > 1 && size(&part) > FILL_BYTES {
                    report.events.insert(0, part.events.pop().expect("just pushed"));
                    break;
                }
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

    /// How many queued reports may go now: 0 within a minute of the last attempt, else what is
    /// left of the daily budget.
    pub fn send_budget(&self, now: u64) -> usize {
        if self.last_attempt != 0 && now < self.last_attempt + MIN_SEND_GAP_SECS {
            return 0;
        }
        MAX_SENDS_PER_DAY.saturating_sub(self.sends_last_day(now)).min(self.queue.len())
    }

    /// Seconds until a send is allowed again (0 = now).
    pub fn wait_secs(&self, now: u64) -> u64 {
        let gap = (self.last_attempt + MIN_SEND_GAP_SECS).saturating_sub(now);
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
        self.last_error = None;
    }
}

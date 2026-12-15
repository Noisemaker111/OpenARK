//! Opt-in diagnostics reports: one schema for OpenARK clients (`installer/src/diagnostics`)
//! and servers (panel `routes/diag_reports.rs`), sent to the panel's `POST /api/diag-report`.
//!
//! A report carries no player names, Steam ids, IPs, passwords or user-folder paths: every text
//! field goes through [`scrub::scrub`] on the client before sending and again on the panel before
//! storing (an old or hostile client cannot skip it). Fields are a fixed allow-list; there is no
//! free-form JSON. No auth secret ships in the client: the panel caps size, events and rate.

pub mod scrub;

use std::collections::BTreeMap;

pub const SCHEMA: u32 = 1;
/// Panel route (relative to the panel origin).
pub const INGEST_PATH: &str = "/api/diag-report";
/// The cluster panel that receives reports (same host the loader updates from).
pub const INGEST_URL: &str = "https://gameservers.noisemakerjon.com/api/diag-report";
/// Request body cap, enforced by the panel; the client never builds a bigger report.
/// Sized from real 47-77 min Tiny sessions (~6-18 KiB per busy 60 s window, ~0.3-0.8 MiB/h).
pub const MAX_REPORT_BYTES: usize = 256 * 1024;
pub const MAX_EVENTS: usize = 256;
pub const MAX_FRAMES: usize = 12;
pub const MAX_STATS: usize = 24;
pub const MAX_TEXT: usize = 400;
const MAX_SHORT: usize = 64;

pub const SOURCES: &[&str] = &["client", "server"];
/// Event kinds.
/// - `crash`: process died (frames = top stack);
/// - `join_failure`: travel/net failure (`detail` = UE4 failure type);
/// - `hitches`: frame-time summary over the batch window (worst frames on long hitches);
/// - `stream`: Tiny streaming totals per stage (`detail` = stage/milestone);
/// - `payload_error`: patch refused/rolled back/failed to load/update;
/// - `mods_failed`/`stream_failed`: download failures;
/// - `server_restart`: a map left `online`;
/// - `app_step`/`app_error`: app trail steps and UI/task errors (from `app.log`);
/// - `app_freeze`: app UI thread blocked > 2 s (measured by the watchdog thread);
/// - `join_stage`: join phase transitions and timings (plus `stuck` when stalled);
/// - `mods_progress`: mod download start/progress/ready/stalled updates.
pub const KINDS: &[&str] = &[
    "crash",
    "join_failure",
    "hitches",
    "stream",
    "payload_error",
    "mods_failed",
    "stream_failed",
    "server_restart",
    "app_step",
    "app_error",
    "app_freeze",
    "join_stage",
    "mods_progress",
];

#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default, deny_unknown_fields))]
pub struct DiagReport {
    pub schema: u32,
    /// `client` or `server`.
    pub source: String,
    /// Random id made on first opt-in (`dr-` + 16 hex). Not derived from the machine or account.
    pub install_id: String,
    pub app_version: String,
    pub payload_version: Option<u64>,
    /// sha256 of the active payload DLL (from its signed manifest).
    pub payload_sha: Option<String>,
    /// `tiny`, `full` or `server`.
    pub mode: String,
    /// Unix seconds at send time.
    pub sent_at: u64,
    pub events: Vec<DiagEvent>,
}

#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default, deny_unknown_fields))]
pub struct DiagEvent {
    pub kind: String,
    /// Unix seconds when it happened (or when the batch window closed for summaries).
    pub at: u64,
    pub map: Option<String>,
    /// One scrubbed line (`access violation in ShooterGame.exe+0x22a45f8`).
    pub summary: String,
    /// Short machine-readable reason (`ConnectionTimeout`, `0xC0000005`, ...).
    pub detail: Option<String>,
    /// Named or module+RVA frames, top first.
    pub frames: Vec<String>,
    /// Numbers only (`count`, `max_ms`, `wire_bytes`, ...).
    pub stats: BTreeMap<String, f64>,
}

impl DiagEvent {
    pub fn new(kind: &str, at: u64, summary: impl Into<String>) -> Self {
        DiagEvent { kind: kind.into(), at, summary: summary.into(), ..Default::default() }
    }
    pub fn is_crash(&self) -> bool {
        self.kind == "crash" || (self.kind == "server_restart" && self.detail.as_deref() == Some("crash"))
    }
    /// True when the client should send immediately instead of waiting for the 60 s cadence
    /// (switch-on, crashes, errors, app freezes, long game freezes, stuck/stalled stages).
    pub fn is_urgent(&self) -> bool {
        self.is_crash()
            || matches!(
                self.kind.as_str(),
                "join_failure" | "payload_error" | "mods_failed" | "stream_failed" | "app_error" | "app_freeze"
            )
            || (self.kind == "app_step" && self.detail.as_deref() == Some("switch_on"))
            || (self.kind == "join_stage" && matches!(self.detail.as_deref(), Some("stuck" | "failed")))
            || (self.kind == "mods_progress" && self.detail.as_deref() == Some("stalled"))
            || (self.kind == "hitches" && self.stats.get("max_ms").copied().unwrap_or(0.0) >= 30_000.0)
    }
}

impl DiagReport {
    pub fn has_crash(&self) -> bool {
        self.events.iter().any(DiagEvent::is_crash)
    }
    pub fn is_urgent(&self) -> bool {
        self.events.iter().any(DiagEvent::is_urgent)
    }

    /// Scrub every text field and trim lists to the caps, in place. `extra` names strings that
    /// must never leave (Windows user name, PC name, Steam persona); see [`scrub::Scrubber`].
    pub fn sanitize(&mut self, s: &scrub::Scrubber) {
        self.app_version = short(&s.scrub(&self.app_version));
        self.mode = short(&s.scrub(&self.mode));
        self.install_id = short(&self.install_id);
        if self.payload_sha.as_deref().is_some_and(|h| !crate::release::valid_sha256_hex(h)) {
            self.payload_sha = None;
        }
        self.events.truncate(MAX_EVENTS);
        for e in &mut self.events {
            e.kind = short(&e.kind);
            e.map = e.map.as_deref().map(|m| short(&s.scrub(m))).filter(|m| !m.is_empty());
            e.summary = clip(&s.scrub(&e.summary), MAX_TEXT);
            e.detail = e.detail.as_deref().map(|d| short(&s.scrub(d))).filter(|d| !d.is_empty());
            e.frames.truncate(MAX_FRAMES);
            for f in &mut e.frames {
                *f = clip(&s.scrub(f), 160);
            }
            e.stats = std::mem::take(&mut e.stats)
                .into_iter()
                .filter(|(k, v)| v.is_finite() && k.len() <= 32 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
                .take(MAX_STATS)
                .collect();
        }
    }

    /// The panel's acceptance rule (also checked by the client before queueing).
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != SCHEMA {
            return Err(format!("schema {} (want {SCHEMA})", self.schema));
        }
        if !SOURCES.contains(&self.source.as_str()) {
            return Err(format!("source '{}'", self.source));
        }
        if !valid_install_id(&self.install_id) {
            return Err("install_id must be dr- + 16 hex".into());
        }
        if self.events.is_empty() || self.events.len() > MAX_EVENTS {
            return Err(format!("{} events (1..={MAX_EVENTS})", self.events.len()));
        }
        if let Some(e) = self.events.iter().find(|e| !KINDS.contains(&e.kind.as_str())) {
            return Err(format!("event kind '{}'", e.kind));
        }
        Ok(())
    }
}

/// `dr-` + 16 lowercase hex.
pub fn valid_install_id(id: &str) -> bool {
    id.strip_prefix("dr-").is_some_and(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

fn short(s: &str) -> String {
    clip(s, MAX_SHORT)
}

/// At most `max` bytes, cut on a char boundary, control characters dropped.
pub fn clip(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars().filter(|c| !c.is_control()) {
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests;

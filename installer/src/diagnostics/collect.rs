//! Turn one install's new diag lines and crash files into report events.
//!
//! Sources (all local, read after the fact, never touching the running game):
//! - `Win64/ark-render-diag.jsonl` from a byte cursor (only lines written since the last
//!   collection, and never lines from before the player opted in),
//! - UE4 crash files in `Saved/Logs` (`game_watch::crash`), reported once per crash after the
//!   slow crashstack has landed (or [`crash::PAIR_WINDOW`] passed).
//!
//! Only allow-listed fields are copied; free text (`msg`) is scrubbed later by
//! `DiagReport::sanitize`. Diag `t_ms` is time since process start, so events carry the
//! collection time.

use crate::game_watch::{crash, DIAG_LOG};
use ark_contracts::diag_report::DiagEvent;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Never read more than this much new diag per collection (a runaway log stays cheap).
pub const MAX_READ_BYTES: u64 = 8 << 20;
const HITCH_BIG_MS: f64 = 100.0;
const FREEZE_MS: f64 = 500.0;
/// pdbscan answers in ~0.2 s from its index; this runs off the UI thread.
const SYMBOL_BUDGET: Duration = Duration::from_secs(10);

/// Numeric `stream_stats` fields worth sending (byte/file counters, not ids).
const STREAM_STATS: &[&str] = &[
    "wire_fetched_bytes", "files_opened", "catalog_wire_bytes", "cache_hits", "cache_misses", "disk_bytes",
    "fetch_ms", "blocks_fetched", "blocks_cached", "bytes_served",
];

/// Summary of one batch window of diag lines.
#[derive(Debug, Default)]
pub struct Window {
    pub events: Vec<DiagEvent>,
    pub map: Option<String>,
    pub payload_version: Option<u64>,
    pub exe_base: Option<u64>,
    hitches: u64,
    hitch_max: f64,
    hitch_sum: f64,
    hitch_big: u64,
    freezes: u64,
    frame_sum: f64,
    heartbeats: u64,
    stream: Option<(String, BTreeMap<String, f64>)>,
}

impl Window {
    /// Fold parsed diag lines in order; `now` stamps the events.
    pub fn feed(&mut self, lines: &[Value], now: u64) {
        for ev in lines {
            self.apply(ev, now);
        }
    }

    fn apply(&mut self, ev: &Value, now: u64) {
        let kind = ev["kind"].as_str().unwrap_or("");
        let msg = ev["msg"].as_str().unwrap_or("").trim();
        let num = |k: &str| ev[k].as_f64();
        if let Some(m) = ev["map"].as_str().map(clean_map).filter(|m| !m.is_empty()) {
            self.map = Some(m);
        }
        let mut push = |kind: &str, summary: String, detail: Option<String>| {
            let mut e = DiagEvent::new(kind, now, summary);
            e.detail = detail;
            e.map = self.map.clone();
            self.events.push(e);
        };
        match kind {
            "travel_failure" | "net_failure" => {
                let ty = ev["type"].as_str().unwrap_or(kind).trim().to_string();
                push("join_failure", format!("Join failed: {ty}: {msg}"), Some(ty));
            }
            "payload_refused" | "payload_rollback" | "payload_none" => {
                push("payload_error", format!("{kind}: {msg}"), Some(kind.to_string()));
            }
            "modsync_failed" | "livemods_failed" => push("mods_failed", msg.to_string(), Some(kind.to_string())),
            "stream_failed" => push("stream_failed", msg.to_string(), None),
            "payload_loaded" | "payload_offline" => {
                self.payload_version = ev["version"].as_u64().or_else(|| ev["active_version"].as_u64()).or(self.payload_version);
            }
            "boot" | "payload_boot" => {
                self.exe_base = ev["exe_base"].as_u64().filter(|b| *b != 0).or(self.exe_base);
            }
            "hitch" => {
                let ms = num("frame_ms").unwrap_or(0.0);
                self.hitches += 1;
                self.hitch_sum += ms;
                self.hitch_max = self.hitch_max.max(ms);
                self.hitch_big += u64::from(ms >= HITCH_BIG_MS);
                self.freezes += u64::from(ms >= FREEZE_MS);
            }
            "heartbeat" => {
                if let Some(ms) = num("frame_ms") {
                    self.frame_sum += ms;
                    self.heartbeats += 1;
                }
            }
            "stream_stats" => {
                let stats: BTreeMap<String, f64> =
                    STREAM_STATS.iter().filter_map(|k| Some((k.to_string(), num(k)?))).collect();
                let milestone = ev["milestone"].as_str().unwrap_or("").to_string();
                self.stream = Some((milestone, stats));
            }
            _ => {}
        }
    }

    /// Close the window: append the hitch and stream summaries. Empty windows give no events.
    pub fn finish(mut self, now: u64) -> Window {
        if self.hitches > 0 || self.heartbeats > 0 {
            let mut e = DiagEvent::new("hitches", now, format!("{} hitches, worst {:.0} ms", self.hitches, self.hitch_max));
            e.map = self.map.clone();
            let mut put = |k: &str, v: f64| {
                e.stats.insert(k.into(), (v * 10.0).round() / 10.0);
            };
            put("count", self.hitches as f64);
            put("max_ms", self.hitch_max);
            put("over_100ms", self.hitch_big as f64);
            put("over_500ms", self.freezes as f64);
            if self.hitches > 0 {
                put("mean_ms", self.hitch_sum / self.hitches as f64);
            }
            if self.heartbeats > 0 {
                put("avg_frame_ms", self.frame_sum / self.heartbeats as f64);
                put("minutes", self.heartbeats as f64 / 6.0);
            }
            // Heartbeats alone (no hitch) are not worth a report.
            if self.hitches > 0 {
                self.events.push(e);
            }
        }
        if let Some((milestone, stats)) = self.stream.take().filter(|(_, s)| s.values().any(|v| *v != 0.0)) {
            let mb = stats.get("wire_fetched_bytes").copied().unwrap_or(0.0) / 1_048_576.0;
            let mut e = DiagEvent::new("stream", now, format!("streamed {mb:.1} MB"));
            e.detail = (!milestone.is_empty()).then_some(milestone);
            e.map = self.map.clone();
            e.stats = stats;
            self.events.push(e);
        }
        self
    }
}

/// Map names arrive bare or as UE paths with URL options (`/Game/Maps/TheIsland?Name=…`).
fn clean_map(m: &str) -> String {
    let bare = m.trim().rsplit('/').next().unwrap_or("");
    bare.split('?').next().unwrap_or("").to_string()
}

/// Parse complete JSON lines; a trailing partial line is left for next time.
/// Returns the events and how many bytes were consumed.
pub fn parse_lines(buf: &[u8]) -> (Vec<Value>, usize) {
    let end = buf.iter().rposition(|&b| b == b'\n').map_or(0, |p| p + 1);
    let lines = buf[..end]
        .split(|&b| b == b'\n')
        .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
        .collect();
    (lines, end)
}

/// Read new diag bytes from `cursor`. A shrunken file (new session truncated it) restarts at 0.
pub fn read_new_diag(win64: &Path, cursor: u64) -> (Vec<Value>, u64) {
    let path = win64.join(DIAG_LOG);
    let Ok(mut f) = std::fs::File::open(&path) else { return (Vec::new(), cursor) };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = if cursor > len { 0 } else { cursor };
    // Too far behind: skip to the last MAX_READ_BYTES (stats are a sample anyway).
    let start = start.max(len.saturating_sub(MAX_READ_BYTES));
    if f.seek(SeekFrom::Start(start)).is_err() {
        return (Vec::new(), cursor);
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    if f.take(len - start).read_to_end(&mut buf).is_err() {
        return (Vec::new(), cursor);
    }
    // Jumped ahead into the middle of a line: drop up to the first newline. (A cursor we saved
    // always sits on a line start.)
    let jumped = start != cursor && start != 0;
    let skip = if jumped { buf.iter().position(|&b| b == b'\n').map_or(buf.len(), |p| p + 1) } else { 0 };
    let (lines, used) = parse_lines(&buf[skip..]);
    (lines, start + (skip + used) as u64)
}

/// Current end of the diag file (opt-in starts here: nothing older is ever sent).
pub fn diag_len(win64: &Path) -> u64 {
    std::fs::metadata(win64.join(DIAG_LOG)).map(|m| m.len()).unwrap_or(0)
}

pub fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The newest crash in this install's `Saved/Logs` that is newer than `after` (unix secs) and
/// settled (both files written, or [`crash::PAIR_WINDOW`] passed). Returns the event and its time.
pub fn new_crash(win64: &Path, after: u64, exe_base: Option<u64>, now: SystemTime) -> Option<(DiagEvent, u64)> {
    let logs = crash::logs_dir(win64)?;
    let (mut c, newest) = crash::read_latest(&logs, exe_base)?;
    let at = unix(newest);
    if at <= after {
        return None;
    }
    let settled = (c.crashstack.is_some() && c.dump.is_some())
        || now.duration_since(newest).unwrap_or(Duration::ZERO) >= crash::PAIR_WINDOW;
    if !settled {
        return None;
    }
    // Named frames where this PC has pdbscan + a matching ShooterGame.pdb; module+RVA otherwise.
    let _ = crash::symbolize_here(&mut c, win64, SYMBOL_BUDGET);
    Some((crash_event(&c, at), at))
}

/// Crash -> event: headline, exception code, frame labels. File paths are not copied.
pub fn crash_event(c: &crash::Crash, at: u64) -> DiagEvent {
    let mut e = DiagEvent::new("crash", at, c.headline());
    e.detail = c.exception_code.map(|code| format!("{code:#010X}"));
    e.frames = c.frames.iter().map(crash::Frame::label).collect();
    e.stats.insert("frames".into(), c.frames.len() as f64);
    if c.symbolized {
        e.stats.insert("symbolized".into(), 1.0);
    }
    e
}

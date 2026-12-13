//! Pure progress model for the in-game mod download panel: per-mod samples in, one
//! frame-ready view out. Fed on the game thread (2 Hz) by `super`, drawn on the
//! overlay thread. No engine calls live here, so every rule is unit-tested.
//!
//! Status values are ASE's `ModItemStatus` (ShooterGame.pdb `enum ModItemStatus`):
//! 0 IS_None, 1 IS_Ready, 2 IS_RetrieveingInfo, 3 IS_Subscribing, 4 IS_Waiting,
//! 5 IS_Installing, 6 IS_Copying, 7 IS_Failed — as returned by
//! `IOnlineSubsystem::GetModInstallStatus` (see `crate::modsync`).

use std::collections::HashMap;

use crate::tiny_overlay::{FADE_MS, HOLD_MS, SpeedMeter};

/// No byte or ready-count progress for this long while mods remain: "Stalled".
pub const STALL_MS: u64 = 30_000;
/// Below this speed an ETA is noise (same floor as the streaming panel).
const MIN_ETA_BPS: f64 = 64.0 * 1024.0;
/// Rows drawn in the panel; extra mods collapse into a "+N more" line.
pub const MAX_ROWS: usize = 7;

pub const STATUS_READY: u32 = 1;
pub const STATUS_FAILED: u32 = 7;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModSample {
    pub id: u64,
    pub status: u32,
    pub got: u64,
    pub total: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModRow {
    pub id: u64,
    pub title: String,
    pub status: u32,
    pub got: u64,
    pub total: u64,
    pub frac: Option<f32>,
    pub stalled: bool,
}

impl ModRow {
    /// Right-hand status text for the row.
    pub fn status_text(&self) -> String {
        if self.stalled {
            return "Stalled".to_string();
        }
        match self.status {
            STATUS_READY => "Ready".to_string(),
            STATUS_FAILED => "Failed".to_string(),
            2 => "Getting info…".to_string(),
            3 => "Subscribing…".to_string(),
            5 => match self.frac {
                Some(f) => format!("Installing · {:.0}%", f * 100.0),
                None => "Installing…".to_string(),
            },
            6 => "Copying…".to_string(),
            _ => "Waiting…".to_string(),
        }
    }
}

/// Everything the window needs for one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct ModView {
    pub rows: Vec<ModRow>,
    pub ready: usize,
    pub total_mods: usize,
    pub done_bytes: u64,
    pub total_bytes: Option<u64>,
    pub frac: Option<f32>,
    pub bytes_per_sec: f64,
    pub eta_s: Option<u64>,
    pub stalled: bool,
    pub finished: bool,
    pub alpha: f32,
    pub elapsed_s: u64,
    pub title: String,
}

#[derive(Clone, Debug)]
struct RowState {
    id: u64,
    status: u32,
    got: u64,
    total: u64,
    last_progress_ms: u64,
}

#[derive(Debug)]
pub struct ModProgressModel {
    rows: Vec<RowState>,
    titles: HashMap<u64, String>,
    speed: SpeedMeter,
    started_ms: u64,
    last_change_ms: u64,
    last_key: (u64, usize),
    done_at_ms: Option<u64>,
    sampled: bool,
}

impl Default for ModProgressModel {
    fn default() -> Self {
        Self::new(0)
    }
}

impl ModProgressModel {
    pub fn new(now_ms: u64) -> Self {
        Self {
            rows: Vec::new(),
            titles: HashMap::new(),
            speed: SpeedMeter::default(),
            started_ms: now_ms,
            last_change_ms: now_ms,
            last_key: (0, 0),
            done_at_ms: None,
            sampled: false,
        }
    }

    pub fn set_title(&mut self, id: u64, title: String) {
        if !title.is_empty() {
            self.titles.insert(id, title);
        }
    }

    fn is_finished(rows: &[RowState]) -> bool {
        !rows.is_empty() && rows.iter().all(|r| matches!(r.status, STATUS_READY | STATUS_FAILED))
    }

    /// Feed one game-thread sample batch. Rows appear in first-seen order.
    pub fn update(&mut self, now_ms: u64, samples: &[ModSample]) {
        if !self.sampled {
            self.sampled = true;
            self.started_ms = now_ms;
            self.last_change_ms = now_ms;
        }
        for s in samples {
            if s.id == 0 {
                continue;
            }
            match self.rows.iter_mut().find(|r| r.id == s.id) {
                Some(r) => {
                    if s.got > r.got || (s.status == STATUS_READY && r.status != STATUS_READY) {
                        r.last_progress_ms = now_ms;
                    }
                    r.status = s.status;
                    r.got = s.got;
                    r.total = s.total;
                }
                None => self.rows.push(RowState { id: s.id, status: s.status, got: s.got, total: s.total, last_progress_ms: now_ms }),
            }
        }
        let done: u64 = self.rows.iter().map(|r| r.got).sum();
        let ready = self.rows.iter().filter(|r| r.status == STATUS_READY).count();
        if (done, ready) != self.last_key {
            self.last_key = (done, ready);
            self.last_change_ms = now_ms;
        }
        self.speed.push(now_ms, done);
        if Self::is_finished(&self.rows) {
            if self.done_at_ms.is_none() {
                self.done_at_ms = Some(now_ms);
            }
        } else {
            self.done_at_ms = None;
        }
    }

    /// Rows learned about but not in the latest batch are dropped once the batch
    /// has finished (an empty id list mid-install just means "no data yet").
    pub fn view(&self, now_ms: u64) -> Option<ModView> {
        if self.rows.is_empty() {
            return None;
        }
        let finished = self.done_at_ms.is_some();
        let alpha = match self.done_at_ms {
            None => 1.0,
            Some(t) => {
                let since = now_ms.saturating_sub(t);
                if since >= HOLD_MS + FADE_MS {
                    return None;
                }
                if since <= HOLD_MS { 1.0 } else { 1.0 - (since - HOLD_MS) as f32 / FADE_MS as f32 }
            }
        };
        let stalled = !finished
            && self.sampled
            && now_ms.saturating_sub(self.last_change_ms) >= STALL_MS
            && now_ms.saturating_sub(self.started_ms) >= STALL_MS;
        let done_bytes: u64 = self.rows.iter().map(|r| r.got).sum();
        let all_totals = self.rows.iter().all(|r| r.total > 0);
        let total_bytes = all_totals.then(|| self.rows.iter().map(|r| r.total).sum::<u64>()).filter(|&t| t > 0);
        let frac = match (finished, total_bytes) {
            (true, _) => Some(1.0),
            (false, Some(t)) => Some((done_bytes as f64 / t as f64).min(0.99) as f32),
            (false, None) => None,
        };
        let bps = if finished { 0.0 } else { self.speed.bytes_per_sec() };
        let eta_s = match total_bytes {
            Some(t) if !finished && done_bytes < t && bps >= MIN_ETA_BPS => Some(((t - done_bytes) as f64 / bps).ceil() as u64),
            _ => None,
        };
        let ready = self.rows.iter().filter(|r| r.status == STATUS_READY).count();
        let any_failed = self.rows.iter().any(|r| r.status == STATUS_FAILED);
        let mut rows: Vec<ModRow> = self
            .rows
            .iter()
            .map(|r| {
                let row_frac = match (r.status, r.total) {
                    (STATUS_READY, _) => Some(1.0),
                    (_, t) if t > 0 => Some((r.got as f64 / t as f64).min(0.99) as f32),
                    _ => None,
                };
                ModRow {
                    id: r.id,
                    title: self.titles.get(&r.id).cloned().unwrap_or_else(|| format!("#{}", r.id)),
                    status: r.status,
                    got: r.got,
                    total: r.total,
                    frac: row_frac,
                    stalled: stalled && !matches!(r.status, STATUS_READY | STATUS_FAILED),
                }
            })
            .collect();
        // Active mods first (stable within each group).
        rows.sort_by_key(|r| matches!(r.status, STATUS_READY));
        let title = if finished {
            if any_failed && ready == 0 { "Mod download failed".to_string() } else { "Mods ready".to_string() }
        } else if stalled {
            "Mod download stalled".to_string()
        } else {
            "Installing mods".to_string()
        };
        Some(ModView {
            rows,
            ready,
            total_mods: self.rows.len(),
            done_bytes,
            total_bytes,
            frac,
            bytes_per_sec: bps,
            eta_s,
            stalled,
            finished,
            alpha: alpha.clamp(0.0, 1.0),
            elapsed_s: now_ms.saturating_sub(self.started_ms) / 1000,
            title,
        })
    }
}

/// The native "Installing N Mods" text is hidden only while our panel is on
/// screen for a live install and the user has the panel enabled.
pub fn should_hide_native(enabled: bool, panel_active: bool) -> bool {
    enabled && panel_active
}

/// Decimal bytes (Jon's reporting units): KB below 1 MB, MB below 1 GB, then GB.
pub fn fmt_bytes(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        let gb = bytes as f64 / 1e9;
        let mut s = format!("{gb:.2}");
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
        format!("{s} GB")
    } else if bytes >= 1_000_000 {
        let mb = bytes as f64 / 1e6;
        if mb.fract() == 0.0 { format!("{mb:.0} MB") } else { format!("{mb:.1} MB") }
    } else if bytes >= 1_000 {
        format!("{} KB", bytes / 1_000)
    } else {
        format!("{bytes} B")
    }
}

pub fn fmt_speed(bytes_per_sec: f64) -> String {
    if bytes_per_sec >= 1e6 {
        format!("{:.1} MB/s", bytes_per_sec / 1e6)
    } else if bytes_per_sec >= 1e3 {
        format!("{:.1} KB/s", bytes_per_sec / 1e3)
    } else {
        "0 KB/s".to_string()
    }
}

/// Left caption under the overall bar.
pub fn overall_captions(v: &ModView) -> (String, String) {
    let left = match (v.total_bytes, v.frac) {
        (Some(t), Some(f)) => format!(
            "{} / {} mods · {} / {} · {:.0}%",
            v.ready,
            v.total_mods,
            fmt_bytes(v.done_bytes),
            fmt_bytes(t.max(v.done_bytes)),
            f * 100.0
        ),
        _ => format!("{} / {} mods · {} downloaded", v.ready, v.total_mods, fmt_bytes(v.done_bytes)),
    };
    let right = if v.finished {
        "Done".to_string()
    } else if v.stalled {
        format!("Stalled · no progress for {}s", STALL_MS / 1000)
    } else {
        let speed = fmt_speed(v.bytes_per_sec);
        match v.eta_s {
            Some(eta) => format!("{speed}  ·  {} left", crate::tiny_overlay::fmt_duration(eta)),
            None if v.frac.is_some() && v.done_bytes > 0 && v.total_bytes.is_some_and(|t| v.done_bytes >= t) => {
                format!("{speed}  ·  almost done")
            }
            _ => speed,
        }
    };
    (left, right)
}

/// Union of engine-reported and prefetched mod ids, first-seen order, no zeros.
pub fn union_ids(engine: &[u64], offered: &[u64]) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::new();
    for &id in engine.iter().chain(offered) {
        if id != 0 && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

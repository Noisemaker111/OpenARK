//! Tiny's top strip while joining a server: which step (Connect › Mods › Map › World), the
//! bytes this step read, where they came from (local cache vs Steam), download speed and ETA.
//! It replaces `join_overlay`'s pill whenever the Tiny panel runs (`owns_join_strip`).
//!
//! Bytes are the stream VFS counters, so the bar tracks bytes, not files. A step's expected
//! size is what it read last time in `stage-sizes.json`: `mods:<server>` and `world:<map>` are
//! recorded here, `map:<map>` by the stage machine. The expected size is read once when the
//! step starts, so the total shown never moves. With no record the bar is indeterminate.

use super::{Counters, FADE_MS, Progress, SpeedMeter, StageSizes, amount_caption, fmt_duration, fmt_mb, progress};
use crate::join_overlay::JoinPhase;

/// What the strip reads from `join_overlay` each frame (`join_overlay::snapshot`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinSnapshot {
    pub phase: JoinPhase,
    /// Server address, or the last handshake note (`Server accepted connection`).
    pub target: String,
    /// Clean map name (`TheIsland`), empty until the map is known.
    pub map: String,
    pub started_ms: u64,
    /// Set once the join finished or failed; the strip fades out toward it.
    pub hide_at_ms: Option<u64>,
}

pub const STEP_LABELS: [&str; 4] = ["Connect", "Mods", "Map", "World"];

/// Step index (0..4) of a join phase; `None` for idle and failed.
pub fn step_of(phase: &JoinPhase) -> Option<usize> {
    match phase {
        JoinPhase::QueryingServer | JoinPhase::UpdatingPatch | JoinPhase::Connecting | JoinPhase::SigningSteamTicket => Some(0),
        JoinPhase::DownloadingMods { .. } | JoinPhase::LoadingMods { .. } => Some(1),
        JoinPhase::LoadingMap => Some(2),
        JoinPhase::Spawning => Some(3),
        JoinPhase::Idle | JoinPhase::Failed { .. } => None,
    }
}

/// Bytes the current step read through the stream VFS.
#[derive(Clone, Debug, PartialEq)]
pub struct StepBytes {
    pub progress: Progress,
    pub from_disk: u64,
    pub from_steam: u64,
    /// Steam wire bytes per second (0 when everything comes from the cache).
    pub net_bps: f64,
}

/// One strip frame.
#[derive(Clone, Debug, PartialEq)]
pub struct StripView {
    pub step: usize,
    pub failed: bool,
    pub finished: bool,
    pub title: String,
    /// Right of the stepper: server and map.
    pub context: String,
    pub elapsed_s: u64,
    pub step_elapsed_s: u64,
    /// `None` while connecting (nothing streams yet) and while Workshop mods download.
    pub bytes: Option<StepBytes>,
    /// Whole join so far: `(bytes read, of which from Steam)`.
    pub total: (u64, u64),
    /// `(ready, total, MB)` while Steam Workshop downloads the server's mods.
    pub mod_sync: Option<(usize, usize, u64)>,
    /// What the connect step is doing, or why the join failed.
    pub note: String,
    pub alpha: f32,
}

/// Per-step byte bookkeeping across frames.
#[derive(Debug, Default)]
pub struct JoinTracker {
    step: Option<usize>,
    /// Map key the current step belongs to (a new map restarts the map step).
    map_key: Option<String>,
    server: String,
    step_start_ms: u64,
    /// Counters when this join was first seen (whole-join totals).
    join_base: Option<Counters>,
    /// `JoinSnapshot::started_ms` of the join being tracked.
    join_started: Option<u64>,
    base: Counters,
    last: Counters,
    /// Counters at the moment the step finished or failed (bytes stop moving).
    frozen: Option<(Counters, u64)>,
    read: SpeedMeter,
    net: SpeedMeter,
    /// This step's expected bytes, read once when it starts.
    expected: Option<u64>,
}

fn is_address(t: &str) -> bool {
    !t.is_empty() && !t.contains(' ')
}

fn map_key_of(map: &str) -> Option<String> {
    (!map.is_empty()).then(|| super::map_key_of_name(map))
}

impl JoinTracker {
    fn used(&self) -> Counters {
        let end = self.frozen.map_or(self.last, |(c, _)| c);
        Counters {
            served: end.served.saturating_sub(self.base.served),
            from_origin: end.from_origin.saturating_sub(self.base.from_origin),
            network: end.network.saturating_sub(self.base.network),
        }
    }

    /// Size-record key of the step this tracker is on (map steps are recorded by the stage machine).
    fn record_key(&self) -> Option<String> {
        match (self.step, &self.map_key) {
            (Some(1), _) if !self.server.is_empty() => Some(format!("mods:{}", self.server)),
            (Some(3), Some(k)) => Some(format!("world:{k}")),
            _ => None,
        }
    }

    fn expected_key(&self) -> Option<String> {
        match (self.step, &self.map_key) {
            (Some(2), Some(k)) => Some(format!("map:{k}")),
            _ => self.record_key(),
        }
    }

    /// Freezes the step's bytes; a finished step (not a failed one) records its size.
    fn freeze(&mut self, now_ms: u64, record: bool, sizes: &mut StageSizes) -> bool {
        if self.frozen.is_some() {
            return false;
        }
        self.frozen = Some((self.last, now_ms));
        let used = self.used();
        match self.record_key() {
            Some(key) if record => {
                sizes.record(&key, used.served, now_ms.saturating_sub(self.step_start_ms));
                true
            }
            _ => false,
        }
    }

    /// One frame: newest join snapshot and stream counters. Returns true when `sizes` changed.
    pub fn update(&mut self, now_ms: u64, snap: Option<&JoinSnapshot>, c: Counters, sizes: &mut StageSizes) -> bool {
        self.last = c;
        let Some(s) = snap else {
            *self = Self { last: c, ..Self::default() };
            return false;
        };
        if self.join_started != Some(s.started_ms) {
            // A new join (or a retry after a failure) starts from zero.
            *self = Self { last: c, join_started: Some(s.started_ms), ..Self::default() };
        }
        if self.frozen.is_some() && s.hide_at_ms.is_none() && !matches!(s.phase, JoinPhase::Failed { .. }) {
            self.frozen = None; // a hide was cancelled (the same step resumed)
        }
        if is_address(&s.target) {
            self.server = s.target.clone();
        }
        self.join_base.get_or_insert(c);
        if matches!(s.phase, JoinPhase::Failed { .. }) {
            return self.freeze(now_ms, false, sizes);
        }
        let step = step_of(&s.phase);
        let map_key = if step >= Some(2) { map_key_of(&s.map) } else { None };
        let mut dirty = false;
        if step != self.step || (step >= Some(2) && map_key.is_some() && map_key != self.map_key) {
            if self.step.is_some() {
                dirty |= self.freeze(now_ms, true, sizes);
            }
            let (server, join_base, join_started) = (std::mem::take(&mut self.server), self.join_base, self.join_started);
            *self = Self { step, map_key, server, join_base, join_started, step_start_ms: now_ms, base: c, last: c, ..Self::default() };
            self.expected = self.expected_key().and_then(|k| sizes.expected(&k));
        }
        if s.hide_at_ms.is_some() {
            // Hiding: in the world (a full step worth recording) or back at the menu (not).
            dirty |= self.freeze(now_ms, matches!(s.phase, JoinPhase::Spawning), sizes);
        } else {
            let used = self.used();
            self.read.push(now_ms, used.served);
            self.net.push(now_ms, used.network);
        }
        dirty
    }

    pub fn view(&self, now_ms: u64, snap: Option<&JoinSnapshot>) -> Option<StripView> {
        let s = snap?;
        let failed = matches!(s.phase, JoinPhase::Failed { .. });
        let step = step_of(&s.phase).or(self.step).unwrap_or(0);
        let finished = s.hide_at_ms.is_some() && matches!(s.phase, JoinPhase::Spawning);
        let alpha = s.hide_at_ms.map_or(1.0, |t| (t.saturating_sub(now_ms) as f32 / FADE_MS as f32).min(1.0));
        let map_name = map_key_of(&s.map).map(|k| super::map_display_name(&k));
        let map_or = |fallback: &str| map_name.clone().unwrap_or_else(|| fallback.to_string());
        let title = match &s.phase {
            JoinPhase::QueryingServer => "Finding the server".to_string(),
            JoinPhase::UpdatingPatch => "Updating OpenARK".to_string(),
            JoinPhase::Connecting => "Connecting to the server".to_string(),
            JoinPhase::SigningSteamTicket => "Signing in with Steam".to_string(),
            JoinPhase::DownloadingMods { ready, total, .. } => format!("Downloading mods  {ready}/{total}"),
            JoinPhase::LoadingMods { mod_count: 0 } => "Loading the server's mods".to_string(),
            JoinPhase::LoadingMods { mod_count } => format!("Loading {mod_count} mods"),
            JoinPhase::LoadingMap => format!("Loading {}", map_or("the map")),
            JoinPhase::Spawning if finished => format!("Welcome to {}", map_or("the world")),
            JoinPhase::Spawning => format!("Spawning into {}", map_or("the world")),
            JoinPhase::Failed { reason } => format!("Join failed: {reason}"),
            JoinPhase::Idle => return None,
        };
        let note = match &s.phase {
            JoinPhase::QueryingServer => "Reading server info and mod list",
            JoinPhase::UpdatingPatch => "Verifying the signed update",
            JoinPhase::Connecting => "Network handshake",
            JoinPhase::SigningSteamTicket => "Sending the Steam auth ticket",
            JoinPhase::Failed { .. } => "Back to the menu",
            _ => "",
        };
        let context = [Some(self.server.clone()).filter(|x| !x.is_empty()), map_name].into_iter().flatten().collect::<Vec<_>>().join("  ·  ");
        let mod_sync = match s.phase {
            JoinPhase::DownloadingMods { ready, total, mb } => Some((ready, total, mb)),
            _ => None,
        };
        let streams = step >= 1 && mod_sync.is_none() && !failed && self.step == Some(step);
        let bytes = streams.then(|| {
            let used = self.used();
            let expected = self.expected;
            let done = self.frozen.is_some();
            let bps = if done { 0.0 } else { self.read.bytes_per_sec() };
            let from_steam = used.from_origin.min(used.served);
            StepBytes {
                progress: progress(used.served, from_steam, expected, bps, finished),
                from_disk: used.served - from_steam,
                from_steam,
                net_bps: if done { 0.0 } else { self.net.bytes_per_sec() },
            }
        });
        let step_end = self.frozen.map_or(now_ms, |(_, t)| t);
        let (end, jb) = (self.frozen.map_or(self.last, |(c, _)| c), self.join_base.unwrap_or_default());
        let served = end.served.saturating_sub(jb.served);
        let total = (served, end.from_origin.saturating_sub(jb.from_origin).min(served));
        Some(StripView {
            step,
            failed,
            finished,
            title,
            context,
            elapsed_s: step_end.saturating_sub(s.started_ms) / 1000,
            step_elapsed_s: if self.step == Some(step) { step_end.saturating_sub(self.step_start_ms) / 1000 } else { 0 },
            bytes,
            total,
            mod_sync,
            note: note.to_string(),
            alpha: alpha.clamp(0.0, 1.0),
        })
    }
}

impl StripView {
    /// This frame as the slim top strip (`ministrip.rs`), for when the map is already up.
    pub fn compact_view(&self) -> super::View {
        let progress = self.bytes.as_ref().map_or_else(|| progress(0, 0, None, 0.0, self.finished), |b| b.progress.clone());
        super::View {
            stage_index: self.step,
            map_name: None,
            title: self.title.clone(),
            progress,
            elapsed_s: self.elapsed_s,
            now_path: None,
            finished: self.finished,
            alpha: self.alpha,
            compact: true,
        }
    }
}

/// Bar fill for the strip: bytes, mods ready, or indeterminate while connecting.
pub fn strip_frac(v: &StripView) -> Option<f32> {
    if v.failed || v.finished {
        return Some(1.0);
    }
    match (&v.bytes, v.mod_sync) {
        (Some(b), _) => b.progress.frac,
        (None, Some((ready, total, _))) if total > 0 => Some((ready as f32 / total as f32).min(0.99)),
        _ => None,
    }
}

fn mb_per_s(bps: f64) -> String {
    format!("{:.1} MB/s", bps / 1_048_576.0)
}

/// The left and right text under the strip's bar.
pub fn strip_captions(v: &StripView) -> (String, String) {
    let disk_pct = |done: u64, steam: u64| if done == 0 { 0.0 } else { ((done - steam.min(done)) as f64 * 100.0 / done as f64).round() };
    if v.finished {
        let (done, steam) = v.total;
        let left = format!("{} read  ·  {:.0}% from disk", fmt_mb(done), disk_pct(done, steam));
        return (left, format!("Steam {}  ·  joined in {}", fmt_mb(steam), fmt_duration(v.elapsed_s)));
    }
    if let Some(b) = &v.bytes {
        let p = &b.progress;
        let left = amount_caption(p, false, "read");
        let mut parts = Vec::new();
        if p.done > 0 {
            parts.push(format!("disk {} ({:.0}%)", fmt_mb(b.from_disk), disk_pct(p.done, b.from_steam)));
            parts.push(format!("Steam {}", fmt_mb(b.from_steam)));
        }
        parts.push(if b.net_bps > 0.0 { format!("↓ {}", mb_per_s(b.net_bps)) } else { format!("read {}", mb_per_s(p.bytes_per_sec)) });
        match (p.eta_s, p.expected) {
            (Some(eta), _) => parts.push(format!("{} left", fmt_duration(eta))),
            (None, Some(e)) if p.done >= e => parts.push("almost done".to_string()),
            _ => {}
        }
        return (left, parts.join("  ·  "));
    }
    if let Some((ready, total, mb)) = v.mod_sync {
        return (format!("{ready} of {total} mods ready"), format!("{mb} MB from Steam Workshop"));
    }
    let clock = if v.failed { String::new() } else { fmt_duration(v.step_elapsed_s) };
    (v.note.clone(), clock)
}

//! One-shot replays of the diag tail (`game status`, `game crash`) and resuming a live
//! follow from where the running session already is (`game join`).

use super::{read_breadcrumb, Snapshot, Stage, Watch, WatchConfig, DIAG_LOG, TAIL_BYTES};
use serde_json::Value;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

/// Crash files may land a moment before the session's first diag line is stamped.
const SINCE_SLACK: Duration = Duration::from_secs(5);

/// One-shot status from the files on disk: replay the diag tail through the
/// same model [`Watch::poll`] uses. `running`/`pid` come from the process list.
pub fn snapshot_from_files(cfg: &WatchConfig, pid: Option<u32>, running: bool) -> Snapshot {
    let Some(mut w) = Watch::resume(cfg, pid, running) else {
        // Nothing ever ran from this folder (or no logs yet): still surface a
        // leftover crash breadcrumb so a dead install explains itself.
        let mut s = Snapshot::idle();
        if let Some(reason) = read_breadcrumb(&cfg.win64) {
            s.stage = Stage::Closed;
            s.line = "ARK closed.".into();
            s.detail = Some(format!("Last step before closing: {reason}"));
            s.next_step = Some("Launch again. If it keeps crashing, run `OpenARK.exe logs`.".into());
        }
        return s;
    };
    w.poll(super::Poll { running, exit_code: None }, Instant::now())
}

impl Watch {
    /// Replay the current session from the diag tail, then keep following from the
    /// file's end (later [`Watch::poll`]s read only new lines). Crash files count from
    /// the session start. `None` when there is no diag tail and ARK is not running.
    pub fn resume(cfg: &WatchConfig, pid: Option<u32>, running: bool) -> Option<Watch> {
        let (events, age) = tail_events(&cfg.win64.join(DIAG_LOG));
        if events.is_empty() && !running {
            return None;
        }
        let now = Instant::now();
        let mut w = Watch::new(cfg.clone(), pid, None, None);
        if events.is_empty() {
            return Some(w); // running, no word from the payload yet: Starting
        }
        let start = session_start(&events);
        let t0 = events[start]["t_ms"].as_u64().unwrap_or(0);
        let t1 = events.last().and_then(|e| e["t_ms"].as_u64()).unwrap_or(t0);
        let span = Duration::from_millis(t1.saturating_sub(t0));
        // Anchor the replay so ages line up with the file's mtime.
        w.started_at = now.checked_sub(age + span).unwrap_or(now);
        w.last_diag_at = now.checked_sub(age).unwrap_or(now);
        w.last_progress_at = w.last_diag_at;
        let session_start = SystemTime::now().checked_sub(age + span + SINCE_SLACK).unwrap_or(SystemTime::UNIX_EPOCH);
        w.set_since(session_start);
        for ev in &events[start..] {
            w.apply(ev, w.last_diag_at);
        }
        if running {
            w.saw_diag = true;
        } else {
            w.closed = true;
        }
        Some(w)
    }
}

/// Index of this session's first line: its last payload-start marker (or 0 when the tail
/// has none / predates them). A hot-swap (`payload_hotswapped`) stays in the same session.
pub(super) fn session_start(events: &[Value]) -> usize {
    events
        .iter()
        .rposition(|e| matches!(e["kind"].as_str(), Some("payload_loaded" | "payload_offline" | "payload_none")))
        .unwrap_or(0)
}

/// Last lines of the diag file as JSON values, plus the file's age.
pub(super) fn tail_events(path: &Path) -> (Vec<Value>, Duration) {
    let Ok(mut f) = File::open(path) else { return (Vec::new(), Duration::ZERO) };
    let Ok(meta) = f.metadata() else { return (Vec::new(), Duration::ZERO) };
    let len = meta.len();
    let age = meta
        .modified()
        .ok()
        .and_then(|m| SystemTime::now().duration_since(m).ok())
        .unwrap_or_default();
    let start = len.saturating_sub(TAIL_BYTES);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return (Vec::new(), age);
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return (Vec::new(), age);
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 {
        lines.remove(0); // partial line at the cut
    }
    let events = lines
        .iter()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    (events, age)
}

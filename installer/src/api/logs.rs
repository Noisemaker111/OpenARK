//! `logs` and `stream-stats`: read the payload's files in `<install>/ShooterGame/Binaries/Win64/`
//! (`ark-render.log`, and `ark-render-diag.jsonl` written by `ark-render` `diag::event`:
//! one JSON object per line with `t_ms`, `tid`, `kind`, `msg` + extra fields).

use super::{paths, Arg, Command, Ctx};
use crate::patcher::inspect_status;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub const PAYLOAD_LOG: &str = "ark-render.log";
pub const DIAG_LOG: &str = "ark-render-diag.jsonl";
/// Never scan more than this from the end of a log.
const MAX_SCAN: u64 = 64 << 20;
const BLOCK: u64 = 256 << 10;

/// Walk `path` backwards line by line (newest first) until `visit` returns false or `MAX_SCAN`.
pub fn scan_back(path: &Path, mut visit: impl FnMut(&str) -> bool) -> std::io::Result<()> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let floor = len.saturating_sub(MAX_SCAN);
    let mut end = len;
    let mut carry: Vec<u8> = Vec::new();
    while end > floor {
        let start = end.saturating_sub(BLOCK).max(floor);
        let mut buf = vec![0u8; (end - start) as usize];
        f.seek(SeekFrom::Start(start))?;
        f.read_exact(&mut buf)?;
        buf.extend_from_slice(&carry);
        let mut lines: Vec<&[u8]> = buf.split(|&b| b == b'\n').collect();
        // The first piece may be a partial line unless we reached the scan floor.
        let head = if start > floor { lines.remove(0).to_vec() } else { Vec::new() };
        for line in lines.iter().rev() {
            let s = String::from_utf8_lossy(line);
            let s = s.trim_end_matches('\r');
            if !s.trim().is_empty() && !visit(s) {
                return Ok(());
            }
        }
        carry = head;
        end = start;
    }
    Ok(())
}

/// Last `n` lines, oldest first.
pub fn tail_lines(path: &Path, n: usize) -> Vec<String> {
    let mut out = Vec::new();
    if n > 0 {
        let _ = scan_back(path, |l| {
            out.push(l.to_string());
            out.len() < n
        });
    }
    out.reverse();
    out
}

fn modified(path: &Path) -> Option<SystemTime> {
    path.metadata().and_then(|m| m.modified()).ok()
}

fn age_secs(path: &Path) -> Option<u64> {
    SystemTime::now().duration_since(modified(path)?).ok().map(|d| d.as_secs())
}

/// The `Win64/` to read: `--tiny`/`--full`, else whichever install wrote its payload log last.
pub(super) fn pick_win64(ctx: &Ctx, tiny: bool, full: bool) -> Result<PathBuf, String> {
    let st = inspect_status(&ctx.cfg, ctx.game);
    let (t, f) = (paths::tiny_win64(&st), paths::full_win64(&st));
    let chosen = match (tiny, full) {
        (true, true) => return Err("Pick --tiny or --full, not both.".into()),
        (true, false) => t,
        (false, true) => f,
        _ => [t, f].into_iter().flatten().max_by_key(|w| {
            [PAYLOAD_LOG, DIAG_LOG].iter().filter_map(|n| modified(&w.join(n))).max()
        }),
    };
    chosen.ok_or_else(|| "No OpenARK install found (run `OpenARK.exe status`).".into())
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct LogsArgs {
    pub tail: Option<u64>,
    pub tiny: bool,
    pub full: bool,
}

#[derive(Serialize)]
pub struct LogsOut {
    pub dir: PathBuf,
    pub log_path: PathBuf,
    pub log_age_secs: Option<u64>,
    pub log: Vec<String>,
    pub diag_path: PathBuf,
    pub diag_age_secs: Option<u64>,
    /// Newest diag events, oldest first (unparseable lines kept as strings).
    pub events: Vec<Value>,
}

pub struct Logs;
impl Command for Logs {
    type Args = LogsArgs;
    type Output = LogsOut;
    const NAME: &'static str = "logs";
    const SUMMARY: &'static str = "Tail of the payload log (ark-render.log) and diag events (ark-render-diag.jsonl)";
    const ARGS: &'static [Arg] = &[
        Arg::number("tail", "Lines/events to return (default 40)"),
        Arg::flag("tiny", "Read the Tiny install's logs"),
        Arg::flag("full", "Read the full install's logs"),
    ];
    fn run(ctx: &Ctx, a: LogsArgs) -> Result<LogsOut, String> {
        let dir = pick_win64(ctx, a.tiny, a.full)?;
        let n = a.tail.unwrap_or(40).min(5000) as usize;
        let (log_path, diag_path) = (dir.join(PAYLOAD_LOG), dir.join(DIAG_LOG));
        let events = tail_lines(&diag_path, n)
            .into_iter()
            .map(|l| serde_json::from_str(&l).unwrap_or(Value::String(l)))
            .collect();
        Ok(LogsOut {
            log: tail_lines(&log_path, n),
            log_age_secs: age_secs(&log_path),
            diag_age_secs: age_secs(&diag_path),
            dir,
            log_path,
            diag_path,
            events,
        })
    }
}

#[derive(Serialize)]
pub struct StreamStatsOut {
    pub diag_path: PathBuf,
    pub diag_age_secs: Option<u64>,
    pub game_running: bool,
    /// Latest `stream_stats` event (stream milestone counters).
    pub stream_stats: Option<Value>,
    /// Latest `heartbeat` event (10 s frame and thread telemetry).
    pub heartbeat: Option<Value>,
}

/// Newest event of each kind in `kinds` (stops scanning once all are found).
pub fn latest_events(path: &Path, kinds: &[&str]) -> Vec<Option<Value>> {
    let mut found: Vec<Option<Value>> = vec![None; kinds.len()];
    let _ = scan_back(path, |line| {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if let Some(i) = kinds.iter().position(|k| v["kind"] == *k) {
                if found[i].is_none() {
                    found[i] = Some(v);
                }
            }
        }
        found.iter().any(Option::is_none)
    });
    found
}

pub struct StreamStats;
impl Command for StreamStats {
    type Args = LogsArgs;
    type Output = StreamStatsOut;
    const NAME: &'static str = "stream-stats";
    const SUMMARY: &'static str = "Latest stream_stats and heartbeat diag events as JSON";
    const ARGS: &'static [Arg] = &[
        Arg::flag("tiny", "Read the Tiny install (default when Tiny wrote last)"),
        Arg::flag("full", "Read the full install"),
    ];
    fn run(ctx: &Ctx, a: LogsArgs) -> Result<StreamStatsOut, String> {
        let dir = pick_win64(ctx, a.tiny, a.full)?;
        let diag_path = dir.join(DIAG_LOG);
        let mut found = latest_events(&diag_path, &["stream_stats", "heartbeat"]).into_iter();
        Ok(StreamStatsOut {
            diag_age_secs: age_secs(&diag_path),
            game_running: crate::steam::process_running(ctx.game.exe_name()),
            stream_stats: found.next().flatten(),
            heartbeat: found.next().flatten(),
            diag_path,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_back_finds_latest_events_across_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(DIAG_LOG);
        let mut body = String::new();
        body.push_str("{\"kind\":\"stream_stats\",\"n\":1}\n");
        for i in 0..20_000 {
            body.push_str(&format!("{{\"kind\":\"heartbeat\",\"i\":{i},\"pad\":\"{}\"}}\r\n", "x".repeat(20)));
        }
        body.push_str("not json\n");
        std::fs::write(&p, body).unwrap();
        let got = latest_events(&p, &["stream_stats", "heartbeat"]);
        assert_eq!(got[0].as_ref().unwrap()["n"], 1);
        assert_eq!(got[1].as_ref().unwrap()["i"], 19_999);
        let tail = tail_lines(&p, 2);
        assert_eq!(tail.len(), 2);
        assert!(tail[0].contains("\"i\":19999") && tail[1] == "not json");
        assert!(tail_lines(&dir.path().join("missing"), 5).is_empty());
    }
}

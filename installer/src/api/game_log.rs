//! `game log [--since <utc|10m>] [--until <utc>] [--grep a|b] [--diag] [--tail N]`: the live game's
//! payload log (or diag events) for the current session, every line stamped with ISO UTC.
//!
//! Workers located the Tiny `Win64/ark-render.log` by hand (`find $LOCALAPPDATA -maxdepth 4`, 35 s;
//! a `find /c/Users -maxdepth 6` that hit the 120 s limit), then turned its relative `[+Nms]`
//! stamps into wall clock from the file mtime (rows C-04, C-26, C-61, C-79, D3). Facts this uses:
//! - Both files append across game starts (measured Dec 14: one Tiny `ark-render.log` held 13,474
//!   lines from many starts, `HITCH #1` several times). Log lines are `[+<ms since attach>ms] ...`,
//!   diag rows carry `t_ms`; the clock restarts at each attach (game start or a live payload swap),
//!   so a drop in the stamp starts a new session.
//! - The last line was written at the file's mtime, so `start = mtime - last_ms` puts every line of
//!   the newest session on the wall clock (within one write, a few ms).

use super::logs::{pick_win64, DIAG_LOG, PAYLOAD_LOG};
use super::{Arg, Command, Ctx};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// `2026-12-14T18:55:12.345Z` for unix ms.
pub fn iso_utc(ms: i64) -> String {
    let (days, rem) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (h, mi, s, milli) = (rem / 3_600_000, rem / 60_000 % 60, rem / 1000 % 60, rem % 1000);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{milli:03}Z")
}

/// `10m`/`2h`/`30s`/`1d` before `now_ms`, or an ISO UTC time (`2026-12-14T18:00`, seconds and `Z`
/// optional; a time without a zone is UTC), or unix seconds.
pub fn parse_when(s: &str, now_ms: i64) -> Result<i64, String> {
    let s = s.trim();
    let bad = || format!("not a time: {s:?} (use 10m, 2h, 1d, 2026-12-14T18:00:00Z or unix seconds)");
    if let Some(unit) = s.chars().last().filter(|c| "smhd".contains(*c)) {
        if let Ok(n) = s[..s.len() - 1].parse::<f64>() {
            let mult = match unit { 's' => 1e3, 'm' => 6e4, 'h' => 3.6e6, _ => 8.64e7 };
            return Ok(now_ms - (n * mult) as i64);
        }
    }
    if s.len() == 10 && s.bytes().all(|b| b.is_ascii_digit()) {
        return s.parse::<i64>().map(|v| v * 1000).map_err(|_| bad());
    }
    let t = s.trim_end_matches('Z');
    let (date, time) = t.split_once(['T', ' ']).unwrap_or((t, "00:00:00"));
    let dp: Vec<i64> = date.split('-').map(|p| p.parse().map_err(|_| bad())).collect::<Result<_, _>>()?;
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let tp: Vec<i64> = hms.split(':').map(|p| p.parse().map_err(|_| bad())).collect::<Result<_, _>>()?;
    if dp.len() != 3 || tp.is_empty() || tp.len() > 3 {
        return Err(bad());
    }
    let ms_frac: i64 = format!("{frac:0<3}")[..3].parse().map_err(|_| bad())?;
    let secs = days_from_civil(dp[0], dp[1], dp[2]) * 86_400 + tp[0] * 3600 + tp.get(1).unwrap_or(&0) * 60 + tp.get(2).unwrap_or(&0);
    Ok(secs * 1000 + ms_frac)
}

/// `[+   1234ms] text` -> (1234, "text").
pub fn split_stamp(line: &str) -> Option<(i64, &str)> {
    let rest = line.strip_prefix("[+")?;
    let (num, text) = rest.split_once("ms]")?;
    Some((num.trim().parse().ok()?, text.trim_start()))
}

/// Case-insensitive `a|b|c` substring match (empty pattern matches everything).
pub fn grep_matches(line: &str, pat: &str) -> bool {
    let l = line.to_ascii_lowercase();
    pat.is_empty() || pat.split('|').filter(|p| !p.is_empty()).any(|p| l.contains(&p.to_ascii_lowercase()))
}

fn mtime_ms(p: &Path) -> Option<i64> {
    let t = p.metadata().ok()?.modified().ok()?;
    Some(t.duration_since(UNIX_EPOCH).ok()?.as_millis() as i64)
}

/// The newest session's lines as `(relative ms, line)`, oldest first: everything after the last
/// drop in the stamp (lines without a stamp keep the one before them).
pub fn current_session(text: &str, diag: bool) -> Vec<(i64, String)> {
    let mut out: Vec<(i64, String)> = Vec::new();
    let mut last = i64::MIN;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let ms = if diag {
            serde_json::from_str::<Value>(line).ok().and_then(|v| v["t_ms"].as_i64())
        } else {
            split_stamp(line).map(|(ms, _)| ms)
        };
        let Some(ms) = ms.or((last != i64::MIN).then_some(last)) else { continue };
        if ms < last {
            out.clear();
        }
        last = ms;
        out.push((ms, line.to_string()));
    }
    out
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct GameLogArgs {
    pub since: Option<String>,
    pub until: Option<String>,
    pub grep: Option<String>,
    pub tail: Option<u64>,
    pub diag: bool,
    pub tiny: bool,
    pub full: bool,
}

#[derive(Serialize)]
pub struct GameLogOut {
    pub path: PathBuf,
    /// Wall-clock start of the current session (ISO UTC).
    pub session_start: String,
    pub game_running: bool,
    /// `<ISO UTC>  <line>`, oldest first.
    pub lines: Vec<String>,
    pub matched: usize,
}

pub struct GameLog;
impl Command for GameLog {
    type Args = GameLogArgs;
    type Output = GameLogOut;
    const NAME: &'static str = "game log";
    const SUMMARY: &'static str = "The live game's ark-render.log (or diag events) for this session, each line stamped ISO UTC";
    const ARGS: &'static [Arg] = &[
        Arg::text("since", "From this time: 10m, 2h, or ISO UTC like 2026-12-14T18:00:00Z (default: session start)"),
        Arg::text("until", "Up to this time (same forms)"),
        Arg::text("grep", "Only lines containing any of a|b|c (case-insensitive)"),
        Arg::number("tail", "Last N matching lines (default 200)"),
        Arg::flag("diag", "Read ark-render-diag.jsonl events instead of ark-render.log"),
        Arg::flag("tiny", "Read the Tiny install (default: whichever install wrote last)"),
        Arg::flag("full", "Read the full install"),
    ];
    fn run(ctx: &Ctx, a: GameLogArgs) -> Result<GameLogOut, String> {
        let dir = pick_win64(ctx, a.tiny, a.full)?;
        let path = dir.join(if a.diag { DIAG_LOG } else { PAYLOAD_LOG });
        let text = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let session = current_session(&String::from_utf8_lossy(&text), a.diag);
        let end = mtime_ms(&path).unwrap_or(0);
        let start = end - session.last().map_or(0, |l| l.0);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        let from = a.since.as_deref().map(|s| parse_when(s, now)).transpose()?.unwrap_or(i64::MIN);
        let to = a.until.as_deref().map(|s| parse_when(s, now)).transpose()?.unwrap_or(i64::MAX);
        let pat = a.grep.unwrap_or_default();
        let hits: Vec<String> = session
            .iter()
            .filter(|(ms, line)| (from..=to).contains(&(start + ms)) && grep_matches(line, &pat))
            .map(|(ms, line)| format!("{}  {}", iso_utc(start + ms), split_stamp(line).map_or(line.as_str(), |s| s.1)))
            .collect();
        let tail = a.tail.unwrap_or(200).min(20_000) as usize;
        Ok(GameLogOut {
            matched: hits.len(),
            lines: hits[hits.len().saturating_sub(tail)..].to_vec(),
            session_start: iso_utc(start),
            game_running: crate::steam::process_running(ctx.game.exe_name()),
            path,
        })
    }
    fn text(out: &Value) -> String {
        let mut s = format!(
            "# {} (session started {}, {}; {} lines match)\n",
            out["path"].as_str().unwrap_or(""),
            out["session_start"].as_str().unwrap_or("?"),
            if out["game_running"].as_bool() == Some(true) { "ShooterGame.exe running (some install)" } else { "not running" },
            out["matched"]
        );
        for l in out["lines"].as_array().into_iter().flatten() {
            s.push_str(l.as_str().unwrap_or(""));
            s.push('\n');
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_round_trips_and_parses_every_form() {
        let ms = 1_797_246_226_575;
        assert_eq!(iso_utc(ms), "2026-12-14T11:03:46.575Z");
        assert_eq!(parse_when("2026-12-14T11:03:46.575Z", 0).unwrap(), ms);
        assert_eq!(parse_when("2026-12-14T11:03", 0).unwrap(), 1_797_246_180_000);
        assert_eq!(parse_when("2026-12-14 11:03:46", 0).unwrap(), 1_797_246_226_000);
        assert_eq!(parse_when("1797246226", 0).unwrap(), 1_797_246_226_000);
        assert_eq!(parse_when("10m", 1_000_000).unwrap(), 400_000);
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert!(parse_when("yesterday", 0).is_err());
    }

    #[test]
    fn both_files_split_sessions_where_the_stamp_drops() {
        let log = "[+   5806ms] old session\n[+      1ms] loader: v1 attached\n[+  468ms] loader: up to date\ncontinued line\n[+ 1200ms] diag: HITCH #1\n";
        let s = current_session(log, false);
        assert_eq!(s.iter().map(|l| l.0).collect::<Vec<_>>(), [1, 468, 468, 1200]);
        assert_eq!(split_stamp("[+  468ms] loader: up to date"), Some((468, "loader: up to date")));
        let diag = "{\"t_ms\":500,\"kind\":\"boot\"}\n{\"t_ms\":900,\"kind\":\"x\"}\n{\"t_ms\":8,\"kind\":\"boot\"}\n{\"t_ms\":20,\"kind\":\"y\"}\n";
        let d = current_session(diag, true);
        assert_eq!(d.iter().map(|l| l.0).collect::<Vec<_>>(), [8, 20]);
    }

    #[test]
    fn grep_is_case_insensitive_with_alternatives() {
        assert!(grep_matches("Reconnect requested", "reconnect"));
        assert!(grep_matches("HITCH #1", "stall|hitch"));
        assert!(!grep_matches("loader up to date", "hitch"));
        assert!(grep_matches("anything", ""));
    }
}

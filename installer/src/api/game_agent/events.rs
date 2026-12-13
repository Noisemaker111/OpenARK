//! `game events [--follow] [--until <event>]`: the running game's events, so an agent reacts
//! instead of polling: screen changes, dialogs with their text, join stages, connected,
//! disconnected (with the reason), death/respawn, chat, mod progress, payload swaps, crash
//! and exit. Source: `game_watch::events` (the payload's diag log + crash files + process).
//!
//! - no flags: this session's recent events (`--recent N`, default 20);
//! - `--until <kind[:value]>`: wait for the first matching event and return it (`any`,
//!   `screen:main_menu`, `dialog:password`, `connected`, `disconnected`, `death`, ...);
//! - `--follow`: stream events (CLI: one JSON line each on stdout) until ARK closes or
//!   `--timeout` passes. Over MCP every event is returned in the result instead.
//!
//! A crash or exit ends a wait with an error unless the spec asked for `crash`/`closed`.

use super::join::game_win64;
use super::{exchange_checked, process, resolve_pid, Arg, Command, Ctx, PID_ARG};
use crate::game_watch::events::{recent, EventStream};
use crate::game_watch::{Poll, WatchConfig};
use ark_contracts::agent::AgentRequest;
use ark_contracts::agent_ui::{event_matches, until_is_valid, AgentEvent};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Timer backstop between ReadDirectoryChangesW wake-ups.
const POLL: Duration = Duration::from_millis(250);
const MAX_KEEP: usize = 2_000;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct EventsArgs {
    pub follow: bool,
    pub until: Option<String>,
    pub recent: Option<u64>,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}

#[derive(Serialize, Default)]
pub struct EventsOut {
    pub events: Vec<AgentEvent>,
    /// The event `--until` matched.
    pub matched: Option<AgentEvent>,
    /// Why the stream ended: recent, matched, timeout, closed, crashed.
    pub stopped: String,
}

/// `game events`
pub struct Events;
impl Command for Events {
    type Args = EventsArgs;
    type Output = EventsOut;
    const NAME: &'static str = "game events";
    const SUMMARY: &'static str =
        "Game events to react to: screens, dialogs, join stages, connected/disconnected, death, chat, mods, swap, crash (--follow streams, --until waits)";
    const ARGS: &'static [Arg] = &[
        Arg::flag("follow", "Stream events until ARK closes or --timeout (CLI: one JSON line per event)"),
        Arg::text("until", "Wait for the first matching event: any, or kind[:value] (screen:main_menu, dialog:password, connected, death, ...)"),
        Arg::number("recent", "How many of this session's past events to list (default 20 without --follow/--until)"),
        PID_ARG,
        Arg::number("timeout", "Seconds to wait (default 60 with --until, 3600 with --follow)"),
    ];
    fn run(ctx: &Ctx, a: EventsArgs) -> Result<EventsOut, String> {
        if let Some(u) = &a.until {
            until_is_valid(u)?;
        }
        let pid = resolve_pid(ctx, a.pid)?;
        let win64 = game_win64(ctx, pid).ok_or("No OpenARK install found for this game (run `OpenARK.exe status`).")?;
        let cfg = WatchConfig { win64, steamapps_dirs: super::super::game::steamapps_dirs(ctx) };
        if !a.follow && a.until.is_none() {
            let n = a.recent.unwrap_or(20).clamp(1, MAX_KEEP as u64) as usize;
            return Ok(EventsOut { events: recent(&cfg, n), matched: None, stopped: "recent".into() });
        }
        let mut out = EventsOut::default();
        if let Some(n) = a.recent.filter(|n| *n > 0) {
            out.events = recent(&cfg, n.min(MAX_KEEP as u64) as usize);
        }
        let default_s = if a.until.is_some() { 60 } else { 3600 };
        let budget = Duration::from_secs(a.timeout.unwrap_or(default_s).clamp(1, 24 * 3600));
        let live = ctx.stdin_free && a.follow;
        let (more, matched, stopped) = follow(cfg, pid, a.until.as_deref(), budget, |ev| {
            if live {
                let mut so = std::io::stdout().lock();
                let _ = writeln!(so, "{}", serde_json::to_string(ev).unwrap_or_default());
                let _ = so.flush();
            }
        })?;
        if !live {
            out.events.extend(more);
            let skip = out.events.len().saturating_sub(MAX_KEEP);
            out.events.drain(..skip);
        }
        out.matched = matched;
        out.stopped = stopped;
        Ok(out)
    }
    fn text(v: &Value) -> String {
        let mut lines: Vec<String> = v["events"].as_array().into_iter().flatten().map(event_line).collect();
        if !v["matched"].is_null() {
            lines.push(format!("matched: {}", event_line(&v["matched"])));
        }
        lines.push(format!("stopped: {}", v["stopped"].as_str().unwrap_or("-")));
        lines.join("\n")
    }
}

/// One event as a short text line.
pub fn event_line(e: &Value) -> String {
    let mut s = e["kind"].as_str().unwrap_or("?").to_string();
    for k in ["value", "map"] {
        if let Some(x) = e[k].as_str() {
            s.push_str(&format!(" {x}"));
        }
    }
    if let Some(f) = e["from"].as_str() {
        s.push_str(&format!(" (from {f})"));
    }
    if let (Some(r), Some(t)) = (e["ready"].as_u64(), e["total"].as_u64()) {
        s.push_str(&format!(" {r}/{t}"));
    }
    if let Some(t) = e["text"].as_str().filter(|t| !t.is_empty()) {
        s.push_str(&format!(": {t}"));
    }
    s
}

/// Streams events from now on until `until` matches, ARK closes/crashes, or `budget` ends.
/// Returns (events, matched, stopped). `on_event` sees each event as it arrives.
pub fn follow(
    cfg: WatchConfig,
    pid: u32,
    until: Option<&str>,
    budget: Duration,
    mut on_event: impl FnMut(&AgentEvent),
) -> Result<(Vec<AgentEvent>, Option<AgentEvent>, String), String> {
    let deadline = Instant::now() + budget;
    let mut stream = EventStream::new(cfg, Some(pid));
    let (tx, rx) = channel::<()>();
    stream.watch_mut().start_watching(move || {
        let _ = tx.send(());
    });
    let wants_end = until.is_some_and(|u| u.starts_with("crash") || u.starts_with("closed") || u == "any");
    let mut seen = Vec::new();
    loop {
        let running = process::is_alive(pid);
        let (_, events) = stream.poll(Poll { running, exit_code: None }, Instant::now());
        for ev in events {
            on_event(&ev);
            let ended = matches!(ev.kind.as_str(), "crash" | "closed");
            if until.is_some_and(|u| event_matches(&ev, u)) {
                return Ok((seen, Some(ev), "matched".into()));
            }
            if ended {
                let reason = format!("ARK {}: {}", if ev.kind == "crash" { "crashed" } else { "closed" }, ev.text.clone().unwrap_or_default());
                if until.is_some() && !wants_end {
                    return Err(format!("{reason} (before `{}` happened)", until.unwrap_or_default()));
                }
                let stopped = if ev.kind == "crash" { "crashed" } else { "closed" };
                seen.push(ev);
                return Ok((seen, None, stopped.into()));
            }
            seen.push(ev);
            if seen.len() > MAX_KEEP {
                seen.remove(0);
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return match until {
                Some(u) => Err(format!("No `{u}` event within {} s. Check `OpenARK.exe game ui` / `game status`.", budget.as_secs())),
                None => Ok((seen, None, "timeout".into())),
            };
        }
        match rx.recv_timeout(left.min(POLL)) {
            Ok(()) | Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {}
        }
    }
}

/// `game wait` for anything but the payload's own wait conditions: a `screen:X` that is
/// already up returns at once (one `ui` round-trip), otherwise the event stream decides.
pub fn wait_event(ctx: &Ctx, pid: Option<u64>, spec: &str, secs: u64) -> Result<EventsOut, String> {
    until_is_valid(spec)?;
    let pid = resolve_pid(ctx, pid)?;
    if let Some(screen) = spec.strip_prefix("screen:") {
        let line = serde_json::to_string(&AgentRequest::Ui).map_err(|e| e.to_string())?;
        if let Ok(r) = exchange_checked(pid, &line, 5) {
            if r.ui.as_ref().is_some_and(|u| u.screen == screen.trim()) {
                let ev = AgentEvent { kind: "screen".into(), value: Some(screen.trim().into()), text: Some("already on this screen".into()), ..AgentEvent::default() };
                return Ok(EventsOut { events: Vec::new(), matched: Some(ev), stopped: "matched".into() });
            }
        }
    }
    let win64 = game_win64(ctx, pid).ok_or("No OpenARK install found for this game (run `OpenARK.exe status`).")?;
    let cfg = WatchConfig { win64, steamapps_dirs: Vec::new() };
    let (events, matched, stopped) = follow(cfg, pid, Some(spec), Duration::from_secs(secs), |_| {})?;
    Ok(EventsOut { events, matched, stopped })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_lines_read_like_a_log() {
        assert_eq!(event_line(&json!({"kind":"screen","value":"main_menu","from":"loading"})), "screen main_menu (from loading)");
        assert_eq!(event_line(&json!({"kind":"mods","ready":2,"total":5,"text":"2/5 ready, 40 MB"})), "mods 2/5: 2/5 ready, 40 MB");
        assert_eq!(event_line(&json!({"kind":"death","map":"TheIsland"})), "death TheIsland");
    }
}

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
use crate::game_watch::{Poll, WatchConfig};
use crate::join_observer::{recent_events, JoinEventStream, ObserverConfig};
use ark_contracts::agent::{AgentRequest, AgentResponse};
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
        // `--until screen:X` while already on X matches at once (Dec 14: `--until screen:in_world` after a
        // spawn that had already landed waited out its 60 s).
        if let (Some(u), false) = (&a.until, a.follow) {
            if let Some(ev) = already_on_screen(pid, u) {
                return Ok(EventsOut { events: Vec::new(), matched: Some(ev), stopped: "matched".into() });
            }
        }
        let win64 = game_win64(ctx, pid).ok_or("No OpenARK install found for this game (run `OpenARK.exe status`).")?;
        let cfg = WatchConfig { win64, steamapps_dirs: super::super::game::steamapps_dirs(ctx) };
        let obs_cfg = ObserverConfig::from(cfg.clone());
        if !a.follow && a.until.is_none() {
            let n = a.recent.unwrap_or(20).clamp(1, MAX_KEEP as u64) as usize;
            return Ok(EventsOut { events: recent_events(&obs_cfg, n), matched: None, stopped: "recent".into() });
        }
        let mut out = EventsOut::default();
        if let Some(n) = a.recent.filter(|n| *n > 0) {
            out.events = recent_events(&obs_cfg, n.min(MAX_KEEP as u64) as usize);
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
    let mut stream = JoinEventStream::new(ObserverConfig::from(cfg), Some(pid));
    let (tx, rx) = channel::<()>();
    stream.observer_mut().start_watching(move || {
        let _ = tx.send(());
    });
    let wants_end = until.is_some_and(|u| u.starts_with("crash") || u.starts_with("closed") || u == "any");
    let wants_screen = until.filter(|u| u.starts_with("screen:"));
    // Periodic screen probe (like `wait_world`'s `WORLD_PROBE`): if `ui_screen` was logged right
    // before `EventStream::new` opened the diag tail while the game thread was blocked loading
    // MainMenu (so the upfront `already_on_screen` timed out), we still match as soon as the
    // game thread answers instead of waiting out the entire timeout.
    let mut next_screen_probe = Instant::now() + Duration::from_secs(5);
    let mut seen = Vec::new();
    loop {
        if let Some(spec) = wants_screen {
            if Instant::now() >= next_screen_probe {
                if let Some(ev) = already_on_screen(pid, spec) {
                    on_event(&ev);
                    return Ok((seen, Some(ev), "matched".into()));
                }
                next_screen_probe = Instant::now() + Duration::from_secs(5);
            }
        }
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

/// The `screen:X` event when the game is on screen X right now (one `ui` round-trip), else None.
/// A wait for a screen that is already up never waits for an edge that already happened.
fn already_on_screen(pid: u32, spec: &str) -> Option<AgentEvent> {
    let screen = spec.strip_prefix("screen:")?.trim();
    let line = serde_json::to_string(&AgentRequest::Ui).ok()?;
    let r = exchange_checked(pid, &line, 5).ok()?;
    r.ui.as_ref().is_some_and(|u| u.screen == screen).then(|| AgentEvent {
        kind: "screen".into(),
        value: Some(screen.into()),
        text: Some("already on this screen".into()),
        ..AgentEvent::default()
    })
}

/// `game wait` for anything but the payload's own wait conditions: a `screen:X` that is
/// already up returns at once (one `ui` round-trip), otherwise the event stream decides.
pub fn wait_event(ctx: &Ctx, pid: Option<u64>, spec: &str, secs: u64) -> Result<EventsOut, String> {
    until_is_valid(spec)?;
    let pid = resolve_pid(ctx, pid)?;
    if let Some(ev) = already_on_screen(pid, spec) {
        return Ok(EventsOut { events: Vec::new(), matched: Some(ev), stopped: "matched".into() });
    }
    let win64 = game_win64(ctx, pid).ok_or("No OpenARK install found for this game (run `OpenARK.exe status`).")?;
    let cfg = WatchConfig { win64, steamapps_dirs: Vec::new() };
    let (events, matched, stopped) = follow(cfg, pid, Some(spec), Duration::from_secs(secs), |_| {})?;
    Ok(EventsOut { events, matched, stopped })
}

/// Phases that are "in the world" for `game wait world`: spawned, or at the spawn screen of a fresh
/// survivor (only `game spawn` makes a body there; a returning survivor is handed one).
pub const WORLD_PHASES: [&str; 2] = ["in_world", "character_creation"];
/// The events that mean the same while following the game.
const WORLD_EVENTS: [&str; 4] = [
    "screen:in_world",
    "screen:character_creation",
    "join_stage:in_world",
    "join_stage:in_game",
];
/// A `state` probe between events: a screen edge missed while the stream started, or a game whose
/// diag log is quiet, still ends the wait within this long.
const WORLD_PROBE: Duration = Duration::from_secs(10);

/// True when an event says the player reached the world.
pub fn is_world_event(ev: &AgentEvent) -> bool {
    WORLD_EVENTS.iter().any(|s| event_matches(ev, s))
}

/// The `state` answer when the game's phase is one of `phases` right now (3 s budget: a game thread
/// busy with a map load or another caller's request just means "not known yet").
pub fn phase_now(pid: u32, phases: &[&str]) -> Option<AgentResponse> {
    let line = serde_json::to_string(&AgentRequest::State).ok()?;
    exchange_checked(pid, &line, 3).ok().filter(|r| r.state.as_ref().is_some_and(|s| phases.contains(&s.phase.as_str())))
}

/// `game wait world`: returns as soon as the player is at character creation, in the world or
/// spawned, and at once when already there. A crash (new dump), WerFault-held or closed game ends
/// it with the reason and the dump path; a listen-world launch (no main menu) and a join both end here.
/// Dec 14: workers waited 580-600 s on one screen edge (`screen:character_creation` when the save
/// respawned straight into the world, `screen:main_menu` after a `--map` launch).
pub fn wait_world(ctx: &Ctx, pid: Option<u64>, secs: u64) -> Result<AgentResponse, String> {
    let pid = resolve_pid(ctx, pid)?;
    let t0 = Instant::now();
    let done = |mut r: AgentResponse, how: &str| {
        let phase = r.state.as_ref().map_or("in the world", |s| s.phase.as_str()).to_string();
        r.text = Some(format!("{how}: {phase} after {:.1} s", t0.elapsed().as_secs_f64()));
        r
    };
    if let Some(r) = phase_now(pid, &WORLD_PHASES) {
        return Ok(done(r, "already in the world"));
    }
    let win64 = game_win64(ctx, pid).ok_or("No OpenARK install found for this game (run `OpenARK.exe status`).")?;
    let mut stream = JoinEventStream::new(ObserverConfig::from_win64(win64), Some(pid));
    let (tx, rx) = channel::<()>();
    stream.observer_mut().start_watching(move || {
        let _ = tx.send(());
    });
    let deadline = t0 + Duration::from_secs(secs);
    // Probe again now that the stream is armed, so an edge between the first probe and here is never lost.
    let mut next_probe = Instant::now();
    let mut last_screen = String::from("unknown");
    loop {
        if Instant::now() >= next_probe {
            if let Some(r) = phase_now(pid, &WORLD_PHASES) {
                return Ok(done(r, "in the world"));
            }
            next_probe = Instant::now() + WORLD_PROBE;
        }
        let (_, events) = stream.poll(Poll { running: process::is_alive(pid), exit_code: None }, Instant::now());
        for ev in events {
            if is_world_event(&ev) {
                let r = phase_now(pid, &WORLD_PHASES).unwrap_or_else(AgentResponse::ok);
                return Ok(done(r, &format!("in the world ({})", event_line(&serde_json::to_value(&ev).unwrap_or_default()))));
            }
            match ev.kind.as_str() {
                "crash" => return Err(format!("ARK pid {pid} crashed before it reached the world: {}", ev.text.unwrap_or_default())),
                "closed" => return Err(format!("ARK pid {pid} closed before it reached the world: {}", ev.text.unwrap_or_default())),
                "screen" => last_screen = ev.value.unwrap_or_default(),
                _ => {}
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!(
                "ARK pid {pid} did not reach the world in {secs} s (last screen: {last_screen}). Check `OpenARK.exe game ui --pid {pid}` / `game status`."
            ));
        }
        let _ = rx.recv_timeout(left.min(POLL));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn world_means_spawned_or_at_the_spawn_screen() {
        let ev = |kind: &str, value: &str| AgentEvent { kind: kind.into(), value: Some(value.into()), ..AgentEvent::default() };
        assert!(is_world_event(&ev("screen", "in_world")));
        assert!(is_world_event(&ev("screen", "character_creation")), "a fresh survivor: spawn makes the body");
        assert!(is_world_event(&ev("join_stage", "in_world")));
        assert!(is_world_event(&ev("join_stage", "in_game")));
        assert!(!is_world_event(&ev("screen", "main_menu")));
        assert!(!is_world_event(&ev("screen", "loading")));
        assert!(!is_world_event(&ev("join_stage", "loading_map")));
        assert_eq!(WORLD_PHASES, ["in_world", "character_creation"]);
        assert!(super::super::join::is_join_pending("join timed out (still connecting, loading mods, or the server is unreachable); check `state`"));
        assert!(!super::super::join::is_join_pending("Wrong password (fake). Try again."));
    }

    #[test]
    fn event_lines_read_like_a_log() {
        assert_eq!(event_line(&json!({"kind":"screen","value":"main_menu","from":"loading"})), "screen main_menu (from loading)");
        assert_eq!(event_line(&json!({"kind":"mods","ready":2,"total":5,"text":"2/5 ready, 40 MB"})), "mods 2/5: 2/5 ready, 40 MB");
        assert_eq!(event_line(&json!({"kind":"death","map":"TheIsland"})), "death TheIsland");
    }
}

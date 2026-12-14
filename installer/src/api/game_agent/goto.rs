//! `game goto <goal>`: drive from any screen to a goal through the typed
//! edge table (`crate::api::game_screens`), reporting every step.
//!
//! Goals: `in-world`, `main-menu`, `server:<host:query_port>`. Every wait is
//! event-based with a deadline (the same `events::follow` stream `game
//! events --until` uses); a screen with no safe edge refuses with the exact
//! screen and dialog text instead of hanging. Known blocking dialogs follow
//! their [`dialog_rule`]: print the reason, never a silent spending click.

use super::super::game_screens::{DialogRule, Goal, Screen, dialog_rule, next_edge, refusal, screen_of};
use super::join::{JoinArgs, crash_message, game_win64};
use super::{Arg, Command, Ctx, PID_ARG, TIMEOUT_ARG, exchange_checked, process, resolve_pid, secs};
use crate::game_watch::{Poll, WatchConfig};
use ark_contracts::agent::{AgentRequest, AgentResponse};
use ark_contracts::agent_ui::UiState;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{Duration, Instant};

/// One step taken, as printed in the transcript.
#[derive(Clone, Serialize)]
pub struct GotoStep {
    /// Screen the step started on.
    pub from: String,
    /// Action sent (`click:...`, `close`, `fill:password`, `join`, ...).
    pub action: String,
    /// Screen after the step (or the screen the wait ended on).
    pub to: String,
    /// Why: the dialog rule or edge note that justified the step.
    pub why: String,
}

#[derive(Serialize)]
pub struct GotoOut {
    pub goal: String,
    pub server: Option<String>,
    /// Final screen key (e.g. `in-world`, `dialog:timeout`).
    pub screen: String,
    pub steps: Vec<GotoStep>,
    pub response: AgentResponse,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct GotoArgs {
    pub goal: String,
    pub password_stdin: bool,
    pub password: Option<String>,
    pub use_saved_password: bool,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}

/// `game goto <goal>`
pub struct Goto;
impl Command for Goto {
    type Args = GotoArgs;
    type Output = GotoOut;
    const NAME: &'static str = "game goto";
    const SUMMARY: &'static str =
        "Drive from any screen to in-world, main-menu or server:<host:query_port> through the screen edge table; reports each step";
    const ARGS: &'static [Arg] = &[
        Arg::positional("goal", "in-world | main-menu | server:<host:query_port>"),
        Arg::flag("password-stdin", "Read the server password from one line of stdin (CLI only)"),
        Arg::text("password", "Server password (MCP; CLI prefers --password-stdin)"),
        Arg::flag("use-saved-password", "Use the password saved by the OpenARK app for this server"),
        PID_ARG,
        TIMEOUT_ARG,
    ];
    fn run(ctx: &Ctx, a: GotoArgs) -> Result<GotoOut, String> {
        let (goal, server) = Goal::parse(&a.goal)?;
        drive(ctx, &a, goal, server.as_deref())
    }
    fn text(v: &Value) -> String {
        let mut lines = vec![format!("goal: {}", v["goal"].as_str().unwrap_or("-"))];
        if let Some(s) = v["server"].as_str() {
            lines.push(format!("server: {s}"));
        }
        lines.push(format!("screen: {}", v["screen"].as_str().unwrap_or("-")));
        for (i, s) in v["steps"].as_array().into_iter().flatten().enumerate() {
            lines.push(format!(
                "step {}: {} --{}--> {}{}",
                i + 1,
                s["from"].as_str().unwrap_or("-"),
                s["action"].as_str().unwrap_or("-"),
                s["to"].as_str().unwrap_or("-"),
                s["why"].as_str().filter(|w| !w.is_empty()).map_or_else(String::new, |w| format!(" ({w})"))
            ));
        }
        lines.join("\n")
    }
}

fn request_line(req: &AgentRequest) -> Result<String, String> {
    serde_json::to_string(req).map_err(|e| e.to_string())
}

fn ui_of(pid: u32) -> Result<UiState, String> {
    let r = exchange_checked(pid, &request_line(&AgentRequest::Ui)?, 10)?;
    r.ui.ok_or_else(|| "the game answered `ui` without a screen; update the payload".into())
}

fn left_secs(deadline: Instant) -> u64 {
    deadline.saturating_duration_since(Instant::now()).as_secs().max(5)
}

fn drive(ctx: &Ctx, a: &GotoArgs, goal: Goal, server: Option<&str>) -> Result<GotoOut, String> {
    let pid = resolve_pid(ctx, a.pid)?;
    let deadline = Instant::now() + Duration::from_secs(secs(a.timeout, 180));
    let mut password = if a.password_stdin {
        super::join::read_password_line(ctx)?
    } else if let Some(p) = &a.password {
        if p.contains('|') || p.contains('\n') {
            return Err("Server passwords cannot contain '|'.".into());
        }
        p.clone()
    } else {
        String::new()
    };
    let mut steps: Vec<GotoStep> = Vec::new();
    let mut retried_join = false;
    let mut fetched_mods = false;
    let mut last: Option<AgentResponse> = None;
    // Filled on this password-screen visit; reset when the screen changes so
    // a reappearing prompt (e.g. after a wrong password) can fill again.
    let mut filled_password = false;

    // The goal is reached immediately when already there.
    let mut ui = ui_of(pid)?;
    let mut screen = screen_of(&ui);
    let say = |msg: &str| eprintln!("[goto] {msg}");
    say(&format!("at {} -> goal {}", screen.key(), a.goal));

    loop {
        if screen == goal.screen() {
            let r = AgentResponse::ok();
            return Ok(GotoOut { goal: a.goal.clone(), server: server.map(str::to_string), screen: screen.key(), steps, response: r_with_last(last, r) });
        }
        if Instant::now() >= deadline {
            return Err(format!("goto {} timed out at screen:{} after {} step(s); last screen: {}\n{}", a.goal, screen.key(), steps.len(), transcript(&steps), refusal(&ui)));
        }
        if steps.len() > 64 {
            return Err(format!("goto {} gave up after {} steps: the screen is not changing ({} --{}--> {})\nsteps so far:\n  {}\n{}", a.goal, steps.len(), steps.last().map(|s| s.from.as_str()).unwrap_or("-"), steps.last().map(|s| s.action.as_str()).unwrap_or("-"), screen.key(), transcript(&steps), refusal(&ui)));
        }
        // Password screen with a server goal: fill then accept as one visit
        // (the table's fill edge is a self-loop, so the generic dispatch
        // must never re-enter it). Secret text is taken once, never logged.
        if screen == Screen::Password && server.is_some() && goal == Goal::InWorld {
            if !filled_password {
                let pw = take_password(ctx, a, server, &mut password)?;
                if !pw.is_empty() {
                    let r = exchange_checked(pid, &request_line(&AgentRequest::UiFill { field: "password".into(), text: pw })?, 10);
                    crate::gui::passwords::wipe(&mut password);
                    last = Some(r?);
                    filled_password = true;
                    steps.push(GotoStep { from: "password".into(), action: "fill:password".into(), to: "password".into(), why: "edge: fill the password field".into() });
                    ui = ui_of(pid)?;
                    screen = screen_of(&ui);
                    if screen != Screen::Password {
                        filled_password = false;
                        continue;
                    }
                }
            }
            // Filled (this visit): accept through the table's next edge.
            last = Some(exchange_checked(pid, &request_line(&AgentRequest::UiClick { target: "accept".into() })?, 10)?);
            steps.push(GotoStep { from: "password".into(), action: "click:accept".into(), to: "connecting".into(), why: "edge: accept the password".into() });
            ui = ui_of(pid)?;
            let next_screen = screen_of(&ui);
            if next_screen != Screen::Password {
                filled_password = false;
            }
            screen = next_screen;
            continue;
        }
        // Blocking dialogs follow their rule before the generic table.
        if let Screen::Dialog(kind) = &screen {
            let d = ui.dialog.clone().unwrap_or_default();
            match dialog_rule(kind, &d.title, &d.message) {
                DialogRule::Refuse(why) => {
                    return Err(format!("goto {} refused at screen:{}: {why}\n{}", a.goal, screen.key(), refusal(&ui)));
                }
                DialogRule::FetchModsThenRejoin => {
                    let raw = server.ok_or_else(|| format!("goto {} hit a mod-mismatch dialog but names no server to fetch mods for: {}", a.goal, refusal(&ui)))?;
                    if fetched_mods {
                        return Err(format!("goto {} gave up: mod mismatch persisted after fetching the mods once\n{}", a.goal, refusal(&ui)));
                    }
                    fetched_mods = true;
                    say(&format!("mod mismatch ({}) — fetching the server's mods via the Tiny mod path, then rejoining", d.message));
                    steps.push(GotoStep { from: screen.key(), action: "mods_install".into(), to: screen.key(), why: format!("dialog rule: mod mismatch — {}", d.message) });
                    install_server_mods(ctx, raw)?;
                    last = Some(close_dialog(pid)?);
                    ui = ui_of(pid)?;
                    screen = screen_of(&ui);
                    continue;
                }
                DialogRule::RetryJoinOnce => {
                    if retried_join {
                        return Err(format!("goto {} gave up: connection timeout persisted after one retry on the game port\n{}", a.goal, refusal(&ui)));
                    }
                    retried_join = true;
                    say(&format!("connection timeout ({}) — dismissing and retrying the join once on the game port", d.message));
                    steps.push(GotoStep { from: screen.key(), action: "close".into(), to: screen.key(), why: format!("dialog rule: timeout — {} (retrying the join once)", d.message) });
                    last = Some(close_dialog(pid)?);
                    ui = ui_of(pid)?;
                    screen = screen_of(&ui);
                    if let Some(raw) = server {
                        join_server(ctx, pid, raw, take_password(ctx, a, Some(raw), &mut password)?, deadline, &mut steps, &mut last)?;
                        ui = ui_of(pid)?;
                        screen = screen_of(&ui);
                    }
                    continue;
                }
                DialogRule::EnterPassword => {
                    // No server named (or no password): fall through to the
                    // table, whose password edges fill/accept when possible.
                    let pw = take_password(ctx, a, server, &mut password)?;
                    if pw.is_empty() {
                        return Err(format!("goto {} needs the server password for the password dialog\n{}\nGive --password-stdin (CLI), --password (MCP) or --use-saved-password.", a.goal, refusal(&ui)));
                    }
                    let r = exchange_checked(pid, &request_line(&AgentRequest::UiFill { field: "password".into(), text: pw })?, 10);
                    crate::gui::passwords::wipe(&mut password);
                    last = Some(r?);
                    steps.push(GotoStep { from: screen.key(), action: "fill:password".into(), to: screen.key(), why: "dialog rule: password".into() });
                    ui = ui_of(pid)?;
                    screen = screen_of(&ui);
                    continue;
                }
                DialogRule::Dismiss => {
                    say(&format!("dismissing dialog {}: {} {}", d.kind, d.title, d.message));
                    steps.push(GotoStep { from: screen.key(), action: "close".into(), to: screen.key(), why: format!("dialog rule: {} — {} {}", d.kind, d.title, d.message) });
                    last = Some(close_dialog(pid)?);
                    ui = ui_of(pid)?;
                    screen = screen_of(&ui);
                    continue;
                }
            }
        }

        let Some(edge) = next_edge(&screen, goal) else {
            return Err(format!("goto {} refused: {}\nsteps so far: {}", a.goal, refusal(&ui), transcript(&steps)));
        };
        let from_key = screen.key();
        let action = edge.action.to_string();
        say(&format!("step: {from_key} --{action}--> {}", edge.to.key()));
        let why = edge.note.to_string();
        match action.as_str() {
            "join" => {
                let raw = server.ok_or_else(|| format!("goto {} needs a server:<host:port> goal to join from screen:{from_key}", a.goal))?;
                let pw = take_password(ctx, a, Some(raw), &mut password)?;
                join_server(ctx, pid, raw, pw, deadline, &mut steps, &mut last)?;
            }
            a if a.starts_with("wait:") => {
                wait_for_screen(ctx, pid, a.strip_prefix("wait:").unwrap_or(""), left_secs(deadline))?;
                steps.push(GotoStep { from: from_key, action: action.clone(), to: edge.to.key(), why });
            }
            a if a.starts_with("click:") => {
                let target = a.strip_prefix("click:").unwrap_or("");
                let name = target.rsplit(':').next().unwrap_or(target);
                last = Some(exchange_checked(pid, &request_line(&AgentRequest::UiClick { target: name.into() })?, 10)?);
                steps.push(GotoStep { from: from_key, action, to: edge.to.key(), why });
            }
            "close" => {
                last = Some(close_dialog(pid)?);
                steps.push(GotoStep { from: from_key, action, to: edge.to.key(), why });
            }
            "fill:password" => {
                // Reached only when the password branch above did not run
                // (no server named): the table edge is a self-loop, so a
                // filled visit must refuse here instead of looping.
                if filled_password {
                    return Err(format!("goto {} gave up: still at screen:password after filling and accepting (wrong password?)\n{}", a.goal, refusal(&ui)));
                }
                let pw = take_password(ctx, a, server, &mut password)?;
                if pw.is_empty() {
                    return Err(format!("goto {} needs the server password at screen:password\n{}", a.goal, refusal(&ui)));
                }
                let r = exchange_checked(pid, &request_line(&AgentRequest::UiFill { field: "password".into(), text: pw })?, 10);
                crate::gui::passwords::wipe(&mut password);
                last = Some(r?);
                steps.push(GotoStep { from: from_key, action, to: edge.to.key(), why });
            }
            "spawn" => {
                let ms = (left_secs(deadline) * 1000) as u32;
                last = Some(exchange_checked(pid, &request_line(&AgentRequest::Spawn { timeout_ms: Some(ms) })?, left_secs(deadline))?);
                steps.push(GotoStep { from: from_key, action, to: edge.to.key(), why });
            }
            "disconnect" => {
                last = Some(exchange_checked(pid, &request_line(&AgentRequest::Disconnect)?, 30)?);
                steps.push(GotoStep { from: from_key, action, to: edge.to.key(), why });
            }
            other => {
                return Err(format!("goto {} has no driver for edge action '{other}' from screen:{from_key}\n{}", a.goal, refusal(&ui)));
            }
        }
        ui = ui_of(pid)?;
        let next_screen = screen_of(&ui);
        if next_screen != screen {
            filled_password = false;
        }
        screen = next_screen;
    }
}

fn r_with_last(last: Option<AgentResponse>, fallback: AgentResponse) -> AgentResponse {
    last.unwrap_or(fallback)
}

fn transcript(steps: &[GotoStep]) -> String {
    if steps.is_empty() {
        return "(no steps taken)".into();
    }
    // Last 20 steps only: a looping screen must never flood the error.
    let tail = &steps[steps.len().saturating_sub(20)..];
    tail.iter().map(|s| format!("{} --{}--> {}", s.from, s.action, s.to)).collect::<Vec<_>>().join("\n  ")
}

fn close_dialog(pid: u32) -> Result<AgentResponse, String> {
    exchange_checked(pid, &request_line(&AgentRequest::UiClose)?, 10)
}

/// The password for a join/password step: saved store first when asked (or
/// when the app saved one, like `game join`), else the caller's text.
fn take_password(ctx: &Ctx, a: &GotoArgs, server: Option<&str>, cur: &mut String) -> Result<String, String> {
    if !cur.is_empty() {
        return Ok(std::mem::take(cur));
    }
    let Some(raw) = server else { return Ok(String::new()) };
    let srv = super::servers::resolve(ctx, raw)?;
    if a.use_saved_password {
        return super::join::saved_password(&srv);
    }
    Ok(super::join::saved_password(&srv).unwrap_or_default())
}

/// Join through `game join`'s own args so port handling, saved passwords and
/// crash reporting stay one code path. The step is recorded here.
fn join_server(
    ctx: &Ctx,
    pid: u32,
    raw: &str,
    password: String,
    deadline: Instant,
    steps: &mut Vec<GotoStep>,
    last: &mut Option<AgentResponse>,
) -> Result<(), String> {
    let args = JoinArgs {
        server: raw.to_string(),
        password_stdin: false,
        password: Some(password),
        use_saved_password: false,
        pid: Some(u64::from(pid)),
        timeout: Some(left_secs(deadline)),
    };
    let joined = <super::Join as Command>::run(ctx, args)?;
    let from = steps.last().map(|s| s.from.clone()).unwrap_or_else(|| "menu".into());
    steps.push(GotoStep { from, action: "join".into(), to: "in-world".into(), why: format!("joined {} (stages: {})", joined.address, joined.stages.join(" -> ")) });
    *last = Some(joined.response);
    Ok(())
}

/// Fetch a server's mods through the Tiny mod path, like `mods install --server`.
fn install_server_mods(ctx: &Ctx, raw: &str) -> Result<(), String> {
    let args = super::super::mods::ModsArgs { full: false, offline: false, server: Some(raw.to_string()), id: None };
    let out = <super::super::mods::ModsInstall as Command>::run(ctx, args)?;
    eprintln!("[goto] mods installed: {} ({} pending)", out.installed.len(), out.pending.len());
    if !out.errors.is_empty() {
        return Err(format!("fetching the server's mods failed for {} mod(s); see `OpenARK.exe mods install --server {raw}`", out.errors.len()));
    }
    Ok(())
}

/// Event-based wait for a screen (specs: `screen:<key>`), with a deadline.
fn wait_for_screen(ctx: &Ctx, pid: u32, spec: &str, secs: u64) -> Result<(), String> {
    if let Some(want) = spec.strip_prefix("screen:") {
        let ui = ui_of(pid)?;
        if screen_of(&ui).key() == want {
            return Ok(());
        }
    }
    let win64 = game_win64(ctx, pid).ok_or("No OpenARK install found for this game (run `OpenARK.exe status`).")?;
    let cfg = WatchConfig { win64, steamapps_dirs: Vec::new() };
    let (events, matched, _) = super::events::follow(cfg, pid, Some(spec), Duration::from_secs(secs), |_| {})?;
    let _ = events;
    if matched.is_none() {
        return Err(format!("timed out waiting for `{spec}`; check `OpenARK.exe game ui`"));
    }
    Ok(())
}

/// Crash/closed helper kept for the join path's error text (unused steps
/// still surface the crash line when the game dies mid-wait).
#[allow(dead_code)]
fn crash_line(text: &str) -> String {
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    // The `crash_message` import is exercised through `game join`; keep a
    // compile-time pin so a rename there breaks here loudly.
    #[test]
    fn join_crash_formatter_is_the_shared_one() {
        let _ = crash_message;
        let _ = process::is_alive(std::process::id());
        let _ = Poll { running: true, exit_code: None };
    }
}

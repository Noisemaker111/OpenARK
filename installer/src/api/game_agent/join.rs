//! `game join <server>`: follow game events instead of waiting out a timer.
//!
//! 1. Menu-ready first: `state` over the pipe; when ARK is still loading (or the pipe is not
//!    up yet) wait for `menu` before sending anything.
//! 2. Send the join, then stream the live states from `crate::game_watch` (the payload's diag
//!    log + UE4 crash files, woken by ReadDirectoryChangesW): mods ready, joining, loading the
//!    map, in the world.
//! 3. Stop at the first failure with its reason: `net_failure`/`travel_failure` (a wrong port
//!    used to sit 65 s on "join timed out"), a UE4 crash (exception + named frames on a PC with
//!    pdbscan), or ARK closing.
//!
//! The password goes over the pipe only — never argv-echoed, output or logs.

use super::{exchange_checked, resolve_pid, resp_text, secs, servers, Arg, Command, Ctx, PID_ARG, TIMEOUT_ARG};
use crate::game_watch::{self, Poll};
use crate::join_observer::{JoinObserver, ObserverConfig};
use ark_contracts::agent::{AgentRequest, AgentResponse};
use ark_contracts::join::JoinStage;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// Timer backstop between ReadDirectoryChangesW wake-ups.
const POLL: Duration = Duration::from_millis(250);
/// pdbscan answers in ~0.2 s from its cached index.
const SYMBOL_BUDGET: Duration = Duration::from_secs(20);
/// Phases where a join can be sent right away (`ark-render` `agent::phase_of`).
const READY_PHASES: &[&str] = &["main_menu", "in_world", "character_creation", "dead"];

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct JoinArgs {
    pub server: String,
    pub password_stdin: bool,
    pub password: Option<String>,
    pub use_saved_password: bool,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
    /// Follow the join until the player is in the world (the old default; `game goto` uses it).
    pub wait: bool,
}

/// How long the payload keeps the join request open before answering "sent" (it answers sooner when
/// already in the world). The join itself goes on in the game; `game wait world` follows it.
const SENT_MS: u32 = 4_000;

#[derive(Serialize)]
pub struct Joined {
    pub address: String,
    pub password_sent: bool,
    /// Live states seen on the way (`menu`, `installing_mods`, `joining`, `loading_map`, `in_game`).
    pub stages: Vec<String>,
    pub response: AgentResponse,
}

pub(super) fn read_password_line(ctx: &Ctx) -> Result<String, String> {
    if !ctx.stdin_free {
        return Err("--password-stdin is CLI only (MCP uses stdin for the protocol).".into());
    }
    use std::io::BufRead;
    let stdin = std::io::stdin();
    let mut line = stdin.lock().lines().next().transpose().map_err(|e| format!("Could not read the password: {e}"))?;
    let pw = line.take().unwrap_or_default();
    if pw.contains('|') {
        return Err("Server passwords cannot contain '|'.".into());
    }
    Ok(pw)
}

#[cfg(windows)]
pub(super) fn saved_password(server: &crate::launcher::Server) -> Result<String, String> {
    let path = crate::gui::passwords::store_path().ok_or("LOCALAPPDATA is not set, so no saved password is available.")?;
    crate::gui::passwords::get(&path, &server.key()).ok_or_else(|| {
        format!(
            "No saved password for {}. Join once from the OpenARK app to save one, or use --password-stdin.",
            servers::target_of(server)
        )
    })
}

#[cfg(not(windows))]
pub(super) fn saved_password(_server: &crate::launcher::Server) -> Result<String, String> {
    Err("Saved passwords are Windows-only.".into())
}

/// `game join <server>`
pub struct Join;
impl Command for Join {
    type Args = JoinArgs;
    type Output = Joined;
    const NAME: &'static str = "game join";
    const SUMMARY: &'static str =
        "Join a server in the running game: waits for the menu, sends the join and returns (then `game wait world`); --wait follows it into the world";
    const ARGS: &'static [Arg] = &[
        Arg::positional("server", "Map or server name from `servers`, or host:query_port"),
        Arg::flag("password-stdin", "Read the server password from one line of stdin (CLI only)"),
        Arg::text("password", "Server password (MCP; CLI prefers --password-stdin)"),
        Arg::flag("use-saved-password", "Use the password saved by the OpenARK app for this server"),
        Arg::flag("wait", "Follow the join until the player is in the world, stopping at the first failure or crash"),
        PID_ARG,
        TIMEOUT_ARG,
    ];
    fn run(ctx: &Ctx, a: JoinArgs) -> Result<Joined, String> {
        let server = servers::resolve(ctx, &a.server)?;
        let mut password = if a.password_stdin {
            read_password_line(ctx)?
        } else if let Some(p) = &a.password {
            if p.contains('|') || p.contains('\n') {
                return Err("Server passwords cannot contain '|'.".into());
            }
            p.clone()
        } else if a.use_saved_password {
            saved_password(&server)?
        } else {
            // Like the app's Join: the password saved for this server, when there is one.
            saved_password(&server).unwrap_or_default()
        };
        let password_sent = !password.is_empty();
        let send_pw = password_sent.then(|| std::mem::take(&mut password));
        let (address, query_port) = servers::join_target(&server);
        let pid = resolve_pid(ctx, a.pid)?;
        let deadline = Instant::now() + Duration::from_secs(secs(a.timeout, 180));
        let mut f = Follow::new(ctx, pid, Some(address.clone()));

        // 1. Menu-ready before anything is sent.
        let phase = exchange_checked(pid, &request_line(&AgentRequest::State)?, 10).ok().and_then(|r| r.state).map(|s| s.phase);
        if !phase.as_deref().is_some_and(|p| READY_PHASES.contains(&p)) {
            f.say(&format!("waiting for the main menu ({})", phase.as_deref().unwrap_or("game not answering yet")));
            let left = left_secs(deadline);
            f.call(AgentRequest::WaitFor { what: "menu".into(), timeout_ms: Some((left * 1000) as u32) }, left)?;
        }

        // 2. Join, following events until the player is in the world (a body, or the spawn screen
        //    for a survivor new to the server: `game spawn` makes one) or something fails. The diag log's
        //    in-game signal ends the wait too, so a reply lost to a payload swap (live
        //    2026-12-13: in game at 77 s, then a 296 s pipe timeout) never holds the caller.
        f.say(&format!("joining {address} (query port {query_port})"));
        f.mark_joining();
        let join_id = crate::join_observer::new_join_id();
        if !a.wait {
            // Sent, not followed: the pipe is free again in seconds, so `game wait world` / `game spawn` can
            // run (Dec 14: a join held the caller 895 s through a cold map load, then the tool closed the game).
            let req = AgentRequest::Join {
                address: address.clone(),
                password: send_pw,
                timeout_ms: Some(SENT_MS),
                query_port: Some(query_port),
                join_id: Some(join_id),
            };
            let result = f.call(req, u64::from(SENT_MS / 1000) + 10);
            crate::gui::passwords::wipe(&mut password);
            let response = match result {
                Ok(r) => r,
                Err(e) if is_join_pending(&e) => AgentResponse {
                    text: Some(format!("join sent to {address}; follow it with `OpenARK.exe game wait world --pid {pid}`")),
                    ..AgentResponse::ok()
                },
                Err(e) => return Err(e),
            };
            f.settle();
            return Ok(Joined { address, password_sent, stages: f.stages, response });
        }
        let left = left_secs(deadline);
        let req = AgentRequest::Join {
            address: address.clone(),
            password: send_pw,
            timeout_ms: Some((left * 1000) as u32),
            query_port: Some(query_port),
            join_id: Some(join_id),
        };
        let result = f.call_until_in_game(req, left);
        crate::gui::passwords::wipe(&mut password);
        let response = result?;
        f.settle();
        Ok(Joined { address, password_sent, stages: f.stages, response })
    }
    fn text(v: &Value) -> String {
        let mut out = format!(
            "joining: {}\npassword sent: {}",
            v["address"].as_str().unwrap_or("-"),
            if v["password_sent"].as_bool() == Some(true) { "yes" } else { "no" }
        );
        let stages: Vec<&str> = v["stages"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !stages.is_empty() {
            out.push_str(&format!("\nstages: {}", stages.join(" -> ")));
        }
        out.push('\n');
        out.push_str(&resp_text(&v["response"]));
        out
    }
}

/// The payload's answer when its join request window closed with the join still under way (the
/// payload's `PendingKind::Join` deadline text, or the pipe's own deadline on a busy game thread).
pub(crate) fn is_join_pending(err: &str) -> bool {
    err.contains("join timed out") || err.contains("No answer from ARK")
}

fn request_line(req: &AgentRequest) -> Result<String, String> {
    serde_json::to_string(req).map_err(|e| e.to_string())
}

fn left_secs(deadline: Instant) -> u64 {
    deadline.saturating_duration_since(Instant::now()).as_secs().max(5)
}

enum Msg {
    Reply(Result<AgentResponse, String>),
    Wake,
}

/// One pipe request at a time on a worker thread while the caller follows game events.
struct Follow {
    pid: u32,
    win64: Option<PathBuf>,
    observer: Option<JoinObserver>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    started: Instant,
    last: Option<(JoinStage, Option<u32>, String)>,
    stages: Vec<String>,
}

impl Follow {
    fn new(ctx: &Ctx, pid: u32, target: Option<String>) -> Follow {
        let (tx, rx) = channel();
        let win64 = game_win64(ctx, pid);
        let observer = win64.clone().map(|w| {
            let cfg = ObserverConfig {
                win64: w,
                steamapps_dirs: super::super::game::steamapps_dirs(ctx),
                app_state_file: None,
            };
            let mut observer = JoinObserver::new(cfg, Some(pid), None, target);
            observer.mark_running();
            observer.ignore_prior_terminal();
            let wake = tx.clone();
            observer.start_watching(move || {
                let _ = wake.send(Msg::Wake);
            });
            observer
        });
        Follow { pid, win64, observer, tx, rx, started: Instant::now(), last: None, stages: Vec::new() }
    }

    fn say(&self, what: &str) {
        eprintln!("[{:5.1}s] game join: {what}", self.started.elapsed().as_secs_f64());
    }

    fn mark_joining(&mut self) {
        if let Some(o) = self.observer.as_mut() {
            o.mark_joining();
        }
    }

    /// Send `req` (budget `s` seconds) and wait for its reply, returning early with the
    /// reason when the game fails, crashes or closes first.
    fn call(&mut self, req: AgentRequest, s: u64) -> Result<AgentResponse, String> {
        self.call_inner(req, s, false)
    }

    /// [`Self::call`], also answering as soon as the game reports the player in the world.
    fn call_until_in_game(&mut self, req: AgentRequest, s: u64) -> Result<AgentResponse, String> {
        self.call_inner(req, s, true)
    }

    fn call_inner(&mut self, req: AgentRequest, s: u64, until_in_game: bool) -> Result<AgentResponse, String> {
        let mut line = request_line(&req)?;
        drop(req);
        let (tx, pid) = (self.tx.clone(), self.pid);
        std::thread::spawn(move || {
            let r = exchange_checked(pid, &line, s);
            crate::gui::passwords::wipe(&mut line);
            let _ = tx.send(Msg::Reply(r));
        });
        loop {
            match self.rx.recv_timeout(POLL) {
                Ok(Msg::Reply(r)) => return r,
                Ok(Msg::Wake) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err("The pipe worker stopped without a reply.".into()),
            }
            if let Some(why) = self.tick() {
                return Err(why);
            }
            // A load must come first, so heartbeats from the world being left never count.
            if until_in_game
                && self.last.as_ref().is_some_and(|(stage, _, _)| *stage == JoinStage::InWorld)
                && self
                    .stages
                    .iter()
                    .any(|s| matches!(s.as_str(), "load_map" | "load_game_data" | "spawning" | "loading_map"))
            {
                return Ok(self.in_game_answer());
            }
        }
    }

    /// The join answer when the diag log says "in game" first: a fresh `state` if the pipe
    /// answers within 5 s, else a plain confirmation.
    fn in_game_answer(&self) -> AgentResponse {
        match exchange_checked(self.pid, &request_line(&AgentRequest::State).unwrap_or_default(), 5) {
            Ok(r) if r.state.is_some() => r,
            _ => AgentResponse { text: Some("in the world (the game log says the player has a body)".into()), ..AgentResponse::ok() },
        }
    }

    /// Fold in the last events after a successful reply (prints the final state).
    fn settle(&mut self) {
        let _ = self.tick();
    }

    /// Poll the observer; print state changes; `Some(reason)` on a terminal failure.
    fn tick(&mut self) -> Option<String> {
        let o = self.observer.as_mut()?;
        let running = super::process::is_alive(self.pid);
        let snap = o.poll(Poll { running, exit_code: None }, Instant::now());
        let stage = snap.snapshot.stage;
        let mods_ready = snap.snapshot.mods.as_ref().map(|m| m.ready);
        let key = (stage, mods_ready, snap.line.clone());
        if self.last.as_ref() != Some(&key) {
            let stage_changed = self.last.as_ref().is_none_or(|(prev, _, _)| *prev != stage);
            let mods_changed = self.last.as_ref().is_none_or(|(_, prev, _)| *prev != mods_ready);
            self.last = Some(key);
            if !matches!(stage, JoinStage::Idle | JoinStage::LaunchGame | JoinStage::BootGame) {
                let stage_key = if snap.typed {
                    stage.as_str()
                } else {
                    snap.legacy.as_ref().map_or(stage.as_str(), |l| l.stage.key())
                };
                if self.stages.last().map(String::as_str) != Some(stage_key) {
                    self.stages.push(stage_key.to_string());
                }
                if stage_changed || mods_changed {
                    self.say(&snap.line);
                }
            }
        }
        match stage {
            JoinStage::Crashed => {
                if let Some(mut c) = snap.crash {
                    if let Some(w64) = &self.win64 {
                        game_watch::crash::symbolize_here(&mut c, w64, SYMBOL_BUDGET);
                    }
                    Some(crash_message(&c))
                } else {
                    Some(snap.line)
                }
            }
            JoinStage::Failed => Some(snap.line),
            JoinStage::Closed => Some(match snap.legacy.as_ref().and_then(|l| l.detail.as_ref()) {
                Some(d) => format!("{} {d}", snap.line),
                None => snap.line,
            }),
            _ => None,
        }
    }
}

/// `ARK crashed: <exception> in <frame>.` plus frame lines and the crash files.
pub(crate) fn crash_message(c: &game_watch::Crash) -> String {
    let mut lines = vec![format!("ARK crashed: {}.", c.headline())];
    lines.extend(c.frame_lines());
    for f in [&c.dump, &c.crashstack].into_iter().flatten() {
        lines.push(format!("  file: {}", f.display()));
    }
    lines.push("Run `OpenARK.exe game crash` for the full stack once ARK's crash window closes.".into());
    lines.join("\n")
}

/// `Win64` of the game process (its exe folder), else the newest OpenARK install's.
pub(super) fn game_win64(ctx: &Ctx, pid: u32) -> Option<PathBuf> {
    super::process::exe_of(pid)
        .filter(|exe| exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case(ctx.game.exe_name())))
        .and_then(|exe| exe.parent().map(PathBuf::from))
        .or_else(|| super::super::game::pick_win64(ctx, false, false).ok())
}


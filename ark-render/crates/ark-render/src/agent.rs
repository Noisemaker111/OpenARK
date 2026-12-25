//! In-game agent channel: serves `ark_contracts::agent` requests from OpenARK (CLI/MCP) on a
//! per-process named pipe (`pipe_name(pid)`) and runs them on the game thread.
//!
//! A dedicated pipe thread only frames JSON lines and queues work; every request executes
//! in `on_game_tick`, called from the bench-owned `UGameEngine::Tick` hook, through the
//! thin `agent_hooks::agent_*` wrappers. Long operations (join, spawn, browser list,
//! wait-for, held movement, screenshot) are polled once per tick until done or timed out.
//! Player actions (`Move`/`Look`/`LevelUp`/`Engrams`/`LearnEngram`/`Action`) route to
//! `play`. Passwords are never logged: log lines carry the op name only.

mod browser;
pub mod events;
mod pipe;
pub mod play;
mod settings;
pub mod ui;

use browser::{drop_passworded, enough_rows, filter_rows, needs_password_phase};

use crate::bench::agent_hooks;

use ark_contracts::agent::{AGENT_PROTOCOL, AgentRequest, AgentResponse, GameState, MoveInput, pipe_name};
use core::ffi::c_void;
use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

const MAX_QUEUE: usize = 64;

/// One queued request: the game thread answers on the channel, the pipe thread formats it.
struct Job {
    req: AgentRequest,
    tx: mpsc::Sender<AgentResponse>,
    deadline: Instant,
}

static QUEUE: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
/// The (browser widget, search type, passworded) the last browser request searched with.
static LAST_BROWSER_FILTER: Mutex<Option<(usize, i32, bool)>> = Mutex::new(None);

/// Long-running work polled on the game thread, one at a time (strict FIFO with the queue).
enum PendingKind {
    Join,
    Spawn { last_press: Option<Instant>, created: bool },
    Browser {
        search: Option<String>,
        max_rows: Option<u32>,
        search_type: i32,
        show_password: bool,
        opened: bool,
        applied: bool,
    },
    WaitFor { what: String },
    Stack { expected: play::StackWait, last_check: Instant },
    /// A learn RPC is issued; polled (throttled) until the unlock replicates or the deadline ends.
    Learn { begin: play::LearnBegin, last_check: Instant },
    Move { input: MoveInput, until: Instant },
    Screenshot { path: String, since: SystemTime, dir: PathBuf },
}

struct Pending {
    kind: PendingKind,
    tx: mpsc::Sender<AgentResponse>,
    deadline: Instant,
}

/// Game-thread state: the active pending job plus a tick-rate FPS meter.
struct GameSide {
    pending: Option<Pending>,
    window_start: Instant,
    window_ticks: u32,
    fps: f32,
}

fn game_side() -> &'static Mutex<GameSide> {
    static G: std::sync::OnceLock<Mutex<GameSide>> = std::sync::OnceLock::new();
    G.get_or_init(|| Mutex::new(GameSide { pending: None, window_start: Instant::now(), window_ticks: 0, fps: 0.0 }))
}
static STARTED: AtomicBool = AtomicBool::new(false);

/// Starts the pipe thread (once per payload generation; client only).
pub fn start() {
    if STARTED.swap(true, Ordering::AcqRel) || !crate::in_shootergame() {
        return;
    }
    if std::thread::Builder::new().name("ark-agent-pipe".into()).spawn(pipe::serve_loop).is_err() {
        STARTED.store(false, Ordering::Release);
        crate::log("agent: pipe thread failed to start");
        return;
    }
    crate::log(&format!("agent: pipe {} serving (protocol {AGENT_PROTOCOL})", pipe_name(pid())));
}

/// Hot-swap: the serve loop notices `host::is_deactivated()` and exits on its own. Queued and
/// running requests are dropped here so their pipe waits end at once with a retry error
/// (`pipe::swapped`); the new payload's game tick never polls this payload's queue.
pub fn on_deactivate() {
    let dropped_queue = QUEUE.try_lock().map(|mut q| std::mem::take(&mut *q).len()).unwrap_or(0);
    let dropped_pending = game_side().try_lock().map(|mut g| g.pending.take().is_some()).unwrap_or(false);
    crate::log(&format!("agent: deactivating for hot-swap (dropped {dropped_queue} queued, running request: {dropped_pending})"));
}

/// Queues `req` for the game thread; the receiver gets its one answer.
fn enqueue_job(req: AgentRequest) -> io::Result<mpsc::Receiver<AgentResponse>> {
    let (tx, rx) = mpsc::channel();
    let deadline = Instant::now() + req_timeout(&req);
    let mut q = QUEUE.lock().map_err(|_| io::Error::other("queue poisoned"))?;
    if q.len() >= MAX_QUEUE {
        return Err(io::Error::other("agent queue full"));
    }
    q.push_back(Job { req, tx, deadline });
    Ok(rx)
}

fn pc_ptr(pc: usize) -> *mut c_void {
    std::ptr::without_provenance_mut(pc)
}

fn pid() -> u32 {
    unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() }
}

/// Op name for logs (never the request payload: a Join carries a password).
pub fn op_name(req: &AgentRequest) -> &'static str {
    match req {
        AgentRequest::Hello => "hello",
        AgentRequest::State => "state",
        AgentRequest::Console { .. } => "console",
        AgentRequest::Chat { .. } => "chat",
        AgentRequest::SettingsGet => "settings_get",
        AgentRequest::SettingsSet { .. } => "settings_set",
        AgentRequest::BrowserList { .. } => "browser_list",
        AgentRequest::Join { .. } => "join",
        AgentRequest::Spawn { .. } => "spawn",
        AgentRequest::Disconnect => "disconnect",
        AgentRequest::Move(_) => "move",
        AgentRequest::Look { .. } => "look",
        AgentRequest::LevelUp { .. } => "level_up",
        AgentRequest::Engrams { .. } => "engrams",
        AgentRequest::LearnEngram { .. } => "learn_engram",
        AgentRequest::Action { .. } => "action",
        AgentRequest::WaitFor { .. } => "wait_for",
        AgentRequest::Screenshot { .. } => "screenshot",
        AgentRequest::Ui => "ui",
        AgentRequest::UiClick { .. } => "ui_click",
        AgentRequest::UiFill { .. } => "ui_fill",
        AgentRequest::UiClose => "ui_close",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    PipeHello,
    Immediate,
    ToPlay,
    PendingJoin,
    PendingSpawn,
    PendingBrowser,
    PendingWait,
    PendingLearn,
    PendingMove,
    PendingScreenshot,
}

/// Where a request runs. Pure, so the routing table is unit-tested.
pub fn route(req: &AgentRequest) -> Route {
    match req {
        AgentRequest::Hello => Route::PipeHello,
        AgentRequest::State | AgentRequest::Console { .. } | AgentRequest::Chat { .. } | AgentRequest::SettingsGet | AgentRequest::SettingsSet { .. } | AgentRequest::Disconnect => Route::Immediate,
        AgentRequest::Ui | AgentRequest::UiClick { .. } | AgentRequest::UiFill { .. } | AgentRequest::UiClose => Route::Immediate,
        AgentRequest::Move(_) => Route::PendingMove,
        AgentRequest::Look { .. } | AgentRequest::LevelUp { .. } | AgentRequest::Engrams { .. } | AgentRequest::Action { .. } => Route::ToPlay,
        AgentRequest::Join { .. } => Route::PendingJoin,
        AgentRequest::Spawn { .. } => Route::PendingSpawn,
        AgentRequest::BrowserList { .. } => Route::PendingBrowser,
        AgentRequest::WaitFor { .. } => Route::PendingWait,
        AgentRequest::LearnEngram { .. } => Route::PendingLearn,
        AgentRequest::Screenshot { .. } => Route::PendingScreenshot,
    }
}

/// How long the pipe thread waits for the game thread to answer, per request.
pub fn req_timeout(req: &AgentRequest) -> Duration {
    let ms = |v: Option<u32>, d: u64| Duration::from_millis(u64::from(v.unwrap_or(u32::try_from(d).unwrap_or(u32::MAX))));
    match req {
        AgentRequest::BrowserList { timeout_ms, .. } => ms(*timeout_ms, 30_000),
        AgentRequest::Join { timeout_ms, .. } => ms(*timeout_ms, 120_000),
        AgentRequest::Spawn { timeout_ms } => ms(*timeout_ms, 90_000),
        AgentRequest::WaitFor { timeout_ms, .. } => ms(*timeout_ms, 60_000),
        // The unlock replicates within a second; a refusal sends nothing, so this is how long one costs.
        AgentRequest::LearnEngram { .. } => Duration::from_secs(4),
        AgentRequest::Move(input) => Duration::from_millis(u64::from(input.ms) + 15_000),
        AgentRequest::Screenshot { .. } => Duration::from_secs(15),
        _ => Duration::from_secs(10),
    }
}

fn hello_response() -> AgentResponse {
    let mut r = AgentResponse::ok();
    r.text = Some(format!(
        "protocol={AGENT_PROTOCOL} payload_version={} pid={} tag={}",
        crate::host::payload_version(),
        pid(),
        crate::PAYLOAD_TAG
    ));
    r
}

/// Phase from the bench observer view (`agent_view`): map, net mode, loading, pawn, controller.
pub fn phase_of(map: &str, _mode: Option<i32>, loading: bool, has_pawn: bool, has_controller: bool) -> &'static str {
    if has_pawn {
        "in_world"
    } else if loading {
        "loading"
    } else if map.eq_ignore_ascii_case("MainMenu") || !has_controller {
        "main_menu"
    } else {
        "character_creation"
    }
}

fn build_state(fps: f32) -> GameState {
    let (map, mode, loading, has_pawn, has_controller) = agent_hooks::agent_view();
    let (location, rotation) = agent_hooks::agent_place();
    let pc = pc_ptr(agent_hooks::agent_controller());
    let player = if has_pawn { play::player_stats(pc) } else { None };
    let facts = if has_pawn { play::live_facts(pc) } else { play::LiveFacts::default() };
    let join = Some(crate::join::snapshot());
    GameState {
        phase: phase_of(&map, mode, loading, has_pawn, has_controller).into(),
        server: (mode == Some(3)).then(|| map.clone()),
        map,
        location,
        rotation,
        player,
        fps,
        join,
        hud_visible: facts.hud_visible,
        hud: facts.hud,
        equipped_weapon: facts.equipped_weapon,
        mounted_dino: facts.mounted_dino,
        is_riding: facts.is_riding,
        own_inventory_items: facts.own_inventory_items,
        remote_inventory: facts.remote_inventory,
        is_falling: facts.is_falling,
        movement_mode: facts.movement_mode,
    }
}

fn no_controller() -> AgentResponse {
    AgentResponse::err("no local player controller yet (the game is still loading); retry in a few seconds")
}

/// Splits `host:port?Password=x?listen` into (clean address, password). Pure.
pub fn split_address_password(raw: &str) -> (String, String) {
    let mut parts = raw.split('?');
    let base = parts.next().unwrap_or("").trim().to_string();
    let mut keep = Vec::new();
    let mut pw = String::new();
    for opt in parts {
        if let Some((k, v)) = opt.split_once('=') {
            if k.eq_ignore_ascii_case("Password") || k.eq_ignore_ascii_case("ServerPassword") {
                pw = v.to_string();
                continue;
            }
        }
        if !opt.is_empty() {
            keep.push(opt);
        }
    }
    let clean = if keep.is_empty() { base } else { format!("{base}?{}", keep.join("?")) };
    (clean, pw)
}

fn execute_immediate(req: &AgentRequest, fps: f32) -> AgentResponse {
    match req {
        AgentRequest::Hello => hello_response(),
        AgentRequest::State => {
            let mut r = AgentResponse::ok();
            r.state = Some(build_state(fps));
            r
        }
        AgentRequest::Console { command } => {
            // `arkprofile start|stop` is the payload's own live profiler, not an ARK command.
            if let Some(out) = crate::diag::liveprofile::console(command) {
                let mut r = AgentResponse::ok();
                r.text = Some(out);
                return r;
            }
            if agent_hooks::agent_any_controller() == 0 {
                return no_controller();
            }
            let out = agent_hooks::agent_console(command);
            crate::log(&format!("agent: console {} -> {} chars", crate::ue::redact_secrets(command), out.len()));
            let mut r = AgentResponse::ok();
            r.text = Some(out);
            r
        }
        AgentRequest::Chat { text } => {
            let pc = agent_hooks::agent_any_controller();
            if pc == 0 {
                return no_controller();
            }
            if !crate::chat::send_as(std::ptr::without_provenance_mut(pc), text) {
                return AgentResponse::err("chat send function not found in this build");
            }
            crate::log(&format!("agent: chat line sent ({} chars)", text.chars().count()));
            let mut r = AgentResponse::ok();
            r.text = Some("chat line sent".into());
            r
        }
        AgentRequest::SettingsGet => settings::settings_get(),
        AgentRequest::SettingsSet { values } => settings::settings_set(values),
        AgentRequest::Disconnect => {
            if agent_hooks::agent_any_controller() == 0 {
                return no_controller();
            }
            let _ = agent_hooks::agent_console("disconnect");
            let mut r = AgentResponse::ok();
            r.text = Some("disconnect sent".into());
            r
        }
        AgentRequest::Look { .. } | AgentRequest::LevelUp { .. } | AgentRequest::Engrams { .. } | AgentRequest::LearnEngram { .. } | AgentRequest::Action { .. } => {
            play::handle(pc_ptr(agent_hooks::agent_controller()), req)
        }
        AgentRequest::Ui => ui_response(Ok(None)),
        AgentRequest::UiClick { target } => ui_response(ui::click(target.trim()).map(Some)),
        AgentRequest::UiFill { field, text } => ui_response(ui::fill(field.trim(), text).map(Some)),
        AgentRequest::UiClose => ui_response(ui::close().map(Some)),
        _ => AgentResponse::err(format!("{} is a long-running operation", op_name(req))),
    }
}

/// A `Ui*` answer: the action's text (or error) plus what is on screen now.
fn ui_response(done: Result<Option<String>, String>) -> AgentResponse {
    let (map, mode, loading, has_pawn, has_controller) = agent_hooks::agent_view();
    let ui = Some(ui::snapshot(phase_of(&map, mode, loading, has_pawn, has_controller), agent_hooks::agent_any_controller()));
    match done {
        Ok(text) => AgentResponse { text, ui, ..AgentResponse::ok() },
        Err(e) => AgentResponse { ui, ..AgentResponse::err(e) },
    }
}

fn pc_ptr_of_controller() -> *mut c_void {
    pc_ptr(agent_hooks::agent_controller())
}

/// Starts the next queued job on the game thread: answers immediate requests inline and
/// parks long ones in `game.pending`. Returns nothing; answers go over each job's channel.
fn start_job(job: Job, game: &mut GameSide) {
    let Job { req, tx, deadline } = job;
    let fps = game.fps;
    match route(&req) {
        Route::PipeHello | Route::Immediate | Route::ToPlay => {
            let _ = tx.send(execute_immediate(&req, fps));
        }
        Route::PendingJoin => {
            let AgentRequest::Join { address, password, timeout_ms, query_port, join_id } = &req else { unreachable!() };
            let queue_only = *timeout_ms == Some(0);
            if !queue_only && agent_hooks::agent_any_controller() == 0 {
                let _ = tx.send(no_controller());
                return;
            }
            let (addr, pw) = split_address_password(address);
            let pw = password.clone().unwrap_or(pw);
            crate::log(&format!(
                "agent: join queued -> {addr} (query port {query_port:?}, join_id={join_id:?}, pw={} chars)",
                pw.len()
            ));
            agent_hooks::agent_join(&addr, *query_port, &pw, join_id.as_deref());
            if queue_only {
                let mut r = AgentResponse::ok();
                r.text = Some("join queued".into());
                r.state = Some(build_state(fps));
                let _ = tx.send(r);
            } else {
                game.pending = Some(Pending { kind: PendingKind::Join, tx, deadline });
            }
        }
        Route::PendingSpawn => {
            game.pending = Some(Pending { kind: PendingKind::Spawn { last_press: None, created: false }, tx, deadline });
        }
        Route::PendingBrowser => {
            let (filter, search, max_rows, show_password) = match &req {
                AgentRequest::BrowserList { filter, search, max_rows, show_password, .. } => (filter.clone(), search.clone(), *max_rows, *show_password),
                _ => unreachable!(),
            };
            // Resolve now so a bad filter fails at once instead of after a full search.
            let Some(search_type) = ark_contracts::agent::browser_search_type(filter.as_deref()) else {
                let _ = tx.send(AgentResponse::err(format!(
                    "unknown server-browser filter '{}'; use one of: {}",
                    filter.as_deref().unwrap_or(""),
                    ark_contracts::agent::BROWSER_FILTER_LIST
                )));
                return;
            };
            // None means show passworded servers too (the default), so a passworded
            // cluster is findable without the caller remembering a flag.
            let show_password = show_password.unwrap_or(true);
            game.pending = Some(Pending {
                kind: PendingKind::Browser {
                    search, max_rows, search_type, show_password, opened: false, applied: false,
                },
                tx,
                deadline,
            });
        }
        Route::PendingWait => {
            let what = match &req {
                AgentRequest::WaitFor { what, .. } => what.clone(),
                _ => unreachable!(),
            };
            if let Some(args) = what.strip_prefix("stack:") {
                match play::StackWait::parse(args) {
                    Ok(expected) => game.pending = Some(Pending {
                        kind: PendingKind::Stack { expected, last_check: Instant::now() }, tx, deadline,
                    }),
                    Err(e) => { let _ = tx.send(AgentResponse::err(e)); }
                }
                return;
            }
            if !matches!(what.as_str(), "world" | "menu" | "pawn" | "loading_done" | "remote_inventory") {
                let _ = tx.send(AgentResponse::err(format!("unknown wait condition '{what}'; use world, menu, pawn, loading_done or remote_inventory")));
                return;
            }
            game.pending = Some(Pending { kind: PendingKind::WaitFor { what }, tx, deadline });
        }
        Route::PendingLearn => {
            let AgentRequest::LearnEngram { name } = &req else { unreachable!() };
            match play::begin_learn(pc_ptr_of_controller(), name) {
                Ok(begin) => {
                    game.pending = Some(Pending { kind: PendingKind::Learn { begin, last_check: Instant::now() }, tx, deadline });
                }
                Err(r) => {
                    let _ = tx.send(r);
                }
            }
        }
        Route::PendingMove => {
            let input = match &req {
                AgentRequest::Move(i) => *i,
                _ => unreachable!(),
            };
            // play::handle applies the first frame and registers the hold; play::tick
            // (called every game tick from on_game_tick) keeps it applied until expiry.
            let first = play::handle(pc_ptr_of_controller(), &AgentRequest::Move(input));
            if !first.ok {
                let _ = tx.send(first);
                return;
            }
            let until = Instant::now() + Duration::from_millis(u64::from(input.ms));
            game.pending = Some(Pending { kind: PendingKind::Move { input, until }, tx, deadline });
        }
        Route::PendingScreenshot => {
            let path = match &req {
                AgentRequest::Screenshot { path } => path.clone(),
                _ => unreachable!(),
            };
            if agent_hooks::agent_any_controller() == 0 {
                let _ = tx.send(no_controller());
                return;
            }
            // HighResShot writes a PNG into FPaths::ScreenShotDir on a later frame; the
            // poll below copies the newest capture to the requested path.
            let _ = agent_hooks::agent_console("HighResShot");
            game.pending = Some(Pending {
                kind: PendingKind::Screenshot { path, since: SystemTime::now(), dir: screenshot_dir() },
                tx,
                deadline,
            });
        }
    }
}

/// A join is done once the player is in the world: in a body, or on the spawn screen (a survivor
/// new to this server, or a dead one), where only `spawn` makes a body. Waiting for a body there
/// held the pipe for the whole join timeout and `spawn` could not run (a rig joining a fresh
/// testmap, 2026-12-14). A returning survivor never sees the spawn screen: the server hands it
/// its body.
fn join_done(phase: &str, spawn_screen_up: bool) -> bool {
    phase == "in_world" || phase == "character_creation" && spawn_screen_up
}

fn wait_condition_met(what: &str, map: &str, mode: Option<i32>, loading: bool, has_pawn: bool, has_controller: bool) -> bool {
    match what {
        "world" => has_controller && !loading,
        "menu" => phase_of(map, mode, loading, has_pawn, has_controller) == "main_menu" && !loading,
        "pawn" => has_pawn,
        "loading_done" => !loading && !map.is_empty(),
        _ => false,
    }
}

/// Polls the pending job once. Returns Some(response) when it finished (or timed out).
fn poll_pending(p: &mut Pending, fps: f32) -> Option<AgentResponse> {
    if Instant::now() >= p.deadline {
        return Some(match &p.kind {
            PendingKind::Browser { search, max_rows, show_password, .. } => {
                // BrowserList answers with whatever matching rows arrived by the deadline,
                // including any first-search rows kept for the password phase.
                let seen = agent_hooks::agent_browser_rows();
                crate::log(&format!(
                    "agent: browser deadline: list ui {}, rows {}",
                    if seen.is_some() { "found" } else { "missing" },
                    seen.as_ref().map_or(0, Vec::len)
                ));
                let now: Vec<ark_contracts::agent::ServerRow> =
                    seen.map_or_else(Vec::new, |rows| drop_passworded(filter_rows(rows, search.as_deref().unwrap_or("")), *show_password));
                let matching = now;
                if matching.is_empty() {
                    AgentResponse::err("the server browser found no matching servers in time; check the search text and --filter (unofficial is the default; password-protected servers are included unless --no-password-servers), and that the game is at the main menu. Steam lists only part of the unofficial servers, so join a known server by address (game join <host:port>)")
                } else {
                    let cap = (*max_rows).unwrap_or(100) as usize;
                    let mut r = AgentResponse::ok();
                    r.servers = Some(matching.into_iter().take(cap).collect());
                    r.text = Some("browser read timed out; returning rows so far".into());
                    r
                }
            }
            PendingKind::Join => AgentResponse::err("join timed out (still connecting, loading mods, or the server is unreachable); check `state`"),
            PendingKind::Spawn { .. } => AgentResponse::err("spawn timed out; the character may still be loading (try `state`, then spawn again)"),
            PendingKind::WaitFor { what } => AgentResponse::err(format!("timed out waiting for '{what}'; check `state`")),
            PendingKind::Stack { .. } => AgentResponse::err("timed out waiting for replicated stack ownership"),
            PendingKind::Learn { begin, .. } => {
                let pc = pc_ptr_of_controller();
                let now = play::player_stats(pc).map_or(begin.points_before, |s| s.engram_points);
                let text = play::learn_outcome_text(&begin.row, false, begin.points_before, now);
                AgentResponse::err(format!("{text} — timed out waiting for the unlock to replicate; run `game engrams` to check (the server enforces level, cost and prerequisites)"))
            }
            PendingKind::Move { .. } => AgentResponse::ok(),
            PendingKind::Screenshot { .. } => AgentResponse::err("screenshot timed out (no capture landed); try again"),
        });
    }
    match &mut p.kind {
        PendingKind::Join => {
            let (map, mode, loading, has_pawn, has_controller) = agent_hooks::agent_view();
            let phase = phase_of(&map, mode, loading, has_pawn, has_controller);
            join_done(phase, phase == "character_creation" && ui::open_widgets().iter().any(|w| w.visible && w.native == "UI_Spawn")).then(|| {
                let mut r = AgentResponse::ok();
                r.state = Some(build_state(fps));
                r
            })
        }
        PendingKind::WaitFor { what } if what.as_str() == "remote_inventory" => {
            let open = play::live_facts(pc_ptr_of_controller()).remote_inventory.is_some();
            open.then(AgentResponse::ok)
        }
        PendingKind::Spawn { last_press, created } => {
            let pc = agent_hooks::agent_controller();
            if pc != 0 && agent_hooks::agent_pawn(pc) {
                let mut r = AgentResponse::ok();
                r.state = Some(build_state(fps));
                return Some(r);
            }
            if pc != 0 && last_press.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
                let (pressed, now_created) = agent_hooks::agent_spawn_press(pc, *created);
                *created = now_created;
                if pressed {
                    *last_press = Some(Instant::now());
                }
            }
            None
        }
        PendingKind::Browser { search, max_rows, search_type, show_password, opened, applied } => {
            let rows = match agent_hooks::agent_browser_rows() {
                Some(r) => r,
                None => {
                    if !*opened {
                        *opened = agent_hooks::agent_open_browser();
                        if *opened {
                            crate::log("agent: browser opened (session list button clicked)");
                        }
                    }
                    return None;
                }
            };
            if !*applied {
                // Set the session filter (type + password checkbox) before the search runs:
                // the widget defaults to Official, and FindSessions_Internal re-reads the
                // combo/checkbox when it starts. A later request with the same filter on the
                // same open list reuses that search instead of restarting it.
                let checked = needs_password_phase(*search_type, *show_password);
                let key = (agent_hooks::agent_browser_ui(), *search_type, checked);
                let mut last = LAST_BROWSER_FILTER.lock().unwrap_or_else(|p| p.into_inner());
                if *last == Some(key) {
                    *applied = true;
                    crate::log(&format!("agent: browser filter already applied (search type {search_type}, passworded {checked}); reusing the search"));
                } else {
                    match agent_hooks::agent_apply_browser_filter(*search_type, checked) {
                        Ok(true) => {
                            *applied = true;
                            *last = Some(key);
                            crate::log(&format!("agent: browser filter applied (search type {search_type}, passworded {checked}); searching"));
                        }
                        Ok(false) => return None, // list widget not up yet; retry next tick
                        Err(e) => return Some(AgentResponse::err(e)),
                    }
                }
            }
            if agent_hooks::agent_browser_searching() {
                return None; // bFindSessions still pending: Tick has not run our search yet
            }
            let filtered = drop_passworded(filter_rows(rows, search.as_deref().unwrap_or("")), *show_password);
            // One search per filter. Re-triggering a search while ASE's Steam search is still
            // streaming crashed the game in FMallocBinned::FreeInternal on a worker thread
            // (live 2026-12-13, at the old half-budget phase switch), so there is no second pass:
            // the checkbox is strict, so a request shows passworded servers OR open ones.
            // ASE's search never sends the name to Steam (DoFindSessions -> FindSessions takes no
            // text); Steam returned ~3,100 passworded unofficial rows in 6 min live, which may
            // not include a given server, so join by address when the name is not listed.
            let cap = (*max_rows).unwrap_or(100) as usize;
            if !enough_rows(filtered.len(), cap, search.as_deref().unwrap_or("")) {
                return None; // the Steam search is streaming in; more rows may match
            }
            let mut r = AgentResponse::ok();
            r.servers = Some(filtered.into_iter().take(cap).collect());
            Some(r)
        }
        PendingKind::Stack { expected, last_check } => {
            if last_check.elapsed() < Duration::from_millis(100) { return None; }
            *last_check = Instant::now();
            expected.observe(pc_ptr_of_controller())
        }
        PendingKind::WaitFor { what } => {
            let (map, mode, loading, has_pawn, has_controller) = agent_hooks::agent_view();
            wait_condition_met(what, &map, mode, loading, has_pawn, has_controller).then(|| {
                let mut r = AgentResponse::ok();
                r.state = Some(build_state(fps));
                r
            })
        }
        PendingKind::Learn { begin, last_check } => {
            // Re-reading every engram entry each tick is wasteful; the unlock's
            // replication lands well within a 250 ms cadence.
            if last_check.elapsed() < Duration::from_millis(250) {
                return None;
            }
            *last_check = Instant::now();
            let pc = pc_ptr_of_controller();
            let rows = play::engram_rows(pc).unwrap_or_default();
            if play::learned_now(&rows, &begin.row.blueprint) {
                let points_after = play::player_stats(pc).map_or(begin.points_before, |s| s.engram_points);
                Some(play::learn_response(begin, &rows, true, points_after))
            } else {
                None
            }
        }
        PendingKind::Move { input, until } => {
            // The hold itself is driven by play::tick every game tick; here we only
            // wait out the wall-clock hold so the answer lands when the input ends.
            (Instant::now() >= *until).then(|| {
                let mut r = AgentResponse::ok();
                r.text = Some(format!("held input for {} ms", input.ms));
                r
            })
        }
        PendingKind::Screenshot { path, since, dir } => match newest_png_after(dir, *since) {
            Some(found) => {
                let dest = PathBuf::from(path.as_str());
                if let Some(parent) = dest.parent() {
                    if !parent.as_os_str().is_empty() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                }
                match std::fs::copy(&found, &dest) {
                    Ok(_) => {
                        let mut r = AgentResponse::ok();
                        r.text = Some(dest.display().to_string());
                        Some(r)
                    }
                    Err(e) => Some(AgentResponse::err(format!("screenshot captured but copy to {} failed: {e}", dest.display()))),
                }
            }
            None => None,
        },
    }
}

/// Newest `.png` in `dir` modified at/after `since` (2 s slack for clock granularity).
pub fn newest_png_after(dir: &Path, since: SystemTime) -> Option<PathBuf> {
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("png")) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let Ok(modified) = meta.modified() else { continue };
        if modified + Duration::from_secs(2) < since {
            continue;
        }
        if best.as_ref().is_none_or(|(t, _)| modified > *t) {
            best = Some((modified, path));
        }
    }
    best.map(|(_, p)| p)
}

/// `FPaths::ScreenShotDir()` resolved live; falls back to `<ShooterGame>/Saved/Screenshots`.
pub fn screenshot_dir() -> PathBuf {
    if let Some(addr) = crate::ue::sym("?ScreenShotDir@FPaths@@SA?AVFString@@XZ") {
        type ScreenShotDir = unsafe extern "system" fn(*mut crate::ue::FString);
        let f: ScreenShotDir = unsafe { game_toolkit::call::transmute_addr(addr) };
        let mut out = crate::ue::FString::empty();
        unsafe { f(&mut out) };
        let s = crate::ue::read_fstring(&out);
        if let Some(free_addr) = crate::ue::sym("?Free@FMemory@@SAXPEAX@Z") {
            type Free = unsafe extern "system" fn(*mut c_void);
            let free: Free = unsafe { game_toolkit::call::transmute_addr(free_addr) };
            if !out.data.is_null() {
                unsafe { free(out.data.cast::<c_void>()) };
            }
        }
        if !s.is_empty() {
            return PathBuf::from(s);
        }
    }
    crate::exe_dir().join("..").join("Saved").join("Screenshots")
}

/// Game-thread drain, called once per engine tick from the bench tick hook.
/// `dt_secs` is the engine tick delta, forwarded to `play::tick` (held movement/fire).
pub fn on_game_tick(dt_secs: f32) {
    if !agent_hooks::agent_engine_ready() {
        return;
    }
    play::tick(pc_ptr_of_controller(), dt_secs);
    events::on_tick(|| {
        let (map, mode, loading, has_pawn, has_controller) = agent_hooks::agent_view();
        (phase_of(&map, mode, loading, has_pawn, has_controller), map, has_pawn, agent_hooks::agent_any_controller())
    });
    let Ok(mut game) = game_side().lock() else { return };
    game.window_ticks += 1;
    let elapsed = game.window_start.elapsed();
    if elapsed >= Duration::from_millis(500) {
        game.fps = game.window_ticks as f32 / elapsed.as_secs_f32();
        game.window_start = Instant::now();
        game.window_ticks = 0;
    }
    if let Some(mut p) = game.pending.take() {
        match poll_pending(&mut p, game.fps) {
            Some(resp) => {
                let _ = p.tx.send(resp);
            }
            None => game.pending = Some(p),
        }
    }
    if game.pending.is_none() {
        if let Ok(mut q) = QUEUE.try_lock() {
            if let Some(job) = q.pop_front() {
                drop(q);
                start_job(job, &mut game);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_splits_lines_and_keeps_partial_tail() {
        use pipe::split_lines;
        let mut buf: Vec<u8> = b"{\"op\":\"state\"}\n{\"op\":\"con".to_vec();
        assert_eq!(split_lines(&mut buf), vec!["{\"op\":\"state\"}"]);
        assert_eq!(buf, b"{\"op\":\"con".to_vec());
        buf.extend_from_slice(b"sole\",\"command\":\"stat fps\"}\r\n");
        let lines = split_lines(&mut buf);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with("\"stat fps\"}"));
        assert!(buf.is_empty());
    }

    #[test]
    fn a_hot_swap_ends_the_pipe_wait_instead_of_the_full_budget() {
        // Live 2026-12-13: a swap mid-join left the pipe waiting 296 s for a dead game tick.
        let (tx, rx) = mpsc::channel::<AgentResponse>();
        let t0 = Instant::now();
        let r = pipe::await_answer(&rx, "join", Duration::from_secs(300), Duration::ZERO, || true);
        assert!(!r.ok && r.error.as_deref().unwrap_or("").contains("swapped while join"), "{r:?}");
        assert!(t0.elapsed() < Duration::from_secs(2));
        // Dropped work (on_deactivate takes the queue/pending) disconnects the channel.
        drop(tx);
        let r = pipe::await_answer(&rx, "spawn", Duration::from_secs(300), Duration::ZERO, || false);
        assert!(r.error.as_deref().unwrap_or("").contains("swapped while spawn"));
        // A normal answer still wins.
        let (tx, rx) = mpsc::channel::<AgentResponse>();
        tx.send(AgentResponse::ok()).unwrap();
        assert!(pipe::await_answer(&rx, "state", Duration::from_secs(5), Duration::ZERO, || false).ok);
        // No answer: the error names the request's own wait, not wait + grace.
        let (_tx, rx) = mpsc::channel::<AgentResponse>();
        let r = pipe::await_answer(&rx, "state", Duration::from_millis(30), Duration::from_millis(20), || false);
        assert!(r.error.unwrap().contains("timed out after 30 ms"));
    }

    #[test]
    fn json_line_roundtrips_through_contract() {
        let req: AgentRequest = serde_json::from_str("{\"op\":\"join\",\"address\":\"1.2.3.4:7777\",\"password\":\"x\"}").unwrap();
        assert_eq!(route(&req), Route::PendingJoin);
        assert_eq!(op_name(&req), "join");
    }

    #[test]
    fn routing_covers_every_variant() {
        use AgentRequest::*;
        let cases: &[(AgentRequest, Route)] = &[
            (Hello, Route::PipeHello),
            (State, Route::Immediate),
            (Console { command: "stat fps".into() }, Route::Immediate),
            (Chat { text: "ai hi".into() }, Route::Immediate),
            (SettingsGet, Route::Immediate),
            (SettingsSet { values: vec![] }, Route::Immediate),
            (Disconnect, Route::Immediate),
            (Move(MoveInput::default()), Route::PendingMove),
            (Look { yaw: 1.0, pitch: 2.0 }, Route::ToPlay),
            (LevelUp { stat: "health".into() }, Route::ToPlay),
            (Engrams { learnable_only: false }, Route::ToPlay),
            (LearnEngram { name: "x".into() }, Route::PendingLearn),
            (Action { name: "use".into() }, Route::ToPlay),
            (Join { address: "a".into(), password: None, timeout_ms: None, query_port: None, join_id: None }, Route::PendingJoin),
            (Spawn { timeout_ms: None }, Route::PendingSpawn),
            (BrowserList { filter: None, search: None, max_rows: None, show_password: None, timeout_ms: None }, Route::PendingBrowser),
            (WaitFor { what: "pawn".into(), timeout_ms: None }, Route::PendingWait),
            (Screenshot { path: "x.png".into() }, Route::PendingScreenshot),
            (Ui, Route::Immediate),
            (UiClick { target: "accept".into() }, Route::Immediate),
            (UiFill { field: "password".into(), text: "x".into() }, Route::Immediate),
            (UiClose, Route::Immediate),
        ];
        for (req, want) in cases {
            assert_eq!(route(req), *want, "op {}", op_name(req));
            let _ = op_name(req); // exhaustive-exercise: every variant names without payload
        }
    }

    #[test]
    fn timeouts_use_contract_defaults() {
        assert_eq!(req_timeout(&AgentRequest::Join { address: "a".into(), password: None, timeout_ms: None, query_port: None, join_id: None }), Duration::from_secs(120));
        assert_eq!(req_timeout(&AgentRequest::Join { address: "a".into(), password: None, timeout_ms: Some(5_000), query_port: Some(27015), join_id: Some("j-1".into()) }), Duration::from_millis(5_000));
        assert_eq!(req_timeout(&AgentRequest::Spawn { timeout_ms: None }), Duration::from_secs(90));
        assert_eq!(req_timeout(&AgentRequest::BrowserList { filter: None, search: None, max_rows: None, show_password: None, timeout_ms: None }), Duration::from_secs(30));
        assert_eq!(req_timeout(&AgentRequest::Move(MoveInput { ms: 500, ..MoveInput::default() })), Duration::from_millis(15_500));
        assert_eq!(req_timeout(&AgentRequest::LearnEngram { name: "Stone Pick".into() }), Duration::from_secs(30));
    }

    #[test]
    fn phase_mapping_matches_bench_observer() {
        assert_eq!(phase_of("TheIsland", Some(3), false, true, true), "in_world");
        assert_eq!(phase_of("TheIsland", Some(3), true, false, true), "loading");
        assert_eq!(phase_of("MainMenu", Some(0), false, false, true), "main_menu");
        assert_eq!(phase_of("TheIsland", Some(3), false, false, true), "character_creation");
        assert_eq!(phase_of("", None, false, false, false), "main_menu");
    }

    #[test]
    fn a_join_ends_in_a_body_or_on_the_spawn_screen() {
        assert!(join_done("in_world", false));
        assert!(join_done("character_creation", true), "a new survivor: spawn makes the body");
        assert!(!join_done("character_creation", false), "in the world, the body not handed over yet");
        assert!(!join_done("loading", true));
        assert!(!join_done("main_menu", false));
    }

    #[test]
    fn wait_conditions_read_the_view() {
        assert!(wait_condition_met("pawn", "M", Some(3), false, true, true));
        assert!(!wait_condition_met("pawn", "M", Some(3), false, false, true));
        assert!(wait_condition_met("menu", "MainMenu", Some(0), false, false, true));
        assert!(wait_condition_met("loading_done", "M", Some(0), false, false, false));
        assert!(!wait_condition_met("loading_done", "M", Some(0), true, false, false));
        assert!(!wait_condition_met("bogus", "M", Some(0), false, false, false));
    }

    #[test]
    fn address_password_split_never_keeps_password_in_address() {
        assert_eq!(split_address_password("1.2.3.4:7777?Password=secret"), ("1.2.3.4:7777".into(), "secret".into()));
        assert_eq!(split_address_password("1.2.3.4:7777?listen?ServerPassword=pw?foo=bar"), ("1.2.3.4:7777?listen?foo=bar".into(), "pw".into()));
        assert_eq!(split_address_password("play.example.com:7777"), ("play.example.com:7777".into(), String::new()));
    }

    #[test]
    fn newest_png_after_picks_freshest_and_respects_window() {
        let dir = std::env::temp_dir().join(format!("openark-agent-test-{}", pid()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.png"), b"a").unwrap();
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(dir.join("b.png"), b"b").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let now = SystemTime::now();
        assert_eq!(newest_png_after(&dir, now - Duration::from_secs(3600)).unwrap().file_name().unwrap(), "b.png");
        assert_eq!(newest_png_after(&dir, now + Duration::from_secs(3600)), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hello_names_protocol_without_game_thread() {
        let r = hello_response();
        assert!(r.ok);
        assert!(r.text.unwrap().contains(&format!("protocol={AGENT_PROTOCOL}")));
    }

    #[test]
    fn build_state_populates_join_snapshot_and_round_trips() {
        crate::join::on_join_request(&ark_contracts::join::JoinRequest {
            schema: ark_contracts::join::JOIN_STATE_SCHEMA,
            join_id: "j-agent-state-1".into(),
            source: ark_contracts::join::JoinSource::AgentPipe,
            server_label: "The Island".into(),
            address: "203.0.113.166:7777".into(),
            query_port: 27015,
            expected_map: Some("TheIsland".into()),
            password: None,
            started_unix_ms: 1_700_000_000_000,
        });
        let st = build_state(60.0);
        let snap = st.join.as_ref().expect("GameState.join populated from JoinCoordinator");
        assert_eq!(snap.join_id, "j-agent-state-1");
        assert_eq!(snap.stage, ark_contracts::join::JoinStage::QueryServer);
        let mut resp = AgentResponse::ok();
        resp.state = Some(st.clone());
        let line = serde_json::to_string(&resp).unwrap();
        assert!(!line.contains('\n'));
        let decoded: AgentResponse = serde_json::from_str(&line).unwrap();
        assert_eq!(decoded.state, Some(st));
    }
}

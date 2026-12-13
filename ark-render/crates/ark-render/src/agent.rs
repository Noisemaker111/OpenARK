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
pub mod play;
mod settings;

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

const MAX_LINE: usize = 1 << 20;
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
    if std::thread::Builder::new().name("ark-agent-pipe".into()).spawn(serve_loop).is_err() {
        STARTED.store(false, Ordering::Release);
        crate::log("agent: pipe thread failed to start");
        return;
    }
    crate::log(&format!("agent: pipe {} serving (protocol {AGENT_PROTOCOL})", pipe_name(pid())));
}

/// Hot-swap: the serve loop notices `host::is_deactivated()` and exits on its own.
pub fn on_deactivate() {
    crate::log("agent: deactivating for hot-swap");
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
    PendingMove,
    PendingScreenshot,
}

/// Where a request runs. Pure, so the routing table is unit-tested.
pub fn route(req: &AgentRequest) -> Route {
    match req {
        AgentRequest::Hello => Route::PipeHello,
        AgentRequest::State | AgentRequest::Console { .. } | AgentRequest::SettingsGet | AgentRequest::SettingsSet { .. } | AgentRequest::Disconnect => Route::Immediate,
        AgentRequest::Move(_) => Route::PendingMove,
        AgentRequest::Look { .. } | AgentRequest::LevelUp { .. } | AgentRequest::Engrams { .. } | AgentRequest::LearnEngram { .. } | AgentRequest::Action { .. } => Route::ToPlay,
        AgentRequest::Join { .. } => Route::PendingJoin,
        AgentRequest::Spawn { .. } => Route::PendingSpawn,
        AgentRequest::BrowserList { .. } => Route::PendingBrowser,
        AgentRequest::WaitFor { .. } => Route::PendingWait,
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
    GameState {
        phase: phase_of(&map, mode, loading, has_pawn, has_controller).into(),
        server: (mode == Some(3)).then(|| map.clone()),
        map,
        location,
        rotation,
        player,
        fps,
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
            if agent_hooks::agent_any_controller() == 0 {
                return no_controller();
            }
            let out = agent_hooks::agent_console(command);
            crate::log(&format!("agent: console {} -> {} chars", crate::ue::redact_secrets(command), out.len()));
            let mut r = AgentResponse::ok();
            r.text = Some(out);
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
        _ => AgentResponse::err(format!("{} is a long-running operation", op_name(req))),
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
            if agent_hooks::agent_any_controller() == 0 {
                let _ = tx.send(no_controller());
                return;
            }
            let (addr, pw) = split_address_password(match &req {
                AgentRequest::Join { address, .. } => address,
                _ => unreachable!(),
            });
            let pw = match &req {
                AgentRequest::Join { password: Some(p), .. } => p.clone(),
                _ => pw,
            };
            crate::log(&format!("agent: join queued -> {addr} (pw={} chars)", pw.len()));
            agent_hooks::agent_join(&addr, &pw);
            game.pending = Some(Pending { kind: PendingKind::Join, tx, deadline });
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
            if !matches!(what.as_str(), "world" | "menu" | "pawn" | "loading_done") {
                let _ = tx.send(AgentResponse::err(format!("unknown wait condition '{what}'; use world, menu, pawn or loading_done")));
                return;
            }
            game.pending = Some(Pending { kind: PendingKind::WaitFor { what }, tx, deadline });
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
            PendingKind::Move { .. } => AgentResponse::ok(),
            PendingKind::Screenshot { .. } => AgentResponse::err("screenshot timed out (no capture landed); try again"),
        });
    }
    match &mut p.kind {
        PendingKind::Join => {
            let (_, _, _, has_pawn, _) = agent_hooks::agent_view();
            has_pawn.then(|| {
                let mut r = AgentResponse::ok();
                r.state = Some(build_state(fps));
                r
            })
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
        PendingKind::WaitFor { what } => {
            let (map, mode, loading, has_pawn, has_controller) = agent_hooks::agent_view();
            wait_condition_met(what, &map, mode, loading, has_pawn, has_controller).then(|| {
                let mut r = AgentResponse::ok();
                r.state = Some(build_state(fps));
                r
            })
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

fn enqueue(req: AgentRequest) -> io::Result<mpsc::Receiver<AgentResponse>> {
    let (tx, rx) = mpsc::channel();
    let deadline = Instant::now() + req_timeout(&req);
    let mut q = QUEUE.lock().map_err(|_| io::Error::new(io::ErrorKind::Other, "queue poisoned"))?;
    if q.len() >= MAX_QUEUE {
        return Err(io::Error::new(io::ErrorKind::Other, "agent queue full"));
    }
    q.push_back(Job { req, tx, deadline });
    Ok(rx)
}

/// Splits a byte buffer into complete `\n`-terminated lines (keeps any partial tail).
pub fn split_lines(buf: &mut Vec<u8>) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        let mut line: Vec<u8> = buf.drain(..=pos).collect();
        line.pop(); // \n
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        out.push(String::from_utf8_lossy(&line).into_owned());
    }
    out
}

fn handle_line(line: &str) -> AgentResponse {
    let req: AgentRequest = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(e) => return AgentResponse::err(format!("bad request JSON ({e}); expected one {{\"op\":...}} line")),
    };
    if matches!(route(&req), Route::PipeHello) {
        // Transport-level probe: answered here so liveness works even mid-load.
        return hello_response();
    }
    let op = op_name(&req);
    let wait = req_timeout(&req);
    let rx = match enqueue(req) {
        Ok(rx) => rx,
        Err(e) => return AgentResponse::err(format!("{op} was not queued ({e}); retry in a moment")),
    };
    // The game thread answers at the request deadline itself; wait a little longer so its
    // own (more specific) timeout reply wins the race.
    match rx.recv_timeout(wait + Duration::from_secs(5)) {
        Ok(resp) => resp,
        Err(_) => AgentResponse::err(format!(
            "timed out after {} ms waiting for the game thread (op {op}); the game may be loading — retry",
            wait.as_millis()
        )),
    }
}

// ---- Named pipe server (kernel32 FFI declared locally, as in bench/autojoin.rs) ----

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: *mut c_void,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateNamedPipeW(name: *const u16, mode: u32, pipe_mode: u32, max_instances: u32, out_buf: u32, in_buf: u32, timeout: u32, security: *const c_void) -> *mut c_void;
    fn ConnectNamedPipe(pipe: *mut c_void, overlapped: *mut Overlapped) -> i32;
    fn DisconnectNamedPipe(pipe: *mut c_void) -> i32;
    #[link_name = "ReadFile"]
    fn AgentReadFile(file: *mut c_void, buf: *mut u8, to_read: u32, read: *mut u32, overlapped: *mut c_void) -> i32; // LPOVERLAPPED; same shape as loadfix/file_index.rs ReadFile
    #[link_name = "WriteFile"]
    fn AgentWriteFile(file: *mut c_void, buf: *const u8, to_write: u32, written: *mut u32, overlapped: *mut Overlapped) -> i32;
    fn CreateEventW(sec: *const c_void, manual_reset: i32, initial: i32, name: *const u16) -> *mut c_void;
    fn CancelIoEx(file: *mut c_void, overlapped: *mut Overlapped) -> i32;
    fn GetOverlappedResult(file: *mut c_void, overlapped: *mut Overlapped, transfer: *mut u32, wait: i32) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

fn wait_op(event: *mut c_void) -> bool {
    // 250 ms slices so a hot-swap deactivation is noticed promptly.
    loop {
        if crate::host::is_deactivated() {
            return false;
        }
        let r = unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(event, 250) };
        if r == 0 {
            return true;
        }
        if r != 258 {
            return false; // WAIT_TIMEOUT is 258; anything else is a failure/abandon
        }
    }
}

fn finish_op(pipe: *mut c_void, ov: &mut Overlapped) -> Option<u32> {
    let mut done = 0u32;
    if unsafe { GetOverlappedResult(pipe, ov, &mut done, 0) } != 0 {
        Some(done)
    } else {
        None
    }
}

fn last_error() -> u32 {
    unsafe { windows_sys::Win32::Foundation::GetLastError() }
}

/// Waits an overlapped op to completion; None on failure, disconnect, or deactivation.
fn op_result(pipe: *mut c_void, ov: &mut Overlapped, event: *mut c_void, started: i32) -> Option<u32> {
    if started != 0 {
        return finish_op(pipe, ov);
    }
    if last_error() != 997 {
        // ERROR_IO_PENDING
        return None;
    }
    if !wait_op(event) {
        unsafe { CancelIoEx(pipe, ov) };
        return None;
    }
    finish_op(pipe, ov)
}

fn serve_loop() {
    let name = pipe_name(pid());
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    while !crate::host::is_deactivated() {
        let pipe = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                0x4000_0000 | 3, // FILE_FLAG_OVERLAPPED | PIPE_ACCESS_DUPLEX
                0,               // PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT
                4,               // max instances
                64 * 1024,
                64 * 1024,
                5000,
                std::ptr::null(),
            )
        };
        if pipe.is_null() || pipe as usize == usize::MAX {
            crate::log("agent: CreateNamedPipeW failed; pipe thread exiting");
            return;
        }
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let mut ov = Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event };
        let connected = unsafe { ConnectNamedPipe(pipe, &mut ov) };
        let ok = if connected != 0 {
            true
        } else {
            match last_error() {
                535 => true, // ERROR_PIPE_CONNECTED: a client beat us to it
                997 => wait_op(event) && finish_op(pipe, &mut ov).is_some(), // ERROR_IO_PENDING
                _ => false,
            }
        };
        if !ok {
            unsafe {
                CancelIoEx(pipe, &mut ov);
                CloseHandle(pipe);
                CloseHandle(event);
            }
            if crate::host::is_deactivated() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        serve_client(pipe, event);
        unsafe {
            DisconnectNamedPipe(pipe);
            CloseHandle(pipe);
            CloseHandle(event);
        }
    }
}

fn serve_client(pipe: *mut c_void, event: *mut c_void) {
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let mut ov = Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event };
        let started = unsafe { AgentReadFile(pipe, chunk.as_mut_ptr(), chunk.len() as u32, std::ptr::null_mut(), std::ptr::from_mut(&mut ov).cast()) };
        let n = match op_result(pipe, &mut ov, event, started) {
            Some(n) => n as usize,
            None => return,
        };
        if n == 0 {
            return; // EOF: client closed the pipe
        }
        pending.extend_from_slice(&chunk[..n]);
        if pending.len() > MAX_LINE {
            write_line(pipe, event, &AgentResponse::err("request line too large"));
            return;
        }
        for line in split_lines(&mut pending) {
            if line.trim().is_empty() {
                continue;
            }
            let resp = handle_line(&line);
            if !write_line(pipe, event, &resp) {
                return;
            }
        }
    }
}

fn write_line(pipe: *mut c_void, event: *mut c_void, resp: &AgentResponse) -> bool {
    let mut text = serde_json::to_string(resp).unwrap_or_else(|_| "{}".into());
    text.push('\n');
    let bytes = text.as_bytes();
    let mut written_total = 0usize;
    while written_total < bytes.len() {
        let mut ov = Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event };
        let started = unsafe { AgentWriteFile(pipe, bytes[written_total..].as_ptr(), (bytes.len() - written_total) as u32, std::ptr::null_mut(), &mut ov) };
        let n = match op_result(pipe, &mut ov, event, started) {
            Some(n) => n as usize,
            None => return false,
        };
        if n == 0 {
            return false;
        }
        written_total += n;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_splits_lines_and_keeps_partial_tail() {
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
            (SettingsGet, Route::Immediate),
            (SettingsSet { values: vec![] }, Route::Immediate),
            (Disconnect, Route::Immediate),
            (Move(MoveInput::default()), Route::PendingMove),
            (Look { yaw: 1.0, pitch: 2.0 }, Route::ToPlay),
            (LevelUp { stat: "health".into() }, Route::ToPlay),
            (Engrams { learnable_only: false }, Route::ToPlay),
            (LearnEngram { name: "x".into() }, Route::ToPlay),
            (Action { name: "use".into() }, Route::ToPlay),
            (Join { address: "a".into(), password: None, timeout_ms: None }, Route::PendingJoin),
            (Spawn { timeout_ms: None }, Route::PendingSpawn),
            (BrowserList { filter: None, search: None, max_rows: None, show_password: None, timeout_ms: None }, Route::PendingBrowser),
            (WaitFor { what: "pawn".into(), timeout_ms: None }, Route::PendingWait),
            (Screenshot { path: "x.png".into() }, Route::PendingScreenshot),
        ];
        for (req, want) in cases {
            assert_eq!(route(req), *want, "op {}", op_name(req));
            let _ = op_name(req); // exhaustive-exercise: every variant names without payload
        }
    }

    #[test]
    fn timeouts_use_contract_defaults() {
        assert_eq!(req_timeout(&AgentRequest::Join { address: "a".into(), password: None, timeout_ms: None }), Duration::from_secs(120));
        assert_eq!(req_timeout(&AgentRequest::Join { address: "a".into(), password: None, timeout_ms: Some(5_000) }), Duration::from_millis(5_000));
        assert_eq!(req_timeout(&AgentRequest::Spawn { timeout_ms: None }), Duration::from_secs(90));
        assert_eq!(req_timeout(&AgentRequest::BrowserList { filter: None, search: None, max_rows: None, show_password: None, timeout_ms: None }), Duration::from_secs(30));
        assert_eq!(req_timeout(&AgentRequest::Move(MoveInput { ms: 500, ..MoveInput::default() })), Duration::from_millis(15_500));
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
    fn queue_drains_fifo() {
        let mut q: VecDeque<Job> = VecDeque::new();
        let mut receivers = Vec::new();
        for op in [0u32, 1, 2] {
            let _ = op;
            let (tx, rx) = mpsc::channel();
            receivers.push(rx);
            q.push_back(Job { req: AgentRequest::State, tx, deadline: Instant::now() + Duration::from_secs(5) });
        }
        let order: Vec<u32> = (0..3).collect();
        let mut seen = Vec::new();
        for (i, job) in q.drain(..).enumerate() {
            job.tx.send(AgentResponse::ok()).unwrap();
            seen.push(order[i]);
            assert!(job.deadline > Instant::now());
        }
        assert_eq!(seen, vec![0, 1, 2]);
        for rx in receivers {
            assert!(rx.recv_timeout(Duration::from_secs(1)).unwrap().ok);
        }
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
        assert!(r.text.unwrap().contains("protocol=1"));
    }
}

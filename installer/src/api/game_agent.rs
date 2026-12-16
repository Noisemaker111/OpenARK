//! `game hello|state|console|settings|browser|join|spawn|disconnect|move|look|level-up|
//! engrams|learn|action|wheel|map-tames|craft|wait|screenshot|ui|click|fill|close|goto`: drive the running ShooterGame through the payload's
//! agent pipe (`ark_contracts::agent`: `\\.\pipe\openark-agent-<pid>`, one JSON line each way).
//!
//! The pid is found from the running ShooterGame.exe unless `--pid` says otherwise. `game join`
//! takes its password from `--password-stdin` (CLI), `--password` (MCP) or `--use-saved-password`
//! (the DPAPI store the GUI fills); passwords are never put in output, errors or logs. `game
//! settings` edits `GameUserSettings.ini` directly when ARK is closed (or `--ini` forces a file).
//! `game screenshot` is the one exception: OpenARK captures the game window itself (`screenshot.rs`).

use super::{process, servers, Arg, Command, Ctx};
use ark_contracts::agent::{BROWSER_FILTER_LIST, browser_search_type, pipe_name, AgentRequest, AgentResponse, MoveInput};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::time::{Duration, Instant};

mod events;
mod goto;
mod join;
mod screenshot;
mod settings_ini;
mod ui;

pub use events::Events;
pub use goto::Goto;
pub use join::Join;
pub use ui::{Click, Close, Fill, Ui};

const PID_ARG: Arg = Arg::number("pid", "Game process id (default: the running ShooterGame.exe)");
const TIMEOUT_ARG: Arg = Arg::number("timeout", "Seconds to wait for the game to answer");

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct PipeArgs {
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}

/// Seconds budget: caller's `--timeout`, else the command default, clamped to a sane range.
fn secs(v: Option<u64>, default: u64) -> u64 {
    v.unwrap_or(default).clamp(1, 3600)
}

fn resolve_pid(ctx: &Ctx, pid: Option<u64>) -> Result<u32, String> {
    if let Some(p) = pid {
        let p = u32::try_from(p).map_err(|_| format!("--pid {p} is out of range."))?;
        if p == 0 {
            return Err("--pid needs a process id, not 0.".into());
        }
        return Ok(p);
    }
    match process::pids_named(ctx.game.exe_name()).as_slice() {
        [] => Err("ARK is not running. Start it with `OpenARK.exe launch --tiny` (or `join`), then retry.".into()),
        [one] => Ok(*one),
        many => Err(format!("Several ARK processes are running (pids {many:?}). Pick one with --pid <pid>.")),
    }
}

/// One request/response round-trip on the agent pipe (raw overlapped I/O with hard deadlines,
/// so `--timeout` bounds a payload that never answers).
enum SendErr {
    Msg(String),
    /// Server end closed before any reply byte (a disconnect race against a recycled pipe instance).
    Empty(u32),
}

fn send_line(pid: u32, line: &str, connect_budget: Duration, read_budget: Duration) -> Result<AgentResponse, SendErr> {
    #[cfg(windows)]
    {
        return win::round_trip(pid, line, connect_budget, read_budget);
    }
    #[cfg(not(windows))]
    {
        let _ = (pid, connect_budget, read_budget);
        Err(SendErr::Msg("Driving the game needs Windows (named pipe).".into()))
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, OPEN_EXISTING};
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_NOT_FOUND: i32 = 2;
    const PIPE_BUSY: i32 = 231;
    const ERROR_IO_PENDING: i32 = 997;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;

    fn last_error() -> i32 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(-1)
    }

    /// One overlapped transfer waited on `event` until `deadline`. `f` issues the transfer
    /// (returns its BOOL); completion yields bytes transferred. On timeout the transfer is
    /// cancelled and drained so the handle stays usable/closable.
    fn await_transfer(
        handle: HANDLE,
        event: HANDLE,
        deadline: Instant,
        issue: impl FnOnce(*mut OVERLAPPED) -> i32,
    ) -> Result<u32, SendErr> {
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = event;
        let ok = issue(&mut ov);
        if ok != 0 {
            let mut n = 0u32;
            let _ = unsafe { GetOverlappedResult(handle, &mut ov, &mut n, 0) };
            return Ok(n);
        }
        if last_error() != ERROR_IO_PENDING {
            return Err(SendErr::Msg(format!("Pipe transfer failed: {}", std::io::Error::from_raw_os_error(last_error()))));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let wait = unsafe { WaitForSingleObject(event, (remaining.as_millis().min(u32::MAX as u128)) as u32) };
        if wait == WAIT_TIMEOUT {
            unsafe {
                CancelIoEx(handle, &mut ov);
            }
            let mut n = 0u32;
            let _ = unsafe { GetOverlappedResult(handle, &mut ov, &mut n, 1) };
            return Err(SendErr::Msg("The game did not answer in time (see --timeout).".into()));
        }
        debug_assert_eq!(wait, WAIT_OBJECT_0);
        let mut n = 0u32;
        if unsafe { GetOverlappedResult(handle, &mut ov, &mut n, 0) } == 0 {
            return Err(SendErr::Msg(format!("Pipe transfer failed: {}", std::io::Error::from_raw_os_error(last_error()))));
        }
        Ok(n)
    }

    fn make_event() -> HANDLE {
        unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) }
    }
    fn open(name: &str) -> Result<HANDLE, i32> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(h)
        }
    }

    /// One request/response on a fresh connection. Raw overlapped I/O (not std File) with a
    /// hard deadline on every wait, so a stuck payload can never hang the caller.
    pub fn round_trip(pid: u32, line: &str, connect_budget: Duration, read_budget: Duration) -> Result<AgentResponse, SendErr> {
        let name = pipe_name(pid);
        let deadline = Instant::now() + connect_budget;
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = loop {
            match open(&name) {
                Ok(h) => break h,
                Err(code) if code == FILE_NOT_FOUND || code == PIPE_BUSY => {
                    if Instant::now() >= deadline {
                        return Err(SendErr::Msg(format!(
                            "No answer from ARK (pid {pid}) within {}s. Is the game running with the OpenARK payload? \
                             Start it with `OpenARK.exe launch --tiny` and retry once the menu is up.",
                            connect_budget.as_secs()
                        )));
                    }
                    unsafe { WaitNamedPipeW(wide.as_ptr(), 200) };
                }
                Err(code) => {
                    return Err(SendErr::Msg(format!("Could not open the game pipe for pid {pid}: {}", std::io::Error::from_raw_os_error(code))));
                }
            }
        };
        let result = exchange(handle, pid, line, read_budget);
        unsafe {
            CloseHandle(handle);
        }
        result
    }

    fn exchange(handle: HANDLE, pid: u32, line: &str, read_budget: Duration) -> Result<AgentResponse, SendErr> {
        let event = make_event();
        if event.is_null() {
            return Err(SendErr::Msg("Could not create a pipe event.".into()));
        }
        let write_deadline = Instant::now() + read_budget;
        let mut payload = line.as_bytes().to_vec();
        payload.push(b'\n');
        let mut off = 0usize;
        while off < payload.len() {
            let (ptr, len) = (payload[off..].as_ptr(), (payload.len() - off) as u32);
            match await_transfer(handle, event, write_deadline, |ov| unsafe { WriteFile(handle, ptr, len, std::ptr::null_mut(), ov) }) {
                Ok(0) => {
                    unsafe {
                        CloseHandle(event);
                    }
                    return Err(SendErr::Msg(format!("Could not send to the game (pid {pid}).")));
                }
                Ok(n) => off += n as usize,
                Err(e) => {
                    unsafe {
                        CloseHandle(event);
                    }
                    return Err(e);
                }
            }
        }
        let deadline = Instant::now() + read_budget;
        let mut text = String::new();
        let mut buf = [0u8; 8192];
        let outcome = loop {
            if text.contains('\n') {
                break Ok(text.trim().to_string());
            }
            if Instant::now() >= deadline {
                break Err(SendErr::Msg(format!(
                    "The game did not answer within {}s (pid {pid}). It may still be loading; retry, or raise --timeout.",
                    read_budget.as_secs()
                )));
            }
            let ptr = buf.as_mut_ptr();
            let n = await_transfer(handle, event, deadline, |ov| unsafe { ReadFile(handle, ptr, buf.len() as u32, std::ptr::null_mut(), ov) });
            match n {
                Ok(0) => {
                    // EOF: a reply with bytes is usable; without any byte the request never landed.
                    break if text.trim().is_empty() {
                        Err(SendErr::Empty(pid))
                    } else {
                        Ok(text.trim().to_string())
                    };
                }
                Ok(n) => text.push_str(&String::from_utf8_lossy(&buf[..n as usize])),
                Err(e) => break Err(e),
            }
        };
        unsafe {
            CloseHandle(event);
        }
        let text = outcome?;
        serde_json::from_str::<AgentResponse>(&text).map_err(|e| SendErr::Msg(format!("The game sent a reply OpenARK could not read: {e}")))
    }
}

/// Send one request to the running game; a payload `ok=false` becomes the command error.
///
/// An empty reply (pipe closed before any byte) means the request landed on a recycled
/// instance the server discarded unread, so it is retried once on a fresh connection.
fn call(ctx: &Ctx, pid: Option<u64>, timeout: Option<u64>, req: AgentRequest, default_s: u64) -> Result<AgentResponse, String> {
    let pid = resolve_pid(ctx, pid)?;
    let s = secs(timeout, default_s);
    let line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    exchange_checked(pid, &line, s)
}

/// One request line with an `s`-second budget; a payload `ok=false` becomes the error.
fn exchange_checked(pid: u32, line: &str, s: u64) -> Result<AgentResponse, String> {
    // Connecting should be quick once the game is up; cap it so a dead pid fails fast.
    let connect = Duration::from_secs(s.min(30));
    let read = Duration::from_secs(s + 15);
    let resp = match send_line(pid, line, connect, read) {
        Ok(r) => r,
        Err(SendErr::Empty(_)) => match send_line(pid, line, connect, read) {
            Ok(r) => r,
            Err(SendErr::Empty(p)) => {
                return Err(format!("The game (pid {p}) closed the pipe without answering. It may still be starting; retry in a few seconds."))
            }
            Err(SendErr::Msg(m)) => return Err(m),
        },
        Err(SendErr::Msg(m)) => return Err(m),
    };
    if resp.ok {
        Ok(resp)
    } else {
        Err(resp.error.unwrap_or_else(|| "The game reported a failure (no detail given).".into()))
    }
}

/// Human text for an agent response: free text, state snapshot, settings, servers, engrams.
fn resp_text(v: &Value) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(t) = v["text"].as_str().filter(|t| !t.is_empty()) {
        lines.push(t.to_string());
    }
    let state = &v["state"];
    if state.is_object() {
        lines.push(format!(
            "phase: {} · map: {} · fps: {:.0}",
            state["phase"].as_str().unwrap_or("-"),
            state["map"].as_str().unwrap_or("-"),
            state["fps"].as_f64().unwrap_or(0.0)
        ));
        if let Some(srv) = state["server"].as_str() {
            lines.push(format!("server: {srv}"));
        }
        let p = &state["player"];
        if p.is_object() {
            lines.push(format!(
                "level: {} · xp: {:.0} · unspent points: {} · engram points: {}",
                p["level"], p["xp"], p["unspent_points"], p["engram_points"]
            ));
            for st in p["stats"].as_array().into_iter().flatten() {
                let a: Vec<&Value> = st.as_array().into_iter().flatten().collect();
                if a.len() == 3 {
                    lines.push(format!("  {}: {:.0}/{:.0}", a[0].as_str().unwrap_or("-"), a[1].as_f64().unwrap_or(0.0), a[2].as_f64().unwrap_or(0.0)));
                }
            }
        }
    }
    if let Some(rows) = v["settings"].as_array() {
        for r in rows {
            let a: Vec<&Value> = r.as_array().into_iter().flatten().collect();
            if a.len() == 2 {
                lines.push(format!("{}={}", a[0].as_str().unwrap_or("-"), a[1].as_str().unwrap_or("-")));
            }
        }
    }
    if let Some(rows) = v["servers"].as_array() {
        for r in rows {
            lines.push(format!(
                "{:<40} {:<16} {}/{} players, {} ms{}",
                r["name"].as_str().unwrap_or("-"),
                r["address"].as_str().unwrap_or("-"),
                r["players"], r["max_players"], r["ping"],
                if r["password"].as_bool() == Some(true) { " (password)" } else { "" }
            ));
        }
    }
    if let Some(rows) = v["engrams"].as_array() {
        for r in rows {
            lines.push(format!(
                "{} (level {}, {} pts){}",
                r["name"].as_str().unwrap_or("-"),
                r["level"], r["cost"],
                match (r["learned"].as_bool(), r["learnable"].as_bool()) {
                    (Some(true), _) => " — learned",
                    (_, Some(true)) => " — learnable",
                    _ => "",
                }
            ));
        }
    }
    if let Some(rows) = v["tames"].as_array() {
        lines.push(format!("tames on the map: {}", rows.len()));
        for r in rows {
            lines.push(format!(
                "  {} — lvl {}{}",
                r["title"].as_str().unwrap_or("-"),
                r["level"],
                r["status"].as_str().filter(|s| !s.is_empty()).map(|s| format!(" ({s})")).unwrap_or_default()
            ));
        }
    }
    lines.extend(ui::ui_lines(&v["ui"]));
    if lines.is_empty() { "ok".into() } else { lines.join("\n") }
}

fn float_arg(name: &str, v: &Option<String>) -> Result<f32, String> {
    match v {
        Some(s) => s.parse::<f32>().map_err(|_| format!("--{name} needs a number, got '{s}'")),
        None => Ok(0.0),
    }
}

fn non_empty(what: &str, v: &str) -> Result<String, String> {
    let v = v.trim();
    (!v.is_empty()).then(|| v.to_string()).ok_or_else(|| format!("{what} must not be empty."))
}

/// `game hello`
pub struct Hello;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct HelloArgs {
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
impl Command for Hello {
    type Args = HelloArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game hello";
    const SUMMARY: &'static str = "Check the running game's agent pipe answers (protocol and payload version)";
    const ARGS: &'static [Arg] = &[PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: HelloArgs) -> Result<AgentResponse, String> {
        call(ctx, a.pid, a.timeout, AgentRequest::Hello, 10)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game state`
pub struct State;
impl Command for State {
    type Args = PipeArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game state";
    const SUMMARY: &'static str = "Snapshot of the running game: phase, map, server, location, player stats, fps";
    const ARGS: &'static [Arg] = &[PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: PipeArgs) -> Result<AgentResponse, String> {
        call(ctx, a.pid, a.timeout, AgentRequest::State, 10)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game console <command>`
pub struct Console;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ConsoleArgs {
    pub command: String,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
impl Command for Console {
    type Args = ConsoleArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game console";
    const SUMMARY: &'static str = "Run a console command in the game (quote it if it has spaces, e.g. \"stat fps\")";
    const ARGS: &'static [Arg] = &[
        Arg::positional("command", "Console command as typed in game"),
        PID_ARG,
        TIMEOUT_ARG,
    ];
    fn run(ctx: &Ctx, a: ConsoleArgs) -> Result<AgentResponse, String> {
        let command = non_empty("Console command", &a.command)?;
        call(ctx, a.pid, a.timeout, AgentRequest::Console { command }, 15)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game disconnect`
pub struct Disconnect;
impl Command for Disconnect {
    type Args = PipeArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game disconnect";
    const SUMMARY: &'static str = "Return the running game to the main menu";
    const ARGS: &'static [Arg] = &[PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: PipeArgs) -> Result<AgentResponse, String> {
        call(ctx, a.pid, a.timeout, AgentRequest::Disconnect, 30)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game spawn`
pub struct Spawn;
impl Command for Spawn {
    type Args = PipeArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game spawn";
    const SUMMARY: &'static str = "Spawn a default character (character creation) or confirm already in the world";
    const ARGS: &'static [Arg] = &[PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: PipeArgs) -> Result<AgentResponse, String> {
        let ms = (secs(a.timeout, 120) * 1000) as u32;
        call(ctx, a.pid, a.timeout, AgentRequest::Spawn { timeout_ms: Some(ms) }, 120)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game browser [--search <text>] [--filter <type>] [--no-password-servers]`
pub struct Browser;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct BrowserArgs {
    pub filter: Option<String>,
    pub search: Option<String>,
    pub max_rows: Option<u64>,
    pub no_password_servers: bool,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
impl Command for Browser {
    type Args = BrowserArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game browser";
    const SUMMARY: &'static str = "Open the in-game server browser, optionally search, and list the rows";
    const ARGS: &'static [Arg] = &[
        Arg::text("filter", "Server type to list (default unofficial; ASE official servers are shut down)"),
        Arg::text("search", "Filter servers by this text (also fills the browser's name-filter box)"),
        Arg::number("max-rows", "Stop after this many rows"),
        Arg::flag("no-password-servers", "Hide password-protected servers (default: show them too)"),
        PID_ARG,
        TIMEOUT_ARG,
    ];
    fn run(ctx: &Ctx, a: BrowserArgs) -> Result<AgentResponse, String> {
        // Fail fast on a mistyped filter instead of searching the wrong list for a minute.
        if let Some(f) = &a.filter {
            if browser_search_type(Some(f)).is_none() {
                return Err(format!("--filter '{f}' is not a server type; use one of: {BROWSER_FILTER_LIST}"));
            }
        }
        let s = secs(a.timeout, 60);
        call(
            ctx,
            a.pid,
            a.timeout,
            AgentRequest::BrowserList {
                filter: a.filter.filter(|x| !x.trim().is_empty()),
                search: a.search.filter(|x| !x.trim().is_empty()),
                max_rows: a.max_rows.map(|n| (n.clamp(1, 10_000)) as u32),
                // Absent = show passworded servers too (the payload's default), so a
                // passworded cluster is findable without remembering a flag.
                show_password: a.no_password_servers.then_some(false),
                timeout_ms: Some((s * 1000) as u32),
            },
            60,
        )
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game wait <what>`
pub struct Wait;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct WaitArgs {
    pub what: String,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
/// Conditions the payload itself waits for (`WaitFor`); anything else is an event spec.
const PAYLOAD_WAITS: [&str; 4] = ["world", "menu", "pawn", "loading_done"];
impl Command for Wait {
    type Args = WaitArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game wait";
    const SUMMARY: &'static str = "Wait until world, menu, pawn, loading_done, or any game event (screen:main_menu, dialog:password, connected, death, ...)";
    const ARGS: &'static [Arg] = &[
        Arg::positional("what", "world | menu | pawn | loading_done | an event: kind[:value] as in `game events --until`"),
        PID_ARG,
        TIMEOUT_ARG,
    ];
    fn run(ctx: &Ctx, a: WaitArgs) -> Result<AgentResponse, String> {
        let what = non_empty("Wait condition", &a.what)?;
        let s = secs(a.timeout, 60);
        if !PAYLOAD_WAITS.contains(&what.as_str()) {
            let out = events::wait_event(ctx, a.pid, &what, s)?;
            let mut r = AgentResponse::ok();
            r.text = out.matched.map(|m| events::event_line(&serde_json::to_value(m).unwrap_or_default()));
            return Ok(r);
        }
        call(ctx, a.pid, a.timeout, AgentRequest::WaitFor { what, timeout_ms: Some((s * 1000) as u32) }, 60)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game screenshot <path>`
pub struct Screenshot;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ScreenshotArgs {
    pub path: String,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
impl Command for Screenshot {
    type Args = ScreenshotArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game screenshot";
    const SUMMARY: &'static str = "Save a PNG screenshot of the game window to a path";
    const ARGS: &'static [Arg] = &[Arg::positional("path", "Where to save the PNG"), PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: ScreenshotArgs) -> Result<AgentResponse, String> {
        // Captured by OpenARK from the game window itself: the payload's HighResShot
        // path never produced a file in the live run (Stage 24.6 #4).
        let path = non_empty("Screenshot path", &a.path)?;
        let pid = resolve_pid(ctx, a.pid)?;
        let budget = secs(a.timeout, 60);
        // The first grab right after a world load is black (no frame presented yet):
        // while the payload reports a loading screen, wait on its event for a presented
        // frame instead of capturing black, then retry blank grabs the same way.
        presented_wait(ctx, pid, budget);
        let dest = PathBuf::from(&path);
        let mut last_err = String::new();
        for attempt in 0..6 {
            match screenshot::capture(pid, &dest) {
                Ok(text) => {
                    let mut r = AgentResponse::ok();
                    r.text = Some(text);
                    return Ok(r);
                }
                Err(e) => {
                    last_err = e;
                    if attempt < 5 {
                        let _ = call(
                            ctx,
                            Some(u64::from(pid)),
                            Some(10),
                            AgentRequest::WaitFor { what: "loading_done".into(), timeout_ms: Some(10_000) },
                            10,
                        );
                    }
                }
            }
        }
        Err(format!("Screenshot failed after waiting for a presented frame: {last_err}"))
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// Best-effort event wait until the game has presented a non-loading frame, when the
/// payload's screen model says it is still loading/connecting/downloading mods. Any
/// failure (no payload pipe, already presented) just falls through to the capture.
fn presented_wait(ctx: &Ctx, pid: u32, budget_s: u64) {
    let Ok(line) = serde_json::to_string(&AgentRequest::Ui) else { return };
    let Ok(r) = exchange_checked(pid, &line, 10) else { return };
    let Some(ui) = r.ui else { return };
    if !matches!(ui.screen.as_str(), "loading" | "connecting" | "mod_download") {
        return;
    }
    let ms = (budget_s.min(600) * 1000) as u32;
    let _ = call(
        ctx,
        Some(u64::from(pid)),
        Some(budget_s),
        AgentRequest::WaitFor { what: "loading_done".into(), timeout_ms: Some(ms) },
        budget_s,
    );
}

/// `game move`
pub struct Move;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct MoveArgs {
    pub forward: Option<String>,
    pub right: Option<String>,
    pub yaw: Option<String>,
    pub pitch: Option<String>,
    pub ms: Option<u64>,
    pub sprint: bool,
    pub jump: bool,
    pub crouch: bool,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
impl Command for Move {
    type Args = MoveArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game move";
    const SUMMARY: &'static str = "Hold movement/look input for a while (bare `game move` walks forward 1s)";
    const ARGS: &'static [Arg] = &[
        Arg::text("forward", "Forward/back axis -1..1 (default 1 when no axis is given)"),
        Arg::text("right", "Right/left axis -1..1"),
        Arg::text("yaw", "Degrees of yaw added over the hold"),
        Arg::text("pitch", "Degrees of pitch added over the hold"),
        Arg::number("ms", "Hold time in milliseconds (default 1000)"),
        Arg::flag("sprint", "Hold sprint"),
        Arg::flag("jump", "Hold jump"),
        Arg::flag("crouch", "Hold crouch"),
        PID_ARG,
        TIMEOUT_ARG,
    ];
    fn run(ctx: &Ctx, a: MoveArgs) -> Result<AgentResponse, String> {
        let (f, r, y, p) = (
            float_arg("forward", &a.forward)?,
            float_arg("right", &a.right)?,
            float_arg("yaw", &a.yaw)?,
            float_arg("pitch", &a.pitch)?,
        );
        let any_axis = a.forward.is_some() || a.right.is_some() || a.yaw.is_some() || a.pitch.is_some();
        let input = MoveInput {
            forward: if any_axis { f } else { 1.0 },
            right: r,
            yaw: y,
            pitch: p,
            sprint: a.sprint,
            jump: a.jump,
            crouch: a.crouch,
            ms: (a.ms.unwrap_or(1000).clamp(1, 60_000)) as u32,
        };
        call(ctx, a.pid, a.timeout, AgentRequest::Move(input), 15)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game look`
pub struct Look;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct LookArgs {
    pub yaw: Option<String>,
    pub pitch: Option<String>,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
impl Command for Look {
    type Args = LookArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game look";
    const SUMMARY: &'static str = "Look at an absolute rotation in degrees (default yaw 0, pitch 0)";
    const ARGS: &'static [Arg] = &[
        Arg::text("yaw", "Absolute yaw in degrees"),
        Arg::text("pitch", "Absolute pitch in degrees"),
        PID_ARG,
        TIMEOUT_ARG,
    ];
    fn run(ctx: &Ctx, a: LookArgs) -> Result<AgentResponse, String> {
        let yaw = float_arg("yaw", &a.yaw)?;
        let pitch = float_arg("pitch", &a.pitch)?;
        call(ctx, a.pid, a.timeout, AgentRequest::Look { yaw, pitch }, 10)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game level-up <stat>`
pub struct LevelUp;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct LevelUpArgs {
    pub stat: String,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
impl Command for LevelUp {
    type Args = LevelUpArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game level-up";
    const SUMMARY: &'static str = "Spend one level-up point on a stat (health, stamina, weight, ...)";
    const ARGS: &'static [Arg] = &[Arg::positional("stat", "Stat name as shown by `game state`"), PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: LevelUpArgs) -> Result<AgentResponse, String> {
        let stat = non_empty("Stat", &a.stat)?;
        call(ctx, a.pid, a.timeout, AgentRequest::LevelUp { stat }, 15)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game engrams [--learnable]`
pub struct Engrams;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct EngramsArgs {
    pub learnable: bool,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
impl Command for Engrams {
    type Args = EngramsArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game engrams";
    const SUMMARY: &'static str = "List engrams (name, level, cost, learned/learnable)";
    const ARGS: &'static [Arg] = &[Arg::flag("learnable", "Only engrams learnable right now"), PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: EngramsArgs) -> Result<AgentResponse, String> {
        call(ctx, a.pid, a.timeout, AgentRequest::Engrams { learnable_only: a.learnable }, 15)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game learn <name>`
pub struct Learn;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct LearnArgs {
    pub name: String,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
impl Command for Learn {
    type Args = LearnArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game learn";
    const SUMMARY: &'static str = "Learn an engram by display name (quote names with spaces)";
    const ARGS: &'static [Arg] = &[Arg::positional("name", "Engram display name or blueprint path"), PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: LearnArgs) -> Result<AgentResponse, String> {
        let name = non_empty("Engram name", &a.name)?;
        // The payload verifies the unlock by re-reading until it replicates (30 s there).
        call(ctx, a.pid, a.timeout, AgentRequest::LearnEngram { name }, 35)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game action <name>`
pub struct Action;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ActionArgs {
    pub name: String,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
impl Command for Action {
    type Args = ActionArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game action";
    const SUMMARY: &'static str = "Named player action: use, reload, fire, inventory, pickup, eat, drink, hotbar:<0-9>, equip:<substr>, attach-ammo:<ammo>:<weapon>, ...";
    const ARGS: &'static [Arg] = &[Arg::positional("name", "Action name (see `game state` help in the payload error)"), PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: ActionArgs) -> Result<AgentResponse, String> {
        let name = non_empty("Action name", &a.name)?;
        call(ctx, a.pid, a.timeout, AgentRequest::Action { name }, 15)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game wheel <ammo|orders> [--pick <slice>]`
pub struct Wheel;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct WheelArgs {
    pub kind: String,
    pub pick: Option<String>,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
impl Command for Wheel {
    type Args = WheelArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game wheel";
    const SUMMARY: &'static str = "Drive a hold-for-wheel (ammo/orders) and confirm one slice by label; without --pick, lists the slices";
    const ARGS: &'static [Arg] = &[
        Arg::positional("kind", "ammo | orders"),
        Arg::text("pick", "Slice label to confirm (case-insensitive substring, e.g. \"Follow Me\", \"Stone\")"),
        PID_ARG,
        TIMEOUT_ARG,
    ];
    fn run(ctx: &Ctx, a: WheelArgs) -> Result<AgentResponse, String> {
        let kind = non_empty("Wheel kind", &a.kind)?;
        call(ctx, a.pid, a.timeout, AgentRequest::Wheel { kind, pick: a.pick.filter(|p| !p.trim().is_empty()) }, 15)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game map-tames`
pub struct MapTames;
impl Command for MapTames {
    type Args = PipeArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game map-tames";
    const SUMMARY: &'static str = "Open the full map and list the tribe tames on it (name, species, level, status)";
    const ARGS: &'static [Arg] = &[PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: PipeArgs) -> Result<AgentResponse, String> {
        call(ctx, a.pid, a.timeout, AgentRequest::MapTames, 15)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

/// `game craft <station> <item>`
pub struct Craft;
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct CraftArgs {
    pub station: String,
    pub item: String,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}
impl Command for Craft {
    type Args = CraftArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game craft";
    const SUMMARY: &'static str = "Craft <item> at the nearest <station> (class-name substrings, e.g. AnvilBench Crossbow), using your own inventory";
    const ARGS: &'static [Arg] = &[
        Arg::positional("station", "Station class-name substring (e.g. AnvilBench, SmithyPlus)"),
        Arg::positional("item", "Item class-name substring (e.g. Crossbow)"),
        PID_ARG,
        TIMEOUT_ARG,
    ];
    fn run(ctx: &Ctx, a: CraftArgs) -> Result<AgentResponse, String> {
        let station = non_empty("Station", &a.station)?;
        let item = non_empty("Item", &a.item)?;
        call(ctx, a.pid, a.timeout, AgentRequest::Craft { station, item }, 50)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

// ---------------------------------------------------------------------------
// `game settings`: pipe when the game runs (or --pid given); otherwise the INI file.
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SettingsArgs {
    pub set: Option<String>,
    pub tiny: bool,
    pub full: bool,
    pub ini: Option<String>,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}

#[derive(Serialize)]
pub struct SettingsOut {
    pub source: &'static str,
    /// `(key, value)`; INI keys are `Section.Key`, live keys as the payload reports them.
    pub settings: Vec<(String, String)>,
    pub file: Option<PathBuf>,
}


/// `game settings [--set k=v]`
pub struct Settings;
impl Command for Settings {
    type Args = SettingsArgs;
    type Output = SettingsOut;
    const NAME: &'static str = "game settings";
    const SUMMARY: &'static str = "Read (or --set k=v) game settings live, or GameUserSettings.ini when ARK is closed";
    const ARGS: &'static [Arg] = &[
        Arg::text("set", "Set one key=value (INI keys look like Section.Key)"),
        Arg::flag("tiny", "Edit the Tiny install's ini (when ARK is closed)"),
        Arg::flag("full", "Edit the full install's ini (when ARK is closed)"),
        Arg::text("ini", "Edit this exact GameUserSettings.ini file instead"),
        PID_ARG,
        TIMEOUT_ARG,
    ];
    fn run(ctx: &Ctx, a: SettingsArgs) -> Result<SettingsOut, String> {
        if a.pid.is_some() && a.ini.is_some() {
            return Err("Pick --pid (live game) or --ini (file), not both.".into());
        }
        let set_pair = a.set.as_deref().map(|s| {
            let (k, v) = s.split_once('=').ok_or_else(|| format!("--set needs k=v, got '{s}'"))?;
            (!k.trim().is_empty()).then(|| (k.trim().to_string(), v.to_string())).ok_or("--set needs a key before '='.".to_string())
        }).transpose()?;
        let live = a.ini.is_none() && (a.pid.is_some() || !process::pids_named(ctx.game.exe_name()).is_empty());
        if live {
            let resp = match set_pair {
                Some((k, v)) => call(ctx, a.pid, a.timeout, AgentRequest::SettingsSet { values: vec![(k, v)] }, 20)?,
                None => call(ctx, a.pid, a.timeout, AgentRequest::SettingsGet, 20)?,
            };
            return Ok(SettingsOut { source: "game", settings: resp.settings.unwrap_or_default(), file: None });
        }
        let path = settings_ini::settings_ini_path(ctx, a.tiny, a.full, &a.ini)?;
        let settings = match set_pair {
            Some((k, v)) => settings_ini::ini_set(&path, &k, &v)?,
            None => settings_ini::ini_get(&path)?,
        };
        Ok(SettingsOut { source: "ini", settings, file: Some(path) })
    }
    fn text(v: &Value) -> String {
        let mut lines = vec![format!("source: {}", v["source"].as_str().unwrap_or("-"))];
        if let Some(f) = v["file"].as_str() {
            lines.push(format!("file: {f}"));
        }
        for r in v["settings"].as_array().into_iter().flatten() {
            let a: Vec<&Value> = r.as_array().into_iter().flatten().collect();
            if a.len() == 2 {
                lines.push(format!("{}={}", a[0].as_str().unwrap_or("-"), a[1].as_str().unwrap_or("-")));
            }
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests;

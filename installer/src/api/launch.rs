//! `launch`, `join`, `stop`. Same checks and arguments as the GUI's Launch/Join
//! (`gui/play.rs` `AppState::launch`), but the game is started detached (`process.rs`) so it
//! survives the CLI/agent exiting, and nothing needs a window.

use super::process::{self, DetachVia};
use super::{paths, servers, Arg, Command, Ctx};
use crate::launcher::{self, Server};
use crate::patcher::{inspect_status, parse_steam_origin, GameStatus};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Join ticket read by the payload (`ark-render` `bench/autojoin.rs` `check_ipc_join_file`).
const JOIN_TICKET: &str = "ark-join-now.txt";
/// How long the CLI holds a password ticket for the payload before deleting it.
const TICKET_WAIT_MS: u32 = 120_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Install {
    Full,
    Tiny,
}

#[derive(Serialize)]
pub struct Started {
    pub pid: u32,
    pub via: DetachVia,
    pub install: Install,
    pub exe: PathBuf,
    /// Arguments passed to ShooterGame.exe (passwords never appear here).
    pub args: Vec<String>,
    pub server: Option<String>,
    /// Password handed over through the join ticket and consumed by the payload.
    pub password_ticket: Option<&'static str>,
}

/// A map name for `<Map>?listen` (letters, digits, `_` only).
fn valid_map(map: &str) -> Result<&str, String> {
    let ok = !map.is_empty() && map.len() <= 64 && map.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then_some(map).ok_or_else(|| format!("Bad map name '{map}' (example: TheIsland)."))
}

/// Which install to start: explicit flags first, then the GUI's Tiny setting, then whatever is ready.
fn pick_install(st: &GameStatus, tiny: bool, full: bool) -> Result<Install, String> {
    let tiny_ready = st.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready);
    let full_ready = st.perf_installed && st.game_dir_valid;
    match (tiny, full) {
        (true, true) => Err("Pick --tiny or --full, not both.".into()),
        (true, false) => Ok(Install::Tiny),
        (false, true) => Ok(Install::Full),
        _ if paths::read_prefs().tiny_install && tiny_ready => Ok(Install::Tiny),
        _ if full_ready => Ok(Install::Full),
        _ if tiny_ready => Ok(Install::Tiny),
        _ => Err("Nothing to start: install OpenARK (`OpenARK.exe install --perf`) or Tiny (`OpenARK.exe tiny install`).".into()),
    }
}

/// Agent-launched ARK runs at 30 fps unless explicitly lifted (Stage 70, Jon 2026-12-13):
/// `launch`/`join` from this CLI are agent paths, so they default to a per-process
/// `-arkfpscap=30` the payload enforces for that process only. `--fps max` (or an explicit
/// number) is the only lift; Jon's GUI launches never get the switch, so his own durable
/// `fps_cap` setting there is untouched.
pub const DEFAULT_AGENT_FPS: u32 = 30;

/// Parses `--fps <N|max>`: absent means the 30 fps agent default, `max` means no cap arg
/// (Jon's own setting applies), `0` means unlimited for this process, otherwise `30..=360`.
pub fn parse_fps_arg(value: Option<&str>) -> Result<Option<u32>, String> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(Some(DEFAULT_AGENT_FPS));
    };
    if v.eq_ignore_ascii_case("max") {
        return Ok(None);
    }
    let n: u32 = v.parse().map_err(|_| format!("Bad --fps '{v}' (a number or `max`, e.g. --fps 60 or --fps max)."))?;
    if n != 0 && !(30..=360).contains(&n) {
        return Err(format!("Bad --fps '{v}' (0 for unlimited, or 30..=360)."));
    }
    Ok(Some(n))
}

/// The exact ShooterGame.exe arguments (no password; that travels in the join ticket).
/// `fps_cap` is the already-parsed `--fps` result (`Some(n)` adds the per-process
/// `-arkfpscap=<n>`, `None` adds nothing).
pub fn game_args(
    prefs: launcher::Preferences,
    origin: Option<&str>,
    map: Option<&str>,
    server: Option<&Server>,
    fps_cap: Option<u32>,
) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(m) = map {
        args.push(format!("{m}?listen"));
    }
    // Payload self-updates are off: OpenARK.exe ships (and `repair` installs) the payload it expects.
    args.push("-arkoffline".into());
    if let Some(cap) = fps_cap {
        args.push(format!("-arkfpscap={cap}"));
    }
    if let Some(url) = origin {
        args.push(format!("-arkstream={url}"));
    }
    args.extend(launcher::launch_args(prefs, server));
    args
}

/// A desktop name for `--desktop` (letters, digits, `-`, `_`): ARK starts there, off the user's screen.
fn valid_desktop(name: &str) -> Result<&str, String> {
    let ok = !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    ok.then_some(name).ok_or_else(|| format!("Bad desktop name '{name}' (example: openark-accept)."))
}

fn start(ctx: &Ctx, install: Install, map: Option<&str>, server: Option<&Server>, password: &str, desktop: Option<&str>, fps_cap: Option<u32>) -> Result<Started, String> {
    let st = inspect_status(&ctx.cfg, ctx.game);
    if !st.integrity_issues.is_empty() {
        return Err(format!(
            "Patch files changed ({}). Run `OpenARK.exe verify`, then `OpenARK.exe repair`.",
            st.integrity_warnings.join("; ")
        ));
    }
    let (root, origin) = match install {
        Install::Full => {
            if !st.perf_installed || !st.game_dir_valid {
                return Err("OpenARK is not installed in the full game. Run `OpenARK.exe install --perf` or use --tiny.".into());
            }
            (st.game_dir.clone(), None)
        }
        Install::Tiny => {
            if !st.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready) || !st.stream_dir_valid {
                return Err("Tiny is not ready. Run `OpenARK.exe tiny status`.".into());
            }
            let url = paths::tiny_origin(&st).ok_or("Tiny installation unavailable.")?;
            if !url.starts_with("https://") && parse_steam_origin(&url).is_none() {
                return Err("Run `OpenARK.exe tiny install` again to update Tiny.".into());
            }
            (st.stream_dir.clone(), Some(url))
        }
    };
    let root = root.ok_or("Game folder not found.")?;
    // Only this install's ARK blocks a start: the accept rig runs its own copy next to the player's.
    if !process::pids_in(&ctx.game.win64_dir(&root), ctx.game.exe_name()).is_empty() {
        return Err("ARK is already running from this install. Run `OpenARK.exe stop` first.".into());
    }
    if !st.steam_running {
        let steam = st.steam_root.as_ref().map(|r| r.join("steam.exe")).filter(|p| p.is_file());
        return match steam {
            Some(exe) => {
                let dir = exe.parent().map(PathBuf::from).unwrap_or_default();
                process::spawn_detached(&exe, &[], &dir)?;
                Err("Steam was closed; opening it now. Run this again once Steam is signed in.".into())
            }
            None => Err("Open Steam and sign in first.".into()),
        };
    }
    let dir = ctx.game.win64_dir(&root);
    let exe = ctx.game.exe_path(&root);
    let mut prefs = paths::read_prefs();
    prefs.skip_intro = ark_contracts::client_options::Options::load().0[ark_contracts::client_options::SPLASH];
    let ticket = match server.filter(|_| !password.is_empty()) {
        Some(s) => Some(write_ticket(&dir, s, password)?),
        None => None,
    };
    let args = game_args(prefs, origin.as_deref(), map, server.filter(|_| ticket.is_none()), fps_cap);
    let spawned = process::spawn_detached_on(&exe, &args, &dir, desktop)?;
    if let Some(file) = ticket {
        hold_ticket(file, &dir, spawned.pid);
    }
    Ok(Started {
        pid: spawned.pid,
        via: spawned.via,
        install,
        exe,
        args,
        server: server.map(servers::target_of),
        password_ticket: (!password.is_empty() && server.is_some()).then_some(JOIN_TICKET),
    })
}

#[cfg(windows)]
fn write_ticket(dir: &std::path::Path, s: &Server, password: &str) -> Result<std::fs::File, String> {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    // DELETE_ON_CLOSE: the ticket disappears when this process lets go, even if it is killed.
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .custom_flags(DELETE_ON_CLOSE)
        .open(dir.join(JOIN_TICKET))
        .map_err(|_| "Could not queue this join (a previous join ticket is still pending?).")?;
    write!(file, "{}|{}|{}", s.address, s.query, password).map_err(|_| "Could not prepare join.")?;
    Ok(file)
}

#[cfg(not(windows))]
fn write_ticket(_: &std::path::Path, _: &Server, _: &str) -> Result<std::fs::File, String> {
    Err("Joining requires Windows.".into())
}

/// Keep the ticket until the payload consumed it, the game exited, or 120 s passed.
fn hold_ticket(file: std::fs::File, dir: &std::path::Path, pid: u32) {
    let path = dir.join(JOIN_TICKET);
    let mut waited = 0;
    while waited < TICKET_WAIT_MS && path.exists() {
        if process::wait_exit(pid, 250) {
            break;
        }
        waited += 250;
    }
    drop(file);
}

fn read_password_line(ctx: &Ctx) -> Result<String, String> {
    if !ctx.stdin_free {
        return Err("--password-stdin is CLI only (MCP uses stdin for the protocol).".into());
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).map_err(|e| format!("Could not read the password: {e}"))?;
    let pw = line.trim_end_matches(['\r', '\n']).to_string();
    if pw.contains('|') || pw.contains('\n') {
        return Err("Server passwords cannot contain '|'.".into());
    }
    Ok(pw)
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct JoinArgs {
    pub server: String,
    pub password_stdin: bool,
    pub tiny: bool,
    pub full: bool,
    pub desktop: Option<String>,
    pub fps: Option<String>,
}

pub struct Join;
impl Command for Join {
    type Args = JoinArgs;
    type Output = Started;
    const NAME: &'static str = "join";
    const SUMMARY: &'static str = "Start ARK detached and join a server (map name, listed address or host:query_port)";
    const ARGS: &'static [Arg] = &[
        Arg::positional("server", "Map or server name from `servers`, or host:query_port"),
        Arg::flag("password-stdin", "Read the server password from one line of stdin (CLI only)"),
        Arg::flag("tiny", "Use the Tiny install"),
        Arg::flag("full", "Use the full Steam install"),
        Arg::text("desktop", "Start ARK on this hidden Windows desktop (never shows on screen; the accept rig uses it)"),
        Arg::text("fps", "Per-process fps cap for this start only (default 30 for agent launches; `max` = no cap arg, your own setting applies)"),
    ];
    fn run(ctx: &Ctx, a: JoinArgs) -> Result<Started, String> {
        let server = servers::resolve(ctx, &a.server)?;
        let desktop = a.desktop.as_deref().map(valid_desktop).transpose()?;
        let fps_cap = parse_fps_arg(a.fps.as_deref())?;
        let mut password = if a.password_stdin { read_password_line(ctx)? } else { saved_password(&server) };
        let st = inspect_status(&ctx.cfg, ctx.game);
        let started = start(ctx, pick_install(&st, a.tiny, a.full)?, None, Some(&server), &password, desktop, fps_cap);
        crate::gui::passwords::wipe(&mut password);
        started
    }
}

/// The password the app saved for this server, like the app's Join button uses (empty when
/// none). Launching without it hit "Invalid Server Password (Empty Password Field)" on a
/// passworded server whose password was saved (2026-12-13).
#[cfg(windows)]
fn saved_password(server: &Server) -> String {
    saved_password_in(crate::gui::passwords::store_path().as_deref(), server)
}

#[cfg(windows)]
fn saved_password_in(store: Option<&std::path::Path>, server: &Server) -> String {
    store.and_then(|p| crate::gui::passwords::get(p, &server.key())).unwrap_or_default()
}

#[cfg(not(windows))]
fn saved_password(_server: &Server) -> String {
    String::new()
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct LaunchArgs {
    pub tiny: bool,
    pub full: bool,
    pub map: Option<String>,
    pub desktop: Option<String>,
    pub fps: Option<String>,
}

pub struct Launch;
impl Command for Launch {
    type Args = LaunchArgs;
    type Output = Started;
    const NAME: &'static str = "launch";
    const SUMMARY: &'static str = "Start ARK fully detached (survives the caller); --map starts a local game";
    const ARGS: &'static [Arg] = &[
        Arg::flag("tiny", "Use the Tiny install"),
        Arg::flag("full", "Use the full Steam install"),
        Arg::text("map", "Start a local game on this map (TheIsland, Ragnarok, ...)"),
        Arg::text("desktop", "Start ARK on this hidden Windows desktop (never shows on screen; the accept rig uses it)"),
        Arg::text("fps", "Per-process fps cap for this start only (default 30 for agent launches; `max` = no cap arg, your own setting applies)"),
    ];
    fn run(ctx: &Ctx, a: LaunchArgs) -> Result<Started, String> {
        let map = a.map.as_deref().map(valid_map).transpose()?;
        let st = inspect_status(&ctx.cfg, ctx.game);
        let desktop = a.desktop.as_deref().map(valid_desktop).transpose()?;
        let fps_cap = parse_fps_arg(a.fps.as_deref())?;
        start(ctx, pick_install(&st, a.tiny, a.full)?, map, None, "", desktop, fps_cap)
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct StopArgs {
    pub force: bool,
    pub timeout: Option<u64>,
    pub pid: Option<u64>,
}

#[derive(Serialize)]
pub struct Stopped {
    pub pids: Vec<u32>,
    pub closed: bool,
    pub forced: bool,
}

pub struct Stop;
impl Command for Stop {
    type Args = StopArgs;
    type Output = Stopped;
    const NAME: &'static str = "stop";
    const SUMMARY: &'static str = "Close ShooterGame.exe (window close, then --force terminates; --pid closes one)";
    const ARGS: &'static [Arg] = &[
        Arg::flag("force", "Terminate if it has not closed after the timeout"),
        Arg::number("timeout", "Seconds to wait for a clean close (default 20)"),
        Arg::number("pid", "Close only this ShooterGame.exe (the accept rig never touches the player's game)"),
    ];
    fn run(ctx: &Ctx, a: StopArgs) -> Result<Stopped, String> {
        let pids = match a.pid {
            Some(p) => {
                let p = u32::try_from(p).map_err(|_| format!("--pid {p} is out of range."))?;
                let named = process::exe_of(p).is_some_and(|e| e.file_name().is_some_and(|n| n.eq_ignore_ascii_case(ctx.game.exe_name())));
                if process::is_alive(p) && !named {
                    return Err(format!("pid {p} is not {}.", ctx.game.exe_name()));
                }
                if named { vec![p] } else { Vec::new() }
            }
            None => process::pids_named(ctx.game.exe_name()),
        };
        if pids.is_empty() {
            return Ok(Stopped { pids, closed: true, forced: false });
        }
        let ms = (a.timeout.unwrap_or(20).min(600) * 1000) as u32;
        pids.iter().for_each(|&p| process::request_close(p));
        let mut closed = pids.iter().all(|&p| process::wait_exit(p, ms));
        let mut forced = false;
        if !closed && a.force {
            for &p in &pids {
                if process::is_alive(p) {
                    forced |= process::terminate(p);
                }
            }
            closed = pids.iter().all(|&p| process::wait_exit(p, 5_000));
        }
        if !closed {
            return Err(format!("ARK (pid {pids:?}) is still running. Use `OpenARK.exe stop --force`."));
        }
        Ok(Stopped { pids, closed, forced })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_args_match_the_gui_and_never_carry_passwords() {
        let mut prefs = launcher::Preferences::default();
        prefs.skip_intro = true;
        let server = &launcher::cluster()[1];
        assert_eq!(
            game_args(prefs, Some("steam://depot/346111/7"), None, Some(server), None),
            [
                "-arkoffline",
                "-arkstream=steam://depot/346111/7",
                "-NoBattlEye",
                "-nosplash",
                "-arkjoin=play.ark.noisemakerjon.com:7783",
                "-arkqport=27018"
            ]
        );
        assert_eq!(game_args(prefs, None, Some("TheIsland"), None, None), ["TheIsland?listen", "-arkoffline", "-NoBattlEye", "-nosplash"]);
        assert!(valid_map("TheIsland").is_ok());
        assert!(valid_map("The Island?x").is_err());
    }

    #[test]
    fn fps_arg_defaults_to_30_max_adds_nothing_and_badges_nothing_else() {
        // Agent default: capped at 30 for this process only.
        assert_eq!(parse_fps_arg(None), Ok(Some(30)));
        assert_eq!(parse_fps_arg(Some("30")), Ok(Some(30)));
        assert_eq!(parse_fps_arg(Some("60")), Ok(Some(60)));
        assert_eq!(parse_fps_arg(Some("0")), Ok(Some(0)));
        // `max` lifts the cap entirely: no -arkfpscap arg, Jon's own setting applies.
        assert_eq!(parse_fps_arg(Some("max")), Ok(None));
        assert_eq!(parse_fps_arg(Some("MAX")), Ok(None));
        assert!(parse_fps_arg(Some("29")).is_err());
        assert!(parse_fps_arg(Some("361")).is_err());
        assert!(parse_fps_arg(Some("fast")).is_err());
        let mut prefs = launcher::Preferences::default();
        prefs.skip_intro = true;
        let capped = game_args(prefs, None, Some("TheIsland"), None, parse_fps_arg(None).unwrap());
        assert!(capped.contains(&"-arkfpscap=30".to_string()), "default launch args: {capped:?}");
        let maxed = game_args(prefs, None, Some("TheIsland"), None, parse_fps_arg(Some("max")).unwrap());
        assert!(!maxed.iter().any(|a| a.starts_with("-arkfpscap")), "--fps max must add no cap arg: {maxed:?}");
        assert_eq!(maxed, ["TheIsland?listen", "-arkoffline", "-NoBattlEye", "-nosplash"]);
        // Jon's GUI path is launcher::launch_args: never a fps cap there.
        assert!(!launcher::launch_args(prefs, None).iter().any(|a| a.starts_with("-ark")));
    }

    #[cfg(windows)]
    #[test]
    fn launch_join_uses_the_password_the_app_saved() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("server-passwords.dpapi");
        let island = &launcher::cluster()[0];
        assert_eq!(saved_password_in(Some(&store), island), "", "nothing saved: no password");
        assert!(crate::gui::passwords::set(&store, &island.key(), "saved-test"));
        assert_eq!(saved_password_in(Some(&store), island), "saved-test");
        assert_eq!(saved_password_in(Some(&store), &launcher::cluster()[1]), "", "per server");
        assert_eq!(saved_password_in(None, island), "");
    }
}

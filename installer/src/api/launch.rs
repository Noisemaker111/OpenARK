//! `launch`, `join`, `stop`. Same checks and arguments as the GUI's Launch/Join
//! (`gui/play.rs` `AppState::launch`), but the game is started detached (`process.rs`) so it
//! survives the CLI/agent exiting, and nothing needs a window.

use super::process::{self, DetachVia};
use super::{paths, servers, Arg, Command, Ctx};
use crate::launcher::{self, Server};
use crate::patcher::{inspect_status, parse_steam_origin, GameStatus};
use ark_contracts::join::{InstallMode, JoinRequest, JoinSource, JOIN_REQUEST_FILE, JOIN_STATE_SCHEMA};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// How long the CLI holds a passworded `openark-join-request.json` before releasing it.
const TICKET_WAIT_MS: u32 = 120_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Install {
    Full,
    Tiny,
}

#[derive(Serialize)]
pub struct Started {
    /// 0 when `no_launch` (nothing was started).
    pub pid: u32,
    pub via: DetachVia,
    /// `--no-launch`: pick + preflight ran (installing/repairing the patch), but neither
    /// Steam nor the game was started. Probes/rigs use it to prove the install choice
    /// without a signed-in Steam or a screen.
    pub no_launch: bool,
    pub install: Install,
    pub exe: PathBuf,
    /// Arguments passed to ShooterGame.exe (passwords never appear here).
    pub args: Vec<String>,
    pub server: Option<String>,
    /// Continuous join identifier shared between OpenARK and the in-game payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub join_id: Option<String>,
    /// Join request file handed to the payload (`openark-join-request.json`) when a password is set.
    pub password_ticket: Option<&'static str>,
}

/// A map name for `<Map>?listen` (letters, digits, `_` only).
fn valid_map(map: &str) -> Result<&str, String> {
    let ok = !map.is_empty() && map.len() <= 64 && map.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then_some(map).ok_or_else(|| format!("Bad map name '{map}' (example: TheIsland)."))
}

/// The local game URL head: `<Map>` or `<Map>?GameModIds=<ids>` (mods already in Content/Mods load
/// through UShooterEngine::LoadGameMods exactly like a modded join, with no Steam session).
fn local_game(map: &str, mods: Option<&str>) -> Result<String, String> {
    let map = valid_map(map)?;
    let Some(ids) = mods.map(str::trim).filter(|m| !m.is_empty()) else { return Ok(map.to_string()) };
    let ok = ids.split(',').all(|id| !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit()));
    if !ok {
        return Err(format!("Bad mod list '{ids}' (example: 1404697612,731604991)."));
    }
    Ok(format!("{map}?GameModIds={ids}"))
}

/// Extra payload switches for `launch --switches`: only `-vulkan` and `-ark<letters/digits>` with an optional
/// `=<letters/digits/.,_->` value, so nothing else reaches the game.
fn valid_switches(text: &str) -> Result<Vec<String>, String> {
    let ok = |w: &str| {
        let Some(rest) = w.strip_prefix("-ark") else { return w == "-vulkan" };
        let (name, value) = rest.split_once('=').map_or((rest, None), |(n, v)| (n, Some(v)));
        !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric())
            && value.is_none_or(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || ".,_-".contains(c)))
    };
    text.split_whitespace()
        .map(|w| if ok(w) { Ok(w.to_string()) } else { Err(format!("Bad switch '{w}' (only -vulkan and -ark..., e.g. -arkriskyfixes).")) })
        .collect()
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
        // The Steam game without the patch: the launch preflight installs it (the app's Join does the same).
        _ if st.game_dir_valid => Ok(Install::Full),
        _ => Err("Nothing to start: install OpenARK (`OpenARK.exe install --perf`) or Tiny (`OpenARK.exe tiny install`).".into()),
    }
}

/// The exact ShooterGame.exe arguments (no password; that travels in the join ticket).
/// `-arkoffline` is passed only when the preflight handshake determined offline mode
/// (remote feeds unreachable) — never unconditionally: an online launch must be able to
/// fetch the payload the preflight just verified.
pub fn game_args(
    prefs: launcher::Preferences,
    origin: Option<&str>,
    map: Option<&str>,
    server: Option<&Server>,
    offline: bool,
    unattended: bool,
) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(m) = map {
        args.push(format!("{m}?listen"));
    }
    if offline {
        args.push("-arkoffline".into());
    }
    // `-unattended`: stock UE4 `FApp::IsUnattended` path — `FMessageDialog::Open`
    // logs and auto-answers instead of modal-blocking the game thread. Agent/rig
    // launches (hidden desktop, no human to click) must never wedge on a dialog
    // raised by a transient load error; interactive app launches pass nothing.
    if unattended {
        args.push("-unattended".into());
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

/// Why Tiny can't launch, with the reasons named (Dec 14: workers hit a bare "Tiny is not ready" 30+ times and ran
/// `tiny status` each time to find out which file was missing).
fn tiny_not_ready(dir_valid: bool, missing: Option<&[String]>) -> String {
    let mut why: Vec<String> = Vec::new();
    if !dir_valid {
        why.push("the Tiny folder is missing or not a Tiny install".into());
    }
    match missing {
        None => why.push("no readiness report (Tiny was never installed here)".into()),
        Some(m) => why.extend(m.iter().take(5).cloned()),
    }
    if why.is_empty() {
        why.push("readiness check failed".into());
    }
    format!("Tiny is not ready: {}. Run `OpenARK.exe tiny status` for the full report.", why.join("; "))
}

fn start(ctx: &Ctx, install: Install, map: Option<&str>, server: Option<&Server>, password: &str, desktop: Option<&str>, unattended: bool, no_launch: bool, switches: &[String]) -> Result<Started, String> {
    let st = inspect_status(&ctx.cfg, ctx.game);
    let (root, origin) = match install {
        Install::Full => {
            // No patch yet is fine: the preflight below installs it onto the Steam game.
            if !st.game_dir_valid {
                return Err("ARK's Steam folder was not found. Pick it in the app (Folder…) or use --tiny.".into());
            }
            (st.game_dir.clone(), None)
        }
        Install::Tiny => {
            if !st.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready) || !st.stream_dir_valid {
                return Err(tiny_not_ready(st.stream_dir_valid, st.stream_readiness.as_ref().map(|r| r.missing_items.as_slice())));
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
    // Stage 130 mandatory pre-launch handshake: resolve, freshness-check, and auto-repair
    // (or live-swap) the payload BEFORE spawning ShooterGame.exe. A stale/unpatched install
    // is repaired here or refused with the exact blocked reason — never launched silently.
    let (pf_game_dir, pf_stream_dir) = match install {
        Install::Full => (Some(root.clone()), None),
        Install::Tiny => (None, Some(root.clone())),
    };
    let report = super::preflight::ensure_launch_ready(&super::preflight::PreflightOptions {
        game_dir: pf_game_dir,
        stream_dir: pf_stream_dir,
        tiny: install == Install::Tiny,
        check_remote: true,
        allow_stale: false,
        server_wanted_payload: None,
    });
    if let Some(err) = report.loader_last_error.as_deref() {
        crate::app_crash::note(format!("loader last-error.json: {err}"));
    }
    if !report.ok {
        return Err(report.blocked_reason.unwrap_or_else(|| {
            "Payload is stale/unpatched and could not be repaired. Run `OpenARK.exe verify`, then `OpenARK.exe repair`.".into()
        }));
    }
    let offline = report.offline;
    // Backstop: after any preflight repair the receipt integrity must be clean.
    let st = inspect_status(&ctx.cfg, ctx.game);
    if !st.integrity_issues.is_empty() {
        return Err(format!(
            "Patch files changed ({}). Run `OpenARK.exe verify`, then `OpenARK.exe repair`.",
            st.integrity_warnings.join("; ")
        ));
    }
    if no_launch {
        // The preflight above already installed/repaired the patch on the picked install.
        // Report exactly what a real launch would start, without touching Steam or the game.
        let exe = ctx.game.exe_path(&root);
        let mut prefs = paths::read_prefs();
        prefs.skip_intro = ark_contracts::client_options::Options::load().0[ark_contracts::client_options::SPLASH];
        let mut args = game_args(prefs, origin.as_deref(), map, None, offline, unattended);
        args.extend_from_slice(switches);
        return Ok(Started {
            pid: 0,
            via: DetachVia::NotLaunched,
            no_launch: true,
            install,
            exe,
            args,
            server: server.map(servers::target_of),
            join_id: None,
            password_ticket: None,
        });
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
    let started_unix_ms = crate::join_observer::now_unix_ms();
    let join_id = server.map(|_| crate::join_observer::new_join_id());
    let ticket = match (server, join_id.as_ref()) {
        (Some(s), Some(jid)) => {
            let mut req = build_join_request(jid.clone(), JoinSource::CliJoin, s, password, started_unix_ms);
            let res = write_join_request_file(&dir, &req);
            req.scrub_password();
            res?
        }
        _ => None,
    };
    // Both passworded and blank-password joins travel in `openark-join-request.json` carrying `join_id`.
    // `-arkoffline` only when preflight found the feeds unreachable (offline mode), never unconditional.
    let mut args = game_args(prefs, origin.as_deref(), map, None, offline, unattended);
    args.extend_from_slice(switches);
    // Keep the payload identical on both sides of a sampler overhead comparison.
    if unattended && desktop.is_some() && map.is_some() && server.is_none()
        && std::env::var_os("ARK_BENCH_NO_LOAD_SAMPLER").is_some_and(|v| v == "1")
    {
        args.push("-arknoloadprofile".into());
    }
    let spawned = process::spawn_detached_on(&exe, &args, &dir, desktop)?;
    if let (Some(s), Some(jid)) = (server, join_id.as_ref()) {
        let mode = match install {
            Install::Tiny => InstallMode::Tiny,
            Install::Full => InstallMode::Full,
        };
        let target_label = if !s.map.is_empty() { s.map.clone() } else { s.name.clone() };
        let snap = crate::join_observer::build_launch_snapshot(
            jid.clone(),
            1,
            started_unix_ms,
            crate::join_observer::now_unix_ms(),
            mode,
            JoinSource::CliJoin,
            Some(spawned.pid),
            target_label,
            Some(s.address.clone()),
            (!s.map.is_empty()).then(|| s.map.clone()),
            Vec::new(),
        );
        let _ = crate::join_observer::write_snapshot_file(&crate::join_observer::state_file_path(&dir), &snap);
    }
    if let Some(file) = ticket {
        hold_join_request(file, &dir, spawned.pid);
    }
    Ok(Started {
        pid: spawned.pid,
        via: spawned.via,
        no_launch: false,
        install,
        exe,
        args,
        server: server.map(servers::target_of),
        join_id,
        password_ticket: (!password.is_empty() && server.is_some()).then_some(JOIN_REQUEST_FILE),
    })
}

/// Builds a typed [`JoinRequest`] for `<win64>/openark-join-request.json`.
pub(crate) fn build_join_request(
    join_id: String,
    source: JoinSource,
    s: &Server,
    password: &str,
    started_unix_ms: u64,
) -> JoinRequest {
    let server_label = if !s.map.is_empty() {
        s.map.clone()
    } else if !s.name.is_empty() {
        s.name.clone()
    } else {
        s.address.clone()
    };
    JoinRequest {
        schema: JOIN_STATE_SCHEMA,
        join_id,
        source,
        server_label,
        address: s.address.clone(),
        query_port: s.query,
        expected_map: (!s.map.is_empty()).then(|| s.map.clone()),
        password: (!password.is_empty()).then(|| password.to_string()),
        started_unix_ms,
    }
}

/// Writes `<dir>/openark-join-request.json`.
///
/// - When `req.has_password()` is true (Windows): opens with `DELETE_ON_CLOSE` so the file
///   vanishes even if the launcher crashes before the payload reads it, and returns `Some(File)`
///   for the caller to hold until the payload consumes and scrubs it (or the child exits).
/// - When no password is set: writes atomically via temp file + rename and returns `None`
///   (the payload still deletes it immediately on read).
#[cfg(windows)]
pub(crate) fn write_join_request_file(dir: &Path, req: &JoinRequest) -> Result<Option<std::fs::File>, String> {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;

    std::fs::create_dir_all(dir).map_err(|_| "Could not queue this join. Check the game folder.")?;
    let path = dir.join(JOIN_REQUEST_FILE);
    let _ = std::fs::remove_file(&path);
    let mut bytes = serde_json::to_vec(req).map_err(|_| "Could not prepare join.")?;
    if req.has_password() {
        // DELETE_ON_CLOSE: the request disappears when this process lets go, even if it is killed.
        const DELETE_ON_CLOSE: u32 = 0x0400_0000;
        let open_res = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .custom_flags(DELETE_ON_CLOSE)
            .open(&path);
        let mut file = match open_res {
            Ok(f) => f,
            Err(_) => {
                bytes.fill(0);
                return Err("Could not queue this join (a previous join request is still pending?).".into());
            }
        };
        let write_res = file.write_all(&bytes).and_then(|_| file.flush());
        bytes.fill(0);
        write_res.map_err(|_| "Could not prepare join.")?;
        Ok(Some(file))
    } else {
        let tmp = dir.join(format!(".{JOIN_REQUEST_FILE}.{}.tmp", std::process::id()));
        let write_res = std::fs::write(&tmp, &bytes).and_then(|_| std::fs::rename(&tmp, &path));
        bytes.fill(0);
        if write_res.is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err("Could not prepare join.".into());
        }
        Ok(None)
    }
}

#[cfg(not(windows))]
pub(crate) fn write_join_request_file(dir: &Path, req: &JoinRequest) -> Result<Option<std::fs::File>, String> {
    std::fs::create_dir_all(dir).map_err(|_| "Could not queue this join. Check the game folder.")?;
    let path = dir.join(JOIN_REQUEST_FILE);
    let mut bytes = serde_json::to_vec(req).map_err(|_| "Could not prepare join.")?;
    let res = std::fs::write(&path, &bytes);
    bytes.fill(0);
    res.map_err(|_| "Could not prepare join.")?;
    Ok(None)
}

/// Keep a passworded `DELETE_ON_CLOSE` request handle until the payload consumes it,
/// the game exits, or 120 s passes.
pub(crate) fn hold_join_request(file: std::fs::File, dir: &Path, pid: u32) {
    let path = dir.join(JOIN_REQUEST_FILE);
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
    pub no_launch: bool,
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
        Arg::flag("no-launch", "Report what would start after the preflight installs/repairs the patch, without starting Steam or the game"),
    ];
    fn run(ctx: &Ctx, a: JoinArgs) -> Result<Started, String> {
        let server = servers::resolve(ctx, &a.server)?;
        let desktop = a.desktop.as_deref().map(valid_desktop).transpose()?;
        let mut password = if a.password_stdin { read_password_line(ctx)? } else { saved_password(&server) };
        let st = inspect_status(&ctx.cfg, ctx.game);
        let started = start(ctx, pick_install(&st, a.tiny, a.full)?, None, Some(&server), &password, desktop, false, a.no_launch, &[]);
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
    pub mods: Option<String>,
    pub desktop: Option<String>,
    pub unattended: bool,
    pub switches: Option<String>,
    pub no_launch: bool,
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
        Arg::text("mods", "With --map: load these installed mods (comma-separated Workshop ids, ?GameModIds=)"),
        Arg::text("desktop", "Start ARK on this hidden Windows desktop (never shows on screen; the accept rig uses it)"),
        Arg::text("switches", "Extra payload switches, space separated: -vulkan or -ark... only (e.g. \"-arkriskyfixes\")"),
        Arg::flag("unattended", "Start with -unattended: engine message dialogs auto-answer and log instead of blocking the game thread (agent/rig launches)"),
        Arg::flag("no-launch", "Report what would start after the preflight installs/repairs the patch, without starting Steam or the game"),
    ];
    fn run(ctx: &Ctx, a: LaunchArgs) -> Result<Started, String> {
        if a.mods.is_some() && a.map.is_none() {
            return Err("--mods needs --map (a local game).".into());
        }
        let local = a.map.as_deref().map(|m| local_game(m, a.mods.as_deref())).transpose()?;
        let st = inspect_status(&ctx.cfg, ctx.game);
        let desktop = a.desktop.as_deref().map(valid_desktop).transpose()?;
        start(ctx, pick_install(&st, a.tiny, a.full)?, local.as_deref(), None, "", desktop, a.unattended, a.no_launch, &valid_switches(a.switches.as_deref().unwrap_or(""))?)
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
    const SUMMARY: &'static str = "Close the ShooterGame.exe running from this OpenARK's installs (window close, then --force terminates; --pid closes one)";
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
            // Only this OpenARK's own installs: a rig slot's `stop` once closed every ShooterGame on the PC, the player's too.
            None => own_game_pids(ctx),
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

/// ARK started from this OpenARK's own installs (full and Tiny). Another install's game, such as
/// the accept rig's next to the player's, is not listed, so it never blocks or gets closed.
pub fn own_game_pids(ctx: &Ctx) -> Vec<u32> {
    let st = inspect_status(&ctx.cfg, ctx.game);
    let mut pids: Vec<u32> = [st.game_dir, st.stream_dir]
        .into_iter()
        .flatten()
        .flat_map(|root| process::pids_in(&ctx.game.win64_dir(&root), ctx.game.exe_name()))
        .collect();
    pids.sort_unstable();
    pids.dedup();
    pids
}

#[cfg(test)]
mod tests {
    #[test]
    fn tiny_not_ready_names_what_is_missing() {
        let missing = vec!["Engine/Binaries/Win64/ShooterGame.exe".to_string(), "d3d11.dll".to_string()];
        let msg = super::tiny_not_ready(true, Some(&missing));
        assert!(msg.contains("ShooterGame.exe") && msg.contains("d3d11.dll"), "{msg}");
        assert!(super::tiny_not_ready(false, None).contains("never installed"));
        assert!(super::tiny_not_ready(false, Some(&[])).contains("not a Tiny install"));
    }

    use super::*;

    #[test]
    fn game_args_match_the_gui_and_never_carry_passwords() {
        let mut prefs = launcher::Preferences::default();
        prefs.skip_intro = true;
        let server = &launcher::cluster()[1];
        assert_eq!(
            game_args(prefs, Some("steam://depot/346111/7"), None, Some(server), false, false),
            [
                "-arkstream=steam://depot/346111/7",
                "-NoBattlEye",
                "-nosplash",
                "-arkjoin=play.ark.noisemakerjon.com:7783",
                "-arkqport=27018"
            ]
        );
        // Online launches never carry -arkoffline; offline (preflight-determined) ones do.
        assert_eq!(game_args(prefs, None, Some("TheIsland"), None, false, false), ["TheIsland?listen", "-NoBattlEye", "-nosplash"]);
        assert_eq!(
            game_args(prefs, None, Some("TheIsland"), None, true, false),
            ["TheIsland?listen", "-arkoffline", "-NoBattlEye", "-nosplash"]
        );
        assert_eq!(valid_switches("-arkriskyfixes  -vulkan -arknetlag=150,30").unwrap(), ["-arkriskyfixes", "-vulkan", "-arknetlag=150,30"]);
        assert_eq!(valid_switches("").unwrap(), Vec::<String>::new());
        for bad in ["-log", "-ark", "-arkx=", "-arkx=a;b", "TheIsland?listen", "-ark-x"] {
            assert!(valid_switches(bad).is_err(), "{bad}");
        }
        // `-unattended` only when asked (rig launches): stock FMessageDialog auto-answers.
        assert_eq!(
            game_args(prefs, None, Some("TheIsland"), None, false, true),
            ["TheIsland?listen", "-unattended", "-NoBattlEye", "-nosplash"]
        );
        assert!(!game_args(prefs, None, Some("TheIsland"), None, false, false).iter().any(|a| a == "-unattended"));
        assert!(valid_map("TheIsland").is_ok());
        assert!(valid_map("The Island?x").is_err());
        let local = local_game("TheIsland", Some("1404697612,731604991")).unwrap();
        assert_eq!(game_args(prefs, None, Some(&local), None, false, false)[0], "TheIsland?GameModIds=1404697612,731604991?listen");
        assert_eq!(local_game("TheIsland", None).unwrap(), "TheIsland");
        assert!(local_game("TheIsland", Some("1,x")).is_err() && local_game("TheIsland", Some("1,,2")).is_err());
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

    #[cfg(windows)]
    #[test]
    fn join_request_file_handles_passworded_delete_on_close_and_blank_password() {
        let dir = tempfile::tempdir().unwrap();
        let island = &launcher::cluster()[0];

        // 1. Passworded join writes openark-join-request.json with DELETE_ON_CLOSE and join_id.
        let pw_req = build_join_request("j-pw-42".into(), JoinSource::AppButton, island, "my-secret", 1_700_000_000_000);
        let handle = write_join_request_file(dir.path(), &pw_req).unwrap().expect("DELETE_ON_CLOSE handle");
        let path = dir.path().join(JOIN_REQUEST_FILE);
        assert!(path.is_file());
        let decoded: JoinRequest = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(decoded.join_id, "j-pw-42");
        assert_eq!(decoded.address, island.address);
        assert_eq!(decoded.query_port, island.query);
        assert_eq!(decoded.expected_map.as_deref(), Some("The Island"));
        assert_eq!(decoded.password.as_deref(), Some("my-secret"));
        assert!(!format!("{decoded:?}").contains("my-secret"), "Debug must redact password");
        drop(handle);
        assert!(!path.exists(), "DELETE_ON_CLOSE must remove passworded request when handle drops");

        // 2. Blank-password join writes openark-join-request.json without password field or handle hold.
        let open_req = build_join_request("j-open-43".into(), JoinSource::CliJoin, island, "", 1_700_000_001_000);
        let none = write_join_request_file(dir.path(), &open_req).unwrap();
        assert!(none.is_none());
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("\"password\""), "blank password must omit password field: {raw}");
        let decoded2: JoinRequest = serde_json::from_str(&raw).unwrap();
        assert_eq!(decoded2.join_id, "j-open-43");
        assert_eq!(decoded2.password, None);
    }
}

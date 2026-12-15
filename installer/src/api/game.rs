//! `game status`: the same live launch/join truth the GUI and in-game overlay show
//! (`crate::join_observer`), reading `<win64>/openark-join-state.json` in O(1) with fallback to
//! legacy `game_watch` replay only when the state file is absent. Read-only; safe to poll.
//! `game crash`: the newest UE4 crash (`Saved/Logs` dump + crashstack) with named frames
//! when this PC has pdbscan.exe and a matching ShooterGame.pdb (`game_watch::crash`).

use super::{paths, Arg, Command, Ctx};
use crate::game_watch::{self, WatchConfig};
use crate::join_observer::{self, ObservedStatus, ObserverConfig};
use crate::patcher::inspect_status;
use ark_contracts::join::{fmt_bytes, fmt_duration, JOIN_STATE_FILE};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// pdbscan answers in ~0.2 s from its cached index; the first run on a new exe builds it.
const SYMBOL_BUDGET: Duration = Duration::from_secs(20);

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct GameArgs {
    pub tiny: bool,
    pub full: bool,
    /// Exact `ShooterGame/Binaries/Win64` folder (tools like `openark dev` know theirs).
    pub win64: Option<String>,
}

const WIN64_ARG: Arg = Arg::text("win64", "Read this ShooterGame/Binaries/Win64 folder instead of --tiny/--full");

fn args_win64(ctx: &Ctx, a: &GameArgs) -> Result<PathBuf, String> {
    match &a.win64 {
        Some(w) if !w.trim().is_empty() => Ok(PathBuf::from(w.trim())),
        _ => pick_win64(ctx, a.tiny, a.full),
    }
}

pub(super) fn pick_win64(ctx: &Ctx, tiny: bool, full: bool) -> Result<PathBuf, String> {
    let st = inspect_status(&ctx.cfg, ctx.game);
    let (t, f) = (paths::tiny_win64(&st), paths::full_win64(&st));
    let chosen = match (tiny, full) {
        (true, true) => return Err("Pick --tiny or --full, not both.".into()),
        (true, false) => t,
        (false, true) => f,
        _ => [t, f].into_iter().flatten().max_by_key(|w| {
            [JOIN_STATE_FILE, game_watch::DIAG_LOG]
                .into_iter()
                .filter_map(|name| std::fs::metadata(w.join(name)).and_then(|m| m.modified()).ok())
                .max()
        }),
    };
    chosen.ok_or_else(|| "No OpenARK install found (run `OpenARK.exe status`).".into())
}

pub(super) fn steamapps_dirs(ctx: &Ctx) -> Vec<PathBuf> {
    let st = inspect_status(&ctx.cfg, ctx.game);
    let root = st.steam_root.clone().or_else(|| ctx.cfg.steam_root_override.clone());
    match root {
        Some(r) => crate::steam::discover_library_folders(&r)
            .into_iter()
            .map(|lib| lib.join("steamapps"))
            .collect(),
        None => Vec::new(),
    }
}

pub struct GameStatus;

impl Command for GameStatus {
    type Args = GameArgs;
    type Output = ObservedStatus;
    const NAME: &'static str = "game status";
    const SUMMARY: &'static str = "Live ARK launch/join status: starting, payload, mods, loading, in game or closed (with the next step on errors)";
    const ARGS: &'static [Arg] = &[
        Arg::flag("tiny", "Read the Tiny install's join state / diag log"),
        Arg::flag("full", "Read the full install's join state / diag log"),
        WIN64_ARG,
    ];
    fn run(ctx: &Ctx, a: GameArgs) -> Result<ObservedStatus, String> {
        let explicit_win64 = a.win64.as_deref().is_some_and(|w| !w.trim().is_empty());
        let app_state_file = (!explicit_win64 && !a.full).then(join_observer::app_state_file_path).flatten();
        let win64 = match args_win64(ctx, &a) {
            Ok(w) => w,
            Err(e) => {
                if app_state_file.as_ref().is_some_and(|p| p.is_file()) {
                    PathBuf::new()
                } else {
                    return Err(e);
                }
            }
        };
        let pids = super::process::pids_named(ctx.game.exe_name());
        let cfg = ObserverConfig {
            win64,
            steamapps_dirs: steamapps_dirs(ctx),
            app_state_file,
        };
        let mut snap = join_observer::snapshot_from_files(&cfg, pids.first().copied(), !pids.is_empty());
        if let Some(c) = snap.crash.as_mut() {
            game_watch::crash::symbolize_here(c, &cfg.win64, SYMBOL_BUDGET);
            snap.refresh_after_symbolize();
        }
        Ok(snap)
    }

    fn text(v: &Value) -> String {
        let s = |obj: &Value, k: &str| obj[k].as_str().filter(|x| !x.is_empty()).map(str::to_string);
        let n = |obj: &Value, k: &str| obj[k].as_u64();
        let mut lines = vec![v["line"].as_str().unwrap_or("ARK is closed.").to_string()];
        let typed = v["typed"].as_bool() == Some(true);
        let running = if v["running"].as_bool() == Some(true) { "yes" } else { "no" };
        if typed {
            let mut stage_line = format!("  stage: {} · running: {running}", s(v, "stage").unwrap_or_default());
            if let Some(sub) = s(v, "substate").filter(|sub| sub != "none") {
                stage_line.push_str(&format!(" · substate: {sub}"));
            }
            lines.push(stage_line);
            if let Some(pid) = n(v, "pid") {
                lines.push(format!("  pid: {pid}"));
            }
            if let Some(map) = s(v, "map") {
                lines.push(format!("  map: {map}"));
            }
            if let Some(mods) = v.get("mods").filter(|m| m.is_object()) {
                if let (Some(r), Some(t)) = (n(mods, "ready"), n(mods, "total")) {
                    let src = s(mods, "source").unwrap_or_default();
                    if src.is_empty() {
                        lines.push(format!("  mods: {r}/{t} ready"));
                    } else {
                        lines.push(format!("  mods: {r}/{t} ready ({src})"));
                    }
                }
            }
            if let Some(p) = v.get("progress").filter(|p| p.is_object()) {
                let bytes_done = n(p, "bytes_done").unwrap_or(0);
                let bytes_exp = n(p, "bytes_expected").filter(|&b| b > 0);
                let read_bps = n(p, "read_bps").unwrap_or(0);
                let items_done = n(p, "items_done").unwrap_or(0);
                let items_exp = n(p, "items_expected").filter(|&i| i > 0);
                let eta = n(p, "eta_secs");
                let est = if p["expected_is_estimate"].as_bool() == Some(true) { "~" } else { "" };
                let mut parts = Vec::new();
                if let Some(exp) = bytes_exp {
                    parts.push(format!("{} / {est}{}", fmt_bytes(bytes_done), fmt_bytes(exp)));
                } else if bytes_done > 0 {
                    parts.push(fmt_bytes(bytes_done));
                }
                if let Some(exp) = items_exp {
                    parts.push(format!("{items_done} / {est}{exp} assets"));
                } else if items_done > 0 && bytes_done == 0 {
                    parts.push(format!("{items_done} assets"));
                }
                if read_bps >= ark_contracts::join::MIN_ETA_READ_BPS {
                    parts.push(format!("{:.1} MB/s", read_bps as f64 / (1024.0 * 1024.0)));
                }
                if let Some(e) = eta {
                    parts.push(format!("{est}{} left", fmt_duration(e)));
                }
                if !parts.is_empty() {
                    lines.push(format!("  progress: {}", parts.join(" · ")));
                }
            }
            if let Some(stuck) = v.get("stuck").filter(|x| x.is_object()) {
                if let Some(sum) = s(stuck, "summary") {
                    lines.push(format!("  stuck: {sum}"));
                }
                if let Some(next) = s(stuck, "next_step") {
                    lines.push(format!("  next: {next}"));
                }
            }
            if let Some(fail) = v.get("failure").filter(|x| x.is_object()) {
                if let Some(code) = fail["exit_code"].as_i64() {
                    lines.push(format!("  exit code: {code}"));
                }
                if let Some(sum) = s(fail, "summary") {
                    lines.push(format!("  error: {sum}"));
                }
                if let Some(d) = s(fail, "detail") {
                    lines.push(format!("  detail: {d}"));
                }
                if let Some(next) = s(fail, "next_step") {
                    lines.push(format!("  next: {next}"));
                }
            }
        } else {
            let leg = v.get("legacy").filter(|x| x.is_object()).unwrap_or(v);
            lines.push(format!("  stage: {} · running: {running}", s(leg, "stage").unwrap_or_default()));
            if let Some(pid) = n(leg, "pid") {
                lines.push(format!("  pid: {pid}"));
            }
            if let Some(map) = s(leg, "map") {
                lines.push(format!("  map: {map}"));
            }
            if let (Some(r), Some(t)) = (n(leg, "mods_ready"), n(leg, "mods_total")) {
                let mb = n(leg, "mods_mb").unwrap_or(0);
                lines.push(format!(
                    "  mods: {r}/{t} ready, {mb} MB{}",
                    if leg["mods_stalled"].as_bool() == Some(true) { " (stalled)" } else { "" }
                ));
            }
            if let Some(bytes) = n(leg, "stream_bytes") {
                let speed = n(leg, "stream_speed_bps")
                    .map(|b| format!(" at {}", crate::bootstrap::format_compact_size(b)))
                    .unwrap_or_default();
                lines.push(format!("  streamed: {}{speed}", crate::bootstrap::format_compact_size(bytes)));
            }
            if let Some(age) = n(leg, "diag_age_secs") {
                lines.push(format!("  diag: updated {age}s ago"));
            }
            if let Some(code) = leg["exit_code"].as_i64() {
                lines.push(format!("  exit code: {code}"));
            }
            if let Some(err) = s(leg, "error") {
                lines.push(format!("  error: {err}"));
            }
            if let Some(d) = s(leg, "detail") {
                lines.push(format!("  detail: {d}"));
            }
            if let Some(next) = s(leg, "next_step") {
                lines.push(format!("  next: {next}"));
            }
        }
        lines.extend(crash_lines(&v["crash"]));
        lines.join("\n")
    }
}

/// Frame lines for a serialized [`game_watch::Crash`] (empty when there is none).
fn crash_lines(c: &Value) -> Vec<String> {
    let Ok(crash) = serde_json::from_value::<game_watch::Crash>(c.clone()) else { return Vec::new() };
    let mut lines = vec![format!("  crash: {}", crash.headline())];
    lines.extend(crash.report_lines().into_iter().map(|l| format!("  {l}")));
    for f in [&crash.dump, &crash.crashstack].into_iter().flatten() {
        lines.push(format!("  file: {}", f.display()));
    }
    lines
}

#[derive(Serialize)]
pub struct CrashOut {
    pub win64: PathBuf,
    pub crash: Option<game_watch::Crash>,
    pub age_secs: Option<u64>,
    /// Why frames are unnamed (no pdbscan/PDB here, or pdbscan failed).
    pub note: Option<String>,
}

pub struct GameCrash;

impl Command for GameCrash {
    type Args = GameArgs;
    type Output = CrashOut;
    const NAME: &'static str = "game crash";
    const SUMMARY: &'static str = "Newest ARK crash: exception and top stack frames (named on a PC with pdbscan + ShooterGame.pdb)";
    const ARGS: &'static [Arg] = &[
        Arg::flag("tiny", "Read the Tiny install's crash files"),
        Arg::flag("full", "Read the full install's crash files"),
        WIN64_ARG,
    ];
    fn run(ctx: &Ctx, a: GameArgs) -> Result<CrashOut, String> {
        let win64 = args_win64(ctx, &a)?;
        let logs = game_watch::crash::logs_dir(&win64).ok_or("No Saved/Logs folder beside this install.")?;
        let cfg = WatchConfig { win64: win64.clone(), steamapps_dirs: Vec::new() };
        // The diag session's exe base only rebases a crash from that same session.
        let session = game_watch::Watch::resume(&cfg, None, false).and_then(|w| w.crash().cloned());
        let latest = match session {
            Some(c) => {
                let t = [&c.dump, &c.crashstack].into_iter().flatten().filter_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok()).max();
                Some((c, t.unwrap_or_else(SystemTime::now)))
            }
            None => game_watch::crash::read_latest(&logs, None),
        };
        let Some((mut crash, at)) = latest else {
            return Ok(CrashOut { win64, crash: None, age_secs: None, note: Some(format!("No crash files in {}.", logs.display())) });
        };
        let note = game_watch::crash::symbolize_here(&mut crash, &win64, SYMBOL_BUDGET);
        let age_secs = SystemTime::now().duration_since(at).ok().map(|d| d.as_secs());
        Ok(CrashOut { win64, crash: Some(crash), age_secs, note })
    }
    fn text(v: &Value) -> String {
        if v["crash"].is_null() {
            return v["note"].as_str().unwrap_or("No crash found.").to_string();
        }
        let mut lines = Vec::new();
        if let Some(age) = v["age_secs"].as_u64() {
            let ago = match age {
                0..=119 => format!("{age} s"),
                120..=7199 => format!("{} min", age / 60),
                _ => format!("{} h", age / 3600),
            };
            lines.push(format!("ARK crashed {ago} ago."));
        }
        lines.extend(crash_lines(&v["crash"]));
        if let Some(n) = v["note"].as_str() {
            lines.push(format!("  note: {n}"));
        }
        lines.join("\n")
    }
}

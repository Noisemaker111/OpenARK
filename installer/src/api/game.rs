//! `game status`: the same live launch/join truth the GUI shows (`crate::game_watch`),
//! replayed from the payload's diag tail in one read. Read-only; safe to poll.

use super::{paths, Arg, Command, Ctx};
use crate::game_watch::{self, WatchConfig};
use crate::patcher::inspect_status;
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct GameArgs {
    pub tiny: bool,
    pub full: bool,
}

fn pick_win64(ctx: &Ctx, tiny: bool, full: bool) -> Result<PathBuf, String> {
    let st = inspect_status(&ctx.cfg, ctx.game);
    let (t, f) = (paths::tiny_win64(&st), paths::full_win64(&st));
    let chosen = match (tiny, full) {
        (true, true) => return Err("Pick --tiny or --full, not both.".into()),
        (true, false) => t,
        (false, true) => f,
        _ => [t, f].into_iter().flatten().max_by_key(|w| {
            std::fs::metadata(w.join(game_watch::DIAG_LOG))
                .and_then(|m| m.modified())
                .ok()
        }),
    };
    chosen.ok_or_else(|| "No OpenARK install found (run `OpenARK.exe status`).".into())
}

fn steamapps_dirs(ctx: &Ctx) -> Vec<PathBuf> {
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
    type Output = game_watch::Snapshot;
    const NAME: &'static str = "game status";
    const SUMMARY: &'static str = "Live ARK launch/join status: starting, payload, mods, loading, in game or closed (with the next step on errors)";
    const ARGS: &'static [Arg] = &[
        Arg::flag("tiny", "Read the Tiny install's diag log"),
        Arg::flag("full", "Read the full install's diag log"),
    ];
    fn run(ctx: &Ctx, a: GameArgs) -> Result<game_watch::Snapshot, String> {
        let win64 = pick_win64(ctx, a.tiny, a.full)?;
        let pids = super::process::pids_named(ctx.game.exe_name());
        let cfg = WatchConfig { win64, steamapps_dirs: steamapps_dirs(ctx) };
        Ok(game_watch::snapshot_from_files(&cfg, pids.first().copied(), !pids.is_empty()))
    }

    fn text(v: &Value) -> String {
        let s = |k: &str| v[k].as_str().map(str::to_string);
        let n = |k: &str| v[k].as_u64();
        let mut lines = vec![v["line"].as_str().unwrap_or("ARK is closed.").to_string()];
        lines.push(format!(
            "  stage: {} · running: {}",
            s("stage").unwrap_or_default(),
            if v["running"].as_bool() == Some(true) { "yes" } else { "no" }
        ));
        if let Some(pid) = n("pid") {
            lines.push(format!("  pid: {pid}"));
        }
        if let Some(map) = s("map") {
            lines.push(format!("  map: {map}"));
        }
        if let (Some(r), Some(t)) = (n("mods_ready"), n("mods_total")) {
            let mb = n("mods_mb").unwrap_or(0);
            lines.push(format!(
                "  mods: {r}/{t} ready, {mb} MB{}",
                if v["mods_stalled"].as_bool() == Some(true) { " (stalled)" } else { "" }
            ));
        }
        if let Some(bytes) = n("stream_bytes") {
            let speed = n("stream_speed_bps")
                .map(|b| format!(" at {}", crate::bootstrap::format_compact_size(b)))
                .unwrap_or_default();
            lines.push(format!("  streamed: {}{speed}", crate::bootstrap::format_compact_size(bytes)));
        }
        if let Some(age) = n("diag_age_secs") {
            lines.push(format!("  diag: updated {age}s ago"));
        }
        if let Some(code) = v["exit_code"].as_i64() {
            lines.push(format!("  exit code: {code}"));
        }
        if let Some(err) = s("error") {
            lines.push(format!("  error: {err}"));
        }
        if let Some(d) = s("detail") {
            lines.push(format!("  detail: {d}"));
        }
        if let Some(next) = s("next_step") {
            lines.push(format!("  next: {next}"));
        }
        lines.join("\n")
    }
}

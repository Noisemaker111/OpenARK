//! `status`: one read-only snapshot of the app, Steam, the full install, Tiny and the game process.

use super::{paths, Arg, Command, Ctx};
use crate::bootstrap::format_compact_size;
use crate::patcher::{inspect_status, GameStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct NoArgs {}

#[derive(Serialize)]
pub struct PayloadVersions {
    /// Signed payload this OpenARK.exe ships (and installs on repair).
    pub bundled: Option<u64>,
    /// `active_version` in the full install's `ark-payload/state.json`.
    pub full: Option<u64>,
    /// `active_version` in the Tiny folder's `ark-payload/state.json`.
    pub tiny: Option<u64>,
}

#[derive(Serialize)]
pub struct TinySummary {
    pub dir: Option<std::path::PathBuf>,
    pub installed: bool,
    pub runnable_ready: bool,
    pub missing: Vec<String>,
    pub origin_url: Option<String>,
    /// GUI setting: Launch/Join use Tiny.
    pub preferred: bool,
}

#[derive(Serialize)]
pub struct StatusOut {
    pub app_version: String,
    pub game_running: bool,
    pub ready_to_join: bool,
    pub payload_versions: PayloadVersions,
    pub tiny: TinySummary,
    #[serde(flatten)]
    pub status: GameStatus,
}

/// An install is fresh when its verified active payload is at least the bundled payload
/// — receipt integrity alone no longer counts (a stale-but-valid receipt is not joinable).
fn fresh_payload(win64: Option<&std::path::Path>, bundled: Option<u64>) -> bool {
    let Some(w) = win64 else { return false };
    let Ok(active) = crate::payloads::validate_installed_loader_state(&w.join("ark-payload")) else { return false };
    bundled.map_or(true, |b| active >= b)
}

pub fn snapshot(ctx: &Ctx) -> StatusOut {
    let st = inspect_status(&ctx.cfg, ctx.game);
    let prefs = paths::read_prefs();
    let readiness = st.stream_readiness.as_ref();
    let tiny_ready = readiness.is_some_and(|r| r.runnable_ready);
    let full_ready = st.perf_installed && st.game_dir_valid;
    let bundled = crate::payloads::bundled_payload_version(ctx.cfg.payload_dir_override.as_deref());
    let full_fresh = fresh_payload(paths::full_win64(&st).as_deref(), bundled);
    let tiny_fresh = fresh_payload(paths::tiny_win64(&st).as_deref(), bundled);
    StatusOut {
        app_version: crate::releases::VERSION.to_string(),
        game_running: crate::steam::process_running(ctx.game.exe_name()),
        ready_to_join: st.integrity_issues.is_empty()
            && ((tiny_ready && tiny_fresh) || (full_ready && full_fresh)),
        payload_versions: PayloadVersions {
            bundled,
            full: paths::full_win64(&st).and_then(|w| paths::active_payload_version(&w)),
            tiny: paths::tiny_win64(&st).and_then(|w| paths::active_payload_version(&w)),
        },
        tiny: TinySummary {
            dir: st.stream_dir.clone(),
            installed: st.stream_installed,
            runnable_ready: tiny_ready,
            missing: readiness.map(|r| r.missing_items.clone()).unwrap_or_default(),
            origin_url: paths::tiny_origin(&st),
            preferred: prefs.tiny_install,
        },
        status: st,
    }
}

pub struct Status;
impl Command for Status {
    type Args = NoArgs;
    type Output = StatusOut;
    const NAME: &'static str = "status";
    const SUMMARY: &'static str = "App version, Steam, full install, Tiny, payload versions and whether ARK is running";
    const ARGS: &'static [Arg] = &[];
    fn run(ctx: &Ctx, _: NoArgs) -> Result<StatusOut, String> {
        Ok(snapshot(ctx))
    }
    fn text(v: &Value) -> String {
        let s = |k: &str| v[k].as_str().map(str::to_string).unwrap_or_else(|| "-".into());
        let yes = |b: &Value| if b.as_bool() == Some(true) { "yes" } else { "no" };
        let ver = |b: &Value| b.as_u64().map(|n| format!("v{n}")).unwrap_or_else(|| "-".into());
        let pv = &v["payload_versions"];
        let tiny = &v["tiny"];
        let tiny_state = if tiny["runnable_ready"].as_bool() == Some(true) {
            let size = v["stream_readiness"]["total_bytes"].as_u64().map(format_compact_size).unwrap_or_default();
            format!("ready ({size})")
        } else if tiny["installed"].as_bool() == Some(true) {
            format!("staged, missing: {}", tiny["missing"])
        } else {
            "not installed".into()
        };
        let mut lines = vec![
            format!("OpenARK {}", s("app_version")),
            format!("  ARK running:   {}", yes(&v["game_running"])),
            format!("  Steam:         {} ({})", s("steam_root"), if v["steam_running"] == true { "running" } else { "closed" }),
            format!("  Full install:  {} (perf patch {})", s("game_dir"), if v["perf_installed"] == true { "installed" } else { "not installed" }),
            format!("  Tiny:          {} [{}]{}", tiny["dir"].as_str().unwrap_or("-"), tiny_state, if tiny["preferred"] == true { " (preferred)" } else { "" }),
            format!("  Tiny origin:   {}", tiny["origin_url"].as_str().unwrap_or("-")),
            format!("  Payload:       bundled {}, full {}, tiny {}", ver(&pv["bundled"]), ver(&pv["full"]), ver(&pv["tiny"])),
            format!("  Ready to join: {}", yes(&v["ready_to_join"])),
        ];
        for w in v["integrity_warnings"].as_array().into_iter().flatten() {
            lines.push(format!("  Patch files changed: {} (run `OpenARK.exe verify`)", w.as_str().unwrap_or("")));
        }
        lines.join("\n")
    }
}

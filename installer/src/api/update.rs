//! `update check`, `update install`, `update live` and `update auto`: the GUI's Update button without a window
//! (`releases::check_available` + `releases::install_update`: size + SHA-256 pinned download,
//! then self-replace; or a payload-only release via `payload_release::install`, then a repair
//! from it when ARK is closed). Headless installs never relaunch the app. A new OpenARK.exe
//! installed while ARK runs is asked once (`update live`) to send its payload to the running
//! game, so an update reaches a player mid-session by live swap, with no restart or rejoin.

use super::{Arg, Command, Ctx};
use crate::releases::{self, ReleaseCandidate};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct Latest {
    pub tag: String,
    /// `app` (new OpenARK.exe) or `payload` (signed game payload only, no restart).
    pub kind: &'static str,
    /// File name of the release asset.
    pub asset: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

impl From<&ReleaseCandidate> for Latest {
    fn from(c: &ReleaseCandidate) -> Self {
        Latest {
            tag: c.tag.clone(),
            kind: if c.payload.is_some() { "payload" } else { "app" },
            asset: c.url.rsplit('/').next().unwrap_or_default().to_string(),
            url: c.url.clone(),
            size: c.size,
            sha256: c.sha256.clone(),
        }
    }
}

#[derive(Serialize)]
pub struct UpdateCheckOut {
    pub current_version: String,
    /// Newest qualifying release newer than this build (`None` = up to date).
    pub latest: Option<Latest>,
    pub update_available: bool,
}

#[cfg(windows)]
fn check(ctx: &Ctx) -> Result<Option<ReleaseCandidate>, String> {
    let st = crate::patcher::inspect_status(&ctx.cfg, ctx.game);
    releases::check_available(crate::payload_release::installed_floor(&st, ctx.cfg.payload_dir_override.as_deref()))
}
#[cfg(not(windows))]
fn check(_: &Ctx) -> Result<Option<ReleaseCandidate>, String> {
    Err("Updates require Windows.".into())
}
#[cfg(windows)]
fn install(ctx: &Ctx, c: &ReleaseCandidate) -> Result<(String, Vec<String>, bool), String> {
    if c.payload.is_none() {
        let tag = releases::install_update(c)?;
        let live = if !super::launch::own_game_pids(ctx).is_empty() { live_from_new_exe(ctx) } else { Vec::new() };
        // Self-replaced on disk: this headless process still runs the old in-memory VERSION.
        return Ok((tag, live, true));
    }
    let st = crate::patcher::inspect_status(&ctx.cfg, ctx.game);
    let targets = crate::payload_release::install_targets(&st);
    crate::payload_release::install(c, &targets)?;
    // ARK closed: stage the downloaded payload into every patched copy now (it is newest in
    // the payload roots). ARK open: `install` already dropped it in for a live swap.
    if !targets.is_empty() && super::launch::own_game_pids(ctx).is_empty() {
        super::install::Repair::run(ctx, Default::default())?;
    }
    Ok((c.tag.clone(), Vec::new(), false))
}
#[cfg(not(windows))]
fn install(_: &Ctx, _: &ReleaseCandidate) -> Result<(String, Vec<String>, bool), String> {
    Err("Updates require Windows.".into())
}

/// The new OpenARK.exe (self-replaced at this path) carries the new payload; this process still
/// holds the old one. Run the new exe's `update live` with this call's folders and report its lines.
#[cfg(windows)]
fn live_from_new_exe(ctx: &Ctx) -> Vec<String> {
    let Ok(exe) = std::env::current_exe() else { return vec!["live swap skipped: own path unknown".into()] };
    let out = std::process::Command::new(&exe).args(forwarded_folders(&ctx.cfg)).args(["update", "live", "--json"]).output();
    match out {
        Ok(o) if o.status.success() => serde_json::from_slice::<UpdateLiveOut>(&o.stdout)
            .map(|l| l.installs)
            .unwrap_or_else(|_| vec![format!("live swap: {}", String::from_utf8_lossy(&o.stdout).trim())]),
        // An exe from before `update live` existed: the GUI's startup sync sends it on next open.
        Ok(o) => vec![format!("live swap not sent by the new exe: {}", String::from_utf8_lossy(&o.stderr).trim())],
        Err(e) => vec![format!("live swap not sent: could not start {}: {e}", exe.display())],
    }
}

/// The global folder flags this call ran with, for a child OpenARK.exe acting on the same installs.
pub fn forwarded_folders(cfg: &crate::patcher::PatcherConfig) -> Vec<std::ffi::OsString> {
    let mut a = Vec::new();
    for (flag, v) in [
        ("--steam-root", &cfg.steam_root_override),
        ("--game-dir", &cfg.game_dir_override),
        ("--stream-dir", &cfg.stream_dir_override),
        ("--payload-dir", &cfg.payload_dir_override),
    ] {
        if let Some(p) = v {
            a.push(flag.into());
            a.push(p.clone().into_os_string());
        }
    }
    a
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct NoArgs {}

pub struct UpdateCheck;
impl Command for UpdateCheck {
    type Args = NoArgs;
    type Output = UpdateCheckOut;
    const NAME: &'static str = "update check";
    const SUMMARY: &'static str = "Current version, the latest release (tag, asset) and whether an update is available";
    const ARGS: &'static [Arg] = &[];
    fn run(ctx: &Ctx, _: NoArgs) -> Result<UpdateCheckOut, String> {
        let latest = check(ctx)?;
        Ok(UpdateCheckOut {
            current_version: releases::VERSION.to_string(),
            update_available: latest.is_some(),
            latest: latest.as_ref().map(Latest::from),
        })
    }
}

#[derive(Serialize)]
pub struct UpdateInstallOut {
    pub previous_version: String,
    /// Tag now on disk (`None` = already up to date, nothing changed).
    pub installed: Option<String>,
    pub exe: Option<std::path::PathBuf>,
    /// The running process keeps the old version; the next start runs the new one.
    pub relaunched: bool,
    /// True when a new OpenARK.exe was self-installed headless: callers must restart the
    /// app instead of continuing on the old in-memory `VERSION` (payload-only updates: false).
    pub restart_required: bool,
    /// One line per installed game copy when ARK was running: sent for a live swap, or why not.
    pub live_swap: Vec<String>,
}

pub struct UpdateInstall;
impl Command for UpdateInstall {
    type Args = NoArgs;
    type Output = UpdateInstallOut;
    const NAME: &'static str = "update install";
    const SUMMARY: &'static str = "Download, verify and install the latest release: a new OpenARK.exe (size + SHA-256, self-replace) or signed game fixes (Ed25519); a running ARK swaps the new payload in live; relaunches nothing";
    const ARGS: &'static [Arg] = &[];
    fn run(ctx: &Ctx, _: NoArgs) -> Result<UpdateInstallOut, String> {
        let (installed, live_swap, restart_required) = match check(ctx)? {
            Some(c) => install(ctx, &c).map(|(t, l, r)| (Some(t), l, r))?,
            None => (None, Vec::new(), false),
        };
        Ok(UpdateInstallOut {
            previous_version: releases::VERSION.to_string(),
            installed,
            exe: std::env::current_exe().ok(),
            relaunched: false,
            restart_required,
            live_swap,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub struct UpdateLiveOut {
    pub payload: String,
    /// True when ARK was running (nothing is sent to a closed game; its next start loads the payload).
    pub ark_running: bool,
    pub installs: Vec<String>,
}

/// Send this exe's payload to the running game: what a just-installed OpenARK.exe does for the
/// old one (`update install`), and what the GUI does at startup while ARK runs.
#[cfg(windows)]
pub fn live(ctx: &Ctx) -> Result<UpdateLiveOut, String> {
    let (src, code, sha) = crate::payload_release::bundled_for_live(ctx.cfg.payload_dir_override.as_deref())?;
    let payload = ark_contracts::release::version_label(code);
    if super::launch::own_game_pids(ctx).is_empty() {
        return Ok(UpdateLiveOut { payload, ark_running: false, installs: Vec::new() });
    }
    let st = crate::patcher::inspect_status(&ctx.cfg, ctx.game);
    let targets = crate::payload_release::install_targets(&st);
    let installs = crate::payload_release::live_drop(&src, code, &sha, &targets).into_iter().map(|d| d.line).collect();
    Ok(UpdateLiveOut { payload, ark_running: true, installs })
}
#[cfg(not(windows))]
pub fn live(_: &Ctx) -> Result<UpdateLiveOut, String> {
    Err("Updates require Windows.".into())
}

pub struct UpdateLive;
impl Command for UpdateLive {
    type Args = NoArgs;
    type Output = UpdateLiveOut;
    const NAME: &'static str = "update live";
    const SUMMARY: &'static str = "Send this OpenARK.exe's signed payload to a running ARK (every installed copy behind it swaps it in live; no restart)";
    const ARGS: &'static [Arg] = &[];
    fn run(ctx: &Ctx, _: NoArgs) -> Result<UpdateLiveOut, String> {
        live(ctx)
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct AutoArgs {
    /// `on` or `off`; absent reads the setting.
    pub set: Option<String>,
}

#[derive(Serialize)]
pub struct UpdateAutoOut {
    /// Whether a running game takes a newly published release by itself.
    pub live_updates: bool,
    pub changed: bool,
}

/// `on|off` (also true/false, 1/0, yes/no) -> bool.
fn on_off(v: &str) -> Result<bool, String> {
    match v.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        other => Err(format!("--set takes on or off, not '{other}'")),
    }
}

pub struct UpdateAuto;
impl Command for UpdateAuto {
    type Args = AutoArgs;
    type Output = UpdateAutoOut;
    const NAME: &'static str = "update auto";
    const SUMMARY: &'static str = "Live updates: a running ARK takes a newly published OpenARK release by itself, on any screen, no restart (on by default; --set off stops it; also \"Live updates\" in the app and in-game settings)";
    const ARGS: &'static [Arg] = &[Arg::text("set", "on or off")];
    fn run(_: &Ctx, a: AutoArgs) -> Result<UpdateAutoOut, String> {
        use ark_contracts::client_options::{AUTO_UPDATE, Options};
        let mut o = Options::load();
        let was = o.0[AUTO_UPDATE];
        let Some(v) = a.set else { return Ok(UpdateAutoOut { live_updates: was, changed: false }) };
        let want = on_off(&v)?;
        if want != was {
            o.set(AUTO_UPDATE, want).map_err(|e| format!("Could not save the setting: {e}"))?;
        }
        Ok(UpdateAutoOut { live_updates: Options::load().0[AUTO_UPDATE], changed: want != was })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_names_the_asset() {
        let c = ReleaseCandidate {
            tag: "v1.2.0".into(),
            url: "https://github.com/x/y/releases/download/v1.2.0/OpenARK-v1.2.0.exe".into(),
            size: 5,
            sha256: "ab".into(),
            payload: None,
        };
        let l = Latest::from(&c);
        assert_eq!((l.tag.as_str(), l.asset.as_str(), l.size), ("v1.2.0", "OpenARK-v1.2.0.exe", 5));
    }

    #[test]
    fn auto_takes_on_or_off() {
        assert_eq!(on_off(" ON "), Ok(true));
        assert_eq!(on_off("no"), Ok(false));
        assert!(on_off("maybe").is_err());
    }

    /// The new exe's `update live` must act on the same installs as the `update install` that ran it.
    #[test]
    fn new_exe_gets_this_calls_folders() {
        let cfg = crate::patcher::PatcherConfig {
            stream_dir_override: Some("D:/Tiny".into()),
            game_dir_override: Some("C:/ARK".into()),
            ..Default::default()
        };
        let a: Vec<String> = forwarded_folders(&cfg).into_iter().map(|s| s.to_string_lossy().into_owned()).collect();
        assert_eq!(a, ["--game-dir", "C:/ARK", "--stream-dir", "D:/Tiny"]);
        assert!(forwarded_folders(&Default::default()).is_empty());
    }
}

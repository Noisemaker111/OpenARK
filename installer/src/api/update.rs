//! `update check` and `update install`: the GUI's Update button without a window
//! (`releases::check_available` + `releases::install_update`: size + SHA-256 pinned download,
//! then self-replace; or a payload-only release via `payload_release::install`, then a repair
//! from it when ARK is closed). Headless installs never relaunch anything.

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
fn install(ctx: &Ctx, c: &ReleaseCandidate) -> Result<String, String> {
    if c.payload.is_none() {
        return releases::install_update(c);
    }
    let st = crate::patcher::inspect_status(&ctx.cfg, ctx.game);
    let targets = crate::payload_release::install_targets(&st);
    crate::payload_release::install(c, &targets)?;
    // ARK closed: stage the downloaded payload into every patched copy now (it is newest in
    // the payload roots). ARK open: `install` already dropped it in for a live swap.
    if !targets.is_empty() && !crate::steam::process_running(ctx.game.exe_name()) {
        super::install::Repair::run(ctx, Default::default())?;
    }
    Ok(c.tag.clone())
}
#[cfg(not(windows))]
fn install(_: &Ctx, _: &ReleaseCandidate) -> Result<String, String> {
    Err("Updates require Windows.".into())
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
}

pub struct UpdateInstall;
impl Command for UpdateInstall {
    type Args = NoArgs;
    type Output = UpdateInstallOut;
    const NAME: &'static str = "update install";
    const SUMMARY: &'static str = "Download, verify and install the latest release: a new OpenARK.exe (size + SHA-256, self-replace) or signed game fixes (Ed25519, live swap if ARK runs); relaunches nothing";
    const ARGS: &'static [Arg] = &[];
    fn run(ctx: &Ctx, _: NoArgs) -> Result<UpdateInstallOut, String> {
        let installed = match check(ctx)? {
            Some(c) => Some(install(ctx, &c)?),
            None => None,
        };
        Ok(UpdateInstallOut {
            previous_version: releases::VERSION.to_string(),
            installed,
            exe: std::env::current_exe().ok(),
            relaunched: false,
        })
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
}

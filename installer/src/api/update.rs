//! `update check` and `update install`: the GUI's Update button without a window
//! (`releases::check_available` + `releases::install_update`: size + SHA-256 pinned download,
//! then self-replace). Headless installs never relaunch anything.

use super::{Arg, Command, Ctx};
use crate::releases::{self, ReleaseCandidate};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct Latest {
    pub tag: String,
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
fn check() -> Result<Option<ReleaseCandidate>, String> {
    releases::check_available()
}
#[cfg(not(windows))]
fn check() -> Result<Option<ReleaseCandidate>, String> {
    Err("Updates require Windows.".into())
}
#[cfg(windows)]
fn install(c: &ReleaseCandidate) -> Result<String, String> {
    releases::install_update(c)
}
#[cfg(not(windows))]
fn install(_: &ReleaseCandidate) -> Result<String, String> {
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
    fn run(_: &Ctx, _: NoArgs) -> Result<UpdateCheckOut, String> {
        let latest = check()?;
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
    const SUMMARY: &'static str = "Download, verify (size + SHA-256) and replace this OpenARK.exe with the latest release; relaunches nothing";
    const ARGS: &'static [Arg] = &[];
    fn run(_: &Ctx, _: NoArgs) -> Result<UpdateInstallOut, String> {
        let installed = match check()? {
            Some(c) => Some(install(&c)?),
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
        };
        let l = Latest::from(&c);
        assert_eq!((l.tag.as_str(), l.asset.as_str(), l.size), ("v1.2.0", "OpenARK-v1.2.0.exe", 5));
    }
}

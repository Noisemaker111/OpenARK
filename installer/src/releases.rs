//! Opt-in updates follow stable GitHub releases only. Commit snapshots and drafts never qualify.
use semver::Version;
use serde::Deserialize;

pub const VERSION: &str = match option_env!("OPENARK_RELEASE_TAG") {
    Some(t) => t,
    None => "v0.0.0-preview",
};
const API: &str = "https://api.github.com/repos/Noisemaker111/OpenARK/releases/latest";
const ORIGIN: &str = "https://github.com/Noisemaker111/OpenARK/releases/download";
const MAX: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}
fn select(release: Release, current: &str) -> Result<Option<Asset>, String> {
    let version =
        |s: &str| Version::parse(s.strip_prefix('v').unwrap_or(s)).map_err(|_| "Invalid release tag".to_string());
    let next = version(&release.tag_name)?;
    if release.draft
        || release.prerelease
        || !next.pre.is_empty()
        || !next.build.is_empty()
        || next <= version(current)?
    {
        return Ok(None);
    }
    let url = format!("{ORIGIN}/v{next}/OpenARK.exe");
    let asset = release
        .assets
        .into_iter()
        .find(|a| a.name == "OpenARK.exe" && a.browser_download_url == url && (1..=MAX).contains(&a.size))
        .ok_or("No verified Windows asset")?;
    let hash = asset
        .digest
        .as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
        .ok_or("GitHub did not provide a checksum")?;
    if hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid release checksum".into());
    }
    Ok(Some(asset))
}

#[cfg(windows)]
pub fn check(enabled: &std::sync::atomic::AtomicBool) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::sync::atomic::Ordering;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        .timeout_global(Some(std::time::Duration::from_secs(35)))
        .build()
        .into();
    let fetch = |url: &str, limit: u64| -> Result<Vec<u8>, String> {
        agent
            .get(url)
            .header("User-Agent", "OpenARK-launcher")
            .call()
            .map_err(|e| {
                match e {
                    ureq::Error::StatusCode(404) => "No published release available.",
                    _ => "GitHub update check unavailable.",
                }
                .to_string()
            })?
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|_| "Incomplete release download.".to_string())
    };
    let data = fetch(API, 2 * 1024 * 1024)?;
    let release: Release = serde_json::from_slice(&data).map_err(|_| "Could not read release metadata.")?;
    let tag = release.tag_name.clone();
    let Some(asset) = select(release, VERSION)? else {
        return Ok("OpenARK is up to date.".into());
    };
    if !enabled.load(Ordering::Acquire) {
        return Ok("Auto-update off".into());
    }
    let bytes = fetch(&asset.browser_download_url, MAX)?;
    if bytes.len() as u64 != asset.size
        || !bytes.starts_with(b"MZ")
        || Some(format!("sha256:{:x}", Sha256::digest(&bytes))) != asset.digest
    {
        return Err("Update checksum failed. Kept your current version.".into());
    }
    let folder = tempfile::tempdir().map_err(|_| "Temporary folder unavailable")?;
    let exe = folder.path().join("OpenARK.exe");
    std::fs::write(&exe, bytes).map_err(|_| "Could not stage release")?;
    if !enabled.load(Ordering::Acquire) {
        return Ok("Auto-update off".into());
    }
    self_replace::self_replace(exe).map_err(|_| "Unable to update. Your launcher may be read-only.")?;
    Ok(format!("{tag} installed. Reopen OpenARK to use it."))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn release(tag: &str) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease: false,
            assets: vec![Asset {
                name: "OpenARK.exe".into(),
                browser_download_url: format!("{ORIGIN}/{tag}/OpenARK.exe"),
                size: 6000000,
                digest: Some(format!("sha256:{}", "1".repeat(64))),
            }],
        }
    }
    #[test]
    fn accepts_only_newer_stable_pinned_assets() {
        assert!(select(release("v1.10.0"), "v1.9.0").unwrap().is_some());
        for tag in ["v1.0.0", "v1.1.0", "v2.0.0-rc.1"] {
            assert!(select(release(tag), "v1.1.0").unwrap().is_none())
        }
        let mut r = release("v2.0.0");
        r.assets[0].browser_download_url = "https://example.com/anything".into();
        assert!(select(r, "v1.0.0").is_err());
        let mut r = release("v2.0.0");
        r.assets[0].digest = None;
        assert!(select(r, "v1.0.0").is_err());
    }
}

//! Clean-PC first-time startup download: fetch the pinned official SteamRE
//! DepotDownloader windows-x64 zip, extract only its exe into the caller's
//! private temp staging folder (beside the game root, never beside
//! OpenARK.exe), then run it visible so the user can QR-sign-in with a Steam
//! account that owns ARK. No credentials are ever stored or passed here:
//! authentication is always `-qr` in a visible console, on the user's click.

use crate::game::Game;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

const PINNED_TAG: &str = "DepotDownloader_3.4.0";
const PINNED_ASSET: &str = "DepotDownloader-windows-x64.zip";
// GitHub returns `digest: null` for every SteamRE asset (verified against the
// official API), so the SHA256 is pinned in code from the official artifact
// instead. A re-uploaded or swapped zip fails this check even over TLS.
const PINNED_SIZE: u64 = 33_474_005;
const PINNED_SHA256: &str = "41c9e9f0df54b3ad02e67a11726756e5c73283bd7c2e1b04acfa5ae4c2ed3767";
const API: &str = "https://api.github.com/repos/SteamRE/DepotDownloader/releases/tags/DepotDownloader_3.4.0";
const ORIGIN: &str = "https://github.com/SteamRE/DepotDownloader/releases/download";
const MAX_META: u64 = 2 * 1024 * 1024;
const MAX_ZIP: u64 = 64 * 1024 * 1024;
const APP_ID: &str = "346110";
const DEPOT_ID: &str = "346111";
const MAX_DOWNLOADS: &str = "16";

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

/// Only the exact pinned official asset qualifies: right tag, not a draft or
/// prerelease, exact download URL, exact size, and — when GitHub reports a
/// digest — a well-formed sha256 matching the pin.
fn select(release: Release) -> Result<Asset, String> {
    if release.draft || release.prerelease || release.tag_name != PINNED_TAG {
        return Err("Unexpected DepotDownloader release.".into());
    }
    let url = format!("{ORIGIN}/{PINNED_TAG}/{PINNED_ASSET}");
    let asset = release
        .assets
        .into_iter()
        .find(|a| a.name == PINNED_ASSET && a.browser_download_url == url && a.size == PINNED_SIZE)
        .ok_or("No verified DepotDownloader asset.")?;
    if let Some(digest) = &asset.digest {
        let hash = digest
            .strip_prefix("sha256:")
            .ok_or("GitHub did not provide a SHA256 checksum.")?;
        if hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("Invalid DepotDownloader checksum.".into());
        }
        if !hash.eq_ignore_ascii_case(PINNED_SHA256) {
            return Err("DepotDownloader checksum does not match the pinned release.".into());
        }
    }
    Ok(asset)
}

/// `root` must not exist yet and its parent must be an existing directory
/// (the caller's new private tempfile dir). Tools are staged alongside it.
fn staging_for(root: &Path) -> Result<PathBuf, String> {
    if root.file_name().is_none() {
        return Err("Steam download folder is invalid.".into());
    }
    let parent = root
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or("Steam download folder is invalid.")?;
    if !parent.is_dir() {
        return Err("Steam staging folder is unavailable.".into());
    }
    if root.exists() {
        return Err("Steam download folder already exists.".into());
    }
    Ok(parent.join("depot-tools"))
}

fn depot_args(list: &Path, root: &Path) -> Vec<String> {
    [
        "-app",
        APP_ID,
        "-depot",
        DEPOT_ID,
        "-os",
        "windows",
        "-osarch",
        "64",
        "-qr",
        "-filelist",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain([
        list.to_string_lossy().into_owned(),
        "-dir".into(),
        root.to_string_lossy().into_owned(),
        "-max-downloads".into(),
        MAX_DOWNLOADS.into(),
    ])
    .collect()
}

fn agent(timeout_secs: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        .timeout_global(Some(std::time::Duration::from_secs(timeout_secs)))
        .build()
        .into()
}

fn fetch(agent: &ureq::Agent, url: &str, limit: u64) -> Result<Vec<u8>, String> {
    agent
        .get(url)
        .header("User-Agent", "OpenARK-launcher")
        .call()
        .map_err(|_| "DepotDownloader download unavailable.".to_string())?
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|_| "Incomplete DepotDownloader download.".to_string())
}

fn powershell() -> PathBuf {
    if let Some(root) = std::env::var_os("SystemRoot") {
        let candidate = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("powershell.exe")
}

// Extract exactly one entry by leaf name and stream-copy it to a destination
// we choose, so no other zip entry (LICENSE) and no zip-slip path is honored.
const EXTRACT_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::OpenRead($env:OPENARK_DEPOT_ZIP)
try {
  $hits = @($zip.Entries | Where-Object { $_.Name -eq 'DepotDownloader.exe' })
  if ($hits.Count -ne 1) { throw 'zip must contain exactly one DepotDownloader.exe' }
  $src = $hits[0].Open()
  try {
    $dst = [System.IO.File]::Create($env:OPENARK_DEPOT_EXE)
    try { $src.CopyTo($dst) } finally { $dst.Dispose() }
  } finally { $src.Dispose() }
} finally { $zip.Dispose() }
"#;

fn extract_exe(zip: &Path, exe: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let ok = std::process::Command::new(powershell())
        .args(["-NoProfile", "-NonInteractive", "-Command", EXTRACT_SCRIPT])
        .creation_flags(0x08000000)
        .env("OPENARK_DEPOT_ZIP", zip)
        .env("OPENARK_DEPOT_EXE", exe)
        .status()
        .map_err(|_| "Could not unpack DepotDownloader.".to_string())?;
    if !ok.success() || !exe.is_file() {
        return Err("Could not unpack DepotDownloader.".into());
    }
    let mut f = std::fs::File::open(exe).map_err(|_| "Could not unpack DepotDownloader.".to_string())?;
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic)
        .ok()
        .filter(|_| &magic == b"MZ")
        .ok_or("DepotDownloader unpack failed integrity check.")?;
    Ok(())
}

/// Download the startup files listed in `core.txt` into `root` (nonexistent,
/// inside a fresh private tempdir whose lifetime the caller owns). The
/// DepotDownloader zip, exe, and filelist are staged alongside `root` in
/// `<parent>/depot-tools`; DepotDownloader runs only from there, in a visible
/// console for QR sign-in.
pub(super) fn download(root: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let staging = staging_for(root)?;
    std::fs::create_dir_all(&staging).map_err(|_| "Cannot create Steam staging folder.".to_string())?;

    let meta = fetch(&agent(35), API, MAX_META)?;
    let release: Release = serde_json::from_slice(&meta).map_err(|_| "Could not read DepotDownloader release.")?;
    let asset = select(release)?;

    let bytes = fetch(&agent(180), &asset.browser_download_url, MAX_ZIP)?;
    if bytes.len() as u64 != asset.size
        || bytes.len() as u64 != PINNED_SIZE
        || format!("{:x}", Sha256::digest(&bytes)) != PINNED_SHA256
    {
        return Err("DepotDownloader checksum failed. Nothing was run.".into());
    }
    let zip = staging.join(PINNED_ASSET);
    std::fs::write(&zip, &bytes).map_err(|_| "Could not stage DepotDownloader.".to_string())?;
    let exe = staging.join("DepotDownloader.exe");
    extract_exe(&zip, &exe)?;

    let list = staging.join("core.txt");
    std::fs::write(&list, include_str!("core.txt")).map_err(|_| "Cannot prepare Steam file list.".to_string())?;

    // CREATE_NEW_CONSOLE (0x10): the QR prompt must stay visible to the user.
    let ok = std::process::Command::new(&exe)
        .current_dir(&staging)
        .creation_flags(0x10)
        .args(depot_args(&list, root))
        .status()
        .map_err(|_| "Steam download could not start.".to_string())?;
    if !ok.success() || !Game::Ase.exe_path(root).is_file() {
        return Err("Steam startup download incomplete.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release() -> Release {
        Release {
            tag_name: PINNED_TAG.into(),
            draft: false,
            prerelease: false,
            assets: vec![Asset {
                name: PINNED_ASSET.into(),
                browser_download_url: format!("{ORIGIN}/{PINNED_TAG}/{PINNED_ASSET}"),
                size: PINNED_SIZE,
                digest: None,
            }],
        }
    }

    #[test]
    fn accepts_only_the_exact_pinned_asset() {
        assert!(select(release()).is_ok());
        let mut r = release();
        r.assets[0].digest = Some(format!("sha256:{PINNED_SHA256}"));
        assert!(select(r).is_ok());
        let mut r = release();
        r.assets[0].digest = Some(format!("sha256:{}", PINNED_SHA256.to_uppercase()));
        assert!(select(r).is_ok());

        let mut r = release();
        r.tag_name = "DepotDownloader_9.9.9".into();
        assert!(select(r).is_err());
        let mut r = release();
        r.draft = true;
        assert!(select(r).is_err());
        let mut r = release();
        r.prerelease = true;
        assert!(select(r).is_err());
        let mut r = release();
        r.assets[0].browser_download_url = format!("{ORIGIN}/{PINNED_TAG}/other.zip");
        assert!(select(r).is_err());
        let mut r = release();
        r.assets[0].size = PINNED_SIZE + 1;
        assert!(select(r).is_err());
        let mut r = release();
        r.assets[0].digest = Some(format!("sha256:{}", "0".repeat(64)));
        assert!(select(r).is_err());
        let mut r = release();
        r.assets[0].digest = Some("sha256:not-hex".into());
        assert!(select(r).is_err());
        let mut r = release();
        r.assets.clear();
        assert!(select(r).is_err());
    }

    #[test]
    fn args_use_qr_owner_depot_and_no_credentials() {
        let args = depot_args(Path::new("core.txt"), Path::new("ARK"));
        assert_eq!(
            args,
            [
                "-app",
                "346110",
                "-depot",
                "346111",
                "-os",
                "windows",
                "-osarch",
                "64",
                "-qr",
                "-filelist",
                "core.txt",
                "-dir",
                "ARK",
                "-max-downloads",
                "16",
            ]
        );
        for cred in ["-username", "-password", "-remember-password"] {
            assert!(!args.iter().any(|a| a == cred), "credential arg leaked: {cred}");
        }
    }

    #[test]
    fn staging_requires_nonexistent_root_in_existing_parent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ARK");
        assert_eq!(staging_for(&root).unwrap(), dir.path().join("depot-tools"));
        std::fs::create_dir(&root).unwrap();
        assert!(staging_for(&root).is_err());
        assert!(staging_for(Path::new("ARK")).is_err());
        assert!(staging_for(&dir.path().join("missing").join("ARK")).is_err());
    }
}

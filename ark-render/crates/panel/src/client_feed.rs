//! Keeps the box's client payload feed (`/srv/ark/client/payload-latest.json` + `payloads/v<N>.*`)
//! on the latest public OpenARK release, so every map advertises it (`ARKPAYLOAD_i`, livemods
//! `payload_ver.rs`) and tells clients behind it `payload v<N>`, and old loaders that fetch from
//! this panel (`/api/client/payload/...`, the pre-OpenARK JonsPatch `d3d11.dll`) swap to it live.
//!
//! Why (Stage 93, Dec 14): releases moved to GitHub on Dec 12 and nothing wrote this feed after
//! Dec 9, so it stayed on the legacy v18. Maps wanted v18, a player still on the v18 payload was
//! "current" and never told, and his old loader kept finding v18 as the newest payload.
//!
//! The release is checked every [`EVERY`] and on panel start; it is only ever moved forward
//! (never below a dev payload `vps ship` published), and is published by
//! `gate::release::publish_client_payload_atomic`, which verifies the owner's Ed25519 signature
//! and the DLL's SHA-256 before anything is renamed into place.
use crate::config::Config;
use crate::gate::release::{publish_client_payload_atomic, resolve_signing_pubkey};
use crate::util::read_json_file;
use std::path::Path;
use std::time::Duration;

/// GitHub release the feed follows. The latest tag is resolved ONCE per check and BOTH assets are
/// fetched from that pinned tag (`/releases/download/<tag>/...`), never two separate
/// `releases/latest/download/` curls that could straddle a publish and mix manifest N with DLL N-1.
const RELEASES: &str = "https://github.com/Noisemaker111/OpenARK/releases";
const RELEASE_MANIFEST_ASSET: &str = "ark-payload.manifest.json";
const RELEASE_DLL_ASSET: &str = "ark-payload.dll";
const EVERY: Duration = Duration::from_secs(10 * 60);
/// Transient fetch retries (15 s -> 30 s -> 60 s) before falling back to the [`EVERY`] interval.
const RETRY_DELAYS: [Duration; 3] = [Duration::from_secs(15), Duration::from_secs(30), Duration::from_secs(60)];

/// Extracts the tag (`v0.1.19`) from a redirected release URL (`.../releases/tag/<tag>`).
pub fn tag_from_release_url(url: &str) -> Option<String> {
    let (_, tag) = url.rsplit_once("/tag/")?;
    let tag = tag.trim_end_matches('/');
    (!tag.contains('/')).then(|| tag.to_string()).filter(|t| valid_tag(t))
}

/// A release tag is a single safe path segment (`v0.1.19`): no separators, traversal, or whitespace.
pub fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 64
        && tag != "."
        && tag != ".."
        && tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The pinned-tag download URL for one release asset.
pub fn pinned_asset_url(tag: &str, asset: &str) -> Option<String> {
    valid_tag(tag).then(|| format!("{RELEASES}/download/{tag}/{asset}"))
}

/// What one check did.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The feed already carries `feed` >= the release's `release`.
    Current { feed: u64, release: u64 },
    /// The release was verified and published; the feed moved from `from` to `to`.
    Published { from: u64, to: u64 },
}

/// The version the feed serves now (0 when there is none).
pub fn feed_version(client_dir: &Path) -> u64 {
    read_json_file(&client_dir.join(ark_contracts::paths::GLOBAL_PAYLOAD_NAME))
        .and_then(|v| v["version"].as_u64())
        .unwrap_or(0)
}

/// The release's version from its manifest JSON (verified for real before publishing).
pub fn manifest_version(json: &str) -> Option<u64> {
    serde_json::from_str::<serde_json::Value>(json).ok()?["version"].as_u64().filter(|&v| v > 0)
}

/// Publishes `release_json` + `dll` into `client_dir` when it is newer than the feed.
pub fn apply(client_dir: &Path, release_json: &str, dll: &Path, pubkey: &[u8; 32]) -> Result<Outcome, String> {
    let feed = feed_version(client_dir);
    let release = manifest_version(release_json).ok_or("release manifest has no version")?;
    if release <= feed {
        return Ok(Outcome::Current { feed, release });
    }
    let to = publish_client_payload_atomic(client_dir, dll, None, release_json, pubkey)?;
    Ok(Outcome::Published { from: feed, to })
}

async fn curl(url: &str, out: Option<&Path>) -> Result<Vec<u8>, String> {
    let mut cmd = tokio::process::Command::new("curl");
    cmd.args(["-sSfL", "-m", "120", "-H", "Cache-Control: no-cache", url]);
    if let Some(p) = out {
        cmd.arg("-o").arg(p);
    }
    let o = cmd.output().await.map_err(|e| format!("spawn curl: {e}"))?;
    if !o.status.success() {
        return Err(format!("{url}: {}", String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(o.stdout)
}

/// One fetch with transient retries: after attempt 1..n it waits [`RETRY_DELAYS`] (15 s, 30 s, 60 s).
async fn curl_retry(url: &str, out: Option<&Path>) -> Result<Vec<u8>, String> {
    let mut delay = RETRY_DELAYS.iter();
    loop {
        match curl(url, out).await {
            Ok(v) => return Ok(v),
            Err(e) => match delay.next() {
                Some(d) => {
                    eprintln!("client feed: fetch {url} failed ({e}); retrying in {}s", d.as_secs());
                    tokio::time::sleep(*d).await;
                }
                None => return Err(e),
            },
        }
    }
}

/// Resolves the current latest release tag ONCE, from the redirect of `releases/latest`
/// (transient failures retry with [`RETRY_DELAYS`] before the interval fallback).
async fn resolve_latest_tag() -> Result<String, String> {
    let mut delay = RETRY_DELAYS.iter();
    loop {
        match resolve_latest_tag_once().await {
            Ok(t) => return Ok(t),
            Err(e) => match delay.next() {
                Some(d) => {
                    eprintln!("client feed: resolving latest release failed ({e}); retrying in {}s", d.as_secs());
                    tokio::time::sleep(*d).await;
                }
                None => return Err(e),
            },
        }
    }
}

async fn resolve_latest_tag_once() -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("curl");
    cmd.args(["-sSfL", "-m", "30", "-o", if cfg!(windows) { "NUL" } else { "/dev/null" }, "-w", "%{url_effective}", &format!("{RELEASES}/latest")]);
    let o = cmd.output().await.map_err(|e| format!("spawn curl: {e}"))?;
    if !o.status.success() {
        return Err(format!("resolving latest release: {}", String::from_utf8_lossy(&o.stderr).trim()));
    }
    let effective = String::from_utf8_lossy(&o.stdout);
    tag_from_release_url(effective.trim()).ok_or_else(|| format!("no release tag in redirect {effective}"))
}

/// One check: resolve the latest tag once, fetch that tag's manifest; when it is newer than the
/// feed, fetch that SAME tag's DLL and publish both (signature and hash verified first).
pub async fn sync_once(c: &Config) -> Result<Outcome, String> {
    let client_dir = c.ark_dir.join("client");
    let tag = resolve_latest_tag().await?;
    let manifest_url = pinned_asset_url(&tag, RELEASE_MANIFEST_ASSET).ok_or_else(|| format!("invalid release tag {tag}"))?;
    let json = String::from_utf8(curl_retry(&manifest_url, None).await?).map_err(|_| "release manifest is not UTF-8")?;
    let release = manifest_version(&json).ok_or("release manifest has no version")?;
    let feed = feed_version(&client_dir);
    if release <= feed {
        return Ok(Outcome::Current { feed, release });
    }
    let dll_url = pinned_asset_url(&tag, RELEASE_DLL_ASSET).ok_or_else(|| format!("invalid release tag {tag}"))?;
    let tmp = std::env::temp_dir().join(format!("ark-client-feed-v{release}-{}.dll", std::process::id()));
    let r = match curl_retry(&dll_url, Some(&tmp)).await {
        Ok(_) => apply(&client_dir, &json, &tmp, &resolve_signing_pubkey(c)?),
        Err(e) => Err(e),
    };
    let _ = std::fs::remove_file(&tmp);
    r
}

/// Checks on panel start and every [`EVERY`] after.
pub fn spawn(cfg: Config) {
    tokio::spawn(async move {
        loop {
            match sync_once(&cfg).await {
                Ok(Outcome::Published { from, to }) => println!("client feed: published release payload v{to} (was v{from})"),
                Ok(Outcome::Current { .. }) => {}
                Err(e) => eprintln!("client feed: release check failed: {e}"),
            }
            tokio::time::sleep(EVERY).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::release::SigningChallenge;
    use ed25519_dalek::{Signer, SigningKey};

    fn signed(version: u64, dll: &[u8], key: &SigningKey) -> String {
        let sha = ark_contracts::sha256::sha256_bytes(dll);
        let ch = SigningChallenge::new(version, &sha, dll.len() as u64, 1, 1, 100, "t").unwrap();
        ch.to_signed_manifest_json(&ark_contracts::sha256::hex_lower(&key.sign(ch.canonical.as_bytes()).to_bytes()))
    }

    #[test]
    fn latest_tag_resolves_once_and_both_assets_pin_to_it() {
        let tag = tag_from_release_url("https://github.com/Noisemaker111/OpenARK/releases/tag/v0.1.19").unwrap();
        assert_eq!(tag, "v0.1.19");
        let manifest = pinned_asset_url(&tag, RELEASE_MANIFEST_ASSET).unwrap();
        let dll = pinned_asset_url(&tag, RELEASE_DLL_ASSET).unwrap();
        assert_eq!(manifest, "https://github.com/Noisemaker111/OpenARK/releases/download/v0.1.19/ark-payload.manifest.json");
        assert_eq!(dll, "https://github.com/Noisemaker111/OpenARK/releases/download/v0.1.19/ark-payload.dll");
        // Both fetches share the one pinned tag: no `releases/latest/download/` race between them.
        assert!(manifest.contains("/download/v0.1.19/") && dll.contains("/download/v0.1.19/"));
        assert!(!manifest.contains("latest/download") && !dll.contains("latest/download"));
        assert_eq!(RETRY_DELAYS.map(|d| d.as_secs()), [15, 30, 60]);
    }

    #[test]
    fn tag_parsing_rejects_non_tag_urls_and_unsafe_tags() {
        assert_eq!(tag_from_release_url("https://github.com/Noisemaker111/OpenARK/releases/latest"), None);
        assert_eq!(tag_from_release_url("https://github.com/Noisemaker111/OpenARK/releases/tag/v0.1.19/"), Some("v0.1.19".to_string()));
        assert_eq!(tag_from_release_url("https://github.com/Noisemaker111/OpenARK/releases/tag/v0.1.19/extra"), None);
        assert!(!valid_tag(""));
        assert!(!valid_tag("../evil"));
        assert!(!valid_tag("a/b"));
        assert!(!valid_tag("a b"));
        assert_eq!(pinned_asset_url("../evil", RELEASE_DLL_ASSET), None);
        assert_eq!(pinned_asset_url("", RELEASE_DLL_ASSET), None);
    }

    /// Dec 14: the feed said v18 while GitHub's latest was v0.1.14 (1014).
    #[test]
    fn a_newer_signed_release_replaces_the_frozen_feed_and_never_moves_it_back() {
        let dir = std::env::temp_dir().join(format!("client-feed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let pubkey = key.verifying_key().to_bytes();
        std::fs::write(dir.join("payload-latest.json"), signed(18, b"v18 bytes", &key)).unwrap();
        assert_eq!(feed_version(&dir), 18);

        let dll = dir.join("dl.dll");
        std::fs::write(&dll, b"release bytes").unwrap();
        let rel = signed(1014, b"release bytes", &key);
        assert_eq!(apply(&dir, &rel, &dll, &pubkey), Ok(Outcome::Published { from: 18, to: 1014 }));
        assert_eq!(feed_version(&dir), 1014);
        assert_eq!(std::fs::read(dir.join("payloads/v1014.dll")).unwrap(), b"release bytes");
        assert!(dir.join("payloads/v1014.json").is_file() && dir.join("payloads/v1014.dll.gz").is_file());
        assert_eq!(apply(&dir, &rel, &dll, &pubkey), Ok(Outcome::Current { feed: 1014, release: 1014 }));

        // An older release, a forged one, or bytes that are not the signed ones never land.
        let old = signed(1013, b"release bytes", &key);
        assert_eq!(apply(&dir, &old, &dll, &pubkey), Ok(Outcome::Current { feed: 1014, release: 1013 }));
        let forged = signed(1015, b"release bytes", &SigningKey::from_bytes(&[9u8; 32]));
        assert!(apply(&dir, &forged, &dll, &pubkey).is_err());
        let other_bytes = signed(1015, b"other bytes", &key);
        assert!(apply(&dir, &other_bytes, &dll, &pubkey).is_err());
        assert_eq!(feed_version(&dir), 1014);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

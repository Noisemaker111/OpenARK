//! Release discovery across GitHub Releases and the site `version.json`.
//! Exe updates: only stable, newer, checksum-pinned Windows assets qualify; drafts,
//! prereleases, and commit snapshots never qualify. Payload-only updates (signed
//! `payload-vX.Y.Z` prereleases, no new exe) come from the same release list via
//! `payload_release::select_payload`.

use semver::Version;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const VERSION: &str = env!("OPENARK_APP_VERSION");

/// Human-facing label for the raw Git-backed version: previews collapse to
/// `Preview`, dev builds (build metadata after `+`) show their base tag.
pub fn display_version(raw: &str) -> String {
    if raw == "v0.0.0-preview" || raw.starts_with("v0.0.0-dev") {
        "Preview".to_string()
    } else if let Some((base, _)) = raw.split_once('+') {
        format!("{base} (dev)")
    } else {
        raw.to_string()
    }
}

#[cfg(windows)]
const API: &str = "https://api.github.com/repos/Noisemaker111/OpenARK/releases?per_page=30";
const ORIGIN: &str = "https://github.com/Noisemaker111/OpenARK/releases/download";
const SITE_ORIGIN: &str = "https://openark.noisemakerjon.com";
#[cfg(windows)]
const SITE_VERSION_JSON: &str = "https://openark.noisemakerjon.com/version.json";
const MAX: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseCandidate {
    pub tag: String,
    /// Exe: the OpenARK.exe asset. Payload-only: the signed payload DLL.
    pub url: String,
    pub size: u64,
    pub sha256: String,
    /// Set for a payload-only release (installs without a new exe or a game restart).
    pub payload: Option<crate::payload_release::PayloadRelease>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Release {
    pub tag_name: String,
    pub draft: bool,
    pub prerelease: bool,
    #[serde(default)]
    pub body: Option<String>,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
    pub digest: Option<String>,
}

#[derive(Deserialize)]
struct SiteVersion {
    tag: String,
    asset: String,
    sha256: String,
    size: u64,
}

pub fn parse_version(s: &str) -> Result<Version, String> {
    Version::parse(s.strip_prefix('v').unwrap_or(s)).map_err(|_| "Invalid release tag".to_string())
}

fn validated_sha256(raw: &str) -> Result<String, String> {
    if raw.len() != 64 || !raw.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid release checksum".into());
    }
    Ok(raw.to_ascii_lowercase())
}

fn select_github(release: Release, current: &str) -> Result<Option<ReleaseCandidate>, String> {
    let next = parse_version(&release.tag_name)?;
    if release.draft
        || release.prerelease
        || !next.pre.is_empty()
        || !next.build.is_empty()
        || next <= parse_version(current)?
    {
        return Ok(None);
    }
    let tag = format!("v{next}");
    let versioned_name = format!("OpenARK-{tag}.exe");
    let preferred = [
        (
            versioned_name.as_str(),
            format!("{ORIGIN}/{tag}/{versioned_name}"),
        ),
        ("OpenARK.exe", format!("{ORIGIN}/{tag}/OpenARK.exe")),
    ];
    for (name, url) in &preferred {
        if let Some(asset) = release
            .assets
            .iter()
            .find(|a| a.name == *name && a.browser_download_url == *url && (1..=MAX).contains(&a.size))
        {
            let hash = asset
                .digest
                .as_deref()
                .and_then(|s| s.strip_prefix("sha256:"))
                .ok_or("GitHub did not provide a checksum")?;
            let sha256 = validated_sha256(hash)?;
            return Ok(Some(ReleaseCandidate {
                tag: tag.clone(),
                url: url.clone(),
                size: asset.size,
                sha256,
                payload: None,
            }));
        }
    }
    Err("No verified Windows asset".into())
}

pub fn select_site(raw: &[u8], current: &str) -> Result<Option<ReleaseCandidate>, String> {
    let parsed: SiteVersion =
        serde_json::from_slice(raw).map_err(|_| "Could not read release metadata.".to_string())?;
    let next = parse_version(&parsed.tag)?;
    if parsed.tag != format!("v{next}") || !next.pre.is_empty() || !next.build.is_empty() {
        return Err("Invalid release tag".into());
    }
    if next <= parse_version(current)? {
        return Ok(None);
    }
    let tag = parsed.tag.clone();
    if parsed.asset != format!("OpenARK-{tag}.exe") && parsed.asset != "OpenARK.exe" {
        return Err("No verified Windows asset".into());
    }
    if !(1..=MAX).contains(&parsed.size) {
        return Err("No verified Windows asset".into());
    }
    let sha256 = validated_sha256(&parsed.sha256)?;
    Ok(Some(ReleaseCandidate {
        tag: tag.clone(),
        url: format!("{SITE_ORIGIN}/{}", parsed.asset),
        size: parsed.size,
        sha256,
        payload: None,
    }))
}

/// True when the running build is at least the tag that was just installed.
/// False means the downloaded exe reports an older version than its release
/// tag, so auto-update would reinstall it on every restart.
pub fn update_took_effect(installed_tag: &str, current: &str) -> bool {
    match (parse_version(installed_tag), parse_version(current)) {
        (Ok(installed), Ok(running)) => running >= installed,
        _ => false,
    }
}

pub fn pick_newest(candidates: Vec<ReleaseCandidate>) -> Option<ReleaseCandidate> {
    let mut best: Option<(Version, ReleaseCandidate)> = None;
    for candidate in candidates {
        let Ok(version) = parse_version(&candidate.tag) else {
            continue;
        };
        match &best {
            Some((best_version, _)) if *best_version >= version => {}
            _ => best = Some((version, candidate)),
        }
    }
    best.map(|(_, candidate)| candidate)
}

/// Durable update-feed state (`%LOCALAPPDATA%\OpenARK\update-state.json`): the GitHub ETag +
/// last release list (so a 304 after a restart never yields an empty list), the blocked-update
/// tag (so a mislabeled exe is not retried every session), and the last-known-good payload/tag
/// (so an offline preflight still knows its freshness target).
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct UpdateState {
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub blocked_update_tag: Option<String>,
    #[serde(default)]
    pub last_known_payload: Option<u64>,
    #[serde(default)]
    pub last_known_tag: Option<String>,
    #[serde(default)]
    pub releases: Vec<Release>,
}

/// `OPENARK_UPDATE_STATE_FILE` overrides (tests); otherwise
/// `%LOCALAPPDATA%\OpenARK\update-state.json`; `None` when neither is available.
pub fn update_state_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("OPENARK_UPDATE_STATE_FILE").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OpenARK").join("update-state.json"))
}

pub fn load_update_state_at(path: &Path) -> UpdateState {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save_update_state_at(path: &Path, state: &UpdateState) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(state).map_err(|e| format!("update-state serialize: {e}"))?;
    crate::patcher::write_atomic(path, &bytes)
}

pub fn load_update_state() -> UpdateState {
    update_state_path().map(|p| load_update_state_at(&p)).unwrap_or_default()
}

pub fn save_update_state(state: &UpdateState) {
    if let Some(path) = update_state_path() {
        let _ = save_update_state_at(&path, state);
    }
}

/// The tag a previous self-update was refused for (persisted across restarts).
pub fn blocked_update_tag() -> Option<String> {
    load_update_state().blocked_update_tag
}

pub fn persist_blocked_update_tag(tag: &str) {
    let mut state = load_update_state();
    state.blocked_update_tag = Some(tag.to_string());
    save_update_state(&state);
    crate::app_crash::note(format!("update blocked for tag {tag}; persisted to update-state.json"));
}

/// Last payload code seen known-good from the release feeds (offline freshness target).
pub fn last_known_payload() -> Option<u64> {
    load_update_state().last_known_payload
}

fn persist_last_known(candidate: &ReleaseCandidate) {
    let mut state = load_update_state();
    state.last_known_tag = Some(candidate.tag.clone());
    if let Some(p) = candidate.payload.as_ref() {
        state.last_known_payload = Some(state.last_known_payload.unwrap_or(0).max(p.code));
    }
    save_update_state(&state);
}

/// True when a `--version` (or similar) output names a version at least `tag`:
/// the probe that refuses a mislabeled download before `self_replace`.
pub fn version_matches_tag(output: &str, tag: &str) -> bool {
    output.split_whitespace().any(|tok| {
        let tok = tok.trim_matches(|c: char| c == ',' || c == ';' || c == '(' || c == ')');
        parse_version(tok).is_ok() && update_took_effect(tag, tok)
    })
}

#[cfg(windows)]
fn update_agent(timeout_secs: u64) -> ureq::Agent {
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

#[cfg(windows)]
#[derive(Default)]
struct GithubEtagCache {
    etag: Option<String>,
    releases: Vec<Release>,
}

#[cfg(windows)]
static GITHUB_ETAG_CACHE: std::sync::Mutex<Option<GithubEtagCache>> = std::sync::Mutex::new(None);

#[cfg(windows)]
fn fetch_github_cached(agent: &ureq::Agent) -> Result<Vec<Release>, String> {
    // Seed the in-memory cache from disk first (ETag + releases persist across restarts in
    // update-state.json), so a 304 never resolves to an empty list after a restart.
    {
        let mut seed = false;
        if let Ok(mut guard) = GITHUB_ETAG_CACHE.lock() {
            if guard.is_none() {
                let disk = load_update_state();
                if disk.etag.is_some() || !disk.releases.is_empty() {
                    *guard = Some(GithubEtagCache { etag: disk.etag, releases: disk.releases });
                    seed = true;
                }
            }
        }
        let _ = seed;
    }
    let mut cached_etag = GITHUB_ETAG_CACHE
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|c| c.etag.clone()));
    let mut resp = loop {
        let mut req = agent
            .get(API)
            .header("User-Agent", "OpenARK-launcher")
            .header("Accept", "application/vnd.github+json");
        if let Some(ref etag) = cached_etag {
            req = req.header("If-None-Match", etag);
        }
        let resp = req.call().map_err(|e| match e {
            ureq::Error::StatusCode(404) => "No published release available.".to_string(),
            _ => "Update check unavailable.".to_string(),
        })?;
        if resp.status() == 304 {
            let cached = GITHUB_ETAG_CACHE
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|c| c.releases.clone()))
                .unwrap_or_default();
            if !cached.is_empty() {
                return Ok(cached);
            }
            if cached_etag.is_none() {
                return Ok(cached);
            }
            // 304 but nothing cached (disk state lost): drop the ETag and refetch once,
            // instead of returning the old empty-list bug.
            crate::app_crash::note("warning: GitHub 304 with empty cache; refetching release list without ETag");
            cached_etag = None;
            continue;
        }
        break resp;
    };
    let next_etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let data = resp
        .body_mut()
        .with_config()
        .limit(2 * 1024 * 1024)
        .read_to_vec()
        .map_err(|_| "Incomplete release download.".to_string())?;
    let releases: Vec<Release> =
        serde_json::from_slice(&data).map_err(|_| "Could not read release metadata.".to_string())?;
    if let Ok(mut guard) = GITHUB_ETAG_CACHE.lock() {
        *guard = Some(GithubEtagCache {
            etag: next_etag.clone(),
            releases: releases.clone(),
        });
    }
    // Persist ETag + release list (keeping blocked/last-known fields) across restarts.
    {
        let mut state = load_update_state();
        state.etag = next_etag;
        state.releases = releases.clone();
        save_update_state(&state);
    }
    Ok(releases)
}

/// Every candidate in one GitHub release list: newer stable exe releases first, then the
/// newest payload-only release above `payload_floor` (so an exe of the same tag wins a tie).
pub fn candidates_from_list(releases: &[Release], current: &str, payload_floor: u64) -> Vec<ReleaseCandidate> {
    let mut out: Vec<ReleaseCandidate> = Vec::new();
    for r in releases.iter().filter(|r| r.tag_name.starts_with('v') && !r.prerelease) {
        match select_github(r.clone(), current) {
            Ok(Some(c)) => out.push(c),
            Ok(None) => {}
            Err(e) => {
                // Never silently drop a (possibly newest) malformed entry: log it loudly.
                let msg = format!("warning: dropping malformed release entry {}: {e}", r.tag_name);
                crate::app_crash::note(msg.clone());
                eprintln!("{msg}");
            }
        }
    }
    out.extend(crate::payload_release::select_payload(releases, payload_floor, current));
    out
}

/// HTTPS download with a size cap (release assets; redirects to GitHub's CDN are followed).
#[cfg(windows)]
pub(crate) fn download(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    fetch(&update_agent(60), url, limit)
}

#[cfg(windows)]
fn fetch(agent: &ureq::Agent, url: &str, limit: u64) -> Result<Vec<u8>, String> {
    agent
        .get(url)
        .header("User-Agent", "OpenARK-launcher")
        .header("Cache-Control", "no-cache")
        .call()
        .map_err(|e| match e {
            ureq::Error::StatusCode(404) => "No published release available.".to_string(),
            _ => "Update check unavailable.".to_string(),
        })?
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|_| "Incomplete release download.".to_string())
}

/// Newest update for this exe: an exe release (GitHub or site) or a payload-only release
/// whose code is above `payload_floor` (`payload_release::installed_floor`).
#[cfg(windows)]
pub fn check_available(payload_floor: u64) -> Result<Option<ReleaseCandidate>, String> {
    check_available_within(payload_floor, 15)
}

/// [`check_available`] with a bounded network timeout (preflight uses 3 s so a launch never
/// hangs on a dead feed; the persisted last-known-good state covers the offline case).
#[cfg(windows)]
pub fn check_available_within(payload_floor: u64, timeout_secs: u64) -> Result<Option<ReleaseCandidate>, String> {
    let agent = update_agent(timeout_secs);
    let github = fetch_github_cached(&agent).map(|list| candidates_from_list(&list, VERSION, payload_floor));
    let site = (|| {
        let data = fetch(&agent, SITE_VERSION_JSON, 1024 * 1024)?;
        select_site(&data, VERSION)
    })();
    let picked = match (github, site) {
        // Site first: on a tie the exe candidate wins over a payload of the same tag.
        (Ok(g), Ok(s)) => pick_newest(s.into_iter().chain(g).collect()),
        (Ok(g), Err(e)) => {
            let msg = format!("warning: site version.json unusable ({e}); using GitHub releases");
            crate::app_crash::note(msg.clone());
            eprintln!("{msg}");
            pick_newest(g)
        }
        (Err(e), Ok(s)) => {
            let msg = format!("warning: GitHub release list unusable ({e}); using site version.json");
            crate::app_crash::note(msg.clone());
            eprintln!("{msg}");
            s
        }
        (Err(e), _) => return Err(e),
    };
    if let Some(c) = picked.as_ref() {
        persist_last_known(c);
    }
    Ok(picked)
}

/// Run the downloaded temp exe with `--version` (5 s bound) and require it to report at
/// least the candidate tag — a mislabeled binary is refused before `self_replace`.
#[cfg(windows)]
fn probe_exe_version(exe: &Path, tag: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(exe)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("downloaded exe would not run for its --version probe: {e}"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("downloaded exe --version probe timed out (expected {tag}); refused"));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return Err(format!("downloaded exe --version probe failed: {e}")),
        }
    }
    let out = child.wait_with_output().map_err(|e| format!("downloaded exe --version probe failed: {e}"))?;
    let text = format!("{} {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if version_matches_tag(&text, tag) {
        Ok(())
    } else {
        Err(format!(
            "downloaded exe reports '{}', expected {tag}; refused as mislabeled",
            text.trim().chars().take(120).collect::<String>()
        ))
    }
}

#[cfg(windows)]
pub fn install_update(candidate: &ReleaseCandidate) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    if candidate.payload.is_some() {
        return Err("Payload releases install through payload_release::install".into());
    }
    let agent = update_agent(60);
    let bytes = fetch(&agent, &candidate.url, MAX)?;
    if bytes.len() as u64 != candidate.size
        || !bytes.starts_with(b"MZ")
        || format!("{:x}", Sha256::digest(&bytes)) != candidate.sha256
    {
        return Err("Update checksum failed. Kept your current version.".into());
    }
    let folder = tempfile::tempdir().map_err(|_| "Temporary folder unavailable".to_string())?;
    let exe = folder.path().join("OpenARK.exe");
    std::fs::write(&exe, bytes).map_err(|_| "Could not stage release".to_string())?;
    // Probe before replacing ourselves: refuse a mislabeled binary (and remember the tag
    // as blocked across restarts so we do not retry it every session).
    if let Err(e) = probe_exe_version(&exe, &candidate.tag) {
        persist_blocked_update_tag(&candidate.tag);
        return Err(format!("{e}. Kept your current version."));
    }
    self_replace::self_replace(&exe)
        .map_err(|_| "Unable to update. Your launcher may be read-only.".to_string())?;
    Ok(candidate.tag.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str, url: &str) -> Asset {
        Asset {
            name: name.into(),
            browser_download_url: url.into(),
            size: 6_000_000,
            digest: Some(format!("sha256:{}", "1".repeat(64))),
        }
    }

    fn release_for(tag: &str, asset_name: &str) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease: false,
            body: None,
            assets: vec![asset(asset_name, &format!("{ORIGIN}/{tag}/{asset_name}"))],
        }
    }

    fn site_json(tag: &str, asset_name: &str, sha256: &str, size: u64) -> Vec<u8> {
        format!(
            "{{\"tag\":\"{tag}\",\"asset\":\"{asset_name}\",\"sha256\":\"{sha256}\",\"size\":{size}}}"
        )
        .into_bytes()
    }

    #[test]
    fn github_accepts_newer_stable_versioned_and_plain_assets() {
        let versioned = select_github(release_for("v1.10.0", "OpenARK-v1.10.0.exe"), "v1.9.0")
            .unwrap()
            .unwrap();
        assert_eq!(versioned.tag, "v1.10.0");
        assert_eq!(versioned.url, format!("{ORIGIN}/v1.10.0/OpenARK-v1.10.0.exe"));
        assert_eq!(versioned.sha256, "1".repeat(64));

        let plain = select_github(release_for("v1.10.0", "OpenARK.exe"), "v1.9.0")
            .unwrap()
            .unwrap();
        assert_eq!(plain.url, format!("{ORIGIN}/v1.10.0/OpenARK.exe"));
    }

    #[test]
    fn github_prefers_versioned_asset_when_both_present() {
        let mut release = release_for("v2.0.0", "OpenARK.exe");
        release.assets.push(asset(
            "OpenARK-v2.0.0.exe",
            &format!("{ORIGIN}/v2.0.0/OpenARK-v2.0.0.exe"),
        ));
        let candidate = select_github(release, "v1.0.0").unwrap().unwrap();
        assert_eq!(candidate.url, format!("{ORIGIN}/v2.0.0/OpenARK-v2.0.0.exe"));
    }

    #[test]
    fn github_rejects_draft_prerelease_build_and_not_newer() {
        for tag in ["v1.0.0", "v1.1.0", "v2.0.0-rc.1", "v2.0.0+build"] {
            assert!(select_github(release_for(tag, "OpenARK.exe"), "v1.1.0")
                .unwrap()
                .is_none());
        }
        let mut draft = release_for("v2.0.0", "OpenARK.exe");
        draft.draft = true;
        assert!(select_github(draft, "v1.1.0").unwrap().is_none());
        let mut pre = release_for("v2.0.0", "OpenARK.exe");
        pre.prerelease = true;
        assert!(select_github(pre, "v1.1.0").unwrap().is_none());
    }

    #[test]
    fn github_rejects_bad_url_hash_and_size() {
        let mut r = release_for("v2.0.0", "OpenARK.exe");
        r.assets[0].browser_download_url = "https://example.com/anything".into();
        assert!(select_github(r, "v1.0.0").is_err());

        let mut r = release_for("v2.0.0", "OpenARK.exe");
        r.assets[0].digest = None;
        assert!(select_github(r, "v1.0.0").is_err());

        let mut r = release_for("v2.0.0", "OpenARK.exe");
        r.assets[0].digest = Some("sha256:not-hex".into());
        assert!(select_github(r, "v1.0.0").is_err());

        let mut r = release_for("v2.0.0", "OpenARK.exe");
        r.assets[0].digest = Some(format!("md5:{}", "1".repeat(64)));
        assert!(select_github(r, "v1.0.0").is_err());

        let mut r = release_for("v2.0.0", "OpenARK.exe");
        r.assets[0].size = 0;
        assert!(select_github(r, "v1.0.0").is_err());
    }

    #[test]
    fn site_accepts_versioned_and_plain_assets_with_pinned_url() {
        let sha = "A".repeat(64);
        let versioned = select_site(
            &site_json("v1.10.0", "OpenARK-v1.10.0.exe", &sha, 6_000_000),
            "v1.9.0",
        )
        .unwrap()
        .unwrap();
        assert_eq!(versioned.tag, "v1.10.0");
        assert_eq!(versioned.url, "https://openark.noisemakerjon.com/OpenARK-v1.10.0.exe");
        assert_eq!(versioned.sha256, "a".repeat(64));

        let plain = select_site(&site_json("v1.10.0", "OpenARK.exe", &sha, 6_000_000), "v1.9.0")
            .unwrap()
            .unwrap();
        assert_eq!(plain.url, "https://openark.noisemakerjon.com/OpenARK.exe");
    }

    #[test]
    fn site_rejects_not_newer_prerelease_noncanonical_and_bad_fields() {
        let sha = "1".repeat(64);
        assert!(select_site(&site_json("v1.1.0", "OpenARK.exe", &sha, 6_000_000), "v1.1.0")
            .unwrap()
            .is_none());
        assert!(select_site(&site_json("v2.0.0-rc.1", "OpenARK.exe", &sha, 6_000_000), "v1.0.0").is_err());
        assert!(select_site(&site_json("1.10.0", "OpenARK.exe", &sha, 6_000_000), "v1.0.0").is_err());
        assert!(select_site(&site_json("v1.10.0", "evil.exe", &sha, 6_000_000), "v1.0.0").is_err());
        assert!(select_site(&site_json("v1.10.0", "OpenARK.exe", "xyz", 6_000_000), "v1.0.0").is_err());
        assert!(select_site(&site_json("v1.10.0", "OpenARK.exe", &sha, 0), "v1.0.0").is_err());
        assert!(select_site(b"not json", "v1.0.0").is_err());
    }

    #[test]
    fn display_version_collapses_preview_and_marks_dev_builds() {
        assert_eq!(display_version("v0.0.0-preview"), "Preview");
        assert_eq!(display_version("v0.0.0-dev+g1234abc"), "Preview");
        assert_eq!(display_version("v0.0.0-dev"), "Preview");
        assert_eq!(display_version("v0.1.0+dev.4.g1234abc"), "v0.1.0 (dev)");
        assert_eq!(display_version("v0.1.0+dev.g1234abc"), "v0.1.0 (dev)");
        assert_eq!(display_version("v0.1.0"), "v0.1.0");
        assert_eq!(display_version("v1.10.0"), "v1.10.0");
    }

    #[test]
    fn dev_current_does_not_prompt_for_its_own_tag_but_does_for_newer() {
        let current = "v0.1.0+dev.4.g1234abc";
        // Build metadata is ignored by semver precedence, so the base tag is
        // not newer than the dev build derived from it.
        assert!(select_github(release_for("v0.1.0", "OpenARK.exe"), current)
            .unwrap()
            .is_none());
        let newer = select_github(release_for("v0.1.1", "OpenARK.exe"), current)
            .unwrap()
            .unwrap();
        assert_eq!(newer.tag, "v0.1.1");

        let sha = "1".repeat(64);
        assert!(
            select_site(&site_json("v0.1.0", "OpenARK.exe", &sha, 6_000_000), current)
                .unwrap()
                .is_none()
        );
        let newer = select_site(&site_json("v0.1.1", "OpenARK.exe", &sha, 6_000_000), current)
            .unwrap()
            .unwrap();
        assert_eq!(newer.tag, "v0.1.1");
    }

    #[test]
    fn preview_current_prompts_for_first_stable_release() {
        let current = "v0.0.0-dev+g1234abc";
        let github = select_github(release_for("v0.1.0", "OpenARK.exe"), current)
            .unwrap()
            .unwrap();
        assert_eq!(github.tag, "v0.1.0");

        let sha = "1".repeat(64);
        let site = select_site(&site_json("v0.1.0", "OpenARK.exe", &sha, 6_000_000), current)
            .unwrap()
            .unwrap();
        assert_eq!(site.tag, "v0.1.0");
    }

    #[test]
    fn update_took_effect_catches_mislabeled_release_exe() {
        assert!(update_took_effect("v0.2.0", "v0.2.0"));
        assert!(update_took_effect("v0.2.0", "v0.3.0"));
        // Release asset built without OPENARK_RELEASE_TAG: would loop forever.
        assert!(!update_took_effect("v0.2.0", "v0.0.0-dev+g1234abc"));
        assert!(!update_took_effect("v0.2.0", "v0.1.0+dev.3.g1234abc"));
        assert!(!update_took_effect("garbage", "v0.2.0"));
    }

    #[test]
    fn update_state_persists_etag_blocked_tag_and_last_known_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("OpenARK").join("update-state.json");
        let state = UpdateState {
            etag: Some("W/\"abc123\"".into()),
            blocked_update_tag: Some("v9.9.9".into()),
            last_known_payload: Some(1017),
            last_known_tag: Some("v0.1.17".into()),
            releases: vec![release_for("v1.10.0", "OpenARK.exe")],
        };
        save_update_state_at(&path, &state).unwrap();
        // A fresh load (next process start) sees every field — not an empty 304 list.
        let loaded = load_update_state_at(&path);
        assert_eq!(loaded.etag.as_deref(), Some("W/\"abc123\""));
        assert_eq!(loaded.blocked_update_tag.as_deref(), Some("v9.9.9"));
        assert_eq!(loaded.last_known_payload, Some(1017));
        assert_eq!(loaded.last_known_tag.as_deref(), Some("v0.1.17"));
        assert_eq!(loaded.releases.len(), 1);
        assert_eq!(loaded.releases[0].tag_name, "v1.10.0");
        // Missing/corrupt file loads as default, never panics.
        assert_eq!(load_update_state_at(&dir.path().join("nope.json")).etag, None);
    }

    #[test]
    fn version_probe_matching_refuses_mislabeled_exes() {
        assert!(version_matches_tag("ark-patcher v1.2.0\n", "v1.2.0"));
        assert!(version_matches_tag("ark-patcher 1.2.0", "v1.2.0"));
        assert!(version_matches_tag("ark-patcher v1.3.0", "v1.2.0"));
        assert!(!version_matches_tag("ark-patcher v0.1.0", "v1.2.0"), "older than tag: mislabeled");
        assert!(!version_matches_tag("ark-patcher v0.0.0-dev+g1234abc", "v1.2.0"));
        assert!(!version_matches_tag("not a version at all", "v1.2.0"));
        assert!(!version_matches_tag("", "v1.2.0"));
    }

    #[test]
    fn malformed_newest_release_is_dropped_but_older_valid_one_still_offers() {
        // Newest (v2.0.0) has a bad digest; the older valid v1.10.0 must still be offered
        // (and the drop is logged in candidates_from_list, not silent).
        let mut bad = release_for("v2.0.0", "OpenARK.exe");
        bad.assets[0].digest = Some("sha256:not-hex".into());
        let good = release_for("v1.10.0", "OpenARK.exe");
        let picked = pick_newest(candidates_from_list(&[bad, good], "v1.9.0", 0)).unwrap();
        assert_eq!(picked.tag, "v1.10.0");
    }

    #[test]
    fn pick_newest_selects_higher_version_from_either_channel() {
        let older = ReleaseCandidate {
            tag: "v1.2.0".into(),
            url: "https://openark.noisemakerjon.com/OpenARK.exe".into(),
            size: 10,
            sha256: "1".repeat(64),
            payload: None,
        };
        let newer = ReleaseCandidate {
            tag: "v1.10.0".into(),
            url: format!("{ORIGIN}/v1.10.0/OpenARK.exe"),
            size: 10,
            sha256: "2".repeat(64),
            payload: None,
        };
        assert_eq!(pick_newest(vec![older.clone(), newer.clone()]), Some(newer.clone()));
        assert_eq!(pick_newest(vec![newer, older]), Some({
            ReleaseCandidate {
                tag: "v1.10.0".into(),
                url: format!("{ORIGIN}/v1.10.0/OpenARK.exe"),
                size: 10,
                sha256: "2".repeat(64),
                payload: None,
            }
        }));
        assert_eq!(pick_newest(Vec::new()), None);
    }
}

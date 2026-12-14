//! Which published payload a running game should move to (Stage 94). Pure: GitHub's release
//! list in, one pinned pick out.
//!
//! Every client release leaves a `payload-vX.Y.Z` prerelease (`tools/app-release.ts`) with three
//! plain assets: `payload-v<code>.dll`, `payload-v<code>.manifest.json` and `ark_symbols.bin`,
//! each with GitHub's `sha256:` digest. A pick needs all three digests (the symbol table is not
//! covered by the payload signature, so it is pinned the way the app's Update pins it,
//! `installer/src/payload_release.rs`) and must be published for players: a payload-only release
//! (`channel: payload-only` in its notes) or the bundle of an app release `vX.Y.Z` that is out
//! (not draft, not prerelease). A bundle whose app release never published is skipped.
use serde::Deserialize;

pub const ORIGIN: &str = "https://github.com/Noisemaker111/OpenARK/releases/download";
/// GitHub API path of the newest releases (newest first; 20 covers weeks of releases).
pub const LIST_PATH: &str = "/repos/Noisemaker111/OpenARK/releases?per_page=20";
pub const CHANNEL_LINE: &str = "channel: payload-only";
pub const MAX_DLL: u64 = 64 * 1024 * 1024;
pub const MAX_MANIFEST: u64 = 64 * 1024;
pub const MAX_SYMBOLS: u64 = 16 * 1024 * 1024;

#[derive(Deserialize, Debug, Clone)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
    #[serde(default)]
    pub digest: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

/// One downloadable file: the path on github.com and the bytes it must hash to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pinned {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub code: u64,
    pub tag: String,
    pub dll: Pinned,
    pub manifest: Pinned,
    pub symbols: Pinned,
}

pub fn parse(json: &[u8]) -> Result<Vec<Release>, String> {
    serde_json::from_slice(json).map_err(|e| format!("release list unreadable: {e}"))
}

/// `payload-vX.Y.Z` -> code. Legacy `payload-v17` and anything else -> None.
fn bundle_code(tag: &str) -> Option<u64> {
    let app = tag.strip_prefix("payload-v")?;
    let parts: Vec<&str> = app.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    ark_contracts::release::version_code(app).ok()
}

fn pinned(r: &Release, name: &str, max: u64) -> Option<Pinned> {
    let url = format!("{ORIGIN}/{}/{name}", r.tag_name);
    let a = r.assets.iter().find(|a| a.name == name && a.browser_download_url == url && (1..=max).contains(&a.size))?;
    let hash = a.digest.as_deref()?.strip_prefix("sha256:")?.to_ascii_lowercase();
    if hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(Pinned { path: url.strip_prefix("https://github.com").unwrap_or(&url).to_string(), size: a.size, sha256: hash })
}

/// The newest published payload above `have` that this PC has not rolled back from.
pub fn pick(releases: &[Release], have: u64, failed: &[u64]) -> Option<Pick> {
    let app_out = |code: u64| {
        let tag = ark_contracts::release::version_label(code);
        releases.iter().any(|r| r.tag_name == tag && !r.draft && !r.prerelease)
    };
    releases
        .iter()
        .filter(|r| !r.draft)
        .filter_map(|r| Some((r, bundle_code(&r.tag_name)?)))
        .filter(|&(_, code)| code > have && !failed.contains(&code))
        .filter(|&(r, code)| r.body.as_deref().unwrap_or_default().lines().any(|l| l.trim() == CHANNEL_LINE) || app_out(code))
        .filter_map(|(r, code)| {
            Some(Pick {
                code,
                tag: r.tag_name.clone(),
                dll: pinned(r, &format!("payload-v{code}.dll"), MAX_DLL)?,
                manifest: pinned(r, &format!("payload-v{code}.manifest.json"), MAX_MANIFEST)?,
                symbols: pinned(r, "ark_symbols.bin", MAX_SYMBOLS)?,
            })
        })
        .max_by_key(|p| p.code)
}

/// What a signed manifest asks of the loader: (`abi`, `min_loader`). A payload that needs another
/// ABI or a newer `d3d11.dll` than the one running is never hot-swapped (the loader cannot swap
/// itself); it waits for a launch with the new loader.
pub fn loader_needs(manifest: &str) -> Option<(u32, u32)> {
    let v: serde_json::Value = serde_json::from_str(manifest).ok()?;
    Some((v["abi"].as_u64()? as u32, v["min_loader"].as_u64().unwrap_or(1) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(tag: &str, name: &str, digest: Option<&str>) -> String {
        let d = digest.map_or("null".to_string(), |d| format!("\"{d}\""));
        format!(r#"{{"name":"{name}","browser_download_url":"{ORIGIN}/{tag}/{name}","size":10,"digest":{d}}}"#)
    }

    fn release(tag: &str, pre: bool, body: &str, files: bool) -> String {
        let h = format!("sha256:{}", "ab".repeat(32));
        let assets = if let Some(code) = bundle_code(tag).filter(|_| files) {
            [format!("payload-v{code}.dll"), format!("payload-v{code}.manifest.json"), "ark_symbols.bin".into()]
                .iter()
                .map(|n| asset(tag, n, Some(&h)))
                .collect::<Vec<_>>()
                .join(",")
        } else {
            String::new()
        };
        format!(r#"{{"tag_name":"{tag}","draft":false,"prerelease":{pre},"body":"{body}","assets":[{assets}]}}"#)
    }

    fn list(rows: &[String]) -> Vec<Release> {
        parse(format!("[{}]", rows.join(",")).as_bytes()).unwrap()
    }

    #[test]
    fn picks_the_newest_published_payload_with_all_three_pinned_files() {
        let rows = list(&[
            // Bundle of an app release that never published: skipped.
            release("payload-v0.1.17", true, "Pre-signed client bundle consumed by the Release workflow.", true),
            release("v0.1.16", false, "", false),
            release("payload-v0.1.16", true, "Pre-signed client bundle", true),
            release("payload-v0.1.15", true, "Signed game payload\\nchannel: payload-only\\nmin_app: v0.1.14", true),
            release("v0.1.15", false, "", false),
        ]);
        let p = pick(&rows, 1014, &[]).expect("a pick");
        assert_eq!((p.code, p.tag.as_str()), (1016, "payload-v0.1.16"));
        assert_eq!(p.dll.path, "/Noisemaker111/OpenARK/releases/download/payload-v0.1.16/payload-v1016.dll");
        assert_eq!(p.symbols.sha256, "ab".repeat(32));

        // Rolled back from 1016 on this PC: the payload-only 1015 is next.
        assert_eq!(pick(&rows, 1014, &[1016]).map(|p| p.code), Some(1015));
        // Nothing above what runs.
        assert_eq!(pick(&rows, 1016, &[]), None);
    }

    #[test]
    fn refuses_unpinned_or_foreign_assets() {
        let mut rows = list(&[release("payload-v0.1.16", true, "channel: payload-only", true)]);
        rows[0].assets[2].digest = None;
        assert_eq!(pick(&rows, 1, &[]), None, "symbols without a digest");
        let mut rows = list(&[release("payload-v0.1.16", true, "channel: payload-only", true)]);
        rows[0].assets[0].browser_download_url = "https://evil.example/payload-v1016.dll".into();
        assert_eq!(pick(&rows, 1, &[]), None, "dll from another origin");
        assert_eq!(bundle_code("payload-v17"), None);
    }

    #[test]
    fn reads_what_the_manifest_needs_from_the_loader() {
        assert_eq!(loader_needs(r#"{"version":1016,"abi":1,"min_loader":2}"#), Some((1, 2)));
        assert_eq!(loader_needs(r#"{"version":1016,"abi":1}"#), Some((1, 1)));
        assert_eq!(loader_needs("nope"), None);
    }
}

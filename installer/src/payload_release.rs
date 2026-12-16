//! Payload-only updates (no new OpenARK.exe, no game restart).
//!
//! `openark app-release` publishes a payload-only fix as a GitHub prerelease `payload-vX.Y.Z`
//! whose notes say `channel: payload-only` and `min_app: vA.B.C` (the exe release whose
//! installer and helpers sources the payload was built against), with three plain assets:
//! `payload-v<code>.dll`, `payload-v<code>.manifest.json` and `ark_symbols.bin`.
//!
//! The app's Update check offers the newest such release when its code is above every
//! payload already on this PC (no downgrades) and this exe is at least `min_app`. Installing
//! verifies the manifest exactly like `ark-loader` (Ed25519 over the canonical message with the
//! owner key, ABI, min loader, version == code(tag)) plus the DLL's size and SHA-256, keeps the
//! files in the per-user payload cache (`%LOCALAPPDATA%\OpenARK\payloads`, which
//! `payloads::payload_search_roots` prefers while it is newer than the bundled payload), and,
//! while ARK runs, drops the pair into each installed `Win64/ark-payload/` and writes
//! `swap-now.txt` last so the loader's watcher (`ark-loader/src/local_swap.rs`) swaps it live.
//! With ARK closed the GUI's payload sync reinstalls from the cache instead (receipts stay exact).

use crate::releases::{Asset, Release, ReleaseCandidate};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// `ark-loader-abi::LOADER_VERSION` of the `d3d11.dll` OpenARK ships (drift-checked in tests).
pub const SHIPPED_LOADER_VERSION: u32 = 1;
/// The loader watcher's trigger file (`ark-loader/src/local_swap.rs` `TRIGGER`).
pub const SWAP_TRIGGER: &str = "swap-now.txt";
/// Release-notes line that marks a payload-only prerelease (bundles of exe releases lack it).
pub const CHANNEL_LINE: &str = "channel: payload-only";
const ORIGIN: &str = "https://github.com/Noisemaker111/OpenARK/releases/download";
const MAX_DLL: u64 = 64 * 1024 * 1024;
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_SYMBOLS: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayloadAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

/// The three files of one payload-only release, each pinned by GitHub's asset digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayloadRelease {
    pub code: u64,
    pub min_app: String,
    pub dll: PayloadAsset,
    pub manifest: PayloadAsset,
    pub symbols: PayloadAsset,
}

/// `payload-vX.Y.Z` -> (`vX.Y.Z`, code). Legacy `payload-v17` and anything else -> None.
pub fn payload_tag_code(tag: &str) -> Option<(String, u64)> {
    let app = tag.strip_prefix("payload-")?;
    let parts: Vec<&str> = app.strip_prefix('v')?.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let code = ark_contracts::release::version_code(app).ok()?;
    Some((app.to_string(), code))
}

fn pinned_asset(release: &Release, name: &str, max: u64) -> Option<PayloadAsset> {
    let url = format!("{ORIGIN}/{}/{name}", release.tag_name);
    let a: &Asset = release
        .assets
        .iter()
        .find(|a| a.name == name && a.browser_download_url == url && (1..=max).contains(&a.size))?;
    let hash = a.digest.as_deref()?.strip_prefix("sha256:")?;
    if hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(PayloadAsset { name: name.into(), url, size: a.size, sha256: hash.to_ascii_lowercase() })
}

fn note_value<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    body.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix(':').map(str::trim))
}

/// Release semver without build metadata (`v0.1.12+dev.3.gabc` runs as `0.1.12`).
fn app_version(raw: &str) -> Option<semver::Version> {
    let mut v = crate::releases::parse_version(raw).ok()?;
    v.build = semver::BuildMetadata::EMPTY;
    Some(v)
}

/// Newest payload-only release with code above `floor` that this app (`current`) may run.
pub fn select_payload(releases: &[Release], floor: u64, current: &str) -> Option<ReleaseCandidate> {
    let running = app_version(current)?;
    let mut best: Option<ReleaseCandidate> = None;
    for r in releases.iter().filter(|r| !r.draft) {
        let Some((tag, code)) = payload_tag_code(&r.tag_name) else { continue };
        let body = r.body.as_deref().unwrap_or_default();
        if code <= floor || !body.lines().any(|l| l.trim() == CHANNEL_LINE) {
            continue;
        }
        let Some(min_app) = note_value(body, "min_app").and_then(|m| Some((m.to_string(), app_version(m)?))) else {
            continue;
        };
        if running < min_app.1 {
            continue;
        }
        let assets = (
            pinned_asset(r, &format!("payload-v{code}.dll"), MAX_DLL),
            pinned_asset(r, &format!("payload-v{code}.manifest.json"), MAX_MANIFEST),
            pinned_asset(r, "ark_symbols.bin", MAX_SYMBOLS),
        );
        let (Some(dll), Some(manifest), Some(symbols)) = assets else { continue };
        if best.as_ref().and_then(|b| b.payload.as_ref()).is_some_and(|b| b.code >= code) {
            continue;
        }
        best = Some(ReleaseCandidate {
            tag,
            url: dll.url.clone(),
            size: dll.size,
            sha256: dll.sha256.clone(),
            payload: Some(PayloadRelease { code, min_app: min_app.0, dll, manifest, symbols }),
        });
    }
    best
}

#[derive(serde::Deserialize)]
struct ManifestJson {
    version: u64,
    sha256: String,
    size: u64,
    abi: u32,
    #[serde(default = "one")]
    min_loader: u32,
    #[serde(default)]
    built_at: u64,
    #[serde(default)]
    note: String,
    sig: String,
}

fn one() -> u32 {
    1
}

fn hex_bytes<const N: usize>(s: &str) -> Result<[u8; N], String> {
    let s = s.trim();
    if s.len() != N * 2 || !s.is_ascii() {
        return Err(format!("expected {} hex chars", N * 2));
    }
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|_| "invalid hex".to_string())?;
    }
    Ok(out)
}

/// Verifies a signed manifest + DLL pair like `ark-loader` (`verify::verify_manifest` +
/// `verify_payload_bytes`, same canonical message), plus version == `code` and the shipped
/// loader version. `pubkey` is the owner key (`ark_contracts::release::DEFAULT_SIGNING_PUBKEY_HEX`).
pub fn verify_signed_pair(manifest_raw: &[u8], dll: &[u8], code: u64, pubkey: &[u8; 32]) -> Result<(), String> {
    let (sha, size) = verify_manifest(manifest_raw, code, pubkey)?;
    if dll.len() as u64 != size || format!("{:x}", Sha256::digest(dll)) != sha {
        return Err("payload bytes do not match the signed manifest; refused".into());
    }
    Ok(())
}

/// The manifest half of [`verify_signed_pair`]; returns the signed (sha256, size) of the DLL.
pub fn verify_manifest(manifest_raw: &[u8], code: u64, pubkey: &[u8; 32]) -> Result<(String, u64), String> {
    let m: ManifestJson = serde_json::from_slice(manifest_raw).map_err(|e| format!("payload manifest unreadable: {e}"))?;
    if m.version != code {
        return Err(format!("payload manifest says {}, release says {code}", m.version));
    }
    if m.abi != ark_contracts::release::PAYLOAD_LOADER_ABI {
        return Err(format!("payload ABI {} is not this loader's", m.abi));
    }
    if m.min_loader == 0 || m.min_loader > SHIPPED_LOADER_VERSION {
        return Err(format!("payload needs loader v{} (have v{SHIPPED_LOADER_VERSION}); update OpenARK", m.min_loader));
    }
    if m.size == 0 || m.size > MAX_DLL {
        return Err("payload size out of bounds".into());
    }
    let sha = m.sha256.trim().to_ascii_lowercase();
    if !ark_contracts::release::valid_sha256_hex(&sha) || m.note.contains(['\n', '\r']) {
        return Err("payload manifest fields are malformed".into());
    }
    let msg = format!(
        "ark-render-payload-v1\nversion={}\nsha256={sha}\nsize={}\nabi={}\nmin_loader={}\nbuilt_at={}\nnote={}\n",
        m.version, m.size, m.abi, m.min_loader, m.built_at, m.note
    );
    let key = ed25519_dalek::VerifyingKey::from_bytes(pubkey).map_err(|_| "bad signing key".to_string())?;
    let sig = ed25519_dalek::Signature::from_bytes(&hex_bytes::<64>(&m.sig)?);
    key.verify_strict(msg.as_bytes(), &sig)
        .map_err(|_| "payload signature is not the owner's; refused".to_string())?;
    Ok((sha, m.size))
}

pub fn owner_pubkey() -> [u8; 32] {
    hex_bytes::<32>(ark_contracts::release::DEFAULT_SIGNING_PUBKEY_HEX).expect("owner key constant is 32 hex bytes")
}

#[cfg(not(feature = "standalone"))]
static TEST_PUBKEY_OVERRIDE: std::sync::RwLock<Option<[u8; 32]>> = std::sync::RwLock::new(None);

/// Test-only hook (compiled out of shipping `--features standalone` builds) so offline
/// integration tests can sign synthetic payload fixtures with a real Ed25519 keypair and
/// exercise full cryptographic signature verification end-to-end without the private owner key.
#[cfg(not(feature = "standalone"))]
#[doc(hidden)]
pub fn set_test_pubkey_override(pubkey: Option<[u8; 32]>) {
    *TEST_PUBKEY_OVERRIDE.write().unwrap_or_else(|p| p.into_inner()) = pubkey;
}

/// Active Ed25519 verifying key: always the baked owner key in shipping (`standalone`) builds,
/// or the test key registered by offline integration tests.
pub fn active_pubkey() -> [u8; 32] {
    #[cfg(not(feature = "standalone"))]
    if let Some(k) = *TEST_PUBKEY_OVERRIDE.read().unwrap_or_else(|p| p.into_inner()) {
        return k;
    }
    owner_pubkey()
}

/// Per-user cache of the newest downloaded payload (`<root>/ark-payload/payload-v<N>.*`,
/// `<root>/ark_symbols.bin`). `OPENARK_PAYLOAD_CACHE` overrides; only the shipped exe
/// (`standalone`) uses `%LOCALAPPDATA%`, so dev builds and tests never pick up a real cache.
pub fn cache_root() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("OPENARK_PAYLOAD_CACHE").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if !cfg!(feature = "standalone") {
        return None;
    }
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OpenARK").join("payloads"))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    // Shared lock-safe atomic writer (never remove-then-rename; `.arkold` rollback on failure).
    crate::patcher::write_atomic(path, bytes).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

/// Writes a verified payload into the cache and removes older cached pairs.
pub fn store_in_cache(root: &Path, code: u64, manifest: &[u8], dll: &[u8], symbols: &[u8]) -> Result<(), String> {
    let dir = root.join("ark-payload");
    fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    write_atomic(&dir.join(format!("payload-v{code}.dll")), dll)?;
    write_atomic(&dir.join(format!("payload-v{code}.manifest.json")), manifest)?;
    write_atomic(&root.join("ark_symbols.bin"), symbols)?;
    for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let v = crate::payloads::parse_signed_payload_version(&name, ".dll")
            .or_else(|| crate::payloads::parse_signed_payload_version(&name, ".manifest.json"));
        if v.is_some_and(|v| v != code) {
            let _ = fs::remove_file(e.path());
        }
    }
    Ok(())
}

/// `highest_version` the loader recorded in `<win64>/ark-payload/state.json` (0 when absent).
pub fn installed_highest(win64: &Path) -> u64 {
    fs::read(win64.join("ark-payload").join("state.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .map(|v| v["highest_version"].as_u64().unwrap_or(0).max(v["active_version"].as_u64().unwrap_or(0)))
        .unwrap_or(0)
}

/// Live drop for a running game: copy the pair from `src` (a root holding `ark-payload/` and
/// `ark_symbols.bin`: the download cache or the exe's own bundle) into `<win64>/ark-payload/`,
/// then write `swap-now.txt` (the version) last. The symbol table goes first: the new payload
/// resolves engine names from it when it activates, and a stale table left new hooks unresolved
/// ("stale ark_symbols.bin?"). Refuses to go below what that install already ran.
pub fn stage_live(src: &Path, win64: &Path, code: u64) -> Result<(), String> {
    let have = installed_highest(win64);
    if have > code {
        return Err(format!(
            "{} already ran a newer payload ({}); kept it",
            win64.display(),
            ark_contracts::release::version_label(have)
        ));
    }
    stage_symbols(src, win64)?;
    let pdir = win64.join("ark-payload");
    fs::create_dir_all(&pdir).map_err(|e| format!("Could not create {}: {e}", pdir.display()))?;
    for ext in [".dll", ".manifest.json"] {
        let name = format!("payload-v{code}{ext}");
        let bytes = fs::read(src.join("ark-payload").join(&name)).map_err(|e| format!("Payload {name} unreadable: {e}"))?;
        write_atomic(&pdir.join(&name), &bytes)?;
    }
    write_atomic(&pdir.join(SWAP_TRIGGER), code.to_string().as_bytes())
}

/// `<src>/ark_symbols.bin` into `win64` when it differs, with its new hash recorded in the install
/// receipt so Join's integrity check accepts it. Returns whether the file changed.
fn stage_symbols(src: &Path, win64: &Path) -> Result<bool, String> {
    let Ok(bytes) = fs::read(src.join(SYMBOLS)) else { return Ok(false) };
    if fs::read(win64.join(SYMBOLS)).is_ok_and(|have| have == bytes) {
        return Ok(false);
    }
    write_atomic(&win64.join(SYMBOLS), &bytes)?;
    record_in_receipt(win64, SYMBOLS, &bytes)?;
    Ok(true)
}

const SYMBOLS: &str = "ark_symbols.bin";

/// Record a Win64 file a live drop rewrote in whichever receipt owns it (full:
/// `Win64/.ark-patcher-state.json`, keys relative to Win64; Tiny: `.ark-patcher-stream.json` three
/// levels up, keys from the Tiny root), like `tools/dev.ts` `recordInReceipt`. Edits the JSON in place
/// so fields this build does not know survive. A file no receipt lists is left alone.
pub fn record_in_receipt(win64: &Path, name: &str, bytes: &[u8]) -> Result<bool, String> {
    let full = win64.join(crate::manifest::RECEIPT_FILENAME);
    let tiny = win64.ancestors().nth(3).map(|r| r.join(crate::manifest::STREAM_RECEIPT_FILENAME));
    let suffix = format!("binaries/win64/{}", name.to_ascii_lowercase());
    for path in std::iter::once(full).chain(tiny) {
        let Ok(raw) = fs::read(&path) else { continue };
        let mut v: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|e| format!("Receipt {} unreadable: {e}", path.display()))?;
        let Some(files) = v.get_mut("files").and_then(|f| f.as_object_mut()) else { continue };
        let Some(entry) = files.iter_mut().find_map(|(k, e)| {
            let k = k.to_ascii_lowercase();
            (k == name.to_ascii_lowercase() || k.ends_with(&suffix)).then_some(e)
        }) else {
            continue;
        };
        entry["sha256"] = format!("{:x}", Sha256::digest(bytes)).into();
        entry["bytes"] = (bytes.len() as u64).into();
        let json = serde_json::to_string_pretty(&v).map_err(|e| format!("Receipt {}: {e}", path.display()))?;
        write_atomic(&path, format!("{json}\n").as_bytes())?;
        return Ok(true);
    }
    Ok(false)
}

/// Whether an install should take payload `code` (manifest `sha256`) live: above what it runs, or
/// the same code with other bytes (`openark dev` signs local builds as the next release's code, so
/// release N must replace dev build N). Never a code the loader rolled back from (`failed_versions`)
/// and never below what that install already ran.
pub fn wants_live(win64: &Path, code: u64, sha256: &str) -> bool {
    let pdir = win64.join("ark-payload");
    let state: serde_json::Value =
        fs::read(pdir.join("state.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let num = |k: &str| state[k].as_u64().unwrap_or(0);
    let failed = state["failed_versions"].as_array().is_some_and(|a| a.iter().any(|v| v.as_u64() == Some(code)));
    if failed || num("highest_version") > code {
        return false;
    }
    let active = num("active_version");
    if code != active {
        return code > active;
    }
    let active_sha = fs::read(pdir.join(format!("payload-v{active}.manifest.json")))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|m| m["sha256"].as_str().map(str::to_ascii_lowercase));
    active_sha.as_deref() != Some(sha256.to_ascii_lowercase().as_str())
}

/// The payload this OpenARK.exe would install (its own bundle, or a newer download in the cache):
/// (root holding `ark-payload/` + `ark_symbols.bin`, code, manifest sha256).
pub fn bundled_for_live(override_dir: Option<&Path>) -> Result<(PathBuf, u64, String), String> {
    let roots = crate::payloads::payload_search_roots(override_dir);
    let b = crate::payloads::find_signed_ase_payload_bundle(&roots)?.ok_or("This OpenARK.exe carries no signed payload.")?;
    let src = b.dll_source.parent().and_then(Path::parent).ok_or("Payload folder has no parent")?.to_path_buf();
    let raw = fs::read(&b.manifest_source).map_err(|e| format!("{}: {e}", b.manifest_source.display()))?;
    let sha = serde_json::from_slice::<serde_json::Value>(&raw)
        .ok()
        .and_then(|m| m["sha256"].as_str().map(str::to_ascii_lowercase))
        .ok_or("Payload manifest has no sha256")?;
    Ok((src, b.version, sha))
}

/// One install's live drop: whether the payload was sent, and the line that says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    pub sent: bool,
    pub line: String,
}

/// Send payload `code` from `src` to every install in `targets` that wants it (`wants_live`).
pub fn live_drop(src: &Path, code: u64, sha256: &str, targets: &[PathBuf]) -> Vec<Dropped> {
    let label = ark_contracts::release::version_label(code);
    targets
        .iter()
        .map(|w| {
            let (sent, what) = if !wants_live(w, code, sha256) {
                (false, format!("already on {label} or newer"))
            } else {
                match stage_live(src, w, code) {
                    Ok(()) => (true, format!("{label} sent for a live swap")),
                    Err(e) => (false, format!("not sent ({e})")),
                }
            };
            Dropped { sent, line: format!("{}: {what}", w.display()) }
        })
        .collect()
}

/// Highest payload code already on this PC: the bundled/cached payload and every install's
/// loader state. A payload-only release must be above it (no downgrades, no reinstalls).
pub fn installed_floor(status: &crate::patcher::GameStatus, payload_dir: Option<&Path>) -> u64 {
    let bundled = crate::payloads::bundled_payload_version(payload_dir).unwrap_or(0);
    [crate::api::paths::full_win64(status), crate::api::paths::tiny_win64(status)]
        .into_iter()
        .flatten()
        .map(|w| installed_highest(&w))
        .fold(bundled, u64::max)
}

/// Installed `Win64/` folders (full Steam install with the patch, Tiny) a payload goes into.
pub fn install_targets(status: &crate::patcher::GameStatus) -> Vec<PathBuf> {
    let full = crate::api::paths::full_win64(status).filter(|_| status.perf_installed);
    full.into_iter().chain(crate::api::paths::tiny_win64(status)).collect()
}

/// Download, verify, cache, and (when ARK runs) live-drop a payload-only release.
/// Returns a one-line summary for the message line.
#[cfg(windows)]
pub fn install(candidate: &ReleaseCandidate, targets: &[PathBuf]) -> Result<String, String> {
    let p = candidate.payload.as_ref().ok_or("Not a payload release")?;
    let get = |a: &PayloadAsset, limit: u64| -> Result<Vec<u8>, String> {
        let bytes = crate::releases::download(&a.url, limit)?;
        if bytes.len() as u64 != a.size || format!("{:x}", Sha256::digest(&bytes)) != a.sha256 {
            return Err(format!("{} checksum failed. Kept your current payload.", a.name));
        }
        Ok(bytes)
    };
    let manifest = get(&p.manifest, MAX_MANIFEST)?;
    let dll = get(&p.dll, MAX_DLL)?;
    let symbols = get(&p.symbols, MAX_SYMBOLS)?;
    verify_signed_pair(&manifest, &dll, p.code, &owner_pubkey())?;
    let cache = cache_root().ok_or("LOCALAPPDATA is not set.")?;
    store_in_cache(&cache, p.code, &manifest, &dll, &symbols)?;
    if !crate::steam::process_running("ShooterGame.exe") {
        return Ok(format!("Game fixes {} downloaded.", candidate.tag));
    }
    let mut staged = 0;
    for w in targets {
        stage_live(&cache, w, p.code)?;
        staged += 1;
    }
    Ok(format!("Game fixes {} sent to the running ARK ({staged} install(s)); they apply within seconds.", candidate.tag))
}

#[cfg(test)]
#[path = "payload_release_tests.rs"]
mod tests;

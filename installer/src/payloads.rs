// payloads.rs — Resolves the ASE signed loader (`d3d11.dll`), Ed25519-signed `ark-payload/` bundle, compact `ark_symbols.bin`, and optional streaming helper with fail-closed SHA-256 verification.

use crate::game::{Game, PatchModule};
use crate::manifest::sha256_file;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPayloadFile {
    /// Target path relative to `<game_dir>\ShooterGame\Binaries\Win64\` (forward slashes, e.g. `d3d11.dll` or `ark-payload/payload-v1.dll`).
    pub dest_filename: String,
    /// Absolute path to the source artifact on disk.
    pub source_path: PathBuf,
    /// True if shared across `Perf` and `Stream` (ref-counted loader DLL or signed ASE payload bundle).
    pub shared_loader: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayloadAvailability {
    pub perf_ready: bool,
    pub stream_ready: bool,
    pub missing_perf: Vec<String>,
    pub missing_stream: Vec<String>,
    pub search_roots: Vec<PathBuf>,
}

/// Verified Ed25519-signed ASE payload pair (`payload-v<N>.dll` + `payload-v<N>.manifest.json` + optional `state.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedAsePayloadBundle {
    pub version: u64,
    pub dll_rel_dest: String,
    pub dll_source: PathBuf,
    pub manifest_rel_dest: String,
    pub manifest_source: PathBuf,
    pub state_source: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct SignedAseManifestJson {
    version: u64,
    sha256: String,
    size: u64,
    abi: u32,
    #[serde(default = "default_min_loader")]
    min_loader: u32,
    sig: String,
}

fn default_min_loader() -> u32 {
    1
}

/// Loader-persisted mutable state (`ark-payload/state.json`).
///
/// `ark_patcher`'s installer receipts record the hash of this file at install time, but the
/// `ark-loader` proxy legitimately rewrites it (`LoaderState::save` in `ark-loader`) whenever it
/// fetches a newer signed payload over HTTPS, confirms a probe, or rolls back a failed version.
/// Its receipt hash therefore must never be treated as an immutable integrity check; installed
/// copies are validated semantically by [`validate_installed_loader_state`] instead.
#[derive(Debug, Deserialize)]
struct LoaderStateJson {
    highest_version: u64,
    active_version: u64,
    #[serde(default)]
    #[allow(dead_code)]
    prev_version: u64,
    #[serde(default)]
    #[allow(dead_code)]
    pending_probe: u64,
    #[serde(default)]
    failed_versions: Vec<u64>,
}

/// Parse and invariant-check loader `state.json` content (fail-closed).
fn parse_loader_state_json(raw: &str, path: &Path) -> Result<LoaderStateJson, String> {
    let state: LoaderStateJson = serde_json::from_str(raw)
        .map_err(|e| format!("Invalid loader state JSON {}: {e}", path.display()))?;
    if state.active_version == 0 {
        return Err(format!(
            "Invalid loader state {}: active_version must be >= 1",
            path.display()
        ));
    }
    if state.highest_version < state.active_version {
        return Err(format!(
            "Invalid loader state {}: highest_version {} < active_version {}",
            path.display(),
            state.highest_version,
            state.active_version
        ));
    }
    if state.failed_versions.contains(&state.active_version) {
        return Err(format!(
            "Invalid loader state {}: active_version {} is also listed in failed_versions",
            path.display(),
            state.active_version
        ));
    }
    Ok(state)
}

/// True for the mutable loader state receipt path (`ark-payload/state.json` in a Perf install, or
/// `ShooterGame/Binaries/Win64/ark-payload/state.json` in a Tiny Install), in either slash style/case.
pub fn is_loader_state_rel_path(rel_path: &str) -> bool {
    let norm = rel_path.replace('\\', "/").to_ascii_lowercase();
    norm == "ark-payload/state.json" || norm.ends_with("/ark-payload/state.json")
}

/// Validate an installed `ark-payload/` directory whose `state.json` the loader may have rewritten
/// since install (e.g. after an HTTPS payload update installed `payload-v<N>+1.{dll,manifest.json}`).
///
/// Requires: parseable loader state with `active_version >= 1`, plus the active signed bundle on
/// disk passing [`verify_signed_ase_pair`] (manifest version, Ed25519 signature field, DLL size
/// and SHA-256 against the manifest, and the expected loader ABI). Returns the active version.
pub fn validate_installed_loader_state(payload_dir: &Path) -> Result<u64, String> {
    let state_path = payload_dir.join("state.json");
    let raw = fs::read_to_string(&state_path)
        .map_err(|e| format!("Failed reading loader state {}: {e}", state_path.display()))?;
    let state = parse_loader_state_json(&raw, &state_path)?;
    let active = state.active_version;
    let dll_path = payload_dir.join(format!("payload-v{active}.dll"));
    let manifest_path = payload_dir.join(format!("payload-v{active}.manifest.json"));
    if !dll_path.is_file() {
        return Err(format!(
            "Loader state {} references active payload {} but {} is missing",
            state_path.display(),
            ark_contracts::release::version_label(active),
            dll_path.display()
        ));
    }
    if !manifest_path.is_file() {
        return Err(format!(
            "Loader state {} references active payload {} but {} is missing",
            state_path.display(),
            ark_contracts::release::version_label(active),
            manifest_path.display()
        ));
    }
    verify_signed_ase_pair(active, &dll_path, &manifest_path)?;
    Ok(active)
}

/// Candidate relative directories containing Ed25519-signed ASE `payload-v<N>.{dll,manifest.json}` pairs.
/// The empty entry (last) lets an explicit payload dir point straight at an `ark-payload/`
/// folder (or a downloaded bundle folder) whose pair sits directly inside it.
const ASE_SIGNED_PAYLOAD_DIRS: &[&str] = &[
    "ase/ark-payload",
    "ark-payload",
    "../ark-render/target/vps/ark-payload",
    "../ark-render/target/x86_64-pc-windows-msvc/release/ark-payload",
    "../ark-render/target/release/ark-payload",
    "../ark-render/dist/ark-payload",
    "",
];

/// What a missing signed bundle is called in errors/probes.
const MISSING_SIGNED_PAYLOAD: &str = "ark-payload/payload-v<N>.dll + payload-v<N>.manifest.json";

/// True when the caller explicitly named a payload dir (`--payload-dir` or the
/// `ARK_PATCHER_PAYLOAD_DIR` env var the shipped exe sets to its extracted bundle).
/// With an explicit dir a missing signed bundle is an error: staging the loader alone
/// and reporting success would leave the old payload in place (Stage 24.6 #1). Without
/// one, the dev fallback roots may legitimately find no bundle and the loader fetches
/// the signed payload over HTTPS.
fn payload_dir_is_explicit(override_dir: Option<&Path>) -> bool {
    override_dir.is_some()
        || std::env::var("ARK_PATCHER_PAYLOAD_DIR").is_ok_and(|v| !v.trim().is_empty())
}

/// Candidate relative search paths inside a payload bundle (`payloads/`) or dev workspace.
fn candidate_rel_paths(_game: Game, dest_filename: &str) -> Vec<&'static str> {
    match dest_filename {
        "d3d11.dll" => vec![
            "ase/d3d11.dll",
            "d3d11.dll",
            "../ark-render/target/vps/d3d11.dll",
            "../ark-render/target/x86_64-pc-windows-msvc/release/d3d11.dll",
            "target/vps/d3d11.dll",
            "target/release/d3d11.dll",
            "../ark-render/target/release/d3d11.dll",
        ],
        "ark_symbols.bin" => vec![
            "ase/ark_symbols.bin",
            "ark_symbols.bin",
            "../ark-render/target/vps/ark_symbols.bin",
            "../ark-render/target/release/ark_symbols.bin",
            "../ark-render/target/x86_64-pc-windows-msvc/release/ark_symbols.bin",
            "../ark-render/dist/ark_symbols.bin",
            "target/release/ark_symbols.bin",
        ],
        "ark-stream.exe" => vec![
            "ase/ark-stream.exe",
            "ark-stream.exe",
            "target/release/ark-stream.exe",
            "../ark-render/target/release/ark-stream.exe",
        ],
        _ => Vec::new(),
    }
}

/// Collect ordered payload search roots: explicit override -> env var -> adjacent `payloads/` -> repo root.
/// Without an override, a newer payload-only download (`payload_release` cache) goes first.
pub fn payload_search_roots(override_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut push = |p: PathBuf| {
        if !roots.contains(&p) {
            roots.push(p);
        }
    };

    if let Some(dir) = override_dir {
        push(dir.to_path_buf());
        return roots;
    }
    if let Ok(env_dir) = std::env::var("ARK_PATCHER_PAYLOAD_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            push(PathBuf::from(trimmed));
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            push(exe_dir.join("payloads"));
            push(exe_dir.to_path_buf());
            // Dev workspace fallback: walk up to find repo root containing `ark-render/`
            for anc in exe_dir.ancestors().take(6) {
                if anc.join("ark-render").is_dir() {
                    push(anc.to_path_buf());
                    break;
                }
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        push(cwd.join("payloads"));
        for anc in cwd.ancestors().take(5) {
            if anc.join("ark-render").is_dir() {
                push(anc.to_path_buf());
                break;
            }
        }
    }

    if let Some(cache) = crate::payload_release::cache_root() {
        prefer_downloaded_payload(&mut roots, cache);
    }
    roots
}

/// A payload-only update lands in the per-user cache (`payload_release::install`). While it is
/// newer than the first bundle the other roots would stage, it goes first, so installs, repairs
/// and the startup payload sync use it (its `ark_symbols.bin` too; `d3d11.dll` still comes from
/// the bundle). By file name only: the full signature/hash check runs when it is staged.
pub(crate) fn prefer_downloaded_payload(roots: &mut Vec<PathBuf>, cache: PathBuf) {
    let Some(cached) = highest_pair_in(&cache.join("ark-payload")) else { return };
    roots.retain(|r| r != &cache);
    let bundled = roots.iter().find_map(|r| {
        ASE_SIGNED_PAYLOAD_DIRS.iter().find_map(|rel| highest_pair_in(&r.join(rel)))
    });
    if bundled.map_or(true, |b| cached > b) {
        roots.insert(0, cache);
    }
}

/// Highest `payload-v<N>` with both `.dll` and `.manifest.json` in `dir`, by file name.
pub fn highest_pair_in(dir: &Path) -> Option<u64> {
    let names: Vec<String> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names
        .iter()
        .filter_map(|n| parse_signed_payload_version(n, ".dll"))
        .filter(|v| names.iter().any(|n| *n == format!("payload-v{v}.manifest.json")))
        .max()
}

/// Signed payload version an install receipt owns (`.../ark-payload/payload-v<N>.dll` keys).
/// Behind the loader's `active_version` after a live payload drop (files the receipt never saw),
/// which tells the next payload sync to reinstall cleanly once ARK is closed.
pub fn receipt_payload_version<'a>(keys: impl IntoIterator<Item = &'a String>) -> Option<u64> {
    keys.into_iter()
        .filter_map(|k| {
            let (dir, name) = k.rsplit_once('/')?;
            dir.rsplit('/').next()?.eq_ignore_ascii_case("ark-payload").then_some(())?;
            parse_signed_payload_version(&name.to_ascii_lowercase(), ".dll")
        })
        .max()
}

/// Parse a `SHA256SUMS.txt` file into a map of lowercase relative path -> expected lowercase sha256.
pub fn parse_sha256_sums(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(rest) = parts.next() else {
            continue;
        };
        let hash_low = hash.trim().to_ascii_lowercase();
        let rel = rest
            .trim()
            .trim_start_matches('*')
            .replace('\\', "/")
            .to_ascii_lowercase();
        if hash_low.len() == 64 && hash_low.chars().all(|c| c.is_ascii_hexdigit()) && !rel.is_empty() {
            map.insert(rel, hash_low);
        }
    }
    map
}

/// If the matched search root (or its parent) contains a `SHA256SUMS.txt`, verify the file against it (fail-closed).
pub(crate) fn verify_against_bundle_checksums(root: &Path, candidate: &Path) -> Result<(), String> {
    let checks = [
        (root.to_path_buf(), root.join("SHA256SUMS.txt")),
        (
            root.parent().map(Path::to_path_buf).unwrap_or_default(),
            root.parent().map(|p| p.join("SHA256SUMS.txt")).unwrap_or_default(),
        ),
    ];

    for (base, sum_file) in checks {
        if !sum_file.is_file() {
            continue;
        }
        let raw = fs::read_to_string(&sum_file).map_err(|e| format!("Failed reading {}: {e}", sum_file.display()))?;
        let sums = parse_sha256_sums(&raw);
        if let Ok(rel) = candidate.strip_prefix(&base) {
            let rel_key = rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
            if let Some(expected) = sums.get(&rel_key) {
                let (actual, _) = sha256_file(candidate)?;
                if &actual != expected {
                    return Err(format!(
                        "Payload checksum mismatch for {} (expected {}, got {})",
                        candidate.display(),
                        expected,
                        actual
                    ));
                }
            }
        }
    }
    Ok(())
}

fn find_artifact(roots: &[PathBuf], game: Game, dest_filename: &str) -> Result<Option<PathBuf>, String> {
    let rels = candidate_rel_paths(game, dest_filename);
    for root in roots {
        for rel in &rels {
            let cand = root.join(rel);
            if cand.is_file() {
                verify_against_bundle_checksums(root, &cand)?;
                return Ok(Some(cand));
            }
        }
    }
    Ok(None)
}

/// Parses `payload-v<N>.dll` or `payload-v<N>.manifest.json` -> `Some(N)` for `N >= 1`.
pub fn parse_signed_payload_version(filename: &str, suffix: &str) -> Option<u64> {
    let stem = filename.strip_prefix("payload-v")?.strip_suffix(suffix)?;
    if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ver = stem.parse::<u64>().ok()?;
    (ver >= 1).then_some(ver)
}

/// Strict fail-closed validation of an ASE signed payload manifest + DLL pair before staging.
fn verify_signed_ase_pair(version: u64, dll_path: &Path, manifest_path: &Path) -> Result<(), String> {
    let raw = fs::read_to_string(manifest_path)
        .map_err(|e| format!("Failed reading ASE manifest {}: {e}", manifest_path.display()))?;
    let m: SignedAseManifestJson = serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid ASE manifest JSON {}: {e}", manifest_path.display()))?;

    if m.version != version {
        return Err(format!(
            "ASE manifest version mismatch in {}: manifest says {}, filename says {}",
            manifest_path.display(),
            ark_contracts::release::version_label(m.version),
            ark_contracts::release::version_label(version)
        ));
    }
    if m.abi != ark_contracts::release::PAYLOAD_LOADER_ABI {
        return Err(format!(
            "ASE manifest ABI {} != expected {} in {}",
            m.abi,
            ark_contracts::release::PAYLOAD_LOADER_ABI,
            manifest_path.display()
        ));
    }
    if m.min_loader == 0 {
        return Err(format!(
            "Invalid ASE manifest ABI/min_loader in {}",
            manifest_path.display()
        ));
    }
    let sig_trim = m.sig.trim();
    if sig_trim.len() != 128 || !sig_trim.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "ASE manifest {} is missing a valid 64-byte Ed25519 signature hex",
            manifest_path.display()
        ));
    }
    let expected_sha = m.sha256.trim().to_ascii_lowercase();
    if expected_sha.len() != 64 || !expected_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "ASE manifest {} has invalid sha256 field",
            manifest_path.display()
        ));
    }
    let (actual_sha, actual_len) = sha256_file(dll_path)?;
    if actual_len != m.size {
        return Err(format!(
            "ASE signed payload size mismatch for {} (manifest {} B, file {} B)",
            dll_path.display(),
            m.size,
            actual_len
        ));
    }
    if actual_sha != expected_sha {
        return Err(format!(
            "ASE signed payload SHA-256 mismatch for {} (manifest {}, file {})",
            dll_path.display(),
            expected_sha,
            actual_sha
        ));
    }
    // Full Ed25519 verification (not just the 128-hex-char shape): the same canonical-message
    // verifier `ark-loader` and `payload_release` use, against the baked owner key. A bundle
    // with a forged/garbage signature fails here, at installer preflight, instead of staging
    // silently and degrading to stock ARK when the loader later refuses it at game boot.
    crate::payload_release::verify_manifest(raw.as_bytes(), version, &crate::payload_release::active_pubkey())
        .map_err(|e| {
            format!(
                "ASE payload Ed25519 signature verification failed for {}: {e}",
                manifest_path.display()
            )
        })?;
    Ok(())
}

#[cfg(test)]
mod signature_tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn signed_manifest(sk: &SigningKey, version: u64, dll: &[u8]) -> String {
        let sha = crate::manifest::sha256_bytes(dll);
        let msg = format!(
            "ark-render-payload-v1\nversion={version}\nsha256={sha}\nsize={}\nabi=1\nmin_loader=1\nbuilt_at=1797190925\nnote=preflight test\n",
            dll.len()
        );
        let sig: String = sk.sign(msg.as_bytes()).to_bytes().iter().map(|b| format!("{b:02x}")).collect();
        format!(
            "{{\"version\":{version},\"sha256\":\"{sha}\",\"size\":{},\"abi\":1,\"min_loader\":1,\"built_at\":1797190925,\"note\":\"preflight test\",\"sig\":\"{sig}\"}}",
            dll.len()
        )
    }

    fn bundle(dir: &Path, manifest: &str, dll: &[u8]) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("payload-v1017.dll"), dll).unwrap();
        fs::write(dir.join("payload-v1017.manifest.json"), manifest).unwrap();
    }

    #[test]
    fn bad_signature_bundle_is_rejected_before_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let dll = b"MZ payload-bytes-for-preflight";
        // Signed by a foreign key: valid Ed25519 shape, not the owner's.
        let foreign = SigningKey::from_bytes(&[9u8; 32]);
        let dir = tmp.path().join("ark-payload");
        bundle(&dir, &signed_manifest(&foreign, 1017, dll), dll);
        let err = find_signed_ase_payload_bundle(&[tmp.path().to_path_buf()]).unwrap_err();
        assert!(err.contains("Ed25519"), "foreign-signed bundle rejected: {err}");
        // Right shape, garbage signature bytes.
        let mut m = signed_manifest(&foreign, 1017, dll);
        let start = m.rfind("\"sig\":\"").unwrap() + 7;
        m.replace_range(start..start + 8, "deadbeef");
        bundle(&dir, &m, dll);
        let err = find_signed_ase_payload_bundle(&[tmp.path().to_path_buf()]).unwrap_err();
        assert!(err.contains("Ed25519"), "garbage-signature bundle rejected: {err}");
    }

    #[test]
    fn tampered_dll_is_rejected_even_with_a_well_formed_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let dll = b"original payload bytes";
        let sk = SigningKey::from_bytes(&[9u8; 32]);
        let dir = tmp.path().join("ark-payload");
        bundle(&dir, &signed_manifest(&sk, 1017, dll), b"tampered payload bytes!");
        assert!(find_signed_ase_payload_bundle(&[tmp.path().to_path_buf()]).is_err());
    }
}

/// Discovers and verifies the highest-version Ed25519-signed ASE `ark-payload/` bundle in `roots`.
/// Returns `Ok(None)` if no `ark-payload/` directory exists (`d3d11.dll` can still fetch over HTTPS).
/// Fails closed (`Err`) if an `ark-payload/` directory exists with incomplete, corrupt, or tampered files.
pub fn find_signed_ase_payload_bundle(roots: &[PathBuf]) -> Result<Option<SignedAsePayloadBundle>, String> {
    for root in roots {
        for rel_dir in ASE_SIGNED_PAYLOAD_DIRS {
            let dir = root.join(rel_dir);
            if !dir.is_dir() {
                continue;
            }
            let entries = fs::read_dir(&dir).map_err(|e| format!("Failed reading {}: {e}", dir.display()))?;
            let mut dlls: BTreeMap<u64, PathBuf> = BTreeMap::new();
            let mut manifests: BTreeMap<u64, PathBuf> = BTreeMap::new();
            for ent in entries.flatten() {
                let path = ent.path();
                if !path.is_file() {
                    continue;
                }
                let name = ent.file_name().to_string_lossy().into_owned();
                if let Some(v) = parse_signed_payload_version(&name, ".dll") {
                    dlls.insert(v, path);
                } else if let Some(v) = parse_signed_payload_version(&name, ".manifest.json") {
                    manifests.insert(v, path);
                }
            }

            let highest_pair = dlls
                .iter()
                .rev()
                .find_map(|(&v, dpath)| manifests.get(&v).map(|mpath| (v, dpath.clone(), mpath.clone())));

            match highest_pair {
                Some((version, dll_source, manifest_source)) => {
                    verify_against_bundle_checksums(root, &dll_source)?;
                    verify_against_bundle_checksums(root, &manifest_source)?;
                    verify_signed_ase_pair(version, &dll_source, &manifest_source)?;

                    let state_candidate = dir.join("state.json");
                    let state_source = if state_candidate.is_file() {
                        verify_against_bundle_checksums(root, &state_candidate)?;
                        let raw_state = fs::read_to_string(&state_candidate)
                            .map_err(|e| format!("Failed reading {}: {e}", state_candidate.display()))?;
                        parse_loader_state_json(&raw_state, &state_candidate)?;
                        Some(state_candidate)
                    } else {
                        None
                    };

                    return Ok(Some(SignedAsePayloadBundle {
                        version,
                        dll_rel_dest: format!("ark-payload/payload-v{version}.dll"),
                        dll_source,
                        manifest_rel_dest: format!("ark-payload/payload-v{version}.manifest.json"),
                        manifest_source,
                        state_source,
                    }));
                }
                None if !dlls.is_empty() || !manifests.is_empty() => {
                    return Err(format!(
                        "Incomplete ASE signed payload in {}: expected matching payload-v<N>.dll and payload-v<N>.manifest.json",
                        dir.display()
                    ));
                }
                None => {}
            }
        }
    }
    Ok(None)
}

pub fn bundled_payload_version(override_dir: Option<&Path>) -> Option<u64> {
    let roots = payload_search_roots(override_dir);
    find_signed_ase_payload_bundle(&roots).ok().flatten().map(|b| b.version)
}

/// Resolve all required binary artifacts for a single module (`Perf` or `Stream`).
/// Fails closed if any required binary is missing or fails checksum/manifest verification.
pub fn resolve_module_payloads(
    game: Game,
    module: PatchModule,
    override_dir: Option<&Path>,
) -> Result<Vec<ResolvedPayloadFile>, String> {
    let roots = payload_search_roots(override_dir);
    let mut out = Vec::new();
    let mut missing = Vec::new();

    // Both modules share the ref-counted proxy loader DLL so either module works 100% standalone.
    let loader_name = game.loader_dll_name();
    match find_artifact(&roots, game, loader_name)? {
        Some(src) => out.push(ResolvedPayloadFile {
            dest_filename: loader_name.to_string(),
            source_path: src,
            shared_loader: true,
        }),
        None => missing.push(loader_name.to_string()),
    }

    // Both `Perf` and `Stream` run inside the Ed25519-signed `ark-payload/payload-vN.{dll,manifest.json}`
    // verified by `d3d11.dll` (`ark-loader`), gated by `ark-stream.json` (`perf_hooks_enabled` / `origin_url`).
    // Never stage a bare unsigned `Win64/ark_payload.dll`.
    match find_signed_ase_payload_bundle(&roots)? {
        Some(signed) => {
            out.push(ResolvedPayloadFile {
                dest_filename: signed.dll_rel_dest,
                source_path: signed.dll_source,
                shared_loader: true,
            });
            out.push(ResolvedPayloadFile {
                dest_filename: signed.manifest_rel_dest,
                source_path: signed.manifest_source,
                shared_loader: true,
            });
            if let Some(state_src) = signed.state_source {
                out.push(ResolvedPayloadFile {
                    dest_filename: "ark-payload/state.json".to_string(),
                    source_path: state_src,
                    shared_loader: true,
                });
            }
        }
        // Explicit payload dir with no signed bundle: fail closed instead of staging
        // the loader alone and reporting a repair that changed no payload.
        None if payload_dir_is_explicit(override_dir) => missing.push(MISSING_SIGNED_PAYLOAD.to_string()),
        None => {}
    }

    if module == PatchModule::Stream {
        if let Some(src) = find_artifact(&roots, game, "ark-stream.exe")? {
            // Optional standalone origin helper for ASE if bundled.
            out.push(ResolvedPayloadFile {
                dest_filename: "ark-stream.exe".to_string(),
                source_path: src,
                shared_loader: false,
            });
        }

        if let Some(sym_bin) = game.stream_symbols_bin_name() {
            match find_artifact(&roots, game, sym_bin)? {
                Some(src) => out.push(ResolvedPayloadFile {
                    dest_filename: sym_bin.to_string(),
                    source_path: src,
                    shared_loader: false,
                }),
                None => missing.push(sym_bin.to_string()),
            }
        }
    }

    if !missing.is_empty() {
        let searched = roots
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "Missing required {} {} payload file(s): {}. Searched: {}",
            game.short_label(),
            module.title(),
            missing.join(", "),
            searched
        ));
    }

    Ok(out)
}

/// Probe which modules have all required payloads available without modifying anything.
pub fn probe_payload_availability(game: Game, override_dir: Option<&Path>) -> PayloadAvailability {
    let roots = payload_search_roots(override_dir);
    let mut missing_perf = Vec::new();
    let mut missing_stream = Vec::new();

    if find_artifact(&roots, game, game.loader_dll_name())
        .ok()
        .flatten()
        .is_none()
    {
        missing_perf.push(game.loader_dll_name().to_string());
        missing_stream.push(game.loader_dll_name().to_string());
    }
    match find_signed_ase_payload_bundle(&roots) {
        Err(err) => {
            missing_perf.push(err.clone());
            missing_stream.push(err);
        }
        Ok(None) if payload_dir_is_explicit(override_dir) => {
            missing_perf.push(MISSING_SIGNED_PAYLOAD.to_string());
            missing_stream.push(MISSING_SIGNED_PAYLOAD.to_string());
        }
        Ok(_) => {}
    }
    if let Some(sym_bin) = game.stream_symbols_bin_name() {
        if find_artifact(&roots, game, sym_bin).ok().flatten().is_none() {
            missing_stream.push(sym_bin.to_string());
        }
    }

    PayloadAvailability {
        perf_ready: missing_perf.is_empty(),
        stream_ready: missing_stream.is_empty(),
        missing_perf,
        missing_stream,
        search_roots: roots,
    }
}

// payloads.rs — Resolves embedded (or override-dir) loader, performance payload, ASE Ed25519-signed
// `ark-payload/` bundle, compact `ark_symbols.bin`, and streaming sidecar artifacts with fail-closed
// SHA-256 and Ed25519 verification.

use crate::embedded::{self, EmbeddedPayload};
use crate::game::{Game, PatchModule};
use crate::manifest::{sha256_bytes, sha256_file};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPayloadFile {
    /// Target path relative to `<game_dir>\ShooterGame\Binaries\Win64\` (forward slashes, e.g. `d3d11.dll` or `ark-payload/payload-v1.dll`).
    pub dest_filename: String,
    /// Absolute path to the source artifact on disk, or `embedded://<rel>` when compiled into `OpenARK.exe`.
    pub source_path: PathBuf,
    /// True if shared across `Perf` and `Stream` (ref-counted loader DLL or signed ASE payload bundle).
    pub shared_loader: bool,
    /// When present, payload bytes are extracted and SHA-256 verified from compiled-in embedded payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded_rel_path: Option<String>,
}

impl ResolvedPayloadFile {
    pub fn read_bytes(&self) -> Result<Vec<u8>, String> {
        if let Some(rel) = &self.embedded_rel_path {
            let entry = embedded::find_embedded(rel)
                .ok_or_else(|| format!("Missing embedded payload '{rel}'"))?;
            return embedded::extract_verified(entry);
        }
        fs::read(&self.source_path)
            .map_err(|e| format!("Failed reading payload {}: {e}", self.source_path.display()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayloadAvailability {
    pub perf_ready: bool,
    pub stream_ready: bool,
    pub missing_perf: Vec<String>,
    pub missing_stream: Vec<String>,
    pub search_roots: Vec<PathBuf>,
    #[serde(default)]
    pub embedded: bool,
}

/// Verified Ed25519-signed ASE payload pair (`payload-v<N>.dll` + `payload-v<N>.manifest.json` + optional `state.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedAsePayloadBundle {
    pub version: u64,
    pub dll_rel_dest: String,
    pub dll_source: PathBuf,
    pub dll_embedded_rel: Option<String>,
    pub manifest_rel_dest: String,
    pub manifest_source: PathBuf,
    pub manifest_embedded_rel: Option<String>,
    pub state_source: Option<PathBuf>,
    pub state_embedded_rel: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SignedAseManifestJson {
    version: u64,
    sha256: String,
    size: u64,
    abi: u32,
    #[serde(default = "default_min_loader")]
    min_loader: u32,
    #[serde(default)]
    built_at: u64,
    #[serde(default)]
    note: String,
    sig: String,
}

fn default_min_loader() -> u32 {
    1
}

/// Decodes a fixed-size hex string into `[u8; N]`.
pub fn decode_hex_array<const N: usize>(s: &str) -> Result<[u8; N], String> {
    let trimmed = s.trim();
    if trimmed.len() != N * 2 {
        return Err(format!("expected {} hex chars, got {}", N * 2, trimmed.len()));
    }
    let mut out = [0u8; N];
    let bytes = trimmed.as_bytes();
    let val = |b: u8| -> Result<u8, String> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(format!("invalid hex byte 0x{b:02x}")),
        }
    };
    for i in 0..N {
        out[i] = (val(bytes[i * 2])? << 4) | val(bytes[i * 2 + 1])?;
    }
    Ok(out)
}

/// Baked-in Ed25519 public key matching `ark-render/crates/ark-loader/signing-pubkey.txt`.
pub fn baked_ase_pubkey() -> [u8; 32] {
    decode_hex_array::<32>(env!("OPENARK_ASE_SIGNING_PUBKEY"))
        .expect("OPENARK_ASE_SIGNING_PUBKEY validated in build.rs")
}

/// Candidate relative directories containing Ed25519-signed ASE `payload-v<N>.{dll,manifest.json}` pairs.
const ASE_SIGNED_PAYLOAD_DIRS: &[&str] = &[
    "ase/ark-payload",
    "ark-payload",
    "../ark-render/target/vps/ark-payload",
    "../ark-render/target/x86_64-pc-windows-msvc/release/ark-payload",
    "../ark-render/target/release/ark-payload",
    "../ark-render/dist/ark-payload",
];

/// Candidate relative search paths inside a payload bundle (`payloads/`) or dev workspace.
fn candidate_rel_paths(game: Game, dest_filename: &str) -> Vec<&'static str> {
    match (game, dest_filename) {
        (Game::Asa, "VERSION.dll") => vec![
            "asa/VERSION.dll",
            "asa/asa_client_loader.dll",
            "VERSION.dll",
            "asa_client_loader.dll",
            "client/asa_client_loader.dll",
            "client/target/release/asa_client_loader.dll",
        ],
        (Game::Asa, "asa_client_prof.dll") => vec![
            "asa/asa_client_prof.dll",
            "asa_client_prof.dll",
            "client/asa_client_prof.dll",
            "client/target/release/asa_client_prof.dll",
        ],
        (Game::Asa, "asa-client-stream.exe") => vec![
            "asa/asa-client-stream.exe",
            "asa-client-stream.exe",
            "client-stream/target/release/asa-client-stream.exe",
        ],
        (Game::Ase, "d3d11.dll") => vec![
            "ase/d3d11.dll",
            "d3d11.dll",
            "../ark-render/target/vps/d3d11.dll",
            "../ark-render/target/x86_64-pc-windows-msvc/release/d3d11.dll",
            "target/vps/d3d11.dll",
            "target/release/d3d11.dll",
            "../ark-render/target/release/d3d11.dll",
        ],
        (Game::Ase, "ark_symbols.bin") => vec![
            "ase/ark_symbols.bin",
            "ark_symbols.bin",
            "../ark-render/target/vps/ark_symbols.bin",
            "../ark-render/target/release/ark_symbols.bin",
            "../ark-render/target/x86_64-pc-windows-msvc/release/ark_symbols.bin",
            "../ark-render/dist/ark_symbols.bin",
            "target/release/ark_symbols.bin",
        ],
        (Game::Ase, "ark-stream.exe") => vec![
            "ase/ark-stream.exe",
            "ark-stream.exe",
            "target/release/ark-stream.exe",
            "../ark-render/target/release/ark-stream.exe",
        ],
        _ => Vec::new(),
    }
}

/// Collect ordered payload search roots: explicit override -> env var -> adjacent `payloads/` -> repo root.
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
            // Dev workspace fallback: walk up to find repo root containing `client/` or `crates/`
            for anc in exe_dir.ancestors().take(6) {
                if anc.join("client").is_dir() && anc.join("crates").is_dir() {
                    push(anc.to_path_buf());
                    break;
                }
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        push(cwd.join("payloads"));
        for anc in cwd.ancestors().take(5) {
            if anc.join("client").is_dir() && anc.join("crates").is_dir() {
                push(anc.to_path_buf());
                break;
            }
        }
    }

    roots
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
        if hash_low.len() == 64 && hash_low.chars().all(|c| c.is_ascii_hexdigit()) && !rel.is_empty()
        {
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
            root.parent()
                .map(|p| p.join("SHA256SUMS.txt"))
                .unwrap_or_default(),
        ),
    ];

    for (base, sum_file) in checks {
        if !sum_file.is_file() {
            continue;
        }
        let raw = fs::read_to_string(&sum_file)
            .map_err(|e| format!("Failed reading {}: {e}", sum_file.display()))?;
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

fn find_embedded_artifact(game: Game, dest_filename: &str) -> Option<&'static EmbeddedPayload> {
    for rel in candidate_rel_paths(game, dest_filename) {
        if let Some(e) = embedded::find_embedded(rel) {
            return Some(e);
        }
    }
    None
}

fn find_artifact(
    roots: &[PathBuf],
    game: Game,
    dest_filename: &str,
) -> Result<Option<PathBuf>, String> {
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
    let stem = filename
        .strip_prefix("payload-v")?
        .strip_suffix(suffix)?;
    if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ver = stem.parse::<u64>().ok()?;
    (ver >= 1).then_some(ver)
}

/// Strict fail-closed validation of an ASE signed payload manifest + DLL bytes including
/// Ed25519 signature verification against `pubkey`, exact byte size, and SHA-256 hash.
pub fn verify_signed_ase_manifest_and_bytes(
    version: u64,
    dll_bytes: &[u8],
    manifest_raw: &str,
    source_label: &str,
    pubkey: &[u8; 32],
) -> Result<(), String> {
    let m: SignedAseManifestJson = serde_json::from_str(manifest_raw)
        .map_err(|e| format!("Invalid ASE manifest JSON {source_label}: {e}"))?;

    if m.version != version {
        return Err(format!(
            "ASE manifest version mismatch in {source_label}: manifest says v{}, filename says v{version}",
            m.version
        ));
    }
    if m.abi == 0 || m.min_loader == 0 {
        return Err(format!(
            "Invalid ASE manifest ABI/min_loader in {source_label}"
        ));
    }
    if m.note.contains('\n') || m.note.contains('\r') {
        return Err(format!(
            "ASE manifest {source_label} contains newline in note"
        ));
    }
    let expected_sha = m.sha256.trim().to_ascii_lowercase();
    if expected_sha.len() != 64 || !expected_sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!(
            "ASE manifest {source_label} has invalid sha256 field"
        ));
    }
    let sig_bytes = decode_hex_array::<64>(&m.sig).map_err(|_| {
        format!("ASE manifest {source_label} is missing a valid 64-byte Ed25519 signature hex")
    })?;
    let canonical = format!(
        "ark-render-payload-v1\nversion={}\nsha256={}\nsize={}\nabi={}\nmin_loader={}\nbuilt_at={}\nnote={}\n",
        m.version, expected_sha, m.size, m.abi, m.min_loader, m.built_at, m.note,
    );
    let vk = VerifyingKey::from_bytes(pubkey)
        .map_err(|e| format!("Invalid ASE Ed25519 verifying key: {e}"))?;
    let sig = Signature::from_bytes(&sig_bytes);
    vk.verify_strict(canonical.as_bytes(), &sig).map_err(|_| {
        format!(
            "ASE manifest {source_label} Ed25519 signature verification FAILED (not signed by owner key)"
        )
    })?;

    let actual_len = dll_bytes.len() as u64;
    if actual_len != m.size {
        return Err(format!(
            "ASE signed payload size mismatch for {source_label} (manifest {} B, file {} B)",
            m.size, actual_len
        ));
    }
    let actual_sha = sha256_bytes(dll_bytes);
    if actual_sha != expected_sha {
        return Err(format!(
            "ASE signed payload SHA-256 mismatch for {source_label} (manifest {}, file {})",
            expected_sha, actual_sha
        ));
    }
    Ok(())
}

fn verify_signed_ase_pair(
    version: u64,
    dll_path: &Path,
    manifest_path: &Path,
    pubkey: &[u8; 32],
) -> Result<(), String> {
    let raw = fs::read_to_string(manifest_path)
        .map_err(|e| format!("Failed reading ASE manifest {}: {e}", manifest_path.display()))?;
    let dll_bytes = fs::read(dll_path)
        .map_err(|e| format!("Failed reading ASE payload {}: {e}", dll_path.display()))?;
    verify_signed_ase_manifest_and_bytes(
        version,
        &dll_bytes,
        &raw,
        &manifest_path.display().to_string(),
        pubkey,
    )
}

fn find_signed_ase_payload_in_embedded(
    pubkey: &[u8; 32],
) -> Result<Option<SignedAsePayloadBundle>, String> {
    let mut dlls: BTreeMap<u64, &'static EmbeddedPayload> = BTreeMap::new();
    let mut manifests: BTreeMap<u64, &'static EmbeddedPayload> = BTreeMap::new();
    let mut state_entry: Option<&'static EmbeddedPayload> = None;

    for ent in embedded::list_embedded() {
        let norm = ent.rel_path.replace('\\', "/");
        let rest = norm
            .strip_prefix("ase/ark-payload/")
            .or_else(|| norm.strip_prefix("ark-payload/"));
        let Some(fname) = rest else {
            continue;
        };
        if fname.contains('/') {
            continue;
        }
        if let Some(v) = parse_signed_payload_version(fname, ".dll") {
            dlls.insert(v, ent);
        } else if let Some(v) = parse_signed_payload_version(fname, ".manifest.json") {
            manifests.insert(v, ent);
        } else if fname.eq_ignore_ascii_case("state.json") {
            state_entry = Some(ent);
        }
    }

    let highest_pair = dlls
        .iter()
        .rev()
        .find_map(|(&v, &d)| manifests.get(&v).map(|&m| (v, d, m)));

    match highest_pair {
        Some((version, dll_ent, manifest_ent)) => {
            let dll_bytes = embedded::extract_verified(dll_ent)?;
            let manifest_bytes = embedded::extract_verified(manifest_ent)?;
            let manifest_raw = String::from_utf8(manifest_bytes).map_err(|e| {
                format!(
                    "Invalid UTF-8 in embedded ASE manifest {}: {e}",
                    manifest_ent.rel_path
                )
            })?;
            verify_signed_ase_manifest_and_bytes(
                version,
                &dll_bytes,
                &manifest_raw,
                manifest_ent.rel_path,
                pubkey,
            )?;

            let (state_source, state_embedded_rel) = if let Some(st) = state_entry {
                let st_bytes = embedded::extract_verified(st)?;
                let st_raw = String::from_utf8(st_bytes).map_err(|e| {
                    format!("Invalid UTF-8 in embedded {}: {e}", st.rel_path)
                })?;
                let _: serde_json::Value = serde_json::from_str(&st_raw)
                    .map_err(|e| format!("Invalid JSON in embedded {}: {e}", st.rel_path))?;
                (
                    Some(PathBuf::from(format!("embedded://{}", st.rel_path))),
                    Some(st.rel_path.to_string()),
                )
            } else {
                (None, None)
            };

            Ok(Some(SignedAsePayloadBundle {
                version,
                dll_rel_dest: format!("ark-payload/payload-v{version}.dll"),
                dll_source: PathBuf::from(format!("embedded://{}", dll_ent.rel_path)),
                dll_embedded_rel: Some(dll_ent.rel_path.to_string()),
                manifest_rel_dest: format!("ark-payload/payload-v{version}.manifest.json"),
                manifest_source: PathBuf::from(format!("embedded://{}", manifest_ent.rel_path)),
                manifest_embedded_rel: Some(manifest_ent.rel_path.to_string()),
                state_source,
                state_embedded_rel,
            }))
        }
        None if !dlls.is_empty() || !manifests.is_empty() => Err(
            "Incomplete embedded ASE signed payload: expected matching payload-v<N>.dll and payload-v<N>.manifest.json"
                .into(),
        ),
        None => Ok(None),
    }
}

/// Discovers and verifies the highest-version Ed25519-signed ASE `ark-payload/` bundle in `roots`.
/// Returns `Ok(None)` if no `ark-payload/` directory exists (`d3d11.dll` can still fetch over HTTPS).
/// Fails closed (`Err`) if an `ark-payload/` directory exists with incomplete, corrupt, or tampered files.
pub fn find_signed_ase_payload_bundle(
    roots: &[PathBuf],
) -> Result<Option<SignedAsePayloadBundle>, String> {
    let pk = baked_ase_pubkey();
    find_signed_ase_payload_bundle_with_pubkey(roots, &pk)
}

pub fn find_signed_ase_payload_bundle_with_pubkey(
    roots: &[PathBuf],
    pubkey: &[u8; 32],
) -> Result<Option<SignedAsePayloadBundle>, String> {
    for root in roots {
        for rel_dir in ASE_SIGNED_PAYLOAD_DIRS {
            let dir = root.join(rel_dir);
            if !dir.is_dir() {
                continue;
            }
            let entries = fs::read_dir(&dir)
                .map_err(|e| format!("Failed reading {}: {e}", dir.display()))?;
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
                    verify_signed_ase_pair(version, &dll_source, &manifest_source, pubkey)?;

                    let state_candidate = dir.join("state.json");
                    let state_source = if state_candidate.is_file() {
                        verify_against_bundle_checksums(root, &state_candidate)?;
                        let raw_state = fs::read_to_string(&state_candidate).map_err(|e| {
                            format!("Failed reading {}: {e}", state_candidate.display())
                        })?;
                        let _: serde_json::Value = serde_json::from_str(&raw_state).map_err(|e| {
                            format!("Invalid JSON in {}: {e}", state_candidate.display())
                        })?;
                        Some(state_candidate)
                    } else {
                        None
                    };

                    return Ok(Some(SignedAsePayloadBundle {
                        version,
                        dll_rel_dest: format!("ark-payload/payload-v{version}.dll"),
                        dll_source,
                        dll_embedded_rel: None,
                        manifest_rel_dest: format!("ark-payload/payload-v{version}.manifest.json"),
                        manifest_source,
                        manifest_embedded_rel: None,
                        state_source,
                        state_embedded_rel: None,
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

fn use_embedded(override_dir: Option<&Path>) -> bool {
    override_dir.is_none() && embedded::has_embedded_payloads()
}

/// Resolve all required binary artifacts for a single module (`Perf` or `Stream`).
/// Fails closed if any required binary is missing or fails checksum/Ed25519 verification.
pub fn resolve_module_payloads(
    game: Game,
    module: PatchModule,
    override_dir: Option<&Path>,
) -> Result<Vec<ResolvedPayloadFile>, String> {
    resolve_module_payloads_with_pubkey(game, module, override_dir, None)
}

pub fn resolve_module_payloads_with_pubkey(
    game: Game,
    module: PatchModule,
    override_dir: Option<&Path>,
    ase_pubkey_override: Option<&[u8; 32]>,
) -> Result<Vec<ResolvedPayloadFile>, String> {
    let pubkey = ase_pubkey_override.copied().unwrap_or_else(baked_ase_pubkey);
    let embedded_mode = use_embedded(override_dir);
    let roots = if embedded_mode {
        Vec::new()
    } else {
        payload_search_roots(override_dir)
    };
    let mut out = Vec::new();
    let mut missing = Vec::new();

    let push_found = |out: &mut Vec<ResolvedPayloadFile>,
                      dest_filename: &str,
                      shared_loader: bool,
                      embedded_mode: bool,
                      roots: &[PathBuf]|
     -> Result<bool, String> {
        if embedded_mode {
            if let Some(ent) = find_embedded_artifact(game, dest_filename) {
                // Preflight verification before any file is touched on disk.
                let _ = embedded::extract_verified(ent)?;
                out.push(ResolvedPayloadFile {
                    dest_filename: dest_filename.to_string(),
                    source_path: PathBuf::from(format!("embedded://{}", ent.rel_path)),
                    shared_loader,
                    embedded_rel_path: Some(ent.rel_path.to_string()),
                });
                return Ok(true);
            }
            return Ok(false);
        }
        if let Some(src) = find_artifact(roots, game, dest_filename)? {
            out.push(ResolvedPayloadFile {
                dest_filename: dest_filename.to_string(),
                source_path: src,
                shared_loader,
                embedded_rel_path: None,
            });
            return Ok(true);
        }
        Ok(false)
    };

    // Both modules share the ref-counted proxy loader DLL so either module works 100% standalone.
    let loader_name = game.loader_dll_name();
    if !push_found(&mut out, loader_name, true, embedded_mode, &roots)? {
        missing.push(loader_name.to_string());
    }

    // ASE: both `Perf` and `Stream` run inside the Ed25519-signed `ark-payload/payload-vN.{dll,manifest.json}`
    // verified by `d3d11.dll` (`ark-loader`), gated by `ark-stream.json` (`perf_hooks_enabled` / `stream_enabled`).
    // Never stage a bare unsigned `Win64/ark_payload.dll`.
    if game == Game::Ase {
        let signed_opt = if embedded_mode {
            find_signed_ase_payload_in_embedded(&pubkey)?
        } else {
            find_signed_ase_payload_bundle_with_pubkey(&roots, &pubkey)?
        };
        if let Some(signed) = signed_opt {
            out.push(ResolvedPayloadFile {
                dest_filename: signed.dll_rel_dest,
                source_path: signed.dll_source,
                shared_loader: true,
                embedded_rel_path: signed.dll_embedded_rel,
            });
            out.push(ResolvedPayloadFile {
                dest_filename: signed.manifest_rel_dest,
                source_path: signed.manifest_source,
                shared_loader: true,
                embedded_rel_path: signed.manifest_embedded_rel,
            });
            if let Some(state_src) = signed.state_source {
                out.push(ResolvedPayloadFile {
                    dest_filename: "ark-payload/state.json".to_string(),
                    source_path: state_src,
                    shared_loader: true,
                    embedded_rel_path: signed.state_embedded_rel,
                });
            }
        }
    }

    match module {
        PatchModule::Perf => {
            if let Some(payload_name) = game.perf_payload_dll_name() {
                if !push_found(&mut out, payload_name, false, embedded_mode, &roots)? {
                    missing.push(payload_name.to_string());
                }
            }
        }
        PatchModule::Stream => {
            if let Some(sidecar) = game.stream_sidecar_exe_name() {
                if !push_found(&mut out, sidecar, false, embedded_mode, &roots)? {
                    missing.push(sidecar.to_string());
                }
            } else {
                let _ = push_found(&mut out, "ark-stream.exe", false, embedded_mode, &roots)?;
            }

            if let Some(sym_bin) = game.stream_symbols_bin_name() {
                if !push_found(&mut out, sym_bin, false, embedded_mode, &roots)? {
                    missing.push(sym_bin.to_string());
                }
            }
        }
    }

    if !missing.is_empty() {
        let searched = if embedded_mode {
            "embedded OpenARK.exe payloads".to_string()
        } else {
            roots
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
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
    probe_payload_availability_with_pubkey(game, override_dir, None)
}

pub fn probe_payload_availability_with_pubkey(
    game: Game,
    override_dir: Option<&Path>,
    ase_pubkey_override: Option<&[u8; 32]>,
) -> PayloadAvailability {
    let pubkey = ase_pubkey_override.copied().unwrap_or_else(baked_ase_pubkey);
    let embedded_mode = use_embedded(override_dir);
    let roots = if embedded_mode {
        Vec::new()
    } else {
        payload_search_roots(override_dir)
    };
    let mut missing_perf = Vec::new();
    let mut missing_stream = Vec::new();

    let has_item = |dest: &str| -> bool {
        if embedded_mode {
            find_embedded_artifact(game, dest).is_some()
        } else {
            find_artifact(&roots, game, dest).ok().flatten().is_some()
        }
    };

    if !has_item(game.loader_dll_name()) {
        missing_perf.push(game.loader_dll_name().to_string());
        missing_stream.push(game.loader_dll_name().to_string());
    }
    if game == Game::Ase {
        let ase_res = if embedded_mode {
            find_signed_ase_payload_in_embedded(&pubkey)
        } else {
            find_signed_ase_payload_bundle_with_pubkey(&roots, &pubkey)
        };
        if let Err(err) = ase_res {
            missing_perf.push(err.clone());
            missing_stream.push(err);
        }
    }
    if let Some(perf_dll) = game.perf_payload_dll_name() {
        if !has_item(perf_dll) {
            missing_perf.push(perf_dll.to_string());
        }
    }
    if let Some(sidecar) = game.stream_sidecar_exe_name() {
        if !has_item(sidecar) {
            missing_stream.push(sidecar.to_string());
        }
    }
    if let Some(sym_bin) = game.stream_symbols_bin_name() {
        if !has_item(sym_bin) {
            missing_stream.push(sym_bin.to_string());
        }
    }

    PayloadAvailability {
        perf_ready: missing_perf.is_empty(),
        stream_ready: missing_stream.is_empty(),
        missing_perf,
        missing_stream,
        search_roots: roots,
        embedded: embedded_mode,
    }
}

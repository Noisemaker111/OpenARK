// payloads.rs — Resolves signed loader, performance payload, ASE Ed25519-signed `ark-payload/` bundle, compact `ark_symbols.bin`, and streaming sidecar artifacts with fail-closed SHA-256 verification.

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
    /// Informational only: the shared Vulkan pipeline DLL is present in the payload roots.
    /// Safe-mode installs stage it when present but never require it; only the ASA
    /// real-shader cutover opt-in fails closed without it.
    pub vk_pipeline_ready: bool,
    /// Informational only for ASA: `ark_renderer_host.dll` is present in the payload roots.
    /// ASA Perf stages it when present; only the `--cutover` opt-in fails closed without it.
    /// Always `false` for ASE, which never uses the renderer host.
    pub renderer_host_ready: bool,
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
        (Game::Asa, "ark_renderer_host.dll") => vec![
            "asa/ark_renderer_host.dll",
            "ark_renderer_host.dll",
            "target/release/ark_renderer_host.dll",
            "target/x86_64-pc-windows-msvc/release/ark_renderer_host.dll",
            "crates/ark-renderer-host/target/release/ark_renderer_host.dll",
            "crates/ark-renderer-host/target/x86_64-pc-windows-msvc/release/ark_renderer_host.dll",
            "../crates/ark-renderer-host/target/release/ark_renderer_host.dll",
            "../target/release/ark_renderer_host.dll",
        ],
        (Game::Asa, "ark_vk_pipeline.dll") => vec![
            "asa/ark_vk_pipeline.dll",
            "ark_vk_pipeline.dll",
            "crates/ark-vk-pipeline/target/x86_64-pc-windows-msvc/release/ark_vk_pipeline.dll",
            "crates/ark-vk-pipeline/target/release/ark_vk_pipeline.dll",
            "../crates/ark-vk-pipeline/target/release/ark_vk_pipeline.dll",
        ],
        (Game::Ase, "ark_vk_pipeline.dll") => vec![
            "ase/ark_vk_pipeline.dll",
            "ark_vk_pipeline.dll",
            "crates/ark-vk-pipeline/target/x86_64-pc-windows-msvc/release/ark_vk_pipeline.dll",
            "crates/ark-vk-pipeline/target/release/ark_vk_pipeline.dll",
            "../crates/ark-vk-pipeline/target/release/ark_vk_pipeline.dll",
            "../ark-render/target/vps/ark_vk_pipeline.dll",
            "../ark-render/target/release/ark_vk_pipeline.dll",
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

/// Strict fail-closed validation of an ASE signed payload manifest + DLL pair before staging.
fn verify_signed_ase_pair(
    version: u64,
    dll_path: &Path,
    manifest_path: &Path,
) -> Result<(), String> {
    let raw = fs::read_to_string(manifest_path)
        .map_err(|e| format!("Failed reading ASE manifest {}: {e}", manifest_path.display()))?;
    let m: SignedAseManifestJson = serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid ASE manifest JSON {}: {e}", manifest_path.display()))?;

    if m.version != version {
        return Err(format!(
            "ASE manifest version mismatch in {}: manifest says v{}, filename says v{version}",
            manifest_path.display(),
            m.version
        ));
    }
    if m.abi == 0 || m.min_loader == 0 {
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
    Ok(())
}

/// Discovers and verifies the highest-version Ed25519-signed ASE `ark-payload/` bundle in `roots`.
/// Returns `Ok(None)` if no `ark-payload/` directory exists (`d3d11.dll` can still fetch over HTTPS).
/// Fails closed (`Err`) if an `ark-payload/` directory exists with incomplete, corrupt, or tampered files.
pub fn find_signed_ase_payload_bundle(
    roots: &[PathBuf],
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
                    verify_signed_ase_pair(version, &dll_source, &manifest_source)?;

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

/// Resolve all required binary artifacts for a single module (`Perf` or `Stream`).
/// Fails closed if any required binary is missing or fails checksum/manifest verification.
pub fn resolve_module_payloads(
    game: Game,
    module: PatchModule,
    override_dir: Option<&Path>,
) -> Result<Vec<ResolvedPayloadFile>, String> {
    resolve_module_payloads_with_options(game, module, override_dir, false)
}

/// Explicit requirements for [`resolve_module_payloads_with_cutover_options`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModulePayloadOptions {
    /// Fail closed when the shared Vulkan pipeline DLL is missing (cutover only).
    pub require_vk_pipeline: bool,
    /// Fail closed when the ASA renderer-host DLL is missing (cutover only).
    pub require_renderer_host: bool,
}

/// Like [`resolve_module_payloads`], with an explicit requirement on the shared Vulkan
/// pipeline DLL and the ASA renderer-host DLL. Only the ASA cutover opt-in
/// (`--cutover` / `--real-shader-cutover`) sets these (fail closed when a bundled DLL is
/// missing); every safe-mode install stages each only when present.
pub fn resolve_module_payloads_with_options(
    game: Game,
    module: PatchModule,
    override_dir: Option<&Path>,
    require_vk_pipeline: bool,
) -> Result<Vec<ResolvedPayloadFile>, String> {
    resolve_module_payloads_with_cutover_options(
        game,
        module,
        override_dir,
        ModulePayloadOptions {
            require_vk_pipeline,
            require_renderer_host: require_vk_pipeline,
        },
    )
}

/// Resolve with explicit cutover requirements for the Vulkan pipeline and renderer-host DLLs.
pub fn resolve_module_payloads_with_cutover_options(
    game: Game,
    module: PatchModule,
    override_dir: Option<&Path>,
    options: ModulePayloadOptions,
) -> Result<Vec<ResolvedPayloadFile>, String> {
    let require_vk_pipeline = options.require_vk_pipeline;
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

    // ASE: both `Perf` and `Stream` run inside the Ed25519-signed `ark-payload/payload-vN.{dll,manifest.json}`
    // verified by `d3d11.dll` (`ark-loader`), gated by `ark-stream.json` (`perf_hooks_enabled` / `stream_enabled`).
    // Never stage a bare unsigned `Win64/ark_payload.dll`.
    if game == Game::Ase {
        if let Some(signed) = find_signed_ase_payload_bundle(&roots)? {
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
    }

    // Shared real-shader Vulkan pipeline DLL: staged reversibly whenever bundled for the
    // modules that use it (see `Game::stages_vk_pipeline`). Safe mode never requires it;
    // the ASA cutover opt-in fails closed without it.
    if game.stages_vk_pipeline(module) {
        let vk_name = game.vk_pipeline_dll_name();
        match find_artifact(&roots, game, vk_name)? {
            Some(src) => out.push(ResolvedPayloadFile {
                dest_filename: vk_name.to_string(),
                source_path: src,
                shared_loader: true,
            }),
            None if require_vk_pipeline => missing.push(vk_name.to_string()),
            None => {}
        }
    }

    // ASA renderer-host DLL (`ark_renderer_host.dll`): staged reversibly for ASA Perf
    // whenever bundled (see `Game::stages_renderer_host`); NEVER for ASA Stream (perf
    // hooks off) or ASE. Safe mode never requires it; the `--cutover` opt-in fails
    // closed without it. Ref-counted via the existing receipt (`shared_loader = true`
    // so a later Stream/Perf owner change can never orphan it — uninstall removes it).
    if game.stages_renderer_host(module) {
        if let Some(host_name) = game.renderer_host_dll_name() {
            match find_artifact(&roots, game, host_name)? {
                Some(src) => out.push(ResolvedPayloadFile {
                    dest_filename: host_name.to_string(),
                    source_path: src,
                    shared_loader: true,
                }),
                None if options.require_renderer_host => missing.push(host_name.to_string()),
                None => {}
            }
        }
    }

    match module {
        PatchModule::Perf => {
            if let Some(payload_name) = game.perf_payload_dll_name() {
                match find_artifact(&roots, game, payload_name)? {
                    Some(src) => out.push(ResolvedPayloadFile {
                        dest_filename: payload_name.to_string(),
                        source_path: src,
                        shared_loader: false,
                    }),
                    None => missing.push(payload_name.to_string()),
                }
            }
        }
        PatchModule::Stream => {
            if let Some(sidecar) = game.stream_sidecar_exe_name() {
                match find_artifact(&roots, game, sidecar)? {
                    Some(src) => out.push(ResolvedPayloadFile {
                        dest_filename: sidecar.to_string(),
                        source_path: src,
                        shared_loader: false,
                    }),
                    None => missing.push(sidecar.to_string()),
                }
            } else if let Some(src) = find_artifact(&roots, game, "ark-stream.exe")? {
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
    if game == Game::Ase {
        if let Err(err) = find_signed_ase_payload_bundle(&roots) {
            missing_perf.push(err.clone());
            missing_stream.push(err);
        }
    }
    if let Some(perf_dll) = game.perf_payload_dll_name() {
        if find_artifact(&roots, game, perf_dll).ok().flatten().is_none() {
            missing_perf.push(perf_dll.to_string());
        }
    }
    if let Some(sidecar) = game.stream_sidecar_exe_name() {
        if find_artifact(&roots, game, sidecar).ok().flatten().is_none() {
            missing_stream.push(sidecar.to_string());
        }
    }
    if let Some(sym_bin) = game.stream_symbols_bin_name() {
        if find_artifact(&roots, game, sym_bin).ok().flatten().is_none() {
            missing_stream.push(sym_bin.to_string());
        }
    }

    let vk_pipeline_ready = find_artifact(&roots, game, game.vk_pipeline_dll_name())
        .ok()
        .flatten()
        .is_some();

    let renderer_host_ready = match game.renderer_host_dll_name() {
        Some(host_name) => find_artifact(&roots, game, host_name)
            .ok()
            .flatten()
            .is_some(),
        None => false,
    };

    PayloadAvailability {
        perf_ready: missing_perf.is_empty(),
        stream_ready: missing_stream.is_empty(),
        missing_perf,
        missing_stream,
        vk_pipeline_ready,
        renderer_host_ready,
        search_roots: roots,
    }
}

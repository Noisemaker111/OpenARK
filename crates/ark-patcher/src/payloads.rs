// payloads.rs — Resolves signed loader, performance payload, and streaming sidecar artifacts from bundle or dev workspace with optional SHA-256 verification.

use crate::game::{Game, PatchModule};
use crate::manifest::sha256_file;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPayloadFile {
    /// Target filename inside `<game_dir>\ShooterGame\Binaries\Win64\`.
    pub dest_filename: String,
    /// Absolute path to the source artifact on disk.
    pub source_path: PathBuf,
    /// True if shared across `Perf` and `Stream` (ref-counted loader DLL).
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
            "target/release/d3d11.dll",
            "../ark-render/target/release/d3d11.dll",
        ],
        (Game::Ase, "ark_payload.dll") => vec![
            "ase/ark_payload.dll",
            "ark_payload.dll",
            "target/release/ark_payload.dll",
            "../ark-render/target/release/ark_payload.dll",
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
fn verify_against_bundle_checksums(root: &Path, candidate: &Path) -> Result<(), String> {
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

/// Resolve all required binary artifacts for a single module (`Perf` or `Stream`).
/// Fails closed if any required binary is missing or fails checksum verification.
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

    match module {
        PatchModule::Perf => {
            let payload_name = game.perf_payload_dll_name();
            match find_artifact(&roots, game, payload_name)? {
                Some(src) => out.push(ResolvedPayloadFile {
                    dest_filename: payload_name.to_string(),
                    source_path: src,
                    shared_loader: false,
                }),
                None => missing.push(payload_name.to_string()),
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
    if find_artifact(&roots, game, game.perf_payload_dll_name())
        .ok()
        .flatten()
        .is_none()
    {
        missing_perf.push(game.perf_payload_dll_name().to_string());
    }
    if let Some(sidecar) = game.stream_sidecar_exe_name() {
        if find_artifact(&roots, game, sidecar).ok().flatten().is_none() {
            missing_stream.push(sidecar.to_string());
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

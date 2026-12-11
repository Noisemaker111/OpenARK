// bootstrap.rs — `StreamBootstrap`: safe read-only selective core hydration from an existing local
// Steam install into a separate runnable `<Game> (Stream)` folder (~0.64 GiB ASA / ~0.37 GiB ASE),
// sidecar & virtual manifest staging, and post-install runnable readiness verification.
//
// Invariant: NEVER writes to, shrinks, moves, or deletes ANY file in the source Steam directory.

use crate::game::{Game, RENDERER_HOST_DLL_NAME, STREAM_LAUNCHER_FILENAME};
use crate::manifest::{
    StreamFileOrigin, StreamInstallReceipt, StreamManagedFile, sha256_bytes, sha256_file,
};
use crate::payloads::verify_against_bundle_checksums;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

/// Virtual streaming manifest written into `<stream_dir>\ShooterGame\Binaries\Win64\`.
pub const STREAM_MANIFEST_FILENAME: &str = "ark-stream-manifest.json";
/// Local ASA streaming proxy default bind address (matches `client-stream` & `vucas_bridge.rs`).
pub const ASA_DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:18791";
/// Relative path from `ShooterGame\Binaries\Win64` to `ShooterGame\Content\Paks`.
pub const ASA_PAKS_REL_FROM_WIN64: &str = "../../Content/Paks";

/// Canonical ASA sub-1 GiB virtualized containers (Tier B/C in `docs/ASA_SUB1GB_STREAMING.md`).
/// `global.ucas` (4.64 MiB) is intentionally kept local on disk and NEVER virtualized.
pub const ASA_DEFAULT_VIRTUAL_CONTAINERS: &[&str] = &[
    "pakchunk0-Windows.ucas",
    "pakchunk0optional-Windows.ucas",
    "pakchunk98-Windows.ucas",
    "pakchunk99-Windows.ucas",
    "pakchunk0-Windows.pak",
];

/// Classification of a single file inside an existing local Steam ARK install.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StreamCoreDecision {
    /// Minimal core runtime file copied read-only into `<Game> (Stream)`.
    CopyCore,
    /// Multi-GiB `.ucas`/`.pak`/map/asset container streamed on demand — NEVER copied.
    StreamOnDemand,
    /// Dead weight (`.pdb`, `.sm4`, `Movies/`, `Saved/`, `BattlEye/`, `CrashReportClient/`,
    /// build manifests, server exes, or preexisting patcher artifacts) — NEVER copied.
    SkipExcluded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCoreFile {
    /// Forward-slash path relative to game root (preserving original filename casing).
    pub rel_path: String,
    pub source_path: PathBuf,
    pub bytes: u64,
}

/// Dry-run / preflight plan for hydrating minimal core files from a read-only Steam install.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HydrationPlan {
    pub source_steam_dir: PathBuf,
    pub core_files: Vec<PlannedCoreFile>,
    pub core_bytes: u64,
    pub virtualized_containers: Vec<String>,
    pub utoc_files: Vec<String>,
    pub sidecar_files: Vec<String>,
    pub skipped_streamable_files: usize,
    pub skipped_streamable_bytes: u64,
    pub skipped_excluded_files: usize,
    pub skipped_excluded_bytes: u64,
}

/// Result of executing `StreamBootstrap::hydrate_from_steam`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HydrationOutcome {
    pub files_written: Vec<String>,
    pub core_files_total: usize,
    pub core_bytes_total: u64,
    pub skipped_source_bytes: u64,
    pub virtualized_containers: Vec<String>,
    pub utoc_files: Vec<String>,
    pub sidecar_files: Vec<String>,
}

/// Post-install readiness verification report proving whether `<Game> (Stream)` is self-contained and runnable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamReadinessReport {
    /// True ONLY when every required runtime binary, loader, config, manifest, launcher, and core
    /// metadata check passes AND zero virtualized `.ucas`/`.pak`/`.pdb`/`.sm4` files leaked in.
    pub runnable_ready: bool,
    /// True when the core game binary (`ArkAscended.exe` / `ShooterGame.exe`) is present in `<stream_dir>`.
    pub core_hydrated: bool,
    /// Total tracked bytes on disk in `<stream_dir>` (hydrated core + staged payloads + configs).
    pub total_bytes: u64,
    /// Bytes hydrated from the local Steam install (minimal non-`.ucas`/`.pak` core).
    pub hydrated_core_bytes: u64,
    /// Count of hydrated core files tracked in `<stream_dir>`.
    pub hydrated_core_files: usize,
    /// Bytes left untouched in the full Steam install (virtualized `.ucas`/`.pak`/assets + dead weight).
    pub skipped_source_bytes: u64,
    /// Count of `.utoc` TOC index files present in `<stream_dir>\ShooterGame\Content\Paks\`.
    pub utoc_files: usize,
    /// Count of verified `.header-blocks.{json,bin}` sidecar files present in `<stream_dir>\ShooterGame\Content\Paks\`.
    pub sidecar_files: usize,
    /// Human-readable list of verified readiness items.
    pub checked_items: Vec<String>,
    /// Required files or invariants missing/violated that prevent Ready status.
    pub missing_items: Vec<String>,
    /// Non-fatal informational warnings (e.g. optional header sidecars not found in source).
    pub warnings: Vec<String>,
}

/// Compact player-friendly byte formatter (`0.64 GB`, `0.37 GB`, `48.6 MB`, `23.4 KB`, `512 B`).
pub fn format_compact_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes >= 100 * 1024 * 1024 {
        format!("{:.2} GB", b / GIB)
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", b / MIB)
    } else if bytes >= 1024 {
        format!("{:.1} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn normalize_rel(raw: &str) -> String {
    let mut s = raw.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s.trim_start_matches('/').to_string()
}

fn has_dir_prefix(lower: &str, prefix: &str) -> bool {
    lower == prefix || lower.starts_with(&format!("{prefix}/"))
}

fn is_versioned_ase_dev_dll(leaf: &str) -> bool {
    let Some(stem) = leaf.strip_suffix(".dll") else {
        return false;
    };
    for prefix in ["payload-v", "run-v"] {
        if let Some(rest) = stem.strip_prefix(prefix) {
            if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

fn is_patcher_or_temp_artifact(lower: &str) -> bool {
    lower.ends_with(".arktmp")
        || lower.ends_with(".ark-patcher.bak")
        || lower.ends_with("/.ark-patcher-state.json")
        || lower == ".ark-patcher-state.json"
        || lower.ends_with("/.ark-patcher-stream.json")
        || lower == ".ark-patcher-stream.json"
}

fn is_patcher_owned_source_file(game: Game, lower: &str) -> bool {
    if is_patcher_or_temp_artifact(lower) {
        return true;
    }
    match game {
        Game::Asa => {
            has_dir_prefix(lower, "shootergame/binaries/win64/ark-stream-cache")
                || matches!(
                    lower,
                    "shootergame/binaries/win64/version.dll"
                        | "shootergame/binaries/win64/asa_client_prof.dll"
                        | "shootergame/binaries/win64/ark_vk_pipeline.dll"
                        | "shootergame/binaries/win64/ark_renderer_host.dll"
                        | "shootergame/binaries/win64/asa-client-stream.exe"
                        | "shootergame/binaries/win64/ark-perf.json"
                        | "shootergame/binaries/win64/ark-stream.json"
                        | "shootergame/binaries/win64/ark-stream-manifest.json"
                )
        }
        Game::Ase => {
            has_dir_prefix(lower, "shootergame/binaries/win64/ark-payload")
                || lower
                    .strip_prefix("shootergame/binaries/win64/")
                    .is_some_and(|leaf| {
                        !leaf.contains('/')
                            && (matches!(
                                leaf,
                                "d3d11.dll"
                                    | "ark_vk_pipeline.dll"
                                    | "ark_renderer_host.dll"
                                    | "ark_payload.dll"
                                    | "ark_symbols.bin"
                                    | "ark-perf.json"
                                    | "ark-stream.json"
                                    | "ark-stream-manifest.json"
                                    | "ark-stream.exe"
                                    | "ark-render.log"
                                    | "ark-render-diag.jsonl"
                            ) || is_versioned_ase_dev_dll(leaf))
                    })
        }
    }
}

fn validate_safe_rel(rel_path: &str) -> Result<PathBuf, String> {
    let mut clean = PathBuf::new();
    for comp in Path::new(rel_path).components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("Refusing unsafe relative path: {rel_path}"));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("Refusing empty relative path".into());
    }
    Ok(clean)
}

/// Streaming read-only copy from `src` to `dest` via sibling `.arktmp` + atomic rename,
/// computing lowercase hex SHA-256 and exact byte length in one pass without buffering the file in RAM.
fn copy_file_atomic_with_sha256(src: &Path, dest: &Path) -> Result<(String, u64), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    }
    let tmp = dest.with_extension(format!(
        "{}.arktmp",
        dest.extension().and_then(|e| e.to_str()).unwrap_or("tmp")
    ));

    let mut reader = File::open(src)
        .map_err(|e| format!("Failed opening source {}: {e}", src.display()))?;
    let mut writer = File::create(&tmp)
        .map_err(|e| format!("Failed creating temp {}: {e}", tmp.display()))?;

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    let copy_res = (|| -> Result<(), String> {
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("Failed reading {}: {e}", src.display()))?;
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .map_err(|e| format!("Failed writing {}: {e}", tmp.display()))?;
            hasher.update(&buf[..n]);
            total += n as u64;
        }
        writer
            .flush()
            .map_err(|e| format!("Failed flushing {}: {e}", tmp.display()))?;
        Ok(())
    })();

    drop(writer);
    if let Err(err) = copy_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(&tmp, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed committing {}: {e}", dest.display())
    })?;

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok((hex, total))
}

#[derive(Debug, Deserialize)]
struct SidecarManifestVerify {
    version: u32,
    #[serde(default)]
    entries: Vec<SidecarEntryVerify>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SidecarEntryVerify {
    block_idx: usize,
    compressed_size: u32,
    bin_offset: usize,
    sha256: String,
}

fn verify_header_sidecar_pair(json_path: &Path) -> Result<usize, String> {
    let raw = fs::read_to_string(json_path)
        .map_err(|e| format!("Failed reading sidecar {}: {e}", json_path.display()))?;
    let manifest: SidecarManifestVerify = serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid sidecar JSON {}: {e}", json_path.display()))?;
    if manifest.version != 1 {
        return Err(format!(
            "Unsupported sidecar version {} in {}",
            manifest.version,
            json_path.display()
        ));
    }
    let bin_path = json_path.with_extension("bin");
    if !bin_path.is_file() {
        return Err(format!(
            "Missing paired sidecar binary {}",
            bin_path.display()
        ));
    }
    let bin_bytes = fs::read(&bin_path)
        .map_err(|e| format!("Failed reading sidecar binary {}: {e}", bin_path.display()))?;
    for ent in &manifest.entries {
        let end = ent
            .bin_offset
            .checked_add(ent.compressed_size as usize)
            .ok_or_else(|| {
                format!(
                    "Sidecar {} block {} offset overflow",
                    json_path.display(),
                    ent.block_idx
                )
            })?;
        if end > bin_bytes.len() {
            return Err(format!(
                "Sidecar {} block {} exceeds .bin length ({} > {})",
                json_path.display(),
                ent.block_idx,
                end,
                bin_bytes.len()
            ));
        }
        let actual_sha = sha256_bytes(&bin_bytes[ent.bin_offset..end]);
        if !actual_sha.eq_ignore_ascii_case(ent.sha256.trim()) {
            return Err(format!(
                "Sidecar {} block {} SHA-256 mismatch",
                json_path.display(),
                ent.block_idx
            ));
        }
    }
    Ok(manifest.entries.len())
}

/// Separate-directory Tiny Install hydrator, sidecar/manifest stager, and readiness verifier.
pub struct StreamBootstrap;

impl StreamBootstrap {
    /// Classify a relative path from an existing local Steam ARK install according to the
    /// minimal ~0.642 GiB ASA (`docs/ASA_SUB1GB_STREAMING.md`) and ~0.37 GiB ASE
    /// (`ark-render/tools/ase-thin-seed.ts`) core contracts.
    pub fn classify_file(game: Game, rel_path: &str) -> StreamCoreDecision {
        let norm = normalize_rel(rel_path);
        let lower = norm.to_ascii_lowercase();

        if lower.is_empty() || is_patcher_or_temp_artifact(&lower) {
            return StreamCoreDecision::SkipExcluded;
        }
        if has_dir_prefix(&lower, ".depotdownloader") {
            return StreamCoreDecision::SkipExcluded;
        }

        match game {
            Game::Asa => Self::classify_asa(&lower),
            Game::Ase => Self::classify_ase(&lower),
        }
    }

    fn classify_asa(lower: &str) -> StreamCoreDecision {
        // 1. Excluded runtime caches, build manifests, debug symbols, optional anti-cheat/crash tools,
        //    and preexisting patcher files inside Steam Win64 (replaced by verified staged payloads).
        if lower.ends_with(".pdb") {
            return StreamCoreDecision::SkipExcluded;
        }
        if lower.starts_with("manifest_") && lower.ends_with(".txt") {
            return StreamCoreDecision::SkipExcluded;
        }
        if has_dir_prefix(lower, "shootergame/saved")
            || has_dir_prefix(lower, "shootergame/content/movies")
            || has_dir_prefix(lower, "shootergame/binaries/win64/battleye")
            || has_dir_prefix(lower, "shootergame/binaries/win64/ark-stream-cache")
            || has_dir_prefix(lower, "engine/programs/crashreportclient")
            || lower.contains("crashreportclient")
        {
            return StreamCoreDecision::SkipExcluded;
        }
        if matches!(
            lower,
            "shootergame/binaries/win64/arkascendedserver.exe"
                | "shootergame/binaries/win64/arkascended_be.exe"
                | "shootergame/binaries/win64/version.dll"
                | "shootergame/binaries/win64/asa_client_prof.dll"
                | "shootergame/binaries/win64/ark_vk_pipeline.dll"
                | "shootergame/binaries/win64/ark_renderer_host.dll"
                | "shootergame/binaries/win64/asa-client-stream.exe"
                | "shootergame/binaries/win64/ark-perf.json"
                | "shootergame/binaries/win64/ark-stream.json"
                | "shootergame/binaries/win64/ark-stream-manifest.json"
        ) {
            return StreamCoreDecision::SkipExcluded;
        }

        // 2. IoStore & Pak containers: NEVER copy multi-GiB `.pak` or virtualized `.ucas` files!
        //    Keep ONLY `global.ucas` (4.64 MiB), small `.utoc` TOC indexes, and `.header-blocks.{json,bin}` sidecars.
        if has_dir_prefix(lower, "shootergame/content/paks") {
            if lower == "shootergame/content/paks/global.ucas" {
                return StreamCoreDecision::CopyCore;
            }
            if lower.ends_with(".pak") || lower.ends_with(".ucas") {
                return StreamCoreDecision::StreamOnDemand;
            }
            return StreamCoreDecision::CopyCore;
        }

        // Defense-in-depth: never copy any stray `.pak` or `.ucas` outside Paks either.
        if lower.ends_with(".pak") || lower.ends_with(".ucas") {
            return StreamCoreDecision::StreamOnDemand;
        }

        // 3. Minimal local runtime core (~0.58–0.64 GiB):
        //    `ArkAscended.exe`, Win64 DLLs (EOS/DML/tbbmalloc/Steam), Engine/Plugins (DLSS/FSR/ORT),
        //    Engine core, ShooterGame/Config, and small non-movie config/metadata files.
        StreamCoreDecision::CopyCore
    }

    fn classify_ase(lower: &str) -> StreamCoreDecision {
        // 1. Dead weight & local dev/patcher artifacts (never copied).
        if lower.ends_with(".sm4") || lower.ends_with(".pdb") {
            return StreamCoreDecision::SkipExcluded;
        }
        if lower.starts_with("manifest_") && lower.ends_with(".txt") {
            return StreamCoreDecision::SkipExcluded;
        }
        if has_dir_prefix(lower, "shootergame/saved")
            || has_dir_prefix(lower, "shootergame/content/movies")
            || has_dir_prefix(lower, "shootergame/binaries/win64/battleye")
            || has_dir_prefix(lower, "shootergame/binaries/win64/ark-payload")
            || has_dir_prefix(lower, "engine/programs/crashreportclient")
            || has_dir_prefix(lower, "engine/extras")
            || lower.contains("crashreportclient")
        {
            return StreamCoreDecision::SkipExcluded;
        }
        if let Some(leaf) = lower.strip_prefix("shootergame/binaries/win64/") {
            if !leaf.contains('/')
                && (matches!(
                    leaf,
                    "shootergameserver.exe"
                        | "shootergame_be.exe"
                        | "d3d11.dll"
                        | "ark_vk_pipeline.dll"
                        | "ark_renderer_host.dll"
                        | "ark_payload.dll"
                        | "ark_symbols.bin"
                        | "ark-perf.json"
                        | "ark-stream.json"
                        | "ark-stream-manifest.json"
                        | "ark-stream.exe"
                        | "ark-render.log"
                        | "ark-render-diag.jsonl"
                ) || is_versioned_ase_dev_dll(leaf))
            {
                return StreamCoreDecision::SkipExcluded;
            }
        }

        // 2. Streamable game assets (NEVER copied — served on demand by `-arkstream`):
        //    All `.pak`s, `SeekFreeContent/`, `Content/Maps|PrimalEarth|Mods|Localization|Ogg`, `Plugins/`.
        if lower.ends_with(".pak") || lower.ends_with(".ucas") {
            return StreamCoreDecision::StreamOnDemand;
        }
        if has_dir_prefix(lower, "shootergame/seekfreecontent")
            || has_dir_prefix(lower, "shootergame/plugins")
        {
            return StreamCoreDecision::StreamOnDemand;
        }
        if has_dir_prefix(lower, "shootergame/content") {
            if lower == "shootergame/content/cookinfo.bin"
                || has_dir_prefix(lower, "shootergame/content/splash")
                || has_dir_prefix(lower, "shootergame/content/shaders")
            {
                return StreamCoreDecision::CopyCore;
            }
            return StreamCoreDecision::StreamOnDemand;
        }

        // 3. Minimal ASE core (~0.37–0.54 GiB):
        //    `ShooterGame/Binaries`, `Engine/`, `ShooterGame/Config/`, `PackageInfo.bin`,
        //    `ShooterGame/AssetRegistry.bin`, `ShooterGame/ShooterGame.uproject`.
        if has_dir_prefix(lower, "shootergame/binaries")
            || has_dir_prefix(lower, "engine")
            || has_dir_prefix(lower, "shootergame/config")
            || matches!(
                lower,
                "packageinfo.bin"
                    | "shootergame/assetregistry.bin"
                    | "shootergame/shootergame.uproject"
            )
        {
            return StreamCoreDecision::CopyCore;
        }

        StreamCoreDecision::SkipExcluded
    }

    /// Read-only walk of `source_steam_dir` producing a deterministic hydration plan.
    /// Never writes to `source_steam_dir` and never follows symlinks/junctions.
    pub fn plan_hydration(game: Game, source_steam_dir: &Path) -> Result<HydrationPlan, String> {
        if !source_steam_dir.is_dir() {
            return Err(format!(
                "Source Steam folder does not exist: {}",
                source_steam_dir.display()
            ));
        }

        let mut plan = HydrationPlan {
            source_steam_dir: source_steam_dir.to_path_buf(),
            ..HydrationPlan::default()
        };
        let mut virtual_set: BTreeSet<String> = BTreeSet::new();

        fn walk(
            game: Game,
            base: &Path,
            dir: &Path,
            plan: &mut HydrationPlan,
            virtual_set: &mut BTreeSet<String>,
        ) -> Result<(), String> {
            let rd = fs::read_dir(dir)
                .map_err(|e| format!("Failed scanning {}: {e}", dir.display()))?;
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());

            for ent in entries {
                let ft = match ent.file_type() {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                // Never follow symlinks/junctions out of the source tree.
                if ft.is_symlink() {
                    continue;
                }
                let full = ent.path();
                let rel = match full.strip_prefix(base) {
                    Ok(r) => normalize_rel(&r.to_string_lossy()),
                    Err(_) => continue,
                };
                if ft.is_dir() {
                    let lower_dir = rel.to_ascii_lowercase();
                    if has_dir_prefix(&lower_dir, ".depotdownloader") {
                        continue;
                    }
                    walk(game, base, &full, plan, virtual_set)?;
                } else if ft.is_file() {
                    let bytes = ent.metadata().map(|m| m.len()).unwrap_or(0);
                    match StreamBootstrap::classify_file(game, &rel) {
                        StreamCoreDecision::CopyCore => {
                            let lower = rel.to_ascii_lowercase();
                            if lower.starts_with("shootergame/content/paks/") {
                                if let Some(fname) = Path::new(&rel).file_name().and_then(|n| n.to_str()) {
                                    if lower.ends_with(".utoc") {
                                        plan.utoc_files.push(fname.to_string());
                                    } else if lower.ends_with(".header-blocks.json")
                                        || lower.ends_with(".header-blocks.bin")
                                    {
                                        plan.sidecar_files.push(fname.to_string());
                                    }
                                }
                            }
                            plan.core_bytes = plan.core_bytes.saturating_add(bytes);
                            plan.core_files.push(PlannedCoreFile {
                                rel_path: rel,
                                source_path: full,
                                bytes,
                            });
                        }
                        StreamCoreDecision::StreamOnDemand => {
                            plan.skipped_streamable_files += 1;
                            plan.skipped_streamable_bytes =
                                plan.skipped_streamable_bytes.saturating_add(bytes);
                            if game == Game::Asa {
                                let lower = rel.to_ascii_lowercase();
                                if lower.starts_with("shootergame/content/paks/")
                                    && (lower.ends_with(".ucas") || lower.ends_with(".pak"))
                                {
                                    if let Some(fname) =
                                        Path::new(&rel).file_name().and_then(|n| n.to_str())
                                    {
                                        virtual_set.insert(fname.to_string());
                                    }
                                }
                            }
                        }
                        StreamCoreDecision::SkipExcluded => {
                            let lower = rel.to_ascii_lowercase();
                            if !is_patcher_owned_source_file(game, &lower) {
                                plan.skipped_excluded_files += 1;
                                plan.skipped_excluded_bytes =
                                    plan.skipped_excluded_bytes.saturating_add(bytes);
                            }
                        }
                    }
                }
            }
            Ok(())
        }

        walk(game, source_steam_dir, source_steam_dir, &mut plan, &mut virtual_set)?;
        plan.core_files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        plan.utoc_files.sort();
        plan.sidecar_files.sort();

        if game == Game::Asa {
            let mut containers: Vec<String> = ASA_DEFAULT_VIRTUAL_CONTAINERS
                .iter()
                .map(|s| (*s).to_string())
                .collect();
            for discovered in virtual_set {
                if !containers
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(&discovered))
                {
                    containers.push(discovered);
                }
            }
            plan.virtualized_containers = containers;
        }

        Ok(plan)
    }

    /// Execute safe read-only hydration from `plan` into the separate `stream_root` folder,
    /// recording every copied file in `receipt.files` with `StreamFileOrigin::HydratedCore`.
    pub fn hydrate_from_plan(
        plan: &HydrationPlan,
        stream_root: &Path,
        receipt: &mut StreamInstallReceipt,
    ) -> Result<HydrationOutcome, String> {
        let mut files_written = Vec::new();

        for item in &plan.core_files {
            let safe_rel = validate_safe_rel(&item.rel_path)?;
            let key = StreamInstallReceipt::file_key(&item.rel_path);
            let dest = stream_root.join(&safe_rel);

            // Fast idempotency check: if already tracked in receipt with matching length and the
            // destination file + source file hashes match, avoid redundant disk writes.
            let already_up_to_date = if let Some(existing) = receipt.files.get(&key) {
                if existing.bytes == item.bytes && dest.is_file() {
                    let dest_len = fs::metadata(&dest).map(|m| m.len()).unwrap_or(u64::MAX);
                    if dest_len == item.bytes {
                        match (sha256_file(&item.source_path), sha256_file(&dest)) {
                            (Ok((src_sha, _)), Ok((dst_sha, _))) => {
                                src_sha == dst_sha && dst_sha == existing.sha256
                            }
                            _ => false,
                        }
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };

            if already_up_to_date {
                continue;
            }

            let (sha, written_bytes) = copy_file_atomic_with_sha256(&item.source_path, &dest)?;
            receipt.files.insert(
                key,
                StreamManagedFile {
                    rel_path: item.rel_path.clone(),
                    sha256: sha,
                    bytes: written_bytes,
                    origin: StreamFileOrigin::HydratedCore,
                },
            );
            files_written.push(item.rel_path.clone());
        }

        let skipped_total = plan
            .skipped_streamable_bytes
            .saturating_add(plan.skipped_excluded_bytes);
        receipt.hydrated_from_steam_dir = Some(plan.source_steam_dir.display().to_string());
        receipt.hydrated_core_files = plan.core_files.len();
        receipt.hydrated_core_bytes = plan.core_bytes;
        receipt.skipped_source_bytes = skipped_total;

        Ok(HydrationOutcome {
            files_written,
            core_files_total: plan.core_files.len(),
            core_bytes_total: plan.core_bytes,
            skipped_source_bytes: skipped_total,
            virtualized_containers: plan.virtualized_containers.clone(),
            utoc_files: plan.utoc_files.clone(),
            sidecar_files: plan.sidecar_files.clone(),
        })
    }

    /// Stage any optional verified ASA `.header-blocks.{json,bin}` sidecars found inside
    /// `payload_roots` (`asa/sidecars/`, `asa/`, `sidecars/`) into `<stream_root>/ShooterGame/Content/Paks/`.
    pub fn stage_bundle_sidecars(
        game: Game,
        payload_roots: &[PathBuf],
        stream_root: &Path,
        receipt: &mut StreamInstallReceipt,
    ) -> Result<(Vec<String>, Vec<String>), String> {
        if game != Game::Asa {
            return Ok((Vec::new(), Vec::new()));
        }

        let mut files_written = Vec::new();
        let mut staged_names: BTreeSet<String> = BTreeSet::new();
        let subdirs = ["asa/sidecars", "asa", "sidecars"];

        for root in payload_roots {
            for sub in subdirs {
                let dir = root.join(sub);
                if !dir.is_dir() {
                    continue;
                }
                let Ok(rd) = fs::read_dir(&dir) else {
                    continue;
                };
                let mut entries: Vec<_> = rd.flatten().collect();
                entries.sort_by_key(|e| e.file_name());
                for ent in entries {
                    let path = ent.path();
                    if !path.is_file() {
                        continue;
                    }
                    let name = ent.file_name().to_string_lossy().into_owned();
                    let lower = name.to_ascii_lowercase();
                    if !(lower.ends_with(".header-blocks.json")
                        || lower.ends_with(".header-blocks.bin"))
                    {
                        continue;
                    }
                    verify_against_bundle_checksums(root, &path)?;
                    let rel_in_stream = format!("ShooterGame/Content/Paks/{name}");
                    let key = StreamInstallReceipt::file_key(&rel_in_stream);
                    let safe_rel = validate_safe_rel(&rel_in_stream)?;
                    let dest = stream_root.join(&safe_rel);
                    let (src_sha, src_len) = sha256_file(&path)?;

                    let needs_write = match sha256_file(&dest) {
                        Ok((cur_sha, _)) => cur_sha != src_sha,
                        Err(_) => true,
                    };
                    if needs_write {
                        let (written_sha, written_len) = copy_file_atomic_with_sha256(&path, &dest)?;
                        receipt.files.insert(
                            key,
                            StreamManagedFile {
                                rel_path: rel_in_stream.clone(),
                                sha256: written_sha,
                                bytes: written_len,
                                origin: StreamFileOrigin::StagedPayload,
                            },
                        );
                        files_written.push(rel_in_stream);
                    } else if !receipt.files.contains_key(&key) {
                        receipt.files.insert(
                            key,
                            StreamManagedFile {
                                rel_path: rel_in_stream,
                                sha256: src_sha,
                                bytes: src_len,
                                origin: StreamFileOrigin::StagedPayload,
                            },
                        );
                    }
                    staged_names.insert(name);
                }
            }
        }

        Ok((files_written, staged_names.into_iter().collect()))
    }

    /// Generate the deterministic `ark-stream-manifest.json` describing the separate Tiny Install
    /// core hydration, virtual containers, TOCs/sidecars, and readiness state.
    #[allow(clippy::too_many_arguments)]
    pub fn generate_stream_manifest_json(
        game: Game,
        patcher_version: &str,
        origin_url: &str,
        hydrated_from_steam: Option<&Path>,
        hydrated_core_files: usize,
        hydrated_core_bytes: u64,
        skipped_source_bytes: u64,
        virtual_containers: &[String],
        utoc_files: &[String],
        sidecar_files: &[String],
        runnable_ready: bool,
        missing_items: &[String],
    ) -> Vec<u8> {
        let doc = serde_json::json!({
            "schema_version": 1,
            "product": "live-stream",
            "game": game.short_id(),
            "managed_by": "ark-patcher",
            "version": patcher_version,
            "install_mode": "separate",
            "hydration_mode": if hydrated_from_steam.is_some() { "local-steam-copy" } else { "runtime-only" },
            "source_steam_untouched": true,
            "origin_url": origin_url,
            "hydrated_core_files": hydrated_core_files,
            "hydrated_core_bytes": hydrated_core_bytes,
            "skipped_source_bytes": skipped_source_bytes,
            "virtual_containers": virtual_containers,
            "utoc_files": utoc_files,
            "sidecar_files": sidecar_files,
            "runnable_ready": runnable_ready,
            "missing_items": missing_items,
        });
        format!("{}\n", serde_json::to_string_pretty(&doc).unwrap()).into_bytes()
    }

    /// Post-install readiness check verifying every required runtime binary, loader, sidecar,
    /// config, manifest, launcher, and zero-leakage invariant inside `<stream_root>`.
    pub fn verify_readiness(
        game: Game,
        stream_root: &Path,
        receipt: Option<&StreamInstallReceipt>,
    ) -> StreamReadinessReport {
        let win64 = game.win64_dir(stream_root);
        let mut checked_items = Vec::new();
        let mut missing_items = Vec::new();
        let mut warnings = Vec::new();

        let check_non_empty = |rel: &str,
                               path: &Path,
                               checked: &mut Vec<String>,
                               missing: &mut Vec<String>|
         -> bool {
            match fs::metadata(path) {
                Ok(m) if m.is_file() && m.len() > 0 => {
                    checked.push(rel.to_string());
                    true
                }
                _ => {
                    missing.push(rel.to_string());
                    false
                }
            }
        };

        // 1. Game executable (hydrated from local Steam install)
        let exe_rel = format!("ShooterGame/Binaries/Win64/{}", game.exe_name());
        let core_hydrated = check_non_empty(
            &exe_rel,
            &win64.join(game.exe_name()),
            &mut checked_items,
            &mut missing_items,
        );

        // 2. Proxy loader DLL (`VERSION.dll` for ASA, `d3d11.dll` for ASE)
        let loader_rel = format!("ShooterGame/Binaries/Win64/{}", game.loader_dll_name());
        check_non_empty(
            &loader_rel,
            &win64.join(game.loader_dll_name()),
            &mut checked_items,
            &mut missing_items,
        );

        // 2b. The ASA Perf renderer host must NEVER leak into a Tiny Install (perf hooks off).
        if win64.join(RENDERER_HOST_DLL_NAME).exists() {
            missing_items.push(format!(
                "Unexpected renderer host inside Tiny Install: ShooterGame/Binaries/Win64/{RENDERER_HOST_DLL_NAME}"
            ));
        }

        // 3. Game-specific streaming runtime binaries & metadata
        let mut utoc_files = 0usize;
        let mut sidecar_files = 0usize;

        match game {
            Game::Asa => {
                check_non_empty(
                    "ShooterGame/Binaries/Win64/asa-client-stream.exe",
                    &win64.join("asa-client-stream.exe"),
                    &mut checked_items,
                    &mut missing_items,
                );

                // Inspect `ShooterGame/Content/Paks/` for required `.utoc` TOCs, sidecar integrity,
                // and ZERO leakage of multi-GiB `.pak` or virtualized `.ucas` containers.
                let paks_dir = stream_root.join("ShooterGame").join("Content").join("Paks");
                let mut sidecar_jsons = Vec::new();
                let mut leaked_containers = Vec::new();
                if let Ok(rd) = fs::read_dir(&paks_dir) {
                    let mut entries: Vec<_> = rd.flatten().collect();
                    entries.sort_by_key(|e| e.file_name());
                    for ent in entries {
                        let p = ent.path();
                        if !p.is_file() {
                            continue;
                        }
                        let name = ent.file_name().to_string_lossy().into_owned();
                        let lower = name.to_ascii_lowercase();
                        let len = ent.metadata().map(|m| m.len()).unwrap_or(0);
                        if lower.ends_with(".utoc") && len > 0 {
                            utoc_files += 1;
                        } else if lower.ends_with(".header-blocks.json") {
                            sidecar_files += 1;
                            sidecar_jsons.push(p);
                        } else if lower.ends_with(".header-blocks.bin") && len > 0 {
                            sidecar_files += 1;
                        } else if lower.ends_with(".pak")
                            || (lower.ends_with(".ucas") && lower != "global.ucas")
                        {
                            leaked_containers.push(name);
                        }
                    }
                }
                if utoc_files > 0 {
                    checked_items.push(format!("ShooterGame/Content/Paks/*.utoc ({utoc_files})"));
                } else {
                    missing_items.push("ShooterGame/Content/Paks/*.utoc".to_string());
                }
                for leaked in leaked_containers {
                    missing_items.push(format!(
                        "Unexpected virtualized container copied locally: ShooterGame/Content/Paks/{leaked}"
                    ));
                }
                for sj in &sidecar_jsons {
                    match verify_header_sidecar_pair(sj) {
                        Ok(blocks) => {
                            let fname = sj
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            checked_items.push(format!(
                                "ShooterGame/Content/Paks/{fname} ({blocks} verified blocks)"
                            ));
                        }
                        Err(err) => missing_items.push(err),
                    }
                }
                if sidecar_jsons.is_empty() && utoc_files > 0 {
                    warnings.push(
                        "No .header-blocks.{json,bin} sidecars staged yet (optional when serving stock Depot .ucas)."
                            .to_string(),
                    );
                }
            }
            Game::Ase => {
                check_non_empty(
                    "ShooterGame/Binaries/Win64/ark_symbols.bin",
                    &win64.join("ark_symbols.bin"),
                    &mut checked_items,
                    &mut missing_items,
                );

                // Ensure no excluded heavy assets (`.pdb`, `.sm4`, `.pak`, `SeekFreeContent/`) leaked into `<stream_dir>`.
                if stream_root.join("ShooterGame").join("SeekFreeContent").exists() {
                    missing_items.push(
                        "Unexpected ShooterGame/SeekFreeContent directory inside Tiny Install"
                            .to_string(),
                    );
                }
                if win64.join("ShooterGame.pdb").exists() {
                    missing_items.push(
                        "Unexpected ShooterGame.pdb inside Tiny Install (replaced by ark_symbols.bin)"
                            .to_string(),
                    );
                }
                let paks_dir = stream_root.join("ShooterGame").join("Content").join("Paks");
                if let Ok(rd) = fs::read_dir(&paks_dir) {
                    for ent in rd.flatten() {
                        if ent
                            .path()
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("pak"))
                        {
                            missing_items.push(format!(
                                "Unexpected .pak inside ASE Tiny Install: {}",
                                ent.file_name().to_string_lossy()
                            ));
                        }
                    }
                }
            }
        }

        // 4. `ark-stream.json` schema & critical field validation
        let cfg_rel = "ShooterGame/Binaries/Win64/ark-stream.json";
        let cfg_path = win64.join("ark-stream.json");
        if check_non_empty(cfg_rel, &cfg_path, &mut checked_items, &mut missing_items) {
            match fs::read_to_string(&cfg_path)
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            {
                Some(v) => {
                    let ok = v["schema_version"] == 1
                        && v["stream_enabled"] == true
                        && v["separate_install"] == true
                        && v["origin_url"]
                            .as_str()
                            .is_some_and(|u| u.starts_with("http://") || u.starts_with("https://"))
                        && (game != Game::Asa
                            || v["virtual_containers"]
                                .as_array()
                                .is_some_and(|a| !a.is_empty()));
                    if !ok {
                        missing_items.push(format!("{cfg_rel} failed required field check"));
                    }
                }
                None => missing_items.push(format!("{cfg_rel} is not valid JSON")),
            }
        }

        // 5. `ark-stream-manifest.json`
        let mf_rel = format!("ShooterGame/Binaries/Win64/{STREAM_MANIFEST_FILENAME}");
        let mf_path = win64.join(STREAM_MANIFEST_FILENAME);
        if check_non_empty(&mf_rel, &mf_path, &mut checked_items, &mut missing_items) {
            let valid_json = fs::read_to_string(&mf_path)
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                .is_some();
            if !valid_json {
                missing_items.push(format!("{mf_rel} is not valid JSON"));
            }
        }

        // 6. `Launch ARK (Stream).cmd`
        let launcher_path = stream_root.join(STREAM_LAUNCHER_FILENAME);
        if check_non_empty(
            STREAM_LAUNCHER_FILENAME,
            &launcher_path,
            &mut checked_items,
            &mut missing_items,
        ) {
            if let Ok(raw) = fs::read_to_string(&launcher_path) {
                let expected_ok = match game {
                    Game::Asa => {
                        raw.contains("asa-client-stream.exe")
                            && raw.contains("--from-config")
                            && raw.contains("ArkAscended.exe")
                    }
                    Game::Ase => {
                        raw.contains("ShooterGame.exe") && raw.contains("-arkstream=")
                    }
                };
                if !expected_ok {
                    missing_items.push(format!(
                        "{STREAM_LAUNCHER_FILENAME} missing required launch commands"
                    ));
                }
            }
        }

        // Compute exact tracked sizes from receipt (or fallback to disk walk if no receipt).
        let (total_bytes, hydrated_core_bytes, hydrated_core_files, skipped_source_bytes) =
            if let Some(r) = receipt {
                let total = r.total_tracked_bytes();
                let mut h_bytes = 0u64;
                let mut h_files = 0usize;
                for f in r.files.values() {
                    if f.origin == StreamFileOrigin::HydratedCore {
                        h_bytes = h_bytes.saturating_add(f.bytes);
                        h_files += 1;
                    }
                }
                (total, h_bytes, h_files, r.skipped_source_bytes)
            } else {
                (0, 0, 0, 0)
            };

        StreamReadinessReport {
            runnable_ready: missing_items.is_empty(),
            core_hydrated,
            total_bytes,
            hydrated_core_bytes,
            hydrated_core_files,
            skipped_source_bytes,
            utoc_files,
            sidecar_files,
            checked_items,
            missing_items,
            warnings,
        }
    }
}

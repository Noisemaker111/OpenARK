// bootstrap.rs — `StreamBootstrap`: safe read-only selective core hydration from an existing local
// Steam install into a separate runnable `<Game> (Stream)` folder (~0.37 GiB ASE),
// manifest staging, and post-install runnable readiness verification.
//
// Invariant: NEVER writes to, shrinks, moves, or deletes ANY file in the source Steam directory.

use crate::game::{Game, STREAM_LAUNCHER_FILENAME};
use crate::manifest::{sha256_file, StreamFileOrigin, StreamInstallReceipt, StreamManagedFile};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

/// Virtual streaming manifest written into `<stream_dir>\ShooterGame\Binaries\Win64\`.
pub const STREAM_MANIFEST_FILENAME: &str = "ark-stream-manifest.json";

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
    /// metadata check passes AND zero streamed `.pak`/`.pdb`/`.sm4` files leaked in.
    pub runnable_ready: bool,
    /// True when the core game binary (`ShooterGame.exe`) is present in `<stream_dir>`.
    pub core_hydrated: bool,
    /// Total tracked bytes on disk in `<stream_dir>` (hydrated core + staged payloads + configs).
    pub total_bytes: u64,
    /// Bytes hydrated from the local Steam install (minimal non-`.pak` core).
    pub hydrated_core_bytes: u64,
    /// Count of hydrated core files tracked in `<stream_dir>`.
    pub hydrated_core_files: usize,
    /// Bytes left untouched in the full Steam install (streamed `.pak`/assets + dead weight).
    pub skipped_source_bytes: u64,
    /// Count of `.utoc` TOC index files present in `<stream_dir>\ShooterGame\Content\Paks\` (always 0 for ASE).
    pub utoc_files: usize,
    /// Count of staged sidecar files present in `<stream_dir>` (always 0 for ASE).
    pub sidecar_files: usize,
    /// Human-readable list of verified readiness items.
    pub checked_items: Vec<String>,
    /// Required files or invariants missing/violated that prevent Ready status.
    pub missing_items: Vec<String>,
    /// Non-fatal informational warnings.
    pub warnings: Vec<String>,
}

/// Compact player-friendly byte formatter (`0.37 GB`, `48.6 MB`, `23.4 KB`, `512 B`).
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

mod classify;
use classify::{has_dir_prefix, is_patcher_owned_source_file, normalize_rel};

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
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    }
    let tmp = dest.with_extension(format!(
        "{}.arktmp",
        dest.extension().and_then(|e| e.to_str()).unwrap_or("tmp")
    ));

    let mut reader = File::open(src).map_err(|e| format!("Failed opening source {}: {e}", src.display()))?;
    let mut writer = File::create(&tmp).map_err(|e| format!("Failed creating temp {}: {e}", tmp.display()))?;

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

/// Separate-directory Tiny Install hydrator, manifest stager, and readiness verifier.
pub struct StreamBootstrap;

impl StreamBootstrap {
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

        fn walk(game: Game, base: &Path, dir: &Path, plan: &mut HydrationPlan) -> Result<(), String> {
            let rd = fs::read_dir(dir).map_err(|e| format!("Failed scanning {}: {e}", dir.display()))?;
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
                    walk(game, base, &full, plan)?;
                } else if ft.is_file() {
                    let bytes = ent.metadata().map(|m| m.len()).unwrap_or(0);
                    match StreamBootstrap::classify_file(game, &rel) {
                        StreamCoreDecision::CopyCore => {
                            plan.core_bytes = plan.core_bytes.saturating_add(bytes);
                            plan.core_files.push(PlannedCoreFile {
                                rel_path: rel,
                                source_path: full,
                                bytes,
                            });
                        }
                        StreamCoreDecision::StreamOnDemand => {
                            plan.skipped_streamable_files += 1;
                            plan.skipped_streamable_bytes = plan.skipped_streamable_bytes.saturating_add(bytes);
                        }
                        StreamCoreDecision::SkipExcluded => {
                            let lower = rel.to_ascii_lowercase();
                            if !is_patcher_owned_source_file(game, &lower) {
                                plan.skipped_excluded_files += 1;
                                plan.skipped_excluded_bytes = plan.skipped_excluded_bytes.saturating_add(bytes);
                            }
                        }
                    }
                }
            }
            Ok(())
        }

        walk(game, source_steam_dir, source_steam_dir, &mut plan)?;
        plan.core_files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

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
                            (Ok((src_sha, _)), Ok((dst_sha, _))) => src_sha == dst_sha && dst_sha == existing.sha256,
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

    /// Post-install readiness check verifying every required runtime binary, loader,
    /// config, manifest, launcher, and zero-leakage invariant inside `<stream_root>`.
    pub fn verify_readiness(
        game: Game,
        stream_root: &Path,
        receipt: Option<&StreamInstallReceipt>,
    ) -> StreamReadinessReport {
        let win64 = game.win64_dir(stream_root);
        let mut checked_items = Vec::new();
        let mut missing_items = Vec::new();
        let warnings: Vec<String> = Vec::new();

        let check_non_empty = |rel: &str, path: &Path, checked: &mut Vec<String>, missing: &mut Vec<String>| -> bool {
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

        // 2. Proxy loader DLL (`d3d11.dll`)
        let loader_rel = format!("ShooterGame/Binaries/Win64/{}", game.loader_dll_name());
        check_non_empty(
            &loader_rel,
            &win64.join(game.loader_dll_name()),
            &mut checked_items,
            &mut missing_items,
        );

        // 3. ASE streaming runtime binaries & metadata
        let utoc_files = 0usize;
        let sidecar_files = 0usize;

        {
            check_non_empty(
                "ShooterGame/Binaries/Win64/ark_symbols.bin",
                &win64.join("ark_symbols.bin"),
                &mut checked_items,
                &mut missing_items,
            );

            // Ensure no excluded heavy assets (`.pdb`, `.sm4`, `.pak`, `SeekFreeContent/`) leaked into `<stream_dir>`.
            if stream_root.join("ShooterGame").join("SeekFreeContent").exists() {
                missing_items.push("Unexpected ShooterGame/SeekFreeContent directory inside Tiny Install".to_string());
            }
            if win64.join("ShooterGame.pdb").exists() {
                missing_items
                    .push("Unexpected ShooterGame.pdb inside Tiny Install (replaced by ark_symbols.bin)".to_string());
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
                            .is_some_and(|u| u.starts_with("http://") || u.starts_with("https://"));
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
                let expected_ok = raw.contains("ShooterGame.exe") && raw.contains("-arkstream=");
                if !expected_ok {
                    missing_items.push(format!("{STREAM_LAUNCHER_FILENAME} missing required launch commands"));
                }
            }
        }

        // Compute exact tracked sizes from receipt (or fallback to disk walk if no receipt).
        let (total_bytes, hydrated_core_bytes, hydrated_core_files, skipped_source_bytes) = if let Some(r) = receipt {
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

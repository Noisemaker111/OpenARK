// install.rs — Transactional module install/uninstall: managed bytes, generated configs/launchers, and receipts.

use super::steam::sync_steam_vdfs;
use super::*;

/// Write a file atomically in `dir` via sibling `.arktmp` + rename.
pub(super) fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    }
    let tmp = dest.with_extension(format!(
        "{}.arktmp",
        dest.extension().and_then(|e| e.to_str()).unwrap_or("tmp")
    ));
    fs::write(&tmp, bytes).map_err(|e| format!("Failed writing {}: {e}", tmp.display()))?;
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(&tmp, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed committing {}: {e}", dest.display())
    })
}

/// Install or update a managed file inside `win64`, preserving any preexisting non-patcher file as `.ark-patcher.bak`.
fn install_managed_bytes(
    receipt: &mut PatcherReceipt,
    win64: &Path,
    rel_path: &str,
    bytes: &[u8],
    owner: PatchModule,
) -> Result<bool, String> {
    let key = PatcherReceipt::file_key(rel_path);
    let dest = win64.join(rel_path);
    let new_hash = sha256_bytes(bytes);
    let new_len = bytes.len() as u64;

    let mut preexisting_backup = receipt.files.get(&key).and_then(|r| r.preexisting_backup.clone());

    if !receipt.files.contains_key(&key) && dest.exists() {
        let bak_name = format!("{rel_path}.ark-patcher.bak");
        let bak_path = win64.join(&bak_name);
        if !bak_path.exists() {
            fs::copy(&dest, &bak_path).map_err(|e| {
                format!(
                    "Failed backing up preexisting {} to {}: {e}",
                    dest.display(),
                    bak_path.display()
                )
            })?;
        }
        preexisting_backup = Some(bak_name);
    }

    let needs_write = match sha256_file(&dest) {
        Ok((cur_hash, _)) => cur_hash != new_hash,
        Err(_) => true,
    };
    if needs_write {
        write_atomic(&dest, bytes)?;
    }

    let entry = receipt.files.entry(key).or_insert_with(|| ManagedFileRecord {
        rel_path: rel_path.to_string(),
        sha256: new_hash.clone(),
        bytes: new_len,
        preexisting_backup: preexisting_backup.clone(),
        owners: Vec::new(),
    });
    entry.rel_path = rel_path.to_string();
    entry.sha256 = new_hash;
    entry.bytes = new_len;
    if entry.preexisting_backup.is_none() {
        entry.preexisting_backup = preexisting_backup;
    }
    if !entry.owners.contains(&owner) {
        entry.owners.push(owner);
    }

    Ok(needs_write)
}

/// Install or update a managed file inside a separate `stream_root` directory.
fn install_stream_bytes(
    receipt: &mut StreamInstallReceipt,
    stream_root: &Path,
    rel_path: &str,
    bytes: &[u8],
    origin: StreamFileOrigin,
) -> Result<bool, String> {
    let safe_rel = validate_safe_rel_path(rel_path)?;
    let normalized_rel = rel_path.replace('\\', "/");
    let key = StreamInstallReceipt::file_key(&normalized_rel);
    let dest = stream_root.join(&safe_rel);
    let new_hash = sha256_bytes(bytes);
    let new_len = bytes.len() as u64;

    let needs_write = match sha256_file(&dest) {
        Ok((cur_hash, _)) => cur_hash != new_hash,
        Err(_) => true,
    };
    if needs_write {
        write_atomic(&dest, bytes)?;
    }

    receipt.files.insert(
        key,
        StreamManagedFile {
            rel_path: normalized_rel,
            sha256: new_hash,
            bytes: new_len,
            origin,
        },
    );
    Ok(needs_write)
}

fn generate_ase_loader_state_json(version: u64) -> Vec<u8> {
    format!(
        "{{\"highest_version\":{version},\"active_version\":{version},\"prev_version\":0,\"pending_probe\":0,\"failed_versions\":[]}}\n"
    )
    .into_bytes()
}

/// Remove empty subdirectories inside `boundary_root` left behind after removing nested managed files.
/// Uses `fs::remove_dir` which only removes strictly empty directories — never deletes non-empty user dirs.
fn prune_empty_parent_dirs(boundary_root: &Path, removed_file: &Path) {
    let mut cur = removed_file.parent();
    while let Some(dir) = cur {
        if dir == boundary_root || !dir.starts_with(boundary_root) {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

fn generate_perf_config_json(game: Game) -> Vec<u8> {
    let doc = serde_json::json!({
        "schema_version": 1,
        "product": "client-perf",
        "game": game.short_id(),
        "managed_by": "ark-patcher",
        "version": PATCHER_VERSION,
        "perf_hooks": true,
        "hot_reload": true,
    });
    format!("{}\n", serde_json::to_string_pretty(&doc).unwrap()).into_bytes()
}

fn generate_stream_config_json(game: Game, origin_url: &str, cache_mb: u32, ram_mb: u32) -> Vec<u8> {
    let doc = serde_json::json!({
        "schema_version": 1,
        "product": "live-stream",
        "game": game.short_id(),
        "managed_by": "ark-patcher",
        "version": PATCHER_VERSION,
        "install_mode": "separate",
        "separate_install": true,
        "stream_enabled": true,
        "perf_hooks_enabled": false,
        "origin_url": origin_url,
        "cache_mb": cache_mb,
        "ram_mb": ram_mb,
        "symbols_file": "ark_symbols.bin",
        "virtual_container": "vfs-stream",
    });
    format!("{}\n", serde_json::to_string_pretty(&doc).unwrap()).into_bytes()
}

fn generate_stream_launcher_cmd(_game: Game, origin_url: &str) -> Vec<u8> {
    let body = format!(
            "@echo off\r\n\
             setlocal\r\n\
             cd /d \"%~dp0\"\r\n\
             set \"WIN64=%~dp0ShooterGame\\Binaries\\Win64\"\r\n\
             \r\n\
             if not exist \"%WIN64%\\d3d11.dll\" (\r\n\
             \techo ARK: Survival Evolved ^(Stream^) loader is missing. Re-install Tiny Install in ARK Patcher.\r\n\
             \tpause\r\n\
             \texit /b 1\r\n\
             )\r\n\
             if not exist \"%WIN64%\\ark_symbols.bin\" (\r\n\
             \techo ARK: Survival Evolved ^(Stream^) symbol table is missing. Re-install Tiny Install in ARK Patcher.\r\n\
             \tpause\r\n\
             \texit /b 1\r\n\
             )\r\n\
             \r\n\
             if exist \"%WIN64%\\ark-stream.exe\" (\r\n\
             \tstart \"\" /B \"%WIN64%\\ark-stream.exe\"\r\n\
             )\r\n\
             \r\n\
             if exist \"%WIN64%\\ShooterGame.exe\" (\r\n\
             \t\"%WIN64%\\ShooterGame.exe\" -NoBattlEye -arkstream={origin_url} %*\r\n\
             ) else (\r\n\
             \techo ARK: Survival Evolved ^(Stream^) runtime is ready in \"%~dp0\".\r\n\
             \techo Locate your Steam ASE folder in ARK Patcher and re-install Tiny Install to hydrate ShooterGame.exe.\r\n\
             \tpause\r\n\
             )\r\n"
    );
    body.into_bytes()
}

fn ensure_not_symlink(path: &Path, label: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & 0x400 != 0) {
            return Err(format!("Refusing redirected {label}: {}", path.display()));
        }
    }
    match fs::symlink_metadata(path) {
        Ok(md) if md.file_type().is_symlink() => {
            Err(format!("Refusing to follow symlinked {label}: {}", path.display()))
        }
        Ok(_) => Ok(()),
        Err(e) => Err(format!("Cannot inspect {label} {}: {e}", path.display())),
    }
}

// Never truncate a pre-existing temporary file or unlink the working config
// before replacement. A failed rename leaves the destination intact.
fn replace_cache_setting(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let tmp = path.with_extension("json.tmp");
    let mut file = fs::File::create_new(&tmp).map_err(|e| format!("Cannot stage {}: {e}", path.display()))?;
    let written = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    written.and_then(|_| fs::rename(&tmp, path)).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Cannot replace {}: {e}", path.display())
    })
}

/// Grow an existing managed Tiny Install's disk cache in place to the next
/// larger offered size, without reinstalling, rehydrating, or wiping any
/// downloaded cache data. Only `ark-stream.json`'s `cache_mb` and the
/// matching receipt entry (value + integrity hash) change; every other JSON
/// field and every other receipt entry is preserved verbatim. Fails closed
/// (no writes) unless the game is closed and `stream_dir` is a validated,
/// receipt-managed separate Tiny folder — never a Steam/full install and
/// never through a symlink. On a write failure after the config commit,
/// the original config bytes are restored (rollback) before returning Err.
pub fn grow_stream_cache_in_place(
    cfg: &PatcherConfig,
    game: Game,
    game_running: bool,
) -> Result<u32, String> {
    if game_running {
        return Err("Close ARK before growing the Tiny cache.".into());
    }
    let steam_root = resolve_steam_root(cfg.steam_root_override.as_deref());
    let (game_dir_opt, _) = resolve_game_dir(cfg, game);
    let sdir = resolve_stream_dir(cfg, game, steam_root.as_deref(), game_dir_opt.as_deref())
        .ok_or_else(|| "No separate Tiny Install folder available. Pick a folder first.".to_string())?;
    validate_stream_dir(game, &sdir, steam_root.as_deref(), game_dir_opt.as_deref())?;
    ensure_not_symlink(&sdir, "Tiny Install folder")?;
    ensure_not_symlink(&sdir.join("ShooterGame"), "Tiny game folder")?;
    ensure_not_symlink(&sdir.join("ShooterGame/Binaries"), "Tiny binaries folder")?;

    let mut receipt = StreamInstallReceipt::load(game, &sdir)?
        .ok_or_else(|| "No managed Tiny Install found in that folder.".to_string())?;
    let current_mb = receipt.stream_cache_mb;
    let target_mb = crate::game::next_larger_stream_cache_mb(current_mb).ok_or_else(|| {
        format!(
            "Tiny cache is already at the largest size ({}).",
            crate::game::format_stream_cache_mb(current_mb)
        )
    })?;

    let cfg_rel = format!("ShooterGame/Binaries/Win64/{STREAM_CONFIG_FILENAME}");
    let cfg_key = StreamInstallReceipt::file_key(&cfg_rel);
    let managed = receipt
        .files
        .get(&cfg_key)
        .ok_or_else(|| "Tiny config is not managed by OpenARK in that folder.".to_string())?
        .clone();
    if managed.origin != StreamFileOrigin::GeneratedConfig {
        return Err("Tiny config is not managed by OpenARK in that folder.".into());
    }
    let win64 = game.win64_dir(&sdir);
    ensure_not_symlink(&win64, "Tiny Win64 folder")?;
    let cfg_path = win64.join(STREAM_CONFIG_FILENAME);
    ensure_not_symlink(&cfg_path, "Tiny config file")?;
    let receipt_path = StreamInstallReceipt::path_in_stream_dir(&sdir);
    ensure_not_symlink(&receipt_path, "Tiny receipt file")?;

    // Refuse a tampered/inconsistent config rather than laundering edits by
    // re-baselining its receipt hash during the grow.
    let (actual_hash, actual_len) = sha256_file(&cfg_path)?;
    if actual_hash != managed.sha256 || actual_len != managed.bytes {
        return Err("Tiny config changed on disk since install. Reinstall Tiny before growing the cache.".into());
    }
    let original_cfg_bytes = fs::read(&cfg_path)
        .map_err(|e| format!("Failed reading {}: {e}", cfg_path.display()))?;
    let original_receipt_bytes = fs::read(&receipt_path)
        .map_err(|e| format!("Failed reading {}: {e}", receipt_path.display()))?;
    let mut doc: serde_json::Value = serde_json::from_slice(&original_cfg_bytes)
        .map_err(|e| format!("Tiny config is not valid JSON: {e}"))?;
    let obj = doc
        .as_object_mut()
        .ok_or_else(|| "Tiny config is not a JSON object.".to_string())?;
    let persisted_mb = obj
        .get("cache_mb")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "Tiny config has no numeric cache_mb.".to_string())?;
    if persisted_mb != current_mb as u64 {
        return Err("Tiny config and receipt disagree on cache size. Reinstall Tiny before growing the cache.".into());
    }
    obj.insert("cache_mb".into(), serde_json::json!(target_mb));
    let new_cfg_bytes =
        format!("{}\n", serde_json::to_string_pretty(&doc).unwrap()).into_bytes();

    // Commit config first, then the receipt; roll the config back if the
    // receipt commit (or post-write verification) fails.
    let rollback = |mut err: String| -> String {
        for (path, bytes) in [(&cfg_path, &original_cfg_bytes), (&receipt_path, &original_receipt_bytes)] {
            if fs::read(path).ok().as_ref() != Some(bytes) {
                if let Err(reason) = replace_cache_setting(path, bytes) {
                    err.push_str(&format!(" Rollback failed: {reason}"));
                }
            }
        }
        err
    };
    receipt.stream_cache_mb = target_mb;
    if let Some(entry) = receipt.files.get_mut(&cfg_key) {
        entry.sha256 = sha256_bytes(&new_cfg_bytes);
        entry.bytes = new_cfg_bytes.len() as u64;
    }
    let receipt_bytes = format!("{}\n", serde_json::to_string_pretty(&receipt).map_err(|e| e.to_string())?).into_bytes();
    replace_cache_setting(&cfg_path, &new_cfg_bytes)?;
    if let Err(e) = replace_cache_setting(&receipt_path, &receipt_bytes) {
        return Err(rollback(format!("Failed saving updated Tiny receipt: {e}")));
    }
    let verified = fs::read(&cfg_path).ok() == Some(new_cfg_bytes)
        && fs::read(&receipt_path).ok() == Some(receipt_bytes);
    if !verified {
        return Err(rollback("Could not verify the new Tiny cache setting.".into()));
    }
    Ok(target_mb)
}

/// Install one or both independent patch modules (`Perf`, `Stream`) for `game`.
/// - `Perf` patches the user's existing Steam install cleanly (+ reversible VDF flags).
/// - `Stream` (Tiny Install) installs fresh into its OWN separate directory — NEVER touching
///   the user's existing Steam install or Steam `localconfig.vdf`!
pub fn install_modules(cfg: &PatcherConfig, game: Game, modules: &[PatchModule]) -> Result<PatchActionReport, String> {
    if modules.is_empty() {
        return Err("Select at least one patch module to install.".into());
    }

    let wants_perf = modules.contains(&PatchModule::Perf);
    let wants_stream = modules.contains(&PatchModule::Stream);

    let steam_root = resolve_steam_root(cfg.steam_root_override.as_deref());
    let (game_dir_opt, _) = resolve_game_dir(cfg, game);
    let stream_dir_opt = resolve_stream_dir(cfg, game, steam_root.as_deref(), game_dir_opt.as_deref());

    // Fail-closed preflight: validate paths, safety boundaries, URLs, and checksum-verify ALL payloads
    // BEFORE modifying a single file on disk.
    let perf_game_dir = if wants_perf {
        let dir = game_dir_opt.clone().ok_or_else(|| {
            format!(
                "{} install folder not found. Select the game folder first.",
                game.display_name()
            )
        })?;
        game.validate_install_dir(&dir)?;
        Some(dir)
    } else {
        None
    };

    let (stream_dir, origin_url) = if wants_stream {
        let sdir = stream_dir_opt
            .clone()
            .ok_or_else(|| "No separate Tiny Install folder available. Pick a folder first.".to_string())?;
        validate_stream_dir(game, &sdir, steam_root.as_deref(), game_dir_opt.as_deref())?;
        let url = validate_stream_origin_url(cfg.stream_origin_url.as_deref())?;
        (Some(sdir), url)
    } else {
        (stream_dir_opt.clone(), DEFAULT_STREAM_ORIGIN_URL.to_string())
    };

    let perf_payloads = if wants_perf {
        Some(resolve_module_payloads(
            game,
            PatchModule::Perf,
            cfg.payload_dir_override.as_deref(),
        )?)
    } else {
        None
    };
    let stream_payloads = if wants_stream {
        Some(resolve_module_payloads(
            game,
            PatchModule::Stream,
            cfg.payload_dir_override.as_deref(),
        )?)
    } else {
        None
    };

    // Preflight read-only core hydration plan when an existing local Steam install is detected.
    // Never mutates the source Steam directory.
    let hydration_plan = if wants_stream {
        match &game_dir_opt {
            Some(dir) if game.validate_install_dir(dir).is_ok() => Some(StreamBootstrap::plan_hydration(game, dir)?),
            _ => None,
        }
    } else {
        None
    };

    let mut files_written = Vec::new();
    let mut vdfs_updated = Vec::new();
    let now = unix_secs_now();

    // 1. Performance & Bug Fixes (`client-perf`) on existing Steam install
    if let (Some(game_dir), Some(payloads)) = (perf_game_dir.as_ref(), perf_payloads) {
        let win64 = game.win64_dir(game_dir);
        let mut receipt = PatcherReceipt::load(game, game_dir)?.unwrap_or_else(|| PatcherReceipt::new(game));

        // An older standalone EXE must never reset the signed loader's rollback floor.
        if let Some(next) = payloads
            .iter()
            .find_map(|p| parse_signed_payload_version(p.dest_filename.strip_prefix("ark-payload/")?, ".dll"))
        {
            if let Ok(raw) = fs::read(win64.join("ark-payload/state.json")) {
                let state: serde_json::Value =
                    serde_json::from_slice(&raw).map_err(|_| "Invalid patch state. Check files before updating.")?;
                if state["highest_version"].as_u64().unwrap_or(0) > next {
                    return Err("A newer patch is already installed. Download the latest OpenARK.".into());
                }
            }
        }
        let mut staged_ase_payload_ver: Option<u64> = None;
        let mut staged_ase_state_json = false;

        for p in payloads {
            if let Some(fname) = p.dest_filename.strip_prefix("ark-payload/") {
                if let Some(v) = parse_signed_payload_version(fname, ".dll") {
                    staged_ase_payload_ver = Some(v);
                } else if fname.eq_ignore_ascii_case("state.json") {
                    staged_ase_state_json = true;
                }
            }
            let bytes = fs::read(&p.source_path)
                .map_err(|e| format!("Failed reading payload {}: {e}", p.source_path.display()))?;
            if install_managed_bytes(&mut receipt, &win64, &p.dest_filename, &bytes, PatchModule::Perf)? {
                files_written.push(p.dest_filename);
            }
        }

        if !staged_ase_state_json {
            if let Some(ver) = staged_ase_payload_ver {
                let state_rel = "ark-payload/state.json";
                let state_bytes = generate_ase_loader_state_json(ver);
                if install_managed_bytes(&mut receipt, &win64, state_rel, &state_bytes, PatchModule::Perf)? {
                    files_written.push(state_rel.to_string());
                }
            }
        }

        let cfg_bytes = generate_perf_config_json(game);
        if install_managed_bytes(
            &mut receipt,
            &win64,
            PERF_CONFIG_FILENAME,
            &cfg_bytes,
            PatchModule::Perf,
        )? {
            files_written.push(PERF_CONFIG_FILENAME.to_string());
        }

        receipt.perf = Some(ModuleState {
            installed_unix_secs: now,
            version: PATCHER_VERSION.to_string(),
            launch_flags: game.launch_flags_for(PatchModule::Perf, None),
            stream_origin_url: None,
            stream_cache_mb: None,
            stream_ram_mb: None,
        });

        let steam_users = steam_root.as_deref().map(discover_localconfig_vdfs).unwrap_or_default();
        vdfs_updated = sync_steam_vdfs(&steam_users, game, &mut receipt)?;
        receipt.save(game_dir)?;
    }

    // 2. Tiny Install / Streaming (`live-stream`) in its OWN separate directory
    if let (Some(sdir), Some(payloads)) = (stream_dir.as_ref(), stream_payloads) {
        let existing_receipt = StreamInstallReceipt::load(game, sdir)?;
        // Retain an existing receipt's choices on reapply when the caller did
        // not pick a new size; only a fresh install uses the defaults. An
        // existing owner's cache never shrinks on reapply either.
        let cache_mb = match existing_receipt.as_ref().map(|r| r.stream_cache_mb) {
            Some(existing) => crate::game::resolve_stream_cache_mb(cfg.cache_mb, Some(existing)).max(existing),
            None => crate::game::resolve_stream_cache_mb(cfg.cache_mb, None),
        };
        let ram_mb = cfg.ram_mb.unwrap_or_else(|| {
            existing_receipt
                .as_ref()
                .map(|r| r.stream_ram_mb)
                .unwrap_or(DEFAULT_STREAM_RAM_MB)
        });
        let was_fresh = existing_receipt.is_none();

        let mut s_receipt = existing_receipt.unwrap_or_else(|| {
            StreamInstallReceipt::new(
                game,
                now,
                PATCHER_VERSION.to_string(),
                origin_url.clone(),
                cache_mb,
                ram_mb,
                STREAM_LAUNCHER_FILENAME.to_string(),
            )
        });
        s_receipt.installed_unix_secs = now;
        s_receipt.version = PATCHER_VERSION.to_string();
        s_receipt.stream_origin_url = origin_url.clone();
        s_receipt.stream_cache_mb = cache_mb;
        s_receipt.stream_ram_mb = ram_mb;
        s_receipt.launcher_rel_path = STREAM_LAUNCHER_FILENAME.to_string();

        let stage_res = (|| -> Result<(), String> {
            // 2a. Hydrate ONLY the minimal ~0.37 GiB ASE core non-.pak files
            //     from the existing local Steam install via safe read-only copy (Steam stays 100% untouched).
            let virtual_containers: Vec<String> = Vec::new();
            let mut utoc_files = Vec::new();
            let mut sidecar_files = Vec::new();

            if let Some(plan) = &hydration_plan {
                let outcome = StreamBootstrap::hydrate_from_plan(plan, sdir, &mut s_receipt)?;
                files_written.extend(outcome.files_written);
                utoc_files = outcome.utoc_files;
                sidecar_files = outcome.sidecar_files;
            }

            // 2b. Stage verified streaming runtime payloads (`d3d11.dll` + signed
            //     `ark-payload/` + `ark_symbols.bin`).
            let win64_prefix = "ShooterGame/Binaries/Win64";
            let mut staged_ase_payload_ver: Option<u64> = None;
            let mut staged_ase_state_json = false;

            for p in payloads {
                if let Some(fname) = p.dest_filename.strip_prefix("ark-payload/") {
                    if let Some(v) = parse_signed_payload_version(fname, ".dll") {
                        staged_ase_payload_ver = Some(v);
                    } else if fname.eq_ignore_ascii_case("state.json") {
                        staged_ase_state_json = true;
                    }
                }
                let bytes = fs::read(&p.source_path)
                    .map_err(|e| format!("Failed reading payload {}: {e}", p.source_path.display()))?;
                let rel_in_stream = format!("{win64_prefix}/{}", p.dest_filename);
                if install_stream_bytes(
                    &mut s_receipt,
                    sdir,
                    &rel_in_stream,
                    &bytes,
                    StreamFileOrigin::StagedPayload,
                )? {
                    files_written.push(rel_in_stream);
                }
            }

            if !staged_ase_state_json {
                if let Some(ver) = staged_ase_payload_ver {
                    let state_rel = format!("{win64_prefix}/ark-payload/state.json");
                    let state_bytes = generate_ase_loader_state_json(ver);
                    if install_stream_bytes(
                        &mut s_receipt,
                        sdir,
                        &state_rel,
                        &state_bytes,
                        StreamFileOrigin::GeneratedConfig,
                    )? {
                        files_written.push(state_rel);
                    }
                }
            }

            // 2c. Stage `ark-stream.json` + `Launch ARK (Stream).cmd` + `ark-stream-manifest.json`
            let cfg_rel = format!("{win64_prefix}/{STREAM_CONFIG_FILENAME}");
            let cfg_bytes = generate_stream_config_json(game, &origin_url, cache_mb, ram_mb);
            if install_stream_bytes(
                &mut s_receipt,
                sdir,
                &cfg_rel,
                &cfg_bytes,
                StreamFileOrigin::GeneratedConfig,
            )? {
                files_written.push(cfg_rel);
            }

            let launcher_bytes = generate_stream_launcher_cmd(game, &origin_url);
            if install_stream_bytes(
                &mut s_receipt,
                sdir,
                STREAM_LAUNCHER_FILENAME,
                &launcher_bytes,
                StreamFileOrigin::GeneratedConfig,
            )? {
                files_written.push(STREAM_LAUNCHER_FILENAME.to_string());
            }

            // Write initial manifest, run post-install readiness verification, then commit final
            // deterministic manifest with exact `runnable_ready` and `missing_items` status.
            let mf_rel = format!("{win64_prefix}/{STREAM_MANIFEST_FILENAME}");
            let source_steam_ref = hydration_plan.as_ref().map(|p| p.source_steam_dir.as_path());
            let mut manifest_wrote = false;
            let pre_manifest = StreamBootstrap::generate_stream_manifest_json(
                game,
                PATCHER_VERSION,
                &origin_url,
                source_steam_ref,
                s_receipt.hydrated_core_files,
                s_receipt.hydrated_core_bytes,
                s_receipt.skipped_source_bytes,
                &virtual_containers,
                &utoc_files,
                &sidecar_files,
                true,
                &[],
            );
            if !sdir.join(&mf_rel).exists() {
                manifest_wrote |= install_stream_bytes(
                    &mut s_receipt,
                    sdir,
                    &mf_rel,
                    &pre_manifest,
                    StreamFileOrigin::GeneratedConfig,
                )?;
            }

            let readiness = StreamBootstrap::verify_readiness(game, sdir, Some(&s_receipt));
            s_receipt.runnable_ready = readiness.runnable_ready;

            let final_manifest = StreamBootstrap::generate_stream_manifest_json(
                game,
                PATCHER_VERSION,
                &origin_url,
                source_steam_ref,
                s_receipt.hydrated_core_files,
                s_receipt.hydrated_core_bytes,
                s_receipt.skipped_source_bytes,
                &virtual_containers,
                &utoc_files,
                &sidecar_files,
                readiness.runnable_ready,
                &readiness.missing_items,
            );
            manifest_wrote |= install_stream_bytes(
                &mut s_receipt,
                sdir,
                &mf_rel,
                &final_manifest,
                StreamFileOrigin::GeneratedConfig,
            )?;
            if manifest_wrote {
                files_written.push(mf_rel);
            }

            s_receipt.save(sdir)?;
            Ok(())
        })();

        if let Err(err) = stage_res {
            // Transactional rollback on failed fresh install so no partial unowned folder remains.
            if was_fresh {
                for rec in s_receipt.files.values() {
                    if let Ok(safe_rel) = validate_safe_rel_path(&rec.rel_path) {
                        let full = sdir.join(&safe_rel);
                        let _ = fs::remove_file(&full);
                        prune_empty_parent_dirs(sdir, &full);
                    }
                }
                let _ = fs::remove_dir(sdir);
            }
            return Err(err);
        }
    }

    let final_perf = game_dir_opt
        .as_deref()
        .and_then(|d| PatcherReceipt::load(game, d).ok().flatten())
        .map(|r| r.perf.is_some())
        .unwrap_or(false);
    let final_stream_receipt = stream_dir
        .as_deref()
        .and_then(|d| StreamInstallReceipt::load(game, d).ok().flatten());
    let final_stream = final_stream_receipt.is_some();
    let stream_launcher_path = match (&stream_dir, &final_stream_receipt) {
        (Some(d), Some(r)) => Some(d.join(&r.launcher_rel_path)),
        _ => None,
    };
    let stream_readiness = match (&stream_dir, &final_stream_receipt) {
        (Some(d), Some(r)) => Some(StreamBootstrap::verify_readiness(game, d, Some(r))),
        _ => None,
    };

    let steam_running = cfg.steam_running_override.unwrap_or_else(is_steam_running);
    let steam_running_warning = steam_running && !vdfs_updated.is_empty();
    let current_launch_options = read_launch_previews(steam_root.as_deref(), game);

    Ok(PatchActionReport {
        game,
        action: "install".to_string(),
        modules_changed: modules.to_vec(),
        files_written,
        files_removed: Vec::new(),
        files_restored: Vec::new(),
        vdfs_updated,
        steam_running_warning,
        perf_installed: final_perf,
        stream_installed: final_stream,
        stream_dir,
        stream_launcher_path,
        stream_readiness,
        current_launch_options,
    })
}

/// Uninstall one or both patch modules (`Perf`, `Stream`):
/// - Removing `Perf` reverts ONLY the Steam Win64 perf files & restores Steam `localconfig.vdf`.
/// - Removing `Stream` deletes ONLY our manifest-tracked files inside the separate stream directory
///   and deletes the stream directory itself if empty (NEVER touching the full Steam install or
///   any saves/files outside our manifest).
pub fn uninstall_modules(
    cfg: &PatcherConfig,
    game: Game,
    modules: &[PatchModule],
) -> Result<PatchActionReport, String> {
    if modules.is_empty() {
        return Err("Select at least one patch module to uninstall.".into());
    }

    let remove_perf = modules.contains(&PatchModule::Perf);
    let remove_stream = modules.contains(&PatchModule::Stream);

    let steam_root = resolve_steam_root(cfg.steam_root_override.as_deref());
    let (game_dir_opt, _) = resolve_game_dir(cfg, game);
    let stream_dir_opt = resolve_stream_dir(cfg, game, steam_root.as_deref(), game_dir_opt.as_deref());

    let mut actually_removed_modules = Vec::new();
    let mut files_removed = Vec::new();
    let mut files_restored = Vec::new();
    let mut vdfs_updated = Vec::new();

    // 1. Uninstall Performance & Bug Fixes (`client-perf`) from existing Steam install
    if remove_perf {
        let valid_game_dir = match &game_dir_opt {
            Some(dir) if game.validate_install_dir(dir).is_ok() => Some(dir.clone()),
            Some(dir) if !remove_stream => {
                game.validate_install_dir(dir)?;
                None
            }
            None if !remove_stream => {
                return Err(format!(
                    "{} install folder not found. Select the game folder first.",
                    game.display_name()
                ));
            }
            _ => None,
        };

        if let Some(game_dir) = valid_game_dir {
            if let Some(mut receipt) = PatcherReceipt::load(game, &game_dir)? {
                let win64 = game.win64_dir(&game_dir);
                if receipt.perf.take().is_some() {
                    actually_removed_modules.push(PatchModule::Perf);
                }

                let mut empty_keys = Vec::new();
                for (key, rec) in receipt.files.iter_mut() {
                    rec.owners.retain(|o| *o != PatchModule::Perf);
                    if rec.owners.is_empty() {
                        let full = win64.join(&rec.rel_path);
                        if full.exists() {
                            fs::remove_file(&full).map_err(|e| format!("Failed removing {}: {e}", full.display()))?;
                            files_removed.push(rec.rel_path.clone());
                        }
                        let mut restored_here = false;
                        if let Some(bak_name) = &rec.preexisting_backup {
                            let bak_path = win64.join(bak_name);
                            if bak_path.exists() {
                                fs::rename(&bak_path, &full).map_err(|e| {
                                    format!(
                                        "Failed restoring preexisting {} from {}: {e}",
                                        full.display(),
                                        bak_path.display()
                                    )
                                })?;
                                files_restored.push(rec.rel_path.clone());
                                restored_here = true;
                            }
                        }
                        if !restored_here {
                            prune_empty_parent_dirs(&win64, &full);
                        }
                        empty_keys.push(key.clone());
                    }
                }
                for k in empty_keys {
                    receipt.files.remove(&k);
                }

                let mut steam_users = steam_root.as_deref().map(discover_localconfig_vdfs).unwrap_or_default();
                for recorded in receipt.steam_users.values() {
                    let p = PathBuf::from(&recorded.vdf_path);
                    if p.is_file() && !steam_users.iter().any(|u| u.account_id == recorded.account_id) {
                        steam_users.push(SteamUserConfig {
                            account_id: recorded.account_id.clone(),
                            vdf_path: p,
                            backup_path: PathBuf::from(&recorded.backup_path),
                        });
                    }
                }
                vdfs_updated = sync_steam_vdfs(&steam_users, game, &mut receipt)?;

                if receipt.any_installed() {
                    receipt.save(&game_dir)?;
                } else {
                    PatcherReceipt::remove_from_disk(game, &game_dir)?;
                    files_removed.push(crate::manifest::RECEIPT_FILENAME.to_string());
                }
            }
        }
    }

    // 2. Uninstall Tiny Install (`live-stream`) from its separate managed directory ONLY
    if remove_stream {
        if let Some(sdir) = &stream_dir_opt {
            if let Some(s_receipt) = StreamInstallReceipt::load(game, sdir)? {
                // Re-verify safety guard before deleting any file: never touch full Steam install or parent dirs.
                validate_stream_dir(game, sdir, steam_root.as_deref(), game_dir_opt.as_deref())?;
                actually_removed_modules.push(PatchModule::Stream);

                for rec in s_receipt.files.values() {
                    let safe_rel = validate_safe_rel_path(&rec.rel_path)?;
                    let full = sdir.join(&safe_rel);
                    if full.exists() {
                        fs::remove_file(&full).map_err(|e| format!("Failed removing {}: {e}", full.display()))?;
                        files_removed.push(rec.rel_path.clone());
                    }
                    prune_empty_parent_dirs(sdir, &full);
                }

                StreamInstallReceipt::remove_from_disk(sdir)?;
                files_removed.push(STREAM_RECEIPT_FILENAME.to_string());

                // Delete the separate stream root ONLY if it is now strictly empty —
                // preserves any user saves or personal files outside our manifest!
                let _ = fs::remove_dir(sdir);
            }
        } else if !remove_perf {
            return Err("No separate Tiny Install folder found to remove.".into());
        }
    }

    let final_perf = game_dir_opt
        .as_deref()
        .and_then(|d| PatcherReceipt::load(game, d).ok().flatten())
        .map(|r| r.perf.is_some())
        .unwrap_or(false);
    let final_stream_receipt = stream_dir_opt
        .as_deref()
        .and_then(|d| StreamInstallReceipt::load(game, d).ok().flatten());
    let final_stream = final_stream_receipt.is_some();
    let stream_launcher_path = match (&stream_dir_opt, &final_stream_receipt) {
        (Some(d), Some(r)) => Some(d.join(&r.launcher_rel_path)),
        _ => None,
    };
    let stream_readiness = match (&stream_dir_opt, &final_stream_receipt) {
        (Some(d), Some(r)) => Some(StreamBootstrap::verify_readiness(game, d, Some(r))),
        _ => None,
    };

    let steam_running = cfg.steam_running_override.unwrap_or_else(is_steam_running);
    let steam_running_warning = steam_running && !vdfs_updated.is_empty();
    let current_launch_options = read_launch_previews(steam_root.as_deref(), game);

    Ok(PatchActionReport {
        game,
        action: "uninstall".to_string(),
        modules_changed: actually_removed_modules,
        files_written: Vec::new(),
        files_removed,
        files_restored,
        vdfs_updated,
        steam_running_warning,
        perf_installed: final_perf,
        stream_installed: final_stream,
        stream_dir: stream_dir_opt,
        stream_launcher_path,
        stream_readiness,
        current_launch_options,
    })
}

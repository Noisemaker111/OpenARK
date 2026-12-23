// install.rs — Transactional module install/uninstall: managed bytes, generated configs/launchers, and receipts.

use super::steam::sync_steam_vdfs;
use super::*;

fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut backoff_ms = 50u64;
    let mut last_err = None;
    for attempt in 0..5 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
                    backoff_ms = (backoff_ms * 2).min(400);
                }
            }
        }
    }
    Err(last_err.expect("retry loop always runs"))
}

/// Commit `tmp` (already fully written + synced) over `dest` without ever leaving `dest`
/// missing: `dest -> dest.arkold`, `tmp -> dest`, then delete `.arkold` best-effort. If the
/// `tmp -> dest` rename fails, `.arkold` is restored to `dest` so the old file survives.
fn commit_tmp(tmp: &Path, dest: &Path) -> Result<(), String> {
    let old = dest.with_extension(format!(
        "{}.arkold",
        dest.extension().and_then(|e| e.to_str()).unwrap_or("tmp")
    ));
    let had_dest = dest.exists();
    if had_dest {
        rename_with_retry(dest, &old)
            .map_err(|e| format!("Failed moving {} aside to {}: {e}", dest.display(), old.display()))?;
    }
    match rename_with_retry(tmp, dest) {
        Ok(()) => {
            if had_dest {
                let _ = fs::remove_file(&old);
            }
            Ok(())
        }
        Err(e) => {
            if had_dest {
                let _ = rename_with_retry(&old, dest);
            }
            Err(format!("Failed committing {}: {e}", dest.display()))
        }
    }
}

/// Write a file atomically in `dir` via sibling `.arktmp` + fsync + rename. The destination is
/// NEVER removed before the replacement is ready: on Windows a locked/in-use `dest` rename is
/// retried with backoff, and a failed swap restores the previous file (see [`commit_tmp`]).
pub(crate) fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
        }
    }
    let tmp = dest.with_extension(format!(
        "{}.arktmp",
        dest.extension().and_then(|e| e.to_str()).unwrap_or("tmp")
    ));
    {
        let mut f = fs::File::create(&tmp).map_err(|e| format!("Failed writing {}: {e}", tmp.display()))?;
        f.write_all(bytes).and_then(|_| f.sync_all()).map_err(|e| format!("Failed writing {}: {e}", tmp.display()))?;
    }
    match commit_tmp(&tmp, dest) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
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

/// Loader state for a newly committed payload version. `prev_version` preserves the prior
/// verified `active_version` so `ark-loader` always has a rollback target — upgrading
/// v1017 -> v1018 records `prev_version: 1017`, never zeroed.
fn generate_ase_loader_state_json_with_prev(version: u64, prev_version: u64) -> Vec<u8> {
    let prev_version = if prev_version == version { 0 } else { prev_version };
    format!(
        "{{\"highest_version\":{version},\"active_version\":{version},\"prev_version\":{prev_version},\"pending_probe\":0,\"failed_versions\":[]}}\n"
    )
    .into_bytes()
}

/// `(active_version, prev_version)` of the currently installed *verified* payload in
/// `win64/ark-payload/state.json` (both 0 when absent/invalid). Only a payload that passes
/// full verification counts as a rollback target.
fn prior_verified_versions(win64: &Path) -> (u64, u64) {
    let pdir = win64.join("ark-payload");
    let Ok(active) = crate::payloads::validate_installed_loader_state(&pdir) else { return (0, 0) };
    let prev = fs::read(pdir.join("state.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["prev_version"].as_u64())
        .unwrap_or(0);
    (active, prev)
}

fn prev_for_upgrade(win64: &Path, new_version: u64) -> u64 {
    let (active, prev) = prior_verified_versions(win64);
    if active != 0 && active != new_version {
        active
    } else {
        prev
    }
}

/// `ShooterGame.exe` pids running from `win64` (another install's game never counts).
fn running_game_pids(win64: &Path, game: Game) -> Vec<u32> {
    crate::api::process::pids_in(win64, game.exe_name())
}

/// True when any staged loader (`d3d11.dll`) byte differs from the installed one — the file
/// that cannot be replaced while the game holds it locked.
fn loader_needs_swap(payloads: &[crate::payloads::ResolvedPayloadFile], win64: &Path) -> bool {
    payloads.iter().filter(|p| p.dest_filename.eq_ignore_ascii_case("d3d11.dll")).any(|p| match fs::read(&p.source_path) {
        Ok(bytes) => sha256_file(&win64.join("d3d11.dll")).map(|(h, _)| h != sha256_bytes(&bytes)).unwrap_or(true),
        Err(_) => false,
    })
}

/// If the game is running from `win64` and the loader itself must change, refuse with the pid
/// and path named — never leave a half-patched install behind a locked `d3d11.dll`. When only
/// the payload changes, the caller live-swaps it instead (`stage_live` / `swap-now.txt`).
fn refuse_if_loader_locked(
    payloads: &[crate::payloads::ResolvedPayloadFile],
    win64: &Path,
    game: Game,
) -> Result<Vec<u32>, String> {
    let pids = running_game_pids(win64, game);
    if !pids.is_empty() && loader_needs_swap(payloads, win64) {
        return Err(format!(
            "{} (pid {}) is running from {} and d3d11.dll/the loader must change, but it is locked. \
             Close ARK, or let the payload-only live swap update the game fixes without restarting.",
            game.exe_name(),
            pids[0],
            win64.display()
        ));
    }
    Ok(pids)
}

/// True when `rel_path` is a signed-payload file (`ark-payload/payload-v<N>.{dll,manifest.json}`,
/// any prefix) for a version other than `keep_version`. Such Tiny receipt entries are stale once
/// a different payload version is staged: keeping them makes verify report "Missing stream file"
/// for files the superseded version no longer needs (Stage 24.6 #3).
fn is_stale_signed_payload_rel(rel_path: &str, keep_version: u64) -> bool {
    let norm = rel_path.replace('\\', "/");
    let mut parts = norm.rsplitn(2, '/');
    let Some(file) = parts.next() else { return false };
    let Some(dir) = parts.next() else { return false };
    if !dir.rsplit('/').next().is_some_and(|d| d.eq_ignore_ascii_case("ark-payload")) {
        return false;
    }
    let version = parse_signed_payload_version(file, ".dll")
        .or_else(|| parse_signed_payload_version(file, ".manifest.json"));
    version.is_some_and(|v| v != keep_version)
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

fn generate_stream_config_json(game: Game, origin_url: &str, ram_mb: u32) -> Vec<u8> {
    let doc = serde_json::json!({
        "schema_version": 1,
        "product": "live-stream",
        "game": game.short_id(),
        "managed_by": "ark-patcher",
        "version": PATCHER_VERSION,
        "install_mode": "separate",
        "separate_install": true,
        // Tiny gets the same fixes as the full install (browser, FPS, HUD); only loadfix's disk
        // path stays off because streaming replaces it (`ActivationPlan::compute`).
        "perf_hooks_enabled": true,
        "origin_url": origin_url,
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
    let mut files_removed = Vec::new();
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
        // Locked-game guard: a loader change while ShooterGame.exe runs from this Win64 is
        // refused by name (pid + path); a payload-only change live-swaps via swap-now.txt.
        let running_pids = refuse_if_loader_locked(&payloads, &win64, game)?;
        let payload_ver_for_guard = payloads
            .iter()
            .find_map(|p| parse_signed_payload_version(p.dest_filename.strip_prefix("ark-payload/")?, ".dll"));
        let mut live_swapped_payload = false;
        if !running_pids.is_empty() {
            if let (Some(ver), Some(src)) = (
                payload_ver_for_guard,
                payloads.iter().find(|p| p.dest_filename.starts_with("ark-payload/")).and_then(|p| p.source_path.parent().and_then(Path::parent).map(Path::to_path_buf)),
            ) {
                crate::payload_release::stage_live(&src, &win64, ver).map_err(|e| {
                    format!(
                        "{} (pid {}) is running from {}; live payload swap failed: {e}",
                        game.exe_name(),
                        running_pids[0],
                        win64.display()
                    )
                })?;
                live_swapped_payload = true;
            }
        }
        // Preserve the prior verified active_version as the rollback target (prev_version).
        let prior_prev = payload_ver_for_guard.map(|v| prev_for_upgrade(&win64, v)).unwrap_or(0);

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
            if live_swapped_payload && p.dest_filename.starts_with("ark-payload/") {
                continue;
            }
            let bytes = fs::read(&p.source_path)
                .map_err(|e| format!("Failed reading payload {}: {e}", p.source_path.display()))?;
            if install_managed_bytes(&mut receipt, &win64, &p.dest_filename, &bytes, PatchModule::Perf)? {
                files_written.push(p.dest_filename);
            }
        }

        // Always commit generated loader state carrying prev_version (the prior verified
        // active) rather than a bundle state.json that zeroes the rollback target. A live
        // swap leaves state to the running loader that performs the swap.
        let _ = staged_ase_state_json;
        if !live_swapped_payload {
            if let Some(ver) = staged_ase_payload_ver {
                let state_rel = "ark-payload/state.json";
                let state_bytes = generate_ase_loader_state_json_with_prev(ver, prior_prev);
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
            stream_ram_mb: None,
        });

        let steam_users = steam_root.as_deref().map(discover_localconfig_vdfs).unwrap_or_default();
        vdfs_updated = sync_steam_vdfs(&steam_users, game, &mut receipt)?;
        if let Err(err) = crate::builtin_mods::ensure_installed(&game_dir.join("ShooterGame/Content/Mods")) {
            eprintln!("openark: warning: {err}");
        }
        receipt.save(game_dir)?;
    }

    // 2. Tiny Install / Streaming (`live-stream`) in its OWN separate directory
    if let (Some(sdir), Some(payloads)) = (stream_dir.as_ref(), stream_payloads) {
        let existing_receipt = StreamInstallReceipt::load(game, sdir)?;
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
                ram_mb,
                STREAM_LAUNCHER_FILENAME.to_string(),
            )
        });
        s_receipt.installed_unix_secs = now;
        s_receipt.version = PATCHER_VERSION.to_string();
        s_receipt.stream_origin_url = origin_url.clone();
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
            let tiny_win64 = sdir.join(win64_prefix);
            let running_pids = refuse_if_loader_locked(&payloads, &tiny_win64, game)?;
            let payload_ver_for_guard = payloads
                .iter()
                .find_map(|p| parse_signed_payload_version(p.dest_filename.strip_prefix("ark-payload/")?, ".dll"));
            let mut live_swapped_payload = false;
            if !running_pids.is_empty() {
                if let (Some(ver), Some(src)) = (
                    payload_ver_for_guard,
                    payloads.iter().find(|p| p.dest_filename.starts_with("ark-payload/")).and_then(|p| p.source_path.parent().and_then(Path::parent).map(Path::to_path_buf)),
                ) {
                    crate::payload_release::stage_live(&src, &tiny_win64, ver).map_err(|e| {
                        format!(
                            "{} (pid {}) is running from {}; live payload swap failed: {e}",
                            game.exe_name(),
                            running_pids[0],
                            tiny_win64.display()
                        )
                    })?;
                    live_swapped_payload = true;
                }
            }
            let prior_prev = payload_ver_for_guard.map(|v| prev_for_upgrade(&tiny_win64, v)).unwrap_or(0);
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
                if live_swapped_payload
                    && (p.dest_filename.starts_with("ark-payload/") || p.dest_filename == "ark_symbols.bin")
                {
                    continue;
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

            let _ = staged_ase_state_json;
            if !live_swapped_payload {
                if let Some(ver) = staged_ase_payload_ver {
                    let state_rel = format!("{win64_prefix}/ark-payload/state.json");
                    let state_bytes = generate_ase_loader_state_json_with_prev(ver, prior_prev);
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

            if let Err(err) = crate::builtin_mods::ensure_installed(&sdir.join("ShooterGame/Content/Mods")) {
                eprintln!("openark: warning: {err}");
            }

            // Drop receipt entries (and files) for superseded signed-payload versions:
            // the staged version above is now the only one state.json can point at, and
            // leftover entries for e.g. payload-v1010.* after a move to v1009 would make
            // verify report "Missing stream file" (Stage 24.6 #3). Skipped after a live swap:
            // the running loader keeps its rollback target until it swaps.
            if let Some(ver) = (!live_swapped_payload).then_some(staged_ase_payload_ver).flatten() {
                let stale_keys: Vec<String> = s_receipt
                    .files
                    .iter()
                    .filter(|(_, r)| is_stale_signed_payload_rel(&r.rel_path, ver))
                    .map(|(k, _)| k.clone())
                    .collect();
                for key in stale_keys {
                    if let Some(rec) = s_receipt.files.remove(&key) {
                        if let Ok(safe_rel) = validate_safe_rel_path(&rec.rel_path) {
                            let full = sdir.join(&safe_rel);
                            if full.exists() {
                                let _ = fs::remove_file(&full);
                                prune_empty_parent_dirs(sdir, &full);
                            }
                        }
                        files_removed.push(rec.rel_path);
                    }
                }
            }

            // 2b'. Steam origin: track the depot manifests the walkthrough copied into
            //      `OpenARK/steam/` (Steam deletes its own depotcache copies on uninstall, so
            //      these may be the only ones left). The base manifest for the origin gid must exist.
            if let Some((depot, gid)) = parse_steam_origin(&origin_url) {
                let dir = sdir.join(STEAM_MANIFEST_DIR);
                let base = steam_manifest_file_name(depot, gid);
                if !dir.join(&base).is_file() {
                    return Err("Steam's file list for ARK is missing. Run Tiny Install again.".into());
                }
                let mut names: Vec<String> = fs::read_dir(&dir)
                    .map_err(|e| format!("Failed reading {}: {e}", dir.display()))?
                    .flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| n.ends_with(".manifest"))
                    .collect();
                names.sort();
                for name in names {
                    let bytes = fs::read(dir.join(&name)).map_err(|e| format!("Failed reading {name}: {e}"))?;
                    let rel = format!("{STEAM_MANIFEST_DIR}/{name}");
                    if install_stream_bytes(&mut s_receipt, sdir, &rel, &bytes, StreamFileOrigin::GeneratedConfig)? {
                        files_written.push(rel);
                    }
                }
            }

            // 2c. Stage `ark-stream.json` + `Launch ARK (Stream).cmd` + `ark-stream-manifest.json`
            let cfg_rel = format!("{win64_prefix}/{STREAM_CONFIG_FILENAME}");
            let cfg_bytes = generate_stream_config_json(game, &origin_url, ram_mb);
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
            // Copied Steam manifests stay: Steam may already have deleted its own copies, and a
            // retry needs them.
            if was_fresh {
                let manifest_prefix = StreamInstallReceipt::file_key(&format!("{STEAM_MANIFEST_DIR}/"));
                for rec in s_receipt
                    .files
                    .values()
                    .filter(|r| !StreamInstallReceipt::file_key(&r.rel_path).starts_with(&manifest_prefix))
                {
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
        files_removed,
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

#[cfg(test)]
mod tests {
    use super::{
        commit_tmp, generate_ase_loader_state_json_with_prev, is_stale_signed_payload_rel, write_atomic,
    };
    use std::fs;
    use std::io::Write;

    #[test]
    fn write_atomic_replaces_in_place_and_leaves_no_scratch_files() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("nested").join("file.bin");
        write_atomic(&dest, b"v1").unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"v1");
        write_atomic(&dest, b"v2-longer").unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"v2-longer");
        let leftovers: Vec<String> = fs::read_dir(dest.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers, ["file.bin"], "no .arktmp/.arkold remains: {leftovers:?}");
    }

    #[test]
    fn write_atomic_rollback_preserves_dest_when_the_swap_cannot_commit() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("payload.bin");
        fs::write(&dest, b"known-good").unwrap();
        // Block the dest -> .arkold move with a non-empty directory at the .arkold path:
        // the commit must fail and the known-good dest must survive untouched.
        let blocker = dir.path().join("payload.bin.arkold");
        fs::create_dir_all(&blocker).unwrap();
        fs::write(blocker.join("occupant"), b"x").unwrap();
        let tmp = dir.path().join("payload.bin.arktmp");
        {
            let mut f = fs::File::create(&tmp).unwrap();
            f.write_all(b"replacement").unwrap();
            f.sync_all().unwrap();
        }
        assert!(commit_tmp(&tmp, &dest).is_err(), "swap blocked by .arkold occupant must fail");
        assert_eq!(fs::read(&dest).unwrap(), b"known-good", "dest preserved on failed swap");
        assert!(write_atomic(&dest, b"replacement").is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"known-good", "write_atomic never leaves dest missing");
        // Also prove rollback when dest -> .arkold succeeds but tmp -> dest fails:
        fs::remove_dir_all(&blocker).unwrap();
        let missing_tmp = dir.path().join("does-not-exist.arktmp");
        assert!(commit_tmp(&missing_tmp, &dest).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"known-good", "rollback restores dest from .arkold");
    }

    #[test]
    fn prev_version_is_preserved_across_a_payload_upgrade() {
        // v1017 -> v1018: the prior verified active becomes the rollback target.
        let s1018 = String::from_utf8(generate_ase_loader_state_json_with_prev(1018, 1017)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&s1018).unwrap();
        assert_eq!(v["active_version"], 1018);
        assert_eq!(v["highest_version"], 1018);
        assert_eq!(v["prev_version"], 1017, "rollback target preserved, never zeroed on upgrade");
        // Same-version reinstall keeps the recorded prev rather than naming itself.
        let again = String::from_utf8(generate_ase_loader_state_json_with_prev(1018, 1018)).unwrap();
        assert!(again.contains("\"prev_version\":0"), "self-prev collapses to 0: {again}");
        // Fresh install: no prior.
        let fresh = String::from_utf8(generate_ase_loader_state_json_with_prev(1018, 0)).unwrap();
        assert!(fresh.contains("\"prev_version\":0"));
    }

    #[test]
    fn stale_signed_payload_detection_is_scoped_to_other_versions() {
        let tiny = "ShooterGame/Binaries/Win64/ark-payload";
        assert!(is_stale_signed_payload_rel(&format!("{tiny}/payload-v1010.dll"), 1009));
        assert!(is_stale_signed_payload_rel(&format!("{tiny}/payload-v1010.manifest.json"), 1009));
        assert!(is_stale_signed_payload_rel(r"ShooterGame\Binaries\Win64\ARK-PAYLOAD\payload-v1010.dll", 1009));
        assert!(!is_stale_signed_payload_rel(&format!("{tiny}/payload-v1009.dll"), 1009));
        assert!(!is_stale_signed_payload_rel(&format!("{tiny}/payload-v1009.manifest.json"), 1009));
        assert!(!is_stale_signed_payload_rel(&format!("{tiny}/state.json"), 1009));
        assert!(!is_stale_signed_payload_rel("ShooterGame/Binaries/Win64/d3d11.dll", 1009));
        assert!(!is_stale_signed_payload_rel("payload-v1010.dll", 1009), "no ark-payload dir: not a receipt path");
        assert!(!is_stale_signed_payload_rel(&format!("{tiny}/payload-vX.dll"), 1009));
    }
}

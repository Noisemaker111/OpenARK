// steam.rs — Live Steam status inspection and localconfig.vdf launch-flag synchronization.

use super::install::write_atomic;
use super::*;
use crate::payloads::{is_loader_state_rel_path, validate_installed_loader_state};

/// Inspect complete live installation status for `game` (read-only, never mutates disk).
pub fn inspect_status(cfg: &PatcherConfig, game: Game) -> GameStatus {
    let steam_root = resolve_steam_root(cfg.steam_root_override.as_deref());
    let (game_dir, size_on_disk_bytes) = resolve_game_dir(cfg, game);
    let stream_dir = resolve_stream_dir(cfg, game, steam_root.as_deref(), game_dir.as_deref());
    let steam_running = cfg.steam_running_override.unwrap_or_else(is_steam_running);
    let payloads = probe_payload_availability(game, cfg.payload_dir_override.as_deref());
    let steam_users = read_launch_previews(steam_root.as_deref(), game);

    let (game_dir_valid, game_dir_error) = match &game_dir {
        Some(dir) => match game.validate_install_dir(dir) {
            Ok(()) => (true, None),
            Err(e) => (false, Some(e)),
        },
        None => (
            false,
            Some(format!(
                "{} install folder not detected automatically. Use Browse to pick it.",
                game.display_name()
            )),
        ),
    };

    let (stream_dir_valid, stream_dir_error) = match &stream_dir {
        Some(dir) => match validate_stream_dir(game, dir, steam_root.as_deref(), game_dir.as_deref()) {
            Ok(()) => (true, None),
            Err(e) => (false, Some(e)),
        },
        None => (false, Some("Pick a separate folder for Tiny Install.".to_string())),
    };

    let mut perf_installed = false;
    let mut stream_installed = false;
    let mut managed_files = Vec::new();
    let mut stream_managed_files = Vec::new();
    let mut stream_launcher_path = None;
    let mut stream_readiness = None;
    let mut integrity_warnings = Vec::new();

    if let Some(dir) = &game_dir {
        if game_dir_valid {
            match PatcherReceipt::load(game, dir) {
                Ok(Some(receipt)) => {
                    perf_installed = receipt.perf.is_some();
                    let win64 = game.win64_dir(dir);
                    for rec in receipt.files.values() {
                        managed_files.push(rec.rel_path.clone());
                        let full = win64.join(&rec.rel_path);
                        if !full.exists() {
                            integrity_warnings.push(format!("Missing managed file: {}", rec.rel_path));
                        } else if is_loader_state_rel_path(&rec.rel_path) {
                            // `ark-loader` legitimately rewrites state.json on payload update/rollback,
                            // so its install-time receipt hash is not immutable. Require instead valid
                            // loader state whose active signed bundle verifies (size/hash/ABI).
                            if let Some(parent) = full.parent() {
                                if let Err(e) = validate_installed_loader_state(parent) {
                                    integrity_warnings.push(format!("Invalid loader state {}: {e}", rec.rel_path));
                                }
                            }
                        } else if let Ok((actual, _)) = sha256_file(&full) {
                            if actual != rec.sha256 {
                                integrity_warnings.push(format!("Modified on disk since install: {}", rec.rel_path));
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => integrity_warnings.push(e),
            }
        }
    }

    if let Some(sdir) = &stream_dir {
        match StreamInstallReceipt::load(game, sdir) {
            Ok(Some(receipt)) => {
                stream_installed = true;
                let launcher = sdir.join(&receipt.launcher_rel_path);
                if launcher.exists() {
                    stream_launcher_path = Some(launcher);
                }
                for rec in receipt.files.values() {
                    stream_managed_files.push(rec.rel_path.clone());
                    let full = sdir.join(&rec.rel_path);
                    if !full.exists() {
                        integrity_warnings.push(format!("Missing stream file: {}", rec.rel_path));
                    } else if is_loader_state_rel_path(&rec.rel_path) {
                        // Mutable loader state (see Perf branch above): validate semantically
                        // against its active signed bundle instead of the install-time hash.
                        if let Some(parent) = full.parent() {
                            if let Err(e) = validate_installed_loader_state(parent) {
                                integrity_warnings.push(format!("Invalid loader state {}: {e}", rec.rel_path));
                            }
                        }
                    } else if rec.origin == StreamFileOrigin::HydratedCore {
                        // Fast metadata check for hydrated core files (up to ~370 MiB) so UI status stays <5 ms.
                        if let Ok(meta) = fs::metadata(&full) {
                            if meta.len() != rec.bytes {
                                integrity_warnings.push(format!("Modified stream file on disk: {}", rec.rel_path));
                            }
                        }
                    } else if let Ok((actual, _)) = sha256_file(&full) {
                        if actual != rec.sha256 {
                            integrity_warnings.push(format!("Modified stream file on disk: {}", rec.rel_path));
                        }
                    }
                }
                stream_readiness = Some(StreamBootstrap::verify_readiness(game, sdir, Some(&receipt)));
            }
            Ok(None) => {}
            Err(e) => integrity_warnings.push(e),
        }
    }

    GameStatus {
        game,
        display_name: game.display_name().to_string(),
        steam_app_id: game.steam_app_id(),
        steam_root,
        game_dir,
        game_dir_valid,
        game_dir_error,
        stream_dir,
        stream_dir_valid,
        stream_dir_error,
        stream_launcher_path,
        stream_readiness,
        size_on_disk_bytes,
        steam_running,
        perf_installed,
        stream_installed,
        managed_files,
        stream_managed_files,
        integrity_warnings,
        steam_users,
        payloads,
    }
}

/// Sync all discovered Steam `localconfig.vdf` files with `receipt.desired_launch_flags()`.
pub(super) fn sync_steam_vdfs(
    steam_users: &[SteamUserConfig],
    game: Game,
    receipt: &mut PatcherReceipt,
) -> Result<Vec<PathBuf>, String> {
    let desired = receipt.desired_launch_flags();
    let app_id = game.steam_app_id_str();
    let mut updated_paths = Vec::new();

    for user in steam_users {
        let raw = fs::read_to_string(&user.vdf_path)
            .map_err(|e| format!("Failed reading {}: {e}", user.vdf_path.display()))?;
        let mut doc = VdfDoc::parse(&raw).map_err(|e| format!("Failed parsing {}: {e}", user.vdf_path.display()))?;

        let current_opt = doc.get_launch_options(app_id).map(ToString::to_string);
        let state = receipt
            .steam_users
            .entry(user.account_id.clone())
            .or_insert_with(|| SteamUserVdfState {
                account_id: user.account_id.clone(),
                vdf_path: user.vdf_path.display().to_string(),
                backup_path: user.backup_path.display().to_string(),
                original_launch_options: current_opt.clone(),
                managed_flags_applied: Vec::new(),
            });

        if !user.backup_path.exists() {
            fs::copy(&user.vdf_path, &user.backup_path)
                .map_err(|e| format!("Failed creating VDF backup {}: {e}", user.backup_path.display()))?;
        }

        let current_str = current_opt.as_deref().unwrap_or("");
        let (reconciled, newly_managed) = reconcile_launch_options(current_str, &state.managed_flags_applied, &desired);

        if desired.is_empty() {
            let orig_tokens = state
                .original_launch_options
                .as_deref()
                .map(split_launch_tokens)
                .unwrap_or_default();
            let remaining_tokens = split_launch_tokens(&reconciled);

            if remaining_tokens == orig_tokens {
                match &state.original_launch_options {
                    Some(orig_verbatim) => {
                        doc.set_launch_options(app_id, orig_verbatim.clone())?;
                    }
                    None => {
                        doc.remove_launch_options(app_id);
                    }
                }
            } else if reconciled.is_empty() {
                doc.remove_launch_options(app_id);
            } else {
                doc.set_launch_options(app_id, reconciled)?;
            }
            state.managed_flags_applied.clear();
        } else {
            doc.set_launch_options(app_id, reconciled)?;
            state.managed_flags_applied = newly_managed;
        }

        let serialized = doc.serialize();
        if serialized != raw {
            write_atomic(&user.vdf_path, serialized.as_bytes())?;
            updated_paths.push(user.vdf_path.clone());
        }
    }

    Ok(updated_paths)
}

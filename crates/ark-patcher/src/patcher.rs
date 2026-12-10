// patcher.rs — Core transactional installer/uninstaller shared by GUI and CLI: atomic Win64 file install, ref-counted shared loaders, and surgical Steam localconfig.vdf LaunchOptions management.

use crate::game::{
    DEFAULT_STREAM_CACHE_MB, DEFAULT_STREAM_ORIGIN_URL, DEFAULT_STREAM_RAM_MB, Game, PatchModule,
};
use crate::manifest::{
    ManagedFileRecord, ModuleState, PatcherReceipt, SteamUserVdfState, sha256_bytes, sha256_file,
};
use crate::payloads::{
    PayloadAvailability, parse_signed_payload_version, probe_payload_availability,
    resolve_module_payloads,
};
use crate::steam::{
    SteamUserConfig, detect_game_install, discover_localconfig_vdfs, is_steam_running,
    resolve_steam_root,
};
use crate::vdf::{VdfDoc, reconcile_launch_options, split_launch_tokens};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PERF_CONFIG_FILENAME: &str = "ark-perf.json";
pub const STREAM_CONFIG_FILENAME: &str = "ark-stream.json";
pub const PATCHER_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Default)]
pub struct PatcherConfig {
    pub steam_root_override: Option<PathBuf>,
    pub game_dir_override: Option<PathBuf>,
    pub payload_dir_override: Option<PathBuf>,
    pub stream_origin_url: Option<String>,
    pub cache_mb: Option<u32>,
    pub ram_mb: Option<u32>,
    /// Override for tests/screenshots so GUI/CLI can deterministically show or hide the Steam-running notice.
    pub steam_running_override: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SteamLaunchPreview {
    pub account_id: String,
    pub vdf_path: PathBuf,
    pub launch_options: String,
    pub backup_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameStatus {
    pub game: Game,
    pub display_name: String,
    pub steam_app_id: u32,
    pub steam_root: Option<PathBuf>,
    pub game_dir: Option<PathBuf>,
    pub game_dir_valid: bool,
    pub game_dir_error: Option<String>,
    pub size_on_disk_bytes: Option<u64>,
    pub steam_running: bool,
    pub perf_installed: bool,
    pub stream_installed: bool,
    pub managed_files: Vec<String>,
    pub integrity_warnings: Vec<String>,
    pub steam_users: Vec<SteamLaunchPreview>,
    pub payloads: PayloadAvailability,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchActionReport {
    pub game: Game,
    pub action: String,
    pub modules_changed: Vec<PatchModule>,
    pub files_written: Vec<String>,
    pub files_removed: Vec<String>,
    pub files_restored: Vec<String>,
    pub vdfs_updated: Vec<PathBuf>,
    pub steam_running_warning: bool,
    pub perf_installed: bool,
    pub stream_installed: bool,
    pub current_launch_options: Vec<SteamLaunchPreview>,
}

fn unix_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn resolve_game_dir(cfg: &PatcherConfig, game: Game) -> (Option<PathBuf>, Option<u64>) {
    if let Some(dir) = &cfg.game_dir_override {
        return (Some(dir.clone()), None);
    }
    if let Some(steam_root) = resolve_steam_root(cfg.steam_root_override.as_deref()) {
        if let Some(detected) = detect_game_install(&steam_root, game) {
            return (Some(detected.install_dir), detected.size_on_disk_bytes);
        }
    }
    (None, None)
}

fn read_launch_previews(steam_root: Option<&Path>, game: Game) -> Vec<SteamLaunchPreview> {
    let Some(root) = steam_root else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for user in discover_localconfig_vdfs(root) {
        let opts = fs::read_to_string(&user.vdf_path)
            .ok()
            .and_then(|raw| VdfDoc::parse(&raw).ok())
            .and_then(|doc| doc.get_launch_options(game.steam_app_id_str()).map(str::to_string))
            .unwrap_or_default();
        out.push(SteamLaunchPreview {
            account_id: user.account_id,
            vdf_path: user.vdf_path,
            launch_options: opts,
            backup_exists: user.backup_path.exists(),
        });
    }
    out
}

/// Inspect complete live installation status for `game` (read-only, never mutates disk).
pub fn inspect_status(cfg: &PatcherConfig, game: Game) -> GameStatus {
    let steam_root = resolve_steam_root(cfg.steam_root_override.as_deref());
    let (game_dir, size_on_disk_bytes) = resolve_game_dir(cfg, game);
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

    let mut perf_installed = false;
    let mut stream_installed = false;
    let mut managed_files = Vec::new();
    let mut integrity_warnings = Vec::new();

    if let Some(dir) = &game_dir {
        if game_dir_valid {
            match PatcherReceipt::load(game, dir) {
                Ok(Some(receipt)) => {
                    perf_installed = receipt.perf.is_some();
                    stream_installed = receipt.stream.is_some();
                    let win64 = game.win64_dir(dir);
                    for rec in receipt.files.values() {
                        managed_files.push(rec.rel_path.clone());
                        let full = win64.join(&rec.rel_path);
                        if !full.exists() {
                            integrity_warnings.push(format!("Missing managed file: {}", rec.rel_path));
                        } else if let Ok((actual, _)) = sha256_file(&full) {
                            if actual != rec.sha256 {
                                integrity_warnings.push(format!(
                                    "Modified on disk since install: {}",
                                    rec.rel_path
                                ));
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => integrity_warnings.push(e),
            }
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
        size_on_disk_bytes,
        steam_running,
        perf_installed,
        stream_installed,
        managed_files,
        integrity_warnings,
        steam_users,
        payloads,
    }
}

/// Write a file atomically in `dir` via sibling `.tmp` + rename.
fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    }
    let tmp = dest.with_extension(format!(
        "{}.arktmp",
        dest.extension().and_then(|e| e.to_str()).unwrap_or("tmp")
    ));
    fs::write(&tmp, bytes).map_err(|e| format!("Failed writing {}: {e}", tmp.display()))?;
    if dest.exists() {
        // On Windows `fs::rename` fails if target exists; remove or overwrite safely.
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

    let mut preexisting_backup = receipt
        .files
        .get(&key)
        .and_then(|r| r.preexisting_backup.clone());

    // If this file is NOT yet managed by us, and a real file already exists on disk, back it up once!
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

fn generate_ase_loader_state_json(version: u64) -> Vec<u8> {
    format!(
        "{{\"highest_version\":{version},\"active_version\":{version},\"prev_version\":0,\"pending_probe\":0,\"failed_versions\":[]}}\n"
    )
    .into_bytes()
}

/// Remove empty subdirectories inside `win64` left behind after removing nested managed files (e.g. `ark-payload/`).
/// Uses `fs::remove_dir` which only removes strictly empty directories — never deletes non-empty user dirs.
fn prune_empty_parent_dirs(win64: &Path, removed_file: &Path) {
    let mut cur = removed_file.parent();
    while let Some(dir) = cur {
        if dir == win64 || !dir.starts_with(win64) {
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

fn generate_stream_config_json(
    game: Game,
    origin_url: &str,
    cache_mb: u32,
    ram_mb: u32,
    perf_installed: bool,
) -> Vec<u8> {
    let doc = serde_json::json!({
        "schema_version": 1,
        "product": "live-stream",
        "game": game.short_id(),
        "managed_by": "ark-patcher",
        "version": PATCHER_VERSION,
        "stream_enabled": true,
        "perf_hooks_enabled": perf_installed,
        "origin_url": origin_url,
        "cache_mb": cache_mb,
        "ram_mb": ram_mb,
        "virtual_container": if game == Game::Asa { "pakchunk99-Windows.ucas" } else { "vfs-stream" },
    });
    format!("{}\n", serde_json::to_string_pretty(&doc).unwrap()).into_bytes()
}

/// Sync all discovered Steam `localconfig.vdf` files with `receipt.desired_launch_flags()`.
fn sync_steam_vdfs(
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
        let mut doc = VdfDoc::parse(&raw)
            .map_err(|e| format!("Failed parsing {}: {e}", user.vdf_path.display()))?;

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

        // Create first-touch backup before modifying this localconfig.vdf.
        if !user.backup_path.exists() {
            fs::copy(&user.vdf_path, &user.backup_path).map_err(|e| {
                format!(
                    "Failed creating VDF backup {}: {e}",
                    user.backup_path.display()
                )
            })?;
        }

        let current_str = current_opt.as_deref().unwrap_or("");
        let (reconciled, newly_managed) =
            reconcile_launch_options(current_str, &state.managed_flags_applied, &desired);

        if desired.is_empty() {
            // Uninstalling all modules: restore exact original LaunchOptions if user didn't add extra tokens.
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

/// Install one or both independent patch modules (`Perf`, `Stream`) for `game`.
pub fn install_modules(
    cfg: &PatcherConfig,
    game: Game,
    modules: &[PatchModule],
) -> Result<PatchActionReport, String> {
    if modules.is_empty() {
        return Err("Select at least one patch module to install.".into());
    }
    let steam_root = resolve_steam_root(cfg.steam_root_override.as_deref());
    let (game_dir_opt, _) = resolve_game_dir(cfg, game);
    let game_dir = game_dir_opt.ok_or_else(|| {
        format!(
            "{} install folder not found. Select the game folder first.",
            game.display_name()
        )
    })?;
    game.validate_install_dir(&game_dir)?;

    // Fail-closed preflight: resolve & checksum-verify every required binary BEFORE touching game files or VDF.
    let mut resolved_per_module = Vec::new();
    for &m in modules {
        let files = resolve_module_payloads(game, m, cfg.payload_dir_override.as_deref())?;
        resolved_per_module.push((m, files));
    }

    let win64 = game.win64_dir(&game_dir);
    let mut receipt = PatcherReceipt::load(game, &game_dir)?.unwrap_or_else(|| PatcherReceipt::new(game));
    let mut files_written = Vec::new();
    let origin_url = cfg
        .stream_origin_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_STREAM_ORIGIN_URL)
        .to_string();
    let cache_mb = cfg.cache_mb.unwrap_or(DEFAULT_STREAM_CACHE_MB);
    let ram_mb = cfg.ram_mb.unwrap_or(DEFAULT_STREAM_RAM_MB);
    let now = unix_secs_now();

    for (module, payloads) in resolved_per_module {
        let mut staged_ase_payload_ver: Option<u64> = None;
        let mut staged_ase_state_json = false;

        for p in payloads {
            if game == Game::Ase {
                if let Some(fname) = p.dest_filename.strip_prefix("ark-payload/") {
                    if let Some(v) = parse_signed_payload_version(fname, ".dll") {
                        staged_ase_payload_ver = Some(v);
                    } else if fname.eq_ignore_ascii_case("state.json") {
                        staged_ase_state_json = true;
                    }
                }
            }
            let bytes = fs::read(&p.source_path).map_err(|e| {
                format!("Failed reading payload {}: {e}", p.source_path.display())
            })?;
            if install_managed_bytes(&mut receipt, &win64, &p.dest_filename, &bytes, module)? {
                files_written.push(p.dest_filename);
            }
        }

        // Ensure `ark-payload/state.json` points `ark-loader` at the staged signed payload version
        // when the source `ark-payload/` directory only supplied `payload-v<N>.{dll,manifest.json}`.
        if game == Game::Ase && !staged_ase_state_json {
            if let Some(ver) = staged_ase_payload_ver {
                let state_rel = "ark-payload/state.json";
                let state_bytes = generate_ase_loader_state_json(ver);
                if install_managed_bytes(&mut receipt, &win64, state_rel, &state_bytes, module)? {
                    files_written.push(state_rel.to_string());
                }
            }
        }

        let flags = game.launch_flags_for(module, Some(&origin_url));
        match module {
            PatchModule::Perf => {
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
                    launch_flags: flags,
                    stream_origin_url: None,
                    stream_cache_mb: None,
                    stream_ram_mb: None,
                });
            }
            PatchModule::Stream => {
                receipt.stream = Some(ModuleState {
                    installed_unix_secs: now,
                    version: PATCHER_VERSION.to_string(),
                    launch_flags: flags,
                    stream_origin_url: Some(origin_url.clone()),
                    stream_cache_mb: Some(cache_mb),
                    stream_ram_mb: Some(ram_mb),
                });
            }
        }
    }

    // Keep `ark-stream.json` accurately reflecting whether `perf` is also active.
    if let Some(st) = receipt.stream.clone() {
        let stream_origin = st
            .stream_origin_url
            .as_deref()
            .unwrap_or(DEFAULT_STREAM_ORIGIN_URL);
        let eff_cache_mb = cfg
            .cache_mb
            .or(st.stream_cache_mb)
            .unwrap_or(DEFAULT_STREAM_CACHE_MB);
        let eff_ram_mb = cfg
            .ram_mb
            .or(st.stream_ram_mb)
            .unwrap_or(DEFAULT_STREAM_RAM_MB);
        let cfg_bytes = generate_stream_config_json(
            game,
            stream_origin,
            eff_cache_mb,
            eff_ram_mb,
            receipt.perf.is_some(),
        );
        if install_managed_bytes(
            &mut receipt,
            &win64,
            STREAM_CONFIG_FILENAME,
            &cfg_bytes,
            PatchModule::Stream,
        )? {
            files_written.push(STREAM_CONFIG_FILENAME.to_string());
        }
    }

    let steam_users = steam_root
        .as_deref()
        .map(discover_localconfig_vdfs)
        .unwrap_or_default();
    let vdfs_updated = sync_steam_vdfs(&steam_users, game, &mut receipt)?;
    receipt.save(&game_dir)?;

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
        perf_installed: receipt.perf.is_some(),
        stream_installed: receipt.stream.is_some(),
        current_launch_options,
    })
}

/// Uninstall one or both patch modules (`Perf`, `Stream`), removing ONLY files whose refcount drops to 0
/// and cleanly updating or restoring Steam `localconfig.vdf` `LaunchOptions`.
pub fn uninstall_modules(
    cfg: &PatcherConfig,
    game: Game,
    modules: &[PatchModule],
) -> Result<PatchActionReport, String> {
    if modules.is_empty() {
        return Err("Select at least one patch module to uninstall.".into());
    }
    let steam_root = resolve_steam_root(cfg.steam_root_override.as_deref());
    let (game_dir_opt, _) = resolve_game_dir(cfg, game);
    let game_dir = game_dir_opt.ok_or_else(|| {
        format!(
            "{} install folder not found. Select the game folder first.",
            game.display_name()
        )
    })?;
    game.validate_install_dir(&game_dir)?;

    let Some(mut receipt) = PatcherReceipt::load(game, &game_dir)? else {
        let current_launch_options = read_launch_previews(steam_root.as_deref(), game);
        return Ok(PatchActionReport {
            game,
            action: "uninstall".to_string(),
            modules_changed: Vec::new(),
            files_written: Vec::new(),
            files_removed: Vec::new(),
            files_restored: Vec::new(),
            vdfs_updated: Vec::new(),
            steam_running_warning: false,
            perf_installed: false,
            stream_installed: false,
            current_launch_options,
        });
    };

    let win64 = game.win64_dir(&game_dir);
    let mut actually_removed_modules = Vec::new();
    for &m in modules {
        let was_installed = match m {
            PatchModule::Perf => receipt.perf.take().is_some(),
            PatchModule::Stream => receipt.stream.take().is_some(),
        };
        if was_installed {
            actually_removed_modules.push(m);
        }
    }

    // Release file ownership for removed modules and delete/restore files with 0 remaining owners.
    let mut files_removed = Vec::new();
    let mut files_restored = Vec::new();
    let mut empty_keys = Vec::new();

    for (key, rec) in receipt.files.iter_mut() {
        rec.owners.retain(|o| !modules.contains(o));
        if rec.owners.is_empty() {
            let full = win64.join(&rec.rel_path);
            if full.exists() {
                fs::remove_file(&full)
                    .map_err(|e| format!("Failed removing {}: {e}", full.display()))?;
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

    // If Stream remains installed after Perf was removed, refresh `ark-stream.json` (`perf_hooks_enabled: false`).
    let mut files_written = Vec::new();
    if let Some(st) = receipt.stream.clone() {
        let origin = st
            .stream_origin_url
            .as_deref()
            .unwrap_or(DEFAULT_STREAM_ORIGIN_URL);
        let eff_cache_mb = cfg
            .cache_mb
            .or(st.stream_cache_mb)
            .unwrap_or(DEFAULT_STREAM_CACHE_MB);
        let eff_ram_mb = cfg
            .ram_mb
            .or(st.stream_ram_mb)
            .unwrap_or(DEFAULT_STREAM_RAM_MB);
        let cfg_bytes = generate_stream_config_json(
            game,
            origin,
            eff_cache_mb,
            eff_ram_mb,
            receipt.perf.is_some(),
        );
        if install_managed_bytes(
            &mut receipt,
            &win64,
            STREAM_CONFIG_FILENAME,
            &cfg_bytes,
            PatchModule::Stream,
        )? {
            files_written.push(STREAM_CONFIG_FILENAME.to_string());
        }
    }

    // Sync Steam localconfig.vdf files (uses both discovered users and any previously-recorded user VDFs).
    let mut steam_users = steam_root
        .as_deref()
        .map(discover_localconfig_vdfs)
        .unwrap_or_default();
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
    let vdfs_updated = sync_steam_vdfs(&steam_users, game, &mut receipt)?;

    let perf_installed = receipt.perf.is_some();
    let stream_installed = receipt.stream.is_some();
    if receipt.any_installed() {
        receipt.save(&game_dir)?;
    } else {
        PatcherReceipt::remove_from_disk(game, &game_dir)?;
        files_removed.push(crate::manifest::RECEIPT_FILENAME.to_string());
    }

    let steam_running = cfg.steam_running_override.unwrap_or_else(is_steam_running);
    let steam_running_warning = steam_running && !vdfs_updated.is_empty();
    let current_launch_options = read_launch_previews(steam_root.as_deref(), game);

    Ok(PatchActionReport {
        game,
        action: "uninstall".to_string(),
        modules_changed: actually_removed_modules,
        files_written,
        files_removed,
        files_restored,
        vdfs_updated,
        steam_running_warning,
        perf_installed,
        stream_installed,
        current_launch_options,
    })
}

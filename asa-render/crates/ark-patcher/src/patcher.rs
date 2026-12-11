// patcher.rs — Core transactional installer/uninstaller shared by GUI and CLI:
// - Performance & Bug Fixes (`client-perf`): additive Win64 patch + surgical Steam localconfig.vdf on existing Steam install.
// - Tiny Install (`live-stream`): fresh install in its OWN separate directory (NEVER mutates/deletes existing Steam game files or VDF).

use crate::bootstrap::{
    ASA_DEFAULT_LISTEN_ADDR, ASA_DEFAULT_VIRTUAL_CONTAINERS, ASA_PAKS_REL_FROM_WIN64,
    STREAM_MANIFEST_FILENAME, StreamBootstrap, StreamReadinessReport,
};
use crate::game::{
    CUTOVER_PATCHER_ENV_VAR, DEFAULT_STREAM_CACHE_MB, DEFAULT_STREAM_ORIGIN_URL,
    DEFAULT_STREAM_RAM_MB, Game, PatchModule, RENDERER_HOST_DLL_NAME, RENDERER_ID,
    RUST_RENDERER_CUTOVER_ENV_VAR, RUST_RENDERER_ENV_VAR, STREAM_LAUNCHER_FILENAME,
};
use crate::manifest::{
    ManagedFileRecord, ModuleState, PatcherReceipt, STREAM_RECEIPT_FILENAME, SteamUserVdfState,
    StreamFileOrigin, StreamInstallReceipt, StreamManagedFile, sha256_bytes, sha256_file,
};
use crate::payloads::{
    ModulePayloadOptions, PayloadAvailability, parse_signed_payload_version,
    payload_search_roots, probe_payload_availability, resolve_module_payloads,
    resolve_module_payloads_with_cutover_options,
};
use crate::steam::{
    SteamUserConfig, detect_game_install, discover_library_folders, discover_localconfig_vdfs,
    is_steam_running, resolve_steam_root,
};
use crate::vdf::{VdfDoc, reconcile_launch_options, split_launch_tokens};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PERF_CONFIG_FILENAME: &str = "ark-perf.json";
pub const STREAM_CONFIG_FILENAME: &str = "ark-stream.json";
pub const PATCHER_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Default)]
pub struct PatcherConfig {
    pub steam_root_override: Option<PathBuf>,
    pub game_dir_override: Option<PathBuf>,
    /// Optional explicit destination folder for Tiny Install (`live-stream`).
    /// When `None`, defaults to `<SteamLibrary>\steamapps\common\<Game> (Stream)`.
    pub stream_dir_override: Option<PathBuf>,
    pub payload_dir_override: Option<PathBuf>,
    pub stream_origin_url: Option<String>,
    pub cache_mb: Option<u32>,
    pub ram_mb: Option<u32>,
    /// Override for tests/screenshots so GUI/CLI can deterministically show or hide the Steam-running notice.
    pub steam_running_override: Option<bool>,
    /// ASA-only opt-in real-shader Vulkan cutover (safe mode = `false`). When enabled, the
    /// bundled `ark_vk_pipeline.dll` is required and `ark-perf.json` records
    /// `ASA_REAL_SHADER_CUTOVER=1`; Steam launch flags are never touched for this.
    /// Kept as a backwards-compatible alias of `cutover`.
    pub real_shader_cutover: bool,
    /// ASA-only `--cutover` opt-in (`ASA_RUST_RENDERER=1` + `ASA_RUST_RENDERER_CUTOVER=1`):
    /// requires the bundled `ark_vk_pipeline.dll` + `ark_renderer_host.dll` and records
    /// `renderer: "ark-vk-renderer"`, `renderer_host_dll: "ark_renderer_host.dll"`,
    /// `cutover: true` in `ark-perf.json`. Safe mode (the default) stages those DLLs
    /// reversibly when bundled but never arms the cutover.
    pub cutover: bool,
}

impl PatcherConfig {
    /// True when the ASA cutover opt-in is set via `--cutover`, the backwards-compatible
    /// `--real-shader-cutover`, `ARK_PATCHER_CUTOVER=1` /
    /// `ARK_PATCHER_REAL_SHADER_CUTOVER=1`, or `ASA_RUST_RENDERER=1` together with
    /// `ASA_RUST_RENDERER_CUTOVER=1`. Default safe mode: off.
    pub fn cutover_enabled(&self) -> bool {
        let env_is_1 = |name: &str| std::env::var(name).ok().as_deref() == Some("1");
        self.cutover
            || self.real_shader_cutover
            || env_is_1(crate::game::REAL_SHADER_CUTOVER_PATCHER_ENV_VAR)
            || env_is_1(CUTOVER_PATCHER_ENV_VAR)
            || (env_is_1(RUST_RENDERER_ENV_VAR) && env_is_1(RUST_RENDERER_CUTOVER_ENV_VAR))
    }

    /// Backwards-compatible alias of [`Self::cutover_enabled`].
    pub fn real_shader_cutover_enabled(&self) -> bool {
        self.cutover_enabled()
    }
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
    pub stream_dir: Option<PathBuf>,
    pub stream_dir_valid: bool,
    pub stream_dir_error: Option<String>,
    pub stream_launcher_path: Option<PathBuf>,
    pub stream_readiness: Option<StreamReadinessReport>,
    pub size_on_disk_bytes: Option<u64>,
    pub steam_running: bool,
    pub perf_installed: bool,
    pub stream_installed: bool,
    pub managed_files: Vec<String>,
    pub stream_managed_files: Vec<String>,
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
    /// True only for an ASA Performance & Bug Fixes install with the cutover opt-in recorded.
    pub real_shader_cutover: bool,
    /// Alias of `real_shader_cutover` for `--cutover` installs.
    pub cutover: bool,
    /// `"ark_renderer_host.dll"` when the renderer host was staged for ASA Perf, else `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renderer_host_dll: Option<String>,
    pub stream_dir: Option<PathBuf>,
    pub stream_launcher_path: Option<PathBuf>,
    pub stream_readiness: Option<StreamReadinessReport>,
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

/// Resolve the separate Tiny Install folder for `game`.
/// Defaults to sibling `<SteamLibrary>\steamapps\common\ARK Survival Ascended (Stream)` or `ARK (Stream)`
/// so an existing full Steam install is NEVER modified or deleted.
pub fn resolve_stream_dir(
    cfg: &PatcherConfig,
    game: Game,
    steam_root: Option<&Path>,
    full_game_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = &cfg.stream_dir_override {
        return Some(dir.clone());
    }
    let folder_name = game.default_stream_folder_name();
    if let Some(gdir) = full_game_dir {
        if let Some(parent) = gdir.parent() {
            return Some(parent.join(folder_name));
        }
    }
    if let Some(root) = steam_root {
        let libs = discover_library_folders(root);
        // If user already uninstalled their full Steam copy from a secondary library, still discover
        // any previously installed Tiny Install in any Steam library before falling back to primary.
        for lib in &libs {
            let cand = lib.join("steamapps").join("common").join(folder_name);
            if StreamInstallReceipt::path_in_stream_dir(&cand).is_file() {
                return Some(cand);
            }
        }
        return Some(root.join("steamapps").join("common").join(folder_name));
    }
    None
}

/// Normalize a path into comparable path components (strips Windows `\\?\` verbatim prefix,
/// resolves `.`/`..`, and lowercases on Windows) so path-overlap checks never misfire.
fn normalized_path_components(path: &Path) -> Vec<String> {
    let resolved = if path.exists() {
        fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    } else if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };

    let raw_str = resolved.to_string_lossy();
    let stripped = raw_str
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw_str.strip_prefix(r"\\?\").map(ToString::to_string))
        .unwrap_or_else(|| raw_str.into_owned());
    let clean_path = PathBuf::from(stripped);

    let mut comps: Vec<String> = Vec::new();
    for c in clean_path.components() {
        match c {
            Component::Prefix(pre) => {
                let s = pre.as_os_str().to_string_lossy().into_owned();
                comps.push(if cfg!(windows) {
                    s.to_ascii_lowercase()
                } else {
                    s
                });
            }
            Component::RootDir => {}
            Component::CurDir => {}
            Component::ParentDir => {
                if comps.len() > 1 {
                    comps.pop();
                }
            }
            Component::Normal(part) => {
                let s = part.to_string_lossy().into_owned();
                comps.push(if cfg!(windows) {
                    s.to_ascii_lowercase()
                } else {
                    s
                });
            }
        }
    }
    comps
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    let ca = normalized_path_components(a);
    let cb = normalized_path_components(b);
    if ca.is_empty() || cb.is_empty() {
        return false;
    }
    ca.starts_with(&cb) || cb.starts_with(&ca)
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    let ca = normalized_path_components(a);
    let cb = normalized_path_components(b);
    !ca.is_empty() && ca == cb
}

fn dir_has_full_game_paks(dir: &Path) -> bool {
    let paks = dir.join("ShooterGame").join("Content").join("Paks");
    let Ok(rd) = fs::read_dir(&paks) else {
        return false;
    };
    for ent in rd.flatten() {
        if !ent.path().is_file() {
            continue;
        }
        if let Some(ext) = ent.path().extension().and_then(|e| e.to_str()) {
            if ext.eq_ignore_ascii_case("pak")
                || ext.eq_ignore_ascii_case("ucas")
                || ext.eq_ignore_ascii_case("utoc")
            {
                return true;
            }
        }
    }
    false
}

/// Fail-closed validation that `stream_dir` is a safe, separate directory that can NEVER overlap
/// or mutate an existing full Steam ARK installation or parent Steam library directory.
pub fn validate_stream_dir(
    game: Game,
    stream_dir: &Path,
    steam_root: Option<&Path>,
    full_game_dir: Option<&Path>,
) -> Result<(), String> {
    if stream_dir.as_os_str().is_empty() {
        return Err("Tiny Install folder path cannot be empty.".into());
    }
    let comps = normalized_path_components(stream_dir);
    if stream_dir.parent().is_none() || comps.len() <= 1 {
        return Err(format!(
            "Refusing to use root directory {} for Tiny Install. Pick a dedicated subfolder.",
            stream_dir.display()
        ));
    }
    if stream_dir.exists() && !stream_dir.is_dir() {
        return Err(format!(
            "Tiny Install path is a file, not a folder: {}",
            stream_dir.display()
        ));
    }
    if let Some(root) = steam_root {
        for lib in discover_library_folders(root) {
            let steamapps = lib.join("steamapps");
            let common = steamapps.join("common");
            if paths_equal(stream_dir, &lib)
                || paths_equal(stream_dir, &steamapps)
                || paths_equal(stream_dir, &common)
            {
                return Err(format!(
                    "Refusing to use Steam library folder {} for Tiny Install. Pick a dedicated subfolder.",
                    stream_dir.display()
                ));
            }
        }
    }
    if let Some(gdir) = full_game_dir {
        if paths_overlap(stream_dir, gdir) {
            return Err(format!(
                "Tiny Install must use its own separate folder — refusing to modify existing full ARK folder {}.",
                gdir.display()
            ));
        }
    }
    // Check if an existing Steam install for either ARK title lives at this path (even when --game-dir wasn't passed).
    let has_our_receipt = StreamInstallReceipt::path_in_stream_dir(stream_dir).is_file();
    if !has_our_receipt {
        for g in Game::ALL {
            if g.exe_path(stream_dir).exists() {
                return Err(format!(
                    "Folder {} already contains a full {} installation. Pick a separate folder for Tiny Install.",
                    stream_dir.display(),
                    g.display_name()
                ));
            }
        }
        if dir_has_full_game_paks(stream_dir) {
            return Err(format!(
                "Folder {} already contains full ARK game files. Pick a separate folder for Tiny Install.",
                stream_dir.display()
            ));
        }
    } else {
        // Verify existing stream receipt belongs to this game and is valid JSON.
        let _ = StreamInstallReceipt::load(game, stream_dir)?;
    }

    Ok(())
}

fn validate_stream_origin_url(raw: Option<&str>) -> Result<String, String> {
    let url = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_STREAM_ORIGIN_URL);
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!(
            "Stream origin URL must start with http:// or https:// (got '{url}')"
        ));
    }
    let bad_chars = ['&', '|', '<', '>', '^', '%', '"', '\'', '\r', '\n', ';'];
    if url.chars().any(|c| c.is_whitespace() || bad_chars.contains(&c)) {
        return Err(format!("Stream origin URL contains invalid characters: '{url}'"));
    }
    Ok(url.to_string())
}

/// Ensure a manifest relative path stays strictly inside its root directory (never escapes via `..` or absolute paths).
fn validate_safe_rel_path(rel_path: &str) -> Result<PathBuf, String> {
    let p = Path::new(rel_path);
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "Refusing unsafe manifest path outside install root: {rel_path}"
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("Refusing empty manifest relative path".into());
    }
    Ok(clean)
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
        None => (
            false,
            Some("Pick a separate folder for Tiny Install.".to_string()),
        ),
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
                            integrity_warnings
                                .push(format!("Missing managed file: {}", rec.rel_path));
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
                        integrity_warnings
                            .push(format!("Missing stream file: {}", rec.rel_path));
                    } else if rec.origin == StreamFileOrigin::HydratedCore {
                        // Fast metadata check for hydrated core files (up to ~640 MiB) so UI status stays <5 ms.
                        if let Ok(meta) = fs::metadata(&full) {
                            if meta.len() != rec.bytes {
                                integrity_warnings.push(format!(
                                    "Modified stream file on disk: {}",
                                    rec.rel_path
                                ));
                            }
                        }
                    } else if let Ok((actual, _)) = sha256_file(&full) {
                        if actual != rec.sha256 {
                            integrity_warnings.push(format!(
                                "Modified stream file on disk: {}",
                                rec.rel_path
                            ));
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

/// Write a file atomically in `dir` via sibling `.arktmp` + rename.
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

fn generate_perf_config_json(
    game: Game,
    real_shader_cutover: bool,
    vk_pipeline_staged: bool,
    renderer_host_staged: bool,
) -> Vec<u8> {
    let cutover = real_shader_cutover;
    let cutover_env: Option<&str> = if cutover {
        Some("ASA_REAL_SHADER_CUTOVER=1")
    } else {
        None
    };
    let rust_renderer_env: Option<String> = if cutover {
        Some(format!("{RUST_RENDERER_ENV_VAR}=1"))
    } else {
        None
    };
    let rust_renderer_cutover_env: Option<String> = if cutover {
        Some(format!("{RUST_RENDERER_CUTOVER_ENV_VAR}=1"))
    } else {
        None
    };
    let vk_pipeline_dll: Option<&str> = if vk_pipeline_staged {
        Some(game.vk_pipeline_dll_name())
    } else {
        None
    };
    // Cutover installs record the clean-sheet Rust renderer identity exactly; safe mode
    // keeps the historical renderer label so existing installs/tests stay compatible.
    let (renderer, renderer_host_dll): (&str, Option<&str>) = if cutover {
        (RENDERER_ID, Some(RENDERER_HOST_DLL_NAME))
    } else if renderer_host_staged {
        ("vulkan-1.3-real-shader", Some(RENDERER_HOST_DLL_NAME))
    } else {
        ("vulkan-1.3-real-shader", None)
    };
    let doc = serde_json::json!({
        "schema_version": 1,
        "product": "client-perf",
        "game": game.short_id(),
        "managed_by": "ark-patcher",
        "version": PATCHER_VERSION,
        "perf_hooks": true,
        "hot_reload": true,
        "renderer": renderer,
        "renderer_host_dll": renderer_host_dll,
        "cutover": cutover,
        "rust_renderer_env": rust_renderer_env,
        "rust_renderer_cutover_env": rust_renderer_cutover_env,
        "vk_pipeline_dll": vk_pipeline_dll,
        "real_shader_cutover": cutover,
        "real_shader_cutover_env": cutover_env,
    });
    format!("{}\n", serde_json::to_string_pretty(&doc).unwrap()).into_bytes()
}

fn generate_stream_config_json(
    game: Game,
    origin_url: &str,
    cache_mb: u32,
    ram_mb: u32,
    virtual_containers: &[String],
) -> Vec<u8> {
    let doc = match game {
        Game::Asa => {
            let containers: Vec<String> = if virtual_containers.is_empty() {
                ASA_DEFAULT_VIRTUAL_CONTAINERS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect()
            } else {
                virtual_containers.to_vec()
            };
            serde_json::json!({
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
                "listen_addr": ASA_DEFAULT_LISTEN_ADDR,
                "cache_mb": cache_mb,
                "ram_mb": ram_mb,
                "paks_dir": ASA_PAKS_REL_FROM_WIN64,
                "sidecar_dir": ASA_PAKS_REL_FROM_WIN64,
                "virtual_container": "pakchunk99-Windows.ucas",
                "virtual_containers": containers,
            })
        }
        Game::Ase => serde_json::json!({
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
        }),
    };
    format!("{}\n", serde_json::to_string_pretty(&doc).unwrap()).into_bytes()
}

fn generate_stream_launcher_cmd(game: Game, origin_url: &str) -> Vec<u8> {
    let body = match game {
        Game::Asa => format!(
            "@echo off\r\n\
             setlocal\r\n\
             cd /d \"%~dp0\"\r\n\
             set \"WIN64=%~dp0ShooterGame\\Binaries\\Win64\"\r\n\
             set \"CFG=%WIN64%\\{STREAM_CONFIG_FILENAME}\"\r\n\
             \r\n\
             if not exist \"%WIN64%\\asa-client-stream.exe\" (\r\n\
             \techo ARK: Survival Ascended ^(Stream^) runtime is missing. Re-install Tiny Install in ARK Patcher.\r\n\
             \tpause\r\n\
             \texit /b 1\r\n\
             )\r\n\
             if not exist \"%CFG%\" (\r\n\
             \techo ARK: Survival Ascended ^(Stream^) config is missing. Re-install Tiny Install in ARK Patcher.\r\n\
             \tpause\r\n\
             \texit /b 1\r\n\
             )\r\n\
             \r\n\
             start \"\" /B \"%WIN64%\\asa-client-stream.exe\" --from-config \"%CFG%\"\r\n\
             \r\n\
             if exist \"%WIN64%\\ArkAscended.exe\" (\r\n\
             \t\"%WIN64%\\ArkAscended.exe\" -NoBattlEye -NoHangDetection -arkstream %*\r\n\
             ) else (\r\n\
             \techo ARK: Survival Ascended ^(Stream^) proxy started from \"%~dp0\".\r\n\
             \techo Locate your Steam ASA folder in ARK Patcher and re-install Tiny Install to hydrate ArkAscended.exe.\r\n\
             \tpause\r\n\
             )\r\n"
        ),
        Game::Ase => format!(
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
        ),
    };
    body.into_bytes()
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
/// - `Perf` patches the user's existing Steam install cleanly (+ reversible VDF flags).
/// - `Stream` (Tiny Install) installs fresh into its OWN separate directory — NEVER touching
///   the user's existing Steam install or Steam `localconfig.vdf`!
pub fn install_modules(
    cfg: &PatcherConfig,
    game: Game,
    modules: &[PatchModule],
) -> Result<PatchActionReport, String> {
    if modules.is_empty() {
        return Err("Select at least one patch module to install.".into());
    }

    let wants_perf = modules.contains(&PatchModule::Perf);
    let wants_stream = modules.contains(&PatchModule::Stream);

    // Real-shader cutover opt-in is ASA Performance-only and off by default (safe mode).
    // Fail closed before writing anything when misused, so a stray toggle never no-ops silently.
    let cutover_requested = cfg.cutover_enabled();
    if cutover_requested && !wants_perf {
        return Err(
            "--cutover requires --perf (Tiny Install keeps perf hooks off).".into(),
        );
    }
    if cutover_requested && !game.supports_cutover() {
        return Err(format!(
            "--cutover is only supported for ASA right now; {} stages the Vulkan pipeline DLL optionally without it.",
            game.display_name()
        ));
    }
    let real_shader_cutover = cutover_requested && wants_perf && game.supports_real_shader_cutover();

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
        let sdir = stream_dir_opt.clone().ok_or_else(|| {
            "No separate Tiny Install folder available. Pick a folder first.".to_string()
        })?;
        validate_stream_dir(game, &sdir, steam_root.as_deref(), game_dir_opt.as_deref())?;
        let url = validate_stream_origin_url(cfg.stream_origin_url.as_deref())?;
        (Some(sdir), url)
    } else {
        (stream_dir_opt.clone(), DEFAULT_STREAM_ORIGIN_URL.to_string())
    };

    let perf_payloads = if wants_perf {
        Some(resolve_module_payloads_with_cutover_options(
            game,
            PatchModule::Perf,
            cfg.payload_dir_override.as_deref(),
            ModulePayloadOptions {
                require_vk_pipeline: real_shader_cutover,
                require_renderer_host: real_shader_cutover,
            },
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
            Some(dir) if game.validate_install_dir(dir).is_ok() => {
                Some(StreamBootstrap::plan_hydration(game, dir)?)
            }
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
        let mut receipt =
            PatcherReceipt::load(game, game_dir)?.unwrap_or_else(|| PatcherReceipt::new(game));

        let mut staged_ase_payload_ver: Option<u64> = None;
        let mut staged_ase_state_json = false;
        let mut staged_vk_pipeline = false;
        let mut staged_renderer_host = false;

        for p in payloads {
            if p.dest_filename.eq_ignore_ascii_case(game.vk_pipeline_dll_name()) {
                staged_vk_pipeline = true;
            }
            if p.dest_filename.eq_ignore_ascii_case(RENDERER_HOST_DLL_NAME) {
                staged_renderer_host = true;
            }
            if game == Game::Ase {
                if let Some(fname) = p.dest_filename.strip_prefix("ark-payload/") {
                    if let Some(v) = parse_signed_payload_version(fname, ".dll") {
                        staged_ase_payload_ver = Some(v);
                    } else if fname.eq_ignore_ascii_case("state.json") {
                        staged_ase_state_json = true;
                    }
                }
            }
            let bytes = fs::read(&p.source_path)
                .map_err(|e| format!("Failed reading payload {}: {e}", p.source_path.display()))?;
            if install_managed_bytes(
                &mut receipt,
                &win64,
                &p.dest_filename,
                &bytes,
                PatchModule::Perf,
            )? {
                files_written.push(p.dest_filename);
            }
        }

        if game == Game::Ase && !staged_ase_state_json {
            if let Some(ver) = staged_ase_payload_ver {
                let state_rel = "ark-payload/state.json";
                let state_bytes = generate_ase_loader_state_json(ver);
                if install_managed_bytes(
                    &mut receipt,
                    &win64,
                    state_rel,
                    &state_bytes,
                    PatchModule::Perf,
                )? {
                    files_written.push(state_rel.to_string());
                }
            }
        }

        let cfg_bytes = generate_perf_config_json(
            game,
            real_shader_cutover,
            staged_vk_pipeline,
            staged_renderer_host,
        );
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
            real_shader_cutover,
            cutover: real_shader_cutover,
            renderer_host_dll: staged_renderer_host.then(|| RENDERER_HOST_DLL_NAME.to_string()),
            stream_origin_url: None,
            stream_cache_mb: None,
            stream_ram_mb: None,
        });

        let steam_users = steam_root
            .as_deref()
            .map(discover_localconfig_vdfs)
            .unwrap_or_default();
        vdfs_updated = sync_steam_vdfs(&steam_users, game, &mut receipt)?;
        receipt.save(game_dir)?;
    }

    // 2. Tiny Install / Streaming (`live-stream`) in its OWN separate directory
    if let (Some(sdir), Some(payloads)) = (stream_dir.as_ref(), stream_payloads) {
        let cache_mb = cfg.cache_mb.unwrap_or(DEFAULT_STREAM_CACHE_MB);
        let ram_mb = cfg.ram_mb.unwrap_or(DEFAULT_STREAM_RAM_MB);
        let existing_receipt = StreamInstallReceipt::load(game, sdir)?;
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
            // 2a. Hydrate ONLY the minimal ~0.64 GiB ASA / ~0.37 GiB ASE core non-.ucas/.pak files
            //     from the existing local Steam install via safe read-only copy (Steam stays 100% untouched).
            let mut virtual_containers: Vec<String> = if game == Game::Asa {
                ASA_DEFAULT_VIRTUAL_CONTAINERS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect()
            } else {
                Vec::new()
            };
            let mut utoc_files = Vec::new();
            let mut sidecar_files = Vec::new();

            if let Some(plan) = &hydration_plan {
                let outcome = StreamBootstrap::hydrate_from_plan(plan, sdir, &mut s_receipt)?;
                files_written.extend(outcome.files_written);
                if !outcome.virtualized_containers.is_empty() {
                    virtual_containers = outcome.virtualized_containers;
                }
                utoc_files = outcome.utoc_files;
                sidecar_files = outcome.sidecar_files;
            }

            // 2b. Stage any optional verified ASA `.header-blocks.{json,bin}` sidecars from payload roots.
            let payload_roots = payload_search_roots(cfg.payload_dir_override.as_deref());
            let (sidecar_written, bundle_sidecars) =
                StreamBootstrap::stage_bundle_sidecars(game, &payload_roots, sdir, &mut s_receipt)?;
            files_written.extend(sidecar_written);
            for sc in bundle_sidecars {
                if !sidecar_files.iter().any(|s| s.eq_ignore_ascii_case(&sc)) {
                    sidecar_files.push(sc);
                }
            }
            sidecar_files.sort();

            // 2c. Stage verified streaming runtime payloads (`VERSION.dll` + `asa-client-stream.exe`
            //     for ASA; `d3d11.dll` + signed `ark-payload/` + `ark_symbols.bin` for ASE).
            let win64_prefix = "ShooterGame/Binaries/Win64";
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

            if game == Game::Ase && !staged_ase_state_json {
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

            // 2d. Stage `ark-stream.json` + `Launch ARK (Stream).cmd` + `ark-stream-manifest.json`
            let cfg_rel = format!("{win64_prefix}/{STREAM_CONFIG_FILENAME}");
            let cfg_bytes = generate_stream_config_json(
                game,
                &origin_url,
                cache_mb,
                ram_mb,
                &virtual_containers,
            );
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
        real_shader_cutover: real_shader_cutover && final_perf,
        cutover: real_shader_cutover && final_perf,
        renderer_host_dll: if final_perf
            && game
                .renderer_host_dll_name()
                .is_some_and(|name| {
                    game_dir_opt
                        .as_deref()
                        .is_some_and(|d| game.win64_dir(d).join(name).is_file())
                })
        {
            Some(RENDERER_HOST_DLL_NAME.to_string())
        } else {
            None
        },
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

                let mut steam_users = steam_root
                    .as_deref()
                    .map(discover_localconfig_vdfs)
                    .unwrap_or_default();
                for recorded in receipt.steam_users.values() {
                    let p = PathBuf::from(&recorded.vdf_path);
                    if p.is_file() && !steam_users.iter().any(|u| u.account_id == recorded.account_id)
                    {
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
                        fs::remove_file(&full)
                            .map_err(|e| format!("Failed removing {}: {e}", full.display()))?;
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
        real_shader_cutover: false,
        cutover: false,
        renderer_host_dll: None,
        stream_dir: stream_dir_opt,
        stream_launcher_path,
        stream_readiness,
        current_launch_options,
    })
}

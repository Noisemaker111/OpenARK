// patcher.rs — Core transactional installer/uninstaller shared by GUI and CLI:
// - Performance & Bug Fixes (`client-perf`): additive Win64 patch + surgical Steam localconfig.vdf on existing Steam install.
// - Tiny Install (`live-stream`): fresh install in its OWN separate directory (NEVER mutates/deletes existing Steam game files or VDF).

use crate::bootstrap::{
    StreamBootstrap, StreamReadinessReport, ASA_DEFAULT_LISTEN_ADDR, ASA_DEFAULT_VIRTUAL_CONTAINERS,
    ASA_PAKS_REL_FROM_WIN64, STREAM_MANIFEST_FILENAME,
};
use crate::game::{
    Game, PatchModule, CUTOVER_PATCHER_ENV_VAR, DEFAULT_STREAM_CACHE_MB, DEFAULT_STREAM_ORIGIN_URL,
    DEFAULT_STREAM_RAM_MB, RENDERER_HOST_DLL_NAME, RENDERER_ID, RUST_RENDERER_CUTOVER_ENV_VAR, RUST_RENDERER_ENV_VAR,
    STREAM_LAUNCHER_FILENAME,
};
use crate::manifest::{
    sha256_bytes, sha256_file, ManagedFileRecord, ModuleState, PatcherReceipt, SteamUserVdfState, StreamFileOrigin,
    StreamInstallReceipt, StreamManagedFile, STREAM_RECEIPT_FILENAME,
};
use crate::payloads::{
    parse_signed_payload_version, payload_search_roots, probe_payload_availability, resolve_module_payloads,
    resolve_module_payloads_with_cutover_options, ModulePayloadOptions, PayloadAvailability,
};
use crate::steam::{
    detect_game_install, discover_library_folders, discover_localconfig_vdfs, is_steam_running, resolve_steam_root,
    SteamUserConfig,
};
use crate::vdf::{reconcile_launch_options, split_launch_tokens, VdfDoc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

mod install;
mod steam;

pub use install::{install_modules, uninstall_modules};
pub use steam::inspect_status;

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
///
/// A path that does not exist yet is resolved through its nearest existing ancestor, so a Windows
/// 8.3 short name (`C:\Users\RUNNER~1\...`) compares equal to its long form like an existing path does.
fn normalized_path_components(path: &Path) -> Vec<String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut existing = absolute.as_path();
    let mut missing: Vec<&std::ffi::OsStr> = Vec::new();
    let resolved = loop {
        if existing.exists() {
            let mut base = fs::canonicalize(existing).unwrap_or_else(|_| existing.to_path_buf());
            for part in missing.iter().rev() {
                base.push(part);
            }
            break base;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                existing = parent;
            }
            _ => break absolute.clone(),
        }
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
                comps.push(if cfg!(windows) { s.to_ascii_lowercase() } else { s });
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
                comps.push(if cfg!(windows) { s.to_ascii_lowercase() } else { s });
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
            if ext.eq_ignore_ascii_case("pak") || ext.eq_ignore_ascii_case("ucas") || ext.eq_ignore_ascii_case("utoc") {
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
            if paths_equal(stream_dir, &lib) || paths_equal(stream_dir, &steamapps) || paths_equal(stream_dir, &common)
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

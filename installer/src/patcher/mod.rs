// patcher.rs — Core transactional installer/uninstaller shared by GUI and CLI:
// - Performance & Bug Fixes (`client-perf`): additive Win64 patch + surgical Steam localconfig.vdf on existing Steam install.
// - Tiny Install (`live-stream`): fresh install in its OWN separate directory (NEVER mutates/deletes existing Steam game files or VDF).

use crate::bootstrap::{StreamBootstrap, StreamReadinessReport, STREAM_MANIFEST_FILENAME};
use crate::game::{
    Game, PatchModule, DEFAULT_STREAM_ORIGIN_URL, DEFAULT_STREAM_RAM_MB,
    STREAM_LAUNCHER_FILENAME,
};
use crate::manifest::{
    sha256_bytes, sha256_file, ManagedFileRecord, ModuleState, PatcherReceipt, SteamUserVdfState, StreamFileOrigin,
    StreamInstallReceipt, StreamManagedFile, STREAM_RECEIPT_FILENAME,
};
use crate::payloads::{
    parse_signed_payload_version, probe_payload_availability, resolve_module_payloads, PayloadAvailability,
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
pub mod integrity;
mod steam;

pub use install::{install_modules, uninstall_modules};
pub(crate) use install::write_atomic;
pub use integrity::{IntegrityIssue, IntegrityKind, IntegrityScope};
pub use steam::inspect_status;

pub const PERF_CONFIG_FILENAME: &str = "ark-perf.json";
pub const STREAM_CONFIG_FILENAME: &str = "ark-stream.json";
pub const PATCHER_VERSION: &str = crate::releases::VERSION;

#[derive(Debug, Clone, Default)]
pub struct PatcherConfig {
    pub steam_root_override: Option<PathBuf>,
    pub game_dir_override: Option<PathBuf>,
    /// Optional explicit destination folder for Tiny Install (`live-stream`).
    /// When `None`, defaults to `<SteamLibrary>\steamapps\common\<Game> (Stream)`.
    pub stream_dir_override: Option<PathBuf>,
    pub payload_dir_override: Option<PathBuf>,
    pub stream_origin_url: Option<String>,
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
    /// Structured form of `integrity_warnings` (same order), for `OpenARK.exe verify`.
    #[serde(default)]
    pub integrity_issues: Vec<IntegrityIssue>,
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

/// True when `dir` really is a Tiny install (or an install in progress): it exists and holds
/// the game exe, a Tiny receipt/config/manifest, or copied Steam depot manifests. A remembered
/// `tiny-folder.json` hint pointing at a deleted/emptied folder fails this and must not override
/// real discovery (sibling `<steam_common>/ARK (Stream)` or the library scan below).
pub fn is_valid_tiny_dir(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let win64 = dir.join("ShooterGame").join("Binaries").join("Win64");
    if win64.join("ShooterGame.exe").is_file()
        || win64.join("ark-stream.json").is_file()
        || win64.join("ark-stream-manifest.json").is_file()
        || win64.join("openark-manifest.json").is_file()
        || dir.join(STREAM_RECEIPT_FILENAME).is_file()
        || dir.join(".ark-patcher-stream.json").is_file()
    {
        return true;
    }
    // Install-in-progress: manifests were copied in before the core/peers land.
    let steam_dir = dir.join(STEAM_MANIFEST_DIR);
    fs::read_dir(&steam_dir).into_iter().flatten().flatten().any(|e| {
        e.path().is_file() && e.file_name().to_string_lossy().ends_with(".manifest")
    })
}

/// The hinted Tiny dir when it still validates ([`is_valid_tiny_dir`]); a stale hint is logged
/// and demoted to `None` so callers fall through to sibling/library discovery.
pub fn validated_tiny_dir(dir: &Path) -> Option<PathBuf> {
    if is_valid_tiny_dir(dir) {
        Some(dir.to_path_buf())
    } else {
        crate::app_crash::note(format!(
            "warning: stale Tiny folder hint {} ignored (missing or not a Tiny install); rediscovering",
            dir.display()
        ));
        eprintln!(
            "warning: stale Tiny folder {} ignored (missing or not a Tiny install); rediscovering",
            dir.display()
        );
        None
    }
}

/// Resolve the separate Tiny Install folder for `game`.
/// Defaults to sibling `<SteamLibrary>\steamapps\common\ARK (Stream)`
/// so an existing full Steam install is NEVER modified or deleted.
pub fn resolve_stream_dir(
    cfg: &PatcherConfig,
    game: Game,
    steam_root: Option<&Path>,
    full_game_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = &cfg.stream_dir_override {
        // A remembered hint (tiny-folder.json) is only honored while it still points at a real
        // Tiny install; a stale/deleted override falls through to sibling/library discovery.
        // An explicit fresh destination (not yet populated, or a folder a Tiny install is just
        // starting in) is honored so `tiny install` can still create it.
        if is_valid_tiny_dir(dir) {
            return Some(dir.clone());
        }
        if dir.exists() && fs::read_dir(dir).is_ok_and(|mut r| r.next().is_some()) {
            // Non-empty but no Tiny markers: a stale hint (or wrong folder) — demote it.
            crate::app_crash::note(format!(
                "warning: stale Tiny folder hint {} ignored; rediscovering",
                dir.display()
            ));
            eprintln!(
                "warning: stale Tiny folder {} ignored (not a Tiny install); rediscovering",
                dir.display()
            );
        } else if !dir.exists() {
            crate::app_crash::note(format!(
                "warning: stale Tiny folder hint {} ignored (folder is gone); rediscovering",
                dir.display()
            ));
            eprintln!(
                "warning: stale Tiny folder {} ignored (folder is gone); rediscovering",
                dir.display()
            );
        } else {
            // Exists but empty: a fresh destination chosen for a new Tiny install — honor it.
            return Some(dir.clone());
        }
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
    // Check if an existing Steam install lives at this path (even when --game-dir wasn't passed).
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

/// Tiny's origin when Steam itself serves the bytes (contract with the Stage 23.3 payload):
/// `ark-stream.json` `origin_url` = `steam://depot/<depot>/<manifest gid>`, and the depot
/// manifest sits at `<Tiny folder>/OpenARK/steam/<depot>_<gid>.manifest`. The depot key is
/// never written anywhere by the installer; the payload reads it from Steam at runtime.
pub const STEAM_ORIGIN_PREFIX: &str = "steam://depot/";
/// Tiny-folder-relative directory holding the copied Steam depot manifests.
pub const STEAM_MANIFEST_DIR: &str = "OpenARK/steam";

pub fn steam_origin_url(depot: u32, gid: u64) -> String {
    format!("{STEAM_ORIGIN_PREFIX}{depot}/{gid}")
}

/// `(depot, gid)` from `steam://depot/<depot>/<gid>`; `None` for anything else.
pub fn parse_steam_origin(url: &str) -> Option<(u32, u64)> {
    let (depot, gid) = url.strip_prefix(STEAM_ORIGIN_PREFIX)?.split_once('/')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(depot) || !digits(gid) {
        return None;
    }
    Some((depot.parse().ok()?, gid.parse().ok()?))
}

/// `<depot>_<gid>.manifest`: the name Steam uses in `depotcache/` and we use in the Tiny folder.
pub fn steam_manifest_file_name(depot: u32, gid: u64) -> String {
    format!("{depot}_{gid}.manifest")
}

fn validate_stream_origin_url(raw: Option<&str>) -> Result<String, String> {
    let url = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_STREAM_ORIGIN_URL);
    if url.starts_with(STEAM_ORIGIN_PREFIX) {
        return parse_steam_origin(url)
            .map(|(depot, gid)| steam_origin_url(depot, gid))
            .ok_or_else(|| format!("Invalid Steam origin '{url}' (expected steam://depot/<depot>/<gid>)"));
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!(
            "Stream origin URL must start with http://, https:// or steam://depot/ (got '{url}')"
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

#[cfg(test)]
mod origin_tests {
    use super::*;

    #[test]
    fn steam_origin_round_trips_and_rejects_junk() {
        let url = steam_origin_url(346_111, 6_154_025_194_991_279_746);
        assert_eq!(url, "steam://depot/346111/6154025194991279746");
        assert_eq!(parse_steam_origin(&url), Some((346_111, 6_154_025_194_991_279_746)));
        assert_eq!(validate_stream_origin_url(Some(&url)).unwrap(), url);
        for bad in [
            "steam://depot/346111",
            "steam://depot/346111/",
            "steam://depot/x/1",
            "steam://depot/346111/1&calc",
            "steam://depot/346111/99999999999999999999999",
        ] {
            assert!(parse_steam_origin(bad).is_none(), "{bad}");
            assert!(validate_stream_origin_url(Some(bad)).is_err(), "{bad}");
        }
        assert_eq!(steam_manifest_file_name(346_111, 7), "346111_7.manifest");
    }
}

#[cfg(test)]
mod tiny_dir_tests {
    use super::*;

    fn root_with_full_and_hint(name: &str, hint_setup: &dyn Fn(&Path)) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let full = tmp.path().join("common").join("ARK");
        fs::create_dir_all(&full).unwrap();
        let hint = tmp.path().join("Nowhere").join("ARK (Stream)");
        hint_setup(&hint);
        let _ = name;
        (tmp, full, hint)
    }

    #[test]
    fn stale_tiny_folder_hint_to_deleted_dir_is_demoted_to_sibling() {
        let (_tmp, full, hint) = root_with_full_and_hint("deleted", &|_| {});
        assert!(!hint.exists());
        let cfg = PatcherConfig { stream_dir_override: Some(hint.clone()), ..Default::default() };
        let resolved = resolve_stream_dir(&cfg, Game::Ase, None, Some(&full)).unwrap();
        assert_eq!(resolved, full.parent().unwrap().join("ARK (Stream)"), "deleted hint falls through to sibling");
        assert_eq!(validated_tiny_dir(&hint), None);
    }

    #[test]
    fn stale_tiny_folder_hint_to_nonempty_non_tiny_dir_is_demoted() {
        let (_tmp, full, hint) = root_with_full_and_hint("junk", &|p: &Path| {
            fs::create_dir_all(p).unwrap();
            fs::write(p.join("readme.txt"), b"not tiny").unwrap();
        });
        let cfg = PatcherConfig { stream_dir_override: Some(hint.clone()), ..Default::default() };
        let resolved = resolve_stream_dir(&cfg, Game::Ase, None, Some(&full)).unwrap();
        assert_eq!(resolved, full.parent().unwrap().join("ARK (Stream)"));
    }

    #[test]
    fn valid_tiny_folder_hint_is_honored() {
        let (_tmp, full, hint) = root_with_full_and_hint("valid", &|p: &Path| {
            let win64 = p.join("ShooterGame/Binaries/Win64");
            fs::create_dir_all(&win64).unwrap();
            fs::write(win64.join("ark-stream.json"), b"{}").unwrap();
        });
        assert!(is_valid_tiny_dir(&hint));
        let cfg = PatcherConfig { stream_dir_override: Some(hint.clone()), ..Default::default() };
        assert_eq!(resolve_stream_dir(&cfg, Game::Ase, None, Some(&full)), Some(hint));
    }

    #[test]
    fn empty_fresh_tiny_destination_is_honored_for_install() {
        let (_tmp, full, hint) = root_with_full_and_hint("fresh", &|p: &Path| {
            fs::create_dir_all(p).unwrap();
        });
        let cfg = PatcherConfig { stream_dir_override: Some(hint.clone()), ..Default::default() };
        assert_eq!(resolve_stream_dir(&cfg, Game::Ase, None, Some(&full)), Some(hint));
    }
}

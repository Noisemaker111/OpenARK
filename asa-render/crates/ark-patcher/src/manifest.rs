// manifest.rs — Per-install receipts (`.ark-patcher-state.json` for Steam perf & `.ark-patcher-stream.json` for separate Tiny Install), SHA-256 tracking, shared-file refcounting, and clean backups.

use crate::game::{Game, PatchModule};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const RECEIPT_FILENAME: &str = ".ark-patcher-state.json";
pub const STREAM_RECEIPT_FILENAME: &str = ".ark-patcher-stream.json";
pub const RECEIPT_SCHEMA_VERSION: u32 = 1;

/// Record of a single file managed by `ark-patcher` inside `ShooterGame\Binaries\Win64\`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedFileRecord {
    /// Filename relative to `ShooterGame\Binaries\Win64\`.
    pub rel_path: String,
    pub sha256: String,
    pub bytes: u64,
    /// If a non-patcher file existed at `rel_path` before first install, its backup filename in Win64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preexisting_backup: Option<String>,
    /// Modules currently holding a reference to this file (`["perf"]`, `["stream"]`, or `["perf", "stream"]`).
    pub owners: Vec<PatchModule>,
}

/// Record of a single installed patch module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleState {
    pub installed_unix_secs: u64,
    pub version: String,
    pub launch_flags: Vec<String>,
    /// ASA-only opt-in real-shader Vulkan cutover recorded at install time (safe mode = `false`).
    #[serde(default)]
    pub real_shader_cutover: bool,
    /// Alias of `real_shader_cutover` recorded for `--cutover` installs (older receipts default `false`).
    #[serde(default)]
    pub cutover: bool,
    /// `ark_renderer_host.dll` when the Rust renderer host was staged for ASA Perf.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renderer_host_dll: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_origin_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_cache_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_ram_mb: Option<u32>,
}

/// Record of Steam `localconfig.vdf` edits for one Steam user account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteamUserVdfState {
    pub account_id: String,
    pub vdf_path: String,
    pub backup_path: String,
    /// Exact original `LaunchOptions` string before `ark-patcher` ever touched this app (`None` = key did not exist).
    pub original_launch_options: Option<String>,
    /// Exact flags that `ark-patcher` added (excludes flags the user already had before patching).
    pub managed_flags_applied: Vec<String>,
}

/// Full persisted receipt saved to `<game_dir>\ShooterGame\Binaries\Win64\.ark-patcher-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatcherReceipt {
    pub schema_version: u32,
    pub game: Game,
    pub perf: Option<ModuleState>,
    pub stream: Option<ModuleState>,
    /// Keyed by lowercase `rel_path` for deterministic serialization.
    pub files: BTreeMap<String, ManagedFileRecord>,
    /// Keyed by Steam `account_id`.
    pub steam_users: BTreeMap<String, SteamUserVdfState>,
}

impl PatcherReceipt {
    pub fn new(game: Game) -> Self {
        Self {
            schema_version: RECEIPT_SCHEMA_VERSION,
            game,
            perf: None,
            stream: None,
            files: BTreeMap::new(),
            steam_users: BTreeMap::new(),
        }
    }

    pub fn path_in_game(game: Game, game_root: &Path) -> PathBuf {
        game.win64_dir(game_root).join(RECEIPT_FILENAME)
    }

    pub fn load(game: Game, game_root: &Path) -> Result<Option<Self>, String> {
        let p = Self::path_in_game(game, game_root);
        if !p.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&p)
            .map_err(|e| format!("Failed reading receipt {}: {e}", p.display()))?;
        let receipt: Self = serde_json::from_str(&raw)
            .map_err(|e| format!("Corrupted receipt {}: {e}", p.display()))?;
        if receipt.game != game {
            return Err(format!(
                "Receipt game mismatch in {}: expected {}, found {}",
                p.display(),
                game,
                receipt.game
            ));
        }
        Ok(Some(receipt))
    }

    pub fn save(&self, game_root: &Path) -> Result<PathBuf, String> {
        let p = Self::path_in_game(self.game, game_root);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed serializing receipt: {e}"))?;
        let tmp = p.with_extension("json.tmp");
        fs::write(&tmp, format!("{json}\n"))
            .map_err(|e| format!("Failed writing {}: {e}", tmp.display()))?;
        if p.exists() {
            let _ = fs::remove_file(&p);
        }
        fs::rename(&tmp, &p).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("Failed committing receipt {}: {e}", p.display())
        })?;
        Ok(p)
    }

    pub fn remove_from_disk(game: Game, game_root: &Path) -> Result<(), String> {
        let p = Self::path_in_game(game, game_root);
        if p.exists() {
            fs::remove_file(&p)
                .map_err(|e| format!("Failed removing receipt {}: {e}", p.display()))?;
        }
        Ok(())
    }

    pub fn is_installed(&self, module: PatchModule) -> bool {
        match module {
            PatchModule::Perf => self.perf.is_some(),
            PatchModule::Stream => self.stream.is_some(),
        }
    }

    pub fn any_installed(&self) -> bool {
        self.perf.is_some() || self.stream.is_some()
    }

    pub fn active_modules(&self) -> Vec<PatchModule> {
        let mut out = Vec::new();
        if self.perf.is_some() {
            out.push(PatchModule::Perf);
        }
        if self.stream.is_some() {
            out.push(PatchModule::Stream);
        }
        out
    }

    /// Union of all desired launch flags across currently installed modules.
    pub fn desired_launch_flags(&self) -> Vec<String> {
        let mut flags: Vec<String> = Vec::new();
        for m in [&self.perf, &self.stream].into_iter().flatten() {
            for f in &m.launch_flags {
                if !flags.iter().any(|existing| existing.eq_ignore_ascii_case(f)) {
                    flags.push(f.clone());
                }
            }
        }
        flags
    }

    pub fn file_key(rel_path: &str) -> String {
        rel_path.replace('\\', "/").to_ascii_lowercase()
    }
}

/// Provenance of a file managed inside a separate Tiny Install folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StreamFileOrigin {
    /// Loader, proxy binary, signed payload, or `ark_symbols.bin` staged from patcher bundle.
    #[default]
    StagedPayload,
    /// Core non-`.ucas`/`.pak` runtime file safely copied read-only from an existing local Steam install.
    HydratedCore,
    /// Config, virtual streaming manifest, or launcher generated by `ark-patcher`.
    GeneratedConfig,
}

/// Record of a single file managed by `ark-patcher` inside a separate Tiny Install folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamManagedFile {
    /// Path relative to the separate stream install root (forward slashes, e.g.
    /// `Launch ARK (Stream).cmd` or `ShooterGame/Binaries/Win64/VERSION.dll`).
    pub rel_path: String,
    pub sha256: String,
    pub bytes: u64,
    #[serde(default)]
    pub origin: StreamFileOrigin,
}

/// Receipt saved to `<stream_dir>\.ark-patcher-stream.json` for a separate-directory Tiny Install.
/// Guarantees that uninstalling Tiny Install deletes ONLY files explicitly staged or hydrated by
/// `ark-patcher` inside this separate folder and never touches an existing Steam install or user saves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamInstallReceipt {
    pub schema_version: u32,
    pub game: Game,
    pub installed_unix_secs: u64,
    pub version: String,
    pub stream_origin_url: String,
    pub stream_cache_mb: u32,
    pub stream_ram_mb: u32,
    pub launcher_rel_path: String,
    /// Informational read-only source Steam directory used to hydrate minimal core files (never mutated).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hydrated_from_steam_dir: Option<String>,
    #[serde(default)]
    pub hydrated_core_files: usize,
    #[serde(default)]
    pub hydrated_core_bytes: u64,
    #[serde(default)]
    pub skipped_source_bytes: u64,
    #[serde(default)]
    pub runnable_ready: bool,
    /// Keyed by lowercase forward-slash `rel_path` for deterministic serialization.
    pub files: BTreeMap<String, StreamManagedFile>,
}

impl StreamInstallReceipt {
    pub fn new(
        game: Game,
        installed_unix_secs: u64,
        version: String,
        stream_origin_url: String,
        stream_cache_mb: u32,
        stream_ram_mb: u32,
        launcher_rel_path: String,
    ) -> Self {
        Self {
            schema_version: RECEIPT_SCHEMA_VERSION,
            game,
            installed_unix_secs,
            version,
            stream_origin_url,
            stream_cache_mb,
            stream_ram_mb,
            launcher_rel_path,
            hydrated_from_steam_dir: None,
            hydrated_core_files: 0,
            hydrated_core_bytes: 0,
            skipped_source_bytes: 0,
            runnable_ready: false,
            files: BTreeMap::new(),
        }
    }

    pub fn total_tracked_bytes(&self) -> u64 {
        self.files.values().map(|f| f.bytes).sum()
    }

    pub fn path_in_stream_dir(stream_root: &Path) -> PathBuf {
        stream_root.join(STREAM_RECEIPT_FILENAME)
    }

    pub fn load(game: Game, stream_root: &Path) -> Result<Option<Self>, String> {
        let p = Self::path_in_stream_dir(stream_root);
        if !p.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&p)
            .map_err(|e| format!("Failed reading stream receipt {}: {e}", p.display()))?;
        let receipt: Self = serde_json::from_str(&raw)
            .map_err(|e| format!("Corrupted stream receipt {}: {e}", p.display()))?;
        if receipt.game != game {
            return Err(format!(
                "Stream folder {} already belongs to {} (expected {}). Pick a different folder.",
                stream_root.display(),
                receipt.game.short_label(),
                game.short_label()
            ));
        }
        Ok(Some(receipt))
    }

    pub fn save(&self, stream_root: &Path) -> Result<PathBuf, String> {
        fs::create_dir_all(stream_root)
            .map_err(|e| format!("Failed creating {}: {e}", stream_root.display()))?;
        let p = Self::path_in_stream_dir(stream_root);
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed serializing stream receipt: {e}"))?;
        let tmp = p.with_extension("json.tmp");
        fs::write(&tmp, format!("{json}\n"))
            .map_err(|e| format!("Failed writing {}: {e}", tmp.display()))?;
        if p.exists() {
            let _ = fs::remove_file(&p);
        }
        fs::rename(&tmp, &p).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("Failed committing stream receipt {}: {e}", p.display())
        })?;
        Ok(p)
    }

    pub fn remove_from_disk(stream_root: &Path) -> Result<(), String> {
        let p = Self::path_in_stream_dir(stream_root);
        if p.exists() {
            fs::remove_file(&p)
                .map_err(|e| format!("Failed removing stream receipt {}: {e}", p.display()))?;
        }
        Ok(())
    }

    pub fn file_key(rel_path: &str) -> String {
        rel_path.replace('\\', "/").to_ascii_lowercase()
    }
}

/// Compute lowercase hex SHA-256 of bytes.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Compute lowercase hex SHA-256 and byte length of a file on disk using streaming 64 KiB reads
/// so large runtime binaries (e.g. 245 MiB `ArkAscended.exe`) never allocate a whole-file buffer.
pub fn sha256_file(path: &Path) -> Result<(String, u64), String> {
    let mut file = File::open(path)
        .map_err(|e| format!("Failed opening {} for SHA-256: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Failed reading {} for SHA-256: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok((hex, total))
}

// manifest.rs — Per-install receipt (`.ark-patcher-state.json`), SHA-256 tracking, shared-file refcounting, and clean backups.

use crate::game::{Game, PatchModule};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const RECEIPT_FILENAME: &str = ".ark-patcher-state.json";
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

/// Compute lowercase hex SHA-256 and byte length of a file on disk.
pub fn sha256_file(path: &Path) -> Result<(String, u64), String> {
    let bytes =
        fs::read(path).map_err(|e| format!("Failed reading {} for SHA-256: {e}", path.display()))?;
    let len = bytes.len() as u64;
    Ok((sha256_bytes(&bytes), len))
}

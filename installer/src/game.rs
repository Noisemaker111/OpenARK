// game.rs — Supported ARK title (ASE), Steam AppID, executable paths, and independent patch module definitions.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

/// Supported ARK game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Game {
    Ase,
}

/// Independent patch modules following the 5-product independence contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PatchModule {
    /// Product 1 (`client-perf`): loader + performance & bug-fix payload (zero streaming required).
    Perf,
    /// Product 2 (`live-stream`): thin-client world streaming sidecar/config (10x less disk space).
    Stream,
}

/// Default local streaming origin URL for ASE `-arkstream=`.
pub const DEFAULT_STREAM_ORIGIN_URL: &str = "http://127.0.0.1:8088";
pub const DEFAULT_STREAM_CACHE_MB: u32 = 3072;
pub const DEFAULT_STREAM_RAM_MB: u32 = 512;
/// Tiny GUI cache sizes offered by the single cache button, in cycle order (MiB).
pub const STREAM_CACHE_MB_CHOICES: [u32; 4] = [128, 512, 3072, 8192];

/// Next size in the cache-button cycle. Values between choices (e.g. a receipt
/// written by another build or the CLI) advance to the next larger choice and
/// wrap to the smallest, so an override is never silently reset to the default.
pub fn next_stream_cache_mb(current: u32) -> u32 {
    STREAM_CACHE_MB_CHOICES
        .iter()
        .find(|&&choice| choice > current)
        .copied()
        .unwrap_or(STREAM_CACHE_MB_CHOICES[0])
}

/// Largest offered Tiny cache (MiB). An installed Tiny at or above this size
/// cannot grow further, so the GUI disables its cache button there.
pub const MAX_STREAM_CACHE_MB: u32 = *STREAM_CACHE_MB_CHOICES.last().unwrap();

/// Next larger cache size for an already-installed Tiny, or `None` when the
/// current size is at/above the maximum. Unlike the pre-install cycle this
/// never wraps: growing in place must never shrink an owner's cache.
pub fn next_larger_stream_cache_mb(current: u32) -> Option<u32> {
    STREAM_CACHE_MB_CHOICES.iter().copied().find(|&choice| choice > current)
}

/// Whether an installed Tiny's cache can no longer grow (button disabled).
pub fn stream_cache_is_max(current: u32) -> bool {
    next_larger_stream_cache_mb(current).is_none()
}

/// Decimal (MB/GB) label for a cache size in MiB, e.g. 3072 MiB -> "3.22 GB".
/// This is display-only; the persisted value stays in MiB (`cache_mb`).
pub fn format_stream_cache_mb(cache_mb: u32) -> String {
    format_stream_bytes(cache_mb as u64 * 1024 * 1024)
}

pub fn format_stream_bytes(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.2} GB", bytes as f64 / 1_000_000_000.0)
    } else {
        format!("{} MB", (bytes as f64 / 1_000_000.0).round() as u64)
    }
}

/// Cache size to write on (re)install: an explicit choice wins, otherwise an
/// existing receipt's choice is retained (no automatic migration to the new
/// default), and only a fresh install falls back to `DEFAULT_STREAM_CACHE_MB`.
pub fn resolve_stream_cache_mb(explicit: Option<u32>, existing_receipt: Option<u32>) -> u32 {
    explicit
        .or(existing_receipt)
        .unwrap_or(DEFAULT_STREAM_CACHE_MB)
}
/// Windows launcher script placed in the root of a separate Tiny Install folder.
pub const STREAM_LAUNCHER_FILENAME: &str = "Launch ARK (Stream).cmd";

impl Game {
    pub const ALL: [Game; 1] = [Game::Ase];

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ase" | "evolved" | "346110" => Some(Game::Ase),
            _ => None,
        }
    }

    pub fn short_id(self) -> &'static str {
        "ase"
    }

    pub fn short_label(self) -> &'static str {
        "ASE"
    }

    pub fn display_name(self) -> &'static str {
        "ARK: Survival Evolved"
    }

    pub fn steam_app_id(self) -> u32 {
        346110
    }

    pub fn steam_app_id_str(self) -> &'static str {
        "346110"
    }

    pub fn default_install_folder_name(self) -> &'static str {
        "ARK"
    }

    /// Default folder name for a fresh, separate Tiny Install (streaming) directory.
    /// Always distinct from `default_install_folder_name()` so existing Steam files are never touched.
    pub fn default_stream_folder_name(self) -> &'static str {
        "ARK (Stream)"
    }

    pub fn exe_name(self) -> &'static str {
        "ShooterGame.exe"
    }

    /// Relative path from game root to `Win64` directory where loader & payloads live.
    pub fn win64_rel(self) -> PathBuf {
        PathBuf::from("ShooterGame").join("Binaries").join("Win64")
    }

    pub fn win64_dir(self, game_root: &Path) -> PathBuf {
        game_root.join(self.win64_rel())
    }

    pub fn exe_path(self, game_root: &Path) -> PathBuf {
        self.win64_dir(game_root).join(self.exe_name())
    }

    /// Proxy loader DLL name placed in `ShooterGame\Binaries\Win64\`.
    /// ASE Perf/Stream run inside Ed25519-signed payloads staged under
    /// `ark-payload/payload-vN.{dll,manifest.json}` (or fetched over HTTPS by `d3d11.dll`),
    /// never a bare unsigned `Win64\ark_payload.dll`.
    pub fn loader_dll_name(self) -> &'static str {
        "d3d11.dll"
    }

    /// Compact pre-extracted symbol table required by thin installs when the full `.pdb` is absent.
    pub fn stream_symbols_bin_name(self) -> Option<&'static str> {
        Some("ark_symbols.bin")
    }

    /// Subdirectory under `ShooterGame\Binaries\Win64\` where Ed25519-signed payloads are staged.
    pub fn signed_payload_subdir(self) -> Option<&'static str> {
        Some("ark-payload")
    }

    /// Player-facing title for each independent patch module on this game.
    pub fn module_title(self, module: PatchModule) -> &'static str {
        match module {
            PatchModule::Perf => "Performance & Bug Fixes",
            PatchModule::Stream => "Tiny Install (<1 GB vs 338 GB)",
        }
    }

    /// Concrete disk footprint summary for the Tiny Install streaming module.
    pub fn stream_disk_summary(self) -> &'static str {
        "Separate ~0.37 GB copy — saves ~338 GB without touching your Steam files."
    }

    /// Concrete outcome summary for the Performance & Bug-Fix module.
    pub fn perf_summary(self) -> &'static str {
        "Removes GC freezes, loads mods 10x faster, and fixes dino collision and map UI."
    }

    /// Exact Steam launch flags required by a given module for this game.
    pub fn launch_flags_for(self, module: PatchModule, stream_origin_url: Option<&str>) -> Vec<String> {
        match module {
            PatchModule::Perf => vec!["-NoBattlEye".to_string()],
            PatchModule::Stream => {
                let origin = stream_origin_url
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(DEFAULT_STREAM_ORIGIN_URL);
                vec!["-NoBattlEye".to_string(), format!("-arkstream={origin}")]
            }
        }
    }

    /// Validate that a directory looks like a real install of this game (contains the Win64 exe).
    pub fn validate_install_dir(self, dir: &Path) -> Result<(), String> {
        if !dir.exists() {
            return Err(format!("Game folder does not exist: {}", dir.display()));
        }
        if !dir.is_dir() {
            return Err(format!("Game path is not a folder: {}", dir.display()));
        }
        let exe = self.exe_path(dir);
        if !exe.exists() {
            return Err(format!(
                "Could not find {} inside {}. Pick the root {} folder.",
                self.exe_name(),
                dir.display(),
                self.display_name()
            ));
        }
        Ok(())
    }
}

impl PatchModule {
    pub const ALL: [PatchModule; 2] = [PatchModule::Perf, PatchModule::Stream];

    pub fn id(self) -> &'static str {
        match self {
            PatchModule::Perf => "perf",
            PatchModule::Stream => "stream",
        }
    }

    pub fn product_id(self) -> &'static str {
        match self {
            PatchModule::Perf => "client-perf",
            PatchModule::Stream => "live-stream",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            PatchModule::Perf => "Performance & Bug Fixes",
            PatchModule::Stream => "World Streaming (10x Less Disk)",
        }
    }
}

impl fmt::Display for Game {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.short_id())
    }
}

impl fmt::Display for PatchModule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

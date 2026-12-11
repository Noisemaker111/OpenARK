// game.rs — Supported ARK titles (ASA & ASE), Steam AppIDs, executable paths, and independent patch module definitions.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

/// Supported ARK games.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Game {
    Asa,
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

/// Default local streaming origin URL for ASE `-arkstream=` and ASA sidecar config.
pub const DEFAULT_STREAM_ORIGIN_URL: &str = "http://127.0.0.1:8088";
pub const DEFAULT_STREAM_CACHE_MB: u32 = 3072;
pub const DEFAULT_STREAM_RAM_MB: u32 = 512;
/// Windows launcher script placed in the root of a separate Tiny Install folder.
pub const STREAM_LAUNCHER_FILENAME: &str = "Launch ARK (Stream).cmd";
/// Shared real-shader Vulkan 1.3 pipeline DLL staged next to the game loader payloads.
/// Safe mode (default) only stages it; it stays inert until the ASA cutover opt-in below.
pub const VK_PIPELINE_DLL_NAME: &str = "ark_vk_pipeline.dll";
/// Environment switch read by `asa_client_prof.dll` to arm the live real-shader cutover.
/// Recorded in `ark-perf.json` only when the player explicitly opts in; never set by default.
pub const REAL_SHADER_CUTOVER_ENV_VAR: &str = "ASA_REAL_SHADER_CUTOVER";
/// Patcher-side opt-in env var mirroring `REAL_SHADER_CUTOVER_ENV_VAR` for CLI installs.
pub const REAL_SHADER_CUTOVER_PATCHER_ENV_VAR: &str = "ARK_PATCHER_REAL_SHADER_CUTOVER";
/// Custom Rust Vulkan 3D renderer host DLL staged reversibly for ASA Performance & Bug Fixes.
/// This is the dress-rehearsal `3.20 ms` clean-sheet renderer (`ark-vk-renderer` + host),
/// re-wired as a first-class payload after Phase 4 blocked it as a frozen legacy artifact.
pub const RENDERER_HOST_DLL_NAME: &str = "ark_renderer_host.dll";
/// Renderer identifier recorded in `ark-perf.json` when the cutover opt-in is enabled.
pub const RENDERER_ID: &str = "ark-vk-renderer";
/// Environment switch read by `asa_client_prof.dll` to arm the Rust Vulkan renderer host.
pub const RUST_RENDERER_ENV_VAR: &str = "ASA_RUST_RENDERER";
/// Environment switch read by `asa_client_prof.dll` to arm the Rust renderer cutover.
pub const RUST_RENDERER_CUTOVER_ENV_VAR: &str = "ASA_RUST_RENDERER_CUTOVER";
/// Patcher-side opt-in env var for `--cutover` CLI installs (alias of the real-shader flag).
pub const CUTOVER_PATCHER_ENV_VAR: &str = "ARK_PATCHER_CUTOVER";

impl Game {
    pub const ALL: [Game; 2] = [Game::Asa, Game::Ase];

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "asa" | "ascended" | "2399830" => Some(Game::Asa),
            "ase" | "evolved" | "346110" => Some(Game::Ase),
            _ => None,
        }
    }

    pub fn short_id(self) -> &'static str {
        match self {
            Game::Asa => "asa",
            Game::Ase => "ase",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Game::Asa => "ASA",
            Game::Ase => "ASE",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Game::Asa => "ARK: Survival Ascended",
            Game::Ase => "ARK: Survival Evolved",
        }
    }

    pub fn steam_app_id(self) -> u32 {
        match self {
            Game::Asa => 2399830,
            Game::Ase => 346110,
        }
    }

    pub fn steam_app_id_str(self) -> &'static str {
        match self {
            Game::Asa => "2399830",
            Game::Ase => "346110",
        }
    }

    pub fn default_install_folder_name(self) -> &'static str {
        match self {
            Game::Asa => "ARK Survival Ascended",
            Game::Ase => "ARK",
        }
    }

    /// Default folder name for a fresh, separate Tiny Install (streaming) directory.
    /// Always distinct from `default_install_folder_name()` so existing Steam files are never touched.
    pub fn default_stream_folder_name(self) -> &'static str {
        match self {
            Game::Asa => "ARK Survival Ascended (Stream)",
            Game::Ase => "ARK (Stream)",
        }
    }

    pub fn exe_name(self) -> &'static str {
        match self {
            Game::Asa => "ArkAscended.exe",
            Game::Ase => "ShooterGame.exe",
        }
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
    pub fn loader_dll_name(self) -> &'static str {
        match self {
            Game::Asa => "VERSION.dll",
            Game::Ase => "d3d11.dll",
        }
    }

    /// Direct performance & bug-fix payload DLL name placed in `ShooterGame\Binaries\Win64\`.
    /// ASE uses Ed25519-signed payloads staged under `ark-payload/payload-vN.{dll,manifest.json}` (or fetched over HTTPS by `d3d11.dll`), never a bare unsigned `Win64\ark_payload.dll`.
    pub fn perf_payload_dll_name(self) -> Option<&'static str> {
        match self {
            Game::Asa => Some("asa_client_prof.dll"),
            Game::Ase => None,
        }
    }

    /// Optional streaming sidecar executable name placed in `ShooterGame\Binaries\Win64\`.
    pub fn stream_sidecar_exe_name(self) -> Option<&'static str> {
        match self {
            Game::Asa => Some("asa-client-stream.exe"),
            Game::Ase => None,
        }
    }

    /// Compact pre-extracted symbol table required by thin installs when the full `.pdb` is absent.
    pub fn stream_symbols_bin_name(self) -> Option<&'static str> {
        match self {
            Game::Asa => None,
            Game::Ase => Some("ark_symbols.bin"),
        }
    }

    /// Shared Vulkan pipeline DLL staged reversibly next to the loader payloads.
    pub fn vk_pipeline_dll_name(self) -> &'static str {
        VK_PIPELINE_DLL_NAME
    }

    /// Only ASA exposes the opt-in real-shader Vulkan cutover toggle (Phase 2 parity pending);
    /// ASE stages the pipeline DLL optionally for its signed payload.
    pub fn supports_real_shader_cutover(self) -> bool {
        matches!(self, Game::Asa)
    }

    /// Whether `module` stages the shared Vulkan pipeline DLL when bundled.
    /// ASA Tiny Install never stages it (perf hooks off, so it would be dead weight);
    /// ASA Performance & Bug Fixes and both ASE modules stage it when present.
    pub fn stages_vk_pipeline(self, module: PatchModule) -> bool {
        match (self, module) {
            (Game::Asa, PatchModule::Perf) => true,
            (Game::Asa, PatchModule::Stream) => false,
            (Game::Ase, _) => true,
        }
    }

    /// Custom Rust Vulkan renderer host DLL name for this game (ASA only).
    pub fn renderer_host_dll_name(self) -> Option<&'static str> {
        match self {
            Game::Asa => Some(RENDERER_HOST_DLL_NAME),
            Game::Ase => None,
        }
    }

    /// Only ASA Perf exposes the Rust renderer-host cutover (ASE keeps its native path).
    pub fn supports_cutover(self) -> bool {
        self.supports_real_shader_cutover()
    }

    /// Whether `module` stages the renderer-host DLL when bundled.
    /// ASA Performance stages it reversibly (required only on the `--cutover` opt-in);
    /// ASA Tiny Install NEVER stages it (perf hooks off) and ASE never uses it.
    pub fn stages_renderer_host(self, module: PatchModule) -> bool {
        matches!((self, module), (Game::Asa, PatchModule::Perf))
    }

    /// Subdirectory under `ShooterGame\Binaries\Win64\` where Ed25519-signed payloads are staged.
    pub fn signed_payload_subdir(self) -> Option<&'static str> {
        match self {
            Game::Asa => None,
            Game::Ase => Some("ark-payload"),
        }
    }

    /// Player-facing title for each independent patch module on this game.
    pub fn module_title(self, module: PatchModule) -> &'static str {
        match (self, module) {
            (Game::Asa, PatchModule::Perf) => "Performance & Bug Fixes",
            (Game::Asa, PatchModule::Stream) => "Tiny Install (<1 GB vs 212 GB)",
            (Game::Ase, PatchModule::Perf) => "Performance & Bug Fixes",
            (Game::Ase, PatchModule::Stream) => "Tiny Install (<1 GB vs 338 GB)",
        }
    }

    /// Concrete disk footprint summary for the Tiny Install streaming module.
    pub fn stream_disk_summary(self) -> &'static str {
        match self {
            Game::Asa => {
                "Separate ~0.64 GB copy — saves ~211 GB without touching your Steam files."
            }
            Game::Ase => {
                "Separate ~0.37 GB copy — saves ~338 GB without touching your Steam files."
            }
        }
    }

    /// Concrete outcome summary for the Performance & Bug-Fix module.
    pub fn perf_summary(self) -> &'static str {
        match self {
            Game::Asa => "More FPS, no stutter, sharper DLSS, and lower RAM — keeps full graphics.",
            Game::Ase => {
                "Removes GC freezes, loads mods 10x faster, and fixes dino collision and map UI."
            }
        }
    }

    /// Exact Steam launch flags required by a given module for this game.
    pub fn launch_flags_for(self, module: PatchModule, stream_origin_url: Option<&str>) -> Vec<String> {
        match (self, module) {
            (Game::Asa, PatchModule::Perf) => {
                vec!["-NoBattlEye".to_string(), "-NOSPLASH".to_string()]
            }
            (Game::Asa, PatchModule::Stream) => vec![
                "-NoBattlEye".to_string(),
                "-NoHangDetection".to_string(),
                "-arkstream".to_string(),
            ],
            (Game::Ase, PatchModule::Perf) => vec!["-NoBattlEye".to_string()],
            (Game::Ase, PatchModule::Stream) => {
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

// lib.rs — Shared core library for `ark-patcher` (ASE companion patcher, separate-dir Tiny Install hydration, VDF editor, Steam discovery, and transactional module manager).

pub mod api;
pub mod bootstrap;
pub mod cli;
pub mod app_crash;
pub mod diagnostics;
pub mod friends_check;
#[cfg(windows)]
mod https;
pub mod game;
pub mod game_watch;
pub mod join_observer;
pub mod launcher;
pub mod manifest;
pub mod patcher;
pub mod payloads;
pub mod steam;
/// Anonymous SteamCMD Workshop downloads, shared with the in-game payload.
pub use steam_content::steamcmd;
pub mod vdf;
pub mod workshop;
pub mod workshop_install;
pub mod server_info;
pub mod releases;
pub mod payload_release;

#[cfg(windows)]
pub mod gui;

/// `%LOCALAPPDATA%\OpenARK`, the one folder for every per-user file the app keeps (settings,
/// `app.log`, the crash report, diagnostics consent, update state, saved passwords). A test build
/// gets a scratch folder per process instead: `cargo test` must never write the player's real
/// files, which Send diagnostics reports from.
pub fn app_data_dir() -> Option<std::path::PathBuf> {
    if cfg!(test) {
        return Some(std::env::temp_dir().join(format!("openark-test-appdata-{}", std::process::id())));
    }
    Some(std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OpenARK"))
}

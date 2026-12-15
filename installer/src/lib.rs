// lib.rs — Shared core library for `ark-patcher` (ASE companion patcher, separate-dir Tiny Install hydration, VDF editor, Steam discovery, and transactional module manager).

pub mod api;
pub mod bootstrap;
pub mod cli;
pub mod app_crash;
pub mod diagnostics;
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

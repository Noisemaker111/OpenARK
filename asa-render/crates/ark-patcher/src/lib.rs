// lib.rs — Shared core library for `ark-patcher` (`OpenARK.exe` — ASA & ASE companion app, embedded verified payloads, self-updater, separate-dir Tiny Install hydration, VDF editor, Steam discovery, and transactional module manager).

pub mod bootstrap;
pub mod cli;
pub mod embedded;
pub mod game;
pub mod manifest;
pub mod patcher;
pub mod payloads;
pub mod steam;
pub mod updater;
pub mod vdf;

#[cfg(windows)]
pub mod gui;

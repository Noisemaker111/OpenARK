// lib.rs — Shared core library for `ark-patcher` (ASA & ASE companion patcher, VDF editor, Steam discovery, and transactional module manager).

pub mod cli;
pub mod game;
pub mod manifest;
pub mod patcher;
pub mod payloads;
pub mod steam;
pub mod vdf;

#[cfg(windows)]
pub mod gui;

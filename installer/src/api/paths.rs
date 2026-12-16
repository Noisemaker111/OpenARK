//! Shared lookups for API commands: OpenARK's per-user settings files (same files the GUI uses)
//! and the payload state inside an install's `Win64/` folder.

use crate::launcher::Preferences;
use crate::patcher::GameStatus;
use std::fs;
use std::path::{Path, PathBuf};

/// `%LOCALAPPDATA%\OpenARK` (GUI: `gui/play.rs` `pref_path`).
fn settings_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OpenARK"))
}

/// Tiny folder the GUI remembered after the last Tiny Install (`tiny-folder.json`).
/// Only honored while it still validates as a Tiny install
/// ([`crate::patcher::is_valid_tiny_dir`]); a stale/deleted hint is logged and demoted to
/// `None` so resolution falls through to the sibling `<steam_common>/ARK (Stream)` or a
/// library scan instead of permanently overriding real discovery.
pub fn saved_tiny_folder() -> Option<PathBuf> {
    let dir: PathBuf = serde_json::from_slice(&fs::read(settings_dir()?.join("tiny-folder.json")).ok()?).ok()?;
    if !dir.is_absolute() {
        return None;
    }
    crate::patcher::validated_tiny_dir(&dir)
}

pub fn remember_tiny_folder(dir: &Path) -> Result<(), String> {
    let base = settings_dir().ok_or("LOCALAPPDATA is not set.")?;
    fs::create_dir_all(&base)
        .and_then(|_| fs::write(base.join("tiny-folder.json"), serde_json::to_vec(dir).unwrap_or_default()))
        .map_err(|e| format!("Could not remember the Tiny folder: {e}"))
}

/// Launcher preferences (`launcher.json`); defaults when missing.
pub fn read_prefs() -> Preferences {
    settings_dir()
        .and_then(|d| fs::read(d.join("launcher.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_prefs(prefs: Preferences) -> Result<(), String> {
    let base = settings_dir().ok_or("LOCALAPPDATA is not set.")?;
    fs::create_dir_all(&base)
        .and_then(|_| fs::write(base.join("launcher.json"), serde_json::to_vec(&prefs).unwrap_or_default()))
        .map_err(|e| format!("Could not save settings: {e}"))
}

/// `active_version` from `<win64>/ark-payload/state.json`, the payload the loader will run.
pub fn active_payload_version(win64: &Path) -> Option<u64> {
    let raw = fs::read(win64.join("ark-payload").join("state.json")).ok()?;
    serde_json::from_slice::<serde_json::Value>(&raw).ok()?["active_version"].as_u64()
}

/// `Win64/` of the full Steam install (only when it is a valid game folder).
pub fn full_win64(st: &GameStatus) -> Option<PathBuf> {
    st.game_dir.as_ref().filter(|_| st.game_dir_valid).map(|d| st.game.win64_dir(d))
}

/// `Win64/` of the Tiny folder (only when Tiny is installed there).
pub fn tiny_win64(st: &GameStatus) -> Option<PathBuf> {
    st.stream_dir.as_ref().filter(|_| st.stream_installed).map(|d| st.game.win64_dir(d))
}

/// `ark-stream.json` origin recorded at Tiny install (`steam://depot/...` or https).
pub fn tiny_origin(st: &GameStatus) -> Option<String> {
    let dir = st.stream_dir.as_ref()?;
    crate::manifest::StreamInstallReceipt::load(st.game, dir).ok().flatten().map(|r| r.stream_origin_url)
}

// steam.rs — Steam root auto-detection (Registry + override), libraryfolders.vdf & appmanifest_*.acf parsing, userdata localconfig.vdf discovery, and steam.exe liveness detection.

use crate::game::Game;
use crate::vdf::{VdfDoc, VdfValue};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedGameInstall {
    pub game: Game,
    pub install_dir: PathBuf,
    pub library_root: PathBuf,
    pub manifest_path: Option<PathBuf>,
    pub size_on_disk_bytes: Option<u64>,
    pub build_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteamUserConfig {
    pub account_id: String,
    pub vdf_path: PathBuf,
    pub backup_path: PathBuf,
}

/// Resolve the Steam root directory.
/// When `override_root` is provided (e.g. `--steam-root <temp>`), it is ALWAYS returned verbatim
/// and the Windows Registry / real Steam folder is NEVER consulted.
pub fn resolve_steam_root(override_root: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = override_root {
        return Some(dir.to_path_buf());
    }
    #[cfg(windows)]
    {
        if let Some(p) = read_steam_path_from_registry() {
            if p.exists() {
                return Some(p);
            }
        }
        let defaults = [
            PathBuf::from(r"C:\Program Files (x86)\Steam"),
            PathBuf::from(r"C:\Program Files\Steam"),
        ];
        for cand in defaults {
            if cand.exists() {
                return Some(cand);
            }
        }
    }
    None
}

#[cfg(windows)]
fn read_steam_path_from_registry() -> Option<PathBuf> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
    };

    fn query_reg_sz(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
        let sub_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        let val_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey: HKEY = std::ptr::null_mut();
        let rc = unsafe { RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hkey) };
        if rc != 0 || hkey.is_null() {
            return None;
        }
        let mut typ: u32 = 0;
        let mut byte_len: u32 = 0;
        let rc_size = unsafe {
            RegQueryValueExW(
                hkey,
                val_w.as_ptr(),
                std::ptr::null_mut(),
                &mut typ,
                std::ptr::null_mut(),
                &mut byte_len,
            )
        };
        if rc_size != 0 || typ != REG_SZ || byte_len < 2 {
            unsafe { RegCloseKey(hkey) };
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize + 1) / 2];
        let mut actual_len = byte_len;
        let rc_read = unsafe {
            RegQueryValueExW(
                hkey,
                val_w.as_ptr(),
                std::ptr::null_mut(),
                &mut typ,
                buf.as_mut_ptr().cast::<u8>(),
                &mut actual_len,
            )
        };
        unsafe { RegCloseKey(hkey) };
        if rc_read != 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    if let Some(p) = query_reg_sz(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath") {
        return Some(PathBuf::from(p.replace('/', "\\")));
    }
    if let Some(p) = query_reg_sz(HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath") {
        return Some(PathBuf::from(p));
    }
    if let Some(p) = query_reg_sz(HKEY_LOCAL_MACHINE, r"SOFTWARE\Valve\Steam", "InstallPath") {
        return Some(PathBuf::from(p));
    }
    None
}

/// Parse `<steam_root>\steamapps\libraryfolders.vdf` (modern & legacy formats) and return all unique library folders.
pub fn discover_library_folders(steam_root: &Path) -> Vec<PathBuf> {
    let mut libs = Vec::new();
    let mut seen = HashSet::new();

    let mut push_unique = |p: PathBuf| {
        let key = p
            .to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase();
        if !key.is_empty() && seen.insert(key) {
            libs.push(p);
        }
    };

    push_unique(steam_root.to_path_buf());

    let vdf_path = steam_root.join("steamapps").join("libraryfolders.vdf");
    if let Ok(raw) = fs::read_to_string(&vdf_path) {
        if let Ok(doc) = VdfDoc::parse(&raw) {
            if let Some(VdfValue::Map(entries)) = doc.get_path(&["libraryfolders"]) {
                for (k, v) in entries {
                    // Numeric library entries ("0", "1", "2", ...)
                    if !k.chars().all(|c| c.is_ascii_digit()) {
                        continue;
                    }
                    match v {
                        VdfValue::Str(path_str) => {
                            let clean = path_str.trim();
                            if !clean.is_empty() {
                                push_unique(PathBuf::from(clean));
                            }
                        }
                        VdfValue::Map(section) => {
                            for (sk, sv) in section {
                                if sk.eq_ignore_ascii_case("path") {
                                    if let VdfValue::Str(path_str) = sv {
                                        let clean = path_str.trim();
                                        if !clean.is_empty() {
                                            push_unique(PathBuf::from(clean));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    libs
}

/// Detect the installed ARK game across all Steam libraries using `appmanifest_<appid>.acf`.
pub fn detect_game_install(steam_root: &Path, game: Game) -> Option<DetectedGameInstall> {
    let libraries = discover_library_folders(steam_root);
    let manifest_name = format!("appmanifest_{}.acf", game.steam_app_id());

    // 1. Authoritative appmanifest_<appid>.acf scan across every Steam library
    for lib in &libraries {
        let manifest_path = lib.join("steamapps").join(&manifest_name);
        if let Ok(raw) = fs::read_to_string(&manifest_path) {
            if let Ok(doc) = VdfDoc::parse(&raw) {
                if let Some(installdir) = doc.get_str(&["AppState", "installdir"]) {
                    let install_dir = lib.join("steamapps").join("common").join(installdir);
                    if install_dir.exists() {
                        let size_on_disk_bytes = doc
                            .get_str(&["AppState", "SizeOnDisk"])
                            .and_then(|s| s.parse::<u64>().ok());
                        let build_id = doc.get_str(&["AppState", "buildid"]).map(ToString::to_string);
                        return Some(DetectedGameInstall {
                            game,
                            install_dir,
                            library_root: lib.clone(),
                            manifest_path: Some(manifest_path),
                            size_on_disk_bytes,
                            build_id,
                        });
                    }
                }
            }
        }
    }

    // 2. Fallback: default folder name inside each Steam library if the game exe exists
    for lib in &libraries {
        let candidate = lib
            .join("steamapps")
            .join("common")
            .join(game.default_install_folder_name());
        if game.exe_path(&candidate).exists() {
            return Some(DetectedGameInstall {
                game,
                install_dir: candidate,
                library_root: lib.clone(),
                manifest_path: None,
                size_on_disk_bytes: None,
                build_id: None,
            });
        }
    }

    None
}

/// Discover all `<steam_root>\userdata\<account_id>\config\localconfig.vdf` files deterministically.
pub fn discover_localconfig_vdfs(steam_root: &Path) -> Vec<SteamUserConfig> {
    let userdata = steam_root.join("userdata");
    let Ok(rd) = fs::read_dir(&userdata) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let account_id = entry.file_name().to_string_lossy().into_owned();
        if account_id.is_empty() || !account_id.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let vdf_path = path.join("config").join("localconfig.vdf");
        if vdf_path.is_file() {
            let backup_path = path.join("config").join("localconfig.vdf.ark-patcher.bak");
            out.push(SteamUserConfig {
                account_id,
                vdf_path,
                backup_path,
            });
        }
    }
    out.sort_by(|a, b| a.account_id.cmp(&b.account_id));
    out
}

/// Return true if `steam.exe` is currently running on Windows (zero subprocesses via ToolHelp32).
pub fn is_steam_running() -> bool { process_running("steam.exe") }

/// Reads the most-recently signed-in local Steam account's SteamID64 from
/// `<steam_root>/config/loginusers.vdf`. Never sends the SteamID anywhere by itself —
/// callers hash it with the server's blinding salt via `ark_contracts::friends::friend_check_token`.
pub fn active_steam_id64(steam_root: &Path) -> Option<u64> {
    let raw = fs::read_to_string(steam_root.join("config").join("loginusers.vdf")).ok()?;
    parse_active_steam_id64(&raw)
}

pub fn parse_active_steam_id64(vdf_raw: &str) -> Option<u64> {
    let doc = VdfDoc::parse(vdf_raw).ok()?;
    let VdfValue::Map(users) = doc.get_path(&["users"])? else {
        return None;
    };
    let mut best: Option<(bool, u64, u64)> = None;
    for (k, v) in users {
        let Ok(id) = k.trim().parse::<u64>() else {
            continue;
        };
        if !ark_contracts::friends::is_valid_steam64(id) {
            continue;
        }
        let mut most_recent = false;
        let mut ts: u64 = 0;
        if let VdfValue::Map(fields) = v {
            for (fk, fv) in fields {
                if let VdfValue::Str(s) = fv {
                    if fk.eq_ignore_ascii_case("MostRecent") {
                        most_recent = s.trim() == "1";
                    } else if fk.eq_ignore_ascii_case("Timestamp") {
                        ts = s.trim().parse().unwrap_or(0);
                    }
                }
            }
        }
        let cand = (most_recent, ts, id);
        if best.is_none_or(|b| (cand.0, cand.1) > (b.0, b.1)) {
            best = Some(cand);
        }
    }
    best.map(|(_, _, id)| id)
}

#[cfg(test)]
mod loginusers_tests {
    use super::*;

    #[test]
    fn picks_most_recent_valid_steam64_from_loginusers_vdf() {
        let vdf = r#"
"users"
{
    "76561198000000101"
    {
        "AccountName" "old"
        "MostRecent" "0"
        "Timestamp" "1700000000"
    }
    "76561198000000202"
    {
        "AccountName" "active"
        "MostRecent" "1"
        "Timestamp" "1690000000"
    }
    "12345"
    {
        "MostRecent" "1"
        "Timestamp" "9999999999"
    }
}
"#;
        assert_eq!(parse_active_steam_id64(vdf), Some(76561198000000202));
    }
}

pub fn process_running(_exe: &str) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
        };

        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return false;
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

        let mut found = false;
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
        while ok != 0 {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case(_exe) {
                found = true;
                break;
            }
            ok = unsafe { Process32NextW(snap, &mut entry) };
        }
        unsafe { CloseHandle(snap) };
        found
    }
    #[cfg(not(windows))]
    {
        false
    }
}

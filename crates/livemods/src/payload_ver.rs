//! Advertises the expected client payload version in Steam `A2S_RULES` (`ARKPAYLOAD_i`)
//! via `ISteamGameServer::SetKeyValue` (slot 20 / `+0xA0`, verified in `ShooterGameServer`),
//! and notifies `livemods` immediately when the published version changes so already-connected
//! players hot-swap in-game without waiting for the 5 s Steam refresh.
//!
//! Reads `<state_dir>/wanted-payload.txt` if present (per-testmap override), otherwise
//! reads `"version"` from `/srv/ark/client/payload-latest.json`. Watches both directories
//! with inotify (zero polling when quiet) and re-applies `SetKeyValue` every 5 s so
//! periodic `UpdatePublishedSettings` (`ClearAllKeyValues`) refreshes keep `ARKPAYLOAD_i`
//! advertised.

#[cfg(target_os = "linux")]
use std::ffi::{CString, c_char, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const GLOBAL_MANIFEST: &str = "/srv/ark/client/payload-latest.json";
#[cfg(target_os = "linux")]
const GLOBAL_MANIFEST_DIR: &str = "/srv/ark/client";
#[cfg(target_os = "linux")]
const GLOBAL_MANIFEST_NAME: &str = "payload-latest.json";
#[cfg(target_os = "linux")]
const OVERRIDE_NAME: &str = "wanted-payload.txt";
#[cfg(target_os = "linux")]
const SET_KEY_VALUE_SLOT: usize = 0xA0 / 8; // slot 20 on ISteamGameServer012 (Linux & Win64)
#[cfg(target_os = "linux")]
const REFRESH_EVERY: Duration = Duration::from_secs(5);

static LAST_ADVERTISED: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "linux")]
thread_local! {
    static LAST_STEAM_REFRESH: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    static GLOBAL_WATCH: std::cell::RefCell<Option<crate::watch::Watch>> = const { std::cell::RefCell::new(None) };
}

pub fn current_wanted() -> Option<u64> {
    let v = LAST_ADVERTISED.load(Ordering::Acquire);
    (v > 0).then_some(v)
}

pub fn read_wanted_version_from(state_dir: &Path, global_manifest: &Path) -> Option<u64> {
    if let Ok(raw) = std::fs::read_to_string(state_dir.join("wanted-payload.txt")) {
        if let Ok(v) = raw.trim().trim_start_matches('v').parse::<u64>() {
            if v > 0 {
                return Some(v);
            }
        }
    }
    let raw = std::fs::read_to_string(global_manifest).ok()?;
    parse_version_field(&raw)
}

#[cfg(target_os = "linux")]
fn read_wanted_version(state_dir: &Path) -> Option<u64> {
    read_wanted_version_from(state_dir, Path::new(GLOBAL_MANIFEST))
}

pub fn parse_version_field(json: &str) -> Option<u64> {
    let pos = json.find("\"version\"")?;
    let rest = &json[pos + "\"version\"".len()..];
    let colon = rest.find(':')?;
    let digits: String = rest[colon + 1..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let v: u64 = digits.parse().ok()?;
    (v > 0).then_some(v)
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

#[cfg(target_os = "linux")]
unsafe fn set_steam_key_value(key: &str, val: &str) -> bool {
    type SteamGameServerFn = unsafe extern "C" fn() -> *mut c_void;
    type SetKeyValueFn = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char);

    let sym = unsafe { dlsym(std::ptr::null_mut(), c"SteamGameServer".as_ptr()) };
    if sym.is_null() {
        return false;
    }
    let get_gs: SteamGameServerFn = unsafe { std::mem::transmute(sym) };
    let gs = unsafe { get_gs() };
    if gs.is_null() {
        return false;
    }
    let vt = unsafe { *(gs as *const *const usize) };
    if vt.is_null() {
        return false;
    }
    let fn_ptr = unsafe { *vt.add(SET_KEY_VALUE_SLOT) };
    if fn_ptr == 0 {
        return false;
    }
    let set_kv: SetKeyValueFn = unsafe { std::mem::transmute(fn_ptr) };
    let (Ok(k), Ok(v)) = (CString::new(key), CString::new(val)) else { return false };
    unsafe { set_kv(gs, k.as_ptr(), v.as_ptr()) };
    true
}

/// Checks inotify watches for immediate changes to `<state_dir>/wanted-payload.txt` or
/// `/srv/ark/client/payload-latest.json` (zero disk I/O when quiet), and refreshes
/// `ISteamGameServer::SetKeyValue("ARKPAYLOAD_i", ...)` every 5 s.
/// Returns `true` whenever `current_wanted()` changed on this tick.
#[cfg(target_os = "linux")]
pub fn tick(state_dir: &Path, ch: &crate::watch::Changed) -> bool {
    let global_changed = GLOBAL_WATCH.with(|w| {
        let mut w = w.borrow_mut();
        let watch = w.get_or_insert_with(|| crate::watch::Watch::new(Path::new(GLOBAL_MANIFEST_DIR)));
        watch.drain().has(GLOBAL_MANIFEST_NAME)
    });
    let file_changed = ch.has(OVERRIDE_NAME) || global_changed;

    let now = Instant::now();
    let refresh_due = LAST_STEAM_REFRESH.with(|c| c.get().is_none_or(|t| now.duration_since(t) >= REFRESH_EVERY));
    if !file_changed && !refresh_due {
        return false;
    }

    let ver = if file_changed || LAST_ADVERTISED.load(Ordering::Acquire) == 0 {
        read_wanted_version(state_dir)
    } else {
        current_wanted()
    };

    let new_raw = ver.unwrap_or(0);
    let prev_raw = LAST_ADVERTISED.swap(new_raw, Ordering::AcqRel);
    let changed = prev_raw != new_raw;

    if let Some(v) = ver {
        if changed || refresh_due {
            let val = v.to_string();
            let ok = unsafe { set_steam_key_value("ARKPAYLOAD_i", &val) };
            LAST_STEAM_REFRESH.with(|c| c.set(Some(now)));
            if changed {
                eprintln!("livemods: advertising ARKPAYLOAD_i={v} in A2S_RULES (ok={ok})");
            }
        }
    } else if changed {
        eprintln!("livemods: wanted payload cleared (was v{prev_raw})");
    }

    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version_from_manifest() {
        assert_eq!(parse_version_field(r#"{"version": 2, "sha256": "abc"}"#), Some(2));
        assert_eq!(parse_version_field(r#"{"version":0}"#), None);
    }

    #[test]
    fn override_file_takes_precedence_and_removal_falls_back_to_global_manifest() {
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("livemods-payload-ver-{ns}"));
        let state_dir = dir.join("state");
        let global_dir = dir.join("client");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&global_dir).unwrap();

        let manifest = global_dir.join("payload-latest.json");
        std::fs::write(&manifest, r#"{"version": 6, "sha256": "deadbeef"}"#).unwrap();
        assert_eq!(read_wanted_version_from(&state_dir, &manifest), Some(6));

        let override_path = state_dir.join("wanted-payload.txt");
        std::fs::write(&override_path, "v7\n").unwrap();
        assert_eq!(read_wanted_version_from(&state_dir, &manifest), Some(7));

        std::fs::remove_file(&override_path).unwrap();
        assert_eq!(read_wanted_version_from(&state_dir, &manifest), Some(6));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

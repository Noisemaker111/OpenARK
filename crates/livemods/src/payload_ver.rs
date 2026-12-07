//! Advertises the expected client payload version in Steam `A2S_RULES` (`ARKPAYLOAD_i`)
//! via `ISteamGameServer::SetKeyValue` (slot 20 / `+0xA0`, verified in `ShooterGameServer`).
//!
//! Reads `<state_dir>/wanted-payload.txt` if present (per-testmap override), otherwise
//! reads `"version"` from `/srv/ark/client/payload-latest.json`. Re-applies every 5 s so
//! periodic `UpdatePublishedSettings` (`ClearAllKeyValues`) refreshes keep `ARKPAYLOAD_i`
//! advertised.

use std::ffi::{CString, c_char, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const GLOBAL_MANIFEST: &str = "/srv/ark/client/payload-latest.json";
const SET_KEY_VALUE_SLOT: usize = 0xA0 / 8; // slot 20 on ISteamGameServer012 (Linux & Win64)
const REFRESH_EVERY: Duration = Duration::from_secs(5);

static LAST_ADVERTISED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static LAST_TICK: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

pub fn current_wanted() -> Option<u64> {
    let v = LAST_ADVERTISED.load(Ordering::Acquire);
    (v > 0).then_some(v)
}

fn read_wanted_version(state_dir: &Path) -> Option<u64> {
    if let Ok(raw) = std::fs::read_to_string(state_dir.join("wanted-payload.txt")) {
        if let Ok(v) = raw.trim().trim_start_matches('v').parse::<u64>() {
            if v > 0 {
                return Some(v);
            }
        }
    }
    let raw = std::fs::read_to_string(GLOBAL_MANIFEST).ok()?;
    parse_version_field(&raw)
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

#[cfg(target_os = "linux")]
pub fn tick(state_dir: &Path) {
    let now = Instant::now();
    let due = LAST_TICK.with(|c| {
        if c.get().is_none_or(|t| now.duration_since(t) >= REFRESH_EVERY) {
            c.set(Some(now));
            true
        } else {
            false
        }
    });
    if !due {
        return;
    }
    let Some(ver) = read_wanted_version(state_dir) else {
        return;
    };
    let prev = LAST_ADVERTISED.swap(ver, Ordering::AcqRel);
    let val = ver.to_string();
    let ok = unsafe { set_steam_key_value("ARKPAYLOAD_i", &val) };
    if prev != ver {
        eprintln!("livemods: advertising ARKPAYLOAD_i={ver} in A2S_RULES (ok={ok})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version_from_manifest() {
        assert_eq!(parse_version_field(r#"{"version": 2, "sha256": "abc"}"#), Some(2));
        assert_eq!(parse_version_field(r#"{"version":0}"#), None);
    }
}

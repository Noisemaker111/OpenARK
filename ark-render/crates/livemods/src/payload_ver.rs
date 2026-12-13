//! Advertises expected client payload version in Steam A2S_RULES (`ARKPAYLOAD_i`) and detects manifest updates.
use ark_contracts::paths::WANTED_PAYLOAD_TXT;
#[cfg(target_os = "linux")]
use ark_contracts::paths::{GLOBAL_PAYLOAD_DIR, GLOBAL_PAYLOAD_MANIFEST, GLOBAL_PAYLOAD_NAME};
#[cfg(target_os = "linux")]
use ark_server_abi::watch::{Changed, DirWatch};
#[cfg(target_os = "linux")]
use std::ffi::{CString, c_char, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const SET_KEY_VALUE_SLOT: usize = 0xA0 / 8; // ISteamGameServer012::SetKeyValue slot 20
#[cfg(target_os = "linux")]
const REFRESH_EVERY: Duration = Duration::from_secs(5);

static LAST_ADVERTISED: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "linux")]
thread_local! {
    static LAST_STEAM_REFRESH: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    static GLOBAL_WATCH: std::cell::RefCell<Option<DirWatch>> = const { std::cell::RefCell::new(None) };
    /// Extra 100 ms passes to re-assert `ARKPAYLOAD_i` after `UpdatePublishedSession` / `ClearAllKeyValues`.
    static FORCE_REFRESH_PASSES: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

pub fn current_wanted() -> Option<u64> {
    let v = LAST_ADVERTISED.load(Ordering::Acquire);
    (v > 0).then_some(v)
}

/// Drops the thread-local `/srv/ark/client` inotify watcher before a `liblivemods.so` hot-swap
/// so old generations never leak inotify instances against Linux's `max_user_instances` limit.
pub fn deactivate() {
    #[cfg(target_os = "linux")]
    GLOBAL_WATCH.with(|w| {
        *w.borrow_mut() = None;
    });
}

/// Plain-English activity pill label emitted when broadcasting a new client payload version.
pub fn format_update_label(version: u64) -> String {
    format!("Updating game patch to v{version}...")
}

/// Broadcasts an in-game `server_activity` notice when a new client payload version rolls out.
#[cfg(target_os = "linux")]
pub fn broadcast_update_activity(version: u64) {
    if version > 0 {
        crate::broadcast_activity("payload", "active", 15_000, &format_update_label(version));
    }
}

pub fn read_wanted_version_from(state_dir: &Path, global_manifest: &Path) -> Option<u64> {
    if let Ok(raw) = std::fs::read_to_string(state_dir.join(WANTED_PAYLOAD_TXT))
        && let Ok(v) = raw.trim().trim_start_matches('v').parse::<u64>()
        && v > 0
    {
        return Some(v);
    }
    let raw = std::fs::read_to_string(global_manifest).ok()?;
    parse_version_field(&raw)
}

#[cfg(target_os = "linux")]
fn read_wanted_version(state_dir: &Path) -> Option<u64> {
    read_wanted_version_from(state_dir, Path::new(GLOBAL_PAYLOAD_MANIFEST))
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

/// `ISteamGameServer::SetKeyValue(key, val)` on the game server's Steam interface (A2S_RULES).
#[cfg(target_os = "linux")]
pub(crate) unsafe fn set_steam_key_value(key: &str, val: &str) -> bool {
    type SteamGameServerFn = unsafe extern "C" fn() -> *mut c_void;
    type SetKeyValueFn = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char);

    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"SteamGameServer".as_ptr()) };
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

/// Immediately re-writes `ARKPAYLOAD_i` into Steam `A2S_RULES` and arms a short burst of
/// follow-up ticks so async `ISteamGameServer::ClearAllKeyValues()` inside `UpdatePublishedSettings`
/// never leaves `ARKPAYLOAD_i` missing.
#[cfg(target_os = "linux")]
pub fn force_refresh() -> bool {
    FORCE_REFRESH_PASSES.with(|c| c.set(10));
    let Some(v) = current_wanted() else { return false };
    let val = v.to_string();
    let ok = unsafe { set_steam_key_value("ARKPAYLOAD_i", &val) };
    LAST_STEAM_REFRESH.with(|c| c.set(Some(Instant::now())));
    eprintln!("livemods: force-refreshed ARKPAYLOAD_i={v} in A2S_RULES (ok={ok})");
    ok
}

#[cfg(target_os = "linux")]
pub fn tick(state_dir: &Path, ch: &Changed) -> bool {
    let global_changed = GLOBAL_WATCH.with(|w| {
        let mut w = w.borrow_mut();
        let watch = w.get_or_insert_with(|| DirWatch::new(Path::new(GLOBAL_PAYLOAD_DIR)));
        watch.drain().has(GLOBAL_PAYLOAD_NAME)
    });
    let file_changed = ch.has(WANTED_PAYLOAD_TXT) || global_changed;

    let now = Instant::now();
    let forced = FORCE_REFRESH_PASSES.with(|c| {
        let n = c.get();
        if n > 0 {
            c.set(n - 1);
            true
        } else {
            false
        }
    });
    let refresh_due = forced || LAST_STEAM_REFRESH.with(|c| c.get().is_none_or(|t| now.duration_since(t) >= REFRESH_EVERY));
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
        assert_eq!(format_update_label(12), "Updating game patch to v12...");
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

        let override_path = state_dir.join(WANTED_PAYLOAD_TXT);
        std::fs::write(&override_path, "v7\n").unwrap();
        assert_eq!(read_wanted_version_from(&state_dir, &manifest), Some(7));

        std::fs::remove_file(&override_path).unwrap();
        assert_eq!(read_wanted_version_from(&state_dir, &manifest), Some(6));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

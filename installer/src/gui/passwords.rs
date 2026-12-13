//! Remembered server passwords, sealed with Windows DPAPI (CurrentUser scope + app entropy).
//!
//! One file, `%LOCALAPPDATA%\OpenARK\server-passwords.dpapi`, holds a single DPAPI blob of a
//! JSON map `Server::key()` (address|query) -> password. Only this Windows user can unseal it. The
//! plaintext never touches disk, argv or logs, and plaintext buffers are wiped after use.
//! A missing, damaged or foreign file reads as "nothing saved" and is never fatal.
//!
//! The launcher cannot see whether a server accepted the password (the payload joins on
//! its own), so a password is saved once a join with it actually starts; "Forget" in the
//! prompt removes a stale one.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

const ENTROPY: &[u8] = b"OpenARK.server-passwords.v1";

/// `%LOCALAPPDATA%\OpenARK\server-passwords.dpapi`. `OPENARK_PASSWORD_STORE` overrides it
/// (proof screenshots point it at a scratch file so the real store is never shown).
pub(crate) fn store_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("OPENARK_PASSWORD_STORE").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OpenARK/server-passwords.dpapi"))
}

/// Zero a string's bytes before dropping its contents.
pub(crate) fn wipe(s: &mut String) {
    // SAFETY: zero bytes are valid UTF-8, and the string is cleared right after.
    unsafe { s.as_mut_vec().fill(0) };
    s.clear();
}

fn wipe_map(map: &mut BTreeMap<String, String>) {
    for v in map.values_mut() {
        wipe(v);
    }
    map.clear();
}

fn dpapi(seal: bool, input: &[u8]) -> Option<Vec<u8>> {
    let data_in = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input.len()).ok()?,
        pbData: input.as_ptr().cast_mut(),
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: ENTROPY.len() as u32,
        pbData: ENTROPY.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: every blob points at live memory for the duration of the call; the output
    // is LocalAlloc'd by DPAPI, copied, zeroed and freed below.
    unsafe {
        let ok = if seal {
            CryptProtectData(
                &data_in,
                std::ptr::null(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &data_in,
                std::ptr::null_mut(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 || out.pbData.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = bytes.to_vec();
        bytes.fill(0);
        LocalFree(out.pbData.cast());
        Some(copy)
    }
}

/// Every saved password. Missing, corrupt or foreign-user files read as empty.
fn load(path: &Path) -> BTreeMap<String, String> {
    let Ok(sealed) = std::fs::read(path) else {
        return BTreeMap::new();
    };
    let Some(mut plain) = dpapi(false, &sealed) else {
        return BTreeMap::new();
    };
    let map = serde_json::from_slice(&plain).unwrap_or_default();
    plain.fill(0);
    map
}

fn store(path: &Path, map: &BTreeMap<String, String>) -> bool {
    if map.is_empty() {
        return std::fs::remove_file(path).is_ok() || !path.exists();
    }
    let Ok(mut plain) = serde_json::to_vec(map) else {
        return false;
    };
    let sealed = dpapi(true, &plain);
    plain.fill(0);
    let Some(sealed) = sealed else { return false };
    let tmp = path.with_extension("dpapi.tmp");
    path.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok())
        && std::fs::write(&tmp, sealed).is_ok()
        && std::fs::rename(&tmp, path).is_ok()
}

/// The saved password for `key`, if any.
pub(crate) fn get(path: &Path, key: &str) -> Option<String> {
    let mut map = load(path);
    let found = map.remove(key);
    wipe_map(&mut map);
    found
}

/// Save (or replace) the password for `key`. `false` when it could not be written.
pub(super) fn set(path: &Path, key: &str, password: &str) -> bool {
    let mut map = load(path);
    if let Some(mut old) = map.insert(key.to_string(), password.to_string()) {
        wipe(&mut old);
    }
    let ok = store(path, &map);
    wipe_map(&mut map);
    ok
}

/// Remove the password for `key`. `true` when nothing for `key` remains saved.
pub(super) fn forget(path: &Path, key: &str) -> bool {
    let mut map = load(path);
    let Some(mut old) = map.remove(key) else { return true };
    wipe(&mut old);
    let ok = store(path, &map);
    wipe_map(&mut map);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("openark-pw-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("server-passwords.dpapi")
    }

    #[test]
    fn store_round_trip_is_sealed() {
        let path = scratch("round-trip");
        assert_eq!(get(&path, "1.2.3.4:27015"), None);
        assert!(set(&path, "1.2.3.4:27015", "hunter2-test"));
        assert!(set(&path, "5.6.7.8:27016", "other-test"));
        assert_eq!(get(&path, "1.2.3.4:27015").as_deref(), Some("hunter2-test"));
        assert_eq!(get(&path, "5.6.7.8:27016").as_deref(), Some("other-test"));
        assert!(set(&path, "1.2.3.4:27015", "changed-test"));
        assert_eq!(get(&path, "1.2.3.4:27015").as_deref(), Some("changed-test"));
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(11).any(|w| w == b"other-test\""), "plaintext on disk");
        assert!(
            !raw.windows(7).any(|w| w == b"5.6.7.8"),
            "server key in plaintext on disk"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn corrupt_file_reads_as_empty_and_is_replaced() {
        let path = scratch("corrupt");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"not a dpapi blob").unwrap();
        assert_eq!(get(&path, "1.2.3.4:27015"), None);
        assert!(forget(&path, "1.2.3.4:27015"));
        // Valid DPAPI, but not our JSON: still empty, never a panic.
        std::fs::write(&path, dpapi(true, b"\xff\xfe garbage").unwrap()).unwrap();
        assert_eq!(get(&path, "1.2.3.4:27015"), None);
        assert!(set(&path, "1.2.3.4:27015", "fresh-test"));
        assert_eq!(get(&path, "1.2.3.4:27015").as_deref(), Some("fresh-test"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn forget_removes_one_and_deletes_an_empty_store() {
        let path = scratch("forget");
        assert!(set(&path, "a:1", "one-test"));
        assert!(set(&path, "b:2", "two-test"));
        assert!(forget(&path, "a:1"));
        assert_eq!(get(&path, "a:1"), None);
        assert_eq!(get(&path, "b:2").as_deref(), Some("two-test"));
        assert!(forget(&path, "b:2"));
        assert!(!path.exists(), "an empty store leaves no file");
        assert!(forget(&path, "b:2"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn wipe_zeroes_and_clears() {
        let mut s = String::from("secret");
        wipe(&mut s);
        assert!(s.is_empty());
    }
}

// state.rs — Thread-safe typed cross-reload persistent KV state bag (survives detach -> unload -> load -> attach).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::RwLock;

use crate::abi::{STATE_BUFFER_TOO_SMALL, STATE_INVALID_ARG, STATE_NOT_FOUND, STATE_OK};

/// Generic thread-safe persistent key-value bag owned by the host loader.
///
/// Survives across arbitrary payload hot-swaps (`detach -> FreeLibrary -> LoadLibrary -> attach`)
/// and is accessible both from idiomatic Rust and across the C ABI via [`crate::abi::HostContext`].
#[derive(Debug, Default)]
pub struct StateBag {
    entries: RwLock<BTreeMap<String, Vec<u8>>>,
}

impl StateBag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_bytes(&self, key: impl Into<String>, value: impl Into<Vec<u8>>) {
        let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
        guard.insert(key.into(), value.into());
    }

    pub fn get_bytes(&self, key: &str) -> Option<Vec<u8>> {
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        guard.get(key).cloned()
    }

    pub fn set_str(&self, key: impl Into<String>, value: &str) {
        self.set_bytes(key, value.as_bytes().to_vec());
    }

    pub fn get_str(&self, key: &str) -> Option<String> {
        self.get_bytes(key)
            .and_then(|b| String::from_utf8(b).ok())
    }

    pub fn set_u64(&self, key: impl Into<String>, value: u64) {
        self.set_bytes(key, value.to_le_bytes().to_vec());
    }

    pub fn get_u64(&self, key: &str) -> Option<u64> {
        let bytes = self.get_bytes(key)?;
        if bytes.len() != 8 {
            return None;
        }
        let mut arr = [0u8; 8];
        arr.copy_from_slice(&bytes);
        Some(u64::from_le_bytes(arr))
    }

    pub fn set_i64(&self, key: impl Into<String>, value: i64) {
        self.set_bytes(key, value.to_le_bytes().to_vec());
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        let bytes = self.get_bytes(key)?;
        if bytes.len() != 8 {
            return None;
        }
        let mut arr = [0u8; 8];
        arr.copy_from_slice(&bytes);
        Some(i64::from_le_bytes(arr))
    }

    pub fn remove(&self, key: &str) -> bool {
        let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
        guard.remove(key).is_some()
    }

    pub fn contains_key(&self, key: &str) -> bool {
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        guard.contains_key(key)
    }

    pub fn len(&self) -> usize {
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        guard.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn keys(&self) -> Vec<String> {
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        guard.keys().cloned().collect()
    }
}

/// C ABI bridge for reading from [`StateBag`].
///
/// # Safety
/// `bag` must point to a valid [`StateBag`], `key_ptr` must be valid for `key_len` bytes,
/// `out_len` must be a valid writable pointer, and `out_buf` (when non-null) must be valid
/// for `out_cap` bytes.
pub unsafe extern "C" fn c_state_get(
    bag: *mut c_void,
    key_ptr: *const u8,
    key_len: usize,
    out_buf: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32 {
    if bag.is_null() || key_ptr.is_null() || out_len.is_null() {
        return STATE_INVALID_ARG;
    }
    let key_bytes = std::slice::from_raw_parts(key_ptr, key_len);
    let Ok(key) = std::str::from_utf8(key_bytes) else {
        return STATE_INVALID_ARG;
    };
    let bag_ref = &*(bag as *const StateBag);
    let Some(val) = bag_ref.get_bytes(key) else {
        *out_len = 0;
        return STATE_NOT_FOUND;
    };
    *out_len = val.len();
    if out_buf.is_null() || out_cap < val.len() {
        return STATE_BUFFER_TOO_SMALL;
    }
    std::ptr::copy_nonoverlapping(val.as_ptr(), out_buf, val.len());
    STATE_OK
}

/// C ABI bridge for writing to [`StateBag`].
///
/// # Safety
/// `bag` must point to a valid [`StateBag`], `key_ptr` valid for `key_len`, and `val_ptr` valid for `val_len`.
pub unsafe extern "C" fn c_state_set(
    bag: *mut c_void,
    key_ptr: *const u8,
    key_len: usize,
    val_ptr: *const u8,
    val_len: usize,
) -> i32 {
    if bag.is_null() || key_ptr.is_null() || (val_len > 0 && val_ptr.is_null()) {
        return STATE_INVALID_ARG;
    }
    let key_bytes = std::slice::from_raw_parts(key_ptr, key_len);
    let Ok(key) = std::str::from_utf8(key_bytes) else {
        return STATE_INVALID_ARG;
    };
    let val = if val_len == 0 {
        Vec::new()
    } else {
        std::slice::from_raw_parts(val_ptr, val_len).to_vec()
    };
    let bag_ref = &*(bag as *const StateBag);
    bag_ref.set_bytes(key.to_owned(), val);
    STATE_OK
}

/// C ABI bridge for removing a key from [`StateBag`].
///
/// # Safety
/// `bag` must point to a valid [`StateBag`] and `key_ptr` must be valid for `key_len` bytes.
pub unsafe extern "C" fn c_state_remove(
    bag: *mut c_void,
    key_ptr: *const u8,
    key_len: usize,
) -> i32 {
    if bag.is_null() || key_ptr.is_null() {
        return STATE_INVALID_ARG;
    }
    let key_bytes = std::slice::from_raw_parts(key_ptr, key_len);
    let Ok(key) = std::str::from_utf8(key_bytes) else {
        return STATE_INVALID_ARG;
    };
    let bag_ref = &*(bag as *const StateBag);
    if bag_ref.remove(key) {
        STATE_OK
    } else {
        STATE_NOT_FOUND
    }
}

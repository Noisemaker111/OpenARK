// abi.rs — Clean C ABI contract (`ark_hotreload_abi`) between host loader and hot-reloaded payloads across ASE & ASA, client & server.

use std::ffi::c_void;

/// Current C ABI version negotiated via `ark_payload_api_version`.
pub const ARK_HOTRELOAD_ABI_VERSION: u32 = 1;

/// Return code meaning `ark_payload_attach` / `ark_payload_detach` succeeded.
pub const ARK_HOTRELOAD_OK: i32 = 0;

/// State bag C ABI return codes.
pub const STATE_OK: i32 = 0;
pub const STATE_NOT_FOUND: i32 = 1;
pub const STATE_BUFFER_TOO_SMALL: i32 = 2;
pub const STATE_INVALID_ARG: i32 = -1;

/// Required C symbol names exported by any `ark-hotreload` payload DLL / `.so`.
pub const SYM_PAYLOAD_API_VERSION: &[u8] = b"ark_payload_api_version\0";
pub const SYM_PAYLOAD_ATTACH: &[u8] = b"ark_payload_attach\0";
pub const SYM_PAYLOAD_DETACH: &[u8] = b"ark_payload_detach\0";

/// C function pointer to read a persistent cross-reload state value.
///
/// Writes the required byte length into `*out_len`. If `out_buf` is non-null and
/// `out_cap >= value.len()`, copies the value and returns [`STATE_OK`].
/// If the key does not exist, writes `0` to `*out_len` and returns [`STATE_NOT_FOUND`].
/// If the buffer is too small, writes the required size to `*out_len` and returns [`STATE_BUFFER_TOO_SMALL`].
pub type FnStateGet = unsafe extern "C" fn(
    bag: *mut c_void,
    key_ptr: *const u8,
    key_len: usize,
    out_buf: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32;

/// C function pointer to store or overwrite a persistent cross-reload state value.
pub type FnStateSet = unsafe extern "C" fn(
    bag: *mut c_void,
    key_ptr: *const u8,
    key_len: usize,
    val_ptr: *const u8,
    val_len: usize,
) -> i32;

/// C function pointer to remove a persistent cross-reload state value.
pub type FnStateRemove =
    unsafe extern "C" fn(bag: *mut c_void, key_ptr: *const u8, key_len: usize) -> i32;

/// Host context passed to `ark_payload_attach` and `ark_payload_detach`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HostContext {
    pub abi_version: u32,
    pub _reserved: u32,
    pub generation: u64,
    /// Lowercase 64-char hex SHA-256 of the loaded payload, NUL-terminated.
    pub payload_sha256: [u8; 65],
    /// Opaque host pointer (e.g. hook registry or game runtime table). May be null.
    pub user_data: *mut c_void,
    /// Opaque pointer to the host's cross-reload [`crate::StateBag`].
    pub state_bag: *mut c_void,
    pub state_get: Option<FnStateGet>,
    pub state_set: Option<FnStateSet>,
    pub state_remove: Option<FnStateRemove>,
}

// Safety: `HostContext` only holds raw pointers owned by the host for the duration of a single
// `attach`/`detach` call; callers synchronize lifecycle transitions in `HotReloadManager`.
unsafe impl Send for HostContext {}
unsafe impl Sync for HostContext {}

impl HostContext {
    /// Returns the loaded payload SHA-256 hex string stored in this context.
    pub fn sha256_str(&self) -> &str {
        let len = self
            .payload_sha256
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.payload_sha256.len());
        std::str::from_utf8(&self.payload_sha256[..len]).unwrap_or("")
    }
}

/// Exported by every payload: returns [`ARK_HOTRELOAD_ABI_VERSION`].
pub type FnPayloadApiVersion = unsafe extern "C" fn() -> u32;

/// Exported by every payload: initializes hooks/state. Non-zero return triggers automatic rollback.
pub type FnPayloadAttach = unsafe extern "C" fn(host: *const HostContext) -> i32;

/// Exported by every payload: quiesces and detaches cleanly before unload.
pub type FnPayloadDetach = unsafe extern "C" fn(host: *const HostContext) -> i32;

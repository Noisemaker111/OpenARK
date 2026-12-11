// host_abi.rs — Shared #[repr(C)] Host API between asa-client-loader (VERSION.dll) and hot-swappable asa_client_payload.dll.

use std::ffi::c_void;
use std::sync::atomic::AtomicUsize;

pub const CLIENT_HOST_ABI_VERSION: u32 = 1;

/// Callback invoked by `asa-client-loader`'s permanent `KERNEL32.dll` IAT thunks into the
/// currently attached client payload's `VirtualUcasEngine`.
/// Return codes: `0` = success (`*out_bytes_read` filled), `1` = EOF, `< 0` = `-win32_error`.
pub type VucasReadAtFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    offset: u64,
    dst: *mut u8,
    len: usize,
    out_bytes_read: *mut usize,
) -> i32;

/// Callback to probe total virtual `.ucas` file size via the active payload's HTTP Range client.
/// Return codes: `0` = success (`*out_size` filled), `< 0` = error.
pub type VucasProbeSizeFn = unsafe extern "C" fn(ctx: *mut c_void, out_size: *mut u64) -> i32;

/// Function signature exported by `asa_client_payload.dll` (`asa_payload_attach` / `asa_client_payload_attach`).
/// `host` may be null in standalone/offline test mode.
pub type ClientPayloadAttachFn = unsafe extern "C" fn(host: *const ClientHostApi) -> i32;

/// Function signature exported by `asa_client_payload.dll` (`asa_payload_detach` / `asa_client_payload_detach`).
pub type ClientPayloadDetachFn = unsafe extern "C" fn() -> i32;

/// Compiler-checked ABI table passed from `asa-client-loader` (`VERSION.dll`) into `asa_payload_attach`.
#[repr(C)]
pub struct ClientHostApi {
    pub abi_version: u32,
    pub generation: u32,
    pub exe_base: usize,
    pub main_tid: u32,
    pub _pad: u32,
    pub log: extern "C" fn(ptr: *const u8, len: usize),
    pub hook_detour: unsafe extern "C" fn(
        addr: usize,
        expected_ptr: *const u8,
        expected_len: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,
    pub hook_detour_rip: unsafe extern "C" fn(
        addr: usize,
        expected_ptr: *const u8,
        expected_len: usize,
        rip_disp_off: usize,
        rip_insn_end: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,
    pub patch_bytes_once: unsafe extern "C" fn(
        addr: usize,
        expected_ptr: *const u8,
        expected_len: usize,
        repl_ptr: *const u8,
        repl_len: usize,
    ) -> i32,
    pub detach_all: extern "C" fn() -> usize,
    pub set_vucas_reader: unsafe extern "C" fn(
        ctx: *mut c_void,
        read_at: Option<VucasReadAtFn>,
        probe_size: Option<VucasProbeSizeFn>,
    ),
    pub vucas_open_handle_count: extern "C" fn() -> usize,
    pub vucas_hooked_slots: extern "C" fn() -> usize,
}


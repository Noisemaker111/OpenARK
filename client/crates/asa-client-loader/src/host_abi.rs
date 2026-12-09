// host_abi.rs — Exact matching #[repr(C)] Host API shared with asa-client-prof (`asa_client_payload.dll`).

use std::ffi::c_void;
use std::sync::atomic::AtomicUsize;

pub const CLIENT_HOST_ABI_VERSION: u32 = 1;

pub type VucasReadAtFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    offset: u64,
    dst: *mut u8,
    len: usize,
    out_bytes_read: *mut usize,
) -> i32;

pub type VucasProbeSizeFn = unsafe extern "C" fn(ctx: *mut c_void, out_size: *mut u64) -> i32;

pub type ClientPayloadAttachFn = unsafe extern "C" fn(host: *const ClientHostApi) -> i32;
pub type ClientPayloadDetachFn = unsafe extern "C" fn() -> i32;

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

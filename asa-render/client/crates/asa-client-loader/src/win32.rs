// win32.rs — Zero-dependency Win32 FFI bindings for asa-client-loader.
#![allow(non_snake_case, non_camel_case_types, dead_code)]

use std::ffi::c_void;

pub type HANDLE = *mut c_void;
pub type HMODULE = *mut c_void;
pub type DWORD = u32;
pub type BOOL = i32;
pub type SIZE_T = usize;
pub type PVOID = *mut c_void;
pub type LPCSTR = *const u8;
pub type LPCWSTR = *const u16;
pub type LPWSTR = *mut u16;

pub const DLL_PROCESS_ATTACH: u32 = 1;
pub const DLL_PROCESS_DETACH: u32 = 0;

pub const MEM_COMMIT: DWORD = 0x1000;
pub const MEM_RESERVE: DWORD = 0x2000;
pub const PAGE_READONLY: DWORD = 0x02;
pub const PAGE_READWRITE: DWORD = 0x04;
pub const PAGE_EXECUTE_READWRITE: DWORD = 0x40;

pub const GENERIC_READ: DWORD = 0x8000_0000;
pub const FILE_SHARE_READ: DWORD = 0x0000_0001;
pub const FILE_SHARE_WRITE: DWORD = 0x0000_0002;
pub const FILE_SHARE_DELETE: DWORD = 0x0000_0004;
pub const OPEN_EXISTING: DWORD = 3;
pub const FILE_FLAG_RANDOM_ACCESS: DWORD = 0x1000_0000;
pub const FILE_MAP_READ: DWORD = 0x0004;
pub const INVALID_HANDLE_VALUE: HANDLE = usize::MAX as HANDLE;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Overlapped {
    pub internal: usize,
    pub internal_high: usize,
    pub offset: u32,
    pub offset_high: u32,
    pub h_event: HANDLE,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn GetModuleHandleW(name: LPCWSTR) -> HMODULE;
    pub fn GetModuleFileNameW(hmod: HMODULE, buf: LPWSTR, size: DWORD) -> DWORD;
    pub fn GetSystemDirectoryW(buf: LPWSTR, size: u32) -> u32;
    pub fn GetCommandLineW() -> LPCWSTR;
    pub fn LoadLibraryW(name: LPCWSTR) -> HMODULE;
    pub fn FreeLibrary(hmod: HMODULE) -> BOOL;
    pub fn GetProcAddress(hmod: HMODULE, name: LPCSTR) -> *const c_void;
    pub fn GetCurrentProcess() -> HANDLE;
    pub fn GetCurrentThreadId() -> DWORD;
    pub fn DisableThreadLibraryCalls(hmod: HMODULE) -> BOOL;
    pub fn VirtualAlloc(addr: *const c_void, size: SIZE_T, ty: DWORD, prot: DWORD) -> PVOID;
    pub fn VirtualProtect(
        addr: *const c_void,
        size: SIZE_T,
        new_prot: DWORD,
        old_prot: *mut DWORD,
    ) -> BOOL;
    pub fn FlushInstructionCache(proc: HANDLE, base: *const c_void, size: SIZE_T) -> BOOL;
    pub fn SetLastError(err: DWORD);
    pub fn SetEvent(h_event: HANDLE) -> BOOL;
    pub fn CreateFileW(
        lp_file_name: LPCWSTR,
        dw_desired_access: DWORD,
        dw_share_mode: DWORD,
        lp_security_attributes: PVOID,
        dw_creation_disposition: DWORD,
        dw_flags_and_attributes: DWORD,
        h_template_file: HANDLE,
    ) -> HANDLE;
    pub fn GetFileSizeEx(h_file: HANDLE, lp_file_size: *mut i64) -> BOOL;
    pub fn ReadFile(
        h_file: HANDLE,
        lp_buffer: PVOID,
        n_number_of_bytes_to_read: DWORD,
        lp_number_of_bytes_read: *mut DWORD,
        lp_overlapped: *mut Overlapped,
    ) -> BOOL;
    pub fn CreateFileMappingW(
        h_file: HANDLE,
        lp_attributes: PVOID,
        fl_protect: DWORD,
        dw_maximum_size_high: DWORD,
        dw_maximum_size_low: DWORD,
        lp_name: LPCWSTR,
    ) -> HANDLE;
    pub fn MapViewOfFile(
        h_file_mapping_object: HANDLE,
        dw_desired_access: DWORD,
        dw_file_offset_high: DWORD,
        dw_file_offset_low: DWORD,
        dw_number_of_bytes_to_map: SIZE_T,
    ) -> PVOID;
    pub fn UnmapViewOfFile(lp_base_address: *const c_void) -> BOOL;
    pub fn CloseHandle(h_object: HANDLE) -> BOOL;
}

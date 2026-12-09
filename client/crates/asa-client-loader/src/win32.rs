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
pub const PAGE_READWRITE: DWORD = 0x04;
pub const PAGE_EXECUTE_READWRITE: DWORD = 0x40;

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
}

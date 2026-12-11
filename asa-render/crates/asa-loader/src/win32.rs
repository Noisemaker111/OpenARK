// win32.rs — Minimal zero-dependency Win32 FFI bindings for asa-loader.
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

pub const GENERIC_WRITE: DWORD = 0x4000_0000;
pub const FILE_SHARE_READ: DWORD = 0x0000_0001;
pub const FILE_SHARE_WRITE: DWORD = 0x0000_0002;
pub const OPEN_ALWAYS: DWORD = 4;
pub const FILE_ATTRIBUTE_NORMAL: DWORD = 0x80;
pub const FILE_END: DWORD = 2;
pub const INVALID_HANDLE_VALUE: HANDLE = (-1isize) as HANDLE;

pub const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
pub const UNW_FLAG_NHANDLER: u32 = 0;

#[repr(C)]
pub struct EXCEPTION_RECORD {
    pub ExceptionCode: u32,
    pub ExceptionFlags: u32,
    pub ExceptionRecord: *mut EXCEPTION_RECORD,
    pub ExceptionAddress: *mut c_void,
    pub NumberParameters: u32,
    pub ExceptionInformation: [usize; 15],
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct CONTEXT {
    pub P1Home: u64,
    pub P2Home: u64,
    pub P3Home: u64,
    pub P4Home: u64,
    pub P5Home: u64,
    pub P6Home: u64,
    pub ContextFlags: u32,
    pub MxCsr: u32,
    pub SegCs: u16,
    pub SegDs: u16,
    pub SegEs: u16,
    pub SegFs: u16,
    pub SegGs: u16,
    pub SegSs: u16,
    pub EFlags: u32,
    pub Dr0: u64,
    pub Dr1: u64,
    pub Dr2: u64,
    pub Dr3: u64,
    pub Dr6: u64,
    pub Dr7: u64,
    pub Rax: u64,
    pub Rcx: u64,
    pub Rdx: u64,
    pub Rbx: u64,
    pub Rsp: u64,
    pub Rbp: u64,
    pub Rsi: u64,
    pub Rdi: u64,
    pub R8: u64,
    pub R9: u64,
    pub R10: u64,
    pub R11: u64,
    pub R12: u64,
    pub R13: u64,
    pub R14: u64,
    pub R15: u64,
    pub Rip: u64,
    pub FloatSave: [u8; 512],
    pub VectorRegister: [u8; 26 * 16],
    pub VectorControl: u64,
    pub DebugControl: u64,
    pub LastBranchToRip: u64,
    pub LastBranchFromRip: u64,
    pub LastExceptionToRip: u64,
    pub LastExceptionFromRip: u64,
}

#[repr(C)]
pub struct EXCEPTION_POINTERS {
    pub ExceptionRecord: *mut EXCEPTION_RECORD,
    pub ContextRecord: *mut CONTEXT,
}

pub type PVECTORED_EXCEPTION_HANDLER =
    Option<unsafe extern "system" fn(info: *mut EXCEPTION_POINTERS) -> i32>;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RUNTIME_FUNCTION {
    pub BeginAddress: u32,
    pub EndAddress: u32,
    pub UnwindData: u32,
}

#[link(name = "kernel32")]
extern "system" {
    pub fn GetModuleHandleW(name: LPCWSTR) -> HMODULE;
    pub fn GetModuleFileNameW(hmod: HMODULE, buf: LPWSTR, size: DWORD) -> DWORD;
    pub fn GetSystemDirectoryW(buf: LPWSTR, size: u32) -> u32;
    pub fn LoadLibraryW(name: LPCWSTR) -> HMODULE;
    pub fn FreeLibrary(hmod: HMODULE) -> BOOL;
    pub fn GetProcAddress(hmod: HMODULE, name: LPCSTR) -> *const c_void;
    pub fn GetCurrentProcess() -> HANDLE;
    pub fn GetCurrentThreadId() -> DWORD;
    pub fn DisableThreadLibraryCalls(hmod: HMODULE) -> BOOL;
    pub fn VirtualAlloc(addr: *const c_void, size: SIZE_T, ty: DWORD, prot: DWORD) -> PVOID;
    pub fn VirtualProtect(addr: *const c_void, size: SIZE_T, new_prot: DWORD, old_prot: *mut DWORD) -> BOOL;
    pub fn FlushInstructionCache(proc: HANDLE, base: *const c_void, size: SIZE_T) -> BOOL;
    pub fn AddVectoredExceptionHandler(first: u32, handler: PVECTORED_EXCEPTION_HANDLER) -> PVOID;
    pub fn CreateFileW(
        name: LPCWSTR,
        access: DWORD,
        share: DWORD,
        sec: PVOID,
        disp: DWORD,
        flags: DWORD,
        template: HANDLE,
    ) -> HANDLE;
    pub fn SetFilePointer(h: HANDLE, dist: i32, dist_hi: *mut i32, method: DWORD) -> DWORD;
    pub fn WriteFile(h: HANDLE, buf: *const u8, len: DWORD, written: *mut DWORD, ov: PVOID) -> BOOL;
    pub fn CloseHandle(h: HANDLE) -> BOOL;
    pub fn RtlLookupFunctionEntry(
        pc: u64,
        image_base: *mut u64,
        history_table: PVOID,
    ) -> *const RUNTIME_FUNCTION;
    pub fn RtlVirtualUnwind(
        handler_type: u32,
        image_base: u64,
        control_pc: u64,
        fn_entry: *const RUNTIME_FUNCTION,
        ctx: *mut CONTEXT,
        handler_data: *mut PVOID,
        establisher_frame: *mut u64,
        ctx_ptrs: PVOID,
    ) -> PVOID;
}

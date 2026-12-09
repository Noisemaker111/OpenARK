// win32.rs — Minimal zero-dependency Win32 FFI bindings for asa-payload profiler & hooks.
#![allow(non_snake_case, non_camel_case_types, dead_code)]

use std::ffi::c_void;

pub type HANDLE = *mut c_void;
pub type HMODULE = *mut c_void;
pub type DWORD = u32;
pub type BOOL = i32;
pub type PVOID = *mut c_void;
pub type PWSTR = *mut u16;
pub type LPCSTR = *const u8;
pub type LPCWSTR = *const u16;

pub const THREAD_SUSPEND_RESUME: DWORD = 0x0002;
pub const THREAD_GET_CONTEXT: DWORD = 0x0008;
pub const THREAD_QUERY_INFORMATION: DWORD = 0x0040;
pub const TH32CS_SNAPTHREAD: DWORD = 0x0000_0004;
pub const INVALID_HANDLE_VALUE: HANDLE = (-1isize) as HANDLE;

pub const CONTEXT_AMD64: DWORD = 0x0010_0000;
pub const CONTEXT_CONTROL: DWORD = CONTEXT_AMD64 | 0x0001;
pub const CONTEXT_INTEGER: DWORD = CONTEXT_AMD64 | 0x0002;
pub const CONTEXT_FLOATING_POINT: DWORD = CONTEXT_AMD64 | 0x0008;
pub const CONTEXT_FULL: DWORD = CONTEXT_CONTROL | CONTEXT_INTEGER | CONTEXT_FLOATING_POINT;

pub const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: DWORD = 0x0000_0002;
pub const TIMER_ALL_ACCESS: DWORD = 0x001F_0003;
pub const INFINITE: DWORD = 0xFFFF_FFFF;
pub const UNW_FLAG_NHANDLER: u32 = 0;

#[repr(C)]
pub struct THREADENTRY32 {
    pub dwSize: DWORD,
    pub cntUsage: DWORD,
    pub th32ThreadID: DWORD,
    pub th32OwnerProcessID: DWORD,
    pub tpBasePri: i32,
    pub tpDeltaPri: i32,
    pub dwFlags: DWORD,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RUNTIME_FUNCTION {
    pub BeginAddress: u32,
    pub EndAddress: u32,
    pub UnwindData: u32,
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
pub struct MEMORY_BASIC_INFORMATION {
    pub BaseAddress: PVOID,
    pub AllocationBase: PVOID,
    pub AllocationProtect: DWORD,
    pub PartitionId: u16,
    pub RegionSize: usize,
    pub State: DWORD,
    pub Protect: DWORD,
    pub Type: DWORD,
}

pub const MEM_COMMIT: DWORD = 0x1000;
pub const MEM_RESERVE: DWORD = 0x2000;
pub const MEM_DECOMMIT: DWORD = 0x4000;
pub const MEM_RELEASE: DWORD = 0x8000;
pub const MEM_PRIVATE: DWORD = 0x20000;
pub const MEM_MAPPED: DWORD = 0x40000;
pub const MEM_IMAGE: DWORD = 0x1000000;
pub const PAGE_READWRITE: DWORD = 0x04;

#[link(name = "kernel32")]
extern "system" {
    pub fn GetCurrentProcess() -> HANDLE;
    pub fn GetCurrentProcessId() -> DWORD;
    pub fn OpenThread(access: DWORD, inherit: BOOL, tid: DWORD) -> HANDLE;
    pub fn CloseHandle(h: HANDLE) -> BOOL;
    pub fn SuspendThread(h: HANDLE) -> DWORD;
    pub fn ResumeThread(h: HANDLE) -> DWORD;
    pub fn GetThreadContext(h: HANDLE, ctx: *mut CONTEXT) -> BOOL;
    pub fn QueryThreadCycleTime(h: HANDLE, cycles: *mut u64) -> BOOL;
    pub fn CreateToolhelp32Snapshot(flags: DWORD, pid: DWORD) -> HANDLE;
    pub fn Thread32First(snap: HANDLE, entry: *mut THREADENTRY32) -> BOOL;
    pub fn Thread32Next(snap: HANDLE, entry: *mut THREADENTRY32) -> BOOL;
    pub fn GetModuleHandleA(name: LPCSTR) -> HMODULE;
    pub fn GetProcAddress(h: HMODULE, name: LPCSTR) -> *const c_void;
    pub fn SetEnvironmentVariableA(name: LPCSTR, val: LPCSTR) -> BOOL;
    pub fn LocalFree(ptr: PVOID) -> PVOID;
    pub fn CreateWaitableTimerExW(
        sec: PVOID,
        name: LPCWSTR,
        flags: DWORD,
        access: DWORD,
    ) -> HANDLE;
    pub fn SetWaitableTimer(
        timer: HANDLE,
        due_time: *const i64,
        period: i32,
        comp: PVOID,
        arg: PVOID,
        resume: BOOL,
    ) -> BOOL;
    pub fn WaitForSingleObject(h: HANDLE, ms: DWORD) -> DWORD;
    pub fn VirtualQuery(
        addr: *const c_void,
        buf: *mut MEMORY_BASIC_INFORMATION,
        len: usize,
    ) -> usize;
    pub fn VirtualProtect(
        addr: PVOID,
        size: usize,
        new_protect: DWORD,
        old_protect: *mut DWORD,
    ) -> BOOL;
    pub fn RtlCaptureStackBackTrace(
        frames_to_skip: u32,
        frames_to_capture: u32,
        back_trace: *mut PVOID,
        back_trace_hash: *mut u32,
    ) -> u16;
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

#[link(name = "psapi")]
extern "system" {
    pub fn GetMappedFileNameW(
        h_proc: HANDLE,
        lpv: PVOID,
        lp_filename: PWSTR,
        n_size: DWORD,
    ) -> DWORD;
}

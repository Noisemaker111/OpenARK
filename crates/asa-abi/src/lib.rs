// lib.rs — Compiler-checked ABI between VERSION.dll (asa-loader) and asa_payload.dll, plus verified ArkAscendedServer.exe target RVAs.

use std::sync::atomic::AtomicUsize;

pub const ABI_VERSION: u32 = 1;

/// Verified PE64 identity of ArkAscendedServer.exe (Steam AppID 2430930, BuildID 27074209, ARK 98.28, UE 5.8.3).
pub const EXPECTED_TIMESTAMP: u32 = 0x374BDDC8;
pub const EXPECTED_IMAGE_SIZE: u32 = 0x0D24_7000;
pub const EXPECTED_ENTRY_RVA: u32 = 0x08E9_20DC;

/// Known verified data globals (RVAs relative to ArkAscendedServer.exe ImageBase).
pub mod globals {
    pub const GWORLD: u32 = 0x0C39_4688;
    pub const GCONFIG: u32 = 0x0C20_1310;
    pub const GUOBJECT_ARRAY: u32 = 0x0C2E_CD80;
    pub const FNAME_POOL: u32 = 0x0C21_6000;
    pub const FNAME_POOL_INITIALIZED: u32 = 0x0C21_5DD9;
    pub const FTICK_TASK_MANAGER: u32 = 0x0C38_E500;
    pub const ARK_SERVER_FPS_SCALAR: u32 = 0x0C4D_6BC0;
    pub const CHAOS_ITER_POSITION: u32 = 0x0BF0_40B4;
    pub const CHAOS_ITER_VELOCITY: u32 = 0x0BF0_40B8;
    pub const CHAOS_ITER_PROJECTION: u32 = 0x0BF0_40BC;
}

/// Known verified function RVAs in ArkAscendedServer.exe.
pub mod funcs {
    pub const SAVE_WORLD_BEGIN: u32 = 0x0537_ACD0;
    pub const SAVE_WORLD_END: u32 = 0x0537_CE3C;
    pub const TRY_COLLECT_GARBAGE_BEGIN: u32 = 0x0157_BFD1;
    pub const TRY_COLLECT_GARBAGE_END: u32 = 0x0157_C003;
    pub const GUOBJECT_ARRAY_INIT_BEGIN: u32 = 0x0165_0B50;
    pub const GUOBJECT_ARRAY_INIT_END: u32 = 0x0165_0C69;
    pub const FNAME_POOL_INIT_BEGIN: u32 = 0x0144_1520;
    pub const FNAME_POOL_INIT_END: u32 = 0x0144_5163;
    pub const FULL_STARTUP_BEGIN: u32 = 0x0427_0FE3;
    pub const FULL_STARTUP_END: u32 = 0x0427_13D6;
    pub const INIT_GAME_BEGIN: u32 = 0x0551_04A0;
    pub const INIT_GAME_END: u32 = 0x0551_9C99;
}

/// A verified hook/patch target checked offline by `asatool verify` and at runtime before patching.
#[derive(Debug, Clone, Copy)]
pub struct TargetSpec {
    pub name: &'static str,
    pub rva: u32,
    pub expected_bytes: &'static [u8],
}

/// Verified prologue specifications for active hooks/patches (checked by `asatool verify` and runtime).
pub mod hooks {
    use super::TargetSpec;

    /// `OverlappingActorsTraceBP` C++ impl (calls `UWorld::OverlapMultiByChannel` with Sphere).
    /// 15 RIP-independent bytes: mov [rsp+20h],rbx; push rbp,rsi,rdi; sub rsp,120h
    pub const OVERLAPPING_ACTORS_TRACE_BP: TargetSpec = TargetSpec {
        name: "OverlappingActorsTraceBP",
        rva: 0x0578_3CD0,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x57, 0x48, 0x81, 0xEC, 0x20, 0x01, 0x00,
            0x00,
        ],
    };

    /// `APrimalDinoCharacter::Destroy` (checks AIController/BehaviorTree, delegates to `AActor::Destroy`).
    /// 16 RIP-independent bytes: push rbp,rbx,rsi,rdi,r12,r14,r15; lea rbp,[rsp-27h]
    pub const PRIMAL_DINO_DESTROY: TargetSpec = TargetSpec {
        name: "APrimalDinoCharacter::Destroy",
        rva: 0x05A5_3FF0,
        expected_bytes: &[
            0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0x6C,
            0x24, 0xD9,
        ],
    };

    /// `FChaosQueryFilterCallback::PreFilter` (O(N) linear scans IgnoredComponents & IgnoredActors).
    /// 16 RIP-independent bytes: push rbx,rbp,rsi,rdi,r14,r15; sub rsp,28h; mov rsi,rcx
    pub const CHAOS_PREFILTER: TargetSpec = TargetSpec {
        name: "FChaosQueryFilterCallback::PreFilter",
        rva: 0x02DF_6C60,
        expected_bytes: &[
            0x40, 0x53, 0x55, 0x56, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48,
            0x8B, 0xF1,
        ],
    };
}

/// All active binary targets verified by `asatool verify`.
pub const VERIFIED_TARGETS: &[TargetSpec] = &[
    hooks::OVERLAPPING_ACTORS_TRACE_BP,
    hooks::PRIMAL_DINO_DESTROY,
    hooks::CHAOS_PREFILTER,
];

/// Runtime `.pdata` function range returned by `HostApi::resolve_rva_fn`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FnRange {
    pub begin_rva: u32,
    pub end_rva: u32,
}

/// Function table passed from `VERSION.dll` (`asa-loader`) into `asa_payload_init`.
#[repr(C)]
pub struct HostApi {
    pub abi_version: u32,
    pub exe_size: u32,
    pub exe_timestamp: u32,
    pub _pad: u32,
    pub exe_base: usize,
    pub main_tid: u32,
    pub _pad2: u32,
    pub log: extern "C" fn(ptr: *const u8, len: usize),
    pub diag_event: extern "C" fn(
        kind_ptr: *const u8,
        kind_len: usize,
        msg_ptr: *const u8,
        msg_len: usize,
        extra_ptr: *const u8,
        extra_len: usize,
    ),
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
    pub hook_replace: unsafe extern "C" fn(
        addr: usize,
        expected_ptr: *const u8,
        expected_len: usize,
        replacement: usize,
    ) -> i32,
    pub hook_vtable: unsafe extern "C" fn(
        vt_addr: usize,
        max_slots: usize,
        orig_fn: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,
    pub hook_vtable_slot: unsafe extern "C" fn(
        vt_addr: usize,
        slot: usize,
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
    pub resolve_rva_fn: extern "C" fn(rva: u32) -> FnRange,
}

pub type PayloadInitFn = unsafe extern "C" fn(host: *const HostApi) -> i32;
pub type PayloadShutdownFn = unsafe extern "C" fn() -> i32;

/// Classify process executable path; returns true if this is an ASA binary we should attach to.
pub fn is_asa_exe_path(path: &str) -> bool {
    let fname = path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    fname == "arkascendedserver.exe" || fname == "arkascended.exe"
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_asa_exes_only() {
        assert!(is_asa_exe_path(
            r"C:\Users\Jk101\asa-server\server\ShooterGame\Binaries\Win64\ArkAscendedServer.exe"
        ));
        assert!(is_asa_exe_path("arkascended.exe"));
        assert!(!is_asa_exe_path("CrashReportClient.exe"));
        assert!(!is_asa_exe_path("ShooterGameServer.exe"));
        assert!(!is_asa_exe_path("ArkAscended_BE.exe"));
    }

    #[test]
    fn json_escapes_special_chars() {
        assert_eq!(json_escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}

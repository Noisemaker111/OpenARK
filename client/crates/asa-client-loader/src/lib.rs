// lib.rs — Permanent ASA client `VERSION.dll` loader (`asa_client_loader.dll`):
//   1. Exports 100% of `System32\version.dll` (17 symbols) so NVIDIA `_nvngx.dll` Tensor DLSS always initializes cleanly.
//   2. Enforces the strict `-NoBattlEye` + `BEClient_x64.dll`-absent private-server safety gate.
//   3. Keeps `KERNEL32.dll` IAT virtual `.ucas` open handles & cursors alive permanently across client hot-reloads.
//   4. Loads & hot-swaps `asa_client_payload.dll` via versioned shadow copy (`asa_client_payload.active.<pid>.<N>.dll`)
//      with a 500 ms mtime/hash background watcher (`asa_payload_detach` -> `FreeLibrary` -> `LoadLibraryW` v2 -> `asa_payload_attach`).

use std::ffi::c_void;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub mod hook_registry;
pub mod host_abi;
pub mod lifecycle;
pub mod local_cas;
pub mod mem_fixes;
pub mod version_proxy;
pub mod vucas_bridge;
mod win32;
#[cfg(windows)]
mod view_family;

use win32::{
    DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH, DisableThreadLibraryCalls, GetCommandLineW,
    GetModuleFileNameW, GetModuleHandleW, HMODULE,
};

static BOOT: OnceLock<Instant> = OnceLock::new();
static LOG_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    Allowed,
    Denied(&'static str),
}

pub fn evaluate_client_gate(
    exe_path: &str,
    cmdline: &str,
    loaded_modules: &[&str],
) -> GateDecision {
    let exe_low = exe_path.to_ascii_lowercase();
    if !exe_low.ends_with("arkascended.exe") {
        return GateDecision::Denied("not ArkAscended.exe");
    }
    if exe_low.contains("arkascended_be.exe") {
        return GateDecision::Denied("BattlEye launcher process");
    }
    for m in loaded_modules {
        let ml = m.to_ascii_lowercase();
        if ml.contains("beclient") || ml.contains("battleye") {
            return GateDecision::Denied("BattlEye module loaded");
        }
    }
    let has_nobattleye = cmdline.split_whitespace().any(|tok| {
        let t = tok.trim_matches('"').to_ascii_lowercase();
        t == "-nobattleye" || t == "/nobattleye"
    });
    if !has_nobattleye {
        return GateDecision::Denied("missing -NoBattlEye launch flag");
    }
    GateDecision::Allowed
}

fn read_wide_z(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 && len < 8192 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

fn current_exe_path() -> String {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    String::from_utf16_lossy(&buf[..n as usize])
}

fn check_gate_in_process() -> GateDecision {
    let exe = current_exe_path();
    let cmdline = read_wide_z(unsafe { GetCommandLineW() });
    let be_name: Vec<u16> = "BEClient_x64.dll\0".encode_utf16().collect();
    let be_loaded = unsafe { !GetModuleHandleW(be_name.as_ptr()).is_null() };
    let mods: Vec<&str> = if be_loaded { vec!["BEClient_x64.dll"] } else { vec![] };
    evaluate_client_gate(&exe, &cmdline, &mods)
}

pub(crate) fn exe_dir() -> PathBuf {
    PathBuf::from(current_exe_path())
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn log(line: &str) {
    let ms = BOOT.get_or_init(Instant::now).elapsed().as_millis();
    if let Ok(_g) = LOG_LOCK.try_lock() {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(exe_dir().join("asa-client-loader.log"))
        {
            let _ = writeln!(f, "[+{ms:>7}ms] {line}");
        }
    }
}

// ---------------------------------------------------------------------------
// 1-shot PE AddressOfEntryPoint trampoline (runs strictly outside DllMain loader lock)
// ---------------------------------------------------------------------------

static ORIG_EP_ADDR: AtomicUsize = AtomicUsize::new(0);
static mut ORIG_EP_BYTES: [u8; 14] = [0u8; 14];

extern "system" fn loader_bootstrap() -> usize {
    let ep = ORIG_EP_ADDR.load(Ordering::Acquire);
    if ep != 0 {
        let orig = unsafe {
            std::slice::from_raw_parts(std::ptr::addr_of!(ORIG_EP_BYTES) as *const u8, 14)
        };
        let _ = unsafe { hook_registry::patch_code(ep as *mut u8, orig) };
    }
    lifecycle::init_loader_once();
    ep
}

#[unsafe(naked)]
unsafe extern "C" fn entry_trampoline() {
    core::arch::naked_asm!(
        "sub rsp, 0x48",
        "mov qword ptr [rsp + 0x20], rcx",
        "mov qword ptr [rsp + 0x28], rdx",
        "mov qword ptr [rsp + 0x30], r8",
        "mov qword ptr [rsp + 0x38], r9",
        "call {boot}",
        "mov rcx, qword ptr [rsp + 0x20]",
        "mov rdx, qword ptr [rsp + 0x28]",
        "mov r8,  qword ptr [rsp + 0x30]",
        "mov r9,  qword ptr [rsp + 0x38]",
        "add rsp, 0x48",
        "jmp rax",
        boot = sym loader_bootstrap,
    );
}

fn install_entry_trampoline() {
    let base = unsafe { GetModuleHandleW(std::ptr::null()) as usize };
    if base == 0 {
        return;
    }
    let pe_off = unsafe { *((base + 0x3c) as *const u32) as usize };
    let ep_rva = unsafe { *((base + pe_off + 24 + 16) as *const u32) as usize };
    if ep_rva == 0 {
        return;
    }
    let ep = base + ep_rva;
    unsafe {
        std::ptr::copy_nonoverlapping(
            ep as *const u8,
            std::ptr::addr_of_mut!(ORIG_EP_BYTES) as *mut u8,
            14,
        );
        ORIG_EP_ADDR.store(ep, Ordering::Release);
        let mut jmp = [0u8; 14];
        hook_registry::write_abs_jmp14(jmp.as_mut_ptr(), entry_trampoline as *const () as usize);
        let _ = hook_registry::patch_code(ep as *mut u8, &jmp);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(module: HMODULE, reason: u32, reserved: *mut c_void) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        unsafe { DisableThreadLibraryCalls(module) };
        BOOT.get_or_init(Instant::now);
        if check_gate_in_process() == GateDecision::Allowed {
            // Strictly loader-lock safe: memory-only PE boot patches + IAT + 14-byte entry trampoline (zero DLL loads/threads/I/O).
            mem_fixes::ensure_installed_in_dllmain();
            vucas_bridge::ensure_iat_installed_in_dllmain();
            install_entry_trampoline();
        }
    } else if reason == DLL_PROCESS_DETACH && reserved.is_null() {
        // At process termination Windows has already killed the worker threads.
        // Their Rust JoinHandles cannot be joined through the payload detach path.
        if check_gate_in_process() == GateDecision::Allowed {
            let _ = lifecycle::unload_payload();
        }
    }
    1
}

/// Exported C-ABI helper to load or hot-swap a payload DLL path (used by tooling and offline DLL proofs).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asa_client_loader_swap_payload(path_utf8: *const u8, len: usize) -> i32 {
    if path_utf8.is_null() || len == 0 {
        return -1;
    }
    let Ok(s) = std::str::from_utf8(unsafe { std::slice::from_raw_parts(path_utf8, len) }) else {
        return -2;
    };
    match lifecycle::load_or_swap_payload_from(std::path::Path::new(s)) {
        Ok(generation) => generation as i32,
        Err(_) => -3,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn asa_client_loader_unload_payload() -> i32 {
    if lifecycle::unload_payload() { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "C" fn asa_client_loader_generation() -> u32 {
    lifecycle::current_generation()
}

/// Exported C-ABI helper returning the exact count of pre-boot PE `mem_fixes` applied in `DllMain`.
#[unsafe(no_mangle)]
pub extern "C" fn asa_loader_mem_patches_applied() -> u32 {
    mem_fixes::mem_patches_applied()
}

/// Exported C-ABI helper returning live local CAS fast-path vs HTTP fallback telemetry counters.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asa_loader_vucas_cas_stats(out: *mut vucas_bridge::LocalCasStats) -> i32 {
    if out.is_null() {
        return -1;
    }
    unsafe { *out = vucas_bridge::bridge().cas_stats() };
    0
}

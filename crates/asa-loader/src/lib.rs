// lib.rs — VERSION.dll DllMain, 1-shot PE AddressOfEntryPoint trampoline (zero loader-lock waits), and shared loader logging.

use std::ffi::c_void;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use asa_abi::{is_asa_exe_path, json_escape};

pub mod hook_registry;
pub mod lifecycle;
pub mod veh;
pub mod version_proxy;
mod win32;

use win32::{
    DisableThreadLibraryCalls, GetCurrentThreadId, GetModuleFileNameW, GetModuleHandleW,
    DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH, HMODULE,
};

static BOOT: OnceLock<Instant> = OnceLock::new();
static LOG_LOCK: Mutex<()> = Mutex::new(());
static DIAG_LOCK: Mutex<()> = Mutex::new(());

fn current_exe_path() -> String {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    String::from_utf16_lossy(&buf[..n as usize])
}

pub(crate) fn is_target_asa_exe() -> bool {
    static TARGET: OnceLock<bool> = OnceLock::new();
    *TARGET.get_or_init(|| is_asa_exe_path(&current_exe_path()))
}

pub(crate) fn exe_dir() -> PathBuf {
    PathBuf::from(current_exe_path())
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn elapsed_ms() -> u64 {
    BOOT.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub(crate) fn log(line: &str) {
    let ms = elapsed_ms();
    if let Ok(_g) = LOG_LOCK.try_lock() {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(exe_dir().join("asa-loader.log"))
        {
            let _ = writeln!(f, "[+{ms:>7}ms] {line}");
        }
    }
}

pub(crate) fn diag_event(kind: &str, msg: &str, extra_json: &str) {
    let ms = elapsed_ms();
    let tid = unsafe { GetCurrentThreadId() };
    let line = if extra_json.is_empty() {
        format!(
            "{{\"t_ms\":{ms},\"tid\":{tid},\"kind\":\"{}\",\"msg\":\"{}\"}}\n",
            json_escape(kind),
            json_escape(msg),
        )
    } else {
        format!(
            "{{\"t_ms\":{ms},\"tid\":{tid},\"kind\":\"{}\",\"msg\":\"{}\",{extra_json}}}\n",
            json_escape(kind),
            json_escape(msg),
        )
    };
    if let Ok(_g) = DIAG_LOCK.try_lock() {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(exe_dir().join("asa-diag.jsonl"))
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

// ---------------------------------------------------------------------------
// 1-shot PE AddressOfEntryPoint trampoline (runs outside Windows loader lock)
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
pub extern "system" fn DllMain(module: HMODULE, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        unsafe { DisableThreadLibraryCalls(module) };
        BOOT.get_or_init(Instant::now);
        if is_target_asa_exe() {
            // Memory-only 14-byte entry trampoline under loader lock; payload copy/LoadLibraryW
            // and VEH init run strictly outside DllMain right before WinMainCRTStartup.
            install_entry_trampoline();
        }
    } else if reason == DLL_PROCESS_DETACH {
        if is_target_asa_exe() {
            let _ = lifecycle::shutdown_payload();
        }
    }
    1
}

/// Process-persistent state store exported by `VERSION.dll` (`asa_loader.dll`) so `asa_payload.dll`
/// preserves `LandscapeGrid` handles & player session tracking seamlessly across hot-reloads.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asa_loader_persist_put(
    key_ptr: *const u8,
    key_len: usize,
    val_ptr: *const u8,
    val_len: usize,
) -> i32 {
    if key_ptr.is_null() || key_len == 0 || (val_len > 0 && val_ptr.is_null()) {
        return -1;
    }
    let Ok(key) = std::str::from_utf8(unsafe { std::slice::from_raw_parts(key_ptr, key_len) }) else {
        return -2;
    };
    let val = if val_len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(val_ptr, val_len) }
    };
    lifecycle::persist_put(key, val);
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn asa_loader_persist_get(
    key_ptr: *const u8,
    key_len: usize,
    out_buf: *mut u8,
    buf_cap: usize,
    out_len: *mut usize,
) -> i32 {
    if key_ptr.is_null() || key_len == 0 || out_len.is_null() {
        return -1;
    }
    let Ok(key) = std::str::from_utf8(unsafe { std::slice::from_raw_parts(key_ptr, key_len) }) else {
        return -2;
    };
    let Some(bytes) = lifecycle::persist_get(key) else {
        unsafe { *out_len = 0 };
        return 1; // not found
    };
    unsafe { *out_len = bytes.len() };
    if bytes.len() > buf_cap || (bytes.len() > 0 && out_buf.is_null()) {
        return 2; // buffer too small (caller can retry using *out_len)
    }
    if !bytes.is_empty() {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf, bytes.len()) };
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn asa_loader_generation() -> u32 {
    lifecycle::current_generation()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn asa_loader_swap_payload(path_utf8: *const u8, len: usize) -> i32 {
    if path_utf8.is_null() || len == 0 {
        return -1;
    }
    let Ok(s) = std::str::from_utf8(unsafe { std::slice::from_raw_parts(path_utf8, len) }) else {
        return -2;
    };
    match lifecycle::load_or_swap_payload_from(std::path::Path::new(s)) {
        Ok(gen) => gen as i32,
        Err(_) => -3,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn asa_loader_unload_payload() -> i32 {
    if lifecycle::shutdown_payload() { 1 } else { 0 }
}

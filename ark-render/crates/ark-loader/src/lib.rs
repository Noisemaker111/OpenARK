//! DllMain, PE AddressOfEntryPoint trampoline, process identity, and shared loader logging for `d3d11.dll`.

use std::ffi::c_void;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use ark_loader_abi::shared::{Exe, classify_exe_path, has_switch_in, json_escape};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

mod d3d11_proxy;
pub mod hook_registry;
mod host_abi;
mod lifecycle;
mod local_swap;
pub mod updater;
pub mod verify;

pub(crate) static BOOT: OnceLock<Instant> = OnceLock::new();
static LOG_LOCK: Mutex<()> = Mutex::new(());
static DIAG_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn exe() -> Option<Exe> {
    static E: OnceLock<Option<Exe>> = OnceLock::new();
    *E.get_or_init(|| {
        let mut buf = [0u16; 1024];
        let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
        classify_exe_path(&String::from_utf16_lossy(&buf[..n as usize]))
    })
}

pub(crate) fn exe_dir() -> PathBuf {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]))
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn command_line() -> String {
    let cmd = unsafe { windows_sys::Win32::System::Environment::GetCommandLineW() };
    if cmd.is_null() {
        return String::new();
    }
    let len = (0..).take_while(|&i| unsafe { *cmd.add(i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(cmd, len) })
}

pub(crate) fn has_switch(name: &str) -> bool {
    has_switch_in(&command_line(), name)
}

pub(crate) fn elapsed_ms() -> u64 {
    BOOT.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub(crate) fn log(line: &str) {
    let name = if exe() == Some(Exe::Server) { "ark-render-server.log" } else { "ark-render.log" };
    let ms = elapsed_ms();
    if let Ok(_g) = LOG_LOCK.try_lock() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(exe_dir().join(name)) {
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
    let name = if exe() == Some(Exe::Server) {
        "ark-render-server-diag.jsonl"
    } else {
        "ark-render-diag.jsonl"
    };
    if let Ok(_g) = DIAG_LOCK.try_lock() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(exe_dir().join(name)) {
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
        let orig = unsafe { std::slice::from_raw_parts(std::ptr::addr_of!(ORIG_EP_BYTES) as *const u8, 14) };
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
        std::ptr::copy_nonoverlapping(ep as *const u8, std::ptr::addr_of_mut!(ORIG_EP_BYTES) as *mut u8, 14);
        ORIG_EP_ADDR.store(ep, Ordering::Release);
        let mut jmp = [0u8; 14];
        hook_registry::write_abs_jmp14(jmp.as_mut_ptr(), entry_trampoline as *const () as usize);
        let _ = hook_registry::patch_code(ep as *mut u8, &jmp);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(_module: HMODULE, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH {
        BOOT.get_or_init(Instant::now);
        if exe().is_some() {
            // Memory-only 14-byte entry trampoline under loader lock; payload download,
            // Ed25519 verification, and LoadLibraryW run right after DllMain finishes,
            // strictly before WinMainCRTStartup.
            install_entry_trampoline();
        }
    }
    1
}

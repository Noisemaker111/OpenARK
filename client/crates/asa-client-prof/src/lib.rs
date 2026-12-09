// lib.rs — -NoBattlEye-gated ASA client profiler DLL entry (VERSION.dll proxy, frame/VRAM telemetry, .pdata sampler, cold-block hook skeleton).

pub mod cold_store;
pub mod gate;
pub mod hooks;
pub mod mem_audit;
pub mod mem_fixes;
pub mod metrics;
pub mod runtime;
pub mod sampler;
pub mod version_proxy;
pub mod virtual_ucas;
pub mod visibility;
pub mod vram;

#[cfg(windows)]
mod win_entry {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::gate::{GateDecision, evaluate_client_gate};

    const DLL_PROCESS_ATTACH: u32 = 1;
    const DLL_PROCESS_DETACH: u32 = 0;

    static ACTIVE: AtomicBool = AtomicBool::new(false);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DisableThreadLibraryCalls(h_lib_module: *mut c_void) -> i32;
        fn GetModuleFileNameW(
            h_module: *mut c_void,
            lp_filename: *mut u16,
            n_size: u32,
        ) -> u32;
        fn GetCommandLineW() -> *const u16;
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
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

    fn check_gate_in_process() -> GateDecision {
        let mut buf = [0u16; 1024];
        let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
        let exe = String::from_utf16_lossy(&buf[..n as usize]);
        let cmdline = read_wide_z(unsafe { GetCommandLineW() });
        let be_name: Vec<u16> = "BEClient_x64.dll\0".encode_utf16().collect();
        let be_loaded = unsafe { !GetModuleHandleW(be_name.as_ptr()).is_null() };
        let mods: Vec<&str> = if be_loaded { vec!["BEClient_x64.dll"] } else { vec![] };
        evaluate_client_gate(&exe, &cmdline, &mods)
    }

    /// DllMain stays strictly loader-lock safe: no LoadLibrary, no waits, no threads spawned here.
    /// Gate evaluation is pure memory inspection; runtime profiler worker attaches on first hook callback.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllMain(
        hinst: *mut c_void,
        reason: u32,
        _reserved: *mut c_void,
    ) -> i32 {
        if reason == DLL_PROCESS_ATTACH {
            unsafe { DisableThreadLibraryCalls(hinst) };
            crate::runtime::record_main_thread_id();
            if check_gate_in_process() == GateDecision::Allowed {
                ACTIVE.store(true, Ordering::Release);
                // Loader-lock safe: no-op unless env vars are set; patches KERNEL32 IAT + verified byte-patches only (zero DLL loads/threads/I/O).
                crate::mem_audit::ensure_installed_in_dllmain();
                crate::mem_fixes::ensure_installed_in_dllmain();
                crate::virtual_ucas::ensure_installed();
            }
        } else if reason == DLL_PROCESS_DETACH {
            ACTIVE.store(false, Ordering::Release);
        }
        1
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn asa_client_prof_is_active() -> bool {
        ACTIVE.load(Ordering::Acquire)
    }
}

#[cfg(windows)]
pub(crate) fn asa_client_prof_is_active_internal() -> bool {
    win_entry::asa_client_prof_is_active()
}

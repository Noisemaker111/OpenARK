// lib.rs — -NoBattlEye-gated ASA client profiler & hot-swappable payload DLL (`asa_client_prof.dll` / `asa_client_payload.dll`).
// Supports BOTH:
//   1. Standalone legacy mode when installed directly as `VERSION.dll` (backward-compatible with `launch-mp-thin.ts`), AND
//   2. Hot-swappable payload mode when loaded by `asa-client-loader` (`VERSION.dll`) via `asa_payload_attach` / `asa_payload_detach`.

#[path = "../../../../crates/ark-vk-pipeline/src/abi.rs"]
pub mod arkv_abi;
pub mod cold_store;
pub mod crash_guard;
#[cfg(windows)]
mod cutover;
pub mod d3d12_capture;
pub mod gate;
pub mod gpu_opts;
pub mod gpu_prof;
pub mod hooks;
pub mod host_abi;
pub mod invariants;
pub mod mem_audit;
pub mod mem_fixes;
pub mod metrics;
pub mod opt_registry;
pub mod real_shader_cutover;
#[cfg(windows)]
mod renderer;
pub mod runtime;
pub mod sampler;
pub mod sdk_client_dump;
pub mod version_proxy;
pub mod virtual_ucas;
pub mod visibility;
pub mod vram;

#[cfg(windows)]
mod win_entry {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

    use crate::gate::{GateDecision, evaluate_client_gate};
    use crate::host_abi::{CLIENT_HOST_ABI_VERSION, ClientHostApi};

    const DLL_PROCESS_ATTACH: u32 = 1;
    const DLL_PROCESS_DETACH: u32 = 0;

    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static STANDALONE_VERSION_MODE: AtomicBool = AtomicBool::new(false);
    static ATTACHED_HOST_PTR: AtomicUsize = AtomicUsize::new(0);
    static ATTACH_COUNT: AtomicU32 = AtomicU32::new(0);
    static DETACH_COUNT: AtomicU32 = AtomicU32::new(0);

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

    fn module_basename_is_version_dll(hinst: *mut c_void) -> bool {
        let mut buf = [0u16; 1024];
        let n = unsafe { GetModuleFileNameW(hinst, buf.as_mut_ptr(), buf.len() as u32) };
        if n == 0 {
            return false;
        }
        let path = String::from_utf16_lossy(&buf[..n as usize]);
        let base = path.rsplit(|c| c == '\\' || c == '/').next().unwrap_or(&path);
        base.eq_ignore_ascii_case("version.dll")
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
    /// - When loaded directly as `VERSION.dll` (standalone legacy mode): sets ACTIVE if gate passes.
    /// - When loaded as a hot-swappable payload (`asa_client_payload*.dll` / `asa_client_prof.dll`):
    ///   lifecycle is driven cleanly via `asa_payload_attach` / `asa_payload_detach` outside loader lock!
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllMain(
        hinst: *mut c_void,
        reason: u32,
        _reserved: *mut c_void,
    ) -> i32 {
        if reason == DLL_PROCESS_ATTACH {
            unsafe { DisableThreadLibraryCalls(hinst) };
            crate::runtime::record_main_thread_id();
            if module_basename_is_version_dll(hinst) {
                STANDALONE_VERSION_MODE.store(true, Ordering::Release);
                if check_gate_in_process() == GateDecision::Allowed {
                    ACTIVE.store(true, Ordering::Release);
                    // Loader-lock safe: no-op unless env vars are set; patches KERNEL32 IAT + verified byte-patches only (zero DLL loads/threads/I/O).
                    crate::mem_audit::ensure_installed_in_dllmain();
                    crate::mem_fixes::ensure_installed_in_dllmain();
                    crate::virtual_ucas::ensure_installed();
                }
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

    /// Hot-reload payload entry point invoked by `asa-client-loader` (`VERSION.dll`) outside loader lock.
    /// Returns `0` on success, `-2` on ABI version mismatch.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn asa_payload_attach(host_ptr: *const ClientHostApi) -> i32 {
        let host = if host_ptr.is_null() {
            None
        } else {
            let h = unsafe { &*host_ptr };
            if h.abi_version != CLIENT_HOST_ABI_VERSION {
                return -2;
            }
            Some(h)
        };

        ATTACHED_HOST_PTR.store(host_ptr as usize, Ordering::Release);
        ACTIVE.store(true, Ordering::Release);
        ATTACH_COUNT.fetch_add(1, Ordering::AcqRel);

        if let Some(h) = host {
            crate::virtual_ucas::attach_hosted(h);
        }
        if check_gate_in_process() == GateDecision::Allowed {
            // Apply any payload-only byte patches (e.g. opt-in `ASA_FRAME_GEN=1` boot gate); loader-applied patches are idempotently skipped.
            crate::mem_fixes::ensure_installed_in_dllmain();
        }
        crate::opt_registry::init_from_env();
        crate::hooks::attach_with_host(host);
        if check_gate_in_process() == GateDecision::Allowed {
            crate::renderer::attach(host);
            crate::real_shader_cutover::attach(host);
            crate::d3d12_capture::attach(host);
            crate::runtime::ensure_started();
            crate::sdk_client_dump::ensure_started_if_requested();
        }
        0
    }

    /// Hot-reload payload teardown invoked by `asa-client-loader` right before `FreeLibrary`.
    /// Cleanly joins worker threads, detaches hooks, atomically restores all overridden CVars to stock,
    /// and unregisters the virtual `.ucas` reader callback while preserving open Win32 handles in the loader.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn asa_payload_detach() -> i32 {
        ACTIVE.store(false, Ordering::Release);
        crate::sdk_client_dump::shutdown();
        crate::runtime::stop_and_join();
        crate::d3d12_capture::detach();
        crate::real_shader_cutover::detach();
        crate::renderer::detach();
        let _summary = crate::hooks::detach_hooks_and_restore_cvars();
        let host_ptr = ATTACHED_HOST_PTR.swap(0, Ordering::AcqRel);
        let host = if host_ptr == 0 {
            None
        } else {
            Some(unsafe { &*(host_ptr as *const ClientHostApi) })
        };
        crate::virtual_ucas::detach_hosted(host);
        crate::invariants::reset_global_trap();
        DETACH_COUNT.fetch_add(1, Ordering::AcqRel);
        0
    }

    /// Alias export matching `asa_client_payload_attach` naming.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn asa_client_payload_attach(host_ptr: *const ClientHostApi) -> i32 {
        unsafe { asa_payload_attach(host_ptr) }
    }

    /// Alias export matching `asa_client_payload_detach` naming.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn asa_client_payload_detach() -> i32 {
        unsafe { asa_payload_detach() }
    }

    /// Inspect payload lifecycle counters (useful for offline Windows DLL reload proofs).
    #[unsafe(no_mangle)]
    pub extern "C" fn asa_client_payload_stats(out_attaches: *mut u32, out_detaches: *mut u32) {
        if !out_attaches.is_null() {
            unsafe { *out_attaches = ATTACH_COUNT.load(Ordering::Acquire) };
        }
        if !out_detaches.is_null() {
            unsafe { *out_detaches = DETACH_COUNT.load(Ordering::Acquire) };
        }
    }
}

#[cfg(windows)]
pub(crate) fn asa_client_prof_is_active_internal() -> bool {
    win_entry::asa_client_prof_is_active()
}

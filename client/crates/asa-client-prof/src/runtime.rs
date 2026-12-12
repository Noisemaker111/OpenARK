// runtime.rs — Read-only live frame/VRAM/.pdata telemetry worker for ArkAscended.exe (UE 5.8.3 BuildID 26821536).
// Starts lazily outside DllMain loader lock on first VERSION.dll proxy call. Zero code patching in ArkAscended.exe.

/// Process-env marker set once the first payload generation has opened `ASA_PROF_OUT`.
#[cfg(windows)]
pub(crate) const PROF_OUT_OPENED_ENV: &str = "ASA_PROF_OUT_OPENED";

/// Only the first payload generation of a process truncates the telemetry log; hot-reloads append.
#[cfg(any(windows, test))]
#[inline]
pub(crate) const fn prof_out_should_truncate(first_generation_in_process: bool) -> bool {
    first_generation_in_process
}

/// Default telemetry window cadence (5 s). This is a CHOICE, not a law: every
/// downstream consumer that acts per window (prove-renderer spawn clicks,
/// camera settlement, sidecar hot-toggle polling in `window_json`) inherits
/// this period as its reaction latency, so a proof that needs ~10 windows
/// pays ~50 s of pure cadence. `ASA_PROF_WINDOW_MS` (clamped 100..=5000)
/// lets a proof opt into a shorter cadence; unset keeps 5 s for every other
/// consumer (bench receipts, grind) byte-for-byte.
#[cfg(any(windows, test))]
pub(crate) const DEFAULT_PROF_WINDOW_MS: u64 = 5_000;

#[cfg(any(windows, test))]
pub(crate) fn prof_window_ms(raw: Option<&str>) -> u64 {
    raw.and_then(|s| s.trim().parse::<u64>().ok())
        .map(|ms| ms.clamp(100, DEFAULT_PROF_WINDOW_MS))
        .unwrap_or(DEFAULT_PROF_WINDOW_MS)
}

#[cfg(windows)]
fn configured_prof_window_ms() -> u64 {
    prof_window_ms(std::env::var("ASA_PROF_WINDOW_MS").ok().as_deref())
}

#[cfg(any(windows, test))]
fn publish_prof_record(path: &std::path::Path, record: std::fmt::Arguments<'_>) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};

    // There is one worker per process. The previous generation joins it before attaching.
    // Use a write handle so FlushFileBuffers has write access, and close it after each
    // record so NTFS publishes the new directory-entry size to watchers.
    let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
    file.seek(SeekFrom::End(0))?;
    file.write_all(format!("{record}\n").as_bytes())?;
    file.sync_all()
}

#[cfg(test)]
mod prof_out_tests {
    use super::{prof_out_should_truncate, publish_prof_record};
    use std::io::{BufRead, BufReader};

    #[test]
    fn hot_reloaded_generations_append_instead_of_wiping_the_session_log() {
        assert!(prof_out_should_truncate(true), "fresh process starts a clean log");
        assert!(
            !prof_out_should_truncate(false),
            "gen 2+ must append (old behaviour wiped phase A)"
        );
    }

    #[test]
    fn every_window_is_visible_through_a_separate_open_handle() {
        let path = std::env::temp_dir().join(format!("asa-prof-windows-{}.jsonl", std::process::id()));
        std::fs::File::create(&path).unwrap();
        let mut reader = BufReader::new(std::fs::File::open(&path).unwrap());
        let mut observed = Vec::new();
        let mut expected = Vec::new();
        let mut expected_len = 0;
        for win in 1..=4 {
            let line = format!(r#"{{"event":"window","win":{win}}}"#);
            publish_prof_record(&path, format_args!("{line}")).unwrap();
            expected_len += line.len() as u64 + 1;
            let mut read = String::new();
            observed.push((
                reader.read_line(&mut read).unwrap(),
                read,
                path.metadata().unwrap().len(),
            ));
            expected.push((line.len() + 1, format!("{line}\n"), expected_len));
        }
        drop(reader);
        std::fs::remove_file(path).unwrap();
        assert_eq!(observed, expected);
    }

    #[test]
    fn prof_window_ms_defaults_to_5s_and_clamps_overrides() {
        use super::{DEFAULT_PROF_WINDOW_MS, prof_window_ms};
        assert_eq!(prof_window_ms(None), DEFAULT_PROF_WINDOW_MS);
        assert_eq!(prof_window_ms(Some("")), DEFAULT_PROF_WINDOW_MS);
        assert_eq!(prof_window_ms(Some("junk")), DEFAULT_PROF_WINDOW_MS);
        assert_eq!(prof_window_ms(Some("500")), 500);
        assert_eq!(prof_window_ms(Some(" 250 ")), 250);
        assert_eq!(prof_window_ms(Some("1")), 100, "sub-100ms polls would spin the worker");
        assert_eq!(prof_window_ms(Some("60000")), DEFAULT_PROF_WINDOW_MS);
    }

    #[test]
    fn real_shader_cutover_telemetry_field_exposes_all_required_counters() {
        let json = crate::real_shader_cutover::window_json();
        for key in [
            "\"active\":",
            "\"registered_psos\":",
            "\"skipped_mesh_psos\":",
            "\"unshared_resource_skips\":",
            "\"cutover_passes\":",
            "\"shadow_passes\":",
            "\"native_fallback_passes\":",
            "\"vis_culled_draws\":",
            "\"vis_culled_passes\":",
            "\"vram_guard_skips\":",
            "\"pass_allowlist_filtered\":",
            "\"total_vulkan_gpu_ms\":",
            "\"last_error\":",
        ] {
            assert!(json.contains(key), "missing key {key} in {json}");
        }
    }

    #[test]
    fn rust_renderer_pass_gpu_ms_fragment_matches_frame_profiler() {
        // `runtime.rs` embeds `renderer::window_json()` as `rust_renderer`; the
        // `pass_gpu_ms` object + array fragments it emits must match
        // `asa-render/tools/frame-profiler.ts` named fields (incl. the `sky_ms`
        // alias for the combined sky+clouds slot).
        let values = [0.401, 1.202, 2.503, 0.104, 0.0, 0.306];
        let fragment = format!(
            r#""pass_gpu_ms":{},"pass_gpu_ms_array":{}"#,
            crate::host_abi::pass_gpu_ms_json(values),
            crate::host_abi::pass_gpu_ms_array_json(values)
        );
        for expected in [
            r#""pass_gpu_ms":{"shadow_ms":0.401"#,
            r#""sky_clouds_ms":2.503"#,
            r#""sky_ms":2.503"#,
            r#""post_slate_ms":0.306}"#,
            r#""pass_gpu_ms_array":[0.401,1.202,2.503,0.104,0.000,0.306]"#,
        ] {
            assert!(fragment.contains(expected), "missing {expected} in {fragment}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn each_window_signals_the_directory_size_watcher() {
        use std::{ffi::c_void, os::windows::ffi::OsStrExt, time::Instant};

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn FindFirstChangeNotificationW(dir: *const u16, subtree: i32, filter: u32) -> *mut c_void;
            fn FindNextChangeNotification(handle: *mut c_void) -> i32;
            fn FindCloseChangeNotification(handle: *mut c_void) -> i32;
            fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        }

        let dir = std::env::temp_dir().join(format!("asa-prof-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("asa_client_prof.jsonl");
        std::fs::File::create(&path).unwrap();
        let wide: Vec<_> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
        const FILE_NOTIFY_CHANGE_SIZE: u32 = 0x8;
        let handle = unsafe { FindFirstChangeNotificationW(wide.as_ptr(), 0, FILE_NOTIFY_CHANGE_SIZE) };
        assert_ne!(handle as usize, usize::MAX);
        let mut results = Vec::new();
        for win in 1..=4 {
            let start = Instant::now();
            publish_prof_record(&path, format_args!(r#"{{"event":"window","win":{win}}}"#)).unwrap();
            let wait = unsafe { WaitForSingleObject(handle, 1000) };
            results.push(wait);
            eprintln!("window {win}: write, sync, and watcher signal in {:?}", start.elapsed());
            assert_ne!(unsafe { FindNextChangeNotification(handle) }, 0);
        }
        unsafe { FindCloseChangeNotification(handle) };
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert_eq!(results, [0; 4]);
    }
}

#[cfg(windows)]
mod win_runtime {
    use std::ffi::c_void;
    use std::fs::{OpenOptions, create_dir_all};
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use super::{PROF_OUT_OPENED_ENV, configured_prof_window_ms, prof_out_should_truncate, publish_prof_record};
    use crate::hooks::{read_telemetry_snapshot, refresh_readonly_cvar_snapshot, take_cvar_drifts};
    use crate::invariants::{InvariantCheckInput, check_and_emit_global};
    use crate::mem_audit::{
        compute_cpu_usage, dump_report as dump_mem_audit_report, is_iat_active as mem_iat_active, logical_cpu_count,
        query_process_cpu_times, query_process_memory_mb,
    };
    use crate::metrics::{FrameSample, FrameWindow, json_escape};
    use crate::sampler::{AlignedContext, RvaFrame, RvaHistogram};
    use crate::virtual_ucas::{
        drain_hot_offsets as drain_vucas_hot_offsets, hooked_slot_count, last_error_snapshot as read_vucas_last_error,
        read_stats_snapshot as read_vucas_stats,
    };
    use crate::vram::{publish_vram_sample, query_vram_snapshot};
    use crate::win_entry::asa_client_prof_is_active;

    // Verified ArkAscended.exe (BuildID 26821536, ARK 98.15, UE 5.8.3) engine globals (read-only):
    const RVA_GRENDER_THREAD_ID: usize = 0x0DEA_9108; // u32
    const RVA_GGAME_THREAD_ID: usize = 0x0DEA_910C; // u32
    const RVA_GFRAME_COUNTER: usize = 0x0DEA_9110; // u64
    const RVA_GSECONDS_PER_CYCLE: usize = 0x0DE7_AE10; // f64
    const RVA_GGAME_THREAD_TIME: usize = 0x0DEF_CCC0; // u32 (cycles)
    const RVA_GRHI_THREAD_TIME: usize = 0x0DEF_CCC4; // u32 (cycles)
    const RVA_GRENDER_THREAD_TIME: usize = 0x0DEF_CCC8; // u32 (cycles)
    const RVA_GGPU_FRAME_TIME: usize = 0x0DEF_FBF0; // u32 (cycles)
    const RVA_GNUM_DRAW_CALLS: usize = 0x0DEB_E058; // u32
    const RVA_GNUM_PRIMS_DRAWN: usize = 0x0DEB_E068; // u32

    const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;

    #[repr(C)]
    struct ThreadEntry32 {
        dw_size: u32,
        cnt_usage: u32,
        th32_thread_id: u32,
        th32_owner_process_id: u32,
        tp_base_pri: i32,
        tp_delta_pri: i32,
        dw_flags: u32,
    }

    const CONTEXT_CONTROL: u32 = 0x0010_0001;
    const CONTEXT_INTEGER: u32 = 0x0010_0002;
    const CONTEXT_FULL_X64: u32 = CONTEXT_CONTROL | CONTEXT_INTEGER;
    const THREAD_SUSPEND_RESUME: u32 = 0x0002;
    const THREAD_GET_CONTEXT: u32 = 0x0008;
    const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x0800;
    const UNW_FLAG_NHANDLER: u32 = 0;

    static STARTED: AtomicBool = AtomicBool::new(false);
    static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
    static MAIN_TID: AtomicU32 = AtomicU32::new(0);
    static WORKER_HANDLE: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

    #[repr(C)]
    struct RuntimeFunction {
        begin_address: u32,
        end_address: u32,
        unwind_data: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        fn GetModuleFileNameW(h_module: *mut c_void, lp_filename: *mut u16, n_size: u32) -> u32;
        fn GetCurrentProcessId() -> u32;
        fn GetCurrentThreadId() -> u32;
        fn OpenThread(dw_desired_access: u32, b_inherit_handle: i32, dw_thread_id: u32) -> *mut c_void;
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn SuspendThread(h_thread: *mut c_void) -> u32;
        fn ResumeThread(h_thread: *mut c_void) -> u32;
        fn GetThreadContext(h_thread: *mut c_void, lp_context: *mut AlignedContext) -> i32;
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
        fn Thread32First(h_snapshot: *mut c_void, lpte: *mut ThreadEntry32) -> i32;
        fn Thread32Next(h_snapshot: *mut c_void, lpte: *mut ThreadEntry32) -> i32;
        fn GetThreadDescription(h_thread: *mut c_void, ppsz_thread_description: *mut *mut u16) -> i32;
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
        fn RtlLookupFunctionEntry(
            control_pc: u64,
            image_base: *mut u64,
            history_table: *mut c_void,
        ) -> *const RuntimeFunction;
        fn RtlVirtualUnwind(
            handler_type: u32,
            image_base: u64,
            control_pc: u64,
            function_entry: *const RuntimeFunction,
            context_record: *mut AlignedContext,
            handler_data: *mut *mut c_void,
            establisher_frame: *mut u64,
            context_pointers: *mut c_void,
        ) -> *mut c_void;
    }

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(u_period: u32) -> u32;
        fn timeEndPeriod(u_period: u32) -> u32;
    }

    pub fn record_main_thread_id() {
        let tid = unsafe { GetCurrentThreadId() };
        MAIN_TID.store(tid, Ordering::Release);
    }

    pub fn ensure_started() {
        if !asa_client_prof_is_active() {
            return;
        }
        if STARTED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        STOP_REQUESTED.store(false, Ordering::Release);
        if let Ok(handle) = std::thread::Builder::new()
            .name("asa-client-prof".into())
            .spawn(worker_main)
        {
            if let Ok(mut g) = WORKER_HANDLE.lock() {
                *g = Some(handle);
            }
        } else {
            STARTED.store(false, Ordering::Release);
        }
    }

    /// Cleanly stop and join the profiler worker thread before `FreeLibrary` during live hot-reload.
    pub fn stop_and_join() {
        STOP_REQUESTED.store(true, Ordering::Release);
        let handle = WORKER_HANDLE.lock().ok().and_then(|mut g| g.take());
        if let Some(h) = handle {
            let _ = h.join();
        }
        STARTED.store(false, Ordering::Release);
    }

    fn resolve_output_path() -> PathBuf {
        if let Ok(p) = std::env::var("ASA_PROF_OUT") {
            if !p.trim().is_empty() {
                return PathBuf::from(p);
            }
        }
        let mut buf = [0u16; 1024];
        let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
        let exe = PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]));
        // <Install>/ShooterGame/Binaries/Win64/ArkAscended.exe -> <Install>/ShooterGame/Saved/Logs/asa_client_prof.jsonl
        let dir = exe
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .map(|p| p.join("Saved").join("Logs"))
            .unwrap_or_else(std::env::temp_dir);
        let _ = create_dir_all(&dir);
        dir.join("asa_client_prof.jsonl")
    }

    /// Sample one remote thread's `.pdata` stack into a caller-provided fixed array (ZERO heap allocs while suspended!).
    unsafe fn sample_thread_stack_noalloc(h_thread: *mut c_void, exe_base: usize, out: &mut [RvaFrame; 24]) -> usize {
        let mut ctx = AlignedContext::default();
        ctx.set_context_flags(CONTEXT_FULL_X64);

        let prev = unsafe { SuspendThread(h_thread) };
        if prev == u32::MAX {
            return 0;
        }
        let mut count = 0usize;
        if unsafe { GetThreadContext(h_thread, &mut ctx) } != 0 {
            while count < out.len() {
                let rip = ctx.rip();
                if rip == 0 {
                    break;
                }
                let mut image_base: u64 = 0;
                let func = unsafe { RtlLookupFunctionEntry(rip, &mut image_base, std::ptr::null_mut()) };
                if func.is_null() || image_base == 0 {
                    break;
                }
                if image_base as usize == exe_base {
                    let rva = (func as usize)
                        .checked_sub(0)
                        .map(|_| unsafe { (*func).begin_address })
                        .unwrap_or((rip - image_base) as u32);
                    out[count] = RvaFrame {
                        module_base: image_base as usize,
                        rva,
                    };
                    count += 1;
                }
                let mut handler_data: *mut c_void = std::ptr::null_mut();
                let mut establisher: u64 = 0;
                unsafe {
                    RtlVirtualUnwind(
                        UNW_FLAG_NHANDLER,
                        image_base,
                        rip,
                        func,
                        &mut ctx,
                        &mut handler_data,
                        &mut establisher,
                        std::ptr::null_mut(),
                    );
                }
            }
        }
        unsafe { ResumeThread(h_thread) };
        count
    }

    /// Discover a sibling thread ID in the current process by Win32 `GetThreadDescription` substring match.
    fn find_thread_id_by_name(needle: &str) -> u32 {
        let my_pid = unsafe { GetCurrentProcessId() };
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snap.is_null() || snap as isize == -1 {
            return 0;
        }
        let mut te: ThreadEntry32 = unsafe { std::mem::zeroed() };
        te.dw_size = std::mem::size_of::<ThreadEntry32>() as u32;
        let mut found = 0u32;
        if unsafe { Thread32First(snap, &mut te) } != 0 {
            loop {
                if te.th32_owner_process_id == my_pid {
                    let h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, te.th32_thread_id) };
                    if !h.is_null() {
                        let mut desc: *mut u16 = std::ptr::null_mut();
                        let hr = unsafe { GetThreadDescription(h, &mut desc) };
                        if hr >= 0 && !desc.is_null() {
                            let mut len = 0usize;
                            unsafe {
                                while *desc.add(len) != 0 && len < 256 {
                                    len += 1;
                                }
                            }
                            let name = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(desc, len) });
                            unsafe { LocalFree(desc.cast()) };
                            if name.contains(needle) {
                                found = te.th32_thread_id;
                                unsafe { CloseHandle(h) };
                                break;
                            }
                        }
                        unsafe { CloseHandle(h) };
                    }
                }
                if unsafe { Thread32Next(snap, &mut te) } == 0 {
                    break;
                }
            }
        }
        unsafe { CloseHandle(snap) };
        found
    }

    fn worker_main() {
        let out_path = resolve_output_path();
        let mem_audit_out: Option<PathBuf> = std::env::var("ASA_CLIENT_MEM_AUDIT_OUT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                if mem_iat_active()
                    || matches!(
                        std::env::var("ASA_CLIENT_MEM_AUDIT").ok().as_deref(),
                        Some("1" | "true" | "TRUE" | "yes" | "YES")
                    )
                {
                    Some(out_path.with_file_name("asa_client_mem_audit.json"))
                } else {
                    None
                }
            });
        let run_id = std::env::var("ASA_PROF_RUN").unwrap_or_else(|_| "live".into());
        let exe_base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        if exe_base == 0 {
            return;
        }

        if let Some(parent) = out_path.parent() {
            let _ = create_dir_all(parent);
        }
        // First payload generation in this process starts a fresh log; hot-reloaded generations append so
        // one live session keeps every phase (A/B grinds count `prof_init` lines as re-attach events).
        // The marker lives in the process env, which survives `FreeLibrary` of the old payload.
        let first_gen = std::env::var_os(PROF_OUT_OPENED_ENV).is_none();
        let mut opts = OpenOptions::new();
        opts.create(true);
        if prof_out_should_truncate(first_gen) {
            opts.write(true).truncate(true);
        } else {
            opts.append(true);
        }
        if opts.open(&out_path).is_err() {
            return;
        }
        if first_gen {
            unsafe { std::env::set_var(PROF_OUT_OPENED_ENV, "1") };
        }

        let init_snap = read_telemetry_snapshot();
        let init_vucas = read_vucas_stats();
        let logical_cpus = logical_cpu_count();
        let _ = publish_prof_record(
            &out_path,
            format_args!(
                "{{\"event\":\"prof_init\",\"run\":\"{}\",\"exe_base\":\"0x{:x}\",\"main_tid\":{},\"logical_cpus\":{},\"mem_iat\":{},\"mem_patches\":{},\"hooks_installed\":{},\"dlss_lock\":{},\"vucas_active\":{},\"vucas_hooks\":{}}}",
                json_escape(&run_id),
                exe_base,
                MAIN_TID.load(Ordering::Acquire),
                logical_cpus,
                mem_iat_active(),
                crate::mem_fixes::mem_patches_applied(),
                init_snap.hooks_installed,
                init_snap.dlss_lock_active,
                init_vucas.active,
                hooked_slot_count()
            ),
        );

        unsafe { timeBeginPeriod(1) };

        let main_tid = MAIN_TID.load(Ordering::Acquire);
        let h_main = if main_tid != 0 {
            unsafe {
                OpenThread(
                    THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION,
                    0,
                    main_tid,
                )
            }
        } else {
            std::ptr::null_mut()
        };
        let mut rt_tid = 0u32;
        let mut h_rt: *mut c_void = std::ptr::null_mut();
        let mut h_rhi: *mut c_void = std::ptr::null_mut();

        let mut window = FrameWindow::with_capacity(2048);
        let mut hist = RvaHistogram::default();
        let mut rt_hist = RvaHistogram::default();
        let mut rhi_hist = RvaHistogram::default();
        let mut last_fc: u64 = unsafe { *((exe_base + RVA_GFRAME_COUNTER) as *const u64) };
        let mut last_frame_t = Instant::now();
        let mut window_start = Instant::now();
        let mut last_sample_t = Instant::now();
        let mut last_vram_poll_t = Instant::now();
        let mut last_vram_snap = query_vram_snapshot().ok();
        if let Some(ref snap) = last_vram_snap {
            publish_vram_sample(snap);
        }
        let mut prev_cpu = query_process_cpu_times();
        let mut prev_dlss_is_active = 0u64;
        let mut prev_dlss_begin_view = 0u64;
        let mut prev_dlss_calls = 0u64;
        let mut prev_ngx_calls = 0u64;
        let mut prev_tsr_calls = 0u64;
        let mut prev_vucas_reads = 0u64;
        let mut prev_vucas_bytes = 0u64;
        let mut last_mem_dump_sec = 0.0f64;
        let mut rhi_sum_ms = 0.0f64;
        let mut draws_sum = 0u64;
        let mut prims_sum = 0u64;
        let mut win_idx = 0u64;
        let boot_t = Instant::now();
        let window_interval = Duration::from_millis(configured_prof_window_ms());

        let mut stack_buf = [const { RvaFrame { module_base: 0, rva: 0 } }; 24];

        while asa_client_prof_is_active() && !STOP_REQUESTED.load(Ordering::Acquire) {
            let fc = unsafe { std::ptr::read_volatile((exe_base + RVA_GFRAME_COUNTER) as *const u64) };
            let now = Instant::now();

            if fc > last_fc {
                let delta_frames = fc - last_fc;
                let dt_ms = now.duration_since(last_frame_t).as_secs_f64() * 1000.0;
                last_frame_t = now;
                last_fc = fc;

                let spc = unsafe { std::ptr::read_volatile((exe_base + RVA_GSECONDS_PER_CYCLE) as *const f64) };
                let valid_spc = spc.is_finite() && spc > 1e-12 && spc < 1e-3;
                let cyc_to_ms = if valid_spc { spc * 1000.0 } else { 0.0 };

                let gt_c = unsafe { std::ptr::read_volatile((exe_base + RVA_GGAME_THREAD_TIME) as *const u32) };
                let rhi_c = unsafe { std::ptr::read_volatile((exe_base + RVA_GRHI_THREAD_TIME) as *const u32) };
                let rt_c = unsafe { std::ptr::read_volatile((exe_base + RVA_GRENDER_THREAD_TIME) as *const u32) };
                let gpu_c = unsafe { std::ptr::read_volatile((exe_base + RVA_GGPU_FRAME_TIME) as *const u32) };
                let draws = unsafe { std::ptr::read_volatile((exe_base + RVA_GNUM_DRAW_CALLS) as *const u32) };
                let prims = unsafe { std::ptr::read_volatile((exe_base + RVA_GNUM_PRIMS_DRAWN) as *const u32) };

                let per_frame_ms = (dt_ms / (delta_frames as f64)).clamp(0.1, 10_000.0) as f32;
                let gt_ms = ((gt_c as f64) * cyc_to_ms).clamp(0.0, 5000.0) as f32;
                let rt_ms = ((rt_c as f64) * cyc_to_ms).clamp(0.0, 5000.0) as f32;
                let rhi_ms = ((rhi_c as f64) * cyc_to_ms).clamp(0.0, 5000.0);
                let gpu_ms = ((gpu_c as f64) * cyc_to_ms).clamp(0.0, 5000.0) as f32;

                // Record each completed frame in the delta.
                let emit_n = delta_frames.min(16);
                for k in 0..emit_n {
                    window.push(FrameSample {
                        frame_idx: fc - emit_n + 1 + k,
                        total_ms: per_frame_ms,
                        game_thread_ms: gt_ms,
                        render_thread_ms: rt_ms,
                        gpu_ms,
                        present_wait_ms: 0.0,
                    });
                    rhi_sum_ms += rhi_ms;
                    draws_sum += draws as u64;
                    prims_sum += prims as u64;
                }
            }

            // Sample GT, RT & RHI `.pdata` stacks at ~40 Hz (25 ms) — negligible overhead, full 3-thread visibility.
            if now.duration_since(last_sample_t) >= Duration::from_millis(25) {
                last_sample_t = now;
                if !h_main.is_null() {
                    let n = unsafe { sample_thread_stack_noalloc(h_main, exe_base, &mut stack_buf) };
                    if n > 0 {
                        hist.record_stack(&stack_buf[..n]);
                    }
                }
                if !h_rt.is_null() {
                    let n = unsafe { sample_thread_stack_noalloc(h_rt, exe_base, &mut stack_buf) };
                    if n > 0 {
                        rt_hist.record_stack(&stack_buf[..n]);
                    }
                }
                if !h_rhi.is_null() {
                    let n = unsafe { sample_thread_stack_noalloc(h_rhi, exe_base, &mut stack_buf) };
                    if n > 0 {
                        rhi_hist.record_stack(&stack_buf[..n]);
                    }
                }
            }

            // Refresh DXGI local/non-local VRAM usage at 1 Hz off GameThread so the GameThread
            // VRAM budget hysteresis controller (`hook.vram_budget_hysteresis`) reads fresh DXGI
            // budget pressure in ~2 ns with zero COM calls on the main thread.
            if now.duration_since(last_vram_poll_t) >= Duration::from_secs(1) {
                last_vram_poll_t = now;
                if let Ok(snap) = query_vram_snapshot() {
                    publish_vram_sample(&snap);
                    crate::crash_guard::note_vram_sample_mb(snap.local_budget_mb, snap.local_usage_mb);
                    last_vram_snap = Some(snap);
                }
            }

            // Emit telemetry window (FPS, p50/p95/p99, 1% low, GT/RT/RHI/GPU ms, RAM/CPU%, DXGI VRAM, DLSS/TSR calls, top .pdata RVAs).
            // Cadence defaults to 5 s; `ASA_PROF_WINDOW_MS` lets prove-renderer run at 500 ms
            // so its per-window reactions (spawn clicks, settlement, hot-toggle flips) stop
            // paying 5 s of latency per step.
            if now.duration_since(window_start) >= window_interval {
                win_idx += 1;
                let elapsed_s = boot_t.elapsed().as_secs_f64();
                let win_wall_s = now.duration_since(window_start).as_secs_f64();

                // Lazily resolve RenderThread (`GRenderThreadId`) and RHIThread handles once engine creates them.
                let cur_rt = unsafe { std::ptr::read_volatile((exe_base + RVA_GRENDER_THREAD_ID) as *const u32) };
                if cur_rt != 0 && cur_rt != rt_tid && cur_rt != main_tid {
                    if !h_rt.is_null() {
                        unsafe { CloseHandle(h_rt) };
                    }
                    rt_tid = cur_rt;
                    h_rt = unsafe {
                        OpenThread(
                            THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION,
                            0,
                            rt_tid,
                        )
                    };
                }
                if h_rhi.is_null() && elapsed_s >= 5.0 {
                    let found_rhi = find_thread_id_by_name("RHIThread");
                    if found_rhi != 0 && found_rhi != main_tid && found_rhi != rt_tid {
                        h_rhi = unsafe {
                            OpenThread(
                                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION,
                                0,
                                found_rhi,
                            )
                        };
                    }
                }

                // Auto-dump 100%-reconciled VirtualQuery + VirtualAlloc memory report once in steady state.
                if let Some(ref mp) = mem_audit_out {
                    if elapsed_s >= 42.0 && (last_mem_dump_sec == 0.0 || elapsed_s - last_mem_dump_sec >= 25.0) {
                        last_mem_dump_sec = elapsed_s;
                        let _ = dump_mem_audit_report(mp);
                    }
                }

                let cur_cpu = query_process_cpu_times();
                let (cpu_pct, cpu_cores) = compute_cpu_usage(prev_cpu, cur_cpu, win_wall_s, logical_cpus);
                prev_cpu = cur_cpu;
                let pmem = query_process_memory_mb();

                let vram = query_vram_snapshot().ok().or_else(|| last_vram_snap.clone());
                if let Some(ref snap) = vram {
                    publish_vram_sample(snap);
                    last_vram_snap = Some(snap.clone());
                }
                let (v_local, v_budget, v_spill) = vram
                    .as_ref()
                    .map(|v| (v.local_usage_mb, v.local_budget_mb, v.nonlocal_usage_mb))
                    .unwrap_or((0.0, 0.0, 0.0));

                let renderer_json = crate::renderer::window_json()
                    .map(|json| format!(",\"rust_renderer\":{json}"))
                    .unwrap_or_default();
                let real_shader_cutover_json =
                    format!(",\"real_shader_cutover\":{}", crate::real_shader_cutover::window_json());
                if let Some(s) = window.summarize() {
                    let nf = s.frames.max(1) as f64;
                    let rhi_mean = rhi_sum_ms / nf;
                    let avg_draws = draws_sum / s.frames.max(1) as u64;
                    let avg_prims = prims_sum / s.frames.max(1) as u64;
                    let fmt_frames = |list: Vec<(RvaFrame, u64, f64)>| -> String {
                        list.iter()
                            .map(|(f, cnt, pct)| {
                                format!("{{\"rva\":\"0x{:08x}\",\"n\":{},\"pct\":{:.1}}}", f.rva, cnt, pct)
                            })
                            .collect::<Vec<_>>()
                            .join(",")
                    };
                    let top_json = fmt_frames(hist.top_inclusive(10));
                    let leaf_json = fmt_frames(hist.top_leaf(8));
                    let rt_leaf_json = fmt_frames(rt_hist.top_leaf(6));
                    let rhi_leaf_json = fmt_frames(rhi_hist.top_leaf(6));

                    let mut hsnap = read_telemetry_snapshot();
                    if hsnap.hooks_installed == 0 {
                        refresh_readonly_cvar_snapshot();
                        hsnap = read_telemetry_snapshot();
                    }
                    let d_dlss_active = hsnap.dlss_is_active_calls.saturating_sub(prev_dlss_is_active);
                    let d_dlss_begin = hsnap.dlss_begin_view_calls.saturating_sub(prev_dlss_begin_view);
                    let d_dlss = hsnap.dlss_add_passes_calls.saturating_sub(prev_dlss_calls);
                    let d_ngx = hsnap.ngx_exec_dlss_calls.saturating_sub(prev_ngx_calls);
                    let d_tsr = hsnap.tsr_add_passes_calls.saturating_sub(prev_tsr_calls);
                    prev_dlss_is_active = hsnap.dlss_is_active_calls;
                    prev_dlss_begin_view = hsnap.dlss_begin_view_calls;
                    prev_dlss_calls = hsnap.dlss_add_passes_calls;
                    prev_ngx_calls = hsnap.ngx_exec_dlss_calls;
                    prev_tsr_calls = hsnap.tsr_add_passes_calls;

                    let vsnap = read_vucas_stats();
                    let d_vucas_reads = vsnap.reads.saturating_sub(prev_vucas_reads);
                    let d_vucas_bytes = vsnap.bytes.saturating_sub(prev_vucas_bytes);
                    prev_vucas_reads = vsnap.reads;
                    prev_vucas_bytes = vsnap.bytes;
                    let win_s = win_wall_s.max(0.001);
                    let vucas_mb_s = (d_vucas_bytes as f64) / (1024.0 * 1024.0) / win_s;
                    let vucas_reads_s = (d_vucas_reads as f64) / win_s;
                    let (vucas_unique_offs, hot_offs) = drain_vucas_hot_offsets(8);
                    let hot_offs_json = hot_offs
                        .iter()
                        .map(|h| format!("{{\"off\":\"0x{:x}\",\"len\":{},\"n\":{}}}", h.offset, h.len, h.count))
                        .collect::<Vec<_>>()
                        .join(",");
                    // Check runtime Layer 2 conservation/liveness invariants + core silent-failure traps.
                    let top_hot = hot_offs.first();
                    let conservation = crate::invariants::UniversalConservationProbes {
                        asset_fallback: crate::invariants::AssetFallbackProbe {
                            in_world: fc >= crate::invariants::DLSS_CHECK_MIN_FRAMES,
                            fallback_textures_bound: 0,
                            fallback_materials_bound: 0,
                            missing_font_glyphs: 0,
                            failed_indexed_reads: vsnap.errors,
                        },
                        stream_thrash: crate::invariants::StreamThrashProbe {
                            active: vsnap.active && top_hot.is_some(),
                            window_secs: win_s as f32,
                            camera_travel_m: 0.0,
                            max_chunk_refetches: top_hot.map(|h| h.count as u64).unwrap_or(0),
                            hot_chunk_offset: top_hot.map(|h| h.offset).unwrap_or(0),
                            hot_chunk_len: top_hot.map(|h| h.len).unwrap_or(0),
                        },
                        ..Default::default()
                    };
                    let _ = check_and_emit_global(&InvariantCheckInput {
                        frame_counter: fc,
                        hooks: hsnap,
                        vucas: vsnap,
                        vucas_last_error: read_vucas_last_error(),
                        cvar_drifts: take_cvar_drifts(),
                        conservation,
                    });
                    let gpu_passes_json = crate::gpu_prof::drain_window_snapshot().to_json();
                    let gpu_opts_json = crate::gpu_opts::gpu_opts_snapshot().to_json();
                    let _ = publish_prof_record(
                        &out_path,
                        format_args!(
                            "{{\"event\":\"window\",\"win\":{},\"t_sec\":{:.1},\"run\":\"{}\",\"frames\":{},\"frame_counter\":{},\"mean_fps\":{:.2},\"mean_ms\":{:.3},\"p50_ms\":{:.3},\"p95_ms\":{:.3},\"p99_ms\":{:.3},\"low_1pct_fps\":{:.2},\"low_0_1pct_fps\":{:.2},\"max_ms\":{:.3},\"avg_fps_engine\":{:.2},\"avg_ms_engine\":{:.3},\"ffx_fi_fps\":{:.2},\"ffx_fi_ms\":{:.3},\"gt_ms\":{:.3},\"rt_ms\":{:.3},\"rhi_ms\":{:.3},\"gpu_ms\":{:.3},\"gpu_passes\":{},\"gpu_opts\":{},\"draws\":{},\"prims\":{},\"hitches_25ms\":{},\"hitches_50ms\":{},\"hitches_100ms\":{},\"limiter\":\"{}\",\"priv_mb\":{:.1},\"ws_mb\":{:.1},\"peak_ws_mb\":{:.1},\"cpu_pct\":{:.2},\"cpu_cores\":{:.2},\"vram_local_mb\":{:.1},\"vram_budget_mb\":{:.1},\"vram_spill_mb\":{:.1},\"vram_hyst\":{{\"active\":{},\"pool_mb\":{},\"pressure_pct\":{:.1},\"shrinks\":{},\"grows\":{}}},\"dlss_is_active\":{},\"dlss_begin_view\":{},\"dlss_passes\":{},\"ngx_evals\":{},\"tsr_passes\":{},\"nvngx_core\":{},\"nvngx_loaded\":{},\"sl_interposer\":{},\"sl_dlss_loaded\":{},\"sl_reflex_loaded\":{},\"amd_ffx_fg_loaded\":{},\"grhi_vendor\":\"0x{:x}\",\"d3d12_enhanced_barriers\":{},\"ngx_proton\":{},\"dlss_d3d12\":{},\"ngx_init_calls\":{},\"ngx_init_rc\":\"0x{:08x}\",\"mem_patches\":{},\"navmesh_caps\":{},\"samples\":{},\"vucas_reads\":{},\"vucas_bytes\":{},\"vucas_mb_s\":{:.2},\"vucas_reads_s\":{:.1},\"vucas_unique_offs\":{},\"top_hot_offsets\":[{}],\"vucas_p50_us\":{},\"vucas_p95_us\":{},\"vucas_errors\":{},\"hooks\":{{\"installed\":{},\"dlss_lock\":{},\"fg_active\":{},\"apply_calls\":{},\"res_overrides\":{},\"dlss_blocks\":{},\"fsr_fi_blocks\":{},\"cvar_enforces\":{}}},\"cvars\":{{\"screen_pct\":{:.2},\"ngx_en\":{},\"dlss_en\":{},\"dlss_sup\":{},\"dlss_sup_enum\":{},\"dlss_mode_enum\":{},\"fsr_en\":{},\"fsr_fi\":{},\"reflex_en\":{},\"reflex_mode\":{},\"aa_method\":{},\"hzb\":{},\"cloud_ess\":{},\"cloud_async\":{},\"lumen_refl_async\":{},\"lumen_cull_ug\":{},\"anim_budget\":{},\"mesh_pool_mb\":{},\"tex_pool_mb\":{},\"drop_mips\":{},\"hidden_prim_scale\":{:.2},\"io_cache_mb\":{},\"limit_to_vram\":{},\"d3d12_adj_pool\":{},\"frames_full_upd\":{},\"fixed_pool\":{},\"vt_pool_scale\":{:.2},\"nanite_pool_mb\":{},\"eff_tex_pool_mb\":{},\"alloc_tex_pool_mb\":{},\"pool_vram_pct\":{}}},\"top_rvas\":[{}],\"top_leaf\":[{}],\"top_rt_leaf\":[{}],\"top_rhi_leaf\":[{}]{}{}}}",
                            win_idx,
                            elapsed_s,
                            json_escape(&run_id),
                            s.frames,
                            fc,
                            s.mean_fps,
                            s.mean_ms,
                            s.p50_ms,
                            s.p95_ms,
                            s.p99_ms,
                            s.low_1pct_fps,
                            s.low_0_1pct_fps,
                            s.max_ms,
                            hsnap.live_avg_fps_engine,
                            hsnap.live_avg_ms_engine,
                            hsnap.live_ffx_fi_fps,
                            hsnap.live_ffx_fi_ms,
                            s.gt_mean_ms,
                            s.rt_mean_ms,
                            rhi_mean,
                            s.gpu_mean_ms,
                            gpu_passes_json,
                            gpu_opts_json,
                            avg_draws,
                            avg_prims,
                            s.hitches_25ms,
                            s.hitches_50ms,
                            s.hitches_100ms,
                            s.limiter,
                            pmem.private_mb,
                            pmem.working_set_mb,
                            pmem.peak_working_set_mb,
                            cpu_pct,
                            cpu_cores,
                            v_local,
                            v_budget,
                            v_spill,
                            hsnap.vram_hyst_active,
                            hsnap.vram_hyst_pool_mb,
                            hsnap.vram_hyst_pressure_pct,
                            hsnap.vram_hyst_shrinks,
                            hsnap.vram_hyst_grows,
                            d_dlss_active,
                            d_dlss_begin,
                            d_dlss,
                            d_ngx,
                            d_tsr,
                            hsnap.nvngx_core_loaded,
                            hsnap.nvngx_dlss_loaded,
                            hsnap.sl_interposer_loaded,
                            hsnap.sl_dlss_loaded,
                            hsnap.sl_reflex_loaded,
                            hsnap.amd_ffx_fg_loaded,
                            hsnap.grhi_vendor_id,
                            hsnap.d3d12_enhanced_barriers,
                            hsnap.ngx_proton_flag,
                            hsnap.dlss_d3d12_setting,
                            hsnap.ngx_init_calls,
                            hsnap.ngx_init_rc,
                            crate::mem_fixes::mem_patches_applied(),
                            crate::mem_fixes::navmesh_caps_applied(),
                            hist.total_samples,
                            vsnap.reads,
                            vsnap.bytes,
                            vucas_mb_s,
                            vucas_reads_s,
                            vucas_unique_offs,
                            hot_offs_json,
                            vsnap.p50_us,
                            vsnap.p95_us,
                            vsnap.errors,
                            hsnap.hooks_installed,
                            hsnap.dlss_lock_active,
                            hsnap.frame_gen_active,
                            hsnap.apply_settings_calls,
                            hsnap.res_scale_overrides,
                            hsnap.dlss_disable_blocked,
                            hsnap.fsr_fi_disable_blocked,
                            hsnap.cvar_enforcements,
                            hsnap.live_screen_pct,
                            hsnap.live_ngx_enable,
                            hsnap.live_dlss_enable,
                            hsnap.live_dlss_supported,
                            hsnap.live_dlss_support_enum,
                            hsnap.live_dlss_mode_enum,
                            hsnap.live_fsr_enable,
                            hsnap.live_fsr_fi_enable,
                            hsnap.live_reflex_enable,
                            hsnap.live_reflex_mode,
                            hsnap.live_aa_method,
                            hsnap.live_hzb_occlusion,
                            hsnap.live_cloud_ess,
                            hsnap.live_cloud_async,
                            hsnap.live_lumen_refl_async,
                            hsnap.live_lumen_cull_ug,
                            hsnap.live_anim_budget,
                            hsnap.live_mesh_pool_mb,
                            hsnap.live_tex_pool_mb,
                            hsnap.live_drop_mips,
                            hsnap.live_hidden_prim_scale,
                            hsnap.live_io_cache_mb,
                            hsnap.live_limit_to_vram,
                            hsnap.live_d3d12_adj_pool,
                            hsnap.live_frames_full_upd,
                            hsnap.live_fixed_pool,
                            hsnap.live_vt_pool_scale,
                            hsnap.live_nanite_pool_mb,
                            hsnap.live_eff_tex_pool_mb,
                            hsnap.live_alloc_tex_pool_mb,
                            hsnap.live_pool_vram_pct,
                            top_json,
                            leaf_json,
                            rt_leaf_json,
                            rhi_leaf_json,
                            renderer_json,
                            real_shader_cutover_json,
                        ),
                    );
                } else {
                    let vsnap = read_vucas_stats();
                    let _ = publish_prof_record(
                        &out_path,
                        format_args!(
                            "{{\"event\":\"heartbeat\",\"win\":{},\"t_sec\":{:.1},\"run\":\"{}\",\"frame_counter\":{},\"priv_mb\":{:.1},\"ws_mb\":{:.1},\"peak_ws_mb\":{:.1},\"cpu_pct\":{:.2},\"cpu_cores\":{:.2},\"vram_local_mb\":{:.1},\"vram_budget_mb\":{:.1},\"vram_spill_mb\":{:.1},\"vucas_reads\":{},\"vucas_bytes\":{},\"vucas_p50_us\":{},\"vucas_p95_us\":{},\"vucas_errors\":{}{}{}}}",
                            win_idx,
                            elapsed_s,
                            json_escape(&run_id),
                            fc,
                            pmem.private_mb,
                            pmem.working_set_mb,
                            pmem.peak_working_set_mb,
                            cpu_pct,
                            cpu_cores,
                            v_local,
                            v_budget,
                            v_spill,
                            vsnap.reads,
                            vsnap.bytes,
                            vsnap.p50_us,
                            vsnap.p95_us,
                            vsnap.errors,
                            renderer_json,
                            real_shader_cutover_json,
                        ),
                    );
                }

                window.clear();
                hist = RvaHistogram::default();
                rt_hist = RvaHistogram::default();
                rhi_hist = RvaHistogram::default();
                rhi_sum_ms = 0.0;
                draws_sum = 0;
                prims_sum = 0;
                window_start = Instant::now();
            }

            std::thread::sleep(Duration::from_millis(1));
        }

        if !h_main.is_null() {
            unsafe { CloseHandle(h_main) };
        }
        if !h_rt.is_null() {
            unsafe { CloseHandle(h_rt) };
        }
        if !h_rhi.is_null() {
            unsafe { CloseHandle(h_rhi) };
        }
        let _ = RVA_GGAME_THREAD_ID;
        unsafe { timeEndPeriod(1) };
    }
}

pub fn record_main_thread_id() {
    #[cfg(windows)]
    win_runtime::record_main_thread_id();
}

pub fn ensure_started() {
    #[cfg(windows)]
    win_runtime::ensure_started();
}

pub fn stop_and_join() {
    #[cfg(windows)]
    win_runtime::stop_and_join();
}

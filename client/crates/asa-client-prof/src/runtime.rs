// runtime.rs — Read-only live frame/VRAM/.pdata telemetry worker for ArkAscended.exe (UE 5.8.3 BuildID 26821536).
// Starts lazily outside DllMain loader lock on first VERSION.dll proxy call. Zero code patching in ArkAscended.exe.

#[cfg(windows)]
mod win_runtime {
    use std::ffi::c_void;
    use std::fs::{OpenOptions, create_dir_all};
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use crate::hooks::{read_telemetry_snapshot, refresh_readonly_cvar_snapshot};
    use crate::metrics::{FrameSample, FrameWindow, json_escape};
    use crate::sampler::{AlignedContext, RvaFrame, RvaHistogram};
    use crate::virtual_ucas::{hooked_slot_count, read_stats_snapshot as read_vucas_stats};
    use crate::vram::query_vram_snapshot;
    use crate::win_entry::asa_client_prof_is_active;

    // Verified ArkAscended.exe (BuildID 26821536, ARK 98.15, UE 5.8.3) engine globals (read-only):
    const RVA_GFRAME_COUNTER: usize = 0x0DEA_9110; // u64
    const RVA_GSECONDS_PER_CYCLE: usize = 0x0DE7_AE10; // f64
    const RVA_GGAME_THREAD_TIME: usize = 0x0DEF_CCC0; // u32 (cycles)
    const RVA_GRHI_THREAD_TIME: usize = 0x0DEF_CCC4; // u32 (cycles)
    const RVA_GRENDER_THREAD_TIME: usize = 0x0DEF_CCC8; // u32 (cycles)
    const RVA_GGPU_FRAME_TIME: usize = 0x0DEF_FBF0; // u32 (cycles)
    const RVA_GNUM_DRAW_CALLS: usize = 0x0DEB_E058; // u32
    const RVA_GNUM_PRIMS_DRAWN: usize = 0x0DEB_E068; // u32

    const CONTEXT_CONTROL: u32 = 0x0010_0001;
    const CONTEXT_INTEGER: u32 = 0x0010_0002;
    const CONTEXT_FULL_X64: u32 = CONTEXT_CONTROL | CONTEXT_INTEGER;
    const THREAD_SUSPEND_RESUME: u32 = 0x0002;
    const THREAD_GET_CONTEXT: u32 = 0x0008;
    const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x0800;
    const UNW_FLAG_NHANDLER: u32 = 0;

    static STARTED: AtomicBool = AtomicBool::new(false);
    static MAIN_TID: AtomicU32 = AtomicU32::new(0);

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
        fn GetCurrentThreadId() -> u32;
        fn OpenThread(dw_desired_access: u32, b_inherit_handle: i32, dw_thread_id: u32) -> *mut c_void;
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn SuspendThread(h_thread: *mut c_void) -> u32;
        fn ResumeThread(h_thread: *mut c_void) -> u32;
        fn GetThreadContext(h_thread: *mut c_void, lp_context: *mut AlignedContext) -> i32;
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
        let _ = std::thread::Builder::new()
            .name("asa-client-prof".into())
            .spawn(worker_main);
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
    unsafe fn sample_thread_stack_noalloc(
        h_thread: *mut c_void,
        exe_base: usize,
        out: &mut [RvaFrame; 24],
    ) -> usize {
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

    fn worker_main() {
        let out_path = resolve_output_path();
        let run_id = std::env::var("ASA_PROF_RUN").unwrap_or_else(|_| "live".into());
        let exe_base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        if exe_base == 0 {
            return;
        }

        if let Some(parent) = out_path.parent() {
            let _ = create_dir_all(parent);
        }
        let mut log_file = match OpenOptions::new().create(true).write(true).truncate(true).open(&out_path) {
            Ok(f) => f,
            Err(_) => return,
        };

        let init_snap = read_telemetry_snapshot();
        let init_vucas = read_vucas_stats();
        let _ = writeln!(
            log_file,
            "{{\"event\":\"prof_init\",\"run\":\"{}\",\"exe_base\":\"0x{:x}\",\"main_tid\":{},\"hooks_installed\":{},\"dlss_lock\":{},\"vucas_active\":{},\"vucas_hooks\":{}}}",
            json_escape(&run_id),
            exe_base,
            MAIN_TID.load(Ordering::Acquire),
            init_snap.hooks_installed,
            init_snap.dlss_lock_active,
            init_vucas.active,
            hooked_slot_count()
        );
        let _ = log_file.flush();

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

        let mut window = FrameWindow::with_capacity(2048);
        let mut hist = RvaHistogram::default();
        let mut last_fc: u64 = unsafe { *((exe_base + RVA_GFRAME_COUNTER) as *const u64) };
        let mut last_frame_t = Instant::now();
        let mut window_start = Instant::now();
        let mut last_sample_t = Instant::now();
        let mut rhi_sum_ms = 0.0f64;
        let mut draws_sum = 0u64;
        let mut prims_sum = 0u64;
        let mut win_idx = 0u64;
        let boot_t = Instant::now();

        let mut stack_buf = [const { RvaFrame { module_base: 0, rva: 0 } }; 24];

        while asa_client_prof_is_active() {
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

            // Sample GameThread .pdata stack at ~40 Hz (25 ms) — negligible overhead, high statistical resolution.
            if !h_main.is_null() && now.duration_since(last_sample_t) >= Duration::from_millis(25) {
                last_sample_t = now;
                let n = unsafe { sample_thread_stack_noalloc(h_main, exe_base, &mut stack_buf) };
                if n > 0 {
                    hist.record_stack(&stack_buf[..n]);
                }
            }

            // Emit 5-second telemetry window (FPS, p50/p95/p99, 1% low, GT/RT/RHI/GPU ms, DXGI VRAM, top .pdata RVAs).
            if now.duration_since(window_start) >= Duration::from_secs(5) {
                win_idx += 1;
                let elapsed_s = boot_t.elapsed().as_secs_f64();
                let vram = query_vram_snapshot().ok();
                let (v_local, v_budget, v_spill) = vram
                    .as_ref()
                    .map(|v| (v.local_usage_mb, v.local_budget_mb, v.nonlocal_usage_mb))
                    .unwrap_or((0.0, 0.0, 0.0));

                if let Some(s) = window.summarize() {
                    let nf = s.frames.max(1) as f64;
                    let rhi_mean = rhi_sum_ms / nf;
                    let avg_draws = draws_sum / s.frames.max(1) as u64;
                    let avg_prims = prims_sum / s.frames.max(1) as u64;
                    let top = hist.top_inclusive(10);
                    let top_json: Vec<String> = top
                        .iter()
                        .map(|(f, cnt, pct)| {
                            format!("{{\"rva\":\"0x{:08x}\",\"n\":{},\"pct\":{:.1}}}", f.rva, cnt, pct)
                        })
                        .collect();
                    let leaf = hist.top_leaf(8);
                    let leaf_json: Vec<String> = leaf
                        .iter()
                        .map(|(f, cnt, pct)| {
                            format!("{{\"rva\":\"0x{:08x}\",\"n\":{},\"pct\":{:.1}}}", f.rva, cnt, pct)
                        })
                        .collect();

                    let mut hsnap = read_telemetry_snapshot();
                    if hsnap.hooks_installed == 0 {
                        refresh_readonly_cvar_snapshot();
                        hsnap = read_telemetry_snapshot();
                    }
                    let vsnap = read_vucas_stats();
                    let _ = writeln!(
                        log_file,
                        "{{\"event\":\"window\",\"win\":{},\"t_sec\":{:.1},\"run\":\"{}\",\"frames\":{},\"frame_counter\":{},\"mean_fps\":{:.2},\"mean_ms\":{:.3},\"p50_ms\":{:.3},\"p95_ms\":{:.3},\"p99_ms\":{:.3},\"low_1pct_fps\":{:.2},\"low_0_1pct_fps\":{:.2},\"max_ms\":{:.3},\"gt_ms\":{:.3},\"rt_ms\":{:.3},\"rhi_ms\":{:.3},\"gpu_ms\":{:.3},\"draws\":{},\"prims\":{},\"hitches_25ms\":{},\"hitches_50ms\":{},\"hitches_100ms\":{},\"limiter\":\"{}\",\"vram_local_mb\":{:.1},\"vram_budget_mb\":{:.1},\"vram_spill_mb\":{:.1},\"samples\":{},\"vucas_reads\":{},\"vucas_bytes\":{},\"vucas_p50_us\":{},\"vucas_p95_us\":{},\"vucas_errors\":{},\"hooks\":{{\"installed\":{},\"dlss_lock\":{},\"apply_calls\":{},\"res_overrides\":{},\"dlss_blocks\":{},\"cvar_enforces\":{}}},\"cvars\":{{\"screen_pct\":{:.2},\"dlss_en\":{},\"dlss_sup\":{},\"fsr_en\":{},\"fsr_fi\":{},\"aa_method\":{},\"hzb\":{},\"cloud_ess\":{},\"cloud_async\":{},\"lumen_refl_async\":{},\"lumen_cull_ug\":{},\"anim_budget\":{},\"mesh_pool_mb\":{}}},\"top_rvas\":[{}],\"top_leaf\":[{}]}}",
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
                        s.gt_mean_ms,
                        s.rt_mean_ms,
                        rhi_mean,
                        s.gpu_mean_ms,
                        avg_draws,
                        avg_prims,
                        s.hitches_25ms,
                        s.hitches_50ms,
                        s.hitches_100ms,
                        s.limiter,
                        v_local,
                        v_budget,
                        v_spill,
                        hist.total_samples,
                        vsnap.reads,
                        vsnap.bytes,
                        vsnap.p50_us,
                        vsnap.p95_us,
                        vsnap.errors,
                        hsnap.hooks_installed,
                        hsnap.dlss_lock_active,
                        hsnap.apply_settings_calls,
                        hsnap.res_scale_overrides,
                        hsnap.dlss_disable_blocked,
                        hsnap.cvar_enforcements,
                        hsnap.live_screen_pct,
                        hsnap.live_dlss_enable,
                        hsnap.live_dlss_supported,
                        hsnap.live_fsr_enable,
                        hsnap.live_fsr_fi_enable,
                        hsnap.live_aa_method,
                        hsnap.live_hzb_occlusion,
                        hsnap.live_cloud_ess,
                        hsnap.live_cloud_async,
                        hsnap.live_lumen_refl_async,
                        hsnap.live_lumen_cull_ug,
                        hsnap.live_anim_budget,
                        hsnap.live_mesh_pool_mb,
                        top_json.join(","),
                        leaf_json.join(","),
                    );
                    let _ = log_file.flush();
                } else {
                    let vsnap = read_vucas_stats();
                    let _ = writeln!(
                        log_file,
                        "{{\"event\":\"heartbeat\",\"win\":{},\"t_sec\":{:.1},\"run\":\"{}\",\"frame_counter\":{},\"vram_local_mb\":{:.1},\"vram_budget_mb\":{:.1},\"vram_spill_mb\":{:.1},\"vucas_reads\":{},\"vucas_bytes\":{},\"vucas_p50_us\":{},\"vucas_p95_us\":{},\"vucas_errors\":{}}}",
                        win_idx,
                        elapsed_s,
                        json_escape(&run_id),
                        fc,
                        v_local,
                        v_budget,
                        v_spill,
                        vsnap.reads,
                        vsnap.bytes,
                        vsnap.p50_us,
                        vsnap.p95_us,
                        vsnap.errors,
                    );
                    let _ = log_file.flush();
                }

                window.clear();
                hist = RvaHistogram::default();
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

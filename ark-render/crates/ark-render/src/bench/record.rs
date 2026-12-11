//! Per-recording CPU, memory, tick-histogram, and stack-sampler measurement writer.
use super::*;

pub(super) fn start_sampler() -> Option<(Sampler, Vec<&'static str>)> {
    if crate::has_switch("-arknosample") {
        return None;
    }
    let s = crate::symbols()?;
    let base = crate::exe_base();
    let size = unsafe { crate::ue::pe_image_size(base) } as u64;
    let mut ids = vec![unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }];
    let mut names = vec!["game thread"];
    if let Some(r) = s.rva("?GRenderThreadId@@3IA") {
        let id = unsafe { *((base + r as usize) as *const u32) };
        if id != 0 && id != ids[0] {
            ids.push(id);
            names.push("render thread");
        }
    }
    let sampler = Sampler::start(&ids, base as u64, base as u64 + size, 1)?;
    say(&format!("sampling {}", names.join(" and ")));
    Some((sampler, names))
}

pub(super) fn hot_functions(names: &[&str], counts: &[Counts]) -> String {
    let mut out = String::new();
    for (name, c) in names.iter().zip(counts) {
        let share = |n: u64| n as f64 * 100.0 / c.samples.max(1) as f64;
        for (kind, map) in [("time inside, including what it calls", &c.inclusive), ("time in the function itself (or in OS/driver calls it makes)", &c.exclusive)] {
            let mut rows: Vec<(u32, u64)> = map.iter().map(|(k, v)| (*k, *v)).collect();
            rows.sort_by(|a, b| b.1.cmp(&a.1));
            out += &format!("\n{name}, {} samples, {kind}:\n", c.samples);
            for (rva, n) in rows.into_iter().take(30) {
                out += &format!("{:5.1}%  {}\n", share(n), function_name(rva));
            }
        }
        out += &format!("\n{name}, where the time goes (each function's share, then what it calls directly):\n");
        call_tree(&mut out, c, &share);
    }
    out
}

/// The call tree from the thread's root down, each function's children sorted by time,
/// cut where a branch falls under 1% of the thread. A function seen higher up is not
/// expanded again.
pub(super) fn call_tree(out: &mut String, c: &Counts, share: &dyn Fn(u64) -> f64) {
    let min = c.samples / 100;
    let mut children: std::collections::HashMap<u32, Vec<(u32, u64)>> = Default::default();
    let mut called = std::collections::HashSet::new();
    for (&(caller, callee), &n) in &c.calls {
        if n > min {
            children.entry(caller).or_default().push((callee, n));
        }
        called.insert(callee);
    }
    for v in children.values_mut() {
        v.sort_by(|a, b| b.1.cmp(&a.1));
    }
    let mut roots: Vec<(u32, u64)> = c.inclusive.iter().filter(|(f, n)| !called.contains(f) && **n > min).map(|(f, n)| (*f, *n)).collect();
    roots.sort_by(|a, b| b.1.cmp(&a.1));
    let mut expanded = std::collections::HashSet::new();
    let mut stack: Vec<(u32, u64, usize)> = roots.into_iter().rev().map(|(f, n)| (f, n, 0)).collect();
    while let Some((f, n, depth)) = stack.pop() {
        // Pass-through frames (one child holding nearly all the time) add depth but no
        // information; show them on one line.
        let mut line = function_name(f);
        let mut f = f;
        while let Some(&[(only, _)]) = children.get(&f).map(|v| v.as_slice()).filter(|v| v.len() == 1 && v[0].1 * 100 >= n * 98) {
            if expanded.contains(&only) || !expanded.insert(f) {
                break;
            }
            line += &format!(" > {}", function_name(only));
            f = only;
        }
        *out += &format!("{:5.1}%  {}{line}\n", share(n), "  ".repeat(depth));
        if !expanded.insert(f) {
            continue;
        }
        if depth >= 40 {
            continue;
        }
        if let Some(kids) = children.get(&f) {
            for &(k, m) in kids.iter().rev() {
                stack.push((k, m, depth + 1));
            }
        }
    }
}

/// User + kernel CPU time of the whole process, in 100 ns units.
pub(super) fn process_cpu() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut a, mut b, mut k, mut u) = (z, z, z, z);
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) };
    let v = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    v(k) + v(u)
}

/// CPU time one thread has used, in 100 ns units (0 if it can't be opened).
pub(super) fn thread_cpu(id: u32) -> u64 {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    if id == 0 {
        return 0;
    }
    let h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id) };
    if h.is_null() {
        return 0;
    }
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut a, mut b, mut k, mut u) = (z, z, z, z);
    unsafe {
        GetThreadTimes(h, &mut a, &mut b, &mut k, &mut u);
        CloseHandle(h);
    }
    let v = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    v(k) + v(u)
}

/// Exact CPU clock cycles executed by one thread (QueryThreadCycleTime).
/// Pauses whenever Windows preempts the thread and is unaffected by GPU load or CPU sharing.
pub(super) fn thread_cycles(id: u32) -> u64 {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryThreadCycleTime(thread_handle: HANDLE, cycle_time: *mut u64) -> i32;
    }
    if id == 0 {
        return 0;
    }
    let h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id) };
    if h.is_null() {
        return 0;
    }
    let mut cycles = 0u64;
    unsafe {
        QueryThreadCycleTime(h, &mut cycles);
        CloseHandle(h);
    }
    cycles
}

/// The game thread (the one running the script) and the render thread.
pub(super) fn thread_ids() -> [u32; 2] {
    let render = crate::symbols()
        .and_then(|s| s.rva("?GRenderThreadId@@3IA"))
        .map_or(0, |r| unsafe { *((crate::exe_base() + r as usize) as *const u32) });
    [unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, render]
}

/// Working set and private (committed) memory of the process, in MB.
pub(super) fn process_memory() -> (f64, f64) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut m: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    m.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb) };
    (m.WorkingSetSize as f64 / 1048576.0, m.PagefileUsage as f64 / 1048576.0)
}

/// Process dedicated VRAM usage, adapter local budget, and non-local shared spill in MB via
/// `IDXGIAdapter3::QueryVideoMemoryInfo` (`None` on headless / non-DXGI environments).
pub(super) fn process_vram_mb() -> Option<(f64, f64, f64)> {
    use core::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    #[repr(C)]
    struct Guid {
        d1: u32,
        d2: u16,
        d3: u16,
        d4: [u8; 8],
    }
    #[repr(C)]
    struct DxgiAdapterDesc1 {
        description: [u16; 128],
        vendor_id: u32,
        device_id: u32,
        sub_sys_id: u32,
        revision: u32,
        dedicated_video_memory: usize,
        dedicated_system_memory: usize,
        shared_system_memory: usize,
        adapter_luid: [u32; 2],
        flags: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct DxgiQueryVideoMemoryInfo {
        budget: u64,
        current_usage: u64,
        available_for_reservation: u64,
        current_reservation: u64,
    }

    const IID_DXGI_FACTORY1: Guid = Guid {
        d1: 0x770a_ae78,
        d2: 0xf26f,
        d3: 0x4dba,
        d4: [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
    };
    const IID_DXGI_ADAPTER3: Guid = Guid {
        d1: 0x6459_67a4,
        d2: 0x1392,
        d3: 0x4310,
        d4: [0xa7, 0x98, 0x80, 0x53, 0xce, 0x3e, 0x93, 0xfd],
    };
    const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;

    type CreateFactory1Fn = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32;
    type EnumAdapters1Fn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    type GetDesc1Fn = unsafe extern "system" fn(*mut c_void, *mut DxgiAdapterDesc1) -> i32;
    type QueryInterfaceFn = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
    type QueryVideoMemoryInfoFn = unsafe extern "system" fn(*mut c_void, u32, u32, *mut DxgiQueryVideoMemoryInfo) -> i32;
    type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;

    let dll_name = crate::ue::wide("dxgi.dll");
    let hmod = unsafe { GetModuleHandleW(dll_name.as_ptr()) };
    if hmod.is_null() {
        return None;
    }
    let p = unsafe { GetProcAddress(hmod, b"CreateDXGIFactory1\0".as_ptr()) }?;
    let create_factory: CreateFactory1Fn = unsafe { std::mem::transmute(p) };
    let mut factory: *mut c_void = std::ptr::null_mut();
    if unsafe { create_factory(&IID_DXGI_FACTORY1, &mut factory) } < 0 || factory.is_null() {
        return None;
    }

    let vt = unsafe { *(factory as *const *const usize) };
    let enum_adapters1: EnumAdapters1Fn = unsafe { std::mem::transmute(*vt.add(12)) };
    let factory_release: ReleaseFn = unsafe { std::mem::transmute(*vt.add(2)) };

    let mut best: Option<(u64, f64, f64, f64)> = None;
    for idx in 0..8u32 {
        let mut adapter: *mut c_void = std::ptr::null_mut();
        if unsafe { enum_adapters1(factory, idx, &mut adapter) } < 0 || adapter.is_null() {
            break;
        }
        let avt = unsafe { *(adapter as *const *const usize) };
        let qi: QueryInterfaceFn = unsafe { std::mem::transmute(*avt.add(0)) };
        let adapter_release: ReleaseFn = unsafe { std::mem::transmute(*avt.add(2)) };
        let get_desc1: GetDesc1Fn = unsafe { std::mem::transmute(*avt.add(10)) };
        let mut desc: DxgiAdapterDesc1 = unsafe { std::mem::zeroed() };
        if unsafe { get_desc1(adapter, &mut desc) } >= 0 && (desc.flags & DXGI_ADAPTER_FLAG_SOFTWARE) == 0 {
            let mut adapter3: *mut c_void = std::ptr::null_mut();
            if unsafe { qi(adapter, &IID_DXGI_ADAPTER3, &mut adapter3) } >= 0 && !adapter3.is_null() {
                let a3vt = unsafe { *(adapter3 as *const *const usize) };
                let query_vram: QueryVideoMemoryInfoFn = unsafe { std::mem::transmute(*a3vt.add(14)) };
                let a3_release: ReleaseFn = unsafe { std::mem::transmute(*a3vt.add(2)) };
                let mut local = DxgiQueryVideoMemoryInfo::default();
                let mut nonlocal = DxgiQueryVideoMemoryInfo::default();
                let ok_local = unsafe { query_vram(adapter3, 0, 0, &mut local) } >= 0;
                let ok_nonlocal = unsafe { query_vram(adapter3, 0, 1, &mut nonlocal) } >= 0;
                unsafe { a3_release(adapter3) };
                if ok_local {
                    let ded_bytes = desc.dedicated_video_memory as u64;
                    let vram_mb = local.current_usage as f64 / 1048576.0;
                    let budget_mb = local.budget as f64 / 1048576.0;
                    let spill_mb = if ok_nonlocal { nonlocal.current_usage as f64 / 1048576.0 } else { 0.0 };
                    if best.is_none_or(|b| ded_bytes > b.0) {
                        best = Some((ded_bytes, vram_mb, budget_mb, spill_mb));
                    }
                }
            }
        }
        unsafe { adapter_release(adapter) };
    }
    unsafe { factory_release(factory) };
    best.map(|(_, v, b, s)| (v, b, s))
}

pub(super) fn begin(r: &Run, name: &str) -> Recording {
    TICK_US.lock().unwrap().clear();
    let _ = crate::cpufix::report();
    RECORDING.store(1, Relaxed);
    Recording {
        name: name.to_string(),
        renderer: crate::hooks::snapshot(),
        samples: r.sampler.as_ref().map(|(s, _)| s.counts()).unwrap_or_default(),
        started: Instant::now(),
        cpu_100ns: process_cpu(),
        thread_cpu: thread_ids().map(thread_cpu),
        thread_cycles: thread_ids().map(thread_cycles),
    }
}

pub(super) fn end(e: &Engine, r: &Run, rec: Recording) {
    RECORDING.store(0, Relaxed);
    let secs = rec.started.elapsed().as_secs_f64();
    let cores = (process_cpu() - rec.cpu_100ns) as f64 / 1e7 / secs.max(1e-3);
    let (ws, private) = process_memory();
    let vram = if crate::headless::requested() || e.exe == Exe::Server { None } else { process_vram_mb() };
    let mut ticks = std::mem::take(&mut *TICK_US.lock().unwrap());
    ticks.sort_unstable();
    let pct = |p: f64| ticks.get(((ticks.len() as f64 * p) as usize).min(ticks.len().saturating_sub(1))).copied().unwrap_or(0) as f64 / 1000.0;
    let mean = ticks.iter().map(|&t| t as f64).sum::<f64>() / ticks.len().max(1) as f64 / 1000.0;
    let exe = if e.exe == Exe::Server { "server" } else { "client" };
    let now_cpu = thread_ids().map(thread_cpu);
    let now_cycles = thread_ids().map(thread_cycles);
    let n_ticks = ticks.len().max(1) as f64;
    let per_tick_ms: [f64; 2] =
        std::array::from_fn(|i| now_cpu[i].saturating_sub(rec.thread_cpu[i]) as f64 / 1e4 / n_ticks);
    let per_tick_mcycles: [f64; 2] =
        std::array::from_fn(|i| now_cycles[i].saturating_sub(rec.thread_cycles[i]) as f64 / 1e6 / n_ticks);
    let mut text = format!(
        "== {} ({exe})\n{} engine ticks over {secs:.0} s: {:.1} ticks per second\n\
         work per tick: mean {mean:.2} ms, median {:.2} ms, 95th {:.2} ms, 99th {:.2} ms, max {:.1} ms\n\
         thread cycles/tick (GPU & preemption immune): game {:.2} Mcyc, render {:.2} Mcyc\n\
         process: {cores:.2} CPU cores on average, working set {ws:.0} MB, private {private:.0} MB\n",
        rec.name,
        ticks.len(),
        ticks.len() as f64 / secs.max(1e-3),
        pct(0.5),
        pct(0.95),
        pct(0.99),
        pct(1.0),
        per_tick_mcycles[0],
        per_tick_mcycles[1],
    );
    let mut fields: Vec<(&str, String)> = vec![
        ("exe", exe.into()),
        ("tick_hz", format!("{:.1}", ticks.len() as f64 / secs.max(1e-3))),
        ("tick_ms_mean", format!("{mean:.2}")),
        ("tick_ms_p50", format!("{:.2}", pct(0.5))),
        ("tick_ms_p99", format!("{:.2}", pct(0.99))),
        ("tick_ms_max", format!("{:.1}", pct(1.0))),
        ("cpu_cores", format!("{cores:.2}")),
        ("ram_mb", format!("{ws:.0}")),
        ("private_mb", format!("{private:.0}")),
        // CPU each thread spent per engine tick: what sets the frame rate when the GPU
        // keeps up, and the only frame cost a `-arkheadless` run can measure.
        ("gt_cpu_ms", format!("{:.2}", per_tick_ms[0])),
        ("rt_cpu_ms", format!("{:.2}", per_tick_ms[1])),
        ("gt_mcycles", format!("{:.2}", per_tick_mcycles[0])),
        ("rt_mcycles", format!("{:.2}", per_tick_mcycles[1])),
        ("cpu_fps", format!("{:.0}", 1000.0 / per_tick_ms[0].max(per_tick_ms[1]).max(1e-3))),
        ("headless", crate::headless::requested().to_string()),
        // `false` on a client that joined a server: it ran none of the server's game.
        ("hosting", (e.exe == Exe::Server || hosting()).to_string()),
        // Seconds from launch to the main menu, into the game world, and into a body.
        ("to_menu_s", r.reached[0].map_or("-".into(), |t| format!("{t:.1}"))),
        ("to_world_s", r.reached[1].map_or("-".into(), |t| format!("{t:.1}"))),
        ("to_body_s", r.reached[2].map_or("-".into(), |t| format!("{t:.1}"))),
        ("viewers", VIEWERS.lock().unwrap().len().to_string()),
        ("creatures", creature_locations(e).len().to_string()),
    ];
    if let Some((vram_mb, vram_budget_mb, vram_spill_mb)) = vram {
        text += &format!(
            "vram: {vram_mb:.0} MB dedicated (budget {vram_budget_mb:.0} MB, non-local spill {vram_spill_mb:.0} MB)\n"
        );
        fields.push(("vram_mb", format!("{vram_mb:.0}")));
        fields.push(("vram_budget_mb", format!("{vram_budget_mb:.0}")));
        fields.push(("vram_spill_mb", format!("{vram_spill_mb:.0}")));
    }
    let now = crate::hooks::snapshot();
    if crate::hooks::frames_between(&rec.renderer, &now) > 0 {
        let (t, f) = crate::hooks::report(&rec.renderer, &now);
        text += "\n";
        text += &t;
        fields.extend(f);
    }
    let fixes = crate::cpufix::report();
    let chunks = crate::chunkmerge::stats_summary();
    let vis = crate::visfix::stats_summary();
    let oracle = crate::vis_oracle::stats_summary();
    if !fixes.is_empty() || !chunks.is_empty() || !vis.is_empty() || !oracle.is_empty() {
        text += "\nour game-thread replacements during the recording:\n";
        text += &fixes;
        text += &chunks;
        if !vis.is_empty() {
            text += &vis;
            text += "\n";
        }
        if !oracle.is_empty() {
            text += &oracle;
            text += "\n";
        }
    }
    if let Some((s, names)) = &r.sampler {
        let none = Counts::default();
        let diff: Vec<Counts> = s.counts().iter().zip(rec.samples.iter().chain(std::iter::repeat(&none))).map(|(n, s)| n.since(s)).collect();
        text += &hot_functions(names, &diff);
    }
    let kv: Vec<String> = fields.iter().map(|(k, v)| format!("{k}={v}")).collect();
    text += &format!("\nresult name={} {}\n\n", rec.name.replace(' ', "_"), kv.join(" "));
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::exe_dir().join("ark-bench-results.txt")) {
        let _ = f.write_all(text.as_bytes());
    }
    say(&format!("recorded {}", rec.name));
}


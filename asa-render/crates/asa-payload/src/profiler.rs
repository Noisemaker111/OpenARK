// profiler.rs — High-resolution (1ms) lock-free .pdata stack sampler & stall burst detector for ASA GameThread.

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::win32::{
    CloseHandle, CreateToolhelp32Snapshot, CreateWaitableTimerExW, GetCurrentProcessId,
    GetModuleHandleA, GetProcAddress, GetThreadContext, LocalFree, OpenThread,
    QueryThreadCycleTime, ResumeThread, RtlVirtualUnwind, SetWaitableTimer, SuspendThread,
    Thread32First, Thread32Next, VirtualQuery, WaitForSingleObject, CONTEXT, CONTEXT_FULL,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, HANDLE, INVALID_HANDLE_VALUE, MEMORY_BASIC_INFORMATION,
    MEM_COMMIT, PVOID, PWSTR, RUNTIME_FUNCTION, TH32CS_SNAPTHREAD, THREADENTRY32,
    THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME, TIMER_ALL_ACCESS,
    UNW_FLAG_NHANDLER,
};

const MAX_FRAMES: usize = 28;

static STOP_FLAG: AtomicBool = AtomicBool::new(false);
static SAMPLER_THREAD: std::sync::Mutex<Option<std::thread::JoinHandle<()>>> =
    std::sync::Mutex::new(None);

pub struct ProfilerConfig {
    pub exe_base: usize,
    pub exe_size: u32,
    pub main_tid: u32,
    pub out_path: PathBuf,
    pub phase_file: Option<PathBuf>,
    pub period_ms: u32,
    pub stall_threshold_ms: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    BootEarly,
    BootPhase3,
    Steady,
    Done,
}

#[derive(Default)]
struct PhaseBucket {
    total_samples: u64,
    active_samples: u64,
    blocked_samples: u64,
    total_cycles: u64,
    leaf_counts: HashMap<u32, u64>,
    incl_counts: HashMap<u32, u64>,
    stack_counts: HashMap<Vec<u32>, u64>,
    blocked_leaf_counts: HashMap<u32, u64>,
    blocked_incl_counts: HashMap<u32, u64>,
    blocked_stack_counts: HashMap<Vec<u32>, u64>,
}

impl PhaseBucket {
    fn record(&mut self, active: bool, delta_cycles: u64, frames: &[u32]) {
        self.total_samples += 1;
        self.total_cycles += delta_cycles;
        if !active {
            if !frames.is_empty() {
                self.blocked_samples += 1;
                if let Some(&leaf) = frames.first() {
                    *self.blocked_leaf_counts.entry(leaf).or_insert(0) += 1;
                }
                let mut seen = [0u32; MAX_FRAMES];
                let mut seen_len = 0usize;
                for &rva in frames {
                    if !seen[..seen_len].contains(&rva) {
                        if seen_len < seen.len() {
                            seen[seen_len] = rva;
                            seen_len += 1;
                        }
                        *self.blocked_incl_counts.entry(rva).or_insert(0) += 1;
                    }
                }
                let key_len = frames.len().min(18);
                *self
                    .blocked_stack_counts
                    .entry(frames[..key_len].to_vec())
                    .or_insert(0) += 1;
            }
            return;
        }
        self.active_samples += 1;
        if let Some(&leaf) = frames.first() {
            *self.leaf_counts.entry(leaf).or_insert(0) += 1;
        }
        // Deduplicate recursion inside one sample for inclusive counts
        let mut seen = [0u32; MAX_FRAMES];
        let mut seen_len = 0usize;
        for &rva in frames {
            if !seen[..seen_len].contains(&rva) {
                if seen_len < seen.len() {
                    seen[seen_len] = rva;
                    seen_len += 1;
                }
                *self.incl_counts.entry(rva).or_insert(0) += 1;
            }
        }
        if !frames.is_empty() {
            let key_len = frames.len().min(22);
            *self
                .stack_counts
                .entry(frames[..key_len].to_vec())
                .or_insert(0) += 1;
        }
    }
}

struct TimelineSec {
    sec: u64,
    phase: &'static str,
    total: u64,
    active: u64,
    blocked: u64,
    top_active_leaf: Vec<(u32, u64)>,
    top_active_incl: Vec<(u32, u64)>,
    top_blocked_incl: Vec<(u32, u64)>,
}

struct StallEvent {
    t_ms: u64,
    duration_ms: u64,
    active_samples: u64,
    total_cycles: u64,
    top_leaf: Vec<(u32, u64)>,
    top_incl: Vec<(u32, u64)>,
    top_stacks: Vec<(Vec<u32>, u64)>,
}

struct ActiveBurst {
    start_ms: u64,
    last_active_ms: u64,
    idle_gap_samples: u32,
    bucket: PhaseBucket,
}

struct PdataView {
    exe_base: u64,
    text_start: u64,
    text_end: u64,
    entries: &'static [RUNTIME_FUNCTION],
}

impl PdataView {
    fn from_exe(exe_base: usize, exe_size: u32) -> Self {
        let mut entries: &'static [RUNTIME_FUNCTION] = &[];
        let mut text_start = exe_base as u64 + 0x1000;
        let mut text_end = exe_base as u64 + exe_size as u64;
        if exe_base != 0 {
            unsafe {
                let pe_off = *((exe_base + 0x3c) as *const u32) as usize;
                let coff = exe_base + pe_off + 4;
                let num_sec = *((coff + 2) as *const u16) as usize;
                let opt_sz = *((coff + 16) as *const u16) as usize;
                let opt = coff + 20;
                if *(opt as *const u16) == 0x20B {
                    let pdata_rva = *((opt + 136) as *const u32) as usize;
                    let pdata_sz = *((opt + 140) as *const u32) as usize;
                    if pdata_rva != 0 && pdata_sz >= 12 {
                        entries = std::slice::from_raw_parts(
                            (exe_base + pdata_rva) as *const RUNTIME_FUNCTION,
                            pdata_sz / 12,
                        );
                    }
                    let sec_base = opt + opt_sz;
                    for i in 0..num_sec {
                        let s = sec_base + i * 40;
                        let name = std::slice::from_raw_parts(s as *const u8, 8);
                        if name.starts_with(b".text\0") {
                            let vsize = *((s + 8) as *const u32) as u64;
                            let vaddr = *((s + 12) as *const u32) as u64;
                            text_start = exe_base as u64 + vaddr;
                            text_end = text_start + vsize;
                            break;
                        }
                    }
                }
            }
        }
        Self {
            exe_base: exe_base as u64,
            text_start,
            text_end,
            entries,
        }
    }

    #[inline]
    fn find_fn(&self, rva: u32) -> Option<&'static RUNTIME_FUNCTION> {
        let idx = self.entries.partition_point(|f| f.BeginAddress <= rva);
        if idx == 0 {
            return None;
        }
        let f = &self.entries[idx - 1];
        if rva < f.EndAddress {
            Some(f)
        } else {
            None
        }
    }

    #[inline]
    fn addr_to_fn_rva(&self, addr: u64) -> Option<u32> {
        if addr < self.text_start || addr >= self.text_end {
            return None;
        }
        let rva = (addr - self.exe_base) as u32;
        Some(self.find_fn(rva).map(|f| f.BeginAddress).unwrap_or(rva))
    }

    /// Check if `ret_addr` (inside `.text`) is immediately preceded by an x64 CALL instruction.
    #[inline]
    fn looks_like_call_return(&self, ret_addr: u64) -> bool {
        if ret_addr < self.text_start + 6 || ret_addr >= self.text_end {
            return false;
        }
        let p = ret_addr as *const u8;
        unsafe {
            // E8 rel32 (5 bytes)
            if *p.sub(5) == 0xE8 {
                return true;
            }
            // FF 15 disp32 (6 bytes) — indirect RIP-relative call
            if *p.sub(6) == 0xFF && *p.sub(5) == 0x15 {
                return true;
            }
            // FF /2 reg/mem (2..7 bytes)
            for off in 2..=7 {
                if *p.sub(off) == 0xFF && ((*p.sub(off - 1) >> 3) & 7) == 2 {
                    return true;
                }
            }
        }
        false
    }
}

/// Capture up to `MAX_FRAMES` `.pdata` function begin RVAs from a suspended thread WITHOUT
/// allocating memory or acquiring any Windows loader/inverted-function-table locks.
unsafe fn capture_stack_no_alloc(
    h_thread: HANDLE,
    pdata: &PdataView,
    out_frames: &mut [u32; MAX_FRAMES],
) -> (usize, bool, u64) {
    let mut ctx: CONTEXT = unsafe { zeroed() };
    ctx.ContextFlags = CONTEXT_FULL;
    if unsafe { GetThreadContext(h_thread, &mut ctx) } == 0 {
        return (0, false, 0);
    }

    let mut count = 0usize;
    let leaf_in_exe = ctx.Rip >= pdata.text_start && ctx.Rip < pdata.text_end;
    let leaf_rip = ctx.Rip;

    // Query stack region bounds once via VirtualQuery? No: VirtualQuery is a syscall (zero user locks!)
    // and guarantees we never fault reading unmapped stack memory.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { zeroed() };
    let stack_end: u64 = if unsafe {
        VirtualQuery(
            ctx.Rsp as *const c_void,
            &mut mbi,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    } != 0
        && mbi.State == MEM_COMMIT
    {
        (mbi.BaseAddress as u64).saturating_add(mbi.RegionSize as u64)
    } else {
        ctx.Rsp.saturating_add(4096)
    };

    if leaf_in_exe {
        // Exact lock-free RtlVirtualUnwind using our own read-only .pdata slice!
        let mut cur_ctx = ctx;
        for _ in 0..MAX_FRAMES {
            let rip = cur_ctx.Rip;
            if rip < pdata.text_start || rip >= pdata.text_end {
                break;
            }
            let rva = (rip - pdata.exe_base) as u32;
            if let Some(rf) = pdata.find_fn(rva) {
                out_frames[count] = rf.BeginAddress;
                count += 1;
                let mut hdata = std::ptr::null_mut();
                let mut est: u64 = 0;
                unsafe {
                    RtlVirtualUnwind(
                        UNW_FLAG_NHANDLER,
                        pdata.exe_base,
                        rip,
                        rf as *const RUNTIME_FUNCTION,
                        &mut cur_ctx,
                        &mut hdata,
                        &mut est,
                        std::ptr::null_mut(),
                    );
                }
                if cur_ctx.Rip == 0 || cur_ctx.Rip == rip || cur_ctx.Rsp < ctx.Rsp || cur_ctx.Rsp >= stack_end {
                    break;
                }
            } else {
                out_frames[count] = rva;
                count += 1;
                if cur_ctx.Rsp + 8 > stack_end || (cur_ctx.Rsp & 7) != 0 {
                    break;
                }
                let next_rip = unsafe { *(cur_ctx.Rsp as *const u64) };
                cur_ctx.Rip = next_rip;
                cur_ctx.Rsp += 8;
            }
        }
    } else {
        // Thread is inside a DLL (e.g. ntdll, tbbmalloc, KERNELBASE, EOSSDK, steamclient64).
        // Scan committed stack up to 32 KB for verified ArkAscendedServer.exe CALL return addresses!
        let scan_end = stack_end.min(ctx.Rsp.saturating_add(32768));
        let mut sp = (ctx.Rsp + 7) & !7;
        while sp + 8 <= scan_end && count < MAX_FRAMES {
            let cand = unsafe { *(sp as *const u64) };
            if pdata.looks_like_call_return(cand) {
                if let Some(fn_rva) = pdata.addr_to_fn_rva(cand) {
                    if count == 0 || out_frames[count - 1] != fn_rva {
                        out_frames[count] = fn_rva;
                        count += 1;
                    }
                }
            }
            sp += 8;
        }
    }

    (count, leaf_in_exe, leaf_rip)
}

type FnGetThreadDescription = unsafe extern "system" fn(HANDLE, *mut PWSTR) -> i32;

fn find_gamethread_tid(fallback_tid: u32) -> u32 {
    let k32 = unsafe { GetModuleHandleA(b"kernel32.dll\0".as_ptr()) };
    if k32.is_null() {
        return fallback_tid;
    }
    let p = unsafe { GetProcAddress(k32, b"GetThreadDescription\0".as_ptr()) };
    if p.is_null() {
        return fallback_tid;
    }
    let get_desc: FnGetThreadDescription = unsafe { std::mem::transmute(p) };
    let pid = unsafe { GetCurrentProcessId() };
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return fallback_tid;
    }
    let mut found = fallback_tid;
    let mut te: THREADENTRY32 = unsafe { zeroed() };
    te.dwSize = size_of::<THREADENTRY32>() as u32;
    if unsafe { Thread32First(snap, &mut te) } != 0 {
        loop {
            if te.th32OwnerProcessID == pid {
                let ht = unsafe { OpenThread(THREAD_QUERY_INFORMATION, 0, te.th32ThreadID) };
                if !ht.is_null() {
                    let mut ptr: PWSTR = std::ptr::null_mut();
                    if unsafe { get_desc(ht, &mut ptr) } >= 0 && !ptr.is_null() {
                        let mut len = 0usize;
                        while unsafe { *ptr.add(len) } != 0 && len < 64 {
                            len += 1;
                        }
                        let s = String::from_utf16_lossy(unsafe {
                            std::slice::from_raw_parts(ptr, len)
                        });
                        unsafe { LocalFree(ptr as PVOID) };
                        if s == "GameThread" {
                            found = te.th32ThreadID;
                            unsafe { CloseHandle(ht) };
                            break;
                        }
                    }
                    unsafe { CloseHandle(ht) };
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

fn top_map(m: &HashMap<u32, u64>, n: usize) -> Vec<(u32, u64)> {
    let mut v: Vec<(u32, u64)> = m.iter().map(|(&k, &c)| (k, c)).collect();
    v.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(n);
    v
}

fn top_stacks(m: &HashMap<Vec<u32>, u64>, n: usize) -> Vec<(Vec<u32>, u64)> {
    let mut v: Vec<(Vec<u32>, u64)> = m.iter().map(|(k, &c)| (k.clone(), c)).collect();
    v.sort_unstable_by(|a, b| b.1.cmp(&a.1));
    v.truncate(n);
    v
}

fn fmt_bucket_json(name: &str, b: &PhaseBucket) -> String {
    let mut s = String::with_capacity(4096);
    s.push_str(&format!("  \"{name}\": {{\n"));
    s.push_str(&format!("    \"total_samples\": {},\n", b.total_samples));
    s.push_str(&format!("    \"active_samples\": {},\n", b.active_samples));
    s.push_str(&format!("    \"blocked_samples\": {},\n", b.blocked_samples));
    s.push_str(&format!("    \"total_cycles\": {},\n", b.total_cycles));

    s.push_str("    \"top_leaf\": [\n");
    let tl = top_map(&b.leaf_counts, 30);
    for (i, (rva, cnt)) in tl.iter().enumerate() {
        let c = if i + 1 < tl.len() { "," } else { "" };
        s.push_str(&format!("      {{\"rva\": \"0x{rva:08X}\", \"samples\": {cnt}}}{c}\n"));
    }
    s.push_str("    ],\n");

    s.push_str("    \"top_inclusive\": [\n");
    let ti = top_map(&b.incl_counts, 30);
    for (i, (rva, cnt)) in ti.iter().enumerate() {
        let c = if i + 1 < ti.len() { "," } else { "" };
        s.push_str(&format!("      {{\"rva\": \"0x{rva:08X}\", \"samples\": {cnt}}}{c}\n"));
    }
    s.push_str("    ],\n");

    s.push_str("    \"top_stacks\": [\n");
    let ts = top_stacks(&b.stack_counts, 20);
    for (i, (stk, cnt)) in ts.iter().enumerate() {
        let c = if i + 1 < ts.len() { "," } else { "" };
        let frames_str: Vec<String> = stk.iter().map(|r| format!("\"0x{r:08X}\"")).collect();
        s.push_str(&format!(
            "      {{\"samples\": {cnt}, \"frames\": [{}]}}{c}\n",
            frames_str.join(", ")
        ));
    }
    s.push_str("    ],\n");

    s.push_str("    \"top_blocked_inclusive\": [\n");
    let tbi = top_map(&b.blocked_incl_counts, 20);
    for (i, (rva, cnt)) in tbi.iter().enumerate() {
        let c = if i + 1 < tbi.len() { "," } else { "" };
        s.push_str(&format!("      {{\"rva\": \"0x{rva:08X}\", \"samples\": {cnt}}}{c}\n"));
    }
    s.push_str("    ],\n");

    s.push_str("    \"top_blocked_stacks\": [\n");
    let tbs = top_stacks(&b.blocked_stack_counts, 12);
    for (i, (stk, cnt)) in tbs.iter().enumerate() {
        let c = if i + 1 < tbs.len() { "," } else { "" };
        let frames_str: Vec<String> = stk.iter().map(|r| format!("\"0x{r:08X}\"")).collect();
        s.push_str(&format!(
            "      {{\"samples\": {cnt}, \"frames\": [{}]}}{c}\n",
            frames_str.join(", ")
        ));
    }
    s.push_str("    ]\n  }");
    s
}

fn flush_report(
    cfg: &ProfilerConfig,
    tid: u32,
    elapsed_ms: u64,
    early: &PhaseBucket,
    phase3: &PhaseBucket,
    steady: &PhaseBucket,
    stalls: &[StallEvent],
    timeline: &[TimelineSec],
    census: Option<&crate::uobject_census::CensusReport>,
) {
    let mut out = String::with_capacity(32768);
    out.push_str("{\n");
    out.push_str(&format!("  \"gamethread_tid\": {tid},\n"));
    out.push_str(&format!("  \"period_ms\": {},\n", cfg.period_ms));
    out.push_str(&format!("  \"stall_threshold_ms\": {},\n", cfg.stall_threshold_ms));
    out.push_str(&format!("  \"elapsed_ms\": {elapsed_ms},\n"));
    out.push_str(&format!("  \"stall_count\": {},\n", stalls.len()));
    if let Some(c) = census {
        out.push_str(&crate::uobject_census::format_census_json(c));
        out.push_str(",\n");
    }
    out.push_str(&fmt_bucket_json("boot_early", early));
    out.push_str(",\n");
    out.push_str(&fmt_bucket_json("boot_phase3", phase3));
    out.push_str(",\n");
    out.push_str(&fmt_bucket_json("steady", steady));
    out.push_str(",\n  \"boot_timeline\": [\n");
    for (i, tl) in timeline.iter().enumerate() {
        let c = if i + 1 < timeline.len() { "," } else { "" };
        let al: Vec<String> = tl
            .top_active_leaf
            .iter()
            .map(|(r, n)| format!("{{\"rva\":\"0x{r:08X}\",\"n\":{n}}}"))
            .collect();
        let ai: Vec<String> = tl
            .top_active_incl
            .iter()
            .map(|(r, n)| format!("{{\"rva\":\"0x{r:08X}\",\"n\":{n}}}"))
            .collect();
        let bi: Vec<String> = tl
            .top_blocked_incl
            .iter()
            .map(|(r, n)| format!("{{\"rva\":\"0x{r:08X}\",\"n\":{n}}}"))
            .collect();
        out.push_str(&format!(
            "    {{\"sec\": {}, \"phase\": \"{}\", \"total\": {}, \"active\": {}, \"blocked\": {}, \"active_leaf\": [{}], \"active_incl\": [{}], \"blocked_incl\": [{}]}}{c}\n",
            tl.sec,
            tl.phase,
            tl.total,
            tl.active,
            tl.blocked,
            al.join(","),
            ai.join(","),
            bi.join(",")
        ));
    }
    out.push_str("  ],\n  \"stalls\": [\n");
    for (i, st) in stalls.iter().enumerate() {
        let c = if i + 1 < stalls.len() { "," } else { "" };
        let tl: Vec<String> = st
            .top_leaf
            .iter()
            .take(8)
            .map(|(r, n)| format!("{{\"rva\":\"0x{r:08X}\",\"n\":{n}}}"))
            .collect();
        let ti: Vec<String> = st
            .top_incl
            .iter()
            .take(10)
            .map(|(r, n)| format!("{{\"rva\":\"0x{r:08X}\",\"n\":{n}}}"))
            .collect();
        let ts: Vec<String> = st
            .top_stacks
            .iter()
            .take(4)
            .map(|(stk, n)| {
                let fs: Vec<String> = stk.iter().map(|r| format!("\"0x{r:08X}\"")).collect();
                format!("{{\"n\":{n},\"frames\":[{}]}}", fs.join(","))
            })
            .collect();
        out.push_str(&format!(
            "    {{\"t_ms\": {}, \"duration_ms\": {}, \"active_samples\": {}, \"total_cycles\": {}, \"top_leaf\": [{}], \"top_inclusive\": [{}], \"top_stacks\": [{}]}}{c}\n",
            st.t_ms,
            st.duration_ms,
            st.active_samples,
            st.total_cycles,
            tl.join(","),
            ti.join(","),
            ts.join(",")
        ));
    }
    out.push_str("  ]\n}\n");

    let tmp = cfg.out_path.with_extension("json.tmp");
    if let Some(parent) = cfg.out_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::write(&tmp, out.as_bytes()).is_ok() {
        let _ = fs::rename(&tmp, &cfg.out_path);
    }
}

fn read_phase_override(path: &Option<PathBuf>) -> Option<Phase> {
    let p = path.as_ref()?;
    let txt = fs::read_to_string(p).ok()?;
    match txt.trim() {
        "early" => Some(Phase::BootEarly),
        "phase3" => Some(Phase::BootPhase3),
        "steady" => Some(Phase::Steady),
        "done" => Some(Phase::Done),
        _ => None,
    }
}

pub fn start_profiler(cfg: ProfilerConfig) {
    STOP_FLAG.store(false, Ordering::Release);
    if let Ok(handle) = std::thread::Builder::new()
        .name("AsaStackSampler".into())
        .spawn(move || run_sampler(cfg))
    {
        if let Ok(mut g) = SAMPLER_THREAD.lock() {
            *g = Some(handle);
        }
    }
}

pub fn stop_profiler() {
    STOP_FLAG.store(true, Ordering::Release);
    let handle = SAMPLER_THREAD.lock().ok().and_then(|mut g| g.take());
    if let Some(h) = handle {
        let _ = h.join();
    }
}

fn run_sampler(cfg: ProfilerConfig) {
    let pdata = PdataView::from_exe(cfg.exe_base, cfg.exe_size);
    let t0 = Instant::now();
    let mut target_tid = cfg.main_tid;
    let mut h_thread = unsafe {
        OpenThread(
            THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
            0,
            target_tid,
        )
    };
    if h_thread.is_null() {
        return;
    }

    // High-resolution waitable timer (1 ms accuracy without Sleep(1)'s 15.6 ms quantum).
    let timer = unsafe {
        CreateWaitableTimerExW(
            std::ptr::null_mut(),
            std::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        )
    };
    let period_ms = cfg.period_ms.max(1);
    let due_100ns: i64 = -((period_ms as i64) * 10_000);

    let mut early = PhaseBucket::default();
    let mut phase3 = PhaseBucket::default();
    let mut steady = PhaseBucket::default();
    let mut stalls: Vec<StallEvent> = Vec::new();
    let mut timeline: Vec<TimelineSec> = Vec::new();
    let mut cur_sec: u64 = 0;
    let mut cur_sec_phase: &'static str = "early";
    let mut cur_sec_bucket = PhaseBucket::default();
    let mut active_burst: Option<ActiveBurst> = None;
    let mut census: Option<crate::uobject_census::CensusReport> = None;
    let mut census_done = false;

    let mut prev_cycles: u64 = 0;
    unsafe { QueryThreadCycleTime(h_thread, &mut prev_cycles) };

    let mut last_flush_ms: u64 = 0;
    let mut last_tid_check_ms: u64 = 0;
    let mut last_phase_check_ms: u64 = 0;
    let mut cached_override: Option<Phase> = read_phase_override(&cfg.phase_file);
    let mut auto_steady = false;
    let mut sec_total = 0u32;
    let mut sec_active = 0u32;
    let mut low_cpu_secs = 0u32;
    let mut boot_idle_tick: u32 = 0;

    let mut frame_buf = [0u32; MAX_FRAMES];

    while !STOP_FLAG.load(Ordering::Acquire) {
        if !timer.is_null() {
            unsafe {
                SetWaitableTimer(
                    timer,
                    &due_100ns,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                );
                WaitForSingleObject(timer, period_ms + 50);
            }
        } else {
            std::thread::sleep(std::time::Duration::from_millis(period_ms as u64));
        }

        let now_ms = t0.elapsed().as_millis() as u64;

        // Re-check GameThread TID once every 3s during early boot in case UE5 spawned a separate GameThread
        if now_ms < 25_000 && now_ms.saturating_sub(last_tid_check_ms) >= 3_000 {
            last_tid_check_ms = now_ms;
            let gt = find_gamethread_tid(target_tid);
            if gt != target_tid {
                let nh = unsafe {
                    OpenThread(
                        THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                        0,
                        gt,
                    )
                };
                if !nh.is_null() {
                    unsafe { CloseHandle(h_thread) };
                    h_thread = nh;
                    target_tid = gt;
                    unsafe { QueryThreadCycleTime(h_thread, &mut prev_cycles) };
                }
            }
        }

        if now_ms.saturating_sub(last_phase_check_ms) >= 50 {
            last_phase_check_ms = now_ms;
            cached_override = read_phase_override(&cfg.phase_file);
        }

        let phase = cached_override.unwrap_or_else(|| {
            if auto_steady {
                Phase::Steady
            } else if now_ms < 29_000 {
                Phase::BootEarly
            } else {
                Phase::BootPhase3
            }
        });

        // Measure exact hardware cycle delta BEFORE suspending
        let mut cur_cycles: u64 = prev_cycles;
        unsafe { QueryThreadCycleTime(h_thread, &mut cur_cycles) };
        let delta_cycles = cur_cycles.saturating_sub(prev_cycles);
        prev_cycles = cur_cycles;

        // If thread burned essentially zero CPU cycles since last tick, skip SuspendThread in Steady
        // (zero perturbation when idle!). During BootEarly/BootPhase3, sample blocked stacks every 4th
        // idle tick (~8 ms) so we see what GameThread is waiting on (I/O, AsyncLoading, Sleep, EOS)!
        let mut n_frames = 0usize;
        let mut leaf_in_exe = false;
        let mut leaf_rip = 0u64;
        let is_active = delta_cycles >= 40_000; // ~10 µs on a 4 GHz core
        let sample_blocked = !is_active
            && matches!(phase, Phase::BootEarly | Phase::BootPhase3)
            && {
                boot_idle_tick = boot_idle_tick.wrapping_add(1);
                (boot_idle_tick & 3) == 0
            };

        if is_active || sample_blocked {
            let susp = unsafe { SuspendThread(h_thread) };
            if susp != u32::MAX {
                let (nf, in_exe, rip) = unsafe { capture_stack_no_alloc(h_thread, &pdata, &mut frame_buf) };
                unsafe { ResumeThread(h_thread) };
                n_frames = nf;
                leaf_in_exe = in_exe;
                leaf_rip = rip;
            }
        }

        let frames = &frame_buf[..n_frames];
        let _ = (leaf_in_exe, leaf_rip);

        // Determine current phase auto-steady fallback
        sec_total += 1;
        if is_active {
            sec_active += 1;
        }
        if sec_total >= (1000 / period_ms).max(1) {
            if now_ms >= 35_000 && (sec_active * 100 / sec_total) < 65 {
                low_cpu_secs += 1;
                if low_cpu_secs >= 3 {
                    auto_steady = true;
                }
            } else {
                low_cpu_secs = 0;
            }
            sec_total = 0;
            sec_active = 0;
        }

        // Record 1-second boot timeline buckets for wall-time attribution across BootEarly & BootPhase3
        if matches!(phase, Phase::BootEarly | Phase::BootPhase3) && timeline.len() < 120 {
            let sec_idx = now_ms / 1000;
            if sec_idx != cur_sec {
                if cur_sec_bucket.total_samples > 0 {
                    timeline.push(TimelineSec {
                        sec: cur_sec,
                        phase: cur_sec_phase,
                        total: cur_sec_bucket.total_samples,
                        active: cur_sec_bucket.active_samples,
                        blocked: cur_sec_bucket.blocked_samples,
                        top_active_leaf: top_map(&cur_sec_bucket.leaf_counts, 4),
                        top_active_incl: top_map(&cur_sec_bucket.incl_counts, 6),
                        top_blocked_incl: top_map(&cur_sec_bucket.blocked_incl_counts, 6),
                    });
                }
                cur_sec = sec_idx;
                cur_sec_bucket = PhaseBucket::default();
            }
            cur_sec_phase = if phase == Phase::BootEarly { "early" } else { "phase3" };
            cur_sec_bucket.record(is_active, delta_cycles, frames);
        } else if cur_sec_bucket.total_samples > 0 && timeline.len() < 120 {
            timeline.push(TimelineSec {
                sec: cur_sec,
                phase: cur_sec_phase,
                total: cur_sec_bucket.total_samples,
                active: cur_sec_bucket.active_samples,
                blocked: cur_sec_bucket.blocked_samples,
                top_active_leaf: top_map(&cur_sec_bucket.leaf_counts, 4),
                top_active_incl: top_map(&cur_sec_bucket.incl_counts, 6),
                top_blocked_incl: top_map(&cur_sec_bucket.blocked_incl_counts, 6),
            });
            cur_sec_bucket = PhaseBucket::default();
        }

        match phase {
            Phase::BootEarly => early.record(is_active, delta_cycles, frames),
            Phase::BootPhase3 => phase3.record(is_active, delta_cycles, frames),
            Phase::Done => {}
            Phase::Steady => {
                if !census_done {
                    census_done = true;
                    census = crate::uobject_census::run_census(cfg.exe_base);
                    if crate::mem_audit::is_active() {
                        let audit_path = cfg.out_path.with_file_name("mem-audit.json");
                        crate::mem_audit::dump_report(&audit_path);
                    }
                    if std::env::var("ASA_DINO_AUDIT").ok().as_deref() == Some("1")
                        || crate::mem_audit::is_active()
                    {
                        let dino_path = cfg.out_path.with_file_name("dino-audit.json");
                        crate::wave11_ram::dump_dino_audit(cfg.exe_base, &dino_path);
                    }
                }
                steady.record(is_active, delta_cycles, frames);

                // Track continuous busy bursts to catch the clockwork 7s ~460ms & 3s ~180ms stalls!
                if is_active {
                    let b = active_burst.get_or_insert_with(|| ActiveBurst {
                        start_ms: now_ms,
                        last_active_ms: now_ms,
                        idle_gap_samples: 0,
                        bucket: PhaseBucket::default(),
                    });
                    b.last_active_ms = now_ms;
                    b.idle_gap_samples = 0;
                    b.bucket.record(true, delta_cycles, frames);
                } else if let Some(b) = active_burst.as_mut() {
                    b.idle_gap_samples += 1;
                    // Close burst after 3 consecutive idle samples (3 ms)
                    if b.idle_gap_samples >= 3 {
                        let finished = active_burst.take().unwrap();
                        let dur = finished.last_active_ms.saturating_sub(finished.start_ms) + period_ms as u64;
                        if dur >= cfg.stall_threshold_ms as u64 && stalls.len() < 120 {
                            stalls.push(StallEvent {
                                t_ms: finished.start_ms,
                                duration_ms: dur,
                                active_samples: finished.bucket.active_samples,
                                total_cycles: finished.bucket.total_cycles,
                                top_leaf: top_map(&finished.bucket.leaf_counts, 10),
                                top_incl: top_map(&finished.bucket.incl_counts, 12),
                                top_stacks: top_stacks(&finished.bucket.stack_counts, 5),
                            });
                        }
                    }
                }
            }
        }

        if now_ms.saturating_sub(last_flush_ms) >= 3_000 {
            last_flush_ms = now_ms;
            flush_report(
                &cfg,
                target_tid,
                now_ms,
                &early,
                &phase3,
                &steady,
                &stalls,
                &timeline,
                census.as_ref(),
            );
        }
    }

    // Flush any in-flight stall burst & final JSON report
    if let Some(finished) = active_burst.take() {
        let dur = finished.last_active_ms.saturating_sub(finished.start_ms) + period_ms as u64;
        if dur >= cfg.stall_threshold_ms as u64 && stalls.len() < 120 {
            stalls.push(StallEvent {
                t_ms: finished.start_ms,
                duration_ms: dur,
                active_samples: finished.bucket.active_samples,
                total_cycles: finished.bucket.total_cycles,
                top_leaf: top_map(&finished.bucket.leaf_counts, 10),
                top_incl: top_map(&finished.bucket.incl_counts, 12),
                top_stacks: top_stacks(&finished.bucket.stack_counts, 5),
            });
        }
    }
    flush_report(
        &cfg,
        target_tid,
        t0.elapsed().as_millis() as u64,
        &early,
        &phase3,
        &steady,
        &stalls,
        &timeline,
        census.as_ref(),
    );

    if !timer.is_null() {
        unsafe { CloseHandle(timer) };
    }
    unsafe { CloseHandle(h_thread) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_bucket_dedupes_recursive_inclusive_counts() {
        let mut b = PhaseBucket::default();
        b.record(true, 100_000, &[0x1000, 0x2000, 0x1000, 0x3000]);
        b.record(false, 0, &[]);
        b.record(false, 5_000, &[0x4000, 0x5000, 0x4000]);
        assert_eq!(b.total_samples, 3);
        assert_eq!(b.active_samples, 1);
        assert_eq!(b.blocked_samples, 1);
        assert_eq!(b.leaf_counts.get(&0x1000), Some(&1));
        assert_eq!(b.incl_counts.get(&0x1000), Some(&1));
        assert_eq!(b.incl_counts.get(&0x2000), Some(&1));
        assert_eq!(b.incl_counts.get(&0x3000), Some(&1));
        assert_eq!(b.blocked_leaf_counts.get(&0x4000), Some(&1));
        assert_eq!(b.blocked_incl_counts.get(&0x4000), Some(&1));
        assert_eq!(b.blocked_incl_counts.get(&0x5000), Some(&1));
    }
}

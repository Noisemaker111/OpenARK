// mem_audit.rs — Opt-in (`ASA_CLIENT_MEM_AUDIT=1`) 100%-reconciled VirtualAlloc/VirtualFree IAT tracker
// + full VirtualQuery address-space breakdown (MEM_PRIVATE by .pdata caller stack, MEM_IMAGE by DLL, MEM_MAPPED)
// + live process RAM (`K32GetProcessMemoryInfo`) and CPU% (`GetProcessTimes`) telemetry for `ArkAscended.exe` (ARK 98.15).

use std::collections::HashMap;
use std::path::Path;

/// Verified `KERNEL32.dll` IAT RVAs in `ArkAscended.exe` (`TS=0x8B49AECB`, `SizeOfImage=0x0EE81000`).
pub const CLIENT_IAT_VIRTUAL_ALLOC_RVA: u32 = 0x0A88_3508;
pub const CLIENT_IAT_VIRTUAL_FREE_RVA: u32 = 0x0A88_3510;

pub const STACK_DEPTH: usize = 6;

#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessMemSnapshot {
    pub private_mb: f64,
    pub working_set_mb: f64,
    pub peak_working_set_mb: f64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessCpuTimes {
    pub kernel_100ns: u64,
    pub user_100ns: u64,
}

/// Compute `(cpu_pct_of_host, cpu_cores_used)` from two `ProcessCpuTimes` snapshots over `wall_sec`.
pub fn compute_cpu_usage(
    prev: ProcessCpuTimes,
    curr: ProcessCpuTimes,
    wall_sec: f64,
    logical_cores: u32,
) -> (f64, f64) {
    if wall_sec <= 1e-6 {
        return (0.0, 0.0);
    }
    let dk = curr.kernel_100ns.saturating_sub(prev.kernel_100ns);
    let du = curr.user_100ns.saturating_sub(prev.user_100ns);
    let cpu_sec = ((dk + du) as f64) * 1e-7;
    let cores = cpu_sec / wall_sec;
    let pct = (cores / (logical_cores.max(1) as f64)) * 100.0;
    (pct, cores)
}

/// Pure stack aggregation helper reconciling 100% of `MEM_PRIVATE` committed regions (unit-testable offline).
pub fn aggregate_regions(
    regions: &[(usize, usize, usize)], // (base, alloc_base, size)
    tracked_by_base: &HashMap<usize, ([u32; STACK_DEPTH], usize)>, // base -> (stack, alloc_base)
) -> (
    u64,
    u64,
    HashMap<[u32; STACK_DEPTH], (u64, u64, u64, u64)>,
    u64,
    u64,
) {
    let mut by_alloc_base: HashMap<usize, [u32; STACK_DEPTH]> = HashMap::new();
    for (&_b, &(st, ab)) in tracked_by_base {
        by_alloc_base.entry(ab).or_insert(st);
    }

    let mut tracked_bytes = 0u64;
    let mut tracked_regions = 0u64;
    let mut untracked_bytes = 0u64;
    let mut untracked_regions = 0u64;
    // stack -> (region_count, total_bytes, min_size, max_size)
    let mut stacks: HashMap<[u32; STACK_DEPTH], (u64, u64, u64, u64)> = HashMap::new();

    for &(base, alloc_base, size) in regions {
        let sz = size as u64;
        let hit = tracked_by_base
            .get(&base)
            .map(|(st, _)| *st)
            .or_else(|| by_alloc_base.get(&alloc_base).copied());
        if let Some(st) = hit {
            tracked_bytes += sz;
            tracked_regions += 1;
            let e = stacks.entry(st).or_insert((0, 0, u64::MAX, 0));
            e.0 += 1;
            e.1 += sz;
            e.2 = e.2.min(sz);
            e.3 = e.3.max(sz);
        } else {
            untracked_bytes += sz;
            untracked_regions += 1;
        }
    }
    (
        tracked_bytes,
        tracked_regions,
        stacks,
        untracked_bytes,
        untracked_regions,
    )
}

#[cfg(windows)]
mod win_mem_audit {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::fs;
    use std::mem::{size_of, zeroed};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Mutex, OnceLock};

    use super::*;
    use crate::hooks::{
        CLIENT_EXPECTED_ENTRY_RVA, CLIENT_EXPECTED_IMAGE_SIZE, CLIENT_EXPECTED_TIMESTAMP,
    };
    use crate::metrics::json_escape;

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_DECOMMIT: u32 = 0x4000;
    const MEM_RELEASE: u32 = 0x8000;
    const MEM_PRIVATE: u32 = 0x20000;
    const MEM_MAPPED: u32 = 0x40000;
    const MEM_IMAGE: u32 = 0x1000000;
    const PAGE_READWRITE: u32 = 0x04;

    #[repr(C)]
    struct RuntimeFunction {
        begin_address: u32,
        end_address: u32,
        unwind_data: u32,
    }

    #[repr(C)]
    struct MemoryBasicInformation {
        base_address: *mut c_void,
        allocation_base: *mut c_void,
        allocation_protect: u32,
        partition_id: u16,
        _pad: u16,
        region_size: usize,
        state: u32,
        protect: u32,
        mem_type: u32,
        _pad2: u32,
    }

    #[repr(C)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    impl FileTime {
        fn to_u64(self) -> u64 {
            ((self.high as u64) << 32) | (self.low as u64)
        }
    }

    #[repr(C)]
    struct SystemInfo {
        oem_id: u32,
        page_size: u32,
        min_app_addr: *mut c_void,
        max_app_addr: *mut c_void,
        active_proc_mask: usize,
        number_of_processors: u32,
        processor_type: u32,
        alloc_granularity: u32,
        processor_level: u16,
        processor_revision: u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        fn GetModuleHandleA(lp_module_name: *const u8) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
        fn VirtualProtect(
            lp_address: *const c_void,
            dw_size: usize,
            fl_new_protect: u32,
            lpfl_old_protect: *mut u32,
        ) -> i32;
        fn VirtualQuery(
            lp_address: *const c_void,
            lp_buffer: *mut MemoryBasicInformation,
            dw_length: usize,
        ) -> usize;
        fn RtlCaptureStackBackTrace(
            frames_to_skip: u32,
            frames_to_capture: u32,
            back_trace: *mut *mut c_void,
            back_trace_hash: *mut u32,
        ) -> u16;
        fn K32GetMappedFileNameW(
            h_process: *mut c_void,
            lpv: *mut c_void,
            lp_filename: *mut u16,
            n_size: u32,
        ) -> u32;
        fn K32GetProcessMemoryInfo(
            h_process: *mut c_void,
            ppsmem_counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
        fn GetProcessTimes(
            h_process: *mut c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn GetSystemInfo(lp_system_info: *mut SystemInfo);
        fn GetSystemTimeAsFileTime(lp_system_time_as_file_time: *mut FileTime);
    }

    type FnVirtualAlloc =
        unsafe extern "system" fn(*mut c_void, usize, u32, u32) -> *mut c_void;
    type FnVirtualFree = unsafe extern "system" fn(*mut c_void, usize, u32) -> i32;

    #[derive(Clone, Copy)]
    struct AllocEntry {
        alloc_base: usize,
        stack: [u32; STACK_DEPTH],
    }

    struct PdataIndex {
        exe_base: u64,
        text_start: u64,
        text_end: u64,
        entries: &'static [RuntimeFunction],
    }

    unsafe impl Sync for PdataIndex {}
    unsafe impl Send for PdataIndex {}

    impl PdataIndex {
        fn from_exe(exe_base: usize) -> Self {
            let mut entries: &'static [RuntimeFunction] = &[];
            let mut text_start = exe_base as u64 + 0x1000;
            let mut text_end = exe_base as u64 + CLIENT_EXPECTED_IMAGE_SIZE as u64;
            if exe_base != 0 {
                unsafe {
                    let pe_off = *((exe_base + 0x3C) as *const u32) as usize;
                    let coff = exe_base + pe_off + 4;
                    let num_sec = *((coff + 2) as *const u16) as usize;
                    let opt_sz = *((coff + 16) as *const u16) as usize;
                    let opt = coff + 20;
                    if *(opt as *const u16) == 0x20B {
                        let pdata_rva = *((opt + 136) as *const u32) as usize;
                        let pdata_sz = *((opt + 140) as *const u32) as usize;
                        if pdata_rva != 0 && pdata_sz >= 12 {
                            entries = std::slice::from_raw_parts(
                                (exe_base + pdata_rva) as *const RuntimeFunction,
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
        fn resolve_fn(&self, addr: u64) -> Option<u32> {
            if addr < self.text_start || addr >= self.text_end {
                return None;
            }
            let rva = (addr - self.exe_base) as u32;
            let idx = self.entries.partition_point(|f| f.begin_address <= rva);
            if idx > 0 {
                let f = &self.entries[idx - 1];
                if rva < f.end_address {
                    return Some(f.begin_address);
                }
            }
            Some(rva)
        }
    }

    static INSTALLED_ONCE: AtomicBool = AtomicBool::new(false);
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static ORIG_VIRTUAL_ALLOC: AtomicUsize = AtomicUsize::new(0);
    static ORIG_VIRTUAL_FREE: AtomicUsize = AtomicUsize::new(0);
    static STAT_ALLOC_CALLS: AtomicU64 = AtomicU64::new(0);
    static STAT_FREE_CALLS: AtomicU64 = AtomicU64::new(0);
    static PDATA: OnceLock<PdataIndex> = OnceLock::new();
    static TRACKED: Mutex<Option<HashMap<usize, AllocEntry>>> = Mutex::new(None);

    thread_local! {
        static IN_HOOK: Cell<bool> = const { Cell::new(false) };
    }

    fn verify_client_pe(base: usize) -> bool {
        if base == 0 {
            return false;
        }
        unsafe {
            if std::ptr::read_unaligned(base as *const u16) != 0x5A4D {
                return false;
            }
            let pe_off = std::ptr::read_unaligned((base + 0x3C) as *const u32) as usize;
            if pe_off == 0 || pe_off > 0x1000 {
                return false;
            }
            if std::ptr::read_unaligned((base + pe_off) as *const u32) != 0x0000_4550 {
                return false;
            }
            let ts = std::ptr::read_unaligned((base + pe_off + 8) as *const u32);
            let opt = base + pe_off + 24;
            if std::ptr::read_unaligned(opt as *const u16) != 0x020B {
                return false;
            }
            let ep = std::ptr::read_unaligned((opt + 16) as *const u32);
            let img_sz = std::ptr::read_unaligned((opt + 56) as *const u32);
            ts == CLIENT_EXPECTED_TIMESTAMP
                && img_sz == CLIENT_EXPECTED_IMAGE_SIZE
                && ep == CLIENT_EXPECTED_ENTRY_RVA
        }
    }

    fn capture_exe_stack() -> [u32; STACK_DEPTH] {
        let mut out = [0u32; STACK_DEPTH];
        let Some(pd) = PDATA.get() else {
            return out;
        };
        let mut raw: [*mut c_void; 16] = [std::ptr::null_mut(); 16];
        let n = unsafe { RtlCaptureStackBackTrace(1, 16, raw.as_mut_ptr(), std::ptr::null_mut()) }
            as usize;
        let mut k = 0usize;
        for &p in &raw[..n.min(16)] {
            if let Some(rva) = pd.resolve_fn(p as u64) {
                if k == 0 || out[k - 1] != rva {
                    out[k] = rva;
                    k += 1;
                    if k >= STACK_DEPTH {
                        break;
                    }
                }
            }
        }
        out
    }

    unsafe extern "system" fn hook_virtual_alloc(
        lp_addr: *mut c_void,
        dw_size: usize,
        alloc_type: u32,
        protect: u32,
    ) -> *mut c_void {
        let orig: FnVirtualAlloc =
            unsafe { std::mem::transmute(ORIG_VIRTUAL_ALLOC.load(Ordering::Acquire)) };
        let ret = unsafe { orig(lp_addr, dw_size, alloc_type, protect) };
        if ret.is_null() || (alloc_type & MEM_COMMIT) == 0 || !ACTIVE.load(Ordering::Relaxed) {
            return ret;
        }
        let already = IN_HOOK.with(|c| {
            if c.get() {
                true
            } else {
                c.set(true);
                false
            }
        });
        if already {
            return ret;
        }
        STAT_ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
        let base = ret as usize;
        let alloc_base = if (alloc_type & MEM_RESERVE) != 0 {
            base
        } else {
            let mut mbi: MemoryBasicInformation = unsafe { zeroed() };
            if unsafe { VirtualQuery(ret, &mut mbi, size_of::<MemoryBasicInformation>()) } != 0 {
                mbi.allocation_base as usize
            } else {
                base
            }
        };
        let stack = capture_exe_stack();
        if let Ok(mut guard) = TRACKED.lock() {
            let map = guard.get_or_insert_with(|| HashMap::with_capacity(32768));
            map.insert(base, AllocEntry { alloc_base, stack });
        }
        IN_HOOK.with(|c| c.set(false));
        ret
    }

    unsafe extern "system" fn hook_virtual_free(
        lp_addr: *mut c_void,
        dw_size: usize,
        free_type: u32,
    ) -> i32 {
        let orig: FnVirtualFree =
            unsafe { std::mem::transmute(ORIG_VIRTUAL_FREE.load(Ordering::Acquire)) };
        let rc = unsafe { orig(lp_addr, dw_size, free_type) };
        if rc == 0 || lp_addr.is_null() || !ACTIVE.load(Ordering::Relaxed) {
            return rc;
        }
        let already = IN_HOOK.with(|c| {
            if c.get() {
                true
            } else {
                c.set(true);
                false
            }
        });
        if already {
            return rc;
        }
        STAT_FREE_CALLS.fetch_add(1, Ordering::Relaxed);
        let addr = lp_addr as usize;
        if let Ok(mut guard) = TRACKED.lock() {
            if let Some(map) = guard.as_mut() {
                if (free_type & MEM_RELEASE) != 0 {
                    if map.remove(&addr).is_none() {
                        map.retain(|_, v| v.alloc_base != addr);
                    }
                } else if (free_type & MEM_DECOMMIT) != 0 {
                    map.remove(&addr);
                }
            }
        }
        IN_HOOK.with(|c| c.set(false));
        rc
    }

    unsafe fn patch_iat_slot(
        slot_addr: usize,
        expected_a: usize,
        expected_b: usize,
        new_fn: usize,
    ) -> Option<usize> {
        let cur = unsafe { *(slot_addr as *const usize) };
        if cur == 0 {
            return None;
        }
        if expected_a != 0 && cur != expected_a && cur != expected_b {
            return None;
        }
        let mut old_prot: u32 = 0;
        if unsafe { VirtualProtect(slot_addr as *const c_void, 8, PAGE_READWRITE, &mut old_prot) }
            == 0
        {
            return None;
        }
        unsafe { *(slot_addr as *mut usize) = new_fn };
        let mut tmp: u32 = 0;
        let _ = unsafe { VirtualProtect(slot_addr as *const c_void, 8, old_prot, &mut tmp) };
        Some(cur)
    }

    /// Loader-lock safe: installs VirtualAlloc/VirtualFree IAT hooks only when `ASA_CLIENT_MEM_AUDIT=1`.
    pub fn ensure_installed_in_dllmain() {
        let want = matches!(
            std::env::var("ASA_CLIENT_MEM_AUDIT").ok().as_deref(),
            Some("1" | "true" | "TRUE" | "yes" | "YES")
        );
        if !want {
            return;
        }
        if INSTALLED_ONCE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        if !verify_client_pe(base) {
            return;
        }
        let _ = PDATA.set(PdataIndex::from_exe(base));

        let (k32_va, kb_va, k32_vf, kb_vf) = unsafe {
            let k32 = GetModuleHandleA(b"kernel32.dll\0".as_ptr());
            let kb = GetModuleHandleA(b"kernelbase.dll\0".as_ptr());
            let va1 = if !k32.is_null() {
                GetProcAddress(k32, b"VirtualAlloc\0".as_ptr()) as usize
            } else {
                0
            };
            let va2 = if !kb.is_null() {
                GetProcAddress(kb, b"VirtualAlloc\0".as_ptr()) as usize
            } else {
                0
            };
            let vf1 = if !k32.is_null() {
                GetProcAddress(k32, b"VirtualFree\0".as_ptr()) as usize
            } else {
                0
            };
            let vf2 = if !kb.is_null() {
                GetProcAddress(kb, b"VirtualFree\0".as_ptr()) as usize
            } else {
                0
            };
            (va1, va2, vf1, vf2)
        };

        let va_slot = base + CLIENT_IAT_VIRTUAL_ALLOC_RVA as usize;
        let vf_slot = base + CLIENT_IAT_VIRTUAL_FREE_RVA as usize;
        let orig_va = unsafe {
            patch_iat_slot(va_slot, k32_va, kb_va, hook_virtual_alloc as *const () as usize)
        };
        let orig_vf = unsafe {
            patch_iat_slot(vf_slot, k32_vf, kb_vf, hook_virtual_free as *const () as usize)
        };
        match (orig_va, orig_vf) {
            (Some(va), Some(vf)) => {
                ORIG_VIRTUAL_ALLOC.store(va, Ordering::Release);
                ORIG_VIRTUAL_FREE.store(vf, Ordering::Release);
                ACTIVE.store(true, Ordering::Release);
            }
            _ => {
                if let Some(va) = orig_va {
                    let _ = unsafe { patch_iat_slot(va_slot, 0, 0, va) };
                }
                if let Some(vf) = orig_vf {
                    let _ = unsafe { patch_iat_slot(vf_slot, 0, 0, vf) };
                }
            }
        }
    }

    pub fn is_iat_active() -> bool {
        ACTIVE.load(Ordering::Acquire)
    }

    pub fn query_process_memory_mb() -> ProcessMemSnapshot {
        let mut pmc: ProcessMemoryCountersEx = unsafe { zeroed() };
        pmc.cb = size_of::<ProcessMemoryCountersEx>() as u32;
        if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) } != 0 {
            const MB: f64 = 1024.0 * 1024.0;
            ProcessMemSnapshot {
                private_mb: pmc.private_usage as f64 / MB,
                working_set_mb: pmc.working_set_size as f64 / MB,
                peak_working_set_mb: pmc.peak_working_set_size as f64 / MB,
            }
        } else {
            ProcessMemSnapshot::default()
        }
    }

    pub fn query_process_cpu_times() -> ProcessCpuTimes {
        let mut c = FileTime::default();
        let mut e = FileTime::default();
        let mut k = FileTime::default();
        let mut u = FileTime::default();
        if unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) } != 0 {
            ProcessCpuTimes {
                kernel_100ns: k.to_u64(),
                user_100ns: u.to_u64(),
            }
        } else {
            ProcessCpuTimes::default()
        }
    }

    pub fn process_uptime_secs() -> f64 {
        let mut c = FileTime::default();
        let mut e = FileTime::default();
        let mut k = FileTime::default();
        let mut u = FileTime::default();
        let mut now = FileTime::default();
        if unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) } != 0 {
            unsafe { GetSystemTimeAsFileTime(&mut now) };
            let diff = now.to_u64().saturating_sub(c.to_u64());
            (diff as f64) / 10_000_000.0
        } else {
            0.0
        }
    }

    pub fn logical_cpu_count() -> u32 {
        let mut si: SystemInfo = unsafe { zeroed() };
        unsafe { GetSystemInfo(&mut si) };
        si.number_of_processors.max(1)
    }

    fn mapped_basename(addr: *mut c_void) -> String {
        let mut buf = [0u16; 512];
        let n = unsafe {
            K32GetMappedFileNameW(GetCurrentProcess(), addr, buf.as_mut_ptr(), buf.len() as u32)
        } as usize;
        if n == 0 {
            return "<unknown>".to_string();
        }
        let full = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
        full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string()
    }

    pub fn dump_report(out_path: &Path) -> bool {
        IN_HOOK.with(|c| c.set(true));

        let tracked_snap: HashMap<usize, ([u32; STACK_DEPTH], usize)> =
            if let Ok(g) = TRACKED.lock() {
                g.as_ref()
                    .map(|m| m.iter().map(|(&k, v)| (k, (v.stack, v.alloc_base))).collect())
                    .unwrap_or_default()
            } else {
                HashMap::new()
            };

        let proc_mem = query_process_memory_mb();
        let mut priv_regions: Vec<(usize, usize, usize)> = Vec::with_capacity(32768);
        let mut image_by_mod: HashMap<String, (u64, u64)> = HashMap::new();
        let mut mapped_by_file: HashMap<String, (u64, u64)> = HashMap::new();
        let mut commit_private = 0u64;
        let mut commit_image = 0u64;
        let mut commit_mapped = 0u64;
        let mut reserve_total = 0u64;
        let mut priv_buckets = [(0u64, 0u64); 5]; // >=64M, 16-64M, 1-16M, 64K-1M, <64K

        let mut addr: usize = 0;
        let mut mbi: MemoryBasicInformation = unsafe { zeroed() };
        while unsafe {
            VirtualQuery(
                addr as *const c_void,
                &mut mbi,
                size_of::<MemoryBasicInformation>(),
            )
        } != 0
        {
            let sz = mbi.region_size;
            if mbi.state == MEM_COMMIT {
                match mbi.mem_type {
                    MEM_PRIVATE => {
                        let s = sz as u64;
                        commit_private += s;
                        priv_regions.push((mbi.base_address as usize, mbi.allocation_base as usize, sz));
                        let b = if s >= 64 * 1024 * 1024 {
                            0
                        } else if s >= 16 * 1024 * 1024 {
                            1
                        } else if s >= 1024 * 1024 {
                            2
                        } else if s >= 64 * 1024 {
                            3
                        } else {
                            4
                        };
                        priv_buckets[b].0 += 1;
                        priv_buckets[b].1 += s;
                    }
                    MEM_IMAGE => {
                        commit_image += sz as u64;
                        let name = mapped_basename(mbi.allocation_base);
                        let e = image_by_mod.entry(name).or_insert((0, 0));
                        e.0 += 1;
                        e.1 += sz as u64;
                    }
                    MEM_MAPPED => {
                        commit_mapped += sz as u64;
                        let name = mapped_basename(mbi.allocation_base);
                        let e = mapped_by_file.entry(name).or_insert((0, 0));
                        e.0 += 1;
                        e.1 += sz as u64;
                    }
                    _ => {}
                }
            } else if mbi.state == MEM_RESERVE {
                reserve_total += sz as u64;
            }
            let next = (mbi.base_address as usize).saturating_add(sz);
            if next <= addr {
                break;
            }
            addr = next;
        }

        let (tracked_bytes, tracked_regs, stacks_map, untracked_bytes, untracked_regs) =
            aggregate_regions(&priv_regions, &tracked_snap);

        let mut by_alloc_base: HashMap<usize, ()> = HashMap::new();
        for &(_, ab) in tracked_snap.values() {
            by_alloc_base.insert(ab, ());
        }
        let mut untracked_sizes: Vec<(u64, usize)> = Vec::new();
        let mut untracked_buckets = [(0u64, 0u64); 5];
        for &(base, ab, sz) in &priv_regions {
            if !tracked_snap.contains_key(&base) && !by_alloc_base.contains_key(&ab) {
                let s = sz as u64;
                let b = if s >= 64 * 1024 * 1024 {
                    0
                } else if s >= 16 * 1024 * 1024 {
                    1
                } else if s >= 1024 * 1024 {
                    2
                } else if s >= 64 * 1024 {
                    3
                } else {
                    4
                };
                untracked_buckets[b].0 += 1;
                untracked_buckets[b].1 += s;
                if s >= 1024 * 1024 {
                    untracked_sizes.push((s, base));
                }
            }
        }
        untracked_sizes.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        untracked_sizes.truncate(25);

        let mut top_stacks: Vec<([u32; STACK_DEPTH], u64, u64, u64, u64)> = stacks_map
            .into_iter()
            .map(|(k, (c, b, mn, mx))| (k, c, b, mn, mx))
            .collect();
        top_stacks.sort_unstable_by(|a, b| b.2.cmp(&a.2));
        top_stacks.truncate(60);

        let mut top_images: Vec<(String, u64, u64)> = image_by_mod
            .into_iter()
            .map(|(k, (c, b))| (k, c, b))
            .collect();
        top_images.sort_unstable_by(|a, b| b.2.cmp(&a.2));
        top_images.truncate(35);

        let mut top_mapped: Vec<(String, u64, u64)> = mapped_by_file
            .into_iter()
            .map(|(k, (c, b))| (k, c, b))
            .collect();
        top_mapped.sort_unstable_by(|a, b| b.2.cmp(&a.2));
        top_mapped.truncate(25);

        let mut j = String::with_capacity(24576);
        j.push_str("{\n");
        j.push_str(&format!("  \"iat_active\": {},\n", is_iat_active()));
        j.push_str(&format!("  \"process_private_mb\": {:.2},\n", proc_mem.private_mb));
        j.push_str(&format!("  \"process_working_set_mb\": {:.2},\n", proc_mem.working_set_mb));
        j.push_str(&format!("  \"process_peak_ws_mb\": {:.2},\n", proc_mem.peak_working_set_mb));
        j.push_str(&format!(
            "  \"virtual_alloc_calls\": {},\n",
            STAT_ALLOC_CALLS.load(Ordering::Relaxed)
        ));
        j.push_str(&format!(
            "  \"virtual_free_calls\": {},\n",
            STAT_FREE_CALLS.load(Ordering::Relaxed)
        ));
        j.push_str(&format!("  \"vm_commit_private_bytes\": {commit_private},\n"));
        j.push_str(&format!(
            "  \"vm_commit_private_mb\": {:.2},\n",
            commit_private as f64 / (1024.0 * 1024.0)
        ));
        j.push_str(&format!(
            "  \"vm_commit_private_regions\": {},\n",
            priv_regions.len()
        ));
        j.push_str(&format!("  \"vm_commit_image_bytes\": {commit_image},\n"));
        j.push_str(&format!(
            "  \"vm_commit_image_mb\": {:.2},\n",
            commit_image as f64 / (1024.0 * 1024.0)
        ));
        j.push_str(&format!("  \"vm_commit_mapped_bytes\": {commit_mapped},\n"));
        j.push_str(&format!(
            "  \"vm_commit_mapped_mb\": {:.2},\n",
            commit_mapped as f64 / (1024.0 * 1024.0)
        ));
        j.push_str(&format!("  \"vm_reserve_bytes\": {reserve_total},\n"));
        j.push_str(&format!("  \"tracked_exe_private_bytes\": {tracked_bytes},\n"));
        j.push_str(&format!(
            "  \"tracked_exe_private_mb\": {:.2},\n",
            tracked_bytes as f64 / (1024.0 * 1024.0)
        ));
        j.push_str(&format!("  \"tracked_exe_private_regions\": {tracked_regs},\n"));
        j.push_str(&format!("  \"untracked_private_bytes\": {untracked_bytes},\n"));
        j.push_str(&format!(
            "  \"untracked_private_mb\": {:.2},\n",
            untracked_bytes as f64 / (1024.0 * 1024.0)
        ));
        j.push_str(&format!("  \"untracked_private_regions\": {untracked_regs},\n"));
        j.push_str(&format!(
            "  \"private_buckets\": {{\"gt64m\": [{}, {}], \"16_64m\": [{}, {}], \"1_16m\": [{}, {}], \"64k_1m\": [{}, {}], \"lt64k\": [{}, {}]}},\n",
            priv_buckets[0].0, priv_buckets[0].1,
            priv_buckets[1].0, priv_buckets[1].1,
            priv_buckets[2].0, priv_buckets[2].1,
            priv_buckets[3].0, priv_buckets[3].1,
            priv_buckets[4].0, priv_buckets[4].1,
        ));
        j.push_str(&format!(
            "  \"untracked_buckets\": {{\"gt64m\": [{}, {}], \"16_64m\": [{}, {}], \"1_16m\": [{}, {}], \"64k_1m\": [{}, {}], \"lt64k\": [{}, {}]}},\n",
            untracked_buckets[0].0, untracked_buckets[0].1,
            untracked_buckets[1].0, untracked_buckets[1].1,
            untracked_buckets[2].0, untracked_buckets[2].1,
            untracked_buckets[3].0, untracked_buckets[3].1,
            untracked_buckets[4].0, untracked_buckets[4].1,
        ));
        j.push_str("  \"top_exe_virtual_alloc_stacks\": [\n");
        for (i, (st, cnt, bytes, mn, mx)) in top_stacks.iter().enumerate() {
            let comma = if i + 1 < top_stacks.len() { "," } else { "" };
            let frames: Vec<String> = st
                .iter()
                .filter(|&&r| r != 0)
                .map(|r| format!("\"0x{r:08X}\""))
                .collect();
            j.push_str(&format!(
                "    {{\"bytes\": {bytes}, \"mb\": {:.2}, \"regions\": {cnt}, \"min_kb\": {}, \"max_kb\": {}, \"frames\": [{}]}}{comma}\n",
                *bytes as f64 / (1024.0 * 1024.0),
                *mn / 1024,
                *mx / 1024,
                frames.join(", ")
            ));
        }
        j.push_str("  ],\n");
        j.push_str("  \"top_untracked_private_regions\": [\n");
        for (i, (sz, base)) in untracked_sizes.iter().enumerate() {
            let comma = if i + 1 < untracked_sizes.len() { "," } else { "" };
            j.push_str(&format!(
                "    {{\"base\": \"0x{base:016X}\", \"bytes\": {sz}, \"mb\": {:.2}}}{comma}\n",
                *sz as f64 / (1024.0 * 1024.0)
            ));
        }
        j.push_str("  ],\n");
        j.push_str("  \"top_image_modules\": [\n");
        for (i, (name, cnt, bytes)) in top_images.iter().enumerate() {
            let comma = if i + 1 < top_images.len() { "," } else { "" };
            j.push_str(&format!(
                "    {{\"module\": \"{}\", \"regions\": {cnt}, \"bytes\": {bytes}, \"mb\": {:.2}}}{comma}\n",
                json_escape(name),
                *bytes as f64 / (1024.0 * 1024.0)
            ));
        }
        j.push_str("  ],\n");
        j.push_str("  \"top_mapped_files\": [\n");
        for (i, (name, cnt, bytes)) in top_mapped.iter().enumerate() {
            let comma = if i + 1 < top_mapped.len() { "," } else { "" };
            j.push_str(&format!(
                "    {{\"file\": \"{}\", \"regions\": {cnt}, \"bytes\": {bytes}, \"mb\": {:.2}}}{comma}\n",
                json_escape(name),
                *bytes as f64 / (1024.0 * 1024.0)
            ));
        }
        j.push_str("  ]\n}\n");

        let ok = fs::write(out_path, j).is_ok();
        IN_HOOK.with(|c| c.set(false));
        ok
    }
}

pub fn process_uptime_secs() -> f64 {
    #[cfg(windows)]
    {
        win_mem_audit::process_uptime_secs()
    }
    #[cfg(not(windows))]
    {
        0.0
    }
}

pub fn ensure_installed_in_dllmain() {
    #[cfg(windows)]
    win_mem_audit::ensure_installed_in_dllmain();
}

pub fn is_iat_active() -> bool {
    #[cfg(windows)]
    {
        win_mem_audit::is_iat_active()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn query_process_memory_mb() -> ProcessMemSnapshot {
    #[cfg(windows)]
    {
        win_mem_audit::query_process_memory_mb()
    }
    #[cfg(not(windows))]
    {
        ProcessMemSnapshot::default()
    }
}

pub fn query_process_cpu_times() -> ProcessCpuTimes {
    #[cfg(windows)]
    {
        win_mem_audit::query_process_cpu_times()
    }
    #[cfg(not(windows))]
    {
        ProcessCpuTimes::default()
    }
}

pub fn logical_cpu_count() -> u32 {
    #[cfg(windows)]
    {
        win_mem_audit::logical_cpu_count()
    }
    #[cfg(not(windows))]
    {
        1
    }
}

pub fn dump_report(out_path: &Path) -> bool {
    #[cfg(windows)]
    {
        win_mem_audit::dump_report(out_path)
    }
    #[cfg(not(windows))]
    {
        let _ = out_path;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_regions_reconciles_100_percent_of_client_private_bytes() {
        let mut tracked = HashMap::new();
        tracked.insert(
            0x1000_0000,
            ([0x015A_6DD0, 0x015B_F960, 0, 0, 0, 0], 0x1000_0000),
        );
        tracked.insert(0x2000_0000, ([0x015C_12E0, 0, 0, 0, 0, 0], 0x2000_0000));
        let regions = vec![
            (0x1000_0000, 0x1000_0000, 65536),
            (0x2000_0000, 0x2000_0000, 131072),
            (0x2002_0000, 0x2000_0000, 131072),
            (0x3000_0000, 0x3000_0000, 4096),
        ];
        let (tb, tr, stacks, ub, ur) = aggregate_regions(&regions, &tracked);
        assert_eq!(tb + ub, 65536 + 131072 + 131072 + 4096);
        assert_eq!(tr, 3);
        assert_eq!(ur, 1);
        assert_eq!(stacks.len(), 2);
    }

    #[test]
    fn compute_cpu_usage_normalizes_host_pct_and_cores() {
        let prev = ProcessCpuTimes {
            kernel_100ns: 10_000_000,
            user_100ns: 20_000_000,
        };
        let curr = ProcessCpuTimes {
            kernel_100ns: 20_000_000, // +1.0s
            user_100ns: 50_000_000,   // +3.0s -> total 4.0 CPU-sec over 2.0 wall-sec = 2.0 cores
        };
        let (pct, cores) = compute_cpu_usage(prev, curr, 2.0, 24);
        assert!((cores - 2.0).abs() < 1e-6);
        assert!((pct - (2.0 / 24.0) * 100.0).abs() < 1e-6);
    }

    #[test]
    fn live_process_memory_and_cpu_queries_succeed_on_windows() {
        let m = query_process_memory_mb();
        #[cfg(windows)]
        {
            assert!(m.working_set_mb > 1.0);
            assert!(m.private_mb > 0.5);
            assert!(logical_cpu_count() >= 1);
        }
        let _ = m;
    }
}

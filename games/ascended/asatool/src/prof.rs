// prof.rs — Live Win32 process profiler: WorkingSet/PrivateBytes, VirtualQueryEx VM breakdown,
// and per-thread CPU + GetThreadDescription names + start addresses. Zero external crates.
#![allow(non_snake_case, non_camel_case_types)]

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fs;
use std::mem::{size_of, zeroed};
use std::path::Path;
use std::time::{Duration, Instant};

type HANDLE = *mut c_void;
type DWORD = u32;
type BOOL = i32;
type SIZE_T = usize;
type PVOID = *mut c_void;
type PWSTR = *mut u16;
type LPCSTR = *const u8;
type HMODULE = *mut c_void;
type NTSTATUS = i32;

const PROCESS_QUERY_INFORMATION: DWORD = 0x0400;
const PROCESS_VM_READ: DWORD = 0x0010;
const THREAD_QUERY_INFORMATION: DWORD = 0x0040;
const THREAD_QUERY_LIMITED_INFORMATION: DWORD = 0x0800;
const TH32CS_SNAPTHREAD: DWORD = 0x0000_0004;
const INVALID_HANDLE_VALUE: HANDLE = (-1isize) as HANDLE;
const WAIT_OBJECT_0: DWORD = 0;

const MEM_COMMIT: DWORD = 0x1000;
const MEM_RESERVE: DWORD = 0x2000;
const MEM_PRIVATE: DWORD = 0x20000;
const MEM_MAPPED: DWORD = 0x40000;
const MEM_IMAGE: DWORD = 0x1000000;

const PAGE_NOACCESS: DWORD = 0x01;
const PAGE_READONLY: DWORD = 0x02;
const PAGE_READWRITE: DWORD = 0x04;
const PAGE_WRITECOPY: DWORD = 0x08;
const PAGE_EXECUTE_READ: DWORD = 0x20;
const PAGE_EXECUTE_READWRITE: DWORD = 0x40;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FILETIME {
    dwLowDateTime: DWORD,
    dwHighDateTime: DWORD,
}

impl FILETIME {
    fn to_u64(self) -> u64 {
        ((self.dwHighDateTime as u64) << 32) | (self.dwLowDateTime as u64)
    }
}

#[repr(C)]
struct PROCESS_MEMORY_COUNTERS_EX {
    cb: DWORD,
    PageFaultCount: DWORD,
    PeakWorkingSetSize: SIZE_T,
    WorkingSetSize: SIZE_T,
    QuotaPeakPagedPoolUsage: SIZE_T,
    QuotaPagedPoolUsage: SIZE_T,
    QuotaPeakNonPagedPoolUsage: SIZE_T,
    QuotaNonPagedPoolUsage: SIZE_T,
    PagefileUsage: SIZE_T,
    PeakPagefileUsage: SIZE_T,
    PrivateUsage: SIZE_T,
}

#[repr(C)]
struct MEMORY_BASIC_INFORMATION {
    BaseAddress: PVOID,
    AllocationBase: PVOID,
    AllocationProtect: DWORD,
    PartitionId: u16,
    RegionSize: SIZE_T,
    State: DWORD,
    Protect: DWORD,
    Type: DWORD,
}

#[repr(C)]
struct THREADENTRY32 {
    dwSize: DWORD,
    cntUsage: DWORD,
    th32ThreadID: DWORD,
    th32OwnerProcessID: DWORD,
    tpBasePri: i32,
    tpDeltaPri: i32,
    dwFlags: DWORD,
}

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: DWORD, inherit: BOOL, pid: DWORD) -> HANDLE;
    fn OpenThread(access: DWORD, inherit: BOOL, tid: DWORD) -> HANDLE;
    fn CloseHandle(h: HANDLE) -> BOOL;
    fn GetProcessTimes(
        h: HANDLE,
        creation: *mut FILETIME,
        exit: *mut FILETIME,
        kernel: *mut FILETIME,
        user: *mut FILETIME,
    ) -> BOOL;
    fn GetThreadTimes(
        h: HANDLE,
        creation: *mut FILETIME,
        exit: *mut FILETIME,
        kernel: *mut FILETIME,
        user: *mut FILETIME,
    ) -> BOOL;
    fn VirtualQueryEx(h: HANDLE, addr: *const c_void, buf: *mut MEMORY_BASIC_INFORMATION, len: SIZE_T) -> SIZE_T;
    fn CreateToolhelp32Snapshot(flags: DWORD, pid: DWORD) -> HANDLE;
    fn Thread32First(snap: HANDLE, entry: *mut THREADENTRY32) -> BOOL;
    fn Thread32Next(snap: HANDLE, entry: *mut THREADENTRY32) -> BOOL;
    fn GetModuleHandleA(name: LPCSTR) -> HMODULE;
    fn GetProcAddress(h: HMODULE, name: LPCSTR) -> *const c_void;
    fn LocalFree(ptr: PVOID) -> PVOID;
    fn WaitForSingleObject(h: HANDLE, ms: DWORD) -> DWORD;
    fn GetExitCodeProcess(h: HANDLE, code: *mut DWORD) -> BOOL;
}

#[link(name = "psapi")]
extern "system" {
    fn GetProcessMemoryInfo(h: HANDLE, counters: *mut PROCESS_MEMORY_COUNTERS_EX, cb: DWORD) -> BOOL;
}

type FnGetThreadDescription = unsafe extern "system" fn(HANDLE, *mut PWSTR) -> i32;
type FnNtQueryInformationThread = unsafe extern "system" fn(HANDLE, u32, PVOID, u32, *mut u32) -> NTSTATUS;

struct DynApis {
    get_thread_desc: Option<FnGetThreadDescription>,
    nt_query_thread: Option<FnNtQueryInformationThread>,
}

impl DynApis {
    fn load() -> Self {
        unsafe {
            let k32 = GetModuleHandleA(b"kernel32.dll\0".as_ptr());
            let get_thread_desc = if !k32.is_null() {
                let p = GetProcAddress(k32, b"GetThreadDescription\0".as_ptr());
                if !p.is_null() {
                    Some(std::mem::transmute::<*const c_void, FnGetThreadDescription>(p))
                } else {
                    None
                }
            } else {
                None
            };
            let ntdll = GetModuleHandleA(b"ntdll.dll\0".as_ptr());
            let nt_query_thread = if !ntdll.is_null() {
                let p = GetProcAddress(ntdll, b"NtQueryInformationThread\0".as_ptr());
                if !p.is_null() {
                    Some(std::mem::transmute::<*const c_void, FnNtQueryInformationThread>(p))
                } else {
                    None
                }
            } else {
                None
            };
            Self {
                get_thread_desc,
                nt_query_thread,
            }
        }
    }
}

fn read_thread_name(apis: &DynApis, ht: HANDLE) -> String {
    let Some(f) = apis.get_thread_desc else {
        return String::new();
    };
    unsafe {
        let mut ptr: PWSTR = std::ptr::null_mut();
        let hr = f(ht, &mut ptr);
        if hr < 0 || ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 && len < 256 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let s = String::from_utf16_lossy(slice);
        LocalFree(ptr as PVOID);
        s
    }
}

fn read_thread_start_addr(apis: &DynApis, ht: HANDLE) -> u64 {
    let Some(f) = apis.nt_query_thread else {
        return 0;
    };
    unsafe {
        let mut addr: u64 = 0;
        let mut ret: u32 = 0;
        // ThreadQuerySetWin32StartAddress = 9
        let st = f(ht, 9, &mut addr as *mut u64 as PVOID, 8, &mut ret);
        if st == 0 {
            addr
        } else {
            0
        }
    }
}

#[derive(Default, Debug)]
struct MemSample {
    working_set_bytes: u64,
    peak_working_set_bytes: u64,
    private_bytes: u64,
    pagefile_bytes: u64,
    page_faults: u32,
}

fn sample_mem(hp: HANDLE) -> Option<MemSample> {
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS_EX = zeroed();
        c.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as DWORD;
        if GetProcessMemoryInfo(hp, &mut c, c.cb) == 0 {
            return None;
        }
        Some(MemSample {
            working_set_bytes: c.WorkingSetSize as u64,
            peak_working_set_bytes: c.PeakWorkingSetSize as u64,
            private_bytes: c.PrivateUsage as u64,
            pagefile_bytes: c.PagefileUsage as u64,
            page_faults: c.PageFaultCount,
        })
    }
}

#[derive(Default, Debug)]
struct VmBreakdown {
    commit_private: u64,
    commit_mapped: u64,
    commit_image: u64,
    reserve_total: u64,
    private_rw: u64,
    private_ro: u64,
    private_exec: u64,
    private_noaccess: u64,
    private_regions: u64,
    // Size buckets for MEM_COMMIT | MEM_PRIVATE regions
    bucket_gt64m: (u64, u64), // (count, bytes)
    bucket_16_64m: (u64, u64),
    bucket_1_16m: (u64, u64),
    bucket_64k_1m: (u64, u64),
    bucket_lt64k: (u64, u64),
    top_private_regions: Vec<(u64, u64)>, // (size, base)
}

fn scan_vm(hp: HANDLE) -> VmBreakdown {
    let mut vb = VmBreakdown::default();
    let mut addr: usize = 0;
    let mut largest: Vec<(u64, u64)> = Vec::new();
    unsafe {
        let mut mbi: MEMORY_BASIC_INFORMATION = zeroed();
        while VirtualQueryEx(
            hp,
            addr as *const c_void,
            &mut mbi,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        ) != 0
        {
            let sz = mbi.RegionSize as u64;
            if mbi.State == MEM_COMMIT {
                match mbi.Type {
                    MEM_PRIVATE => {
                        vb.commit_private += sz;
                        vb.private_regions += 1;
                        let p = mbi.Protect & 0xFF;
                        if p == PAGE_READWRITE || p == PAGE_WRITECOPY {
                            vb.private_rw += sz;
                        } else if p == PAGE_READONLY {
                            vb.private_ro += sz;
                        } else if p == PAGE_EXECUTE_READ || p == PAGE_EXECUTE_READWRITE {
                            vb.private_exec += sz;
                        } else if p == PAGE_NOACCESS {
                            vb.private_noaccess += sz;
                        }
                        if sz >= 64 * 1024 * 1024 {
                            vb.bucket_gt64m.0 += 1;
                            vb.bucket_gt64m.1 += sz;
                        } else if sz >= 16 * 1024 * 1024 {
                            vb.bucket_16_64m.0 += 1;
                            vb.bucket_16_64m.1 += sz;
                        } else if sz >= 1024 * 1024 {
                            vb.bucket_1_16m.0 += 1;
                            vb.bucket_1_16m.1 += sz;
                        } else if sz >= 64 * 1024 {
                            vb.bucket_64k_1m.0 += 1;
                            vb.bucket_64k_1m.1 += sz;
                        } else {
                            vb.bucket_lt64k.0 += 1;
                            vb.bucket_lt64k.1 += sz;
                        }
                        if sz >= 8 * 1024 * 1024 {
                            largest.push((sz, mbi.BaseAddress as u64));
                        }
                    }
                    MEM_MAPPED => vb.commit_mapped += sz,
                    MEM_IMAGE => vb.commit_image += sz,
                    _ => {}
                }
            } else if mbi.State == MEM_RESERVE {
                vb.reserve_total += sz;
            }
            let next = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
            if next <= addr {
                break;
            }
            addr = next;
        }
    }
    largest.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    vb.top_private_regions = largest.into_iter().take(15).collect();
    vb
}

#[derive(Clone, Debug)]
struct ThreadSnap {
    name: String,
    start_addr: u64,
    kernel_100ns: u64,
    user_100ns: u64,
}

fn snapshot_threads(pid: DWORD, apis: &DynApis) -> BTreeMap<DWORD, ThreadSnap> {
    let mut map = BTreeMap::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return map;
        }
        let mut te: THREADENTRY32 = zeroed();
        te.dwSize = size_of::<THREADENTRY32>() as DWORD;
        if Thread32First(snap, &mut te) != 0 {
            loop {
                if te.th32OwnerProcessID == pid {
                    let mut ht = OpenThread(THREAD_QUERY_INFORMATION, 0, te.th32ThreadID);
                    if ht.is_null() {
                        ht = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, te.th32ThreadID);
                    }
                    if !ht.is_null() {
                        let (mut c, mut e, mut k, mut u) = (
                            FILETIME::default(),
                            FILETIME::default(),
                            FILETIME::default(),
                            FILETIME::default(),
                        );
                        if GetThreadTimes(ht, &mut c, &mut e, &mut k, &mut u) != 0 {
                            let name = read_thread_name(apis, ht);
                            let start_addr = read_thread_start_addr(apis, ht);
                            map.insert(
                                te.th32ThreadID,
                                ThreadSnap {
                                    name,
                                    start_addr,
                                    kernel_100ns: k.to_u64(),
                                    user_100ns: u.to_u64(),
                                },
                            );
                        }
                        CloseHandle(ht);
                    }
                }
                if Thread32Next(snap, &mut te) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    map
}

fn proc_cpu_100ns(hp: HANDLE) -> (u64, u64) {
    unsafe {
        let (mut c, mut e, mut k, mut u) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if GetProcessTimes(hp, &mut c, &mut e, &mut k, &mut u) != 0 {
            (k.to_u64(), u.to_u64())
        } else {
            (0, 0)
        }
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn run_profile(pid: u32, duration_sec: u64, interval_ms: u64, out_json: Option<&Path>) -> Result<(), String> {
    let apis = DynApis::load();
    let hp = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
    if hp.is_null() {
        return Err(format!("OpenProcess(pid={pid}) failed"));
    }

    let t_start = Instant::now();
    let (k0, u0) = proc_cpu_100ns(hp);
    let th0 = snapshot_threads(pid, &apis);
    let mut mem_samples: Vec<(f64, MemSample)> = Vec::new();
    if let Some(m) = sample_mem(hp) {
        mem_samples.push((0.0, m));
    }

    let deadline = t_start + Duration::from_secs(duration_sec);
    let mut exited_early = false;
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        let wait_ms = (rem.as_millis() as u64).min(interval_ms.max(100)) as DWORD;
        // Event wait on process handle — returns immediately if process dies!
        let w = unsafe { WaitForSingleObject(hp, wait_ms) };
        if w == WAIT_OBJECT_0 {
            exited_early = true;
            break;
        }
        if let Some(m) = sample_mem(hp) {
            mem_samples.push((t_start.elapsed().as_secs_f64(), m));
        }
    }

    let elapsed_s = t_start.elapsed().as_secs_f64().max(0.001);
    let (k1, u1) = proc_cpu_100ns(hp);
    let th1 = snapshot_threads(pid, &apis);
    let vm = scan_vm(hp);
    let last_mem = sample_mem(hp)
        .or_else(|| mem_samples.pop().map(|(_, m)| m))
        .unwrap_or_default();

    let mut exit_code: DWORD = 0;
    if exited_early {
        unsafe { GetExitCodeProcess(hp, &mut exit_code) };
    }
    unsafe { CloseHandle(hp) };

    let total_cpu_s = ((k1.saturating_sub(k0)) + (u1.saturating_sub(u0))) as f64 / 10_000_000.0;
    let kernel_cpu_s = (k1.saturating_sub(k0)) as f64 / 10_000_000.0;
    let user_cpu_s = (u1.saturating_sub(u0)) as f64 / 10_000_000.0;
    // Express as % of 1 full core (so 100% = 1 full core, 250% = 2.5 cores) — standard Linux/ARK convention!
    let cpu_pct_1core = (total_cpu_s / elapsed_s) * 100.0;

    let mut thread_rows: Vec<(u32, String, u64, f64, f64, f64)> = Vec::new();
    for (&tid, cur) in &th1 {
        let prev = th0.get(&tid);
        let dk = cur
            .kernel_100ns
            .saturating_sub(prev.map(|p| p.kernel_100ns).unwrap_or(0)) as f64
            / 10_000_000.0;
        let du = cur.user_100ns.saturating_sub(prev.map(|p| p.user_100ns).unwrap_or(0)) as f64 / 10_000_000.0;
        let pct = ((dk + du) / elapsed_s) * 100.0;
        let name = if cur.name.is_empty() {
            format!("unnamed@0x{:X}", cur.start_addr)
        } else {
            cur.name.clone()
        };
        thread_rows.push((
            tid,
            name,
            cur.start_addr,
            pct,
            du / elapsed_s * 100.0,
            dk / elapsed_s * 100.0,
        ));
    }
    thread_rows.sort_by(|a, b| b.3.partial_cmp(&a.3).unwrap_or(std::cmp::Ordering::Equal));

    // Group threads by prefix family (e.g., ForegroundWorker, BackgroundWorker, Chaos, IO, etc.)
    let mut group_cpu: BTreeMap<String, (usize, f64)> = BTreeMap::new();
    for (_, name, _, pct, _, _) in &thread_rows {
        let family = if let Some(idx) = name.find(" #") {
            name[..idx].to_string()
        } else if name.starts_with("unnamed@") {
            "unnamed".to_string()
        } else {
            name.clone()
        };
        let e = group_cpu.entry(family).or_insert((0, 0.0));
        e.0 += 1;
        e.1 += *pct;
    }
    let mut group_vec: Vec<(String, usize, f64)> = group_cpu.into_iter().map(|(k, (n, c))| (k, n, c)).collect();
    group_vec.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));

    let gb = |b: u64| b as f64 / (1024.0 * 1024.0 * 1024.0);
    let mb = |b: u64| b as f64 / (1024.0 * 1024.0);

    println!("=== LIVE PROFILE (pid={pid}, window={elapsed_s:.2}s, exited_early={exited_early}) ===");
    println!(
        "Memory:  WorkingSet={:.2} GB (Peak={:.2} GB) | PrivateBytes/Commit={:.2} GB | Pagefile={:.2} GB | PageFaults={}",
        gb(last_mem.working_set_bytes),
        gb(last_mem.peak_working_set_bytes),
        gb(last_mem.private_bytes),
        gb(last_mem.pagefile_bytes),
        last_mem.page_faults
    );
    println!(
        "VM Map:  PrivateCommit={:.2} GB ({} regions: RW={:.2} GB, RO={:.2} GB, Exec={:.2} GB, NoAccess={:.2} GB) | Mapped={:.2} GB | Image={:.2} GB | Reserved={:.2} GB",
        gb(vm.commit_private),
        vm.private_regions,
        gb(vm.private_rw),
        gb(vm.private_ro),
        gb(vm.private_exec),
        gb(vm.private_noaccess),
        gb(vm.commit_mapped),
        gb(vm.commit_image),
        gb(vm.reserve_total)
    );
    println!(
        "Private Region Buckets: >=64MB: {} ({:.2} GB) | 16-64MB: {} ({:.2} GB) | 1-16MB: {} ({:.2} GB) | 64K-1MB: {} ({:.2} GB) | <64K: {} ({:.2} GB)",
        vm.bucket_gt64m.0, gb(vm.bucket_gt64m.1),
        vm.bucket_16_64m.0, gb(vm.bucket_16_64m.1),
        vm.bucket_1_16m.0, gb(vm.bucket_1_16m.1),
        vm.bucket_64k_1m.0, gb(vm.bucket_64k_1m.1),
        vm.bucket_lt64k.0, gb(vm.bucket_lt64k.1)
    );
    println!("Top Private Committed Regions:");
    for (sz, base) in vm.top_private_regions.iter().take(8) {
        println!("  base=0x{:016X}  size={:8.1} MB", base, mb(*sz));
    }

    println!(
        "\nCPU:     All-thread={:.1}% of 1 core ({:.2} cores) | User={:.1}% Kernel={:.1}% | Threads={}",
        cpu_pct_1core,
        cpu_pct_1core / 100.0,
        (user_cpu_s / elapsed_s) * 100.0,
        (kernel_cpu_s / elapsed_s) * 100.0,
        thread_rows.len()
    );
    println!("Thread Families (top 15):");
    for (fam, cnt, pct) in group_vec.iter().take(15) {
        println!("  {:36} x{:<3} {:6.2}%", fam, cnt, pct);
    }
    println!("Individual Threads (top 20):");
    for (tid, name, _, pct, upct, kpct) in thread_rows.iter().take(20) {
        println!(
            "  tid={:<6} {:36} total={:6.2}% (user={:5.2}% kern={:5.2}%)",
            tid, name, pct, upct, kpct
        );
    }

    if let Some(path) = out_json {
        let mut j = String::new();
        j.push_str("{\n");
        j.push_str(&format!("  \"pid\": {pid},\n"));
        j.push_str(&format!("  \"window_s\": {elapsed_s:.3},\n"));
        j.push_str(&format!("  \"exited_early\": {exited_early},\n"));
        j.push_str(&format!("  \"working_set_bytes\": {},\n", last_mem.working_set_bytes));
        j.push_str(&format!(
            "  \"peak_working_set_bytes\": {},\n",
            last_mem.peak_working_set_bytes
        ));
        j.push_str(&format!("  \"private_bytes\": {},\n", last_mem.private_bytes));
        j.push_str(&format!("  \"vm_commit_private\": {},\n", vm.commit_private));
        j.push_str(&format!("  \"vm_private_regions\": {},\n", vm.private_regions));
        j.push_str(&format!(
            "  \"vm_private_buckets\": {{\"gt64m\": [{}, {}], \"16_64m\": [{}, {}], \"1_16m\": [{}, {}], \"64k_1m\": [{}, {}], \"lt64k\": [{}, {}]}},\n",
            vm.bucket_gt64m.0, vm.bucket_gt64m.1,
            vm.bucket_16_64m.0, vm.bucket_16_64m.1,
            vm.bucket_1_16m.0, vm.bucket_1_16m.1,
            vm.bucket_64k_1m.0, vm.bucket_64k_1m.1,
            vm.bucket_lt64k.0, vm.bucket_lt64k.1
        ));
        j.push_str(&format!("  \"vm_commit_mapped\": {},\n", vm.commit_mapped));
        j.push_str(&format!("  \"vm_commit_image\": {},\n", vm.commit_image));
        j.push_str(&format!("  \"vm_reserve_total\": {},\n", vm.reserve_total));
        j.push_str(&format!("  \"cpu_pct_1core\": {cpu_pct_1core:.2},\n"));
        j.push_str(&format!(
            "  \"user_pct_1core\": {:.2},\n",
            (user_cpu_s / elapsed_s) * 100.0
        ));
        j.push_str(&format!(
            "  \"kernel_pct_1core\": {:.2},\n",
            (kernel_cpu_s / elapsed_s) * 100.0
        ));
        j.push_str(&format!("  \"thread_count\": {},\n", thread_rows.len()));
        j.push_str("  \"thread_families\": [\n");
        for (idx, (fam, cnt, pct)) in group_vec.iter().take(25).enumerate() {
            let comma = if idx + 1 < group_vec.len().min(25) { "," } else { "" };
            j.push_str(&format!(
                "    {{\"name\": {}, \"count\": {cnt}, \"cpu_pct\": {pct:.2}}}{comma}\n",
                json_escape(fam)
            ));
        }
        j.push_str("  ],\n");
        j.push_str("  \"top_threads\": [\n");
        for (idx, (tid, name, addr, pct, upct, kpct)) in thread_rows.iter().take(30).enumerate() {
            let comma = if idx + 1 < thread_rows.len().min(30) { "," } else { "" };
            j.push_str(&format!(
                "    {{\"tid\": {tid}, \"name\": {}, \"start_addr\": \"0x{addr:X}\", \"cpu_pct\": {pct:.2}, \"user_pct\": {upct:.2}, \"kernel_pct\": {kpct:.2}}}{comma}\n",
                json_escape(name)
            ));
        }
        j.push_str("  ]\n}\n");
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(path, j).map_err(|e| format!("write {}: {e}", path.display()))?;
    }

    Ok(())
}

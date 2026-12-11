// mem_audit.rs — Opt-in (`ASA_MEM_AUDIT=1`) 100%-reconciled VirtualAlloc/VirtualFree IAT tracker
// + full VirtualQuery address-space breakdown (MEM_PRIVATE by .pdata caller stack, MEM_IMAGE by DLL, MEM_MAPPED).

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs;
use std::mem::{size_of, zeroed};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use asa_abi::{iat, json_escape, HostApi};

use crate::log;
use crate::win32::{
    GetCurrentProcess, GetMappedFileNameW, GetModuleHandleA, GetProcAddress, RtlCaptureStackBackTrace, VirtualProtect,
    VirtualQuery, BOOL, DWORD, MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_DECOMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE,
    MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, PVOID, RUNTIME_FUNCTION,
};

type FnVirtualAlloc =
    unsafe extern "system" fn(lp_addr: PVOID, dw_size: usize, alloc_type: DWORD, protect: DWORD) -> PVOID;
type FnVirtualFree = unsafe extern "system" fn(lp_addr: PVOID, dw_size: usize, free_type: DWORD) -> BOOL;

const STACK_DEPTH: usize = 6;

#[derive(Clone, Copy)]
struct AllocEntry {
    alloc_base: usize,
    _size: usize,
    stack: [u32; STACK_DEPTH],
}

struct PdataIndex {
    exe_base: u64,
    text_start: u64,
    text_end: u64,
    entries: &'static [RUNTIME_FUNCTION],
}

unsafe impl Sync for PdataIndex {}
unsafe impl Send for PdataIndex {}

impl PdataIndex {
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
    fn resolve_fn(&self, addr: u64) -> Option<u32> {
        if addr < self.text_start || addr >= self.text_end {
            return None;
        }
        let rva = (addr - self.exe_base) as u32;
        let idx = self.entries.partition_point(|f| f.BeginAddress <= rva);
        if idx > 0 {
            let f = &self.entries[idx - 1];
            if rva < f.EndAddress {
                return Some(f.BeginAddress);
            }
        }
        Some(rva)
    }
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_VIRTUAL_ALLOC: AtomicUsize = AtomicUsize::new(0);
static ORIG_VIRTUAL_FREE: AtomicUsize = AtomicUsize::new(0);
static STAT_ALLOC_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_FREE_CALLS: AtomicU64 = AtomicU64::new(0);
static PDATA: OnceLock<PdataIndex> = OnceLock::new();
static TRACKED: Mutex<Option<HashMap<usize, AllocEntry>>> = Mutex::new(None);

thread_local! {
    static IN_HOOK: Cell<bool> = const { Cell::new(false) };
}

fn capture_exe_stack() -> [u32; STACK_DEPTH] {
    let mut out = [0u32; STACK_DEPTH];
    let Some(pd) = PDATA.get() else {
        return out;
    };
    let mut raw: [PVOID; 16] = [std::ptr::null_mut(); 16];
    let n = unsafe { RtlCaptureStackBackTrace(1, 16, raw.as_mut_ptr(), std::ptr::null_mut()) } as usize;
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
    lp_addr: PVOID,
    dw_size: usize,
    alloc_type: DWORD,
    protect: DWORD,
) -> PVOID {
    let orig: FnVirtualAlloc = unsafe { std::mem::transmute(ORIG_VIRTUAL_ALLOC.load(Ordering::Acquire)) };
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
    let aligned_sz = (dw_size.saturating_add(4095)) & !4095;
    let alloc_base = if (alloc_type & MEM_RESERVE) != 0 {
        base
    } else {
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { zeroed() };
        if unsafe { VirtualQuery(ret, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0 {
            mbi.AllocationBase as usize
        } else {
            base
        }
    };
    let stack = capture_exe_stack();

    if let Ok(mut guard) = TRACKED.lock() {
        let map = guard.get_or_insert_with(|| HashMap::with_capacity(16384));
        map.insert(
            base,
            AllocEntry {
                alloc_base,
                _size: aligned_sz,
                stack,
            },
        );
    }

    IN_HOOK.with(|c| c.set(false));
    ret
}

unsafe extern "system" fn hook_virtual_free(lp_addr: PVOID, dw_size: usize, free_type: DWORD) -> BOOL {
    let orig: FnVirtualFree = unsafe { std::mem::transmute(ORIG_VIRTUAL_FREE.load(Ordering::Acquire)) };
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

unsafe fn patch_iat_slot(slot_addr: usize, expected_a: usize, expected_b: usize, new_fn: usize) -> Option<usize> {
    let cur = unsafe { *(slot_addr as *const usize) };
    if cur == 0 {
        return None;
    }
    if expected_a != 0 && cur != expected_a && cur != expected_b {
        return None;
    }
    let mut old_prot: DWORD = 0;
    if unsafe { VirtualProtect(slot_addr as PVOID, 8, PAGE_READWRITE, &mut old_prot) } == 0 {
        return None;
    }
    unsafe { *(slot_addr as *mut usize) = new_fn };
    let mut tmp: DWORD = 0;
    let _ = unsafe { VirtualProtect(slot_addr as PVOID, 8, old_prot, &mut tmp) };
    Some(cur)
}

pub fn install(h: &HostApi) {
    EXE_BASE.store(h.exe_base, Ordering::Release);
    let _ = PDATA.set(PdataIndex::from_exe(h.exe_base, h.exe_size));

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

    let va_slot = h.exe_base + iat::VIRTUAL_ALLOC as usize;
    let vf_slot = h.exe_base + iat::VIRTUAL_FREE as usize;
    let orig_va = unsafe { patch_iat_slot(va_slot, k32_va, kb_va, hook_virtual_alloc as *const () as usize) };
    let orig_vf = unsafe { patch_iat_slot(vf_slot, k32_vf, kb_vf, hook_virtual_free as *const () as usize) };
    match (orig_va, orig_vf) {
        (Some(va), Some(vf)) => {
            ORIG_VIRTUAL_ALLOC.store(va, Ordering::Release);
            ORIG_VIRTUAL_FREE.store(vf, Ordering::Release);
            ACTIVE.store(true, Ordering::Release);
            log(&format!(
                "mem_audit installed: IAT VirtualAlloc=0x{va:X} VirtualFree=0x{vf:X}"
            ));
        }
        _ => {
            // Restore if only one succeeded
            if let Some(va) = orig_va {
                let _ = unsafe { patch_iat_slot(va_slot, 0, 0, va) };
            }
            if let Some(vf) = orig_vf {
                let _ = unsafe { patch_iat_slot(vf_slot, 0, 0, vf) };
            }
            log(&format!(
                "mem_audit skipped: IAT mismatch va_cur=0x{:X} vf_cur=0x{:X}",
                unsafe { *(va_slot as *const usize) },
                unsafe { *(vf_slot as *const usize) }
            ));
        }
    }
}

pub fn shutdown() {
    if !ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    let base = EXE_BASE.load(Ordering::Acquire);
    let va = ORIG_VIRTUAL_ALLOC.load(Ordering::Acquire);
    let vf = ORIG_VIRTUAL_FREE.load(Ordering::Acquire);
    if base != 0 && va != 0 {
        let _ = unsafe { patch_iat_slot(base + iat::VIRTUAL_ALLOC as usize, 0, 0, va) };
    }
    if base != 0 && vf != 0 {
        let _ = unsafe { patch_iat_slot(base + iat::VIRTUAL_FREE as usize, 0, 0, vf) };
    }
}

fn mapped_basename(addr: PVOID) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetMappedFileNameW(GetCurrentProcess(), addr, buf.as_mut_ptr(), buf.len() as DWORD) } as usize;
    if n == 0 {
        return "<unknown>".to_string();
    }
    let full = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string()
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Pure stack aggregation helper (unit-testable offline).
pub fn aggregate_regions(
    regions: &[(usize, usize, usize)], // (base, alloc_base, size)
    tracked_by_base: &HashMap<usize, ([u32; STACK_DEPTH], usize)>, // base -> (stack, alloc_base)
) -> (u64, u64, HashMap<[u32; STACK_DEPTH], (u64, u64, u64, u64)>, u64, u64) {
    // Build secondary index by alloc_base for regions that were split or sub-committed.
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

/// Dump a 100%-reconciled VirtualQuery + VirtualAlloc attribution JSON report.
pub fn dump_report(out_path: &Path) {
    // Pause tracking in this thread while dumping
    IN_HOOK.with(|c| c.set(true));

    // Snapshot tracked allocations under lock, then immediately release lock
    let tracked_snap: HashMap<usize, ([u32; STACK_DEPTH], usize)> = if let Ok(g) = TRACKED.lock() {
        g.as_ref()
            .map(|m| m.iter().map(|(&k, v)| (k, (v.stack, v.alloc_base))).collect())
            .unwrap_or_default()
    } else {
        HashMap::new()
    };

    let mut priv_regions: Vec<(usize, usize, usize)> = Vec::with_capacity(16384);
    let mut image_by_mod: HashMap<String, (u64, u64)> = HashMap::new();
    let mut mapped_by_file: HashMap<String, (u64, u64)> = HashMap::new();
    let mut commit_private = 0u64;
    let mut commit_image = 0u64;
    let mut commit_mapped = 0u64;
    let mut reserve_total = 0u64;

    let mut addr: usize = 0;
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { zeroed() };
    while unsafe { VirtualQuery(addr as *const c_void, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0 {
        let sz = mbi.RegionSize;
        if mbi.State == MEM_COMMIT {
            match mbi.Type {
                MEM_PRIVATE => {
                    commit_private += sz as u64;
                    priv_regions.push((mbi.BaseAddress as usize, mbi.AllocationBase as usize, sz));
                }
                MEM_IMAGE => {
                    commit_image += sz as u64;
                    let name = mapped_basename(mbi.AllocationBase);
                    let e = image_by_mod.entry(name).or_insert((0, 0));
                    e.0 += 1;
                    e.1 += sz as u64;
                }
                MEM_MAPPED => {
                    commit_mapped += sz as u64;
                    let name = mapped_basename(mbi.AllocationBase);
                    let e = mapped_by_file.entry(name).or_insert((0, 0));
                    e.0 += 1;
                    e.1 += sz as u64;
                }
                _ => {}
            }
        } else if mbi.State == MEM_RESERVE {
            reserve_total += sz as u64;
        }
        let next = (mbi.BaseAddress as usize).saturating_add(sz);
        if next <= addr {
            break;
        }
        addr = next;
    }

    let (tracked_bytes, tracked_regs, stacks_map, untracked_bytes, untracked_regs) =
        aggregate_regions(&priv_regions, &tracked_snap);

    // Collect top untracked private regions by size
    let mut by_alloc_base: HashMap<usize, ()> = HashMap::new();
    for &(_, ab) in tracked_snap.values() {
        by_alloc_base.insert(ab, ());
    }
    let mut untracked_sizes: Vec<(u64, usize)> = Vec::new();
    let mut untracked_buckets = [(0u64, 0u64); 5]; // >=64M, 16-64M, 1-16M, 64K-1M, <64K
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
            if s >= 512 * 1024 {
                untracked_sizes.push((s, base));
            }
        }
    }
    untracked_sizes.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    untracked_sizes.truncate(20);

    let mut top_stacks: Vec<([u32; STACK_DEPTH], u64, u64, u64, u64)> = stacks_map
        .into_iter()
        .map(|(k, (c, b, mn, mx))| (k, c, b, mn, mx))
        .collect();
    top_stacks.sort_unstable_by(|a, b| b.2.cmp(&a.2));
    top_stacks.truncate(60);

    let mut top_images: Vec<(String, u64, u64)> = image_by_mod.into_iter().map(|(k, (c, b))| (k, c, b)).collect();
    top_images.sort_unstable_by(|a, b| b.2.cmp(&a.2));
    top_images.truncate(30);

    let mut top_mapped: Vec<(String, u64, u64)> = mapped_by_file.into_iter().map(|(k, (c, b))| (k, c, b)).collect();
    top_mapped.sort_unstable_by(|a, b| b.2.cmp(&a.2));
    top_mapped.truncate(20);

    let mut j = String::with_capacity(16384);
    j.push_str("{\n");
    j.push_str(&format!(
        "  \"virtual_alloc_calls\": {},\n",
        STAT_ALLOC_CALLS.load(Ordering::Relaxed)
    ));
    j.push_str(&format!(
        "  \"virtual_free_calls\": {},\n",
        STAT_FREE_CALLS.load(Ordering::Relaxed)
    ));
    j.push_str(&format!("  \"vm_commit_private_bytes\": {commit_private},\n"));
    j.push_str(&format!("  \"vm_commit_private_regions\": {},\n", priv_regions.len()));
    j.push_str(&format!("  \"vm_commit_image_bytes\": {commit_image},\n"));
    j.push_str(&format!("  \"vm_commit_mapped_bytes\": {commit_mapped},\n"));
    j.push_str(&format!("  \"vm_reserve_bytes\": {reserve_total},\n"));
    j.push_str(&format!("  \"tracked_exe_private_bytes\": {tracked_bytes},\n"));
    j.push_str(&format!("  \"tracked_exe_private_regions\": {tracked_regs},\n"));
    j.push_str(&format!("  \"untracked_private_bytes\": {untracked_bytes},\n"));
    j.push_str(&format!("  \"untracked_private_regions\": {untracked_regs},\n"));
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

    let _ = fs::write(out_path, j);
    IN_HOOK.with(|c| c.set(false));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_regions_reconciles_100_percent_of_private_bytes() {
        let mut tracked = HashMap::new();
        tracked.insert(0x1000_0000, ([0x1454A30, 0x12E3590, 0, 0, 0, 0], 0x1000_0000));
        tracked.insert(0x2000_0000, ([0x1441520, 0, 0, 0, 0, 0], 0x2000_0000));
        let regions = vec![
            (0x1000_0000, 0x1000_0000, 65536),
            (0x2000_0000, 0x2000_0000, 131072),
            (0x2002_0000, 0x2000_0000, 131072), // sub-region sharing alloc_base
            (0x3000_0000, 0x3000_0000, 4096),   // untracked DLL/stack
        ];
        let (tb, tr, stacks, ub, ur) = aggregate_regions(&regions, &tracked);
        assert_eq!(tb + ub, 65536 + 131072 + 131072 + 4096);
        assert_eq!(tr, 3);
        assert_eq!(ur, 1);
        assert_eq!(stacks.len(), 2);
    }
}

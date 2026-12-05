//! Fixes for the Linux ARK dedicated server, loaded into every map (the panel's start
//! script puts this library in LD_PRELOAD). Each fix replaces one hot function with a
//! version that does less work and the same thing, found with tools/bench/profile-linux.sh
//! and kept only when tools/bench/bench.sh measures the gain. A fix whose function's
//! first bytes don't match (another server build) is skipped and logged.

mod hook;

use hook::{Prologue, hook, hook_replace};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

/// Every fix checks this and runs the original function when it's off, so the bench can
/// compare stock and fixed on the same running map (tools/bench: `fixes 0|1`).
#[unsafe(no_mangle)]
pub static arkfix_enabled: AtomicBool = AtomicBool::new(true);

struct Fix {
    name: &'static str,
    addr: usize,
    prologue: Prologue,
    replacement: usize,
    original: &'static AtomicUsize,
}

// ---------------------------------------------------------------------------
// 1. FUnixPlatformMisc::NumberOfCores
// Every call checks CPU affinity and opens/reads/closes /sys/.../core_id for each CPU,
// and the engine calls it every tick on the game thread (9.5% of it with 30 players).
// ---------------------------------------------------------------------------
static CORES_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static CORES: AtomicI32 = AtomicI32::new(0);

extern "C" fn number_of_cores() -> i32 {
    // SAFETY: the original NumberOfCores, which takes nothing and returns an int.
    let original: extern "C" fn() -> i32 = unsafe { std::mem::transmute(CORES_ORIGINAL.load(Ordering::Relaxed)) };
    let n = CORES.load(Ordering::Relaxed);
    if !arkfix_enabled.load(Ordering::Relaxed) {
        return original();
    }
    if n > 0 {
        return n;
    }
    // ARKFIX_CORES sizes the engine's thread pools for a box shared by several maps.
    let n = std::env::var("ARKFIX_CORES").ok().and_then(|v| v.parse().ok()).filter(|&n| n > 0).unwrap_or_else(|| original());
    CORES.store(n, Ordering::Relaxed);
    n
}

// ---------------------------------------------------------------------------
// 2. FName::InitInternal_FindOrAddNameEntry (ANSI 0x1c995f0 & Wide 0x1c990d0)
// UE4.5's NameHash has only 4,096 buckets for ~285,000 FNames (avg chain length 70, max 101),
// so every FName lookup chases ~35-70 heap pointers and calls toupper/tolower via PLT.
// We index the same append-only TNameEntryArray (at 0x5956f30) in a 1M-slot open-addressing
// table (load factor ~0.27 -> ~1.2 probes, zero PLT calls, O(1) positive and negative lookups).
// ---------------------------------------------------------------------------
const NAMES_PTR_ADDR: usize = 0x5956f30;
const ANSI_SLOTS: usize = 1 << 20; // 1,048,576 slots (8 MB); ~285k entries -> 0.27 load factor
const ANSI_MASK: usize = ANSI_SLOTS - 1;
const WIDE_SLOTS: usize = 1 << 16; // 65,536 slots (512 KB)
const WIDE_MASK: usize = WIDE_SLOTS - 1;
const MAX_PROBE: usize = 64;

#[repr(C)]
struct NameEntryArray {
    chunks: [*const *const NameEntry; 256],
    num_elements: AtomicI32,
    num_chunks: AtomicI32,
}

#[repr(C)]
struct NameEntry {
    index: i32, // bit 0 = is_wide, (index >> 1) = NAME_INDEX
    _pad: i32,
    hash_next: *const NameEntry,
    // Followed immediately at +0x10 by NUL-terminated ANSI (u8) or Wide (u32) text.
}

impl NameEntry {
    #[inline]
    unsafe fn ansi_ptr(&self) -> *const u8 {
        unsafe { (self as *const Self as *const u8).add(0x10) }
    }
    #[inline]
    unsafe fn wide_ptr(&self) -> *const u32 {
        unsafe { (self as *const Self as *const u8).add(0x10) as *const u32 }
    }
}

struct FNameIndex {
    ansi: Box<[AtomicUsize]>,
    wide: Box<[AtomicUsize]>,
    indexed_count: AtomicI32,
    overflowed: AtomicBool,
    sync_lock: Mutex<()>,
}

static FNAME_INDEX: std::sync::OnceLock<FNameIndex> = std::sync::OnceLock::new();
static FNAME_ANSI_ORIG: AtomicUsize = AtomicUsize::new(0);
static FNAME_WIDE_ORIG: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn fold_ascii(b: u8) -> u8 {
    if b.is_ascii_uppercase() { b + 32 } else { b }
}

/// FNV-1a over ASCII-folded ANSI C string. Returns `None` if any byte is non-ASCII
/// (defer to original for locale-dependent `toupper`/`tolower`).
#[inline]
unsafe fn hash_ansi_ci(mut p: *const u8) -> Option<usize> {
    let mut h: u64 = 0xcbf29ce484222325;
    loop {
        let b = unsafe { *p };
        if b == 0 {
            // Finalize mix so upper/lower bits are well distributed.
            h ^= h >> 33;
            h = h.wrapping_mul(0xff51afd7ed558ccd);
            h ^= h >> 33;
            return Some(h as usize);
        }
        if b >= 0x80 {
            return None;
        }
        h ^= fold_ascii(b) as u64;
        h = h.wrapping_mul(0x100000001b3);
        p = unsafe { p.add(1) };
    }
}

#[inline]
unsafe fn eq_ansi_ci(mut a: *const u8, mut b: *const u8) -> bool {
    loop {
        let ca = unsafe { *a };
        let cb = unsafe { *b };
        if fold_ascii(ca) != fold_ascii(cb) {
            return false;
        }
        if ca == 0 {
            return true;
        }
        a = unsafe { a.add(1) };
        b = unsafe { b.add(1) };
    }
}

#[inline]
unsafe fn hash_wide_ci(mut p: *const u32) -> Option<usize> {
    let mut h: u64 = 0xcbf29ce484222325;
    loop {
        let c = unsafe { *p };
        if c == 0 {
            h ^= h >> 33;
            h = h.wrapping_mul(0xff51afd7ed558ccd);
            h ^= h >> 33;
            return Some(h as usize);
        }
        if c >= 0x80 {
            return None;
        }
        h ^= fold_ascii(c as u8) as u64;
        h = h.wrapping_mul(0x100000001b3);
        p = unsafe { p.add(1) };
    }
}

#[inline]
unsafe fn eq_wide_ci(mut a: *const u32, mut b: *const u32) -> bool {
    loop {
        let ca = unsafe { *a };
        let cb = unsafe { *b };
        if ca == 0 || cb == 0 {
            return ca == cb;
        }
        if ca >= 0x80 || cb >= 0x80 {
            return false;
        }
        if fold_ascii(ca as u8) != fold_ascii(cb as u8) {
            return false;
        }
        a = unsafe { a.add(1) };
        b = unsafe { b.add(1) };
    }
}

impl FNameIndex {
    fn get() -> &'static Self {
        FNAME_INDEX.get_or_init(|| {
            let ansi: Vec<AtomicUsize> = (0..ANSI_SLOTS).map(|_| AtomicUsize::new(0)).collect();
            let wide: Vec<AtomicUsize> = (0..WIDE_SLOTS).map(|_| AtomicUsize::new(0)).collect();
            FNameIndex {
                ansi: ansi.into_boxed_slice(),
                wide: wide.into_boxed_slice(),
                indexed_count: AtomicI32::new(0),
                overflowed: AtomicBool::new(false),
                sync_lock: Mutex::new(()),
            }
        })
    }

    #[inline]
    fn names_array() -> Option<&'static NameEntryArray> {
        let ptr = unsafe { *(NAMES_PTR_ADDR as *const *const NameEntryArray) };
        if ptr.is_null() { None } else { Some(unsafe { &*ptr }) }
    }

    /// Indexes any entries appended to `TNameEntryArray` since `indexed_count`.
    /// Returns true if the index is fully caught up to `Names->NumElements`.
    #[inline]
    fn ensure_synced(&self) -> bool {
        let Some(names) = Self::names_array() else { return false };
        let total = names.num_elements.load(Ordering::Acquire);
        if self.indexed_count.load(Ordering::Acquire) >= total {
            return true;
        }
        self.sync_slow(names)
    }

    #[cold]
    fn sync_slow(&self, names: &NameEntryArray) -> bool {
        let _g = self.sync_lock.lock().unwrap();
        let mut i = self.indexed_count.load(Ordering::Relaxed);
        let total = names.num_elements.load(Ordering::Acquire);
        while i < total {
            let chunk_idx = (i as usize) >> 14;
            let elem_idx = (i as usize) & 0x3fff;
            if chunk_idx >= 256 {
                break;
            }
            let chunk = names.chunks[chunk_idx];
            if chunk.is_null() {
                break;
            }
            // The engine increments NumElements before storing the entry pointer into the chunk.
            // Stop at the first NULL so we never skip an in-flight insertion.
            let entry = unsafe { (*chunk.add(elem_idx)) as *const NameEntry };
            if entry.is_null() {
                break;
            }
            self.insert_entry(entry);
            i += 1;
        }
        self.indexed_count.store(i, Ordering::Release);
        i >= names.num_elements.load(Ordering::Acquire)
    }

    fn insert_entry(&self, entry: *const NameEntry) {
        let is_wide = unsafe { ((*entry).index & 1) != 0 };
        if !is_wide {
            let Some(h) = (unsafe { hash_ansi_ci((*entry).ansi_ptr()) }) else {
                return;
            };
            for step in 0..MAX_PROBE {
                let slot = &self.ansi[(h + step) & ANSI_MASK];
                let cur = slot.load(Ordering::Relaxed);
                if cur == 0 {
                    slot.store(entry as usize, Ordering::Release);
                    return;
                }
                if cur == entry as usize {
                    return;
                }
            }
            self.overflowed.store(true, Ordering::Release);
        } else {
            let Some(h) = (unsafe { hash_wide_ci((*entry).wide_ptr()) }) else {
                return;
            };
            for step in 0..MAX_PROBE {
                let slot = &self.wide[(h + step) & WIDE_MASK];
                let cur = slot.load(Ordering::Relaxed);
                if cur == 0 {
                    slot.store(entry as usize, Ordering::Release);
                    return;
                }
                if cur == entry as usize {
                    return;
                }
            }
            self.overflowed.store(true, Ordering::Release);
        }
    }
}

extern "C" fn fname_init_ansi(in_name: *const u8, find_type: i32, case_insensitive: i32, out_index: *mut i32) -> u8 {
    let original: extern "C" fn(*const u8, i32, i32, *mut i32) -> u8 =
        unsafe { std::mem::transmute(FNAME_ANSI_ORIG.load(Ordering::Relaxed)) };
    // Fallback for A/B off, FNAME_Replace (2), case-sensitive (0), or pre-set index (>= 0).
    if !arkfix_enabled.load(Ordering::Relaxed)
        || find_type == 2
        || case_insensitive != 1
        || in_name.is_null()
        || unsafe { *out_index >= 0 }
    {
        return original(in_name, find_type, case_insensitive, out_index);
    }
    let Some(h) = (unsafe { hash_ansi_ci(in_name) }) else {
        return original(in_name, find_type, case_insensitive, out_index);
    };
    let idx = FNameIndex::get();
    let synced = idx.ensure_synced();
    for step in 0..MAX_PROBE {
        let p = idx.ansi[(h + step) & ANSI_MASK].load(Ordering::Acquire);
        if p == 0 {
            if find_type == 0 && synced && !idx.overflowed.load(Ordering::Acquire) {
                return 0;
            }
            let r = original(in_name, find_type, case_insensitive, out_index);
            if r != 0 {
                idx.ensure_synced();
            }
            return r;
        }
        let entry = p as *const NameEntry;
        if unsafe { eq_ansi_ci((*entry).ansi_ptr(), in_name) } {
            unsafe { *out_index = (*entry).index >> 1 };
            return 1;
        }
    }
    let r = original(in_name, find_type, case_insensitive, out_index);
    if r != 0 {
        idx.ensure_synced();
    }
    r
}

extern "C" fn fname_init_wide(in_name: *const u32, find_type: i32, case_insensitive: i32, out_index: *mut i32) -> u8 {
    let original: extern "C" fn(*const u32, i32, i32, *mut i32) -> u8 =
        unsafe { std::mem::transmute(FNAME_WIDE_ORIG.load(Ordering::Relaxed)) };
    if !arkfix_enabled.load(Ordering::Relaxed)
        || find_type == 2
        || case_insensitive != 1
        || in_name.is_null()
        || unsafe { *out_index >= 0 }
    {
        return original(in_name, find_type, case_insensitive, out_index);
    }
    let Some(h) = (unsafe { hash_wide_ci(in_name) }) else {
        return original(in_name, find_type, case_insensitive, out_index);
    };
    let idx = FNameIndex::get();
    let synced = idx.ensure_synced();
    for step in 0..MAX_PROBE {
        let p = idx.wide[(h + step) & WIDE_MASK].load(Ordering::Acquire);
        if p == 0 {
            if find_type == 0 && synced && !idx.overflowed.load(Ordering::Acquire) {
                return 0;
            }
            let r = original(in_name, find_type, case_insensitive, out_index);
            if r != 0 {
                idx.ensure_synced();
            }
            return r;
        }
        let entry = p as *const NameEntry;
        if unsafe { eq_wide_ci((*entry).wide_ptr(), in_name) } {
            unsafe { *out_index = (*entry).index >> 1 };
            return 1;
        }
    }
    let r = original(in_name, find_type, case_insensitive, out_index);
    if r != 0 {
        idx.ensure_synced();
    }
    r
}

// ---------------------------------------------------------------------------
// 3. FRenderingThreadTickHeartbeat::Run (0x22b63c0)
// On the dedicated server, the loop body is empty: it only calls FPlatformProcess::Sleep
// in a tight loop while *(u8*)0x597b624 != 0, burning 17% of an empty server's CPU.
// Sleeping 250 ms per check wakes 50x less often and still exits cleanly on shutdown.
// ---------------------------------------------------------------------------
const HEARTBEAT_RUN_FLAG: usize = 0x597b624;

extern "C" fn rt_heartbeat_run(_this: usize) -> u32 {
    while unsafe { std::ptr::read_volatile(HEARTBEAT_RUN_FLAG as *const u8) } != 0 {
        let ms = if arkfix_enabled.load(Ordering::Relaxed) { 250 } else { 4 };
        let ts = libc::timespec { tv_sec: 0, tv_nsec: ms * 1_000_000 };
        unsafe { libc::nanosleep(&ts, std::ptr::null_mut()) };
    }
    0
}

fn fixes() -> [Fix; 3] {
    [
        Fix {
            name: "NumberOfCores reads the CPU topology once instead of every tick",
            addr: 0x1b7c5a0,
            // push rbp; mov rbp,rsp; push r15
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: number_of_cores as *const () as usize,
            original: &CORES_ORIGINAL,
        },
        Fix {
            name: "FName ANSI lookup uses 1M-slot open-addressing index instead of 4K linked lists",
            addr: 0x1c995f0,
            // push rbp; mov rbp,rsp; push r15
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: fname_init_ansi as *const () as usize,
            original: &FNAME_ANSI_ORIG,
        },
        Fix {
            name: "FName Wide lookup uses 64K-slot open-addressing index instead of 4K linked lists",
            addr: 0x1c990d0,
            // push rbp; mov rbp,rsp; push r15
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: fname_init_wide as *const () as usize,
            original: &FNAME_WIDE_ORIG,
        },
    ]
}

fn is_server() -> bool {
    std::fs::read_link("/proc/self/exe").is_ok_and(|p| p.ends_with("ShooterGameServer"))
}

extern "C" fn install() {
    if !is_server() {
        return;
    }
    for f in fixes() {
        // SAFETY: each fix's address, first bytes and replacement signature come from the
        // server build they were measured on; `hook` refuses other code.
        match unsafe { hook(f.addr, &f.prologue, f.replacement) } {
            Ok(original) => {
                f.original.store(original, Ordering::Relaxed);
                eprintln!("arkfix: {}", f.name);
            }
            Err(e) => eprintln!("arkfix: skipped \"{}\": {e}", f.name),
        }
    }
    // FRenderingThreadTickHeartbeat::Run: push rbp; mov rbp,rsp; jmp +0x2b
    match unsafe { hook_replace(0x22b63c0, &[0x55, 0x48, 0x89, 0xe5, 0xeb, 0x2b], rt_heartbeat_run as *const () as usize) } {
        Ok(()) => eprintln!("arkfix: RTHeartBeat sleeps 250 ms instead of spinning on headless server"),
        Err(e) => eprintln!("arkfix: skipped RTHeartBeat: {e}"),
    }
}

#[used]
#[unsafe(link_section = ".init_array")]
static INSTALL: extern "C" fn() = install;

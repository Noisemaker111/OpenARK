#![cfg(target_os = "linux")]
//! Fixes for the Linux ARK dedicated server, loaded into every map (the panel's start
//! script puts this library in LD_PRELOAD). Each fix replaces one hot function with a
//! version that does less work and the same thing, found with tools/bench/profile-linux.sh
//! and kept only when tools/bench/bench.sh measures the gain. A fix whose function's
//! first bytes don't match (another server build) is skipped and logged.

mod hook;

use hook::{Prologue, hook, hook_rel32, hook_replace};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Global toggle for A/B benches (`fixes 0|1` in the bench control file).
#[unsafe(no_mangle)]
pub static arkfix_enabled: AtomicBool = AtomicBool::new(true);

/// Per-fix bitmask (`mask <hex>` in the bench control file) so each fix can be measured
/// in isolation on the same running map without restarting.
#[unsafe(no_mangle)]
pub static arkfix_mask: AtomicU64 = AtomicU64::new(u64::MAX);

const BIT_CORES: u64 = 1 << 0;
const BIT_FNAME: u64 = 1 << 1;
const BIT_HEARTBEAT: u64 = 1 << 2;
const BIT_INLINE_UNSTASIS: u64 = 1 << 3;
const BIT_FIND_FUNC: u64 = 1 << 4;
const BIT_DIRECT_TICK: u64 = 1 << 5;
const BIT_FAST_STARTFRAME: u64 = 1 << 6;
const BIT_STASIS_TIMERS: u64 = 1 << 7;
const BIT_FAST_GETTID: u64 = 1 << 8;
const BIT_TOPO_TICK: u64 = 1 << 9;

#[inline]
fn active(bit: u64) -> bool {
    arkfix_enabled.load(Ordering::Relaxed) && (arkfix_mask.load(Ordering::Relaxed) & bit) != 0
}

const GFRAME_COUNTER_ADDR: usize = 0x5938be8;

#[inline]
fn gframe_counter() -> u64 {
    unsafe { *(GFRAME_COUNTER_ADDR as *const u64) }
}

// ---------------------------------------------------------------------------
// 1. FUnixPlatformMisc::NumberOfCores (0x1b7c5a0)
// Every call checks CPU affinity and opens/reads/closes /sys/.../core_id for each CPU,
// and the engine calls it every tick on the game thread (9.5% of it with 30 players).
// ---------------------------------------------------------------------------
static CORES_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static CORES: AtomicI32 = AtomicI32::new(0);

thread_local! {
    static IN_DURING_PHYSX_TICK: Cell<bool> = const { Cell::new(false) };
}

extern "C" fn number_of_cores() -> i32 {
    let original: extern "C" fn() -> i32 = unsafe { std::mem::transmute(CORES_ORIGINAL.load(Ordering::Relaxed)) };
    if IN_DURING_PHYSX_TICK.with(|c| c.get()) && active(BIT_INLINE_UNSTASIS) {
        // Takes AWorldSettings::DuringPhysxTick's built-in inline FUnstasisRangeCheck
        // path (< 3 cores) instead of spawning TaskGraphNP tasks & blocking on futexes.
        return 1;
    }
    if !active(BIT_CORES) {
        return original();
    }
    let n = CORES.load(Ordering::Relaxed);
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
const ANSI_SLOTS: usize = 1 << 20;
const ANSI_MASK: usize = ANSI_SLOTS - 1;
const WIDE_SLOTS: usize = 1 << 16;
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
    index: i32,
    _pad: i32,
    hash_next: *const NameEntry,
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

#[inline]
unsafe fn hash_ansi_ci(mut p: *const u8) -> Option<usize> {
    let mut h: u64 = 0xcbf29ce484222325;
    loop {
        let b = unsafe { *p };
        if b == 0 {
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
            let entry = unsafe { (*chunk.add(elem_idx)) as *const NameEntry };
            if entry.is_null() {
                // Hardcoded EName enum slots (< 2048) contain ~357 permanent unused gaps;
                // skip them. Beyond 2048, a NULL slot means an in-flight concurrent insert
                // at the tail, so stop here and catch it on the next sync.
                if i < 2048 {
                    i += 1;
                    continue;
                }
                break;
            }
            self.insert_entry(entry);
            i += 1;
        }
        self.indexed_count.store(i, Ordering::Release);
        i >= names.num_elements.load(Ordering::Acquire)
    }

    /// Indexes one newly returned NAME_INDEX immediately after `original()` succeeds.
    #[inline]
    fn index_one(&self, name_index: i32) {
        if name_index < 0 {
            return;
        }
        let Some(names) = Self::names_array() else { return };
        let chunk_idx = (name_index as usize) >> 14;
        let elem_idx = (name_index as usize) & 0x3fff;
        if chunk_idx >= 256 {
            return;
        }
        let chunk = names.chunks[chunk_idx];
        if chunk.is_null() {
            return;
        }
        let entry = unsafe { *chunk.add(elem_idx) };
        if !entry.is_null() {
            self.insert_entry(entry);
        }
    }

    fn insert_entry(&self, entry: *const NameEntry) {
        let is_wide = unsafe { ((*entry).index & 1) != 0 };
        if !is_wide {
            let Some(h) = (unsafe { hash_ansi_ci((*entry).ansi_ptr()) }) else { return };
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
            let Some(h) = (unsafe { hash_wide_ci((*entry).wide_ptr()) }) else { return };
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
    if !active(BIT_FNAME) || find_type == 2 || case_insensitive != 1 || in_name.is_null() || unsafe { *out_index >= 0 } {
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
                idx.index_one(unsafe { *out_index });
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
        idx.index_one(unsafe { *out_index });
        idx.ensure_synced();
    }
    r
}

extern "C" fn fname_init_wide(in_name: *const u32, find_type: i32, case_insensitive: i32, out_index: *mut i32) -> u8 {
    let original: extern "C" fn(*const u32, i32, i32, *mut i32) -> u8 =
        unsafe { std::mem::transmute(FNAME_WIDE_ORIG.load(Ordering::Relaxed)) };
    if !active(BIT_FNAME) || find_type == 2 || case_insensitive != 1 || in_name.is_null() || unsafe { *out_index >= 0 } {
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
                idx.index_one(unsafe { *out_index });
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
        idx.index_one(unsafe { *out_index });
        idx.ensure_synced();
    }
    r
}

// ---------------------------------------------------------------------------
// 3. FRenderingThreadTickHeartbeat::Run (0x22b63c0)
// Empty loop sleeping in a tight nanosleep on a headless server (17% of empty CPU).
// ---------------------------------------------------------------------------
const HEARTBEAT_RUN_FLAG: usize = 0x597b624;

extern "C" fn rt_heartbeat_run(_this: usize) -> u32 {
    while unsafe { std::ptr::read_volatile(HEARTBEAT_RUN_FLAG as *const u8) } != 0 {
        let ms = if active(BIT_HEARTBEAT) { 250 } else { 4 };
        let ts = libc::timespec { tv_sec: 0, tv_nsec: ms * 1_000_000 };
        unsafe { libc::nanosleep(&ts, std::ptr::null_mut()) };
    }
    0
}

// ---------------------------------------------------------------------------
// 4. FTickWorldSettingsDuringPhysics::ExecuteTick (0x299c080)
// Sets IN_DURING_PHYSX_TICK so AWorldSettings::DuringPhysxTick takes its built-in
// inline FUnstasisRangeCheck path instead of waking TaskGraphNP threads and blocking
// the game thread on futexes 120 times per second (46% of all game-thread blocks).
// ---------------------------------------------------------------------------
static DURING_PHYSX_ORIG: AtomicUsize = AtomicUsize::new(0);

extern "C" fn during_physx_execute_tick(this: usize, delta: f32, tick_type: i32, thread: i32, completion: usize) {
    let original: extern "C" fn(usize, f32, i32, i32, usize) =
        unsafe { std::mem::transmute(DURING_PHYSX_ORIG.load(Ordering::Relaxed)) };
    IN_DURING_PHYSX_TICK.with(|c| c.set(true));
    original(this, delta, tick_type, thread, completion);
    IN_DURING_PHYSX_TICK.with(|c| c.set(false));
}

// ---------------------------------------------------------------------------
// 5. UClass::FindFunctionByName (0x1cd57b0)
// UE4.5 walks this->FuncMap, this->Interfaces, and every SuperStruct's FuncMap+Interfaces
// on every call (2% self + ~1.5% callees). Flattening (UClass*, FName) -> UFunction*
// after startup (GFrameCounter >= 10) turns 8-15 hash lookups into one O(1) wait-free read.
// ---------------------------------------------------------------------------
static FIND_FUNC_ORIG: AtomicUsize = AtomicUsize::new(0);

const FF_ARENA_CAP: usize = 1 << 14; // 16,384 distinct (UClass*, FName) pairs (384 KB)
const FF_TABLE_SLOTS: usize = 1 << 15; // 32,768 slots (128 KB, L2-resident)
const FF_TABLE_MASK: usize = FF_TABLE_SLOTS - 1;
const FF_MAX_PROBE: usize = 32;

#[derive(Clone, Copy)]
struct FuncEntry {
    class: usize,
    fname: u64,
    func: usize,
}

struct FuncDispatchTable {
    slots: Box<[AtomicU32]>, // 0 = empty, i+1 = index into arena
    arena: Box<[std::cell::UnsafeCell<FuncEntry>]>,
    count: AtomicU32,
    insert_lock: Mutex<()>,
}
unsafe impl Sync for FuncDispatchTable {}

static FUNC_TABLE: std::sync::OnceLock<FuncDispatchTable> = std::sync::OnceLock::new();

impl FuncDispatchTable {
    fn get() -> &'static Self {
        FUNC_TABLE.get_or_init(|| {
            let slots: Vec<AtomicU32> = (0..FF_TABLE_SLOTS).map(|_| AtomicU32::new(0)).collect();
            let arena: Vec<_> = (0..FF_ARENA_CAP)
                .map(|_| std::cell::UnsafeCell::new(FuncEntry { class: 0, fname: 0, func: 0 }))
                .collect();
            FuncDispatchTable {
                slots: slots.into_boxed_slice(),
                arena: arena.into_boxed_slice(),
                count: AtomicU32::new(0),
                insert_lock: Mutex::new(()),
            }
        })
    }

    #[inline]
    fn hash(class: usize, fname: u64) -> usize {
        let mut h = (class as u64).wrapping_mul(0x9e3779b97f4a7c15) ^ fname.wrapping_mul(0xbf58476d1ce4e5b9);
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58476d1ce4e5b9);
        h ^= h >> 27;
        h as usize
    }

    #[inline]
    fn lookup(&self, class: usize, fname: u64) -> Option<usize> {
        let h = Self::hash(class, fname);
        for step in 0..FF_MAX_PROBE {
            let idx = self.slots[(h + step) & FF_TABLE_MASK].load(Ordering::Acquire);
            if idx == 0 {
                return None;
            }
            let e = unsafe { *self.arena[(idx - 1) as usize].get() };
            if e.class == class && e.fname == fname {
                return Some(e.func);
            }
        }
        None
    }

    #[cold]
    fn insert(&self, class: usize, fname: u64, func: usize) {
        let _g = self.insert_lock.lock().unwrap();
        let h = Self::hash(class, fname);
        for step in 0..FF_MAX_PROBE {
            let slot = &self.slots[(h + step) & FF_TABLE_MASK];
            let idx = slot.load(Ordering::Relaxed);
            if idx == 0 {
                let n = self.count.load(Ordering::Relaxed) as usize;
                if n >= FF_ARENA_CAP {
                    return;
                }
                unsafe { *self.arena[n].get() = FuncEntry { class, fname, func } };
                self.count.store((n + 1) as u32, Ordering::Relaxed);
                slot.store((n + 1) as u32, Ordering::Release);
                return;
            }
            let e = unsafe { *self.arena[(idx - 1) as usize].get() };
            if e.class == class && e.fname == fname {
                return;
            }
        }
    }
}

extern "C" fn find_function_by_name(class: usize, fname: u64, include_super: i32) -> usize {
    let original: extern "C" fn(usize, u64, i32) -> usize =
        unsafe { std::mem::transmute(FIND_FUNC_ORIG.load(Ordering::Relaxed)) };
    if !active(BIT_FIND_FUNC) || include_super == 0 || class == 0 || gframe_counter() < 10 {
        return original(class, fname, include_super);
    }
    let tbl = FuncDispatchTable::get();
    if let Some(f) = tbl.lookup(class, fname) {
        return f;
    }
    let f = original(class, fname, include_super);
    tbl.insert(class, fname, f);
    f
}

// ---------------------------------------------------------------------------
// 6. FTickTaskManager Direct Tick Execution
// Bypasses TGraphTask/FGraphEvent/mfence/lock-xadd/pthread_getspecific overhead (~25% of
// UWorld::Tick) for game-thread-only FTickFunctions with no prerequisites and no
// dependants, executing them directly in RunTickGroup in their exact TickGroup.
// ---------------------------------------------------------------------------
const TICK_MANAGER_ADDR: usize = 0x5996c08;
const QUEUE_TICK_FN_ADDR: usize = 0x2919f90;
const SEQUENCER_START_FRAME_ADDR: usize = 0x2971750;
const FILL_LEVEL_LIST_ADDR: usize = 0x2970f30;
const DESTROY_GRAPH_EVENT_ADDR: usize = 0x1af57a0;
const WEAK_PTR_IS_VALID_ADDR: usize = 0x1d56a30;

#[inline]
unsafe fn weak_ptr_is_valid(weak: *const u8) -> bool {
    let f: extern "C" fn(*const u8, u8, u8) -> u8 = unsafe { std::mem::transmute(WEAK_PTR_IS_VALID_ADDR) };
    f(weak, 1, 0) != 0
}

#[inline]
unsafe fn release_graph_event(ev: usize) {
    if ev == 0 {
        return;
    }
    let rc = unsafe { &*((ev + 0x38) as *const AtomicI32) };
    if rc.fetch_sub(1, Ordering::AcqRel) == 1 {
        let destroy: extern "C" fn(usize) = unsafe { std::mem::transmute(DESTROY_GRAPH_EVENT_ADDR) };
        destroy(ev);
    }
}

static START_FRAME_ORIG: AtomicUsize = AtomicUsize::new(0);
static QUEUE_ALL_TICKS_ORIG: AtomicUsize = AtomicUsize::new(0);
static RUN_TICK_GROUP_ORIG: AtomicUsize = AtomicUsize::new(0);
static END_FRAME_ORIG: AtomicUsize = AtomicUsize::new(0);
static REMOVE_TICK_FN_ORIG: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct TickFunction {
    vtable: *const usize,
    tick_group: u8,         // +0x08
    flags_09: u8,           // +0x09 (bit 4 = bRunOnAnyThread, bit 7 = bRegistered)
    flags_0a: u8,           // +0x0a (bit 0 = bTickEnabled)
    _pad0b: u8,             // +0x0b
    visited_frame: i32,     // +0x0c
    queued_frame: i32,      // +0x10
    actual_tick_group: u8,  // +0x14
    _pad15: [u8; 3],        // +0x15
    completion: usize,      // +0x18
    prereq_data: *const u8, // +0x20 (each FTickPrerequisite is 16 bytes, TargetTickFunction at +8)
    prereq_num: i32,        // +0x28
    prereq_max: i32,        // +0x2c
    enable_parent: *const TickFunction, // +0x30
    tick_task_level: usize, // +0x38
}

struct DirectTick {
    func: *mut TickFunction,
    delta: f32,
    tick_type: i32,
}

/// Fast open-addressing pointer set (no SipHash) for per-frame prerequisite tracking.
struct FastPtrSet {
    slots: Vec<usize>,
    used: Vec<usize>,
    mask: usize,
}

impl FastPtrSet {
    fn new(cap_pow2: usize) -> Self {
        let cap = cap_pow2.next_power_of_two().max(64);
        Self { slots: vec![0; cap], used: Vec::with_capacity(256), mask: cap - 1 }
    }

    #[inline]
    fn hash(k: usize) -> usize {
        (k >> 4).wrapping_mul(0x9e3779b97f4a7c15) >> 32
    }

    #[inline]
    fn clear(&mut self) {
        for &idx in &self.used {
            self.slots[idx] = 0;
        }
        self.used.clear();
    }

    #[inline]
    fn grow(&mut self) {
        let new_len = self.slots.len() * 2;
        let old = std::mem::replace(&mut self.slots, vec![0; new_len]);
        self.mask = self.slots.len() - 1;
        self.used.clear();
        for k in old {
            if k != 0 {
                self.insert(k);
            }
        }
    }

    #[inline]
    fn insert(&mut self, k: usize) {
        if k == 0 {
            return;
        }
        if self.used.len() * 2 >= self.slots.len() {
            self.grow();
        }
        let mut idx = Self::hash(k) & self.mask;
        loop {
            let cur = self.slots[idx];
            if cur == 0 {
                self.slots[idx] = k;
                self.used.push(idx);
                return;
            }
            if cur == k {
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    fn contains(&self, k: usize) -> bool {
        if self.used.is_empty() || k == 0 {
            return false;
        }
        let mut idx = Self::hash(k) & self.mask;
        loop {
            let cur = self.slots[idx];
            if cur == 0 {
                return false;
            }
            if cur == k {
                return true;
            }
            idx = (idx + 1) & self.mask;
        }
    }
}

/// Fast open-addressing pointer -> u32 map (zero allocations per frame) for topological tick planning.
struct FastPtrMap {
    keys: Vec<usize>,
    vals: Vec<u32>,
    used: Vec<usize>,
    mask: usize,
}

impl FastPtrMap {
    fn new(cap_pow2: usize) -> Self {
        let cap = cap_pow2.next_power_of_two().max(256);
        Self { keys: vec![0; cap], vals: vec![0; cap], used: Vec::with_capacity(512), mask: cap - 1 }
    }

    #[inline]
    fn hash(k: usize) -> usize {
        (k >> 4).wrapping_mul(0x9e3779b97f4a7c15) >> 32
    }

    #[inline]
    fn clear(&mut self) {
        for &idx in &self.used {
            self.keys[idx] = 0;
        }
        self.used.clear();
    }

    #[inline]
    fn grow(&mut self) {
        let new_len = self.keys.len() * 2;
        let old_k = std::mem::replace(&mut self.keys, vec![0; new_len]);
        let old_v = std::mem::replace(&mut self.vals, vec![0; new_len]);
        self.mask = self.keys.len() - 1;
        self.used.clear();
        for (k, v) in old_k.into_iter().zip(old_v) {
            if k != 0 {
                self.insert(k, v);
            }
        }
    }

    #[inline]
    fn insert(&mut self, k: usize, v: u32) {
        if k == 0 {
            return;
        }
        if self.used.len() * 2 >= self.keys.len() {
            self.grow();
        }
        let mut idx = Self::hash(k) & self.mask;
        loop {
            let cur = self.keys[idx];
            if cur == 0 {
                self.keys[idx] = k;
                self.vals[idx] = v;
                self.used.push(idx);
                return;
            }
            if cur == k {
                self.vals[idx] = v;
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    fn get(&self, k: usize) -> Option<u32> {
        if self.used.is_empty() || k == 0 {
            return None;
        }
        let mut idx = Self::hash(k) & self.mask;
        loop {
            let cur = self.keys[idx];
            if cur == 0 {
                return None;
            }
            if cur == k {
                return Some(self.vals[idx]);
            }
            idx = (idx + 1) & self.mask;
        }
    }
}

const NO_EDGE: u32 = u32::MAX;

struct TopoNode {
    tf: *mut TickFunction,
    level: usize,
    delta: f32,
    tick_type: i32,
    actual_tg: u8,
    must_tg: bool,
    indeg: u32,
    out_head: u32,
    in_head: u32,
}

#[derive(Clone, Copy)]
struct ActiveTick {
    tf: *mut TickFunction,
    level: usize,
    delta: f32,
    tick_type: i32,
}

static REMOVED_COUNT: AtomicUsize = AtomicUsize::new(0);

struct DirectTickState {
    frame: u64,
    in_frame: bool,
    topo_done: bool,
    depended_on: FastPtrSet,
    removed: Vec<usize>,
    groups: [Vec<DirectTick>; 6],
    fast_scratch: Vec<*mut TickFunction>,
    fallback_scratch: Vec<*mut TickFunction>,
    // Topological direct-dispatch scratch (reused every frame, zero per-frame allocs).
    active_ticks: Vec<ActiveTick>,
    node_map: FastPtrMap,
    nodes: Vec<TopoNode>,
    out_to: Vec<u32>,
    out_next: Vec<u32>,
    in_to: Vec<u32>,
    in_next: Vec<u32>,
    queue: Vec<u32>,
    topo_fallback: Vec<(*mut TickFunction, usize)>,
}

impl DirectTickState {
    fn new() -> Self {
        Self {
            frame: u64::MAX,
            in_frame: false,
            topo_done: false,
            depended_on: FastPtrSet::new(1024),
            removed: Vec::with_capacity(32),
            groups: Default::default(),
            fast_scratch: Vec::with_capacity(2048),
            fallback_scratch: Vec::with_capacity(256),
            active_ticks: Vec::with_capacity(4096),
            node_map: FastPtrMap::new(1024),
            nodes: Vec::with_capacity(512),
            out_to: Vec::with_capacity(512),
            out_next: Vec::with_capacity(512),
            in_to: Vec::with_capacity(512),
            in_next: Vec::with_capacity(512),
            queue: Vec::with_capacity(512),
            topo_fallback: Vec::with_capacity(256),
        }
    }
}

thread_local! {
    static DIRECT_STATE: RefCell<DirectTickState> = RefCell::new(DirectTickState::new());
}

/// Fast bit-scan iteration over a `TSet<FTickFunction*>` at `tset_addr`.
#[inline]
unsafe fn for_each_tset_ptr(tset_addr: usize, mut f: impl FnMut(*mut TickFunction)) {
    let data = unsafe { *(tset_addr as *const *const usize) };
    let arr_num = unsafe { *((tset_addr + 8) as *const i32) };
    let num_bits = unsafe { *((tset_addr + 0x28) as *const i32) };
    if data.is_null() || arr_num <= 0 || num_bits <= 0 {
        return;
    }
    let limit = arr_num.min(num_bits) as usize;
    let sec_ptr = unsafe { *((tset_addr + 0x20) as *const *const u32) };
    let words_ptr = if sec_ptr.is_null() { (tset_addr + 0x10) as *const u32 } else { sec_ptr };
    let nwords = (limit + 31) >> 5;
    for w in 0..nwords {
        let mut bits = unsafe { *words_ptr.add(w) };
        let base = w << 5;
        while bits != 0 {
            let tz = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let idx = base + tz;
            if idx < limit {
                // Each TSetElement<FTickFunction*> is 16 bytes (2 usizes), pointer at +0.
                let ptr = unsafe { *data.add(idx * 2) } as *mut TickFunction;
                if !ptr.is_null() {
                    f(ptr);
                }
            }
        }
    }
}

/// Replaces FTickTaskManager::StartFrame's two `TSet<FTickFunction*>` deep copies
/// (FastPathTickFunctions +0x58 and FastPathTickAfterFunctions +0xa8, 240 malloc+copy+free/s)
/// with a reused thread-local Vec + fast bit-scan iteration.
extern "C" fn start_frame(mgr: usize, world: usize, delta: f32, tick_type: i32) {
    let original: extern "C" fn(usize, usize, f32, i32) =
        unsafe { std::mem::transmute(START_FRAME_ORIG.load(Ordering::Relaxed)) };
    if !active(BIT_FAST_STARTFRAME) {
        original(mgr, world, delta, tick_type);
        return;
    }
    let seq_start: extern "C" fn(usize) = unsafe { std::mem::transmute(SEQUENCER_START_FRAME_ADDR) };
    let fill_levels: extern "C" fn(usize) = unsafe { std::mem::transmute(FILL_LEVEL_LIST_ADDR) };
    unsafe {
        *((mgr + 0x10) as *mut usize) = world;
        *((mgr + 0x38) as *mut f32) = delta;
        *((mgr + 0x3c) as *mut i32) = tick_type;
        *((mgr + 0x40) as *mut i32) = 0; // TG_PrePhysics
        *((mgr + 0x44) as *mut i32) = 2; // ENamedThreads::GameThread
        *((mgr + 0x48) as *mut u8) = 1; // bTickNewlySpawned
        let seq = *((mgr + 0x08) as *const usize);
        seq_start(seq);
        fill_levels(mgr);
    }
    let ll_data = unsafe { *((mgr + 0x18) as *const *const usize) };
    let ll_num = unsafe { *((mgr + 0x20) as *const i32) };
    if ll_data.is_null() || ll_num <= 0 {
        return;
    }
    let frame = gframe_counter();
    DIRECT_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.in_frame = true;
        st.removed.clear();
    });
    REMOVED_COUNT.store(0, Ordering::Relaxed);
    for li in 0..(ll_num as usize) {
        let lvl = unsafe { *ll_data.add(li) };
        unsafe {
            *((lvl + 0x1e8) as *mut f32) = delta;
            *((lvl + 0x1ec) as *mut i32) = tick_type;
            *((lvl + 0x1f0) as *mut i32) = 0;
            *((lvl + 0x1f4) as *mut i32) = 2;
            *((lvl + 0x1f8) as *mut u8) = 1;
        }
    }
    for li in 0..(ll_num as usize) {
        let lvl = unsafe { *ll_data.add(li) };
        queue_all_ticks(lvl);
    }
    // Execute FastPathTickFunctions (+0x58) and FastPathTickAfterFunctions (+0xa8) per level
    // without allocating/cloning a TSet twice per tick.
    for li in 0..(ll_num as usize) {
        let lvl = unsafe { *ll_data.add(li) };
        for set_off in [0x58usize, 0xa8usize] {
            let batch = DIRECT_STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                let mut v = std::mem::take(&mut st.fast_scratch);
                v.clear();
                unsafe {
                    for_each_tset_ptr(lvl + set_off, |tf| v.push(tf));
                }
                v
            });
            for &tf in &batch {
                if REMOVED_COUNT.load(Ordering::Relaxed) != 0
                    && DIRECT_STATE.with(|cell| cell.borrow().removed.contains(&(tf as usize)))
                {
                    continue;
                }
                unsafe {
                    let r = &mut *tf;
                    if (r.flags_0a & 1) == 0 || (r.flags_09 & 0x80) == 0 {
                        continue;
                    }
                    r.visited_frame = frame as i32;
                    r.queued_frame = frame as i32;
                    let prev_comp = r.completion;
                    if prev_comp != 0 {
                        r.completion = 0;
                        release_graph_event(prev_comp);
                    }
                    let exec_ptr = *r.vtable.add(2);
                    let exec: extern "C" fn(*mut TickFunction, f32, i32, i32, *const usize) = std::mem::transmute(exec_ptr);
                    let empty_event: usize = 0;
                    exec(tf, delta, tick_type, 2, &empty_event);
                    if empty_event != 0 {
                        release_graph_event(empty_event);
                    }
                }
            }
            DIRECT_STATE.with(|cell| {
                cell.borrow_mut().fast_scratch = batch;
            });
        }
    }
}

extern "C" fn queue_all_ticks(level: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(QUEUE_ALL_TICKS_ORIG.load(Ordering::Relaxed)) };
    if !active(BIT_DIRECT_TICK) {
        original(level);
        return;
    }
    let queue_one: extern "C" fn(*mut TickFunction, usize) = unsafe { std::mem::transmute(QUEUE_TICK_FN_ADDR) };
    let frame = gframe_counter();

    if active(BIT_TOPO_TICK) {
        let fallback = DIRECT_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.frame == frame && st.topo_done {
                return None;
            }
            st.frame = frame;
            st.in_frame = true;
            st.topo_done = true;
            st.removed.clear();
            REMOVED_COUNT.store(0, Ordering::Relaxed);
            for g in &mut st.groups {
                g.clear();
            }
            st.depended_on.clear();
            st.active_ticks.clear();
            st.node_map.clear();
            st.nodes.clear();
            st.out_to.clear();
            st.out_next.clear();
            st.in_to.clear();
            st.in_next.clear();
            st.queue.clear();
            let mut fb = std::mem::take(&mut st.topo_fallback);
            fb.clear();

            // Pass 1: collect enabled ticks sequentially into active_ticks and mark only
            // prerequisite targets in L1-resident depended_on (avoids hashing 95% independent ticks).
            let ll_data = unsafe { *((TICK_MANAGER_ADDR + 0x18) as *const *const usize) };
            let ll_num = unsafe { *((TICK_MANAGER_ADDR + 0x20) as *const i32) };
            if !ll_data.is_null() && ll_num > 0 {
                for li in 0..(ll_num as usize) {
                    let lvl = unsafe { *ll_data.add(li) };
                    if lvl == 0 {
                        continue;
                    }
                    let delta = unsafe { *((lvl + 0x1e8) as *const f32) };
                    let tick_type = unsafe { *((lvl + 0x1ec) as *const i32) };
                    unsafe {
                        for_each_tset_ptr(lvl + 0x08, |tf| {
                            if (*tf).visited_frame as u64 == frame {
                                return;
                            }
                            if ((*tf).flags_0a & 1) == 0 {
                                (*tf).visited_frame = frame as i32;
                                return;
                            }
                            let parent = (*tf).enable_parent;
                            if !parent.is_null() && ((*parent).flags_0a & 1) == 0 {
                                (*tf).visited_frame = frame as i32;
                                return;
                            }
                            let pnum = (*tf).prereq_num;
                            let pdata = (*tf).prereq_data;
                            if pnum > 0 && !pdata.is_null() {
                                for pi in 0..(pnum as usize) {
                                    let target = *(pdata.add(pi * 16 + 8) as *const usize);
                                    if target != 0 {
                                        st.depended_on.insert(target);
                                    }
                                }
                            }
                            st.active_ticks.push(ActiveTick { tf, level: lvl, delta, tick_type });
                        });
                    }
                }
            }

            // Pass 1b: independent ticks (no prereqs and not depended on) go straight to
            // direct dispatch or TaskGraph fallback without ever touching node_map/Kahn.
            let active_len = st.active_ticks.len();
            for ai in 0..active_len {
                let item = unsafe { *st.active_ticks.get_unchecked(ai) };
                let tf = item.tf;
                let has_prereqs = unsafe { (*tf).prereq_num > 0 };
                let tg = unsafe { (*tf).tick_group };
                let must_tg = unsafe { ((*tf).flags_09 & 0x10) != 0 } || !matches!(tg, 0 | 2 | 4 | 5);
                if !has_prereqs && !st.depended_on.contains(tf as usize) {
                    if !must_tg {
                        unsafe {
                            (*tf).visited_frame = frame as i32;
                            (*tf).queued_frame = frame as i32;
                            (*tf).actual_tick_group = tg;
                        }
                        st.groups[tg as usize].push(DirectTick { func: tf, delta: item.delta, tick_type: item.tick_type });
                    } else {
                        fb.push((tf, item.level));
                    }
                } else {
                    let idx = st.nodes.len() as u32;
                    st.node_map.insert(tf as usize, idx);
                    st.nodes.push(TopoNode {
                        tf,
                        level: item.level,
                        delta: item.delta,
                        tick_type: item.tick_type,
                        actual_tg: tg,
                        must_tg,
                        indeg: 0,
                        out_head: NO_EDGE,
                        in_head: NO_EDGE,
                    });
                }
            }

            // Pass 2: build prerequisite edges (prereq -> dependent) and mark external prereqs as must_tg.
            let n = st.nodes.len();
            for i in 0..n {
                let tf = st.nodes[i].tf;
                let pnum = unsafe { (*tf).prereq_num };
                let pdata = unsafe { (*tf).prereq_data };
                if pnum <= 0 || pdata.is_null() {
                    continue;
                }
                for pi in 0..(pnum as usize) {
                    let entry = unsafe { pdata.add(pi * 16) };
                    if !unsafe { weak_ptr_is_valid(entry) } {
                        continue;
                    }
                    let target = unsafe { *(entry.add(8) as *const *mut TickFunction) };
                    if target.is_null() || unsafe { ((*target).flags_09 & 0x80) == 0 } {
                        continue;
                    }
                    if let Some(p_idx) = st.node_map.get(target as usize) {
                        if p_idx == i as u32 {
                            continue;
                        }
                        let p = p_idx as usize;
                        // Edge p -> i (prereq -> dependent)
                        let oe = st.out_to.len() as u32;
                        let prev_out = st.nodes[p].out_head;
                        st.out_to.push(i as u32);
                        st.out_next.push(prev_out);
                        st.nodes[p].out_head = oe;

                        let ie = st.in_to.len() as u32;
                        let prev_in = st.nodes[i].in_head;
                        st.in_to.push(p_idx);
                        st.in_next.push(prev_in);
                        st.nodes[i].in_head = ie;
                        st.nodes[i].indeg += 1;
                    } else {
                        // Prereq is registered outside AllEnabledTickFunctions; if enabled, fall back to TaskGraph.
                        let enabled = unsafe {
                            ((*target).flags_0a & 1) != 0
                                && ((*target).enable_parent.is_null() || ((*(*target).enable_parent).flags_0a & 1) != 0)
                        };
                        if enabled {
                            st.nodes[i].must_tg = true;
                        }
                    }
                }
            }

            // Pass 3: flood-fill must_tg across undirected edges so zero edges cross between
            // direct-dispatched ticks and FTaskGraph ticks.
            for i in 0..n {
                if st.nodes[i].must_tg {
                    st.queue.push(i as u32);
                }
            }
            let mut qh = 0;
            while qh < st.queue.len() {
                let u = st.queue[qh] as usize;
                qh += 1;
                let mut e = st.nodes[u].out_head;
                while e != NO_EDGE {
                    let v = st.out_to[e as usize] as usize;
                    if !st.nodes[v].must_tg {
                        st.nodes[v].must_tg = true;
                        st.queue.push(v as u32);
                    }
                    e = st.out_next[e as usize];
                }
                let mut e = st.nodes[u].in_head;
                while e != NO_EDGE {
                    let v = st.in_to[e as usize] as usize;
                    if !st.nodes[v].must_tg {
                        st.nodes[v].must_tg = true;
                        st.queue.push(v as u32);
                    }
                    e = st.in_next[e as usize];
                }
            }

            // Pass 4: Kahn topological sort on all !must_tg nodes, propagating actual_tick_group.
            st.queue.clear();
            for i in 0..n {
                if !st.nodes[i].must_tg && st.nodes[i].indeg == 0 {
                    st.queue.push(i as u32);
                }
            }
            let mut qh = 0;
            while qh < st.queue.len() {
                let u = st.queue[qh] as usize;
                qh += 1;
                let tf = st.nodes[u].tf;
                let tg = st.nodes[u].actual_tg;
                let delta = st.nodes[u].delta;
                let tick_type = st.nodes[u].tick_type;
                unsafe {
                    (*tf).visited_frame = frame as i32;
                    (*tf).queued_frame = frame as i32;
                    (*tf).actual_tick_group = tg;
                }
                st.groups[tg as usize].push(DirectTick { func: tf, delta, tick_type });
                let mut e = st.nodes[u].out_head;
                while e != NO_EDGE {
                    let v = st.out_to[e as usize] as usize;
                    if !st.nodes[v].must_tg {
                        if st.nodes[v].actual_tg < tg {
                            st.nodes[v].actual_tg = tg;
                        }
                        st.nodes[v].indeg -= 1;
                        if st.nodes[v].indeg == 0 {
                            st.queue.push(v as u32);
                        }
                    }
                    e = st.out_next[e as usize];
                }
            }

            // Pass 5: queue all must_tg nodes (and any cycle nodes) through FTaskGraph.
            for i in 0..n {
                if st.nodes[i].must_tg || st.nodes[i].indeg != 0 {
                    fb.push((st.nodes[i].tf, st.nodes[i].level));
                }
            }
            Some(fb)
        });
        if let Some(fb) = fallback {
            for &(tf, lvl) in &fb {
                queue_one(tf, lvl + 0x1e8);
            }
            DIRECT_STATE.with(|cell| {
                cell.borrow_mut().topo_fallback = fb;
            });
        }
        return;
    }

    let context_ptr = level + 0x1e8;
    let delta = unsafe { *(context_ptr as *const f32) };
    let tick_type = unsafe { *((context_ptr + 4) as *const i32) };

    DIRECT_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.frame != frame {
            st.frame = frame;
            st.in_frame = true;
            st.topo_done = false;
            st.depended_on.clear();
            st.removed.clear();
            REMOVED_COUNT.store(0, Ordering::Relaxed);
            for g in &mut st.groups {
                g.clear();
            }
            // Scan all levels in FTickTaskManager::LevelList once per frame to collect
            // every FTickFunction* referenced as a prerequisite anywhere.
            let ll_data = unsafe { *((TICK_MANAGER_ADDR + 0x18) as *const *const usize) };
            let ll_num = unsafe { *((TICK_MANAGER_ADDR + 0x20) as *const i32) };
            if !ll_data.is_null() && ll_num > 0 {
                for li in 0..(ll_num as usize) {
                    let lvl = unsafe { *ll_data.add(li) };
                    if lvl == 0 {
                        continue;
                    }
                    unsafe {
                        for_each_tset_ptr(lvl + 0x08, |tf| {
                            let pnum = (*tf).prereq_num;
                            let pdata = (*tf).prereq_data;
                            if pnum > 0 && !pdata.is_null() {
                                for pi in 0..(pnum as usize) {
                                    let target = *(pdata.add(pi * 16 + 8) as *const usize);
                                    if target != 0 {
                                        st.depended_on.insert(target);
                                    }
                                }
                            }
                        });
                    }
                }
            }
        }

        // Partition this level's AllEnabledTickFunctions: direct game-thread vs FTaskGraph.
        let mut fallback = std::mem::take(&mut st.fallback_scratch);
        fallback.clear();
        unsafe {
            for_each_tset_ptr(level + 0x08, |tf| {
                if (*tf).visited_frame as u64 == frame {
                    return;
                }
                if ((*tf).flags_0a & 1) == 0 {
                    (*tf).visited_frame = frame as i32;
                    return;
                }
                let parent = (*tf).enable_parent;
                if !parent.is_null() && ((*parent).flags_0a & 1) == 0 {
                    (*tf).visited_frame = frame as i32;
                    return;
                }
                let tg = (*tf).tick_group;
                let can_direct = ((*tf).flags_09 & 0x10) == 0 // !bRunOnAnyThread
                    && (*tf).prereq_num <= 0
                    && matches!(tg, 0 | 2 | 4 | 5)
                    && !st.depended_on.contains(tf as usize);
                if can_direct {
                    (*tf).visited_frame = frame as i32;
                    (*tf).queued_frame = frame as i32;
                    (*tf).actual_tick_group = tg;
                    st.groups[tg as usize].push(DirectTick { func: tf, delta, tick_type });
                } else {
                    fallback.push(tf);
                }
            });
        }
        drop(st);
        for &tf in &fallback {
            queue_one(tf, context_ptr);
        }
        cell.borrow_mut().fallback_scratch = fallback;
    });
}

extern "C" fn run_tick_group(mgr: usize, group: i32, block: u8) {
    let original: extern "C" fn(usize, i32, u8) = unsafe { std::mem::transmute(RUN_TICK_GROUP_ORIG.load(Ordering::Relaxed)) };
    if (0..6).contains(&group) {
        let mut batch = DIRECT_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            std::mem::take(&mut st.groups[group as usize])
        });
        for item in &batch {
            if REMOVED_COUNT.load(Ordering::Relaxed) != 0
                && DIRECT_STATE.with(|cell| cell.borrow().removed.contains(&(item.func as usize)))
            {
                continue;
            }
            unsafe {
                let tf = &mut *item.func;
                if (tf.flags_0a & 1) == 0 || (tf.flags_09 & 0x80) == 0 {
                    continue;
                }
                if !tf.enable_parent.is_null() && ((*tf.enable_parent).flags_0a & 1) == 0 {
                    continue;
                }
                let prev_comp = tf.completion;
                if prev_comp != 0 {
                    tf.completion = 0;
                    release_graph_event(prev_comp);
                }
                let exec_ptr = *tf.vtable.add(2);
                let exec: extern "C" fn(*mut TickFunction, f32, i32, i32, *const usize) = std::mem::transmute(exec_ptr);
                let empty_event: usize = 0;
                exec(item.func, item.delta, item.tick_type, 2 /* GameThread */, &empty_event);
                if empty_event != 0 {
                    release_graph_event(empty_event);
                }
            }
        }
        batch.clear();
        DIRECT_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.groups[group as usize].is_empty() {
                st.groups[group as usize] = batch;
            }
        });
    }
    original(mgr, group, block);
}

extern "C" fn end_frame(mgr: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(END_FRAME_ORIG.load(Ordering::Relaxed)) };
    DIRECT_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.in_frame = false;
        st.topo_done = false;
        for g in &mut st.groups {
            g.clear();
        }
        st.removed.clear();
    });
    REMOVED_COUNT.store(0, Ordering::Relaxed);
    original(mgr);
}

extern "C" fn remove_tick_function(level: usize, tf: usize) {
    let original: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(REMOVE_TICK_FN_ORIG.load(Ordering::Relaxed)) };
    DIRECT_STATE.with(|cell| {
        if let Ok(mut st) = cell.try_borrow_mut() {
            if st.in_frame {
                st.removed.push(tf);
                REMOVED_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        }
    });
    original(level, tf);
}

// ---------------------------------------------------------------------------
// 7. Pause SetTimerForNextTick (rate == 0) Blueprint busy-loops on stasised actors
// AActor::Stasis only clears looping timers (InternalClearAllLoopingTimers), so
// non-looping SetTimerForNextTick chains on stasised creatures (e.g. Ichthyornis,
// Thylacoleo, Megalania) keep running the full Blueprint VM 120x/s forever (~57% of
// UWorld::Tick). We park dynamic next-tick timers whose target is a stasised AActor
// (bStasised at +0x88 bit 0x40) and re-queue them on the exact tick it leaves stasis.
// ---------------------------------------------------------------------------
const WEAK_PTR_GET_ADDR: usize = 0x1d56c00;
const ACTOR_STASIS_OFF: usize = 0x88;
const ACTOR_STASIS_BIT: u8 = 0x40;

#[repr(C)]
#[derive(Clone, Copy)]
struct WeakObjectPtr {
    object_index: i32,
    serial_number: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TimerUnifiedDelegate {
    func_delegate: usize, // +0x00 (null for dynamic BP delegates)
    weak: WeakObjectPtr,  // +0x08
    func_name: u64,       // +0x10 (FName)
    quick_cache: usize,   // +0x18
}

struct ParkedNextTick {
    mgr: usize,
    del: TimerUnifiedDelegate,
    allow_dup: u8,
}

struct StasisTimerState {
    parked: Vec<ParkedNextTick>,
    is_actor_cache: HashMap<usize, bool>,
}

impl StasisTimerState {
    fn new() -> Self {
        Self { parked: Vec::with_capacity(256), is_actor_cache: HashMap::with_capacity(512) }
    }

    fn is_actor(&mut self, obj: usize) -> bool {
        if obj == 0 {
            return false;
        }
        let cls = unsafe { *((obj + 0x10) as *const usize) };
        if cls == 0 {
            return false;
        }
        if let Some(&res) = self.is_actor_cache.get(&cls) {
            return res;
        }
        let mut cur = cls;
        let mut found = false;
        for _ in 0..32 {
            if cur == 0 {
                break;
            }
            let name_idx = unsafe { *((cur + 0x18) as *const i32) };
            if fname_eq_ascii(name_idx, b"Actor") {
                found = true;
                break;
            }
            cur = unsafe { *((cur + 0x30) as *const usize) }; // UStruct::SuperStruct
        }
        self.is_actor_cache.insert(cls, found);
        found
    }
}

fn fname_eq_ascii(name_idx: i32, target: &[u8]) -> bool {
    if name_idx < 0 {
        return false;
    }
    let Some(names) = FNameIndex::names_array() else { return false };
    let ci = (name_idx as usize) >> 14;
    let ei = (name_idx as usize) & 0x3fff;
    if ci >= 256 {
        return false;
    }
    let chunk = names.chunks[ci];
    if chunk.is_null() {
        return false;
    }
    let entry = unsafe { *chunk.add(ei) };
    if entry.is_null() {
        return false;
    }
    let is_wide = unsafe { ((*entry).index & 1) != 0 };
    if is_wide {
        let p = unsafe { (*entry).wide_ptr() };
        for (i, &b) in target.iter().enumerate() {
            if unsafe { *p.add(i) } != b as u32 {
                return false;
            }
        }
        unsafe { *p.add(target.len()) == 0 }
    } else {
        let p = unsafe { (*entry).ansi_ptr() };
        for (i, &b) in target.iter().enumerate() {
            if unsafe { *p.add(i) } != b {
                return false;
            }
        }
        unsafe { *p.add(target.len()) == 0 }
    }
}

#[inline]
unsafe fn weak_ptr_get(weak: *const WeakObjectPtr) -> usize {
    let f: extern "C" fn(*const WeakObjectPtr) -> usize = unsafe { std::mem::transmute(WEAK_PTR_GET_ADDR) };
    f(weak)
}

#[inline]
unsafe fn actor_is_stasised(actor: usize) -> bool {
    (unsafe { *((actor + ACTOR_STASIS_OFF) as *const u8) } & ACTOR_STASIS_BIT) != 0
}

static SET_NEXT_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
static TIMER_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
static PARKED_TIMER_COUNT: AtomicUsize = AtomicUsize::new(0);
static STASIS_TIMERS: std::sync::OnceLock<Mutex<StasisTimerState>> = std::sync::OnceLock::new();

fn stasis_timers() -> &'static Mutex<StasisTimerState> {
    STASIS_TIMERS.get_or_init(|| Mutex::new(StasisTimerState::new()))
}

extern "C" fn set_timer_for_next_tick(mgr: usize, del_ptr: *const TimerUnifiedDelegate, allow_dup: u8) {
    let original: extern "C" fn(usize, *const TimerUnifiedDelegate, u8) =
        unsafe { std::mem::transmute(SET_NEXT_TICK_ORIG.load(Ordering::Relaxed)) };
    if active(BIT_STASIS_TIMERS) && !del_ptr.is_null() {
        let del = unsafe { *del_ptr };
        if del.func_delegate == 0 && del.weak.object_index >= 0 {
            let obj = unsafe { weak_ptr_get(&del.weak) };
            if obj != 0 {
                let mut st = stasis_timers().lock().unwrap();
                if st.is_actor(obj) && unsafe { actor_is_stasised(obj) } {
                    if allow_dup == 0
                        && st.parked.iter().any(|p| {
                            p.mgr == mgr
                                && p.del.weak.object_index == del.weak.object_index
                                && p.del.weak.serial_number == del.weak.serial_number
                                && p.del.func_name == del.func_name
                        })
                    {
                        return;
                    }
                    st.parked.push(ParkedNextTick { mgr, del, allow_dup });
                    PARKED_TIMER_COUNT.store(st.parked.len(), Ordering::Relaxed);
                    return;
                }
            }
        }
    }
    original(mgr, del_ptr, allow_dup);
}

extern "C" fn timer_manager_tick(mgr: usize, delta: f32) {
    let original: extern "C" fn(usize, f32) =
        unsafe { std::mem::transmute(TIMER_TICK_ORIG.load(Ordering::Relaxed)) };
    if PARKED_TIMER_COUNT.load(Ordering::Relaxed) != 0 {
        let set_orig: extern "C" fn(usize, *const TimerUnifiedDelegate, u8) =
            unsafe { std::mem::transmute(SET_NEXT_TICK_ORIG.load(Ordering::Relaxed)) };
        let enabled = active(BIT_STASIS_TIMERS);
        let mut to_resume: Vec<(TimerUnifiedDelegate, u8)> = Vec::new();
        {
            let mut st = stasis_timers().lock().unwrap();
            let mut i = 0;
            while i < st.parked.len() {
                if st.parked[i].mgr != mgr {
                    i += 1;
                    continue;
                }
                let obj = unsafe { weak_ptr_get(&st.parked[i].del.weak) };
                if obj == 0 {
                    st.parked.swap_remove(i);
                    continue;
                }
                if !enabled || !unsafe { actor_is_stasised(obj) } {
                    let item = st.parked.swap_remove(i);
                    to_resume.push((item.del, item.allow_dup));
                    continue;
                }
                i += 1;
            }
            PARKED_TIMER_COUNT.store(st.parked.len(), Ordering::Relaxed);
        }
        for (del, allow_dup) in to_resume {
            set_orig(mgr, &del, allow_dup);
        }
    }
    original(mgr, delta);
}

// ---------------------------------------------------------------------------
// 8. Zero-syscall SYS_gettid across all 53 syscall@plt sites (IsInGameThread, etc.)
// UE4.5 Linux calls syscall(SYS_gettid) on every Blueprint ProcessEvent / TaskGraph
// thread check (~5.4% of total game-thread CPU in kernel do_syscall_64).
// ---------------------------------------------------------------------------
const SYSCALL_PLT_ADDR: usize = 0x6471f0;
const SYSCALL_GOT_ADDR: usize = 0x5824780;

#[unsafe(no_mangle)]
static REAL_SYSCALL_PTR: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static CACHED_TID: Cell<i64> = const { Cell::new(0) };
}

#[unsafe(no_mangle)]
extern "C" fn arkfix_fast_gettid() -> i64 {
    if !active(BIT_FAST_GETTID) {
        let real: extern "C" fn(i64) -> i64 = unsafe { std::mem::transmute(REAL_SYSCALL_PTR.load(Ordering::Relaxed)) };
        return real(libc::SYS_gettid);
    }
    CACHED_TID.with(|c| {
        let tid = c.get();
        if tid != 0 {
            return tid;
        }
        let real: extern "C" fn(i64) -> i64 = unsafe { std::mem::transmute(REAL_SYSCALL_PTR.load(Ordering::Relaxed)) };
        let t = real(libc::SYS_gettid);
        c.set(t);
        t
    })
}

std::arch::global_asm!(
    ".globl arkfix_syscall_trampoline",
    ".type arkfix_syscall_trampoline, @function",
    "arkfix_syscall_trampoline:",
    "cmp rdi, 186",
    "je 2f",
    "mov r11, qword ptr [rip + {real}@GOTPCREL]",
    "jmp qword ptr [r11]",
    "2:",
    "jmp {fast}@PLT",
    real = sym REAL_SYSCALL_PTR,
    fast = sym arkfix_fast_gettid,
);

unsafe extern "C" {
    fn arkfix_syscall_trampoline();
}

unsafe fn install_fast_gettid() -> Result<(), &'static str> {
    let plt = unsafe { std::slice::from_raw_parts(SYSCALL_PLT_ADDR as *const u8, 6) };
    if plt != [0xff, 0x25, 0x8a, 0xd5, 0x1d, 0x05] {
        return Err("syscall@plt bytes don't match this build");
    }
    let real = unsafe { libc::dlsym(libc::RTLD_NEXT, c"syscall".as_ptr()) } as usize;
    if real == 0 {
        return Err("dlsym(RTLD_NEXT, syscall) returned null");
    }
    REAL_SYSCALL_PTR.store(real, Ordering::Release);
    unsafe { *(SYSCALL_GOT_ADDR as *mut usize) = arkfix_syscall_trampoline as *const () as usize };
    Ok(())
}

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------
struct Fix {
    name: &'static str,
    addr: usize,
    prologue: Prologue,
    replacement: usize,
    original: &'static AtomicUsize,
}

fn fixes() -> [Fix; 11] {
    [
        Fix {
            name: "NumberOfCores reads the CPU topology once instead of every tick",
            addr: 0x1b7c5a0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: number_of_cores as *const () as usize,
            original: &CORES_ORIGINAL,
        },
        Fix {
            name: "FName ANSI lookup uses 1M-slot open-addressing index",
            addr: 0x1c995f0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: fname_init_ansi as *const () as usize,
            original: &FNAME_ANSI_ORIG,
        },
        Fix {
            name: "FName Wide lookup uses 64K-slot open-addressing index",
            addr: 0x1c990d0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: fname_init_wide as *const () as usize,
            original: &FNAME_WIDE_ORIG,
        },
        Fix {
            name: "DuringPhysxTick uses built-in inline FUnstasisRangeCheck (no futex barrier)",
            addr: 0x299c080,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x53]),
            replacement: during_physx_execute_tick as *const () as usize,
            original: &DURING_PHYSX_ORIG,
        },
        Fix {
            name: "FTickTaskManager::StartFrame reuses Vec instead of cloning FastPath TSets",
            addr: 0x296ea40,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: start_frame as *const () as usize,
            original: &START_FRAME_ORIG,
        },
        Fix {
            name: "FTickTaskLevel::QueueAllTicks direct-dispatches zero-prereq game-thread ticks",
            addr: 0x29718e0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: queue_all_ticks as *const () as usize,
            original: &QUEUE_ALL_TICKS_ORIG,
        },
        Fix {
            name: "FTickTaskManager::RunTickGroup executes direct game-thread ticks",
            addr: 0x296f190,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: run_tick_group as *const () as usize,
            original: &RUN_TICK_GROUP_ORIG,
        },
        Fix {
            name: "FTickTaskManager::EndFrame clears direct tick lists",
            addr: 0x296f410,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56]),
            replacement: end_frame as *const () as usize,
            original: &END_FRAME_ORIG,
        },
        Fix {
            name: "FTickTaskLevel::RemoveTickFunction guards direct tick list against removals",
            addr: 0x2960c10,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56]),
            replacement: remove_tick_function as *const () as usize,
            original: &REMOVE_TICK_FN_ORIG,
        },
        Fix {
            name: "FTimerManager::InternalSetTimerForNextTick parks stasised actors' next-tick busy loops",
            addr: 0x29200f0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: set_timer_for_next_tick as *const () as usize,
            original: &SET_NEXT_TICK_ORIG,
        },
        Fix {
            name: "FTimerManager::Tick resumes parked next-tick timers on exact unstasis tick",
            addr: 0x2921250,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: timer_manager_tick as *const () as usize,
            original: &TIMER_TICK_ORIG,
        },
    ]
}

unsafe fn install_ansi_threadsafe() -> Result<(), &'static str> {
    // FMallocAnsi::IsInternallyThreadSafe (0x1b542f0): `xor eax, eax; ret` -> `mov al, 1; ret`
    // Safe when libjemalloc2 / libmimalloc2 is preloaded; skips FMallocThreadSafeProxy mutex.
    let addr = 0x1b542f0usize;
    let cur = unsafe { std::slice::from_raw_parts(addr as *const u8, 3) };
    if cur != [0x31, 0xc0, 0xc3] {
        return Err("FMallocAnsi::IsInternallyThreadSafe bytes don't match");
    }
    let page = addr & !4095;
    unsafe {
        if libc::mprotect(page as *mut libc::c_void, 4096, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
            return Err("mprotect failed");
        }
        std::ptr::copy_nonoverlapping([0xb0u8, 0x01, 0xc3].as_ptr(), addr as *mut u8, 3);
        libc::mprotect(page as *mut libc::c_void, 4096, libc::PROT_READ | libc::PROT_EXEC);
    }
    Ok(())
}

fn is_server() -> bool {
    std::fs::read_link("/proc/self/exe").is_ok_and(|p| p.ends_with("ShooterGameServer"))
}

extern "C" fn install() {
    if !is_server() {
        return;
    }
    for f in fixes() {
        match unsafe { hook(f.addr, &f.prologue, f.replacement) } {
            Ok(original) => {
                f.original.store(original, Ordering::Relaxed);
                eprintln!("arkfix: {}", f.name);
            }
            Err(e) => eprintln!("arkfix: skipped \"{}\": {e}", f.name),
        }
    }
    // UClass::FindFunctionByName: push r14; push rbx; test edx,edx; je +0x168
    match unsafe {
        hook_rel32(
            0x1cd57b0,
            &Prologue(&[0x41, 0x56, 0x53, 0x85, 0xd2, 0x0f, 0x84, 0x68, 0x01, 0x00, 0x00]),
            7,
            find_function_by_name as *const () as usize,
        )
    } {
        Ok(original) => {
            FIND_FUNC_ORIG.store(original, Ordering::Relaxed);
            eprintln!("arkfix: UClass::FindFunctionByName uses wait-free flattened dispatch table");
        }
        Err(e) => eprintln!("arkfix: skipped FindFunctionByName: {e}"),
    }
    // FRenderingThreadTickHeartbeat::Run: push rbp; mov rbp,rsp; jmp +0x2b
    match unsafe { hook_replace(0x22b63c0, &[0x55, 0x48, 0x89, 0xe5, 0xeb, 0x2b], rt_heartbeat_run as *const () as usize) } {
        Ok(()) => eprintln!("arkfix: RTHeartBeat sleeps 250 ms instead of spinning on headless server"),
        Err(e) => eprintln!("arkfix: skipped RTHeartBeat: {e}"),
    }
    match unsafe { install_fast_gettid() } {
        Ok(()) => eprintln!("arkfix: syscall(SYS_gettid) cached in TLS across all 53 engine call sites"),
        Err(e) => eprintln!("arkfix: skipped fast gettid: {e}"),
    }
    match unsafe { install_ansi_threadsafe() } {
        Ok(()) => eprintln!("arkfix: FMallocAnsi marked thread-safe (skips global FMallocThreadSafeProxy mutex)"),
        Err(e) => eprintln!("arkfix: skipped FMallocAnsi thread-safe patch: {e}"),
    }
}

#[used]
#[unsafe(link_section = ".init_array")]
static INSTALL: extern "C" fn() = install;

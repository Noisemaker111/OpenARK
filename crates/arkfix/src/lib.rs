#![cfg(target_os = "linux")]
//! Fixes for the Linux ARK dedicated server, loaded into every map (the panel's start
//! script puts this library in LD_PRELOAD). Each fix replaces one hot function with a
//! version that does less work and the same thing, found with tools/bench/profile-linux.sh
//! and kept only when tools/bench/bench.sh measures the gain. A fix whose function's
//! first bytes don't match (another server build) is skipped and logged.

mod adaptive;
mod census;
mod crashlog;
mod gate;
mod handover;
use arkhook as hook;
mod hotswap;
mod save;
mod taps;
mod unstasis;

use hook::Prologue;
use hotswap::{attach_hook, attach_hook_rel32, attach_hook_replace};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Global toggle for A/B benches (`fixes 0|1` in the bench control file).
#[unsafe(no_mangle)]
pub static arkfix_enabled: AtomicBool = AtomicBool::new(true);

/// Per-fix bitmask (`mask <hex>` in the bench control file) so each fix can be measured
/// in isolation on the same running map without restarting; `ARKFIX_MASK=<hex>` sets it
/// at start (a testmap A/B without the bench helper preloaded).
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
const BIT_CACHED_PREREQS: u64 = 1 << 9;
const BIT_POSTPHYSICS_DIRECT: u64 = 1 << 10;
const BIT_PERSISTENT_TICKS: u64 = 1 << 11;
const BIT_STASIS_THROTTLE: u64 = 1 << 12;
const BIT_SKIP_SUBLEVEL_WS: u64 = 1 << 13;
const BIT_INCREMENTAL_TICKS: u64 = 1 << 14;
const BIT_FAST_RUNTICKGROUP: u64 = 1 << 15;
const BIT_ACTIVE_LEVELS_ONLY: u64 = 1 << 16;
const BIT_DIRECT_CHAINS: u64 = 1 << 17;
const BIT_HEADLESS_VISUAL_SKIP: u64 = 1 << 18;
const BIT_SKIP_EMPTY_ASYNC_PHYSX: u64 = 1 << 19;
const BIT_FORK_SAVE: u64 = 1 << 20;
const BIT_FAR_BUFFS: u64 = 1 << 21;
const BIT_ADAPTIVE_TICK: u64 = 1 << 22;
const BIT_FAST_REPOP: u64 = 1 << 23;
const BIT_FAST_LATENT: u64 = 1 << 24;

#[inline]
fn host_mask() -> u64 {
    unsafe { (*hotswap::host().mask).load(Ordering::Relaxed) }
}

/// Fixes still being proven on a testmap. A host's mask starts with every bit set (and old
/// hosts on live maps keep it so), so these stay off unless the process started with
/// `ARKFIX_TRIALS=<hex>` naming them: hot-swapping this library into a live map never
/// turns one on.
/// The adaptive tick and the repopulation pass left this list on 2026-12-08 after the
/// arch2 A/B (docs/PERF.md, ledger row 28); the latent-action skip measured no gain.
const TRIAL_BITS: u64 = BIT_FAST_LATENT;
static TRIALS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn active(bit: u64) -> bool {
    if bit & TRIAL_BITS != 0 && TRIALS.load(Ordering::Relaxed) & bit == 0 {
        return false;
    }
    let h = hotswap::host();
    unsafe { (*h.enabled).load(Ordering::Relaxed) && ((*h.mask).load(Ordering::Relaxed) & bit) != 0 }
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
    if this != 0 {
        let ws = unsafe { *((this + 0x40) as *const usize) };
        if ws != 0 {
            unsafe { (*hotswap::host().live_world_settings).store(ws, Ordering::Relaxed) };
        }
    }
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
const RELEASE_TICK_GROUP_ADDR: usize = 0x2970750;
const QUEUE_NEWLY_SPAWNED_ADDR: usize = 0x2970940;
const DESTROY_GRAPH_EVENT_ADDR: usize = 0x1af57a0;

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
static ADD_TICK_FN_ORIG: AtomicUsize = AtomicUsize::new(0);
static ADD_PREREQ_ORIG: AtomicUsize = AtomicUsize::new(0);
static SET_TICK_ENABLE_ORIG: AtomicUsize = AtomicUsize::new(0);
static PREREQS_DIRTY: AtomicBool = AtomicBool::new(true);
static TICKS_DIRTY: AtomicBool = AtomicBool::new(true);
static NEWLY_SPAWNED_DIRTY: AtomicBool = AtomicBool::new(true);

pub(crate) const VT_WORLD_SETTINGS_DURING_PHYSX: usize = 0x44d0e20;
pub(crate) const VT_ACTOR_TICK_FUNCTION: usize = 0x4407380;
pub(crate) const VT_SKELMESH_END_PHYSICS_TICK: usize = 0x449d840;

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

static REMOVED_COUNT: AtomicUsize = AtomicUsize::new(0);

struct DirectTickState {
    frame: u64,
    in_frame: bool,
    cur_delta: f32,
    cur_tick_type: i32,
    depended_on: FastPtrSet,
    depended_ll_sig: usize,
    removed: Vec<usize>,
    groups: [Vec<DirectTick>; 9],
    /// Persistent pre-partitioned tick lists across all levels (S1/W7A), maintained
    /// incrementally in O(1) via `cached_loc` + `pending_adds`/`pending_removes` so steady-state
    /// frames never scan all 272 streaming sublevels' TSets.
    cached_sig: usize,
    cached_valid: bool,
    cached_groups: [Vec<*mut TickFunction>; 9],
    cached_fallback: Vec<(*mut TickFunction, usize)>,
    cached_fast: Vec<*mut TickFunction>,
    cached_fast_after: Vec<*mut TickFunction>,
    /// Maps `tf as usize -> (bucket_id, index)` for O(1) incremental add/remove:
    /// `0..=8` = `cached_groups[b]`, `9` = `cached_fallback`, `10` = `cached_fast`, `11` = `cached_fast_after`.
    cached_loc: HashMap<usize, (u8, u32)>,
    pending_adds: Vec<*mut TickFunction>,
    pending_removes: Vec<usize>,
    /// Cached `FillLevelList` snapshot to avoid 272x `GetLevel` + 544x `TArray::Add` every tick.
    cached_world: usize,
    cached_world_levels_num: i32,
    cached_world_levels_data: usize,
    cached_ll_frame: u64,
    cached_ll: Vec<usize>,
    cached_lo: Vec<usize>,
    cached_ll_sig: usize,
    /// Subset of `FTickTaskLevel*` that actually need per-frame context writes (`+0x1e8..+0x1f8`):
    /// `PersistentLevel` + any level holding a fallback tick or newly-spawned tick (1-2 vs 272).
    active_context_levels: Vec<usize>,
    /// Bitmask of tick groups that currently have at least one fallback tick in `cached_fallback`.
    fallback_group_mask: u16,
    /// Cache of `UClass* -> bool` for pure visual/camera actors that do nothing on headless `-server`.
    visual_class_cache: HashMap<usize, bool>,
    /// Separated `FSkeletalMeshComponentEndPhysicsTickFunction` (`0x449d840`) ticks (bucket 12).
    /// Checked at 15 Hz when idle (zero ragdolls/cloth), immediately ramping to 120 Hz for 5 s if any activates.
    cached_end_physx: Vec<*mut TickFunction>,
    end_physx_hot_until: u64,
    fast_scratch: Vec<*mut TickFunction>,
    scan_scratch: Vec<*mut TickFunction>,
    fallback_scratch: Vec<(*mut TickFunction, usize)>,
}

impl DirectTickState {
    fn new() -> Self {
        Self {
            frame: u64::MAX,
            in_frame: false,
            cur_delta: 0.0,
            cur_tick_type: 0,
            depended_on: FastPtrSet::new(1024),
            depended_ll_sig: 0,
            removed: Vec::with_capacity(32),
            groups: Default::default(),
            cached_sig: 0,
            cached_valid: false,
            cached_groups: Default::default(),
            cached_fallback: Vec::with_capacity(256),
            cached_fast: Vec::with_capacity(2048),
            cached_fast_after: Vec::with_capacity(256),
            cached_loc: HashMap::with_capacity(4096),
            pending_adds: Vec::with_capacity(64),
            pending_removes: Vec::with_capacity(64),
            cached_world: 0,
            cached_world_levels_num: -1,
            cached_world_levels_data: 0,
            cached_ll_frame: 0,
            cached_ll: Vec::with_capacity(320),
            cached_lo: Vec::with_capacity(320),
            cached_ll_sig: 0,
            active_context_levels: Vec::with_capacity(16),
            fallback_group_mask: 0x3ff,
            visual_class_cache: HashMap::with_capacity(256),
            cached_end_physx: Vec::with_capacity(256),
            end_physx_hot_until: 0,
            fast_scratch: Vec::with_capacity(2048),
            scan_scratch: Vec::with_capacity(4096),
            fallback_scratch: Vec::with_capacity(256),
        }
    }

    #[inline]
    fn note_active_context_level(&mut self, lvl: usize) {
        if lvl != 0 && !self.active_context_levels.contains(&lvl) {
            self.active_context_levels.push(lvl);
        }
    }

    #[inline]
    fn is_headless_visual_actor(&mut self, tf: *mut TickFunction) -> bool {
        let vt = unsafe { (*tf).vtable as usize };
        if vt != VT_ACTOR_TICK_FUNCTION {
            return false;
        }
        let target = unsafe { *((tf as usize + 0x40) as *const usize) };
        if target < 0x10000 {
            return false;
        }
        let cls = unsafe { *((target + 0x10) as *const usize) };
        if cls < 0x10000 {
            return false;
        }
        if let Some(&v) = self.visual_class_cache.get(&cls) {
            return v;
        }
        let name_idx = unsafe { *((cls + 0x18) as *const i32) };
        let is_vis = fname_eq_ascii(name_idx, b"CameraActor")
            || fname_eq_ascii(name_idx, b"DynamicCaptureManager")
            || fname_eq_ascii(name_idx, b"AtmosphericFog");
        self.visual_class_cache.insert(cls, is_vis);
        is_vis
    }

    #[inline]
    fn swap_remove_cached(&mut self, tf_addr: usize) {
        let Some((bucket, idx_u32)) = self.cached_loc.remove(&tf_addr) else {
            return;
        };
        let idx = idx_u32 as usize;
        match bucket {
            0..=8 => {
                let v = &mut self.cached_groups[bucket as usize];
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        let moved = v[idx] as usize;
                        self.cached_loc.insert(moved, (bucket, idx_u32));
                    }
                }
            }
            9 => {
                let v = &mut self.cached_fallback;
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        let moved = v[idx].0 as usize;
                        self.cached_loc.insert(moved, (9, idx_u32));
                    }
                }
            }
            10 => {
                let v = &mut self.cached_fast;
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        let moved = v[idx] as usize;
                        self.cached_loc.insert(moved, (10, idx_u32));
                    }
                }
            }
            11 => {
                let v = &mut self.cached_fast_after;
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        let moved = v[idx] as usize;
                        self.cached_loc.insert(moved, (11, idx_u32));
                    }
                }
            }
            12 => {
                let v = &mut self.cached_end_physx;
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        let moved = v[idx] as usize;
                        self.cached_loc.insert(moved, (12, idx_u32));
                    }
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn insert_cached_normal(
        &mut self,
        tf: *mut TickFunction,
        lvl: usize,
        post_direct: bool,
        skip_sub_ws: bool,
        skip_vis: bool,
        pws: usize,
        ws_cls: usize,
    ) {
        let addr = tf as usize;
        if addr == 0 || self.cached_loc.contains_key(&addr) {
            return;
        }
        unsafe {
            if ((*tf).flags_0a & 1) == 0 || ((*tf).flags_09 & 0x80) == 0 {
                return;
            }
            let parent = (*tf).enable_parent;
            if !parent.is_null() && ((*parent).flags_0a & 1) == 0 {
                return;
            }
            if skip_sub_ws && is_dead_sublevel_world_settings(tf, pws, ws_cls) {
                return;
            }
            if skip_vis && self.is_headless_visual_actor(tf) {
                return;
            }
            let tg = (*tf).tick_group;
            let group_ok = matches!(tg, 0 | 2 | 4 | 5) || (post_direct && matches!(tg, 6 | 7 | 8));
            let can_direct = ((*tf).flags_09 & 0x10) == 0
                && (*tf).prereq_num <= 0
                && group_ok
                && !self.depended_on.contains(addr);
            if can_direct {
                let v = &mut self.cached_groups[tg as usize];
                let idx = v.len() as u32;
                v.push(tf);
                self.cached_loc.insert(addr, (tg, idx));
            } else if lvl != 0 {
                let idx = self.cached_fallback.len() as u32;
                self.cached_fallback.push((tf, lvl + 0x1e8));
                self.cached_loc.insert(addr, (9, idx));
                self.note_active_context_level(lvl);
                if (tg as usize) < 16 {
                    self.fallback_group_mask |= 1u16 << tg;
                }
            }
        }
    }
}

thread_local! {
    static DIRECT_STATE: RefCell<DirectTickState> = RefCell::new(DirectTickState::new());
}

#[inline]
unsafe fn prefetch_t0(p: *const u8) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::x86_64::_mm_prefetch(p as *const i8, core::arch::x86_64::_MM_HINT_T0);
    }
}

#[inline]
unsafe fn tset_is_empty(tset_addr: usize) -> bool {
    let data = unsafe { *(tset_addr as *const *const usize) };
    let arr_num = unsafe { *((tset_addr + 8) as *const i32) };
    let num_bits = unsafe { *((tset_addr + 0x28) as *const i32) };
    data.is_null() || arr_num <= 0 || num_bits <= 0
}

/// Fast bit-scan collection of a `TSet<FTickFunction*>` at `tset_addr` into `out`.
#[inline]
unsafe fn collect_tset_ptrs(tset_addr: usize, out: &mut Vec<*mut TickFunction>) {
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
                    out.push(ptr);
                }
            }
        }
    }
}

#[inline]
unsafe fn level_list_sig(ll_data: *const usize, ll_num: i32) -> usize {
    let mut sig = (ll_num as usize).wrapping_mul(0x9e3779b97f4a7c15);
    if !ll_data.is_null() && ll_num > 0 {
        for li in 0..(ll_num as usize) {
            sig ^= unsafe { *ll_data.add(li) }.rotate_left((li & 63) as u32);
        }
    }
    sig
}

fn rebuild_depended_on(st: &mut DirectTickState, ll_data: *const usize, ll_num: i32, sig: usize) {
    st.depended_on.clear();
    if !ll_data.is_null() && ll_num > 0 {
        for li in 0..(ll_num as usize) {
            let lvl = unsafe { *ll_data.add(li) };
            if lvl == 0 || unsafe { tset_is_empty(lvl + 0x08) } {
                continue;
            }
            st.scan_scratch.clear();
            unsafe { collect_tset_ptrs(lvl + 0x08, &mut st.scan_scratch) };
            let n = st.scan_scratch.len();
            for i in 0..n {
                if i + 8 < n {
                    unsafe { prefetch_t0(st.scan_scratch[i + 8] as *const u8) };
                }
                let tf = st.scan_scratch[i];
                unsafe {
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
                }
            }
        }
    }
    st.depended_ll_sig = sig;
    PREREQS_DIRTY.store(false, Ordering::Relaxed);
}

#[inline]
fn partition_level(st: &mut DirectTickState, level: usize, frame: u64, delta: f32, tick_type: i32, fallback: &mut Vec<(*mut TickFunction, usize)>) {
    if unsafe { tset_is_empty(level + 0x08) } {
        return;
    }
    st.scan_scratch.clear();
    unsafe { collect_tset_ptrs(level + 0x08, &mut st.scan_scratch) };
    let n = st.scan_scratch.len();
    for i in 0..n {
        if i + 8 < n {
            unsafe { prefetch_t0(st.scan_scratch[i + 8] as *const u8) };
        }
        let tf = st.scan_scratch[i];
        unsafe {
            if (*tf).visited_frame as u64 == frame {
                continue;
            }
            if ((*tf).flags_0a & 1) == 0 {
                (*tf).visited_frame = frame as i32;
                continue;
            }
            let parent = (*tf).enable_parent;
            if !parent.is_null() && ((*parent).flags_0a & 1) == 0 {
                (*tf).visited_frame = frame as i32;
                continue;
            }
            let tg = (*tf).tick_group;
            let group_ok = matches!(tg, 0 | 2 | 4 | 5)
                || (active(BIT_POSTPHYSICS_DIRECT) && matches!(tg, 6 | 7 | 8));
            let can_direct = ((*tf).flags_09 & 0x10) == 0 // !bRunOnAnyThread
                && (*tf).prereq_num <= 0
                && group_ok
                && !st.depended_on.contains(tf as usize);
            if can_direct {
                (*tf).visited_frame = frame as i32;
                (*tf).queued_frame = frame as i32;
                (*tf).actual_tick_group = tg;
                st.groups[tg as usize].push(DirectTick { func: tf, delta, tick_type });
            } else {
                fallback.push((tf, level + 0x1e8));
            }
        }
    }
}

/// Returns `(persistent_world_settings, world_settings_class)` for filtering duplicate
/// streaming-sublevel `AWorldSettings` ticks that return immediately (`this != PersistentWS`).
#[inline]
unsafe fn persistent_world_settings(world: usize) -> (usize, usize) {
    if world == 0 {
        return (0, 0);
    }
    let plevel = unsafe { *((world + 0xf8) as *const usize) };
    if plevel == 0 {
        return (0, 0);
    }
    let actors = unsafe { *((plevel + 0x88) as *const *const usize) };
    if actors.is_null() {
        return (0, 0);
    }
    let pws = unsafe { *actors };
    if pws == 0 {
        return (0, 0);
    }
    let cls = unsafe { *((pws + 0x10) as *const usize) };
    (pws, cls)
}

#[inline]
unsafe fn is_dead_sublevel_world_settings(tf: *mut TickFunction, pws: usize, ws_cls: usize) -> bool {
    if pws == 0 || ws_cls == 0 {
        return false;
    }
    let vt = unsafe { (*tf).vtable as usize };
    if vt != VT_WORLD_SETTINGS_DURING_PHYSX && vt != VT_ACTOR_TICK_FUNCTION {
        return false;
    }
    let target = unsafe { *((tf as usize + 0x40) as *const usize) };
    target != 0 && target != pws && unsafe { *((target + 0x10) as *const usize) } == ws_cls
}

#[inline]
fn rebuild_persistent_ticks(
    st: &mut DirectTickState,
    ll_data: *const usize,
    ll_num: i32,
    sig: usize,
    pws: usize,
    ws_cls: usize,
) {
    for g in &mut st.cached_groups {
        g.clear();
    }
    st.cached_fallback.clear();
    st.cached_fast.clear();
    st.cached_fast_after.clear();
    st.cached_end_physx.clear();
    st.cached_loc.clear();
    st.pending_adds.clear();
    st.pending_removes.clear();
    st.active_context_levels.clear();
    st.fallback_group_mask = 0;
    if !ll_data.is_null() && ll_num > 0 {
        st.note_active_context_level(unsafe { *ll_data });
    }

    let post_direct = active(BIT_POSTPHYSICS_DIRECT);
    let skip_sub_ws = active(BIT_SKIP_SUBLEVEL_WS);
    let skip_vis = active(BIT_HEADLESS_VISUAL_SKIP);

    for li in 0..(ll_num as usize) {
        let lvl = unsafe { *ll_data.add(li) };
        if lvl == 0 {
            continue;
        }
        if !unsafe { tset_is_empty(lvl + 0x08) } {
            st.scan_scratch.clear();
            unsafe { collect_tset_ptrs(lvl + 0x08, &mut st.scan_scratch) };
            let n = st.scan_scratch.len();
            for i in 0..n {
                if i + 8 < n {
                    unsafe { prefetch_t0(st.scan_scratch[i + 8] as *const u8) };
                }
                let tf = st.scan_scratch[i];
                st.insert_cached_normal(tf, lvl, post_direct, skip_sub_ws, skip_vis, pws, ws_cls);
            }
        }
        if !unsafe { tset_is_empty(lvl + 0x58) } {
            st.scan_scratch.clear();
            unsafe { collect_tset_ptrs(lvl + 0x58, &mut st.scan_scratch) };
            for i in 0..st.scan_scratch.len() {
                let tf = st.scan_scratch[i];
                if skip_vis && unsafe { (*tf).vtable as usize } == VT_SKELMESH_END_PHYSICS_TICK {
                    let idx = st.cached_end_physx.len() as u32;
                    st.cached_end_physx.push(tf);
                    st.cached_loc.insert(tf as usize, (12, idx));
                } else {
                    let idx = st.cached_fast.len() as u32;
                    st.cached_fast.push(tf);
                    st.cached_loc.insert(tf as usize, (10, idx));
                }
            }
        }
        if !unsafe { tset_is_empty(lvl + 0xa8) } {
            st.scan_scratch.clear();
            unsafe { collect_tset_ptrs(lvl + 0xa8, &mut st.scan_scratch) };
            for i in 0..st.scan_scratch.len() {
                let tf = st.scan_scratch[i];
                if skip_vis && unsafe { (*tf).vtable as usize } == VT_SKELMESH_END_PHYSICS_TICK {
                    let idx = st.cached_end_physx.len() as u32;
                    st.cached_end_physx.push(tf);
                    st.cached_loc.insert(tf as usize, (12, idx));
                } else {
                    let idx = st.cached_fast_after.len() as u32;
                    st.cached_fast_after.push(tf);
                    st.cached_loc.insert(tf as usize, (11, idx));
                }
            }
        }
    }

    // Wave 8C: promote self-contained same-group game-thread prerequisite chains (e.g.
    // 9x MatineeActor -> MatineeActorManager & Rag_DayCycle_C in TG_PrePhysics) out of
    // cached_fallback and into cached_groups[tg] in topological order ONCE per rebuild.
    // Eliminates TGraphTask + WaitUntilTasksComplete (~4.5% of process CPU) for TG_PrePhysics!
    if active(BIT_DIRECT_CHAINS) && !st.cached_fallback.is_empty() {
        promote_same_group_chains(st, post_direct);
    }

    st.cached_sig = sig;
    st.cached_valid = true;
    TICKS_DIRTY.store(false, Ordering::Relaxed);
}

/// Promotes game-thread-only ticks in `cached_fallback` whose entire prerequisite closure
/// stays inside the same direct-dispatched tick group into `cached_groups[tg]` in topological
/// order. Runs only during `rebuild_persistent_ticks` (0 ns/frame steady-state).
fn promote_same_group_chains(st: &mut DirectTickState, post_direct: bool) {
    let fb = std::mem::take(&mut st.cached_fallback);
    // Map each fallback tick addr -> its index in `fb`
    let mut fb_idx: HashMap<usize, usize> = HashMap::with_capacity(fb.len() * 2);
    for (i, &(tf, _)) in fb.iter().enumerate() {
        fb_idx.insert(tf as usize, i);
    }
    // A fallback node is eligible iff it is game-thread-only, in a direct-dispatched group,
    // and NONE of its dependants or prerequisites live in a different group or on worker threads.
    let mut eligible = vec![false; fb.len()];
    let mut groups_of = vec![0u8; fb.len()];
    for (i, &(tf, _)) in fb.iter().enumerate() {
        unsafe {
            let tg = (*tf).tick_group;
            groups_of[i] = tg;
            let group_ok = matches!(tg, 0 | 2 | 4 | 5) || (post_direct && matches!(tg, 6 | 7 | 8));
            eligible[i] = ((*tf).flags_09 & 0x10) == 0 && group_ok;
        }
    }
    // Fixed-point check: disqualify any node whose prerequisite is in another group, is not
    // eligible, or has a dependant in another group / ineligible (so no fallback task waits on a direct tick).
    loop {
        let mut changed = false;
        for (i, &(tf, _)) in fb.iter().enumerate() {
            let pnum = unsafe { (*tf).prereq_num };
            let pdata = unsafe { (*tf).prereq_data };
            if pnum <= 0 || pdata.is_null() {
                continue;
            }
            for pi in 0..(pnum as usize) {
                let target = unsafe { *(pdata.add(pi * 16 + 8) as *const usize) };
                if target == 0 {
                    continue;
                }
                if let Some(&ti) = fb_idx.get(&target) {
                    let same_group = groups_of[ti] == groups_of[i];
                    if !same_group || !eligible[i] || !eligible[ti] {
                        if eligible[i] {
                            eligible[i] = false;
                            changed = true;
                        }
                        if eligible[ti] {
                            eligible[ti] = false;
                            changed = true;
                        }
                    }
                } else {
                    // Prerequisite is not in `fb`: only safe if disabled/unregistered or already direct in same group.
                    let ok = st.cached_loc.get(&target).is_some_and(|&(b, _)| b == groups_of[i])
                        || unsafe { ((*(target as *const TickFunction)).flags_0a & 1) == 0 };
                    if !ok && eligible[i] {
                        eligible[i] = false;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    // Kahn topological sort among eligible nodes (typically ~11 nodes total).
    let mut indeg = vec![0u32; fb.len()];
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); fb.len()];
    for (i, &(tf, _)) in fb.iter().enumerate() {
        if !eligible[i] {
            continue;
        }
        let pnum = unsafe { (*tf).prereq_num };
        let pdata = unsafe { (*tf).prereq_data };
        if pnum > 0 && !pdata.is_null() {
            for pi in 0..(pnum as usize) {
                let target = unsafe { *(pdata.add(pi * 16 + 8) as *const usize) };
                if let Some(&ti) = fb_idx.get(&target) {
                    if eligible[ti] {
                        adj[ti].push(i);
                        indeg[i] += 1;
                    }
                }
            }
        }
    }
    let mut queue: Vec<usize> = (0..fb.len()).filter(|&i| eligible[i] && indeg[i] == 0).collect();
    let mut promoted = vec![false; fb.len()];
    let mut qhead = 0usize;
    while qhead < queue.len() {
        let u = queue[qhead];
        qhead += 1;
        promoted[u] = true;
        let tf = fb[u].0;
        let tg = groups_of[u];
        let v = &mut st.cached_groups[tg as usize];
        let idx = v.len() as u32;
        v.push(tf);
        st.cached_loc.insert(tf as usize, (tg, idx));
        for &w in &adj[u] {
            indeg[w] -= 1;
            if indeg[w] == 0 {
                queue.push(w);
            }
        }
    }
    // Any remaining nodes (non-eligible or cycle) stay in `cached_fallback`.
    st.fallback_group_mask = 0;
    let p_lvl = st.active_context_levels.first().copied().unwrap_or(0);
    st.active_context_levels.clear();
    if p_lvl != 0 {
        st.active_context_levels.push(p_lvl);
    }
    for (i, &(tf, ctx_ptr)) in fb.iter().enumerate() {
        if !promoted[i] {
            let idx = st.cached_fallback.len() as u32;
            st.cached_fallback.push((tf, ctx_ptr));
            st.cached_loc.insert(tf as usize, (9, idx));
            if ctx_ptr >= 0x1e8 {
                st.note_active_context_level(ctx_ptr - 0x1e8);
            }
            let tg = groups_of[i];
            if (tg as usize) < 16 {
                st.fallback_group_mask |= 1u16 << tg;
            }
        }
    }
}

#[inline]
unsafe fn exec_fast_slice(batch: &[*mut TickFunction], frame: u64, delta: f32, tick_type: i32, skip_vis: bool) -> bool {
    let mut ran_any = false;
    let n = batch.len();
    for i in 0..n {
        if i + 8 < n {
            unsafe { prefetch_t0(batch[i + 8] as *const u8) };
        }
        let tf = batch[i];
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
            if skip_vis && r.vtable as usize == VT_SKELMESH_END_PHYSICS_TICK {
                // 0x284cec0 returns immediately unless bBlendPhysics (+0x9d6 bit 2) or Cloth (+0xa58 > 0).
                let tgt = *((tf as usize + 0x40) as *const usize);
                if tgt == 0 || ((*((tgt + 0x9d6) as *const u8) & 2) == 0 && *((tgt + 0xa58) as *const i32) <= 0) {
                    continue;
                }
            }
            ran_any = true;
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
    ran_any
}

/// Replaces FTickTaskManager::StartFrame's two `TSet<FTickFunction*>` deep copies
/// (FastPathTickFunctions +0x58 and FastPathTickAfterFunctions +0xa8, 240 malloc+copy+free/s)
// ---------------------------------------------------------------------------
// Server tick-phase diagnostics (writes `<map>/server-diag.jsonl` every 30 s
// and immediately on >100 ms server tick hitches).
// ---------------------------------------------------------------------------
struct ServerTickDiag {
    boot: std::time::Instant,
    window_start: std::time::Instant,
    tick_start: Option<std::time::Instant>,
    tick_us: Vec<u32>,
    phase_ns: [u64; 5], // 0=PrePhysics, 1=DuringPhysics, 2=PostPhysics, 3=PostUpdateWork, 4=Other
    cur_phase_ns: [u64; 5],
    hitches: u64,
    diag_path: Option<std::path::PathBuf>,
    path_init: bool,
}

impl ServerTickDiag {
    fn new() -> Self {
        let now = std::time::Instant::now();
        Self {
            boot: now,
            window_start: now,
            tick_start: None,
            tick_us: Vec::with_capacity(512),
            phase_ns: [0; 5],
            cur_phase_ns: [0; 5],
            hitches: 0,
            diag_path: None,
            path_init: false,
        }
    }

    fn path(&mut self) -> Option<&std::path::Path> {
        if !self.path_init {
            self.path_init = true;
            self.diag_path = std::env::var("ARKFIX_LIVE_SETTINGS")
                .ok()
                .and_then(|p| std::path::Path::new(&p).parent().map(|d| d.join("server-diag.jsonl")));
        }
        self.diag_path.as_deref()
    }

    fn append_line(&mut self, line: &str) {
        use std::io::Write;
        if let Some(p) = self.path() {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = f.write_all(line.as_bytes());
            }
        }
    }

    fn on_start(&mut self) {
        self.tick_start = Some(std::time::Instant::now());
        self.cur_phase_ns = [0; 5];
    }

    fn on_group(&mut self, group: i32, dt_ns: u64) {
        let idx = match group {
            0 => 0, // TG_PrePhysics (AI, movement, timers)
            2 => 1, // TG_DuringPhysics (PhysX, stasis)
            4 => 2, // TG_PostPhysics
            5 => 3, // TG_PostUpdateWork
            _ => 4,
        };
        self.cur_phase_ns[idx] += dt_ns;
        self.phase_ns[idx] += dt_ns;
    }

    fn on_end(&mut self) {
        let Some(t0) = self.tick_start.take() else { return };
        let dt_ns = t0.elapsed().as_nanos() as u64;
        let dt_us = (dt_ns / 1_000).min(u32::MAX as u64) as u32;
        self.tick_us.push(dt_us);
        const PHASE_NAMES: [&str; 5] = ["PrePhysics", "DuringPhysics", "PostPhysics", "PostUpdateWork", "Other"];
        if dt_ns >= 100_000_000 && self.boot.elapsed().as_secs() >= 20 {
            self.hitches += 1;
            let hottest = (0..5).max_by_key(|&i| self.cur_phase_ns[i]).unwrap_or(0);
            let line = format!(
                "{{\"t_s\":{},\"kind\":\"hitch\",\"tick_ms\":{:.2},\"hottest_phase\":\"{}\",\"pre_phys_ms\":{:.2},\"during_phys_ms\":{:.2},\"post_phys_ms\":{:.2},\"post_work_ms\":{:.2},\"hitches\":{}}}\n",
                self.boot.elapsed().as_secs(),
                dt_ns as f64 / 1e6,
                PHASE_NAMES[hottest],
                self.cur_phase_ns[0] as f64 / 1e6,
                self.cur_phase_ns[1] as f64 / 1e6,
                self.cur_phase_ns[2] as f64 / 1e6,
                self.cur_phase_ns[3] as f64 / 1e6,
                self.hitches,
            );
            self.append_line(&line);
        }
        let elapsed_s = self.window_start.elapsed().as_secs_f64();
        if elapsed_s >= 30.0 && !self.tick_us.is_empty() {
            let n = self.tick_us.len();
            let hz = n as f64 / elapsed_s;
            let mean_ms = self.tick_us.iter().map(|&u| u as f64).sum::<f64>() / (n as f64 * 1000.0);
            self.tick_us.sort_unstable();
            let p95_ms = self.tick_us[((n as f64 * 0.95) as usize).min(n - 1)] as f64 / 1000.0;
            let max_ms = *self.tick_us.last().unwrap_or(&0) as f64 / 1000.0;
            let hottest = (0..5).max_by_key(|&i| self.phase_ns[i]).unwrap_or(0);
            let inv = 1.0 / (n as f64 * 1e6);
            let line = format!(
                "{{\"t_s\":{},\"kind\":\"heartbeat\",\"tick_hz\":{hz:.1},\"mean_ms\":{mean_ms:.2},\"p95_ms\":{p95_ms:.2},\"max_ms\":{max_ms:.2},\"hottest_phase\":\"{}\",\"pre_phys_ms\":{:.2},\"during_phys_ms\":{:.2},\"post_phys_ms\":{:.2},\"post_work_ms\":{:.2},\"hitches\":{}}}\n",
                self.boot.elapsed().as_secs(),
                PHASE_NAMES[hottest],
                self.phase_ns[0] as f64 * inv,
                self.phase_ns[1] as f64 * inv,
                self.phase_ns[2] as f64 * inv,
                self.phase_ns[3] as f64 * inv,
                self.hitches,
            );
            self.append_line(&line);
            self.tick_us.clear();
            self.phase_ns = [0; 5];
            self.window_start = std::time::Instant::now();
        }
    }
}

thread_local! {
    static SERVER_DIAG: RefCell<ServerTickDiag> = RefCell::new(ServerTickDiag::new());
    static CENSUS: RefCell<census::CensusState> = RefCell::new(census::CensusState::new());
    static ADAPTIVE: RefCell<adaptive::AdaptiveState> = RefCell::new(adaptive::AdaptiveState::new());
}

/// with persistent event-driven dense tick lists across all levels (S1) and skips 138 dead
/// sublevel `AWorldSettings` ticks (S3).
extern "C" fn start_frame(mgr: usize, world: usize, delta: f32, tick_type: i32) {
    SERVER_DIAG.with(|d| d.borrow_mut().on_start());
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
    }
    let frame = gframe_counter();
    let inc_mode = active(BIT_INCREMENTAL_TICKS);
    let mut cached_sig_ready: Option<usize> = None;
    if inc_mode && world != 0 {
        let w_levels_data = unsafe { *((world + 0x270) as *const usize) };
        let w_levels_num = unsafe { *((world + 0x278) as *const i32) };
        let used_cached = DIRECT_STATE.with(|cell| {
            let st = cell.borrow();
            let fresh = st.cached_world == world
                && st.cached_world_levels_num == w_levels_num
                && st.cached_world_levels_data == w_levels_data
                && !st.cached_ll.is_empty()
                && frame.wrapping_sub(st.cached_ll_frame) < 64;
            if fresh {
                let ll_cap = unsafe { *((mgr + 0x24) as *const i32) } as usize;
                let lo_cap = unsafe { *((mgr + 0x34) as *const i32) } as usize;
                let ll_ptr = unsafe { *((mgr + 0x18) as *const *mut usize) };
                let lo_ptr = unsafe { *((mgr + 0x28) as *const *mut usize) };
                if !ll_ptr.is_null() && !lo_ptr.is_null() && ll_cap >= st.cached_ll.len() && lo_cap >= st.cached_lo.len() {
                    unsafe {
                        std::ptr::copy_nonoverlapping(st.cached_ll.as_ptr(), ll_ptr, st.cached_ll.len());
                        *((mgr + 0x20) as *mut i32) = st.cached_ll.len() as i32;
                        std::ptr::copy_nonoverlapping(st.cached_lo.as_ptr(), lo_ptr, st.cached_lo.len());
                        *((mgr + 0x30) as *mut i32) = st.cached_lo.len() as i32;
                    }
                    cached_sig_ready = Some(st.cached_ll_sig);
                    return true;
                }
            }
            false
        });
        if !used_cached {
            fill_levels(mgr);
            let ll_data = unsafe { *((mgr + 0x18) as *const *const usize) };
            let ll_num = unsafe { *((mgr + 0x20) as *const i32) };
            let lo_data = unsafe { *((mgr + 0x28) as *const *const usize) };
            let lo_num = unsafe { *((mgr + 0x30) as *const i32) };
            if !ll_data.is_null() && ll_num > 0 && !lo_data.is_null() && lo_num > 0 {
                let ll_sig = unsafe { level_list_sig(ll_data, ll_num) };
                DIRECT_STATE.with(|cell| {
                    let mut st = cell.borrow_mut();
                    st.cached_world = world;
                    st.cached_world_levels_num = w_levels_num;
                    st.cached_world_levels_data = w_levels_data;
                    st.cached_ll_frame = frame;
                    st.cached_ll.clear();
                    st.cached_ll.extend_from_slice(unsafe { std::slice::from_raw_parts(ll_data, ll_num as usize) });
                    st.cached_lo.clear();
                    st.cached_lo.extend_from_slice(unsafe { std::slice::from_raw_parts(lo_data, lo_num as usize) });
                    st.cached_ll_sig = ll_sig;
                });
                cached_sig_ready = Some(ll_sig);
            }
        }
    } else {
        fill_levels(mgr);
    }
    let ll_data = unsafe { *((mgr + 0x18) as *const *const usize) };
    let ll_num = unsafe { *((mgr + 0x20) as *const i32) };
    if ll_data.is_null() || ll_num <= 0 {
        return;
    }
    let active_levels_only = active(BIT_DIRECT_TICK) && active(BIT_PERSISTENT_TICKS) && active(BIT_ACTIVE_LEVELS_ONLY);
    if !active_levels_only {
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
    }
    if active(BIT_DIRECT_TICK) && active(BIT_PERSISTENT_TICKS) {
        let queue_one: extern "C" fn(*mut TickFunction, usize) = unsafe { std::mem::transmute(QUEUE_TICK_FN_ADDR) };
        let mask_sig = (host_mask() as usize)
            & ((BIT_POSTPHYSICS_DIRECT
                | BIT_SKIP_SUBLEVEL_WS
                | BIT_PERSISTENT_TICKS
                | BIT_INCREMENTAL_TICKS
                | BIT_ACTIVE_LEVELS_ONLY
                | BIT_DIRECT_CHAINS
                | BIT_HEADLESS_VISUAL_SKIP) as usize);
        let raw_ll_sig = cached_sig_ready.unwrap_or_else(|| unsafe { level_list_sig(ll_data, ll_num) });
        let sig = raw_ll_sig ^ mask_sig.wrapping_mul(0x517cc1b727220a95);
        let use_cached_prereqs = active(BIT_CACHED_PREREQS);
        let post_direct = active(BIT_POSTPHYSICS_DIRECT);
        let skip_sub_ws = active(BIT_SKIP_SUBLEVEL_WS);
        let skip_vis = active(BIT_HEADLESS_VISUAL_SKIP);
        let (pws, ws_cls) = if skip_sub_ws {
            unsafe { persistent_world_settings(world) }
        } else {
            (0, 0)
        };
        let (fallback, fast_a, fast_b, end_physx) = DIRECT_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.frame = frame;
            st.in_frame = true;
            st.cur_delta = delta;
            st.cur_tick_type = tick_type;
            st.removed.clear();
            REMOVED_COUNT.store(0, Ordering::Relaxed);
            for g in &mut st.groups {
                g.clear();
            }
            let prereqs_need = !use_cached_prereqs || PREREQS_DIRTY.load(Ordering::Relaxed) || sig != st.depended_ll_sig;
            if prereqs_need {
                rebuild_depended_on(&mut st, ll_data, ll_num, sig);
            }
            let heal_mask = if inc_mode { 1023 } else { 63 };
            let need_rebuild = !st.cached_valid
                || prereqs_need
                || TICKS_DIRTY.load(Ordering::Relaxed)
                || sig != st.cached_sig
                || (frame & heal_mask) == 0;
            if need_rebuild {
                rebuild_persistent_ticks(&mut st, ll_data, ll_num, sig, pws, ws_cls);
            } else if inc_mode && (!st.pending_removes.is_empty() || !st.pending_adds.is_empty()) {
                // O(1) incremental patch: apply queued removals & additions without scanning 272 sublevels.
                let removes = std::mem::take(&mut st.pending_removes);
                for tf_addr in removes {
                    st.swap_remove_cached(tf_addr);
                }
                let adds = std::mem::take(&mut st.pending_adds);
                for tf in adds {
                    let lvl = unsafe { (*tf).tick_task_level };
                    st.insert_cached_normal(tf, lvl, post_direct, skip_sub_ws, skip_vis, pws, ws_cls);
                }
            }
            if active_levels_only {
                for &lvl in &st.active_context_levels {
                    unsafe {
                        *((lvl + 0x1e8) as *mut f32) = delta;
                        *((lvl + 0x1ec) as *mut i32) = tick_type;
                        *((lvl + 0x1f0) as *mut i32) = 0;
                        *((lvl + 0x1f4) as *mut i32) = 2;
                        *((lvl + 0x1f8) as *mut u8) = 1;
                    }
                }
            }
            // Take fallback + fast lists without allocation (re-deposited right after execution).
            let fb = std::mem::take(&mut st.cached_fallback);
            let fa = std::mem::take(&mut st.cached_fast);
            let fb_after = std::mem::take(&mut st.cached_fast_after);
            let ep = if !st.cached_end_physx.is_empty() && (frame <= st.end_physx_hot_until || (frame & 7) == 0) {
                Some(std::mem::take(&mut st.cached_end_physx))
            } else {
                None
            };
            (fb, fa, fb_after, ep)
        });
        for &(tf, ctx_ptr) in &fallback {
            queue_one(tf, ctx_ptr);
        }
        unsafe {
            exec_fast_slice(&fast_a, frame, delta, tick_type, skip_vis);
            exec_fast_slice(&fast_b, frame, delta, tick_type, skip_vis);
        }
        let ep_ran = if let Some(ref ep_slice) = end_physx {
            unsafe { exec_fast_slice(ep_slice, frame, delta, tick_type, true) }
        } else {
            false
        };
        DIRECT_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.cached_fallback.is_empty() {
                st.cached_fallback = fallback;
            }
            if st.cached_fast.is_empty() {
                st.cached_fast = fast_a;
            }
            if st.cached_fast_after.is_empty() {
                st.cached_fast_after = fast_b;
            }
            if let Some(ep_slice) = end_physx {
                if st.cached_end_physx.is_empty() {
                    st.cached_end_physx = ep_slice;
                }
            }
            if ep_ran {
                st.end_physx_hot_until = frame.saturating_add(600);
            }
        });
        return;
    }
    if active(BIT_DIRECT_TICK) {
        let queue_one: extern "C" fn(*mut TickFunction, usize) = unsafe { std::mem::transmute(QUEUE_TICK_FN_ADDR) };
        let sig = unsafe { level_list_sig(ll_data, ll_num) };
        let use_cached = active(BIT_CACHED_PREREQS);
        let fallback = DIRECT_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.frame = frame;
            st.in_frame = true;
            st.cur_delta = delta;
            st.cur_tick_type = tick_type;
            st.cached_valid = false;
            st.removed.clear();
            REMOVED_COUNT.store(0, Ordering::Relaxed);
            for g in &mut st.groups {
                g.clear();
            }
            if !use_cached || PREREQS_DIRTY.load(Ordering::Relaxed) || sig != st.depended_ll_sig {
                rebuild_depended_on(&mut st, ll_data, ll_num, sig);
            }
            let mut fb = std::mem::take(&mut st.fallback_scratch);
            fb.clear();
            for li in 0..(ll_num as usize) {
                let lvl = unsafe { *ll_data.add(li) };
                if lvl != 0 {
                    partition_level(&mut st, lvl, frame, delta, tick_type, &mut fb);
                }
            }
            fb
        });
        for &(tf, ctx_ptr) in &fallback {
            queue_one(tf, ctx_ptr);
        }
        DIRECT_STATE.with(|cell| {
            cell.borrow_mut().fallback_scratch = fallback;
        });
    } else {
        DIRECT_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.in_frame = true;
            st.cached_valid = false;
            st.removed.clear();
        });
        REMOVED_COUNT.store(0, Ordering::Relaxed);
        let orig_queue: extern "C" fn(usize) = unsafe { std::mem::transmute(QUEUE_ALL_TICKS_ORIG.load(Ordering::Relaxed)) };
        for li in 0..(ll_num as usize) {
            let lvl = unsafe { *ll_data.add(li) };
            orig_queue(lvl);
        }
    }
    // Execute FastPathTickFunctions (+0x58) and FastPathTickAfterFunctions (+0xa8) per level,
    // skipping empty streaming sublevels before borrowing TLS and prefetching ahead.
    for li in 0..(ll_num as usize) {
        let lvl = unsafe { *ll_data.add(li) };
        if lvl == 0 {
            continue;
        }
        for set_off in [0x58usize, 0xa8usize] {
            if unsafe { tset_is_empty(lvl + set_off) } {
                continue;
            }
            let batch = DIRECT_STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                let mut v = std::mem::take(&mut st.fast_scratch);
                v.clear();
                unsafe { collect_tset_ptrs(lvl + set_off, &mut v) };
                v
            });
            let n = batch.len();
            for i in 0..n {
                if i + 8 < n {
                    unsafe { prefetch_t0(batch[i + 8] as *const u8) };
                }
                let tf = batch[i];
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
    let context_ptr = level + 0x1e8;
    let delta = unsafe { *(context_ptr as *const f32) };
    let tick_type = unsafe { *((context_ptr + 4) as *const i32) };
    let use_cached = active(BIT_CACHED_PREREQS);

    DIRECT_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.frame != frame {
            st.frame = frame;
            st.in_frame = true;
            st.removed.clear();
            REMOVED_COUNT.store(0, Ordering::Relaxed);
            for g in &mut st.groups {
                g.clear();
            }
            let ll_data = unsafe { *((TICK_MANAGER_ADDR + 0x18) as *const *const usize) };
            let ll_num = unsafe { *((TICK_MANAGER_ADDR + 0x20) as *const i32) };
            let sig = unsafe { level_list_sig(ll_data, ll_num) };
            if !use_cached || PREREQS_DIRTY.load(Ordering::Relaxed) || sig != st.depended_ll_sig {
                rebuild_depended_on(&mut st, ll_data, ll_num, sig);
            }
        }
        let mut fallback = std::mem::take(&mut st.fallback_scratch);
        fallback.clear();
        partition_level(&mut st, level, frame, delta, tick_type, &mut fallback);
        drop(st);
        for &(tf, ctx_ptr) in &fallback {
            queue_one(tf, ctx_ptr);
        }
        cell.borrow_mut().fallback_scratch = fallback;
    });
}

extern "C" fn run_tick_group(mgr: usize, group: i32, block: u8) {
    let tg_t0 = std::time::Instant::now();
    run_tick_group_inner(mgr, group, block);
    SERVER_DIAG.with(|d| d.borrow_mut().on_group(group, tg_t0.elapsed().as_nanos() as u64));
}

fn run_tick_group_inner(mgr: usize, group: i32, block: u8) {
    let original: extern "C" fn(usize, i32, u8) = unsafe { std::mem::transmute(RUN_TICK_GROUP_ORIG.load(Ordering::Relaxed)) };
    if (0..9).contains(&group) {
        let g = group as usize;
        let cached_run = DIRECT_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.cached_valid {
                let v = std::mem::take(&mut st.cached_groups[g]);
                if v.is_empty() {
                    st.cached_groups[g] = v;
                    None
                } else {
                    Some((v, st.frame, st.cur_delta, st.cur_tick_type))
                }
            } else {
                None
            }
        });
        if let Some((batch, frame, delta, tick_type)) = cached_run {
            let n = batch.len();
            for i in 0..n {
                if i + 8 < n {
                    unsafe { prefetch_t0(batch[i + 8] as *const u8) };
                }
                let func = batch[i];
                if REMOVED_COUNT.load(Ordering::Relaxed) != 0
                    && DIRECT_STATE.with(|cell| cell.borrow().removed.contains(&(func as usize)))
                {
                    continue;
                }
                unsafe {
                    let tf = &mut *func;
                    if (tf.flags_0a & 1) == 0 || (tf.flags_09 & 0x80) == 0 {
                        continue;
                    }
                    if !tf.enable_parent.is_null() && ((*tf.enable_parent).flags_0a & 1) == 0 {
                        continue;
                    }
                    tf.visited_frame = frame as i32;
                    tf.queued_frame = frame as i32;
                    tf.actual_tick_group = group as u8;
                    let prev_comp = tf.completion;
                    if prev_comp != 0 {
                        tf.completion = 0;
                        release_graph_event(prev_comp);
                    }
                    let exec_ptr = *tf.vtable.add(2);
                    let exec: extern "C" fn(*mut TickFunction, f32, i32, i32, *const usize) = std::mem::transmute(exec_ptr);
                    let empty_event: usize = 0;
                    exec(func, delta, tick_type, 2 /* GameThread */, &empty_event);
                    if empty_event != 0 {
                        release_graph_event(empty_event);
                    }
                }
            }
            DIRECT_STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                if st.cached_groups[g].is_empty() {
                    st.cached_groups[g] = batch;
                }
            });
            finish_run_tick_group(mgr, group, block, original);
            return;
        }
        let mut batch = DIRECT_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            std::mem::take(&mut st.groups[g])
        });
        let n = batch.len();
        for i in 0..n {
            if i + 8 < n {
                unsafe { prefetch_t0(batch[i + 8].func as *const u8) };
            }
            let item = &batch[i];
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
    finish_run_tick_group(mgr, group, block, original);
}

/// Fast replacement for `FTickTaskManager::RunTickGroup` tail (0x296f2ed..0x296f3e8).
/// Avoids calling `IsPendingKill` + `FTickTaskLevel::QueueNewlySpawned` across all 272
/// streaming sublevels x 9 tick groups (2,448 calls/tick) when no tick was spawned this frame.
#[inline]
fn finish_run_tick_group(mgr: usize, group: i32, block: u8, original: extern "C" fn(usize, i32, u8)) {
    if !active(BIT_FAST_RUNTICKGROUP) || unsafe { *((mgr + 0x78) as *const i32) } != 0 {
        original(mgr, group, block);
        return;
    }
    let release_tg: extern "C" fn(usize, i32, u8) = unsafe { std::mem::transmute(RELEASE_TICK_GROUP_ADDR) };
    let queue_newly: extern "C" fn(usize, i32) -> i32 = unsafe { std::mem::transmute(QUEUE_NEWLY_SPAWNED_ADDR) };
    unsafe {
        let seq = *((mgr + 0x08) as *const usize);
        release_tg(seq, group, block);
        let next_tg = *((mgr + 0x40) as *const i32) + 1;
        *((mgr + 0x40) as *mut i32) = next_tg;
        if block == 0 {
            return;
        }
        let ll_data = *((mgr + 0x18) as *const *const usize);
        let ll_num = *((mgr + 0x20) as *const i32);
        let persistent_newly = !ll_data.is_null() && ll_num > 0 && {
            let p = *ll_data;
            p != 0 && *((p + 0x170) as *const i32) != 0
        };
        if !NEWLY_SPAWNED_DIRTY.swap(false, Ordering::AcqRel) && !persistent_newly {
            return;
        }
        if ll_data.is_null() || ll_num <= 0 {
            return;
        }
        for _ in 0..101 {
            let mut total_queued = 0i32;
            for li in 0..(ll_num as usize) {
                let lvl = *ll_data.add(li);
                if lvl != 0 && *((lvl + 0x170) as *const i32) != 0 {
                    total_queued += queue_newly(lvl, next_tg);
                }
            }
            if total_queued > 0 && next_tg == 9 {
                release_tg(seq, 9, 1);
            } else {
                break;
            }
        }
    }
}

extern "C" fn end_frame(mgr: usize) {
    let world = if mgr != 0 { unsafe { *((mgr + 0x10) as *const usize) } } else { 0 };
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(END_FRAME_ORIG.load(Ordering::Relaxed)) };
    let fast_end = active(BIT_DIRECT_TICK) && active(BIT_PERSISTENT_TICKS) && active(BIT_ACTIVE_LEVELS_ONLY);
    let mut did_fast = false;
    DIRECT_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.in_frame = false;
        for g in &mut st.groups {
            g.clear();
        }
        st.removed.clear();
        if fast_end && st.cached_valid && mgr != 0 {
            unsafe {
                let seq = *((mgr + 0x08) as *const usize);
                if seq != 0 {
                    let ev = *((seq + 0x228) as *const usize);
                    *((seq + 0x228) as *mut usize) = 0;
                    if ev != 0 {
                        release_graph_event(ev);
                    }
                }
                *((mgr + 0x48) as *mut u8) = 0; // bTickNewlySpawned = false
                for &lvl in &st.active_context_levels {
                    *((lvl + 0x1f8) as *mut u8) = 0;
                }
                *((mgr + 0x10) as *mut usize) = 0; // World = null
                *((mgr + 0x20) as *mut i32) = 0; // LevelList.ArrayNum = 0 (keep capacity)
            }
            did_fast = true;
        }
    });
    REMOVED_COUNT.store(0, Ordering::Relaxed);
    NEWLY_SPAWNED_DIRTY.store(false, Ordering::Relaxed);
    if !did_fast {
        original(mgr);
    }
    SERVER_DIAG.with(|d| d.borrow_mut().on_end());
    CENSUS.with(|c| c.borrow_mut().on_frame_end(world));
}

extern "C" fn remove_tick_function(level: usize, tf: usize) {
    let original: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(REMOVE_TICK_FN_ORIG.load(Ordering::Relaxed)) };
    let inc = active(BIT_INCREMENTAL_TICKS);
    let mut need_prereq = tf != 0 && unsafe { (*(tf as *const TickFunction)).prereq_num > 0 };
    DIRECT_STATE.with(|cell| {
        if let Ok(mut st) = cell.try_borrow_mut() {
            if st.in_frame {
                st.removed.push(tf);
                REMOVED_COUNT.fetch_add(1, Ordering::Relaxed);
            }
            if st.depended_on.contains(tf) {
                need_prereq = true;
            }
            if inc && st.cached_valid && !need_prereq {
                st.pending_removes.push(tf);
            } else {
                TICKS_DIRTY.store(true, Ordering::Relaxed);
            }
        } else {
            TICKS_DIRTY.store(true, Ordering::Relaxed);
        }
    });
    if need_prereq {
        PREREQS_DIRTY.store(true, Ordering::Relaxed);
        TICKS_DIRTY.store(true, Ordering::Relaxed);
    }
    original(level, tf);
}

extern "C" fn add_tick_function(level: usize, tf: usize) {
    let original: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(ADD_TICK_FN_ORIG.load(Ordering::Relaxed)) };
    let inc = active(BIT_INCREMENTAL_TICKS);
    let (fast_before, fast_after_before) = if inc && level != 0 {
        unsafe { (*((level + 0x58 + 8) as *const i32), *((level + 0xa8 + 8) as *const i32)) }
    } else {
        (0, 0)
    };
    if level != 0 && active(BIT_ACTIVE_LEVELS_ONLY) {
        DIRECT_STATE.with(|cell| {
            if let Ok(mut st) = cell.try_borrow_mut() {
                if st.in_frame && unsafe { *((level + 0x1f8) as *const u8) } == 0 {
                    unsafe {
                        *((level + 0x1e8) as *mut f32) = st.cur_delta;
                        *((level + 0x1ec) as *mut i32) = st.cur_tick_type;
                        *((level + 0x1f0) as *mut i32) = 0;
                        *((level + 0x1f4) as *mut i32) = 2;
                        *((level + 0x1f8) as *mut u8) = 1;
                    }
                    st.note_active_context_level(level);
                }
            }
        });
    }
    original(level, tf);
    let has_prereq = tf != 0 && unsafe { (*(tf as *const TickFunction)).prereq_num > 0 };
    if has_prereq {
        PREREQS_DIRTY.store(true, Ordering::Relaxed);
        TICKS_DIRTY.store(true, Ordering::Relaxed);
    }
    let fast_changed = inc && level != 0 && unsafe {
        *((level + 0x58 + 8) as *const i32) != fast_before || *((level + 0xa8 + 8) as *const i32) != fast_after_before
    };
    if fast_changed {
        TICKS_DIRTY.store(true, Ordering::Relaxed);
    }
    DIRECT_STATE.with(|cell| {
        if let Ok(mut st) = cell.try_borrow_mut() {
            if st.in_frame {
                NEWLY_SPAWNED_DIRTY.store(true, Ordering::Relaxed);
            }
            if inc && st.cached_valid && !has_prereq && !fast_changed && tf != 0 {
                st.pending_adds.push(tf as *mut TickFunction);
            } else if !inc {
                TICKS_DIRTY.store(true, Ordering::Relaxed);
            }
        } else {
            TICKS_DIRTY.store(true, Ordering::Relaxed);
            NEWLY_SPAWNED_DIRTY.store(true, Ordering::Relaxed);
        }
    });
}

extern "C" fn add_prerequisite(this: usize, target_obj: usize, target_tf: usize) {
    let original: extern "C" fn(usize, usize, usize) = unsafe { std::mem::transmute(ADD_PREREQ_ORIG.load(Ordering::Relaxed)) };
    PREREQS_DIRTY.store(true, Ordering::Relaxed);
    TICKS_DIRTY.store(true, Ordering::Relaxed);
    original(this, target_obj, target_tf);
}

extern "C" fn set_tick_function_enable(this: usize, enabled: u8) {
    let original: extern "C" fn(usize, u8) = unsafe { std::mem::transmute(SET_TICK_ENABLE_ORIG.load(Ordering::Relaxed)) };
    original(this, enabled);
    if !active(BIT_INCREMENTAL_TICKS) {
        TICKS_DIRTY.store(true, Ordering::Relaxed);
        return;
    }
    // Disabling needs zero list work: run_tick_group already checks `(flags_0a & 1) == 0` in 1 ns.
    if enabled == 0 || this == 0 {
        return;
    }
    DIRECT_STATE.with(|cell| {
        if let Ok(mut st) = cell.try_borrow_mut() {
            if st.cached_valid && !st.cached_loc.contains_key(&this) {
                st.pending_adds.push(this as *mut TickFunction);
            }
        } else {
            TICKS_DIRTY.store(true, Ordering::Relaxed);
        }
    });
}

// ---------------------------------------------------------------------------
// 6b. Movement/distance-gated AShooterPlayerController::TickStasisForCharacter (0xf4e8c0)
// Runs a full-world UWorld::OverlapMultiInternalOctree sphere query (15,000-25,000 cm)
// 120 times/sec per player just to refresh LastUnstasisTime (multi-second stasis timeout).
// Skipping redundant queries when a player moved <250 cm within 0.25 s cuts octree queries 30x.
// ---------------------------------------------------------------------------
static TICK_STASIS_ORIG: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct FVector {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) z: f32,
}

#[derive(Clone, Copy)]
struct StasisEntry {
    character: usize,
    x: f32,
    y: f32,
    z: f32,
    last_time: f64,
    valid: bool,
}

struct StasisCache {
    world: usize,
    entries: [StasisEntry; 256],
    next_evict: usize,
}

impl StasisCache {
    const fn new() -> Self {
        Self {
            world: 0,
            entries: [StasisEntry { character: 0, x: 0.0, y: 0.0, z: 0.0, last_time: 0.0, valid: false }; 256],
            next_evict: 0,
        }
    }
}

thread_local! {
    static STASIS_CACHE: RefCell<StasisCache> = const { RefCell::new(StasisCache::new()) };
}

extern "C" fn tick_stasis_for_character(world: usize, character: usize, at: FVector) {
    let original: extern "C" fn(usize, usize, FVector) =
        unsafe { std::mem::transmute(TICK_STASIS_ORIG.load(Ordering::Relaxed)) };
    let root_loc = if character == 0 { None } else { actor_location(character) };
    note_viewer(root_loc.unwrap_or(at));
    if !active(BIT_STASIS_THROTTLE) || world == 0 {
        original(world, character, at);
        return;
    }
    let world_time = unsafe { *((world + 0xad0) as *const f64) };
    let loc = match (character, root_loc) {
        (0, _) => at,
        (_, Some(l)) => l,
        _ => {
            original(world, character, at);
            return;
        }
    };

    const MAX_DIST_SQ: f32 = 250.0 * 250.0; // 2.5 m inside a 150-250 m stasis sphere
    const REFRESH_SECS: f64 = 0.75; // 1.33 Hz stationary refresh vs 10-15 s stasis grace period (immediate on >2.5 m move)

    let should_skip = STASIS_CACHE.with(|cell| {
        let mut sc = cell.borrow_mut();
        if sc.world != world {
            sc.world = world;
            for e in &mut sc.entries {
                e.valid = false;
            }
            sc.next_evict = 0;
        }
        let mut match_idx: Option<usize> = None;
        let mut free_idx: Option<usize> = None;
        for (i, e) in sc.entries.iter().enumerate() {
            if !e.valid {
                if free_idx.is_none() {
                    free_idx = Some(i);
                }
                continue;
            }
            if character != 0 {
                if e.character == character {
                    match_idx = Some(i);
                    break;
                }
            } else if e.character == 0 {
                let dx = loc.x - e.x;
                let dy = loc.y - e.y;
                let dz = loc.z - e.z;
                if dx * dx + dy * dy + dz * dz < MAX_DIST_SQ {
                    match_idx = Some(i);
                    break;
                }
            }
        }
        if let Some(i) = match_idx {
            let e = &mut sc.entries[i];
            let dx = loc.x - e.x;
            let dy = loc.y - e.y;
            let dz = loc.z - e.z;
            let dt = world_time - e.last_time;
            if dt >= 0.0 && dt < REFRESH_SECS && (dx * dx + dy * dy + dz * dz) < MAX_DIST_SQ {
                return true;
            }
            e.x = loc.x;
            e.y = loc.y;
            e.z = loc.z;
            e.last_time = world_time;
            return false;
        }
        let slot = free_idx.unwrap_or_else(|| {
            let s = sc.next_evict;
            sc.next_evict = (s + 1) & 255;
            s
        });
        sc.entries[slot] = StasisEntry { character, x: loc.x, y: loc.y, z: loc.z, last_time: world_time, valid: true };
        false
    });

    if !should_skip {
        original(world, character, at);
    }
}

/// Where an actor stands: its root component's world location, unless the component
/// computes a custom one (then the caller falls back to what it already has).
pub(crate) fn actor_location(actor: usize) -> Option<FVector> {
    let root = unsafe { *((actor + 0x248) as *const usize) };
    if root == 0 || (unsafe { *((root + 0x100) as *const u8) } & 1) != 0 {
        return None;
    }
    Some(unsafe { *((root + 0xe0) as *const FVector) })
}

/// Every player's position, noted each frame by TickStasisForCharacter (the engine
/// calls it per player per tick, dead or alive). An entry counts for VIEWER_FRAMES.
struct Viewer {
    at: FVector,
    frame: u64,
}
const VIEWER_SLOTS: usize = 128;
const VIEWER_FRAMES: u64 = 30;
static VIEWERS: Mutex<([Viewer; VIEWER_SLOTS], usize)> =
    Mutex::new(([const { Viewer { at: FVector { x: 0.0, y: 0.0, z: 0.0 }, frame: 0 } }; VIEWER_SLOTS], 0));

fn note_viewer(at: FVector) {
    let frame = gframe_counter();
    let Ok(mut v) = VIEWERS.lock() else { return };
    let i = v.1;
    v.0[i] = Viewer { at, frame };
    v.1 = (i + 1) % VIEWER_SLOTS;
}

pub(crate) fn active_viewer_positions() -> Vec<FVector> {
    let frame = gframe_counter();
    let Ok(v) = VIEWERS.lock() else { return Vec::new() };
    v.0.iter()
        .filter(|e| e.frame != 0 && frame.wrapping_sub(e.frame) <= VIEWER_FRAMES)
        .map(|e| e.at)
        .collect()
}

pub(crate) fn nearest_viewer_dist_cm(at: FVector) -> Option<f32> {
    let frame = gframe_counter();
    let Ok(v) = VIEWERS.lock() else { return None };
    let mut best_sq = f32::INFINITY;
    for e in v.0.iter() {
        if e.frame != 0 && frame.wrapping_sub(e.frame) <= VIEWER_FRAMES {
            let (dx, dy, dz) = (at.x - e.at.x, at.y - e.at.y, at.z - e.at.z);
            let d2 = dx * dx + dy * dy + dz * dz;
            if d2 < best_sq {
                best_sq = d2;
            }
        }
    }
    if best_sq.is_finite() { Some(best_sq.sqrt()) } else { None }
}

fn viewer_within(at: FVector, dist: f32) -> bool {
    let frame = gframe_counter();
    let Ok(v) = VIEWERS.lock() else { return true };
    v.0.iter().any(|e| {
        e.frame != 0 && frame.wrapping_sub(e.frame) <= VIEWER_FRAMES && {
            let (dx, dy, dz) = (at.x - e.at.x, at.y - e.at.y, at.z - e.at.z);
            dx * dx + dy * dy + dz * dz < dist * dist
        }
    })
}

// ---------------------------------------------------------------------------
// 6c. APrimalBuff::Tick (0x9b48e0) skips buffs that belong to no one while no player is near
// World hazards (Genesis' underwater cyclones, bubble and cyclone boxes, volcano
// eruptions) are buffs with no instigator and no target, so the engine never stasises
// them. On an empty Genesis 1 their ticks ran octree queries of up to 615 m that
// returned 1,500 stasised creatures and walked them in Blueprint: 12.6 s of game thread
// per 5 min, single ticks up to 200 ms. Far from every player such a buff only touches
// stasised things, so it waits, like they do, until a player comes within
// BUFF_NEAR_CM (the largest query measured, 615 m, plus the 250 m stasis sphere).
// Buffs whose class has its own native Tick (missions, grapples, companions) always tick.
// ---------------------------------------------------------------------------
static BUFF_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
const BUFF_TICK_ADDR: usize = 0x9b48e0;
const BUFF_TICK_VSLOT: usize = 189;
const BUFF_INSTIGATOR_OFF: usize = 0x218;
const BUFF_TARGET_INDEX_OFF: usize = 0x548;
const BUFF_NEAR_CM: f32 = 100_000.0;

extern "C" fn primal_buff_tick(buff: usize, dt: f32) {
    let original: extern "C" fn(usize, f32) = unsafe { std::mem::transmute(BUFF_TICK_ORIG.load(Ordering::Relaxed)) };
    if active(BIT_FAR_BUFFS) && ownerless_buff(buff) {
        if let Some(at) = actor_location(buff) {
            if !viewer_within(at, BUFF_NEAR_CM) {
                return;
            }
        }
    }
    original(buff, dt);
}

fn ownerless_buff(buff: usize) -> bool {
    unsafe {
        let vtable = *(buff as *const usize);
        *((buff + BUFF_INSTIGATOR_OFF) as *const usize) == 0
            && *((buff + BUFF_TARGET_INDEX_OFF) as *const i32) < 0
            && *((vtable + BUFF_TICK_VSLOT * 8) as *const usize) == BUFF_TICK_ADDR
    }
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

pub(crate) fn fname_eq_ascii(name_idx: i32, target: &[u8]) -> bool {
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
        let enabled = active(BIT_STASIS_TIMERS);
        if !enabled || (gframe_counter() & 7) == 0 {
            let set_orig: extern "C" fn(usize, *const TimerUnifiedDelegate, u8) =
                unsafe { std::mem::transmute(SET_NEXT_TICK_ORIG.load(Ordering::Relaxed)) };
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
    }
    original(mgr, delta);
}

/// Flushes any parked next-tick timers back into the engine before a hot-swap so
/// zero Blueprint timers are dropped between `libarkfix.so` generations.
fn flush_parked_timers() {
    let set_orig_addr = SET_NEXT_TICK_ORIG.load(Ordering::Relaxed);
    if set_orig_addr == 0 || PARKED_TIMER_COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    let set_orig: extern "C" fn(usize, *const TimerUnifiedDelegate, u8) = unsafe { std::mem::transmute(set_orig_addr) };
    let items: Vec<ParkedNextTick> = {
        let mut st = stasis_timers().lock().unwrap();
        PARKED_TIMER_COUNT.store(0, Ordering::Relaxed);
        std::mem::take(&mut st.parked)
    };
    for item in items {
        if item.mgr != 0 && unsafe { weak_ptr_get(&item.del.weak) } != 0 {
            set_orig(item.mgr, &item.del, item.allow_dup);
        }
    }
}

// ---------------------------------------------------------------------------
// 8. Zero-syscall SYS_gettid across all 53 syscall@plt sites (IsInGameThread, etc.)
// UE4.5 Linux calls syscall(SYS_gettid) on every Blueprint ProcessEvent / TaskGraph
// thread check (~5.4% of total game-thread CPU in kernel do_syscall_64).
// ---------------------------------------------------------------------------
const SYSCALL_PLT_ADDR: usize = 0x6471f0;
pub(crate) const SYSCALL_GOT_ADDR: usize = 0x5824780;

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

unsafe fn install_fast_gettid(real: usize) -> Result<(), &'static str> {
    let plt = unsafe { std::slice::from_raw_parts(SYSCALL_PLT_ADDR as *const u8, 6) };
    if plt != [0xff, 0x25, 0x8a, 0xd5, 0x1d, 0x05] {
        return Err("syscall@plt bytes don't match this build");
    }
    if real == 0 {
        return Err("real syscall address is null");
    }
    REAL_SYSCALL_PTR.store(real, Ordering::Release);
    unsafe { (*(SYSCALL_GOT_ADDR as *const AtomicUsize)).store(arkfix_syscall_trampoline as *const () as usize, Ordering::Release) };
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

static ACTOR_EXEC_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
static COMP_EXEC_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
static CHECK_REPOP_ORIG: AtomicUsize = AtomicUsize::new(0);
static PROCESS_LATENT_ORIG: AtomicUsize = AtomicUsize::new(0);

extern "C" fn adaptive_actor_exec_tick(tf: usize, mut delta: f32, tick_type: i32, thread: i32, comp_ev: usize) {
    let original: extern "C" fn(usize, f32, i32, i32, usize) =
        unsafe { std::mem::transmute(ACTOR_EXEC_TICK_ORIG.load(Ordering::Relaxed)) };
    if thread != 2 || tf < 0x10000 || (!active(BIT_ADAPTIVE_TICK) && !census::is_active()) {
        original(tf, delta, tick_type, thread, comp_ev);
        return;
    }
    let actor = unsafe { *((tf + 0x40) as *const usize) };
    if actor < 0x10000 || (unsafe { *((actor + 9) as *const u8) } & 0x41) != 0 || unsafe { actor_is_stasised(actor) } {
        return;
    }
    if active(BIT_ADAPTIVE_TICK) {
        match ADAPTIVE.with(|a| unsafe { a.borrow_mut().eval_actor_tick(tf, actor, delta) }) {
            adaptive::TickAction::Skip => return,
            adaptive::TickAction::Run(eff_dt) => delta = eff_dt,
        }
    }
    if !census::is_active() {
        original(tf, delta, tick_type, thread, comp_ev);
        return;
    }
    let grp = unsafe { *((tf + 8) as *const u8) };
    let prep = CENSUS.with(|c| unsafe { c.borrow_mut().before_actor_tick(tf, actor, grp) });
    original(tf, delta, tick_type, thread, comp_ev);
    CENSUS.with(|c| unsafe { c.borrow_mut().after_tick(prep) });
}

extern "C" fn adaptive_comp_exec_tick(comp: usize, tick_type: i32, tf: usize, comp_ev: usize, mut delta: f32) {
    let original: extern "C" fn(usize, i32, usize, usize, f32) =
        unsafe { std::mem::transmute(COMP_EXEC_TICK_ORIG.load(Ordering::Relaxed)) };
    if comp < 0x10000 || tf < 0x10000 || (!active(BIT_ADAPTIVE_TICK) && !census::is_active()) {
        original(comp, tick_type, tf, comp_ev, delta);
        return;
    }
    if active(BIT_ADAPTIVE_TICK) {
        match ADAPTIVE.with(|a| unsafe { a.borrow_mut().eval_comp_tick(tf, comp, delta) }) {
            adaptive::TickAction::Skip => return,
            adaptive::TickAction::Run(eff_dt) => delta = eff_dt,
        }
    }
    if !census::is_active() {
        original(comp, tick_type, tf, comp_ev, delta);
        return;
    }
    let grp = unsafe { *((tf + 8) as *const u8) };
    let prep = CENSUS.with(|c| unsafe { c.borrow_mut().before_comp_tick(tf, comp, grp) });
    original(comp, tick_type, tf, comp_ev, delta);
    CENSUS.with(|c| unsafe { c.borrow_mut().after_tick(prep) });
}

/// `AShooterGameMode::CheckForRepopulation` (`0xe7adb0`) runs 50 octree overlap queries
/// EVERY tick (6,000/s at 120 Hz) for harvested trees/rocks that regrow over 30–60 min.
/// Running it at 10 Hz (500 nodes/s) removes ~92% of that octree work identically.
extern "C" fn fast_check_repopulation(gm: usize) {
    let original: extern "C" fn(usize) =
        unsafe { std::mem::transmute(CHECK_REPOP_ORIG.load(Ordering::Relaxed)) };
    if !active(BIT_FAST_REPOP) {
        original(gm);
        return;
    }
    thread_local! {
        static LAST_REPOP: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
    }
    let now = std::time::Instant::now();
    let due = LAST_REPOP.with(|c| match c.get() {
        Some(t) if now.duration_since(t).as_millis() < 100 => false,
        _ => {
            c.set(Some(now));
            true
        }
    });
    if due {
        original(gm);
    }
}

/// `FWeakObjectPtr::operator==` (Linux `0xee9280`) is true for equal index+serial OR when
/// both sides are invalid; `IsValid` (`0x1d56ae0`) fails on `RF_Unreachable` (`0x100`) or
/// `RF_PendingKill` (`0x4000`). A lookup for such an object can match a stale key, which
/// the read-only probe below does not model.
#[inline]
pub(crate) fn latent_lookup_may_match_stale(obj_flags: u32) -> bool {
    obj_flags & 0x4100 != 0
}

/// Pure hash-bucket probe matching `FLatentActionManager::ObjectToActionListMap`
/// (`TMap<FWeakObjectPtr, TMultiMap<int, FPendingLatentAction*>>`, 96-byte entries,
/// `HashNextId` at `+0x58`, bucket index `(idx ^ serial) & (hash_size - 1)`).
#[inline]
pub(crate) fn latent_bucket_contains(
    hash_buckets: &[i32],
    entries: &[u8],
    obj_idx: i32,
    serial: i32,
) -> bool {
    let hash_size = hash_buckets.len();
    if hash_size == 0 || (hash_size & (hash_size - 1)) != 0 || serial == 0 {
        return false;
    }
    let bucket = ((obj_idx ^ serial) as usize) & (hash_size - 1);
    let mut slot = hash_buckets[bucket];
    let mut steps = 0usize;
    while slot >= 0 && steps < 64 {
        let base = (slot as usize).saturating_mul(96);
        if base + 96 > entries.len() {
            return true; // malformed layout: fall back to engine
        }
        let e_idx = i32::from_ne_bytes(entries[base..base + 4].try_into().unwrap());
        let e_ser = i32::from_ne_bytes(entries[base + 4..base + 8].try_into().unwrap());
        if e_idx == obj_idx && e_ser == serial {
            return true;
        }
        slot = i32::from_ne_bytes(entries[base + 0x58..base + 0x5c].try_into().unwrap());
        steps += 1;
    }
    steps >= 64
}

/// `FLatentActionManager::ProcessLatentActions` (`0x26eaf40`) is called on every
/// `AActor::Tick`. When `ObjectsToRemove` is empty and `InObject != NULL`, stock UE4.5
/// probes `ProcessedThisFrame`, calls `FWeakObjectPtr::operator=` (allocating a serial
/// number under `lock xadd`), and only then discovers `InObject` isn't in
/// `ObjectToActionListMap` — returning without touching `ProcessedThisFrame`. Checking
/// `ObjectToActionListMap` read-only first is 100% semantically identical and skips 99.9%
/// of calls in ~3 ns.
extern "C" fn fast_process_latent_actions(mgr: usize, in_obj: usize, dt: f32) {
    let original: extern "C" fn(usize, usize, f32) =
        unsafe { std::mem::transmute(PROCESS_LATENT_ORIG.load(Ordering::Relaxed)) };
    if !active(BIT_FAST_LATENT) || mgr < 0x10000 || in_obj < 0x10000 {
        original(mgr, in_obj, dt);
        return;
    }
    unsafe {
        // ObjectsToRemove.Num() at +0xa8: if non-empty, let original drain removals. An
        // unreachable or pending-kill InObject (ObjectFlags 0x100 | 0x4000) makes the engine's
        // key compare (Linux 0xee9280) also match any stale key, so only the engine decides it.
        if *((mgr + 0xa8) as *const i32) != 0 || latent_lookup_may_match_stale(*((in_obj + 8) as *const u32)) {
            original(mgr, in_obj, dt);
            return;
        }
        let array_num = *((mgr + 0x08) as *const i32);
        let num_free = *((mgr + 0x34) as *const i32);
        let hash_size = *((mgr + 0x48) as *const i32);
        if array_num <= num_free || array_num <= 0 || hash_size <= 0 {
            return;
        }
        // Read existing UObject serial number without allocating one (`GUObjectArray` Linux:
        // Objects chunks at 0x595b7f0, NumElements at 0x595b804, 65536 items/chunk, 16B/item).
        let idx = *((in_obj + 0x0c) as *const i32);
        let max_elems = *(0x595b804usize as *const i32);
        if idx < 0 || idx >= max_elems {
            return;
        }
        let chunks = *(0x595b7f0usize as *const *const usize);
        if chunks.is_null() {
            original(mgr, in_obj, dt);
            return;
        }
        let chunk = *chunks.add((idx as usize) >> 16);
        if chunk < 0x10000 {
            return;
        }
        let serial = *((chunk + ((idx as usize & 0xffff) << 4) + 8) as *const i32);
        if serial == 0 {
            // Never had an FWeakObjectPtr, so cannot be a key in ObjectToActionListMap.
            return;
        }
        let data = *(mgr as *const usize);
        if data < 0x10000 {
            return;
        }
        let sec = *((mgr + 0x40) as *const usize);
        let hash_ptr = if sec != 0 { sec } else { mgr + 0x38 };
        let hash_buckets = std::slice::from_raw_parts(hash_ptr as *const i32, hash_size as usize);
        let entries = std::slice::from_raw_parts(data as *const u8, (array_num as usize) * 96);
        if !latent_bucket_contains(hash_buckets, entries, idx, serial) {
            return;
        }
    }
    original(mgr, in_obj, dt);
}

fn fixes() -> [Fix; 30] {
    [
        Fix {
            name: "FActorTickFunction::ExecuteTick observation-driven adaptive tick engine",
            addr: 0x2516980,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56]),
            replacement: adaptive_actor_exec_tick as *const () as usize,
            original: &ACTOR_EXEC_TICK_ORIG,
        },
        Fix {
            name: "FActorComponentTickFunction::ExecuteTickHelper observation-driven adaptive tick engine",
            addr: 0x252abd0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: adaptive_comp_exec_tick as *const () as usize,
            original: &COMP_EXEC_TICK_ORIG,
        },
        Fix {
            name: "AShooterGameMode::CheckForRepopulation runs at 10 Hz (500 nodes/s) instead of 120 Hz",
            addr: 0xe7adb0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56]),
            replacement: fast_check_repopulation as *const () as usize,
            original: &CHECK_REPOP_ORIG,
        },
        Fix {
            name: "FLatentActionManager::ProcessLatentActions O(1) read-only skip when actor has no latent actions",
            addr: 0x26eaf40,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56]),
            replacement: fast_process_latent_actions as *const () as usize,
            original: &PROCESS_LATENT_ORIG,
        },
        Fix {
            name: "AShooterGameMode::PreLogin closes a rejoining account's dead connection instead of refusing it",
            addr: 0xe6b350,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: pre_login as *const () as usize,
            original: &PRE_LOGIN_ORIG,
        },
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
            name: "FTickTaskLevel::AddTickFunction marks prerequisite index dirty only when needed",
            addr: 0x2960c80,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x53, 0x50]),
            replacement: add_tick_function as *const () as usize,
            original: &ADD_TICK_FN_ORIG,
        },
        Fix {
            name: "FTickFunction::AddPrerequisite marks prerequisite index dirty",
            addr: 0x2919df0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: add_prerequisite as *const () as usize,
            original: &ADD_PREREQ_ORIG,
        },
        Fix {
            name: "FTickFunction::SetTickFunctionEnable invalidates persistent tick lists",
            addr: 0x2919d80,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56]),
            replacement: set_tick_function_enable as *const () as usize,
            original: &SET_TICK_ENABLE_ORIG,
        },
        Fix {
            name: "AShooterPlayerController::TickStasisForCharacter skips redundant octree sphere queries",
            addr: 0xf4e8c0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: tick_stasis_for_character as *const () as usize,
            original: &TICK_STASIS_ORIG,
        },
        Fix {
            name: "APrimalBuff::Tick skips buffs that belong to no one while no player is within 1 km",
            addr: BUFF_TICK_ADDR,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: primal_buff_tick as *const () as usize,
            original: &BUFF_TICK_ORIG,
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
        Fix {
            name: "PhysX NpPhysics::createScene tunes dynamic AABB rebuildHint=100 (eSAP kept, eMBP opt-in)",
            addr: 0x3ad8520,
            prologue: Prologue(&[0x55, 0x41, 0x57, 0x41, 0x56, 0x53]),
            replacement: px_create_scene as *const () as usize,
            original: &PX_CREATE_SCENE_ORIG,
        },
        Fix {
            name: "FPhysScene::StartAsync skips simulating and synchronizing empty PST_Async PxScene",
            addr: 0x2c76c20,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: phys_scene_start_async as *const () as usize,
            original: &PHYS_START_ASYNC_ORIG,
        },
        Fix {
            name: "AShooterGameMode::Tick live-reloads gameplay UProperties without restart",
            addr: 0xe7e1e0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55]),
            replacement: game_mode_tick as *const () as usize,
            original: &GAME_MODE_TICK_ORIG,
        },
        Fix {
            name: "AShooterPlayerController::ServerGlobalCommand hands live mod answers to livemods",
            addr: 0xf7d1b0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: server_global_command as *const () as usize,
            original: &SERVER_GLOBAL_COMMAND_ORIG,
        },
        Fix {
            name: "ABasePlayerController::ServerCheat hands live mod answers to livemods",
            addr: 0x84bc10,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56]),
            replacement: server_cheat as *const () as usize,
            original: &SERVER_CHEAT_ORIG,
        },
        Fix {
            name: "AShooterGameMode::LoadWorld supports background standby handover gate",
            addr: 0xe688a0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55]),
            replacement: game_mode_load_world as *const () as usize,
            original: &LOAD_WORLD_ORIG,
        },
        Fix {
            name: "ULevel::RouteActorInitialize reports handover boot timing",
            addr: 0x26f2070,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55]),
            replacement: level_route_actor_init as *const () as usize,
            original: &ROUTE_ACTOR_INIT_ORIG,
        },
        Fix {
            name: "AShooterGameMode::BeginPlay reports handover boot timing",
            addr: 0xe85280,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53]),
            replacement: game_mode_begin_play as *const () as usize,
            original: &BEGIN_PLAY_ORIG,
        },
        Fix {
            name: "UWorld::LoadFromFile supports split-save warm/delta handover",
            addr: 0x2992ee0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56]),
            replacement: world_load_from_file as *const () as usize,
            original: &LOAD_FROM_FILE_ORIG,
        },
    ]
}

// ---------------------------------------------------------------------------
// 10. Live hot-reload of AShooterGameMode & APrimalWorldSettings UProperties
// Watches `/srv/ark/maps/<map>/live-settings.kv` (mtime check every 500 ms) and
// applies every matching scalar UProperty (Float, Bool, Int, Byte, Double, including
// fixed arrays like PerLevelStatsMultiplier_Player[7]) via UE4's own virtual
// UProperty::ImportText_Internal (vtable +0x278, verified from Linux UObject::LoadConfig)
// right on the game thread — zero restart, zero player disconnects.
// ---------------------------------------------------------------------------
static GAME_MODE_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
const GWARN_PTR_ADDR: usize = 0x59202c8;

pub(crate) fn fname_to_string(name_idx: i32) -> Option<String> {
    if name_idx < 0 {
        return None;
    }
    let names = FNameIndex::names_array()?;
    let ci = (name_idx as usize) >> 14;
    let ei = (name_idx as usize) & 0x3fff;
    if ci >= 256 {
        return None;
    }
    let chunk = names.chunks[ci];
    if chunk.is_null() {
        return None;
    }
    let entry = unsafe { *chunk.add(ei) };
    if entry.is_null() {
        return None;
    }
    let is_wide = unsafe { ((*entry).index & 1) != 0 };
    let mut s = String::with_capacity(32);
    if is_wide {
        let p = unsafe { (*entry).wide_ptr() };
        for i in 0..128 {
            let c = unsafe { *p.add(i) };
            if c == 0 {
                break;
            }
            if let Some(ch) = char::from_u32(c) {
                s.push(ch);
            }
        }
    } else {
        let p = unsafe { (*entry).ansi_ptr() };
        for i in 0..128 {
            let b = unsafe { *p.add(i) };
            if b == 0 {
                break;
            }
            s.push(b as char);
        }
    }
    Some(s)
}

fn live_settings_path() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("ARKFIX_LIVE_SETTINGS") {
        if !p.is_empty() {
            return Some(std::path::PathBuf::from(p));
        }
    }
    let raw = std::fs::read("/proc/self/cmdline").ok()?;
    for arg in raw.split(|&b| b == 0) {
        let s = std::str::from_utf8(arg).ok()?;
        if let Some(map) = s.strip_prefix("-AltSaveDirectoryName=") {
            if !map.is_empty() && !map.contains('/') && !map.contains("..") {
                return Some(std::path::PathBuf::from(format!("/srv/ark/maps/{map}/live-settings.kv")));
            }
        }
    }
    None
}

unsafe fn apply_uprops_on_object(obj: usize, kv: &[(String, Option<usize>, String)], applied: &mut Vec<String>) {
    if obj == 0 {
        return;
    }
    let cls = unsafe { *((obj + 0x10) as *const usize) };
    if cls == 0 {
        return;
    }
    let gwarn = unsafe { *(GWARN_PTR_ADDR as *const usize) };
    let mut prop = unsafe { *((cls + 0x60) as *const usize) }; // UStruct::PropertyLink
    let mut steps = 0usize;
    while prop != 0 && steps < 4096 {
        steps += 1;
        let next = unsafe { *((prop + 0x50) as *const usize) }; // UProperty::PropertyLinkNext
        let pcls = unsafe { *((prop + 0x10) as *const usize) };
        if pcls != 0 {
            let pcls_idx = unsafe { *((pcls + 0x18) as *const i32) };
            let is_scalar = fname_eq_ascii(pcls_idx, b"FloatProperty")
                || fname_eq_ascii(pcls_idx, b"BoolProperty")
                || fname_eq_ascii(pcls_idx, b"IntProperty")
                || fname_eq_ascii(pcls_idx, b"ByteProperty")
                || fname_eq_ascii(pcls_idx, b"DoubleProperty");
            if is_scalar {
                let pname_idx = unsafe { *((prop + 0x18) as *const i32) };
                if let Some(pname) = fname_to_string(pname_idx) {
                    let pname_l = pname.to_ascii_lowercase();
                    let pname_nob = pname_l.strip_prefix('b').unwrap_or(&pname_l);
                    let array_dim = unsafe { *((prop + 0x30) as *const i32) }.max(1) as usize;
                    let elem_size = unsafe { *((prop + 0x34) as *const i32) }.max(0) as usize;
                    let offset = unsafe { *((prop + 0x4c) as *const i32) };
                    if offset >= 0 && elem_size > 0 {
                        let vt = unsafe { *(prop as *const *const usize) };
                        let import_fn: extern "C" fn(usize, *const u32, usize, i32, usize, usize) -> *const u32 =
                            unsafe { std::mem::transmute(*vt.byte_add(0x278)) };
                        for (k_lower, idx_opt, val) in kv {
                            let matched = k_lower == &pname_l
                                || k_lower == pname_nob
                                || (k_lower.starts_with('b') && &k_lower[1..] == pname_nob);
                            if !matched {
                                continue;
                            }
                            let idx = idx_opt.unwrap_or(0);
                            if idx >= array_dim {
                                continue;
                            }
                            let data_ptr = obj + (offset as usize) + idx * elem_size;
                            let mut wide: Vec<u32> = val.chars().map(|c| c as u32).collect();
                            wide.push(0);
                            let res = import_fn(prop, wide.as_ptr(), data_ptr, 0, obj, gwarn);
                            if !res.is_null() {
                                let label = match idx_opt {
                                    Some(i) => format!("{pname}[{i}]"),
                                    None => pname.clone(),
                                };
                                if !applied.contains(&label) {
                                    applied.push(label);
                                }
                            }
                        }
                    }
                }
            }
        }
        prop = next;
    }
}

fn maybe_apply_live_settings(gm: usize) {
    use std::time::{Instant, UNIX_EPOCH};
    thread_local! {
        static LAST_CHECK: Cell<Option<Instant>> = const { Cell::new(None) };
        static LAST_MTIME: Cell<(u64, u32)> = const { Cell::new((0, 0)) };
        static LIVE_PATH: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
        static PATH_INIT: Cell<bool> = const { Cell::new(false) };
    }
    let now = Instant::now();
    let should_check = LAST_CHECK.with(|c| match c.get() {
        Some(t) if now.duration_since(t).as_millis() < 500 => false,
        _ => {
            c.set(Some(now));
            true
        }
    });
    if !should_check {
        return;
    }
    let path = PATH_INIT.with(|init| {
        if !init.get() {
            init.set(true);
            let p = live_settings_path();
            LIVE_PATH.with(|lp| *lp.borrow_mut() = p);
        }
        LIVE_PATH.with(|lp| lp.borrow().clone())
    });
    let Some(path) = path else { return };
    let Ok(meta) = std::fs::metadata(&path) else { return };
    let Ok(mod_t) = meta.modified() else { return };
    let dur = mod_t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let mtime = (dur.as_secs(), dur.subsec_nanos());
    let changed = LAST_MTIME.with(|m| {
        if m.get() == mtime {
            false
        } else {
            m.set(mtime);
            true
        }
    });
    if !changed {
        return;
    }
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let mut kv: Vec<(String, Option<usize>, String)> = Vec::new();
    let mut diff_offset: Option<f32> = None;
    let mut override_diff: Option<f32> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let k = k.trim();
        let v = v.trim();
        if k.is_empty() || v.is_empty() {
            continue;
        }
        if k.eq_ignore_ascii_case("DifficultyOffset") {
            diff_offset = v.parse::<f32>().ok();
        } else if k.eq_ignore_ascii_case("OverrideOfficialDifficulty") {
            override_diff = v.parse::<f32>().ok();
        }
        if let Some((base, rest)) = k.split_once('[') {
            if let Some(idx_s) = rest.strip_suffix(']') {
                if let Ok(idx) = idx_s.parse::<usize>() {
                    kv.push((base.to_ascii_lowercase(), Some(idx), v.to_string()));
                    continue;
                }
            }
        }
        kv.push((k.to_ascii_lowercase(), None, v.to_string()));
    }
    // Derive AShooterGameMode::DifficultyValue / DifficultyValueMax + APrimalWorldSettings::OverrideDifficultyMax
    // Only touch DifficultyValueMax when OverrideOfficialDifficulty > 0 so maps whose native
    // maxDifficulty is 5.0 (Ragnarok, Aberration, Extinction, Gen1/2) are never downgraded to 4.0.
    if let Some(max_d) = override_diff.filter(|&x| x > 0.0) {
        let off = diff_offset.unwrap_or(1.0).clamp(0.01, 1.0);
        let val = (off * max_d).max(0.2);
        kv.push(("difficultyvaluemax".into(), None, format!("{max_d}")));
        kv.push(("difficultyvalue".into(), None, format!("{val}")));
        kv.push(("overridedifficultymax".into(), None, format!("{max_d}")));
    }
    let mut applied = Vec::new();
    let ws = unsafe { (*hotswap::host().live_world_settings).load(Ordering::Relaxed) };
    unsafe {
        apply_uprops_on_object(gm, &kv, &mut applied);
        if ws != 0 {
            apply_uprops_on_object(ws, &kv, &mut applied);
        }
    }
    if let Some(dir) = path.parent() {
        let list_json: Vec<String> = applied.iter().map(|s| format!("\"{}\"", s.replace('"', "\\\""))).collect();
        let receipt = format!(
            "{{\"mtime_s\":{},\"mtime_ns\":{},\"count\":{},\"applied\":[{}]}}\n",
            mtime.0,
            mtime.1,
            applied.len(),
            list_json.join(",")
        );
        let tmp = dir.join("live-applied.json.tmp");
        let dst = dir.join("live-applied.json");
        if std::fs::write(&tmp, &receipt).is_ok() {
            let _ = std::fs::rename(&tmp, &dst);
        }
    }
    eprintln!("arkfix: live-applied {} settings from {}", applied.len(), path.display());
}

static LOAD_WORLD_ORIG: AtomicUsize = AtomicUsize::new(0);
static LOAD_FROM_FILE_ORIG: AtomicUsize = AtomicUsize::new(0);
static ROUTE_ACTOR_INIT_ORIG: AtomicUsize = AtomicUsize::new(0);
static BEGIN_PLAY_ORIG: AtomicUsize = AtomicUsize::new(0);
static FIRST_TICK_LOGGED: AtomicBool = AtomicBool::new(false);

pub(crate) fn load_from_file_orig() -> usize {
    LOAD_FROM_FILE_ORIG.load(Ordering::Relaxed)
}

pub(crate) fn route_actor_init_orig() -> usize {
    ROUTE_ACTOR_INIT_ORIG.load(Ordering::Relaxed)
}

pub(crate) fn invalidate_tick_caches() {
    TICKS_DIRTY.store(true, Ordering::Release);
    PREREQS_DIRTY.store(true, Ordering::Release);
    NEWLY_SPAWNED_DIRTY.store(true, Ordering::Release);
}

extern "C" fn world_load_from_file(world: usize, map_file: usize) -> bool {
    let orig: extern "C" fn(usize, usize) -> bool = unsafe { std::mem::transmute(LOAD_FROM_FILE_ORIG.load(Ordering::Relaxed)) };
    handover::on_load_from_file(world, map_file, orig)
}

extern "C" fn game_mode_load_world(gm: usize) -> bool {
    let timing = handover::boot_timing();
    if timing {
        eprintln!("arkfix: boot +{:.0} ms: LoadWorld enter", handover::since_boot_ms());
    }
    handover::wait_at_load_world();
    let t0 = std::time::Instant::now();
    let original: extern "C" fn(usize) -> bool = unsafe { std::mem::transmute(LOAD_WORLD_ORIG.load(Ordering::Relaxed)) };
    let ok = original(gm);
    if timing {
        eprintln!("arkfix: boot +{:.0} ms: LoadWorld exit ({:.1} ms, ok={ok})", handover::since_boot_ms(), t0.elapsed().as_secs_f64() * 1000.0);
    }
    ok
}

extern "C" fn level_route_actor_init(level: usize) {
    let timing = handover::boot_timing();
    let t0 = std::time::Instant::now();
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(ROUTE_ACTOR_INIT_ORIG.load(Ordering::Relaxed)) };
    original(level);
    if timing {
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        if ms >= 50.0 {
            eprintln!("arkfix: boot +{:.0} ms: RouteActorInitialize ({ms:.1} ms)", handover::since_boot_ms());
        }
    }
}

extern "C" fn game_mode_begin_play(gm: usize) {
    let timing = handover::boot_timing();
    let t0 = std::time::Instant::now();
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(BEGIN_PLAY_ORIG.load(Ordering::Relaxed)) };
    original(gm);
    if timing {
        eprintln!("arkfix: boot +{:.0} ms: GameMode::BeginPlay ({:.1} ms)", handover::since_boot_ms(), t0.elapsed().as_secs_f64() * 1000.0);
    }
}

extern "C" fn game_mode_tick(gm: usize, delta: f32) {
    if !FIRST_TICK_LOGGED.swap(true, Ordering::Relaxed) {
        handover::wait_at_first_tick();
        if handover::boot_timing() {
            eprintln!("arkfix: boot +{:.0} ms: first GameMode::Tick (live)", handover::since_boot_ms());
        }
    }
    let original: extern "C" fn(usize, f32) =
        unsafe { std::mem::transmute(GAME_MODE_TICK_ORIG.load(Ordering::Relaxed)) };
    original(gm, delta);
    if gm != 0 {
        save::tick(gm);
        maybe_apply_live_settings(gm);
        unsafe { (hotswap::host().tick_livemods_fn)(gm) };
    }
}

static SERVER_GLOBAL_COMMAND_ORIG: AtomicUsize = AtomicUsize::new(0);
static SERVER_CHEAT_ORIG: AtomicUsize = AtomicUsize::new(0);

extern "C" fn server_cheat(pc: usize, text: usize) {
    eprintln!("arkfix: ServerCheat from {pc:#x}");
    to_livemods_or(&SERVER_CHEAT_ORIG, pc, text)
}

/// `AShooterPlayerController::ServerGlobalCommand_Implementation(const FString&)`: the
/// DLL's answers to live mod installs (`arkmods ...`) go to the livemods library and
/// stop here; everything else runs as before.
extern "C" fn server_global_command(pc: usize, text: usize) {
    eprintln!("arkfix: ServerGlobalCommand from {pc:#x}");
    to_livemods_or(&SERVER_GLOBAL_COMMAND_ORIG, pc, text)
}

fn to_livemods_or(orig: &AtomicUsize, pc: usize, text: usize) {
    let cmd = unsafe { (*hotswap::host().livemods_command).load(Ordering::Acquire) };
    if cmd != 0 {
        let f: unsafe extern "C" fn(usize, usize) -> bool = unsafe { std::mem::transmute(cmd) };
        if unsafe { f(pc, text) } {
            return;
        }
    }
    let original: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(orig.load(Ordering::Relaxed)) };
    original(pc, text);
}

pub(crate) fn livemods_path() -> Option<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("ARKFIX_LIVEMODS").filter(|p| !p.is_empty()) {
        return Some(p.into());
    }
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    if unsafe { libc::dladdr(livemods_path as *const libc::c_void, &mut info) } == 0 || info.dli_fname.is_null() {
        return None;
    }
    let me = std::path::PathBuf::from(unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_str().ok()?);
    Some(me.with_file_name("liblivemods.so"))
}

// ---------------------------------------------------------------------------
// Rejoin after a crash (AShooterGameMode::PreLogin @ 0xe6b350)
// PreLogin and ExtraPreLoginChecksBeforeWelcomePlayer refuse a login whose Steam id
// already has a connection ("There is already a player with this account connected!").
// A client that dies while joining or loading the map (measured: killed 20 s after the
// join) leaves its half-open connection until ConnectionTimeout (300 s in ARK's config),
// so the player is locked out for five minutes. Steam lets an account run the game in one
// place only, so when it logs in
// again its old connection is dead: run the engine's own UNetConnection::CleanUp on it
// (what the net driver does when a connection times out: Battleye disconnect, channels
// closed, PlayerController destroyed, GameMode::Logout, body left asleep), then let the
// game's checks run on the new login, which now pass.
// ---------------------------------------------------------------------------
static PRE_LOGIN_ORIG: AtomicUsize = AtomicUsize::new(0);
/// `UNetConnection::CleanUp`'s slot in the Linux vtable (Windows slot 87; two
/// destructor slots come before it on Linux), and the two functions that may sit there:
/// `UNetConnection::CleanUp` and `USteamNetConnection::CleanUp` (`pdbscan server linux`).
const CLEANUP_SLOT: usize = 89;
const CLEANUP_FNS: [usize; 2] = [0x272e5a0, 0x3524cf0];

/// `AShooterGameMode::PreLogin(Options, Address, UniqueId, ?, ErrorMessage, Connection)`.
extern "C" fn pre_login(gm: usize, options: usize, address: usize, unique_id: usize, arg4: usize, error: usize, conn: usize) {
    unsafe { drop_earlier_connections(unique_id, conn) };
    let original: extern "C" fn(usize, usize, usize, usize, usize, usize, usize) =
        unsafe { std::mem::transmute(PRE_LOGIN_ORIG.load(Ordering::Relaxed)) };
    original(gm, options, address, unique_id, arg4, error, conn);
}

/// Cleans up every other connection of the net driver whose player id equals
/// `unique_id`, a `TSharedPtr<FUniqueNetId>` inside the logging-in `conn` (the engine
/// passes `&Connection->PlayerId`, which also gives the Linux offset of that field).
unsafe fn drop_earlier_connections(unique_id: usize, conn: usize) {
    if conn == 0 || unique_id <= conn || unique_id - conn > 0x1000 {
        return;
    }
    let id_at = unique_id - conn;
    let id = unsafe { *(unique_id as *const usize) };
    if id == 0 {
        return;
    }
    let Some(driver) = uprop_offset(conn, b"Driver").map(|o| unsafe { *((conn + o) as *const usize) }).filter(|&d| d != 0) else {
        eprintln!("arkfix: rejoin: no UNetConnection::Driver property");
        return;
    };
    let Some(list) = uprop_offset(driver, b"ClientConnections") else {
        eprintln!("arkfix: rejoin: no UNetDriver::ClientConnections property");
        return;
    };
    let data = unsafe { *((driver + list) as *const *const usize) };
    let num = unsafe { *((driver + list + 8) as *const i32) }.max(0) as usize;
    // IOnlinePlatformData::Compare, the first virtual (what operator== calls).
    let compare: extern "C" fn(usize, usize) -> u8 = unsafe { std::mem::transmute(**(id as *const *const usize)) };
    // CleanUp removes the connection from ClientConnections, so pick them out first.
    let earlier: Vec<usize> = (0..num)
        .map(|i| unsafe { *data.add(i) })
        .filter(|&c| c != 0 && c != conn)
        .filter(|&c| {
            let other = unsafe { *((c + id_at) as *const usize) };
            other != 0 && compare(id, other) != 0
        })
        .collect();
    let own = (0..num).map(|i| unsafe { *data.add(i) }).filter(|&c| {
        let other = if c == 0 { 0 } else { unsafe { *((c + id_at) as *const usize) } };
        other != 0 && compare(id, other) != 0
    });
    eprintln!("arkfix: rejoin: login on {conn:#x}; {num} connections, {} with this account ({} earlier)", own.count(), earlier.len());
    for c in earlier {
        let cleanup = unsafe { *(*(c as *const *const usize)).add(CLEANUP_SLOT) };
        if !CLEANUP_FNS.contains(&cleanup) {
            eprintln!("arkfix: rejoin: left connection {c:#x} alone, unexpected CleanUp {cleanup:#x} (another server build)");
            continue;
        }
        eprintln!("arkfix: rejoin: account logged in again; closing its earlier connection {c:#x}");
        let cleanup: extern "C" fn(usize) = unsafe { std::mem::transmute(cleanup) };
        cleanup(c);
    }
}

/// Offset of a reflected property (inherited ones included) on a UObject, by name.
fn uprop_offset(obj: usize, name: &[u8]) -> Option<usize> {
    let cls = unsafe { *((obj + 0x10) as *const usize) };
    if cls == 0 {
        return None;
    }
    let mut prop = unsafe { *((cls + 0x60) as *const usize) }; // UStruct::PropertyLink
    while prop != 0 {
        if fname_eq_ascii(unsafe { *((prop + 0x18) as *const i32) }, name) {
            return usize::try_from(unsafe { *((prop + 0x4c) as *const i32) }).ok();
        }
        prop = unsafe { *((prop + 0x50) as *const usize) }; // UProperty::PropertyLinkNext
    }
    None
}

// ---------------------------------------------------------------------------
// 9b. Skip empty PST_Async PhysX scene (FPhysScene::StartAsync @ 0x2c76c20)
// Every map creates two PxScenes (scene[0]=PST_Sync with 58k bodies, scene[1]=PST_Async
// with 0 actors) and still calls StartAsync + TaskGraph dispatch + WaitUntilTasksComplete
// 120x/s on the empty async scene. Checking NpScene::getNbActors(scene[1], 0x1f) == 0
// skips all work when empty and clears PhysicsSceneCompletion[1] (+0x78) so
// EndAsyncPhysics (0x2c77290) returns immediately without blocking.
// ---------------------------------------------------------------------------
static PHYS_START_ASYNC_ORIG: AtomicUsize = AtomicUsize::new(0);
const GPHYSX_SCENE_MAP_DATA: usize = 0x59a6480;
const GPHYSX_SCENE_MAP_INLINE_HASH: usize = 0x59a64b8;
const GPHYSX_SCENE_MAP_SEC_HASH: usize = 0x59a64c0;
const GPHYSX_SCENE_MAP_HASH_SIZE: usize = 0x59a64c8;
const PX_SCENE_GET_NB_ACTORS_ADDR: usize = 0x3ade7c0;

#[inline]
unsafe fn lookup_px_scene(scene_idx: u32) -> usize {
    let hash_size = unsafe { *(GPHYSX_SCENE_MAP_HASH_SIZE as *const i32) };
    if hash_size <= 0 {
        return 0;
    }
    let bucket = (scene_idx & (hash_size as u32 - 1)) as usize;
    let sec = unsafe { *(GPHYSX_SCENE_MAP_SEC_HASH as *const *const i32) };
    let hash_arr = if sec.is_null() { GPHYSX_SCENE_MAP_INLINE_HASH as *const i32 } else { sec };
    let mut idx = unsafe { *hash_arr.add(bucket) };
    if idx < 0 {
        return 0;
    }
    let pairs = unsafe { *(GPHYSX_SCENE_MAP_DATA as *const *const u8) };
    if pairs.is_null() {
        return 0;
    }
    let mut steps = 0usize;
    while idx >= 0 && steps < 64 {
        let entry = unsafe { pairs.add((idx as usize) * 24) };
        let key = unsafe { *(entry as *const u32) };
        if key == scene_idx {
            return unsafe { *(entry.add(8) as *const usize) };
        }
        idx = unsafe { *(entry.add(16) as *const i32) };
        steps += 1;
    }
    0
}

extern "C" fn phys_scene_start_async(phys_scene: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(PHYS_START_ASYNC_ORIG.load(Ordering::Relaxed)) };
    if active(BIT_SKIP_EMPTY_ASYNC_PHYSX) && phys_scene != 0 {
        unsafe {
            // bSceneRunning[1] (+0x2d) must be 0 so we never skip while a prior step is in flight.
            if *((phys_scene + 0x2d) as *const u8) == 0 {
                let scene_idx = *((phys_scene + 0x24) as *const u32);
                let px_scene = lookup_px_scene(scene_idx);
                if px_scene != 0 {
                    let get_nb_actors: extern "C" fn(usize, *const u16) -> u32 =
                        std::mem::transmute(PX_SCENE_GET_NB_ACTORS_ADDR);
                    let all_types: u16 = 0x1f;
                    if get_nb_actors(px_scene, &all_types) == 0 {
                        let ev_ptr = (phys_scene + 0x78) as *mut usize;
                        let ev = *ev_ptr;
                        if ev != 0 {
                            *ev_ptr = 0;
                            release_graph_event(ev);
                        }
                        return;
                    }
                }
            }
        }
    }
    original(phys_scene);
}

// ---------------------------------------------------------------------------
// 9. PhysX dynamic AABB tree rebuild tuning (eSAP kept; eMBP opt-in via ARKFIX_MBP=1)
// Perf A/B showed PhysX 3.3 eSAP's incremental batchUpdateFewUpdates (2.03%) beats
// eMBP's per-region findOverlapsMT+removeMarkedPairs (6.48%) when <1% of 57k static
// bodies move per tick. Raising dynamicTreeRebuildRateHint 25 -> 100 cuts dynamic
// AABB tree rebuilds 4x at 120 Hz.
// ---------------------------------------------------------------------------
static PX_CREATE_SCENE_ORIG: AtomicUsize = AtomicUsize::new(0);
const PX_ADD_BP_REGION_ADDR: usize = 0x3adf8c0;

#[repr(C)]
struct PxBroadPhaseRegion {
    min_x: f32,
    min_y: f32,
    min_z: f32,
    max_x: f32,
    max_y: f32,
    max_z: f32,
    user_data: usize,
}

extern "C" fn px_create_scene(physics: usize, desc: *mut u8) -> usize {
    let original: extern "C" fn(usize, *mut u8) -> usize =
        unsafe { std::mem::transmute(PX_CREATE_SCENE_ORIG.load(Ordering::Relaxed)) };
    let use_mbp = std::env::var("ARKFIX_MBP").map(|v| v == "1").unwrap_or(false);
    let mut switched = false;
    if !desc.is_null() {
        unsafe {
            if use_mbp {
                let bp_ptr = desc.add(0x48) as *mut u32;
                if *bp_ptr == 0 {
                    *bp_ptr = 1; // PxBroadPhaseType::eMBP
                    switched = true;
                }
            }
            let rebuild_ptr = desc.add(0xa8) as *mut u32;
            if *rebuild_ptr == 25 {
                *rebuild_ptr = 100; // dynamicTreeRebuildRateHint: 25 -> 100
            }
        }
    }
    let scene = original(physics, desc);
    if switched && scene != 0 {
        let add_region: extern "C" fn(usize, *const PxBroadPhaseRegion, u8) -> u32 =
            unsafe { std::mem::transmute(PX_ADD_BP_REGION_ADDR) };
        const GRID: usize = 8; // 8x8 = 64 regions (cap = 256)
        const MIN_XY: f32 = -1_600_000.0;
        const MAX_XY: f32 = 1_600_000.0;
        const STEP_XY: f32 = (MAX_XY - MIN_XY) / (GRID as f32);
        const MIN_Z: f32 = -600_000.0;
        const MAX_Z: f32 = 600_000.0;
        let mut added = 0u32;
        for gy in 0..GRID {
            let y0 = MIN_XY + (gy as f32) * STEP_XY;
            let y1 = y0 + STEP_XY;
            for gx in 0..GRID {
                let x0 = MIN_XY + (gx as f32) * STEP_XY;
                let x1 = x0 + STEP_XY;
                let region = PxBroadPhaseRegion {
                    min_x: x0,
                    min_y: y0,
                    min_z: MIN_Z,
                    max_x: x1,
                    max_y: y1,
                    max_z: MAX_Z,
                    user_data: 0,
                };
                let handle = add_region(scene, &region, 0);
                if handle != u32::MAX {
                    added += 1;
                }
            }
        }
        eprintln!("arkfix: PhysX scene {scene:#x} using eMBP ({added} regions, rebuildHint=100)");
    }
    scene
}

unsafe fn install_ansi_threadsafe() -> Result<(), &'static str> {
    // FMallocAnsi::IsInternallyThreadSafe (0x1b542f0): `xor eax, eax; ret` -> `mov al, 1; ret`
    // Safe when libjemalloc2 / libmimalloc2 is preloaded; skips FMallocThreadSafeProxy mutex.
    let addr = 0x1b542f0usize;
    let cur = unsafe { std::slice::from_raw_parts(addr as *const u8, 3) };
    if cur == [0xb0, 0x01, 0xc3] {
        return Ok(());
    }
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

pub(crate) fn activate_with_host(host_ptr: *const hotswap::ArkfixHostV1) -> (u32, u32) {
    hotswap::set_current_host(host_ptr);
    // Read here, not in the constructor: a hot-swapped copy's constructor stays inert.
    if let Some(t) = std::env::var("ARKFIX_TRIALS").ok().and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()) {
        TRIALS.store(t & TRIAL_BITS, Ordering::Relaxed);
        eprintln!("arkfix: ARKFIX_TRIALS={:x}", t & TRIAL_BITS);
    }
    let mut hooks_ok = 0u32;
    // Trial hooks go in only where they can be used: a process started with ARKFIX_TRIALS,
    // or a testmap. Elsewhere they would only add a call to every call of what they hook.
    let trial_hooks = [fast_process_latent_actions as *const () as usize];
    let want_trials = TRIALS.load(Ordering::Relaxed) != 0 || std::env::var_os("ARKFIX_TESTMAP").is_some_and(|v| !v.is_empty());
    for f in fixes() {
        if !want_trials && trial_hooks.contains(&f.replacement) {
            continue;
        }
        match unsafe { attach_hook(f.addr, &f.prologue, f.replacement, f.original) } {
            Ok(()) => {
                hooks_ok += 1;
                eprintln!("arkfix: {}", f.name);
            }
            Err(e) => eprintln!("arkfix: skipped \"{}\": {e}", f.name),
        }
    }
    // UClass::FindFunctionByName: push r14; push rbx; test edx,edx; je +0x168
    match unsafe {
        attach_hook_rel32(
            0x1cd57b0,
            &Prologue(&[0x41, 0x56, 0x53, 0x85, 0xd2, 0x0f, 0x84, 0x68, 0x01, 0x00, 0x00]),
            7,
            find_function_by_name as *const () as usize,
            &FIND_FUNC_ORIG,
        )
    } {
        Ok(()) => {
            hooks_ok += 1;
            eprintln!("arkfix: UClass::FindFunctionByName uses wait-free flattened dispatch table");
        }
        Err(e) => eprintln!("arkfix: skipped FindFunctionByName: {e}"),
    }
    // FRenderingThreadTickHeartbeat::Run: push rbp; mov rbp,rsp; jmp +0x2b
    match unsafe { attach_hook_replace(0x22b63c0, &[0x55, 0x48, 0x89, 0xe5, 0xeb, 0x2b], rt_heartbeat_run as *const () as usize) } {
        Ok(()) => {
            hooks_ok += 1;
            eprintln!("arkfix: RTHeartBeat sleeps 250 ms instead of spinning on headless server");
        }
        Err(e) => eprintln!("arkfix: skipped RTHeartBeat: {e}"),
    }
    match unsafe { install_fast_gettid((*host_ptr).real_syscall) } {
        Ok(()) => {
            hooks_ok += 1;
            eprintln!("arkfix: syscall(SYS_gettid) cached in TLS across all 53 engine call sites");
        }
        Err(e) => eprintln!("arkfix: skipped fast gettid: {e}"),
    }
    match unstasis::install() {
        Ok(()) => {
            hooks_ok += 1;
            eprintln!("arkfix: AWorldSettings::Tick unstasis sweep skips dead entries instead of crashing");
        }
        Err(e) => eprintln!("arkfix: skipped unstasis sweep guard: {e}"),
    }
    let taps_ok = taps::install();
    hooks_ok += save::install();
    match unsafe { install_ansi_threadsafe() } {
        Ok(()) => eprintln!("arkfix: FMallocAnsi marked thread-safe (skips global FMallocThreadSafeProxy mutex)"),
        Err(e) => eprintln!("arkfix: skipped FMallocAnsi thread-safe patch: {e}"),
    }
    (hooks_ok, taps_ok)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arkfix_activate_v1(host_ptr: *const hotswap::ArkfixHostV1, out_hooks: *mut u32, out_taps: *mut u32) -> i32 {
    if host_ptr.is_null() || unsafe { (*host_ptr).abi_version } != hotswap::HOST_ABI_V1 {
        return -1;
    }
    let (h, t) = activate_with_host(host_ptr);
    if !out_hooks.is_null() {
        unsafe { *out_hooks = h };
    }
    if !out_taps.is_null() {
        unsafe { *out_taps = t };
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arkfix_deactivate_v1() {
    flush_parked_timers();
    save::deactivate();
}

extern "C" fn install() {
    if !is_server() {
        return;
    }
    // If gen 1 is already the LD_PRELOAD host in this process, its arkfix_host_v1() already
    // returns a non-null host table; stay inert here and wait for arkfix_activate_v1.
    // (Never compare function-pointer addresses across DSOs: ELF GOT interposition can make
    // a dlopen'd copy resolve its own symbol reference to gen 1's address.)
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_host_v1".as_ptr()) };
    if !sym.is_null() {
        let get_host: extern "C" fn() -> *const hotswap::ArkfixHostV1 = unsafe { std::mem::transmute(sym) };
        if !get_host().is_null() {
            return;
        }
    }
    if let Some(m) = std::env::var("ARKFIX_MASK").ok().and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()) {
        arkfix_mask.store(m, Ordering::Relaxed);
        eprintln!("arkfix: ARKFIX_MASK={m:x}");
    }
    crashlog::install();
    handover::init();
    hotswap::init_host_and_activate();
}

#[used]
#[unsafe(link_section = ".init_array")]
static INSTALL: extern "C" fn() = install;

#[cfg(test)]
mod latent_tests {
    use super::latent_bucket_contains;

    fn make_entry(idx: i32, serial: i32, next: i32) -> [u8; 96] {
        let mut e = [0u8; 96];
        e[0..4].copy_from_slice(&idx.to_ne_bytes());
        e[4..8].copy_from_slice(&serial.to_ne_bytes());
        e[0x58..0x5c].copy_from_slice(&next.to_ne_bytes());
        e
    }

    #[test]
    fn finds_chained_entry_and_skips_missing_or_zero_serial() {
        let mut buckets = [-1i32; 8];
        // Both (10, 2) -> xor 8 -> bucket 0 and (18, 2) -> xor 16 -> bucket 0 collide in bucket 0.
        let mut entries = Vec::new();
        entries.extend_from_slice(&make_entry(10, 2, -1));
        entries.extend_from_slice(&make_entry(18, 2, 0));
        buckets[0] = 1;

        assert!(latent_bucket_contains(&buckets, &entries, 18, 2));
        assert!(latent_bucket_contains(&buckets, &entries, 10, 2));
        assert!(!latent_bucket_contains(&buckets, &entries, 26, 2)); // same bucket, absent
        assert!(!latent_bucket_contains(&buckets, &entries, 10, 3)); // wrong serial
        assert!(!latent_bucket_contains(&buckets, &entries, 10, 0)); // zero serial
        assert!(!latent_bucket_contains(&buckets, &entries, 11, 2)); // empty bucket
        assert!(!latent_bucket_contains(&[], &entries, 10, 2)); // empty map
    }

    #[test]
    fn dying_objects_go_to_the_engine() {
        use super::latent_lookup_may_match_stale;
        assert!(!latent_lookup_may_match_stale(0));
        assert!(!latent_lookup_may_match_stale(0x1 | 0x40)); // RF_Public | RF_Transient
        assert!(latent_lookup_may_match_stale(0x100)); // RF_Unreachable
        assert!(latent_lookup_may_match_stale(0x4000)); // RF_PendingKill
    }
}

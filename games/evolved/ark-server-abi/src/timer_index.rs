//! `FTimerManager` O(log N) sorted-list side index and O(1) `ActiveTimerDelegateMap` removal
//! (`BIT_TIMER_INDEX`, Stage 107.1).
//!
//! Wildcard replaced UE4's binary heap with a doubly-linked list sorted by `ExpireTime`
//! (`ActiveTimerHeap` at `mgr + 0x08`, `FTimerData::{NextTimer +0x40, PrevTimer +0x48}`) plus
//! `TMultiMap<void*, FTimerDataLink> ActiveTimerDelegateMap` (`mgr + 0x60`). On every firing
//! (`FTimerManager::Tick`, 0x2921310):
//! 1. `RemoveActiveTimer` (0x291fa90) unlinks the node, calls `IsBound()` + `GetUObject()` (3x
//!    `FWeakObjectPtr::Get` + 2x `UObject::FindFunction`), hashes the object pointer, scans the
//!    entire hash bucket chain, removes from `ActiveTimerDelegateMap`, and frees the node.
//! 2. `HeapPushActive` (0x291fd50) allocates a node, walks `ActiveTimerHeap` linearly from
//!    `start_hint` (NULL = head for most callers; previous inserted node for re-armed looping
//!    timers), and emplaces into `ActiveTimerDelegateMap` (`TSet::Emplace` at 0x296a800).
//!
//! This module keeps all verified Linux `ShooterGameServer` addresses, prologues, struct offsets,
//! and the pure `TimerSideIndex` state machine so `arkfix` has zero raw offset arithmetic.

use crate::ue::is_canonical_ptr;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::Bound;

/// `FTimerManager::HeapPushActive(FTimerManager*, FTimerData&, FTimerData* StartHint) -> FTimerData*`.
pub const HEAP_PUSH_ACTIVE: usize = 0x291fd50;
pub const HEAP_PUSH_ACTIVE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57];

/// `FTimerManager::RemoveActiveTimer(FTimerManager*, FTimerData*, bool bNoDelete)`.
pub const REMOVE_ACTIVE_TIMER: usize = 0x291fa90;
pub const REMOVE_ACTIVE_TIMER_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57];

/// `TSet::Emplace` for `FTimerManager::ActiveTimerDelegateMap` (single caller: `HeapPushActive` 0x291fef6).
pub const DELEGATE_MAP_EMPLACE: usize = 0x296a800;
pub const DELEGATE_MAP_EMPLACE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57];

/// `TSet::Compact` for `FTimerManager::ActiveTimerDelegateMap` (single caller: `ValidateTimerInfo` 0x29200ba).
pub const DELEGATE_MAP_COMPACT: usize = 0x296a5b0;
pub const DELEGATE_MAP_COMPACT_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57];

/// `TSet::Remove(TSet*, FSetElementId)` for `FTimerManager::ActiveTimerDelegateMap`.
pub const DELEGATE_MAP_REMOVE: usize = 0x296a1b0;
pub const DELEGATE_MAP_REMOVE_PROLOGUE: &[u8] = &[0x8b, 0x47, 0x48, 0x85, 0xc0, 0x74, 0x55];

/// `FTimerManager::DeallocateTimer(FTimerManager*, FTimerData*)` (exact cleanup tail of `RemoveActiveTimer`).
pub const DEALLOCATE_TIMER: usize = 0x291eae0;
pub const DEALLOCATE_TIMER_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53];

/// `FTimerManager::~FTimerManager(FTimerManager*)`.
pub const TIMER_MANAGER_DTOR: usize = 0x2921800;
pub const TIMER_MANAGER_DTOR_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57];

// `FTimerManager` field offsets (Linux GCC layout, verified against 0x291e880..0x2921b10).
pub const TM_ACTIVE_COUNT: usize = 0x00;
pub const TM_HEAD: usize = 0x08;
pub const TM_DELEGATE_MAP: usize = 0x60;

// `FTimerData` field offsets (`sizeof = 0x58`).
pub const TD_SERIAL: usize = 0x04;
pub const TD_STATUS: usize = 0x08;
pub const TD_EXPIRE: usize = 0x10;
pub const TD_NEXT: usize = 0x40;
pub const TD_PREV: usize = 0x48;
pub const TD_POOL_INDEX: usize = 0x50;

/// `ETimerStatus::Active`.
pub const TIMER_STATUS_ACTIVE: u32 = 2;

// `TSet<TPair<void*, FTimerDataLink>>` (`ActiveTimerDelegateMap`) layout.
const TSET_ELEMS_DATA: usize = 0x00;
const TSET_ELEMS_NUM: usize = 0x08;
const TSET_ALLOC_INLINE: usize = 0x10;
const TSET_ALLOC_SECONDARY: usize = 0x20;
const TSET_ELEM_STRIDE: usize = 0x20;
const TSET_ELEM_SERIAL: usize = 0x08;
const TSET_ELEM_NODE: usize = 0x10;

/// Sentinel in `pool_to_set_idx`: node was inserted before our hook attached or after an unindexed op.
pub const SET_IDX_UNKNOWN: i32 = -2;
/// Sentinel in `pool_to_set_idx`: `HeapPushActive` ran and `!IsBound()` skipped `TSet::Emplace`.
pub const SET_IDX_NOT_IN_MAP: i32 = -1;

/// Maximum pool index we store in the dense flat table (guards against corrupted pool indices).
const MAX_POOL_INDEX: usize = 1 << 20;
/// Safety bound when walking a live `ActiveTimerHeap` during initial sync.
const MAX_SYNC_NODES: usize = 500_000;

/// Total-order wrapper for finite `f64` timestamps, normalizing `-0.0` to `+0.0` to match x86
/// `ucomisd` equality (`-0.0 == +0.0`).
#[derive(Clone, Copy, Debug)]
pub struct OrderedF64(f64);

impl OrderedF64 {
    #[inline(always)]
    pub fn new(v: f64) -> Option<Self> {
        if !v.is_finite() {
            return None;
        }
        Some(Self(if v == 0.0 { 0.0 } else { v }))
    }

    #[inline(always)]
    pub fn get(self) -> f64 {
        self.0
    }
}

impl PartialEq for OrderedF64 {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for OrderedF64 {}

impl PartialOrd for OrderedF64 {
    #[inline(always)]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrderedF64 {
    #[inline(always)]
    fn cmp(&self, other: &Self) -> Ordering {
        if self.0 < other.0 {
            Ordering::Less
        } else if self.0 > other.0 {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    }
}

/// First and last active nodes in `ActiveTimerHeap` sharing one exact `ExpireTime`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TimeBucket {
    first: usize,
    last: usize,
    count: u32,
}

#[inline(always)]
pub unsafe fn timer_head(mgr: usize) -> usize {
    unsafe { *((mgr + TM_HEAD) as *const usize) }
}

#[inline(always)]
pub unsafe fn timer_expire(node: usize) -> f64 {
    unsafe { *((node + TD_EXPIRE) as *const f64) }
}

#[inline(always)]
pub unsafe fn timer_next(node: usize) -> usize {
    unsafe { *((node + TD_NEXT) as *const usize) }
}

#[inline(always)]
pub unsafe fn timer_prev(node: usize) -> usize {
    unsafe { *((node + TD_PREV) as *const usize) }
}

#[inline(always)]
pub unsafe fn timer_status(node: usize) -> u32 {
    unsafe { *((node + TD_STATUS) as *const u32) }
}

#[inline(always)]
pub unsafe fn timer_serial(node: usize) -> u32 {
    unsafe { *((node + TD_SERIAL) as *const u32) }
}

#[inline(always)]
pub unsafe fn timer_pool_index(node: usize) -> i32 {
    unsafe { *((node + TD_POOL_INDEX) as *const i32) }
}

/// Writes `FTimerData::Status` (`+0x08`) — used by tests exercising hook wrappers without raw casts.
///
/// # Safety
/// `node` must point to a writable `FTimerData`.
#[inline(always)]
pub unsafe fn set_timer_status(node: usize, status: u32) {
    unsafe { *((node + TD_STATUS) as *mut u32) = status };
}

/// Initializes a test `FTimerData` buffer (`ExpireTime`, `Status`, `Serial`, `PoolIndex`).
///
/// # Safety
/// `node` must point to a writable 88-byte buffer.
pub unsafe fn init_test_timer(node: usize, expire: f64, status: u32, serial: u32, pool_index: i32) {
    unsafe {
        *((node + TD_EXPIRE) as *mut f64) = expire;
        *((node + TD_STATUS) as *mut u32) = status;
        *((node + TD_SERIAL) as *mut u32) = serial;
        *((node + TD_POOL_INDEX) as *mut i32) = pool_index;
    }
}

/// Exact mirror of stock Linux `HeapPushActive`'s `0x291fd70..0x291fdf4` sorted-list insert loop.
/// Returns the number of loop iterations taken.
///
/// # Safety
/// `mgr`, `node`, and every reachable node in `ActiveTimerHeap` (plus `start_hint` if non-zero)
/// must be readable and writable.
pub unsafe fn stock_link_timer(mgr: usize, node: usize, start_hint: usize) -> usize {
    unsafe {
        *((node + TD_NEXT) as *mut usize) = 0;
        *((node + TD_PREV) as *mut usize) = 0;
        let mut cur = if start_hint != 0 { start_hint } else { timer_head(mgr) };
        if cur == 0 {
            *((mgr + TM_HEAD) as *mut usize) = node;
            return 0;
        }
        let node_exp = timer_expire(node);
        let mut steps = 0usize;
        loop {
            steps += 1;
            let prev = timer_prev(cur);
            if prev != 0 && timer_expire(prev) > node_exp {
                cur = prev;
                continue;
            }
            if timer_expire(cur) >= node_exp {
                *((node + TD_PREV) as *mut usize) = prev;
                if prev != 0 {
                    *((prev + TD_NEXT) as *mut usize) = node;
                }
                *((cur + TD_PREV) as *mut usize) = node;
                *((node + TD_NEXT) as *mut usize) = cur;
                if prev == 0 {
                    *((mgr + TM_HEAD) as *mut usize) = node;
                }
                return steps;
            }
            let next = timer_next(cur);
            if next != 0 {
                cur = next;
                continue;
            }
            *((cur + TD_NEXT) as *mut usize) = node;
            *((node + TD_PREV) as *mut usize) = cur;
            return steps;
        }
    }
}

/// Exact mirror of `RemoveActiveTimer` `0x291faa4..0x291fad4`: unlinks `node` from
/// `ActiveTimerHeap` and zeroes `NextTimer` and `PrevTimer`.
///
/// # Safety
/// `mgr` and `node` must point to live, writable `FTimerManager` and `FTimerData` structs.
#[inline]
pub unsafe fn unlink_active_timer(mgr: usize, node: usize) {
    unsafe {
        let prev = *((node + TD_PREV) as *const usize);
        let next = *((node + TD_NEXT) as *const usize);
        if prev != 0 {
            *((prev + TD_NEXT) as *mut usize) = next;
        }
        if next != 0 {
            *((next + TD_PREV) as *mut usize) = prev;
        }
        if *((mgr + TM_HEAD) as *const usize) == node {
            *((mgr + TM_HEAD) as *mut usize) = next;
        }
        *((node + TD_NEXT) as *mut usize) = 0;
        *((node + TD_PREV) as *mut usize) = 0;
    }
}

/// Decrements `FTimerManager::ActiveTimerCount` (`0x291fd3a`).
///
/// # Safety
/// `mgr` must point to a live, writable `FTimerManager`.
#[inline(always)]
pub unsafe fn dec_active_count(mgr: usize) {
    unsafe {
        let p = (mgr + TM_ACTIVE_COUNT) as *mut i32;
        *p = (*p).wrapping_sub(1);
    }
}

/// Reads the `FTimerData*` node pointer from `TSet::Emplace`'s `TTuple<void* const&, FTimerDataLink const&>`
/// argument (`0x291fee8`, `0x296a82c`). Returns 0 if pointers are invalid.
///
/// # Safety
/// `args` must be the second argument (`rsi`) passed to `DELEGATE_MAP_EMPLACE`.
#[inline]
pub unsafe fn emplace_args_node(args: usize) -> usize {
    if !is_canonical_ptr(args) {
        return 0;
    }
    let val_ptr = unsafe { *((args + 8) as *const usize) };
    if !is_canonical_ptr(val_ptr) {
        return 0;
    }
    let node = unsafe { *((val_ptr + 8) as *const usize) };
    if is_canonical_ptr(node) { node } else { 0 }
}

/// Returns `true` iff `set_idx` is currently allocated in `ActiveTimerDelegateMap` and points to
/// `(node->Serial, node)`.
///
/// # Safety
/// `set` must point to `FTimerManager::ActiveTimerDelegateMap` (`mgr + TM_DELEGATE_MAP`) and
/// `node` to a readable `FTimerData`.
#[inline]
pub unsafe fn verify_delegate_map_entry(set: usize, set_idx: i32, node: usize) -> bool {
    if set_idx < 0 || !is_canonical_ptr(set) || !is_canonical_ptr(node) {
        return false;
    }
    let num = unsafe { *((set + TSET_ELEMS_NUM) as *const i32) };
    if set_idx >= num {
        return false;
    }
    let data = unsafe { *((set + TSET_ELEMS_DATA) as *const usize) };
    if !is_canonical_ptr(data) {
        return false;
    }
    let sec = unsafe { *((set + TSET_ALLOC_SECONDARY) as *const usize) };
    let bits = if sec != 0 { sec } else { set + TSET_ALLOC_INLINE };
    let word = unsafe { *((bits + ((set_idx as usize) >> 5) * 4) as *const u32) };
    if (word & (1u32 << ((set_idx as u32) & 31))) == 0 {
        return false;
    }
    let elem = data + (set_idx as usize) * TSET_ELEM_STRIDE;
    let elem_node = unsafe { *((elem + TSET_ELEM_NODE) as *const usize) };
    if elem_node != node {
        return false;
    }
    let elem_serial = unsafe { *((elem + TSET_ELEM_SERIAL) as *const u32) };
    elem_serial == unsafe { timer_serial(node) }
}

/// Walks every allocated element in `ActiveTimerDelegateMap` and invokes `visit(pool_idx, set_idx)`
/// for entries pointing to a live active timer node. Used once after `TSet::Compact`.
///
/// # Safety
/// `set` must point to a valid `FTimerManager::ActiveTimerDelegateMap`.
pub unsafe fn scan_delegate_map_entries(set: usize, mut visit: impl FnMut(i32, i32)) {
    if !is_canonical_ptr(set) {
        return;
    }
    let num = unsafe { *((set + TSET_ELEMS_NUM) as *const i32) };
    if num <= 0 {
        return;
    }
    let data = unsafe { *((set + TSET_ELEMS_DATA) as *const usize) };
    if !is_canonical_ptr(data) {
        return;
    }
    let sec = unsafe { *((set + TSET_ALLOC_SECONDARY) as *const usize) };
    let bits = if sec != 0 { sec } else { set + TSET_ALLOC_INLINE };
    for idx in 0..num {
        let word = unsafe { *((bits + ((idx as usize) >> 5) * 4) as *const u32) };
        if (word & (1u32 << ((idx as u32) & 31))) == 0 {
            continue;
        }
        let elem = data + (idx as usize) * TSET_ELEM_STRIDE;
        let node = unsafe { *((elem + TSET_ELEM_NODE) as *const usize) };
        if !is_canonical_ptr(node) {
            continue;
        }
        let serial = unsafe { *((elem + TSET_ELEM_SERIAL) as *const u32) };
        if unsafe { timer_status(node) } == TIMER_STATUS_ACTIVE && unsafe { timer_serial(node) } == serial {
            let pool_idx = unsafe { timer_pool_index(node) };
            if pool_idx >= 0 {
                visit(pool_idx, idx);
            }
        }
    }
}

/// Checks whether the direct-call targets (`DELEGATE_MAP_REMOVE`, `DEALLOCATE_TIMER`) match the
/// verified Linux `ShooterGameServer` prologues.
#[cfg(target_os = "linux")]
pub fn direct_calls_ok() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| unsafe {
        crate::offsets::prologue_ok(DELEGATE_MAP_REMOVE, DELEGATE_MAP_REMOVE_PROLOGUE)
            && crate::offsets::prologue_ok(DEALLOCATE_TIMER, DEALLOCATE_TIMER_PROLOGUE)
    })
}

/// Calls stock `TSet::Remove(set, set_idx)` (`0x296a1b0`).
///
/// # Safety
/// Must only be called on the live Linux server after [`direct_calls_ok`] returns true, with a
/// valid allocated `set_idx`.
#[cfg(target_os = "linux")]
#[inline]
pub unsafe fn call_delegate_map_remove(set: usize, set_idx: i32) {
    let f: extern "C" fn(usize, i32) = unsafe { std::mem::transmute(DELEGATE_MAP_REMOVE) };
    f(set, set_idx);
}

/// Calls stock `FTimerManager::DeallocateTimer(mgr, node)` (`0x291eae0`).
///
/// # Safety
/// Must only be called on the live Linux server after [`direct_calls_ok`] returns true, after
/// `node` has been unlinked from `ActiveTimerHeap` and removed from `ActiveTimerDelegateMap`.
#[cfg(target_os = "linux")]
#[inline]
pub unsafe fn call_deallocate_timer(mgr: usize, node: usize) {
    let f: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(DEALLOCATE_TIMER) };
    f(mgr, node);
}

/// Side index for one live `FTimerManager`:
/// - `buckets` maps each distinct `ExpireTime` to `(first, last, count)` in `ActiveTimerHeap`,
///   giving exact `lower_bound` / `upper_bound` start hints in O(log K) with 100% stock tie order.
/// - `pool_to_set_idx` maps `FTimerData::PoolIndex` to its `ActiveTimerDelegateMap` `TSet` index
///   (`>= 0`), `SET_IDX_NOT_IN_MAP` (`-1`), or `SET_IDX_UNKNOWN` (`-2`).
pub struct TimerSideIndex {
    mgr: usize,
    synced: bool,
    buckets: BTreeMap<OrderedF64, TimeBucket>,
    pool_to_set_idx: Vec<i32>,
    last_emplaced_mgr: usize,
    last_emplaced_node: usize,
    last_emplaced_set_idx: i32,
}

impl TimerSideIndex {
    pub const fn new() -> Self {
        Self {
            mgr: 0,
            synced: false,
            buckets: BTreeMap::new(),
            pool_to_set_idx: Vec::new(),
            last_emplaced_mgr: 0,
            last_emplaced_node: 0,
            last_emplaced_set_idx: SET_IDX_UNKNOWN,
        }
    }

    pub fn reset(&mut self) {
        self.mgr = 0;
        self.synced = false;
        self.buckets.clear();
        self.pool_to_set_idx.clear();
        self.last_emplaced_mgr = 0;
        self.last_emplaced_node = 0;
        self.last_emplaced_set_idx = SET_IDX_UNKNOWN;
    }

    #[inline]
    pub fn on_destroy_manager(&mut self, mgr: usize) {
        if self.mgr == mgr {
            self.reset();
        }
    }

    #[inline]
    pub fn mark_unsynced(&mut self) {
        self.synced = false;
    }

    #[inline]
    pub fn tracked_mgr(&self) -> usize {
        self.mgr
    }

    #[inline]
    pub fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    #[inline]
    fn set_pool_idx(&mut self, pool_idx: i32, val: i32) {
        if pool_idx < 0 {
            return;
        }
        let i = pool_idx as usize;
        if i >= MAX_POOL_INDEX {
            return;
        }
        if i >= self.pool_to_set_idx.len() {
            self.pool_to_set_idx.resize(i + 1, SET_IDX_UNKNOWN);
        }
        self.pool_to_set_idx[i] = val;
    }

    #[inline]
    fn take_pool_idx(&mut self, pool_idx: i32) -> i32 {
        if pool_idx < 0 {
            return SET_IDX_UNKNOWN;
        }
        let i = pool_idx as usize;
        if i < self.pool_to_set_idx.len() {
            let prev = self.pool_to_set_idx[i];
            self.pool_to_set_idx[i] = SET_IDX_UNKNOWN;
            prev
        } else {
            SET_IDX_UNKNOWN
        }
    }

    /// Ensures `buckets` is synced with `mgr->ActiveTimerHeap` (inline O(1) fast path).
    ///
    /// # Safety
    /// `mgr` must point to a live `FTimerManager`.
    #[inline(always)]
    pub unsafe fn ensure_synced(&mut self, mgr: usize) {
        if self.synced && self.mgr == mgr {
            return;
        }
        unsafe { self.resync(mgr) };
    }

    #[cold]
    #[inline(never)]
    unsafe fn resync(&mut self, mgr: usize) {
        self.buckets.clear();
        self.pool_to_set_idx.fill(SET_IDX_UNKNOWN);
        self.last_emplaced_mgr = 0;
        self.last_emplaced_node = 0;
        self.last_emplaced_set_idx = SET_IDX_UNKNOWN;
        self.mgr = mgr;
        if !is_canonical_ptr(mgr) {
            self.synced = false;
            return;
        }
        let mut cur = unsafe { timer_head(mgr) };
        let mut visited = 0usize;
        while is_canonical_ptr(cur) && visited < MAX_SYNC_NODES {
            visited += 1;
            let Some(k) = OrderedF64::new(unsafe { timer_expire(cur) }) else {
                // Non-finite timestamp in the list: stay unsynced and fall back to stock safely.
                self.buckets.clear();
                self.synced = false;
                return;
            };
            self.buckets
                .entry(k)
                .and_modify(|b| {
                    b.last = cur;
                    b.count = b.count.saturating_add(1);
                })
                .or_insert(TimeBucket { first: cur, last: cur, count: 1 });
            cur = unsafe { timer_next(cur) };
        }
        if cur != 0 {
            self.buckets.clear();
            self.synced = false;
            return;
        }
        self.synced = true;
    }

    /// Validates that `candidate` is still an active node linked into `mgr`'s `ActiveTimerHeap`.
    #[inline]
    unsafe fn valid_hint(mgr: usize, candidate: usize) -> bool {
        if !is_canonical_ptr(candidate) {
            return false;
        }
        if unsafe { timer_status(candidate) } != TIMER_STATUS_ACTIVE {
            return false;
        }
        let prev = unsafe { timer_prev(candidate) };
        if prev == 0 {
            unsafe { timer_head(mgr) == candidate }
        } else {
            is_canonical_ptr(prev)
        }
    }

    /// Computes a `start_hint` for `HeapPushActive(mgr, src, orig_hint)` that produces the exact
    /// same list position and tie order as stock while skipping O(N) list walks.
    ///
    /// Exact stock semantics (`0x291fd80` loop):
    /// - `orig_hint == 0`: starts at head -> inserts at `lower_bound(t)` (before first `>= t`, else tail).
    /// - `orig_hint != 0 && orig_hint->ExpireTime == t`: inserts immediately before `orig_hint` (already O(1)).
    /// - `orig_hint != 0 && orig_hint->ExpireTime < t`: walks forward -> inserts at `lower_bound(t)`.
    /// - `orig_hint != 0 && orig_hint->ExpireTime > t`: walks backward while `prev > t` -> inserts at `upper_bound(t)`.
    ///
    /// # Safety
    /// `mgr` and `src` (and `orig_hint` if non-zero) must be readable.
    pub unsafe fn hint_for_insert(&mut self, mgr: usize, expire: f64, orig_hint: usize) -> usize {
        unsafe { self.ensure_synced(mgr) };
        if !self.synced {
            return orig_hint;
        }
        let Some(k) = OrderedF64::new(expire) else {
            return orig_hint;
        };
        let candidate = if orig_hint != 0 {
            if !is_canonical_ptr(orig_hint) {
                return orig_hint;
            }
            let Some(oh) = OrderedF64::new(unsafe { timer_expire(orig_hint) }) else {
                return orig_hint;
            };
            match oh.cmp(&k) {
                // Already 1 iteration in stock (`prev <= orig_hint == k`, `orig_hint >= k`).
                Ordering::Equal => return orig_hint,
                // Stock walks forward to first node >= k (or tail).
                Ordering::Less => self.lower_bound_candidate(k),
                // Stock walks backward while prev > k, stopping at first node > k (`upper_bound`).
                Ordering::Greater => self.upper_bound_candidate(k),
            }
        } else {
            self.lower_bound_candidate(k)
        };
        match candidate {
            Some(c) if unsafe { Self::valid_hint(mgr, c) } => c,
            Some(_) => {
                // Stale hint detected: resync on next op and safely fall back to stock's hint.
                self.synced = false;
                orig_hint
            }
            None => orig_hint,
        }
    }

    #[inline]
    fn lower_bound_candidate(&self, k: OrderedF64) -> Option<usize> {
        if let Some((_, b)) = self.buckets.range(k..).next() {
            Some(b.first)
        } else {
            self.buckets.last_key_value().map(|(_, b)| b.last)
        }
    }

    #[inline]
    fn upper_bound_candidate(&self, k: OrderedF64) -> Option<usize> {
        self.buckets.range((Bound::Excluded(k), Bound::Unbounded)).next().map(|(_, b)| b.first)
    }

    /// Clears per-push `TSet::Emplace` tracking before calling stock `HeapPushActive`.
    #[inline]
    pub fn begin_push(&mut self) {
        self.last_emplaced_mgr = 0;
        self.last_emplaced_node = 0;
        self.last_emplaced_set_idx = SET_IDX_UNKNOWN;
    }

    /// Records a `TSet::Emplace` on `mgr + TM_DELEGATE_MAP` for `node` returning `set_idx`.
    #[inline]
    pub fn on_emplace(&mut self, mgr: usize, node: usize, set_idx: i32) {
        if set_idx < 0 || !is_canonical_ptr(node) {
            return;
        }
        self.last_emplaced_mgr = mgr;
        self.last_emplaced_node = node;
        self.last_emplaced_set_idx = set_idx;
        if self.synced && self.mgr == mgr {
            let pool_idx = unsafe { timer_pool_index(node) };
            self.set_pool_idx(pool_idx, set_idx);
        }
    }

    /// Updates `buckets` and `pool_to_set_idx` after stock `HeapPushActive` linked `node`.
    ///
    /// # Safety
    /// `node` must be the newly linked `FTimerData*` returned by `HeapPushActive`.
    pub unsafe fn on_insert(&mut self, mgr: usize, node: usize) {
        if !self.synced || self.mgr != mgr || !is_canonical_ptr(node) {
            return;
        }
        let Some(k) = OrderedF64::new(unsafe { timer_expire(node) }) else {
            self.synced = false;
            return;
        };
        let prev = unsafe { timer_prev(node) };
        let next = unsafe { timer_next(node) };
        match self.buckets.entry(k) {
            std::collections::btree_map::Entry::Occupied(mut occ) => {
                let b = occ.get_mut();
                b.count = b.count.saturating_add(1);
                if next == b.first {
                    b.first = node;
                }
                if prev == b.last {
                    b.last = node;
                }
            }
            std::collections::btree_map::Entry::Vacant(vac) => {
                vac.insert(TimeBucket { first: node, last: node, count: 1 });
            }
        }
        let pool_idx = unsafe { timer_pool_index(node) };
        let set_idx = if self.last_emplaced_mgr == mgr && self.last_emplaced_node == node {
            self.last_emplaced_set_idx
        } else {
            SET_IDX_NOT_IN_MAP
        };
        self.set_pool_idx(pool_idx, set_idx);
    }

    /// Updates `buckets` before `node` is unlinked in `RemoveActiveTimer`, and returns the cached
    /// `TSet` index (`>= 0`, `SET_IDX_NOT_IN_MAP`, or `SET_IDX_UNKNOWN`) while clearing the slot.
    ///
    /// # Safety
    /// `node` must still have its pre-unlink `PrevTimer` and `NextTimer` intact.
    pub unsafe fn on_remove_prepare(&mut self, mgr: usize, node: usize, keep_set_idx: bool) -> i32 {
        if !self.synced || self.mgr != mgr || !is_canonical_ptr(node) {
            return SET_IDX_UNKNOWN;
        }
        let prev = unsafe { timer_prev(node) };
        let next = unsafe { timer_next(node) };
        let head = unsafe { timer_head(mgr) };
        let linked = prev != 0 || next != 0 || head == node;
        if linked {
            if let Some(k) = OrderedF64::new(unsafe { timer_expire(node) }) {
                // Fast path: `FTimerManager::Tick` almost always pops the head (`prev == 0`),
                // which sits in `buckets.first_entry()` with zero tree search.
                if prev == 0 {
                    if let Some(mut first) = self.buckets.first_entry()
                        && *first.key() == k
                    {
                        let b = first.get_mut();
                        if b.count <= 1 {
                            first.remove();
                        } else {
                            b.count -= 1;
                            if b.first == node {
                                b.first = next;
                            }
                            if b.last == node {
                                b.last = prev;
                            }
                        }
                    } else {
                        self.synced = false;
                    }
                } else {
                    match self.buckets.entry(k) {
                        std::collections::btree_map::Entry::Occupied(mut occ) => {
                            let b = occ.get_mut();
                            if b.count <= 1 {
                                occ.remove();
                            } else {
                                b.count -= 1;
                                if b.first == node {
                                    b.first = next;
                                }
                                if b.last == node {
                                    b.last = prev;
                                }
                            }
                        }
                        std::collections::btree_map::Entry::Vacant(_) => {
                            self.synced = false;
                        }
                    }
                }
            } else {
                self.synced = false;
            }
        }
        if keep_set_idx {
            return SET_IDX_UNKNOWN;
        }
        let pool_idx = unsafe { timer_pool_index(node) };
        self.take_pool_idx(pool_idx)
    }

    /// Rebuilds `pool_to_set_idx` after `ActiveTimerDelegateMap::Compact` moves element indices.
    ///
    /// # Safety
    /// `set` must point to `mgr + TM_DELEGATE_MAP` right after `TSet::Compact` returns.
    pub unsafe fn on_compact(&mut self, set: usize) {
        if self.mgr == 0 || set != self.mgr + TM_DELEGATE_MAP {
            return;
        }
        self.pool_to_set_idx.fill(SET_IDX_UNKNOWN);
        unsafe {
            scan_delegate_map_entries(set, |pool_idx, set_idx| {
                self.set_pool_idx(pool_idx, set_idx);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Aligned heap memory standing in for `FTimerManager`, `FTimerData`, or `TSet`.
    struct Mem(Vec<u64>);
    impl Mem {
        fn new(bytes: usize) -> Self {
            Self(vec![0; bytes.div_ceil(8)])
        }
        fn addr(&self) -> usize {
            self.0.as_ptr() as usize
        }
        fn put<T: Copy>(&mut self, off: usize, val: T) {
            unsafe {
                std::ptr::write_unaligned((self.0.as_mut_ptr() as *mut u8).add(off) as *mut T, val);
            }
        }
        fn get<T: Copy>(&self, off: usize) -> T {
            unsafe { std::ptr::read_unaligned((self.0.as_ptr() as *const u8).add(off) as *const T) }
        }
    }

    /// Exact behavioral mirror of stock Linux `HeapPushActive`'s `0x291fd70..0x291fdf4` loop
    /// (returns the number of loop turns taken so tests can verify O(1) list steps with hints).
    unsafe fn stock_link(mgr: usize, node: usize, start_hint: usize) -> usize {
        unsafe {
            *((node + TD_NEXT) as *mut usize) = 0;
            *((node + TD_PREV) as *mut usize) = 0;
            let mut cur = if start_hint != 0 { start_hint } else { timer_head(mgr) };
            if cur == 0 {
                *((mgr + TM_HEAD) as *mut usize) = node;
                return 0;
            }
            let node_exp = timer_expire(node);
            let mut steps = 0usize;
            loop {
                steps += 1;
                let prev = timer_prev(cur);
                if prev != 0 {
                    // ucomisd prev_exp, node_exp; ja back (CF=0 && ZF=0 -> strictly greater, false on NaN)
                    if timer_expire(prev) > node_exp {
                        cur = prev;
                        continue;
                    }
                }
                // ucomisd cur_exp, node_exp; jae insert_before (CF=0 -> >=, false on NaN)
                if timer_expire(cur) >= node_exp {
                    *((node + TD_PREV) as *mut usize) = prev;
                    if prev != 0 {
                        *((prev + TD_NEXT) as *mut usize) = node;
                    }
                    *((cur + TD_PREV) as *mut usize) = node;
                    *((node + TD_NEXT) as *mut usize) = cur;
                    if prev == 0 {
                        *((mgr + TM_HEAD) as *mut usize) = node;
                    }
                    return steps;
                }
                let next = timer_next(cur);
                if next != 0 {
                    cur = next;
                    continue;
                }
                *((cur + TD_NEXT) as *mut usize) = node;
                *((node + TD_PREV) as *mut usize) = cur;
                return steps;
            }
        }
    }

    /// Walks `ActiveTimerHeap` and returns the sequence of `(pool_index, expire)` plus checks
    /// doubly-linked list integrity.
    unsafe fn dump_list(mgr: usize) -> Vec<(i32, u64)> {
        let mut out = Vec::new();
        let mut cur = unsafe { timer_head(mgr) };
        let mut prev = 0usize;
        while cur != 0 {
            assert_eq!(unsafe { timer_prev(cur) }, prev, "broken prev pointer");
            let idx = unsafe { timer_pool_index(cur) };
            let exp = unsafe { timer_expire(cur) };
            out.push((idx, exp.to_bits()));
            prev = cur;
            cur = unsafe { timer_next(cur) };
        }
        out
    }

    struct SimWorld {
        mgr: Mem,
        nodes: Vec<Mem>,
        active: Vec<usize>,
    }

    impl SimWorld {
        fn new(cap: usize) -> Self {
            let mut nodes = Vec::with_capacity(cap);
            for i in 0..cap {
                let mut m = Mem::new(0x58);
                m.put(TD_POOL_INDEX, i as i32);
                nodes.push(m);
            }
            Self { mgr: Mem::new(0x120), nodes, active: Vec::new() }
        }

        fn insert(&mut self, slot: usize, expire: f64, orig_hint_slot: Option<usize>, idx: Option<&mut TimerSideIndex>) -> usize {
            self.nodes[slot].put(TD_EXPIRE, expire);
            self.nodes[slot].put(TD_STATUS, TIMER_STATUS_ACTIVE);
            self.nodes[slot].put(TD_SERIAL, (slot as u32) + 1);
            let node = self.nodes[slot].addr();
            let orig_hint = orig_hint_slot.map_or(0, |s| self.nodes[s].addr());
            let (chosen, steps) = if let Some(index) = idx {
                index.begin_push();
                let h = unsafe { index.hint_for_insert(self.mgr.addr(), expire, orig_hint) };
                let s = unsafe { stock_link(self.mgr.addr(), node, h) };
                unsafe { index.on_insert(self.mgr.addr(), node) };
                (h, s)
            } else {
                let s = unsafe { stock_link(self.mgr.addr(), node, orig_hint) };
                (orig_hint, s)
            };
            let _ = chosen;
            self.active.push(slot);
            steps
        }

        fn remove(&mut self, active_pos: usize, idx: Option<&mut TimerSideIndex>) -> usize {
            let slot = self.active.swap_remove(active_pos);
            let node = self.nodes[slot].addr();
            if let Some(index) = idx {
                unsafe { index.on_remove_prepare(self.mgr.addr(), node, false) };
            }
            unsafe { unlink_active_timer(self.mgr.addr(), node) };
            self.nodes[slot].put(TD_STATUS, 0u32);
            slot
        }
    }

    #[test]
    fn indexed_linking_matches_stock_order_and_ties_over_10k_ops() {
        let mut stock = SimWorld::new(2048);
        let mut fast = SimWorld::new(2048);
        let mut index = TimerSideIndex::new();
        let mut free_slots: Vec<usize> = (0..2048).rev().collect();

        let mut seed = 0x517c_c1b7_2722_0a95u64;
        let mut rng = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        let mut stock_steps = 0usize;
        let mut fast_steps = 0usize;
        let mut last_inserted: Option<usize> = None;

        for step in 0..10_000 {
            let do_insert = free_slots.len() > 256 && (stock.active.len() < 400 || (rng() & 1) == 0);
            if do_insert {
                let slot = free_slots.pop().unwrap();
                // Mix of heavy ties (quantized 0..32), -0.0/+0.0, and wide-spread timestamps.
                let expire = match rng() % 10 {
                    0 => -0.0,
                    1 => 0.0,
                    2..=6 => ((rng() % 32) as f64) * 0.25,
                    _ => ((rng() % 10_000) as f64) * 0.01,
                };
                // Exercise both NULL start_hint and previous-node start_hint (PendingActiveTimers).
                let orig_hint = if (rng() % 3) == 0 { last_inserted } else { None };
                stock_steps += stock.insert(slot, expire, orig_hint, None);
                fast_steps += fast.insert(slot, expire, orig_hint, Some(&mut index));
                last_inserted = Some(slot);
            } else if !stock.active.is_empty() {
                // Mix of head pops (firing timers) and random mid/tail clears.
                let pos = if (rng() % 2) == 0 {
                    let head = unsafe { timer_head(stock.mgr.addr()) };
                    let head_slot = unsafe { timer_pool_index(head) } as usize;
                    stock.active.iter().position(|&s| s == head_slot).unwrap()
                } else {
                    (rng() as usize) % stock.active.len()
                };
                let s1 = stock.remove(pos, None);
                let s2 = fast.remove(pos, Some(&mut index));
                assert_eq!(s1, s2);
                if last_inserted == Some(s1) {
                    last_inserted = None;
                }
                free_slots.push(s1);
            }
            // Periodically force an unsynced rebuild (simulating hot-swap or runtime toggle).
            if step == 2500 || step == 6000 {
                index.mark_unsynced();
            }
            if step % 100 == 0 || step < 200 {
                assert_eq!(
                    unsafe { dump_list(fast.mgr.addr()) },
                    unsafe { dump_list(stock.mgr.addr()) },
                    "order diverged at op {step}"
                );
            }
        }
        assert_eq!(unsafe { dump_list(fast.mgr.addr()) }, unsafe { dump_list(stock.mgr.addr()) });
        // With ~400+ active timers, stock averages hundreds of steps per insert; indexed averages ~1.
        assert!(
            fast_steps * 20 < stock_steps,
            "expected >20x fewer list steps (fast={fast_steps}, stock={stock_steps})"
        );
    }

    #[test]
    fn stale_hint_and_nan_fall_back_safely_to_stock() {
        let mut stock = SimWorld::new(32);
        let mut fast = SimWorld::new(32);
        let mut index = TimerSideIndex::new();
        for (i, t) in [1.0, 2.0, 2.0, 5.0].into_iter().enumerate() {
            stock.insert(i, t, None, None);
            fast.insert(i, t, None, Some(&mut index));
        }
        // Corrupt the first node of the 2.0 bucket (node 2, since lower_bound inserts newer ties
        // before older) as if an unhooked path freed it; hint_for_insert must detect the stale
        // node, mark unsynced, and fall back to stock's hint (0).
        fast.nodes[2].put(TD_STATUS, 0u32);
        let h = unsafe { index.hint_for_insert(fast.mgr.addr(), 2.0, 0) };
        assert_eq!(h, 0);
        assert!(!index.synced);
        fast.nodes[2].put(TD_STATUS, TIMER_STATUS_ACTIVE);

        // Next insert resyncs cleanly and matches stock including NaN fallback.
        stock.insert(4, 2.0, None, None);
        fast.insert(4, 2.0, None, Some(&mut index));
        assert!(index.synced);
        assert_eq!(unsafe { dump_list(fast.mgr.addr()) }, unsafe { dump_list(stock.mgr.addr()) });

        stock.insert(5, f64::NAN, None, None);
        fast.insert(5, f64::NAN, None, Some(&mut index));
        assert_eq!(unsafe { dump_list(fast.mgr.addr()) }, unsafe { dump_list(stock.mgr.addr()) });
    }

    #[test]
    fn verify_and_scan_delegate_map_entries_match_tset_layout() {
        // Build a synthetic TSet with 4 slots: slot 0 active (node A), slot 1 free, slot 2 active (node B),
        // slot 3 active with stale serial.
        let mut set = Mem::new(0x50);
        let mut elems = Mem::new(4 * TSET_ELEM_STRIDE);
        let mut node_a = Mem::new(0x58);
        let mut node_b = Mem::new(0x58);
        node_a.put(TD_SERIAL, 11u32);
        node_a.put(TD_STATUS, TIMER_STATUS_ACTIVE);
        node_a.put(TD_POOL_INDEX, 7i32);
        node_b.put(TD_SERIAL, 22u32);
        node_b.put(TD_STATUS, TIMER_STATUS_ACTIVE);
        node_b.put(TD_POOL_INDEX, 42i32);

        elems.put(0 * TSET_ELEM_STRIDE + TSET_ELEM_SERIAL, 11u32);
        elems.put(0 * TSET_ELEM_STRIDE + TSET_ELEM_NODE, node_a.addr());
        elems.put(2 * TSET_ELEM_STRIDE + TSET_ELEM_SERIAL, 22u32);
        elems.put(2 * TSET_ELEM_STRIDE + TSET_ELEM_NODE, node_b.addr());
        elems.put(3 * TSET_ELEM_STRIDE + TSET_ELEM_SERIAL, 999u32);
        elems.put(3 * TSET_ELEM_STRIDE + TSET_ELEM_NODE, node_b.addr());

        set.put(TSET_ELEMS_DATA, elems.addr());
        set.put(TSET_ELEMS_NUM, 4i32);
        // Inline allocation bitmask: bits 0, 2, 3 set (0b1101); slot 1 free.
        set.put(TSET_ALLOC_INLINE, 0b1101u32);
        set.put(TSET_ALLOC_SECONDARY, 0usize);

        unsafe {
            assert!(verify_delegate_map_entry(set.addr(), 0, node_a.addr()));
            assert!(!verify_delegate_map_entry(set.addr(), 1, node_a.addr()));
            assert!(verify_delegate_map_entry(set.addr(), 2, node_b.addr()));
            assert!(!verify_delegate_map_entry(set.addr(), 3, node_b.addr()));
            assert!(!verify_delegate_map_entry(set.addr(), 4, node_a.addr()));
            assert!(!verify_delegate_map_entry(set.addr(), -1, node_a.addr()));

            let mut seen = Vec::new();
            scan_delegate_map_entries(set.addr(), |pool_idx, set_idx| seen.push((pool_idx, set_idx)));
            assert_eq!(seen, vec![(7, 0), (42, 2)]);
        }

        // Also check `emplace_args_node` extracts `args->val->node`.
        let mut link = Mem::new(16);
        link.put(0, 11u32);
        link.put(8, node_a.addr());
        let mut args = Mem::new(16);
        args.put(8, link.addr());
        assert_eq!(unsafe { emplace_args_node(args.addr()) }, node_a.addr());
        assert_eq!(set.get::<i32>(TSET_ELEMS_NUM), 4);
    }
}

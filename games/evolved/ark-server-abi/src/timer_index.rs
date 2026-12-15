//! Verified Linux ShooterGameServer (v361.7) `FTimerManager` & `ActiveTimerDelegateMap` ABI
//! (Stage 107.1, `BIT_TIMER_INDEX`).
//!
//! Wildcard replaced UE4's binary heap with a sorted doubly-linked list (`ActiveTimerHeap`,
//! `FTimerData::{NextTimer,PrevTimer}`) plus `TMultiMap<void*, FTimerDataLink> ActiveTimerDelegateMap`.
//! All mutations of `ActiveTimerHeap` in the Linux binary go through two functions:
//! - `FTimerManager::HeapPushActive(FTimerManager*, FTimerData&, FTimerData* start_hint)` (`0x291fd50`,
//!   which inlines `HeapLinkTimer` at `0x291fd70..0x291fdf4` and calls `TSet::Emplace` at `0x291fef6`,
//!   its sole caller in the entire binary)
//! - `FTimerManager::RemoveActiveTimer(FTimerManager*, FTimerData*, bool bJustUnlink)` (`0x291fa90`,
//!   which unlinks, walks `ActiveTimerDelegateMap` via `IsBound`/`GetBoundObject` + Jenkins hash,
//!   clears the delegate, pushes `IndexInStorage` to `FreeIndices`, and decrements `ActiveTimerCount`)
//!
//! All raw offsets, prologues, and direct memory access live here so `arkfix/src/timer_index.rs`
//! stays free of raw pointer arithmetic and transmutes.

use crate::ue::is_canonical_ptr;
#[cfg(target_os = "linux")]
use crate::offsets::{WEAK_PTR_ASSIGN, WEAK_PTR_ASSIGN_PROLOGUE, prologue_ok};

// ---------------------------------------------------------------------------
// Verified Linux function addresses and prologues (ShooterGameServer v361.7)
// ---------------------------------------------------------------------------

/// `FTimerManager::HeapPushActive(FTimerManager*, FTimerData&, FTimerData* start_hint) -> FTimerData*`.
pub const HEAP_PUSH_ACTIVE: usize = 0x291fd50;
pub const HEAP_PUSH_ACTIVE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53];

/// `FTimerManager::RemoveActiveTimer(FTimerManager*, FTimerData*, bool bJustUnlink)`.
pub const REMOVE_ACTIVE_TIMER: usize = 0x291fa90;
pub const REMOVE_ACTIVE_TIMER_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50,
];

/// `TSet<TPair<void*, FTimerDataLink>, ...>::Emplace` — sole caller in the binary is `HeapPushActive` (`0x291fef6`).
/// Returns `FSetElementId` (`i32` slot index in `Elements`).
pub const DELEGATE_MAP_EMPLACE: usize = 0x296a800;
pub const DELEGATE_MAP_EMPLACE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];

/// `TSet<TPair<void*, FTimerDataLink>, ...>::Remove(FSetElementId)`.
pub const DELEGATE_MAP_REMOVE: usize = 0x296a1b0;
pub const DELEGATE_MAP_REMOVE_PROLOGUE: &[u8] = &[
    0x8b, 0x47, 0x48, 0x85, 0xc0, 0x74, 0x55, 0x48, 0x63, 0xce, 0x4c, 0x8b, 0x0f,
];

/// `TArray<uint32>::AddUninitialized(int32 Count) -> int32` used by `FreeIndices` at `0x291fd27`.
pub const FREE_INDICES_ADD_UNINIT: usize = 0x884e10;
pub const FREE_INDICES_ADD_UNINIT_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53, 0x48, 0x89, 0xfb];

// ---------------------------------------------------------------------------
// Verified Linux struct field offsets
// ---------------------------------------------------------------------------

/// `FTimerManager` fields (verified in `0x291fa90`, `0x291fd50`, `0x2921310`).
pub const TM_ACTIVE_COUNT: usize = 0x00;
pub const TM_HEAD: usize = crate::prefetch::TM_HEAD; // 0x08
pub const TM_FREE_INDICES: usize = 0x40;
pub const TM_FREE_INDICES_NUM: usize = 0x48;
pub const TM_FREE_INDICES_MAX: usize = 0x4c;
pub const TM_DELEGATE_MAP: usize = 0x60;

/// `FTimerData` fields (size `0x58`, verified in `0x291e880`, `0x291fa90`, `0x291fd50`).
pub const TD_SIZE: usize = 0x58;
pub const TD_LINK_ID: usize = 0x04;
pub const TD_STATUS: usize = 0x08;
pub const TD_EXPIRE: usize = crate::prefetch::TD_EXPIRE; // 0x10
pub const TD_FUNC_DELEGATE: usize = crate::prefetch::TD_FUNC_DELEGATE; // 0x18
pub const TD_WEAK_PTR: usize = crate::prefetch::TD_WEAK_INDEX; // 0x20
pub const TD_FUNC_NAME: usize = 0x28;
pub const TD_QUICK_CACHE: usize = 0x30;
pub const TD_TIMER_HANDLE: usize = 0x38;
pub const TD_NEXT: usize = crate::prefetch::TD_NEXT; // 0x40
pub const TD_PREV: usize = 0x48;
pub const TD_INDEX_IN_STORAGE: usize = 0x50;

/// `ETimerStatus::Type` values observed in Linux disassembly.
pub const TIMER_STATUS_INACTIVE: i32 = 0;
pub const TIMER_STATUS_ACTIVE: i32 = 2;

/// Virtual release method byte offset on `IDelegateInstance` (`call [rax + 0x48]` at `0x291fcf4`).
pub const DELEGATE_RELEASE_VOFF: usize = 0x48;

/// `TSet<TPair<void*, FTimerDataLink>>` layout (`0x296a1b0`, `0x296a800`, `0x291fc8a`).
pub const SET_ELEMENTS_DATA: usize = 0x00;
pub const SET_ELEMENTS_NUM: usize = 0x08;
pub const SET_ALLOC_INLINE: usize = 0x10;
pub const SET_ALLOC_SEC: usize = 0x20;
pub const SET_ALLOC_NUM_BITS: usize = 0x28;
pub const SET_ELEM_STRIDE: usize = 0x20;
pub const SET_ELEM_LINK_ID: usize = 0x08;
pub const SET_ELEM_TIMER_DATA: usize = 0x10;

/// `TPairInitializer<void*&&, const FTimerDataLink&>` layout (`0x296a82c`).
pub const PAIR_INIT_VALUE_PTR: usize = 0x08;
pub const LINK_ID_OFF: usize = 0x00;
pub const LINK_TIMER_DATA_OFF: usize = 0x08;

/// Maps any finite `f64` to an order-preserving `u64` key matching IEEE-754 `<`/`==`/`>`
/// (with `-0.0` normalized to `+0.0` because `ucomisd` treats them as equal). Returns `None`
/// for NaN and ±Inf so callers fall back to stock behavior.
#[inline(always)]
pub fn f64_order_key(v: f64) -> Option<u64> {
    if !v.is_finite() {
        return None;
    }
    let bits = if v == 0.0 { 0u64 } else { v.to_bits() };
    Some(if (bits >> 63) != 0 { !bits } else { bits ^ (1u64 << 63) })
}

// ---------------------------------------------------------------------------
// Typed field readers/writers
// ---------------------------------------------------------------------------

/// # Safety
/// `mgr` must point to a readable `FTimerManager`.
#[inline(always)]
pub unsafe fn mgr_active_count(mgr: usize) -> i32 {
    unsafe { *((mgr + TM_ACTIVE_COUNT) as *const i32) }
}

/// # Safety
/// `mgr` must point to a readable `FTimerManager`.
#[inline(always)]
pub unsafe fn mgr_head(mgr: usize) -> usize {
    unsafe { *((mgr + TM_HEAD) as *const usize) }
}

#[inline(always)]
pub const fn mgr_delegate_map(mgr: usize) -> usize {
    mgr + TM_DELEGATE_MAP
}

/// # Safety
/// `node` must point to a readable `FTimerData`.
#[inline(always)]
pub unsafe fn node_expire(node: usize) -> f64 {
    unsafe { *((node + TD_EXPIRE) as *const f64) }
}

/// # Safety
/// `node` must point to a readable `FTimerData`.
#[inline(always)]
pub unsafe fn node_link_id(node: usize) -> u32 {
    unsafe { *((node + TD_LINK_ID) as *const u32) }
}

/// # Safety
/// `node` must point to a readable `FTimerData`.
#[inline(always)]
pub unsafe fn node_status(node: usize) -> i32 {
    unsafe { *((node + TD_STATUS) as *const i32) }
}

/// # Safety
/// `node` must point to a readable `FTimerData`.
#[inline(always)]
pub unsafe fn node_next(node: usize) -> usize {
    unsafe { *((node + TD_NEXT) as *const usize) }
}

/// # Safety
/// `node` must point to a readable `FTimerData`.
#[inline(always)]
pub unsafe fn node_prev(node: usize) -> usize {
    unsafe { *((node + TD_PREV) as *const usize) }
}

/// # Safety
/// `node` must point to a readable `FTimerData`.
#[inline(always)]
pub unsafe fn node_storage_index(node: usize) -> i32 {
    unsafe { *((node + TD_INDEX_IN_STORAGE) as *const i32) }
}

/// Extracts `(link_id, timer_data)` from `TSet::Emplace`'s `TPairInitializer` argument (`rsi`).
///
/// # Safety
/// `pair_init` must be the `TPairInitializer` passed to `DELEGATE_MAP_EMPLACE`.
#[inline(always)]
pub unsafe fn pair_init_timer_link(pair_init: usize) -> Option<(u32, usize)> {
    if !is_canonical_ptr(pair_init) {
        return None;
    }
    let val_ptr = unsafe { *((pair_init + PAIR_INIT_VALUE_PTR) as *const usize) };
    if !is_canonical_ptr(val_ptr) {
        return None;
    }
    let link_id = unsafe { *((val_ptr + LINK_ID_OFF) as *const u32) };
    let timer_data = unsafe { *((val_ptr + LINK_TIMER_DATA_OFF) as *const usize) };
    is_canonical_ptr(timer_data).then_some((link_id, timer_data))
}

/// O(1) validation that `node` is still live and linked in `mgr->ActiveTimerHeap` with the exact
/// cached `LinkID` and `ExpireTime` key.
///
/// # Safety
/// `mgr` must point to a readable `FTimerManager`; `node` is checked for canonical alignment first.
#[inline(always)]
pub unsafe fn node_is_live_active(mgr: usize, node: usize, expected_link_id: u32, expected_key: u64) -> bool {
    if !is_canonical_ptr(node) {
        return false;
    }
    if unsafe { node_status(node) } != TIMER_STATUS_ACTIVE {
        return false;
    }
    if unsafe { node_link_id(node) } != expected_link_id {
        return false;
    }
    if f64_order_key(unsafe { node_expire(node) }) != Some(expected_key) {
        return false;
    }
    let prev = unsafe { node_prev(node) };
    prev != 0 || unsafe { mgr_head(mgr) } == node
}

/// O(1) verification that `ActiveTimerDelegateMap` slot `elem_id` is currently allocated and
/// still holds `(link_id, node)`.
///
/// # Safety
/// `set` must point to a readable `ActiveTimerDelegateMap` (`TSet`).
#[inline(always)]
pub unsafe fn tset_slot_matches(set: usize, elem_id: i32, node: usize, link_id: u32) -> bool {
    if elem_id < 0 || !is_canonical_ptr(set) {
        return false;
    }
    let num = unsafe { *((set + SET_ELEMENTS_NUM) as *const i32) };
    let num_bits = unsafe { *((set + SET_ALLOC_NUM_BITS) as *const i32) };
    if elem_id >= num || elem_id >= num_bits {
        return false;
    }
    let sec_bits = unsafe { *((set + SET_ALLOC_SEC) as *const usize) };
    let words = if sec_bits != 0 {
        if !is_canonical_ptr(sec_bits) {
            return false;
        }
        sec_bits as *const u32
    } else {
        (set + SET_ALLOC_INLINE) as *const u32
    };
    let idx = elem_id as usize;
    let word = unsafe { *words.add(idx >> 5) };
    if (word & (1u32 << (idx & 31))) == 0 {
        return false;
    }
    let data = unsafe { *((set + SET_ELEMENTS_DATA) as *const usize) };
    if !is_canonical_ptr(data) {
        return false;
    }
    let elem = data + idx * SET_ELEM_STRIDE;
    unsafe {
        *((elem + SET_ELEM_TIMER_DATA) as *const usize) == node
            && *((elem + SET_ELEM_LINK_ID) as *const u32) == link_id
    }
}

/// Unlinks `node` from `mgr->ActiveTimerHeap` and zeroes `node->{NextTimer,PrevTimer}`:
/// exact mirror of `RemoveActiveTimer` `0x291faa4..0x291fad3`.
///
/// # Safety
/// `mgr` and `node` must be valid, writable `FTimerManager` and `FTimerData` pointers.
#[inline(always)]
pub unsafe fn unlink_active_node(mgr: usize, node: usize) {
    let prev = unsafe { *((node + TD_PREV) as *const usize) };
    let next = unsafe { *((node + TD_NEXT) as *const usize) };
    if prev != 0 {
        unsafe { *((prev + TD_NEXT) as *mut usize) = next };
    }
    if next != 0 {
        unsafe { *((next + TD_PREV) as *mut usize) = prev };
    }
    if unsafe { *((mgr + TM_HEAD) as *const usize) } == node {
        unsafe { *((mgr + TM_HEAD) as *mut usize) = next };
    }
    unsafe {
        *((node + TD_NEXT) as *mut usize) = 0;
        *((node + TD_PREV) as *mut usize) = 0;
    }
}

/// Finishes `RemoveActiveTimer` after unlinking and delegate-map removal (`0x291fce0..0x291fd3d`):
/// marks `Status = Inactive`, releases `FuncDelegate`, resets `WeakPtr`/`FuncName`/`QuickCache`/`TimerHandle`,
/// pushes `IndexInStorage` onto `FreeIndices`, and decrements `ActiveTimerCount`.
///
/// Parameterized on the engine helpers so unit tests can execute the exact sequence on mock memory.
///
/// # Safety
/// `mgr` and `node` must be valid, writable `FTimerManager` and `FTimerData` pointers.
#[inline(always)]
pub unsafe fn finalize_removed_node_with(
    mgr: usize,
    node: usize,
    release_delegate: unsafe fn(usize),
    assign_weak_null: unsafe fn(usize),
    add_uninit_free_idx: unsafe fn(usize, i32) -> i32,
) {
    unsafe {
        *((node + TD_STATUS) as *mut i32) = TIMER_STATUS_INACTIVE;
        let func_del = *((node + TD_FUNC_DELEGATE) as *const usize);
        if func_del != 0 {
            release_delegate(func_del);
            *((node + TD_FUNC_DELEGATE) as *mut usize) = 0;
        }
        assign_weak_null(node + TD_WEAK_PTR);
        *((node + TD_FUNC_NAME) as *mut u64) = 0;
        *((node + TD_QUICK_CACHE) as *mut usize) = 0;
        *((node + TD_TIMER_HANDLE) as *mut i32) = -1;

        let storage_idx = *((node + TD_INDEX_IN_STORAGE) as *const i32);
        let free_data = *((mgr + TM_FREE_INDICES) as *const usize);
        let free_num = *((mgr + TM_FREE_INDICES_NUM) as *const i32);
        let free_max = *((mgr + TM_FREE_INDICES_MAX) as *const i32);
        if free_data != 0 && free_num >= 0 && free_num < free_max {
            *((free_data + (free_num as usize) * 4) as *mut i32) = storage_idx;
            *((mgr + TM_FREE_INDICES_NUM) as *mut i32) = free_num + 1;
        } else {
            let slot = add_uninit_free_idx(mgr + TM_FREE_INDICES, 1);
            let data_after = *((mgr + TM_FREE_INDICES) as *const usize);
            if data_after != 0 && slot >= 0 {
                *((data_after + (slot as usize) * 4) as *mut i32) = storage_idx;
            }
        }
        let count_ptr = (mgr + TM_ACTIVE_COUNT) as *mut i32;
        *count_ptr = (*count_ptr).wrapping_sub(1);
    }
}

/// Checks once that all direct helper prologues (`TSet::Remove`, `FWeakObjectPtr::operator=`,
/// `FreeIndices::AddUninitialized`) match the live Linux binary before fast-path removal is used.
#[cfg(target_os = "linux")]
pub fn fast_remove_helpers_ok() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| unsafe {
        prologue_ok(DELEGATE_MAP_REMOVE, DELEGATE_MAP_REMOVE_PROLOGUE)
            && prologue_ok(WEAK_PTR_ASSIGN, WEAK_PTR_ASSIGN_PROLOGUE)
            && prologue_ok(FREE_INDICES_ADD_UNINIT, FREE_INDICES_ADD_UNINIT_PROLOGUE)
    })
}

/// O(1) replacement body for `RemoveActiveTimer(mgr, node, false)` when `elem_id` in
/// `ActiveTimerDelegateMap` was verified by [`tset_slot_matches`]: skips `IsBound`/`GetBoundObject`,
/// `ConditionalRehash`, Jenkins hashing, and bucket-chain scans.
///
/// # Safety
/// Must run on the Linux server game thread with a live `mgr`/`node` and a verified `elem_id`.
#[cfg(target_os = "linux")]
#[inline]
pub unsafe fn fast_remove_active_node(mgr: usize, node: usize, elem_id: i32) {
    unsafe fn release_delegate(func_del: usize) {
        let vtable = unsafe { *(func_del as *const usize) };
        let f: extern "C" fn(usize) = unsafe { std::mem::transmute(*((vtable + DELEGATE_RELEASE_VOFF) as *const usize)) };
        f(func_del);
    }
    unsafe fn assign_weak_null(weak_ptr: usize) {
        let f: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(WEAK_PTR_ASSIGN) };
        f(weak_ptr, 0);
    }
    unsafe fn add_uninit(arr: usize, count: i32) -> i32 {
        let f: extern "C" fn(usize, i32) -> i32 = unsafe { std::mem::transmute(FREE_INDICES_ADD_UNINIT) };
        f(arr, count)
    }
    unsafe {
        unlink_active_node(mgr, node);
        let remove_fn: extern "C" fn(usize, i32) = std::mem::transmute(DELEGATE_MAP_REMOVE);
        remove_fn(mgr_delegate_map(mgr), elem_id);
        finalize_removed_node_with(mgr, node, release_delegate, assign_weak_null, add_uninit);
    }
}

/// Exact Rust replica of Linux `FTimerManager::HeapLinkTimer` (`0x291fd70..0x291fdf4`), returning
/// how many list-walk steps it took (for unit tests verifying exact stock ordering and 0-step hints).
///
/// # Safety
/// `mgr` and `node` (and any reachable nodes from `start_hint` / `mgr->ActiveTimerHeap`) must be
/// valid, writable mock or live `FTimerManager`/`FTimerData` structures.
pub unsafe fn stock_heap_link_timer(mgr: usize, node: usize, start_hint: usize) -> usize {
    let mut cur = if start_hint != 0 { start_hint } else { unsafe { mgr_head(mgr) } };
    if cur == 0 {
        unsafe {
            *((node + TD_NEXT) as *mut usize) = 0;
            *((node + TD_PREV) as *mut usize) = 0;
            *((mgr + TM_HEAD) as *mut usize) = node;
        }
        return 0;
    }
    let node_exp = unsafe { node_expire(node) };
    let mut steps = 0usize;
    loop {
        let prev = unsafe { node_prev(cur) };
        if prev != 0 && unsafe { node_expire(prev) } > node_exp {
            cur = prev;
            steps += 1;
            continue;
        }
        if unsafe { node_expire(cur) } >= node_exp {
            unsafe {
                *((node + TD_PREV) as *mut usize) = prev;
                if prev != 0 {
                    *((prev + TD_NEXT) as *mut usize) = node;
                }
                *((cur + TD_PREV) as *mut usize) = node;
                *((node + TD_NEXT) as *mut usize) = cur;
                if prev == 0 {
                    *((mgr + TM_HEAD) as *mut usize) = node;
                }
            }
            return steps;
        }
        let next = unsafe { node_next(cur) };
        if next == 0 {
            unsafe {
                *((cur + TD_NEXT) as *mut usize) = node;
                *((node + TD_PREV) as *mut usize) = cur;
                *((node + TD_NEXT) as *mut usize) = 0;
            }
            return steps;
        }
        cur = next;
        steps += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Mem(Vec<u64>);
    impl Mem {
        fn new(bytes: usize) -> Self {
            Self(vec![0; bytes.div_ceil(8)])
        }
        fn addr(&self) -> usize {
            self.0.as_ptr() as usize
        }
        fn put<T: Copy>(&mut self, off: usize, v: T) {
            unsafe { std::ptr::write_unaligned((self.0.as_mut_ptr() as *mut u8).add(off) as *mut T, v) };
        }
        fn get<T: Copy>(&self, off: usize) -> T {
            unsafe { std::ptr::read_unaligned((self.0.as_ptr() as *const u8).add(off) as *const T) }
        }
    }

    #[test]
    fn f64_order_key_is_strictly_monotone_and_merges_signed_zero() {
        let vals = [-1e100, -100.0, -1.0, -1e-300, -f64::MIN_POSITIVE, 0.0, f64::MIN_POSITIVE, 1e-300, 1.0, 100.0, 1e100];
        let keys: Vec<u64> = vals.iter().map(|&v| f64_order_key(v).unwrap()).collect();
        for w in keys.windows(2) {
            assert!(w[0] < w[1], "order violated: {} >= {}", w[0], w[1]);
        }
        assert_eq!(f64_order_key(-0.0), f64_order_key(0.0));
        assert_eq!(f64_order_key(f64::NAN), None);
        assert_eq!(f64_order_key(f64::INFINITY), None);
        assert_eq!(f64_order_key(f64::NEG_INFINITY), None);
    }

    #[test]
    fn tset_slot_matches_checks_allocation_bits_inline_and_secondary() {
        let mut elems = Mem::new(SET_ELEM_STRIDE * 40);
        let node = Mem::new(TD_SIZE);
        let elem_id = 35i32;
        elems.put(elem_id as usize * SET_ELEM_STRIDE + SET_ELEM_LINK_ID, 77u32);
        elems.put(elem_id as usize * SET_ELEM_STRIDE + SET_ELEM_TIMER_DATA, node.addr());

        let mut set = Mem::new(0x50);
        set.put(SET_ELEMENTS_DATA, elems.addr());
        set.put(SET_ELEMENTS_NUM, 40i32);
        set.put(SET_ALLOC_NUM_BITS, 40i32);

        // Inline bitset: word 1, bit 3 (35 = 32 + 3).
        set.put(SET_ALLOC_INLINE + 4, 1u32 << 3);
        assert!(unsafe { tset_slot_matches(set.addr(), elem_id, node.addr(), 77) });
        assert!(!unsafe { tset_slot_matches(set.addr(), elem_id, node.addr(), 78) });
        assert!(!unsafe { tset_slot_matches(set.addr(), elem_id, node.addr() + 8, 77) });
        assert!(!unsafe { tset_slot_matches(set.addr(), 34, node.addr(), 77) });
        assert!(!unsafe { tset_slot_matches(set.addr(), -1, node.addr(), 77) });
        assert!(!unsafe { tset_slot_matches(set.addr(), 40, node.addr(), 77) });

        // Secondary bitset overrides inline.
        let mut sec = Mem::new(16);
        set.put(SET_ALLOC_SEC, sec.addr());
        assert!(!unsafe { tset_slot_matches(set.addr(), elem_id, node.addr(), 77) });
        sec.put(4, 1u32 << 3);
        assert!(unsafe { tset_slot_matches(set.addr(), elem_id, node.addr(), 77) });
    }

    #[test]
    fn finalize_removed_node_matches_stock_side_effects() {
        static RELEASED: AtomicUsize = AtomicUsize::new(0);
        static WEAK_CLEARED: AtomicUsize = AtomicUsize::new(0);
        unsafe fn mock_release(p: usize) {
            RELEASED.store(p, Ordering::Relaxed);
        }
        unsafe fn mock_weak(p: usize) {
            WEAK_CLEARED.store(p, Ordering::Relaxed);
        }
        unsafe fn mock_add_uninit(_: usize, _: i32) -> i32 {
            panic!("should take inline FreeIndices fast path");
        }

        let mut mgr = Mem::new(0x120);
        let free_buf = Mem::new(16);
        mgr.put(TM_ACTIVE_COUNT, 5i32);
        mgr.put(TM_FREE_INDICES, free_buf.addr());
        mgr.put(TM_FREE_INDICES_NUM, 1i32);
        mgr.put(TM_FREE_INDICES_MAX, 4i32);

        let mut node = Mem::new(TD_SIZE);
        node.put(TD_STATUS, TIMER_STATUS_ACTIVE);
        node.put(TD_FUNC_DELEGATE, 0x1234_5678usize);
        node.put(TD_FUNC_NAME, 0xabcd_ef01u64);
        node.put(TD_QUICK_CACHE, 0x9999_0000usize);
        node.put(TD_TIMER_HANDLE, 42i32);
        node.put(TD_INDEX_IN_STORAGE, 13i32);

        unsafe { finalize_removed_node_with(mgr.addr(), node.addr(), mock_release, mock_weak, mock_add_uninit) };

        assert_eq!(node.get::<i32>(TD_STATUS), TIMER_STATUS_INACTIVE);
        assert_eq!(node.get::<usize>(TD_FUNC_DELEGATE), 0);
        assert_eq!(node.get::<u64>(TD_FUNC_NAME), 0);
        assert_eq!(node.get::<usize>(TD_QUICK_CACHE), 0);
        assert_eq!(node.get::<i32>(TD_TIMER_HANDLE), -1);
        assert_eq!(RELEASED.load(Ordering::Relaxed), 0x1234_5678);
        assert_eq!(WEAK_CLEARED.load(Ordering::Relaxed), node.addr() + TD_WEAK_PTR);
        assert_eq!(mgr.get::<i32>(TM_ACTIVE_COUNT), 4);
        assert_eq!(mgr.get::<i32>(TM_FREE_INDICES_NUM), 2);
        assert_eq!(free_buf.get::<i32>(4), 13);
    }

    #[test]
    fn stock_heap_link_and_unlink_keep_doubly_linked_order() {
        let mgr = Mem::new(0x120);
        let mut n0 = Mem::new(TD_SIZE);
        let mut n1 = Mem::new(TD_SIZE);
        let mut n2 = Mem::new(TD_SIZE);
        n0.put(TD_EXPIRE, 10.0f64);
        n1.put(TD_EXPIRE, 20.0f64);
        n2.put(TD_EXPIRE, 15.0f64);

        unsafe {
            stock_heap_link_timer(mgr.addr(), n1.addr(), 0);
            stock_heap_link_timer(mgr.addr(), n0.addr(), 0);
            stock_heap_link_timer(mgr.addr(), n2.addr(), 0);
        }
        assert_eq!(unsafe { mgr_head(mgr.addr()) }, n0.addr());
        assert_eq!(unsafe { node_next(n0.addr()) }, n2.addr());
        assert_eq!(unsafe { node_next(n2.addr()) }, n1.addr());
        assert_eq!(unsafe { node_next(n1.addr()) }, 0);
        assert_eq!(unsafe { node_prev(n1.addr()) }, n2.addr());
        assert_eq!(unsafe { node_prev(n2.addr()) }, n0.addr());
        assert_eq!(unsafe { node_prev(n0.addr()) }, 0);

        unsafe { unlink_active_node(mgr.addr(), n2.addr()) };
        assert_eq!(unsafe { node_next(n0.addr()) }, n1.addr());
        assert_eq!(unsafe { node_prev(n1.addr()) }, n0.addr());
        assert_eq!(unsafe { node_next(n2.addr()) }, 0);
        assert_eq!(unsafe { node_prev(n2.addr()) }, 0);
    }
}

//! O(log N) timer heap `start_hint` index and O(1) `ActiveTimerDelegateMap` removal
//! (`BIT_TIMER_INDEX`, Stage 107.1).
//!
//! Wildcard replaced UE4's binary heap with a sorted doubly-linked list (`ActiveTimerHeap`) plus
//! `TMultiMap<void*, FTimerDataLink> ActiveTimerDelegateMap`. On Gen2, firing and re-arming timers
//! spends ~3.1% of a core in linear walks inside `HeapPushActive` (`0x291fd50`, inlined
//! `HeapLinkTimer`) and `IsBound`/`GetBoundObject` + bucket-chain scans inside `RemoveActiveTimer`
//! (`0x291fa90`).
//!
//! This module keeps:
//! 1. A `BTreeMap<u64, Bucket>` keyed by IEEE-754 order-preserving `ExpireTime` mapping each
//!    distinct `ExpireTime` to the `(first, last)` active nodes of its contiguous run in
//!    `ActiveTimerHeap`. Before calling stock `HeapPushActive`, we compute the exact insertion
//!    boundary matching stock's `start_hint` tie-breaking semantics:
//!    - `start_hint == 0` or `start_hint.ExpireTime < t`: `lower_bound(t).first` (front of ties) or tail
//!    - `start_hint.ExpireTime > t`: `upper_bound(t).first` (back of ties)
//!    - `start_hint.ExpireTime == t`: keep `start_hint` unchanged
//!    Every candidate hint is O(1)-validated (`Status == Active`, `LinkID`, `ExpireTime`, linked)
//!    before passing to stock `HeapPushActive`, falling back cleanly on any mismatch.
//! 2. A flat `Vec<DelegateSlot>` indexed by `FTimerData::IndexInStorage` recording the exact
//!    `FSetElementId` returned by `ActiveTimerDelegateMap::Emplace` (`0x296a800`, whose sole caller
//!    in the binary is `HeapPushActive`). On `RemoveActiveTimer`, after O(1) verification that the
//!    slot is still allocated and holds `(LinkID, node)`, we unlink + call `TSet::Remove(set, id)`
//!    + finalize directly, skipping `IsBound`/`GetBoundObject`, Jenkins hashing, and bucket scans.

use crate::gt_cell::GtConstCell;
use crate::hotswap::attach_hook;
use crate::{BIT_TIMER_INDEX, active, active_gt_fast};
use ark_server_abi::timer_index::{
    DELEGATE_MAP_EMPLACE, DELEGATE_MAP_EMPLACE_PROLOGUE, HEAP_PUSH_ACTIVE, HEAP_PUSH_ACTIVE_PROLOGUE,
    REMOVE_ACTIVE_TIMER, REMOVE_ACTIVE_TIMER_PROLOGUE, TIMER_STATUS_ACTIVE, f64_order_key, fast_remove_active_node,
    fast_remove_helpers_ok, mgr_active_count, mgr_delegate_map, mgr_head, node_expire, node_is_live_active,
    node_link_id, node_next, node_prev, node_status, node_storage_index, pair_init_timer_link, tset_slot_matches,
};
use ark_server_abi::ue::is_canonical_ptr;
use arkhook::Prologue;
use game_toolkit::call::{OrigSlot, fn_addr};
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ops::Bound;

type HeapPushActiveFn = unsafe extern "C" fn(usize, usize, usize) -> usize;
type RemoveActiveTimerFn = unsafe extern "C" fn(usize, usize, u8);
type DelegateMapEmplaceFn = unsafe extern "C" fn(usize, usize, usize) -> i32;

static HEAP_PUSH_ORIG: OrigSlot<HeapPushActiveFn> = OrigSlot::new();
static REMOVE_ACTIVE_ORIG: OrigSlot<RemoveActiveTimerFn> = OrigSlot::new();
static DELEGATE_EMPLACE_ORIG: OrigSlot<DelegateMapEmplaceFn> = OrigSlot::new();

/// Safety bound on linked-list walks during initial sync/rebuild (prevents infinite loop on corrupt lists).
const REBUILD_WALK_MAX: usize = 500_000;
/// Cap on flat `IndexInStorage` side-table growth to avoid runaway allocation on bogus indices.
const MAX_STORAGE_SLOTS: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bucket {
    first: usize,
    first_id: u32,
    last: usize,
    last_id: u32,
    count: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DelegateSlot {
    set: usize,
    node: usize,
    link_id: u32,
    elem_id: i32,
}

struct TimerIndex {
    mgr: usize,
    synced: bool,
    has_non_finite: bool,
    tracked_count: i32,
    buckets: BTreeMap<u64, Bucket>,
    delegate_slots: Vec<DelegateSlot>,
}

impl TimerIndex {
    const fn new() -> Self {
        Self {
            mgr: 0,
            synced: false,
            has_non_finite: false,
            tracked_count: 0,
            buckets: BTreeMap::new(),
            delegate_slots: Vec::new(),
        }
    }

    fn invalidate(&mut self) {
        self.synced = false;
        self.has_non_finite = false;
        self.buckets.clear();
        self.tracked_count = 0;
    }

    fn clear_all(&mut self) {
        self.mgr = 0;
        self.invalidate();
        self.delegate_slots.clear();
    }

    /// Rebuilds `buckets` from `mgr->ActiveTimerHeap` in one forward pass (used on first call after
    /// boot/hot-swap/bit-toggle or if an external mutation changed `ActiveTimerCount`).
    unsafe fn rebuild(&mut self, mgr: usize) {
        self.mgr = mgr;
        self.buckets.clear();
        self.has_non_finite = false;
        let mut cur = unsafe { mgr_head(mgr) };
        let mut visited = 0usize;
        while is_canonical_ptr(cur) && visited < REBUILD_WALK_MAX {
            visited += 1;
            let exp = unsafe { node_expire(cur) };
            let link_id = unsafe { node_link_id(cur) };
            match f64_order_key(exp) {
                Some(key) => match self.buckets.entry(key) {
                    Entry::Vacant(v) => {
                        v.insert(Bucket { first: cur, first_id: link_id, last: cur, last_id: link_id, count: 1 });
                    }
                    Entry::Occupied(mut o) => {
                        let b = o.get_mut();
                        b.last = cur;
                        b.last_id = link_id;
                        b.count += 1;
                    }
                },
                None => {
                    self.has_non_finite = true;
                }
            }
            cur = unsafe { node_next(cur) };
        }
        self.tracked_count = unsafe { mgr_active_count(mgr) };
        self.synced = visited < REBUILD_WALK_MAX && !is_canonical_ptr(cur);
    }

    #[inline]
    unsafe fn ensure_synced(&mut self, mgr: usize) {
        if !self.synced || self.mgr != mgr || self.tracked_count != unsafe { mgr_active_count(mgr) } {
            unsafe { self.rebuild(mgr) };
        }
    }

    /// Computes a validated `start_hint` for `HeapPushActive(mgr, in_data, orig_hint)` that makes
    /// stock's `HeapLinkTimer` land at the exact same position (including tie order) in 0 list steps.
    unsafe fn choose_hint(&mut self, mgr: usize, in_data: usize, orig_hint: usize) -> usize {
        unsafe { self.ensure_synced(mgr) };
        if !self.synced || self.has_non_finite {
            return orig_hint;
        }
        let target_exp = unsafe { node_expire(in_data) };
        let Some(target_key) = f64_order_key(target_exp) else {
            return orig_hint;
        };

        // Determine whether stock would walk forward (lower_bound / tail), backward (upper_bound),
        // or stop immediately (orig_hint already has equal ExpireTime).
        enum Mode {
            LowerOrTail,
            Upper,
            KeepOrig,
        }
        let mode = if is_canonical_ptr(orig_hint) {
            let h_exp = unsafe { node_expire(orig_hint) };
            match f64_order_key(h_exp) {
                None => Mode::KeepOrig,
                Some(hk) if hk == target_key => Mode::KeepOrig,
                Some(hk) if hk < target_key => Mode::LowerOrTail,
                Some(_) => Mode::Upper,
            }
        } else {
            Mode::LowerOrTail
        };

        if matches!(mode, Mode::KeepOrig) {
            return orig_hint;
        }

        let pick = |buckets: &BTreeMap<u64, Bucket>| -> Option<(usize, u32, u64)> {
            match mode {
                Mode::LowerOrTail => {
                    if let Some((&k, b)) = buckets.range(target_key..).next() {
                        Some((b.first, b.first_id, k))
                    } else {
                        buckets.last_key_value().map(|(&k, b)| (b.last, b.last_id, k))
                    }
                }
                Mode::Upper => buckets
                    .range((Bound::Excluded(target_key), Bound::Unbounded))
                    .next()
                    .map(|(&k, b)| (b.first, b.first_id, k)),
                Mode::KeepOrig => None,
            }
        };

        if let Some((cand, cand_id, cand_key)) = pick(&self.buckets) {
            if unsafe { node_is_live_active(mgr, cand, cand_id, cand_key) } {
                return cand;
            }
            // Stale entry detected: rebuild once from the live list and retry safely.
            unsafe { self.rebuild(mgr) };
            if self.synced
                && !self.has_non_finite
                && let Some((cand2, cand2_id, cand2_key)) = pick(&self.buckets)
                && unsafe { node_is_live_active(mgr, cand2, cand2_id, cand2_key) }
            {
                return cand2;
            }
            return orig_hint;
        }

        // Empty buckets (empty active list): 0 lets stock set head directly.
        if self.buckets.is_empty() && unsafe { mgr_head(mgr) } == 0 {
            return 0;
        }
        orig_hint
    }

    /// Updates `buckets` right after stock `HeapPushActive` linked `node` into `mgr->ActiveTimerHeap`.
    unsafe fn on_inserted(&mut self, mgr: usize, node: usize) {
        if !self.synced || self.mgr != mgr {
            return;
        }
        if !is_canonical_ptr(node) {
            self.invalidate();
            return;
        }
        let exp = unsafe { node_expire(node) };
        let Some(key) = f64_order_key(exp) else {
            self.has_non_finite = true;
            self.tracked_count = unsafe { mgr_active_count(mgr) };
            return;
        };
        let link_id = unsafe { node_link_id(node) };
        let prev = unsafe { node_prev(node) };
        let next = unsafe { node_next(node) };
        match self.buckets.entry(key) {
            Entry::Vacant(v) => {
                v.insert(Bucket { first: node, first_id: link_id, last: node, last_id: link_id, count: 1 });
            }
            Entry::Occupied(mut o) => {
                let b = o.get_mut();
                b.count += 1;
                if next == b.first {
                    b.first = node;
                    b.first_id = link_id;
                }
                if prev == b.last {
                    b.last = node;
                    b.last_id = link_id;
                }
            }
        }
        self.tracked_count = unsafe { mgr_active_count(mgr) };
    }

    /// Updates `buckets` BEFORE `node` is unlinked from `mgr->ActiveTimerHeap` (so `prev`/`next` are
    /// still intact).
    unsafe fn on_removing(&mut self, mgr: usize, node: usize) {
        if !self.synced || self.mgr != mgr {
            return;
        }
        let exp = unsafe { node_expire(node) };
        let Some(key) = f64_order_key(exp) else {
            // A non-finite timer is leaving; rebuild on next insert to clear `has_non_finite`.
            self.invalidate();
            return;
        };
        let prev = unsafe { node_prev(node) };
        let next = unsafe { node_next(node) };
        let mut need_invalidate = false;
        if let Entry::Occupied(mut o) = self.buckets.entry(key) {
            let b = o.get_mut();
            if b.count <= 1 {
                o.remove();
            } else {
                b.count -= 1;
                if b.first == node {
                    if is_canonical_ptr(next)
                        && unsafe { node_status(next) } == TIMER_STATUS_ACTIVE
                        && f64_order_key(unsafe { node_expire(next) }) == Some(key)
                    {
                        b.first = next;
                        b.first_id = unsafe { node_link_id(next) };
                    } else {
                        need_invalidate = true;
                    }
                }
                if b.last == node {
                    if is_canonical_ptr(prev)
                        && unsafe { node_status(prev) } == TIMER_STATUS_ACTIVE
                        && f64_order_key(unsafe { node_expire(prev) }) == Some(key)
                    {
                        b.last = prev;
                        b.last_id = unsafe { node_link_id(prev) };
                    } else {
                        need_invalidate = true;
                    }
                }
            }
        } else {
            need_invalidate = true;
        }
        if need_invalidate {
            self.invalidate();
        }
    }

    #[inline]
    fn record_delegate_slot(&mut self, set: usize, storage_idx: i32, node: usize, link_id: u32, elem_id: i32) {
        if storage_idx < 0 || elem_id < 0 {
            return;
        }
        let idx = storage_idx as usize;
        if idx >= MAX_STORAGE_SLOTS {
            return;
        }
        if idx >= self.delegate_slots.len() {
            self.delegate_slots.resize(idx + 1, DelegateSlot::default());
        }
        self.delegate_slots[idx] = DelegateSlot { set, node, link_id, elem_id };
    }

    #[inline]
    fn take_delegate_slot(&mut self, set: usize, storage_idx: i32, node: usize, link_id: u32) -> Option<i32> {
        if storage_idx < 0 {
            return None;
        }
        let idx = storage_idx as usize;
        let slot = self.delegate_slots.get_mut(idx)?;
        let saved = *slot;
        *slot = DelegateSlot::default();
        if saved.set == set && saved.node == node && saved.link_id == link_id && saved.elem_id >= 0 {
            Some(saved.elem_id)
        } else {
            None
        }
    }
}

static TIMER_INDEX: GtConstCell<TimerIndex> = GtConstCell::new(TimerIndex::new());

extern "C" fn hook_heap_push_active(mgr: usize, in_data: usize, start_hint: usize) -> usize {
    let Some(orig) = HEAP_PUSH_ORIG.load() else {
        return 0;
    };
    if !active_gt_fast(BIT_TIMER_INDEX) || !is_canonical_ptr(mgr) || !is_canonical_ptr(in_data) {
        unsafe { TIMER_INDEX.get_mut().invalidate() };
        return unsafe { orig(mgr, in_data, start_hint) };
    }

    // Borrow ends strictly before calling `orig`, because `orig` invokes `hook_tset_emplace`.
    let chosen_hint = unsafe { TIMER_INDEX.get_mut().choose_hint(mgr, in_data, start_hint) };
    let node = unsafe { orig(mgr, in_data, chosen_hint) };
    unsafe { TIMER_INDEX.get_mut().on_inserted(mgr, node) };
    node
}

extern "C" fn hook_tset_emplace(set: usize, pair_init: usize, b_already_in_set: usize) -> i32 {
    let Some(orig) = DELEGATE_EMPLACE_ORIG.load() else {
        return -1;
    };
    let elem_id = unsafe { orig(set, pair_init, b_already_in_set) };
    if active_gt_fast(BIT_TIMER_INDEX)
        && elem_id >= 0
        && let Some((link_id, timer_data)) = unsafe { pair_init_timer_link(pair_init) }
    {
        let storage_idx = unsafe { node_storage_index(timer_data) };
        unsafe {
            TIMER_INDEX
                .get_mut()
                .record_delegate_slot(set, storage_idx, timer_data, link_id, elem_id);
        }
    }
    elem_id
}

extern "C" fn hook_remove_active_timer(mgr: usize, node: usize, b_just_unlink: u8) {
    let Some(orig) = REMOVE_ACTIVE_ORIG.load() else {
        return;
    };
    if !active_gt_fast(BIT_TIMER_INDEX) || !is_canonical_ptr(mgr) || !is_canonical_ptr(node) {
        unsafe { TIMER_INDEX.get_mut().invalidate() };
        unsafe { orig(mgr, node, b_just_unlink) };
        return;
    }

    if b_just_unlink != 0 {
        unsafe { TIMER_INDEX.get_mut().invalidate() };
        unsafe { orig(mgr, node, b_just_unlink) };
        return;
    }

    let set = mgr_delegate_map(mgr);
    let storage_idx = unsafe { node_storage_index(node) };
    let link_id = unsafe { node_link_id(node) };

    // Update buckets and claim tracked TSet slot strictly before unlinking / calling orig.
    let fast_elem_id = {
        let idx = unsafe { TIMER_INDEX.get_mut() };
        unsafe { idx.on_removing(mgr, node) };
        idx.take_delegate_slot(set, storage_idx, node, link_id)
    };

    if let Some(elem_id) = fast_elem_id
        && fast_remove_helpers_ok()
        && unsafe { tset_slot_matches(set, elem_id, node, link_id) }
    {
        unsafe { fast_remove_active_node(mgr, node, elem_id) };
    } else {
        unsafe { orig(mgr, node, b_just_unlink) };
    }

    let idx = unsafe { TIMER_INDEX.get_mut() };
    if idx.synced && idx.mgr == mgr {
        idx.tracked_count = unsafe { mgr_active_count(mgr) };
    }
}

/// Installs the three `FTimerManager` hooks when `BIT_TIMER_INDEX` is enabled at activation.
/// Returns the number of hooks installed.
pub(crate) fn install() -> u32 {
    if !active(BIT_TIMER_INDEX) {
        return 0;
    }
    let mut n = 0u32;
    let specs: [(&str, usize, &'static [u8], usize, &std::sync::atomic::AtomicUsize); 3] = [
        (
            "FTimerManager::HeapPushActive",
            HEAP_PUSH_ACTIVE,
            HEAP_PUSH_ACTIVE_PROLOGUE,
            fn_addr(hook_heap_push_active as HeapPushActiveFn),
            HEAP_PUSH_ORIG.slot(),
        ),
        (
            "FTimerManager::RemoveActiveTimer",
            REMOVE_ACTIVE_TIMER,
            REMOVE_ACTIVE_TIMER_PROLOGUE,
            fn_addr(hook_remove_active_timer as RemoveActiveTimerFn),
            REMOVE_ACTIVE_ORIG.slot(),
        ),
        (
            "FTimerManager::ActiveTimerDelegateMap::Emplace",
            DELEGATE_MAP_EMPLACE,
            DELEGATE_MAP_EMPLACE_PROLOGUE,
            fn_addr(hook_tset_emplace as DelegateMapEmplaceFn),
            DELEGATE_EMPLACE_ORIG.slot(),
        ),
    ];
    for (name, addr, prologue, replacement, slot) in specs {
        match unsafe { attach_hook(addr, &Prologue(prologue), replacement, slot) } {
            Ok(()) => n += 1,
            Err(e) => eprintln!("arkfix: timer_index skipped {name}: {e}"),
        }
    }
    if n == 3 {
        eprintln!("arkfix: FTimerManager O(log N) link hint + O(1) delegate-map remove active (3/3 hooks)");
    }
    n
}

/// Clears cached timer pointers before hot-swap deactivation.
pub(crate) fn deactivate() {
    unsafe { TIMER_INDEX.get_mut().clear_all() };
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_server_abi::timer_index::{
        SET_ALLOC_INLINE, SET_ALLOC_NUM_BITS, SET_ELEM_LINK_ID, SET_ELEM_STRIDE, SET_ELEM_TIMER_DATA,
        SET_ELEMENTS_DATA, SET_ELEMENTS_NUM, TD_EXPIRE, TD_INDEX_IN_STORAGE, TD_LINK_ID, TD_NEXT, TD_PREV, TD_SIZE,
        TD_STATUS, TIMER_STATUS_INACTIVE, TM_ACTIVE_COUNT, stock_heap_link_timer, unlink_active_node,
    };
    use ark_server_abi::ue::write;

    struct Mem(Vec<u64>);
    impl Mem {
        fn new(bytes: usize) -> Self {
            Self(vec![0; bytes.div_ceil(8)])
        }
        fn addr(&self) -> usize {
            self.0.as_ptr() as usize
        }
        fn put<T: Copy>(&mut self, off: usize, v: T) {
            unsafe { write(self.addr() + off, v) };
        }
    }

    struct SimWorld {
        mgr: Mem,
        nodes: Vec<Mem>,
        next_link_id: u32,
        live: Vec<usize>,
    }

    impl SimWorld {
        fn new(cap: usize) -> Self {
            let mut nodes: Vec<Mem> = (0..cap).map(|_| Mem::new(TD_SIZE)).collect();
            for (i, n) in nodes.iter_mut().enumerate() {
                n.put(TD_INDEX_IN_STORAGE, i as i32);
            }
            Self { mgr: Mem::new(0x120), nodes, next_link_id: 1, live: Vec::new() }
        }

        fn alloc_node(&mut self, slot: usize, expire: f64) -> usize {
            let id = self.next_link_id;
            self.next_link_id += 1;
            let n = &mut self.nodes[slot];
            n.put(TD_LINK_ID, id);
            n.put(TD_STATUS, TIMER_STATUS_ACTIVE);
            n.put(TD_EXPIRE, expire);
            n.put(TD_NEXT, 0usize);
            n.put(TD_PREV, 0usize);
            n.addr()
        }

        fn inc_count(&mut self, delta: i32) {
            let c = unsafe { mgr_active_count(self.mgr.addr()) };
            self.mgr.put(TM_ACTIVE_COUNT, c + delta);
        }

        fn order_slots(&self) -> Vec<(usize, u64)> {
            let mut out = Vec::new();
            let mut cur = unsafe { mgr_head(self.mgr.addr()) };
            let mut prev = 0usize;
            while cur != 0 {
                assert_eq!(unsafe { node_prev(cur) }, prev, "broken prev pointer");
                let slot = unsafe { node_storage_index(cur) } as usize;
                let exp_bits = unsafe { node_expire(cur) }.to_bits();
                out.push((slot, exp_bits));
                prev = cur;
                cur = unsafe { node_next(cur) };
            }
            out
        }
    }

    fn xorshift(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    #[test]
    fn indexed_hint_matches_stock_exact_order_and_ties_with_zero_walk_steps() {
        // Two parallel worlds run the exact same randomized + tie-heavy sequence of inserts (with
        // NULL, previous-node, earlier, equal, and later caller start_hints) and removals.
        // Every single step must produce the exact same slot sequence and 0 walk steps on indexed.
        let cap = 256usize;
        let mut stock = SimWorld::new(cap);
        let mut fast = SimWorld::new(cap);
        let mut index = TimerIndex::new();

        let mut free_slots: Vec<usize> = (0..cap).rev().collect();
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut stock_prev_inserted: usize = 0;
        let mut fast_prev_inserted: usize = 0;
        let mut total_stock_steps = 0usize;
        let mut total_fast_steps = 0usize;

        for step in 0..4_000 {
            let do_insert = stock.live.is_empty() || (!free_slots.is_empty() && (xorshift(&mut seed) % 100) < 58);
            if do_insert {
                let slot = free_slots.pop().unwrap();
                // Heavy ties (discrete 0..16 buckets) mixed with fine-grained timestamps and negative/0.0.
                let expire = match xorshift(&mut seed) % 4 {
                    0 => ((xorshift(&mut seed) % 8) as f64) * 0.25,
                    1 => -0.0,
                    2 => 0.0,
                    _ => ((xorshift(&mut seed) % 200) as f64) * 0.01 - 0.5,
                };
                // Pick caller start_hint: NULL, previous inserted (simulating LoopingHeap), or random live node.
                let (s_hint, f_hint) = match xorshift(&mut seed) % 4 {
                    0 => (0, 0),
                    1 => (stock_prev_inserted, fast_prev_inserted),
                    _ => {
                        if stock.live.is_empty() {
                            (0, 0)
                        } else {
                            let pick = (xorshift(&mut seed) as usize) % stock.live.len();
                            let h_slot = stock.live[pick];
                            (stock.nodes[h_slot].addr(), fast.nodes[h_slot].addr())
                        }
                    }
                };

                let s_node = stock.alloc_node(slot, expire);
                let f_node = fast.alloc_node(slot, expire);

                let s_steps = unsafe { stock_heap_link_timer(stock.mgr.addr(), s_node, s_hint) };
                stock.inc_count(1);
                total_stock_steps += s_steps;

                let chosen_hint = unsafe { index.choose_hint(fast.mgr.addr(), f_node, f_hint) };
                let f_steps = unsafe { stock_heap_link_timer(fast.mgr.addr(), f_node, chosen_hint) };
                fast.inc_count(1);
                unsafe { index.on_inserted(fast.mgr.addr(), f_node) };
                total_fast_steps += f_steps;

                assert_eq!(f_steps, 0, "step {step}: indexed hint walked {f_steps} steps");
                stock.live.push(slot);
                fast.live.push(slot);
                stock_prev_inserted = s_node;
                fast_prev_inserted = f_node;
            } else {
                // Remove head (simulating Tick firing) half the time, random node (ClearTimer) otherwise.
                let live_pos = if (xorshift(&mut seed) & 1) == 0 {
                    let head_slot = unsafe { node_storage_index(mgr_head(stock.mgr.addr())) } as usize;
                    stock.live.iter().position(|&s| s == head_slot).unwrap()
                } else {
                    (xorshift(&mut seed) as usize) % stock.live.len()
                };
                let slot = stock.live.swap_remove(live_pos);
                let _ = fast.live.swap_remove(live_pos);
                let s_node = stock.nodes[slot].addr();
                let f_node = fast.nodes[slot].addr();
                if stock_prev_inserted == s_node {
                    stock_prev_inserted = 0;
                    fast_prev_inserted = 0;
                }

                unsafe { unlink_active_node(stock.mgr.addr(), s_node) };
                stock.nodes[slot].put(TD_STATUS, TIMER_STATUS_INACTIVE);
                stock.inc_count(-1);

                unsafe { index.on_removing(fast.mgr.addr(), f_node) };
                unsafe { unlink_active_node(fast.mgr.addr(), f_node) };
                fast.nodes[slot].put(TD_STATUS, TIMER_STATUS_INACTIVE);
                fast.inc_count(-1);
                index.tracked_count = unsafe { mgr_active_count(fast.mgr.addr()) };

                free_slots.push(slot);
            }

            assert_eq!(fast.order_slots(), stock.order_slots(), "order diverged at step {step}");
        }

        // Sanity: stock actually did substantial linear walks while indexed did zero.
        assert!(total_stock_steps > 5_000, "expected stock to walk linearly, got {total_stock_steps}");
        assert_eq!(total_fast_steps, 0);
    }

    #[test]
    fn stale_hint_and_external_mutation_recover_cleanly_to_exact_stock_order() {
        let mut fast = SimWorld::new(16);
        let mut stock = SimWorld::new(16);
        let mut index = TimerIndex::new();

        for slot in 0..6 {
            let exp = (slot as f64) * 1.0;
            let sn = stock.alloc_node(slot, exp);
            let fn_ = fast.alloc_node(slot, exp);
            unsafe { stock_heap_link_timer(stock.mgr.addr(), sn, 0) };
            stock.inc_count(1);
            let h = unsafe { index.choose_hint(fast.mgr.addr(), fn_, 0) };
            unsafe { stock_heap_link_timer(fast.mgr.addr(), fn_, h) };
            fast.inc_count(1);
            unsafe { index.on_inserted(fast.mgr.addr(), fn_) };
        }

        // Simulate an external unlink without notifying `index` (e.g. while bit was toggled off or hot-swapped).
        let removed_s = stock.nodes[2].addr();
        let removed_f = fast.nodes[2].addr();
        unsafe { unlink_active_node(stock.mgr.addr(), removed_s) };
        stock.nodes[2].put(TD_STATUS, TIMER_STATUS_INACTIVE);
        stock.inc_count(-1);
        unsafe { unlink_active_node(fast.mgr.addr(), removed_f) };
        fast.nodes[2].put(TD_STATUS, TIMER_STATUS_INACTIVE);
        fast.inc_count(-1);

        // Next insert sees ActiveTimerCount mismatch -> rebuilds -> produces exact stock order.
        let sn = stock.alloc_node(6, 2.0);
        let fn_ = fast.alloc_node(6, 2.0);
        unsafe { stock_heap_link_timer(stock.mgr.addr(), sn, 0) };
        stock.inc_count(1);
        let h = unsafe { index.choose_hint(fast.mgr.addr(), fn_, 0) };
        let steps = unsafe { stock_heap_link_timer(fast.mgr.addr(), fn_, h) };
        fast.inc_count(1);
        unsafe { index.on_inserted(fast.mgr.addr(), fn_) };

        assert_eq!(steps, 0);
        assert_eq!(fast.order_slots(), stock.order_slots());

        // Also test NaN ExpireTime falls back safely to stock without panicking.
        let sn_nan = stock.alloc_node(7, f64::NAN);
        let fn_nan = fast.alloc_node(7, f64::NAN);
        unsafe { stock_heap_link_timer(stock.mgr.addr(), sn_nan, 0) };
        stock.inc_count(1);
        let h_nan = unsafe { index.choose_hint(fast.mgr.addr(), fn_nan, 0) };
        assert_eq!(h_nan, 0);
        unsafe { stock_heap_link_timer(fast.mgr.addr(), fn_nan, h_nan) };
        fast.inc_count(1);
        unsafe { index.on_inserted(fast.mgr.addr(), fn_nan) };
        assert_eq!(fast.order_slots(), stock.order_slots());
    }

    #[test]
    fn delegate_slot_tracking_validates_and_clears_on_take() {
        let mut index = TimerIndex::new();
        let mut elems = Mem::new(SET_ELEM_STRIDE * 8);
        let node = Mem::new(TD_SIZE);
        elems.put(3 * SET_ELEM_STRIDE + SET_ELEM_LINK_ID, 99u32);
        elems.put(3 * SET_ELEM_STRIDE + SET_ELEM_TIMER_DATA, node.addr());

        let mut set = Mem::new(0x50);
        set.put(SET_ELEMENTS_DATA, elems.addr());
        set.put(SET_ELEMENTS_NUM, 8i32);
        set.put(SET_ALLOC_NUM_BITS, 8i32);
        set.put(SET_ALLOC_INLINE, 1u32 << 3);

        index.record_delegate_slot(set.addr(), 12, node.addr(), 99, 3);
        let hit = index.take_delegate_slot(set.addr(), 12, node.addr(), 99);
        assert_eq!(hit, Some(3));
        assert!(unsafe { tset_slot_matches(set.addr(), 3, node.addr(), 99) });
        // Second take returns None (cleared on first take).
        assert_eq!(index.take_delegate_slot(set.addr(), 12, node.addr(), 99), None);
        // Wrong LinkID returns None.
        index.record_delegate_slot(set.addr(), 12, node.addr(), 99, 3);
        assert_eq!(index.take_delegate_slot(set.addr(), 12, node.addr(), 100), None);
    }
}

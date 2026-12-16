//! `FTimerManager` O(log N) sorted-list linking and O(1) `ActiveTimerDelegateMap` removal
//! (`BIT_TIMER_INDEX`, Stage 107.1).
//!
//! Hooks `HeapPushActive`, `RemoveActiveTimer`, `ActiveTimerDelegateMap::{Emplace,Compact}`, and
//! `~FTimerManager` (only attached when `BIT_TIMER_INDEX` is enabled at activation) to feed stock's
//! `HeapPushActive` loop an O(log K) `start_hint` with 100% identical list & tie order, and to
//! remove nodes from `ActiveTimerDelegateMap` by their tracked `TSet` index without repeating
//! `IsBound()` / `GetUObject()` / hash / bucket scans.
use crate::gt_cell::GtConstCell;
use crate::hook::Prologue;
use crate::hotswap::attach_hook;
use crate::{BIT_TIMER_INDEX, active, active_gt_fast};
use ark_server_abi::timer_index::{
    DELEGATE_MAP_COMPACT, DELEGATE_MAP_COMPACT_PROLOGUE, DELEGATE_MAP_EMPLACE, DELEGATE_MAP_EMPLACE_PROLOGUE,
    HEAP_PUSH_ACTIVE, HEAP_PUSH_ACTIVE_PROLOGUE, REMOVE_ACTIVE_TIMER, REMOVE_ACTIVE_TIMER_PROLOGUE,
    SET_IDX_NOT_IN_MAP, TIMER_MANAGER_DTOR, TIMER_MANAGER_DTOR_PROLOGUE, TM_DELEGATE_MAP, TimerSideIndex,
    call_deallocate_timer, call_delegate_map_remove, dec_active_count, direct_calls_ok, emplace_args_node,
    timer_expire, unlink_active_timer, verify_delegate_map_entry,
};
use game_toolkit::call::{OrigSlot, fn_addr};
use std::sync::atomic::{AtomicBool, Ordering};

type HeapPushFn = unsafe extern "C" fn(usize, usize, usize) -> usize;
type RemoveActiveFn = unsafe extern "C" fn(usize, usize, u8);
type EmplaceFn = unsafe extern "C" fn(usize, usize, usize) -> i32;
type CompactFn = unsafe extern "C" fn(usize);
type DtorFn = unsafe extern "C" fn(usize);

static HEAP_PUSH_ORIG: OrigSlot<HeapPushFn> = OrigSlot::new();
static REMOVE_ACTIVE_ORIG: OrigSlot<RemoveActiveFn> = OrigSlot::new();
static EMPLACE_ORIG: OrigSlot<EmplaceFn> = OrigSlot::new();
static COMPACT_ORIG: OrigSlot<CompactFn> = OrigSlot::new();
static DTOR_ORIG: OrigSlot<DtorFn> = OrigSlot::new();
static FAST_REMOVE_READY: AtomicBool = AtomicBool::new(false);

static STATE: GtConstCell<TimerSideIndex> = GtConstCell::new(TimerSideIndex::new());

extern "C" fn heap_push_active(mgr: usize, src: usize, start_hint: usize) -> usize {
    let Some(orig) = HEAP_PUSH_ORIG.load() else { return 0 };
    if !active_gt_fast(BIT_TIMER_INDEX) {
        unsafe { STATE.get_mut().mark_unsynced() };
        return unsafe { orig(mgr, src, start_hint) };
    }
    let expire = unsafe { timer_expire(src) };
    let chosen_hint = {
        let st = unsafe { STATE.get_mut() };
        let hint = unsafe { st.hint_for_insert(mgr, expire, start_hint) };
        st.begin_push();
        hint
    };
    let node = unsafe { orig(mgr, src, chosen_hint) };
    if node != 0 {
        unsafe { STATE.get_mut().on_insert(mgr, node) };
    }
    node
}

extern "C" fn remove_active_timer(mgr: usize, node: usize, no_delete: u8) {
    let Some(orig) = REMOVE_ACTIVE_ORIG.load() else { return };
    if !active_gt_fast(BIT_TIMER_INDEX) {
        unsafe { STATE.get_mut().mark_unsynced() };
        unsafe { orig(mgr, node, no_delete) };
        return;
    }
    let cached_idx = unsafe { STATE.get_mut().on_remove_prepare(mgr, node, no_delete != 0) };
    if no_delete == 0 && FAST_REMOVE_READY.load(Ordering::Relaxed) {
        if cached_idx == SET_IDX_NOT_IN_MAP {
            unsafe {
                unlink_active_timer(mgr, node);
                call_deallocate_timer(mgr, node);
                dec_active_count(mgr);
            }
            return;
        }
        if cached_idx >= 0 {
            let set = mgr.wrapping_add(TM_DELEGATE_MAP);
            if unsafe { verify_delegate_map_entry(set, cached_idx, node) } {
                unsafe {
                    unlink_active_timer(mgr, node);
                    call_delegate_map_remove(set, cached_idx);
                    call_deallocate_timer(mgr, node);
                    dec_active_count(mgr);
                }
                return;
            }
        }
    }
    unsafe { orig(mgr, node, no_delete) };
}

extern "C" fn delegate_map_emplace(set: usize, args: usize, already_in_set: usize) -> i32 {
    let Some(orig) = EMPLACE_ORIG.load() else { return -1 };
    let idx = unsafe { orig(set, args, already_in_set) };
    if active_gt_fast(BIT_TIMER_INDEX) && idx >= 0 && set >= TM_DELEGATE_MAP {
        let mgr = set - TM_DELEGATE_MAP;
        let node = unsafe { emplace_args_node(args) };
        if node != 0 {
            unsafe { STATE.get_mut().on_emplace(mgr, node, idx) };
        }
    }
    idx
}

extern "C" fn delegate_map_compact(set: usize) {
    let Some(orig) = COMPACT_ORIG.load() else { return };
    unsafe { orig(set) };
    if active_gt_fast(BIT_TIMER_INDEX) {
        unsafe { STATE.get_mut().on_compact(set) };
    }
}

extern "C" fn timer_manager_dtor(mgr: usize) {
    unsafe { STATE.get_mut().on_destroy_manager(mgr) };
    if let Some(orig) = DTOR_ORIG.load() {
        unsafe { orig(mgr) };
    }
}

/// Installs the `FTimerManager` hooks when `BIT_TIMER_INDEX` is enabled at activation.
/// A server booted without the bit leaves `FTimerManager` completely untouched.
pub(crate) fn install() -> u32 {
    if !active(BIT_TIMER_INDEX) {
        return 0;
    }
    unsafe { STATE.get_mut().reset() };
    let mut n = 0u32;
    let push_ok = unsafe {
        attach_hook(
            HEAP_PUSH_ACTIVE,
            &Prologue(HEAP_PUSH_ACTIVE_PROLOGUE),
            fn_addr(heap_push_active as HeapPushFn),
            HEAP_PUSH_ORIG.slot(),
        )
    }
    .is_ok();
    if push_ok {
        n += 1;
    }
    let remove_ok = unsafe {
        attach_hook(
            REMOVE_ACTIVE_TIMER,
            &Prologue(REMOVE_ACTIVE_TIMER_PROLOGUE),
            fn_addr(remove_active_timer as RemoveActiveFn),
            REMOVE_ACTIVE_ORIG.slot(),
        )
    }
    .is_ok();
    if remove_ok {
        n += 1;
    }
    let emplace_ok = unsafe {
        attach_hook(
            DELEGATE_MAP_EMPLACE,
            &Prologue(DELEGATE_MAP_EMPLACE_PROLOGUE),
            fn_addr(delegate_map_emplace as EmplaceFn),
            EMPLACE_ORIG.slot(),
        )
    }
    .is_ok();
    if emplace_ok {
        n += 1;
    }
    let compact_ok = unsafe {
        attach_hook(
            DELEGATE_MAP_COMPACT,
            &Prologue(DELEGATE_MAP_COMPACT_PROLOGUE),
            fn_addr(delegate_map_compact as CompactFn),
            COMPACT_ORIG.slot(),
        )
    }
    .is_ok();
    if compact_ok {
        n += 1;
    }
    let dtor_ok = unsafe {
        attach_hook(
            TIMER_MANAGER_DTOR,
            &Prologue(TIMER_MANAGER_DTOR_PROLOGUE),
            fn_addr(timer_manager_dtor as DtorFn),
            DTOR_ORIG.slot(),
        )
    }
    .is_ok();
    if dtor_ok {
        n += 1;
    }
    let fast_rm = push_ok && remove_ok && emplace_ok && compact_ok && direct_calls_ok();
    FAST_REMOVE_READY.store(fast_rm, Ordering::Release);
    eprintln!(
        "arkfix: FTimerManager side-index active ({n}/5 hooks, fast_remove={fast_rm})"
    );
    n
}

pub(crate) fn deactivate() {
    FAST_REMOVE_READY.store(false, Ordering::Release);
    unsafe { STATE.get_mut().reset() };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GT_FRAME_MASK;
    use ark_server_abi::timer_index::{
        TIMER_STATUS_ACTIVE, init_test_timer, set_timer_status, stock_link_timer, timer_head, timer_next,
        timer_pool_index,
    };
    use std::sync::Mutex;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    extern "C" fn mock_heap_push(mgr: usize, src_node: usize, start_hint: usize) -> usize {
        unsafe { stock_link_timer(mgr, src_node, start_hint) };
        src_node
    }

    extern "C" fn mock_remove_active(mgr: usize, node: usize, no_delete: u8) {
        unsafe { unlink_active_timer(mgr, node) };
        if no_delete == 0 {
            unsafe { set_timer_status(node, 0) };
        }
    }

    extern "C" fn mock_dtor(_mgr: usize) {}

    #[test]
    fn hook_wrappers_keep_stock_order_and_clean_up_on_dtor() {
        let _g = TEST_LOCK.lock().unwrap();
        let prev_mask = GT_FRAME_MASK.swap(u64::MAX, Ordering::Relaxed);
        HEAP_PUSH_ORIG.store(fn_addr(mock_heap_push as HeapPushFn));
        REMOVE_ACTIVE_ORIG.store(fn_addr(mock_remove_active as RemoveActiveFn));
        DTOR_ORIG.store(fn_addr(mock_dtor as DtorFn));
        FAST_REMOVE_READY.store(false, Ordering::Release);
        unsafe { STATE.get_mut().reset() };

        let mgr = [0u64; 0x24];
        let mut nodes: Vec<[u64; 12]> = (0..16).map(|_| [0u64; 12]).collect();
        let times = [5.0, 1.0, 3.0, 3.0, 3.0, 2.0, 10.0, 0.0, -0.0, 3.0];
        for (i, &t) in times.iter().enumerate() {
            let node_addr = nodes[i].as_mut_ptr() as usize;
            unsafe { init_test_timer(node_addr, t, TIMER_STATUS_ACTIVE, (i as u32) + 1, i as i32) };
            let hint = if i == 4 { nodes[3].as_ptr() as usize } else { 0 };
            let ret = heap_push_active(mgr.as_ptr() as usize, node_addr, hint);
            assert_eq!(ret, node_addr);
        }

        // Verify exact ascending order and tie-breaking (`lower_bound` pushes newer ties before older).
        let mut got = Vec::new();
        let mut cur = unsafe { timer_head(mgr.as_ptr() as usize) };
        while cur != 0 {
            got.push((unsafe { timer_pool_index(cur) }, unsafe { timer_expire(cur) }));
            cur = unsafe { timer_next(cur) };
        }
        assert_eq!(
            got,
            vec![
                (8, -0.0),
                (7, 0.0),
                (1, 1.0),
                (5, 2.0),
                (9, 3.0),
                (4, 3.0),
                (3, 3.0),
                (2, 3.0),
                (0, 5.0),
                (6, 10.0),
            ]
        );

        // Remove head, middle tie, and tail through the hook wrapper.
        remove_active_timer(mgr.as_ptr() as usize, nodes[8].as_ptr() as usize, 0);
        remove_active_timer(mgr.as_ptr() as usize, nodes[4].as_ptr() as usize, 0);
        remove_active_timer(mgr.as_ptr() as usize, nodes[6].as_ptr() as usize, 0);
        let mut after = Vec::new();
        let mut cur = unsafe { timer_head(mgr.as_ptr() as usize) };
        while cur != 0 {
            after.push(unsafe { timer_pool_index(cur) });
            cur = unsafe { timer_next(cur) };
        }
        assert_eq!(after, vec![7, 1, 5, 9, 3, 2, 0]);

        timer_manager_dtor(mgr.as_ptr() as usize);
        assert_eq!(unsafe { STATE.get().tracked_mgr() }, 0);
        assert_eq!(unsafe { STATE.get().bucket_count() }, 0);

        GT_FRAME_MASK.store(prev_mask, Ordering::Relaxed);
    }
}

//! Wave 10 CPU optimizations: inline PhysX task dispatch, headless render-fence skip, and exact O(1) latent-action probe.
use crate::{
    BIT_FAST_LATENT, BIT_NO_RENDER_SYNC, BIT_PHYSX_INLINE, BIT_WAVE18_OPT, BIT_WAVE21_OPT, BIT_WORLD_TICK_OPT,
    active_gt_fast,
};
use ark_server_abi::offsets::{
    GUOBJECT_CHUNKS, GUOBJECT_NUM, LATENT_ACTIONS_ALLOC_INLINE, LATENT_ACTIONS_ALLOC_NUM_BITS,
    LATENT_ACTIONS_ALLOC_SEC, LATENT_ACTIONS_HASH_SIZE, LATENT_ACTIONS_INLINE_HASH, LATENT_ACTIONS_NUM,
    LATENT_ACTIONS_NUM_FREE, LATENT_ACTIONS_SEC_HASH, LATENT_DEAD_OBJECTS_NUM, LATENT_PAIR_NEXT_ID,
    LATENT_PAIR_STRIDE, OBJ_INDEX, PX_DISPATCHER_RUN_PROFILED, PX_TASK_VSLOT_RELEASE, PX_TASK_VSLOT_RUN,
};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) static PX_SUBMIT_TASK_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static FRAME_END_SYNC_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PROCESS_LATENT_ORIG: AtomicUsize = AtomicUsize::new(0);

/// Runs PhysX tasks inline on the calling thread (`DefaultCpuDispatcher::submitTask` 0x3b36af0,
/// matching PhysX's own `mNumThreads == 0` path at 0x3b36b54..0x3b36ba4) instead of waking
/// worker threads via `SyncImpl::set` (`pthread_cond_broadcast` / `futex_wake`).
pub(crate) extern "C" fn px_submit_task_inline(dispatcher: usize, task: usize) {
    if active_gt_fast(BIT_PHYSX_INLINE) && dispatcher >= 0x10000 && task >= 0x10000 {
        unsafe {
            if *((dispatcher + PX_DISPATCHER_RUN_PROFILED) as *const u8) == 0 {
                let vt = *(task as *const *const usize);
                if !vt.is_null() {
                    let run: extern "C" fn(usize) = std::mem::transmute(*vt.byte_add(PX_TASK_VSLOT_RUN));
                    run(task);
                    let vt2 = *(task as *const *const usize);
                    let release: extern "C" fn(usize) = std::mem::transmute(*vt2.byte_add(PX_TASK_VSLOT_RELEASE));
                    release(task);
                    return;
                }
            }
        }
    }
    let original: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(PX_SUBMIT_TASK_ORIG.load(Ordering::Relaxed)) };
    original(dispatcher, task);
}

/// Skips `FFrameEndSync::Sync` (0x294d5f0) on the headless dedicated server so the game thread
/// stops enqueuing a `FRenderCommandFence` and waking `RenderThread 0` via `futex_wake` 120x/s.
pub(crate) extern "C" fn frame_end_sync(this: usize, allow_one_frame_lag: u8) {
    if active_gt_fast(BIT_NO_RENDER_SYNC) {
        return;
    }
    let original: extern "C" fn(usize, u8) = unsafe { std::mem::transmute(FRAME_END_SYNC_ORIG.load(Ordering::Relaxed)) };
    original(this, allow_one_frame_lag);
}

/// Pure exact lookup in `FLatentActionManager::Actions` (`TMap<FWeakObjectPtr, ...>`).
/// Returns `true` if `ProcessLatentActions` can safely skip calling the engine (0 dead objects
/// pending cleanup, non-null `in_object`, and `(obj_idx, serial)` is provably absent from `Actions`).
#[inline]
pub(crate) fn latent_can_skip_pure(
    dead_num: i32,
    hash_size: i32,
    obj_idx: i32,
    serial: i32,
    hash_bucket_fn: impl FnOnce(usize) -> i32,
    mut entry_fn: impl FnMut(i32) -> (i32, i32, i32),
) -> bool {
    if dead_num != 0 {
        return false;
    }
    if hash_size <= 0 || serial == 0 {
        return true;
    }
    if (hash_size as u32 & (hash_size as u32 - 1)) != 0 {
        return false;
    }
    let bucket = ((obj_idx ^ serial) as u32 & (hash_size as u32 - 1)) as usize;
    let mut idx = hash_bucket_fn(bucket);
    let mut steps = 0usize;
    while idx >= 0 && steps < 64 {
        let (k_idx, k_ser, next_id) = entry_fn(idx);
        if k_idx == obj_idx && k_ser == serial {
            return false;
        }
        idx = next_id;
        steps += 1;
    }
    idx < 0
}

#[inline]
unsafe fn read_uobject_serial(obj: usize) -> Option<(i32, i32)> {
    let idx = unsafe { *((obj + OBJ_INDEX) as *const i32) };
    let num = unsafe { *(GUOBJECT_NUM as *const i32) };
    if idx < 0 || idx >= num {
        return None;
    }
    let chunks = unsafe { *(GUOBJECT_CHUNKS as *const *const *const u8) };
    if chunks.is_null() {
        return None;
    }
    let chunk = unsafe { *chunks.add((idx as usize) >> 16) };
    if chunk.is_null() {
        return None;
    }
    let item = unsafe { chunk.add(((idx as usize) & 0xffff) * 16) };
    let serial = unsafe { *((item.add(8)) as *const i32) };
    Some((idx, serial))
}

/// Zero-`GUObjectArray` L1-local probe for sparse `FLatentActionManager::Actions`:
/// scans set bits of `AllocationFlags` (up to `max_bits` bits when `live = arr_num - num_free <= 32`)
/// comparing `data[slot].obj_idx` against `obj_idx` without touching the 24 MB `GUObjectArray`.
/// Returns `Some(true)` if provably absent (safe to skip), `Some(false)` if `obj_idx` matched
/// (caller must run exact serial check/original), or `None` if too large (use hash probe).
#[inline]
pub(crate) fn latent_sparse_scan_skip_pure(
    arr_num: i32,
    num_free: i32,
    num_bits: i32,
    max_bits: i32,
    max_live: i32,
    obj_idx: i32,
    mut word_fn: impl FnMut(usize) -> u32,
    mut slot_obj_idx: impl FnMut(usize) -> i32,
) -> Option<bool> {
    if arr_num <= 0 || num_bits <= 0 || arr_num <= num_free {
        return Some(true);
    }
    let live = arr_num - num_free;
    let limit = arr_num.min(num_bits);
    if live > max_live || limit > max_bits {
        return None;
    }
    let words = ((limit as usize) + 31) >> 5;
    for wi in 0..words {
        let base = wi << 5;
        let rem = (limit as usize) - base;
        let mask = if rem >= 32 { u32::MAX } else { (1u32 << rem) - 1 };
        let mut bits = word_fn(wi) & mask;
        while bits != 0 {
            let slot = base + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if slot_obj_idx(slot) == obj_idx {
                return Some(false);
            }
        }
    }
    Some(true)
}

#[cfg(test)]
#[inline]
pub(crate) fn latent_small_scan_skip_pure(
    arr_num: i32,
    num_free: i32,
    num_bits: i32,
    alloc_word0: u32,
    obj_idx: i32,
    slot_obj_idx: impl FnMut(usize) -> i32,
) -> Option<bool> {
    latent_sparse_scan_skip_pure(arr_num, num_free, num_bits, 32, 32, obj_idx, |_| alloc_word0, slot_obj_idx)
}

/// Fast-path for `FLatentActionManager::ProcessLatentActions` (0x26eaf40): skips `ProcessedThisFrame`
/// lookup, `FWeakObjectPtr::operator=`, and `IsValid` when `in_object` has no entry in `Actions`.
pub(crate) extern "C" fn fast_process_latent_actions(mgr: usize, in_object: usize, delta_time: f32) {
    if crate::active_gt_fast(BIT_FAST_LATENT) && mgr >= 0x10000 {
        if in_object == 0 {
            if active_gt_fast(BIT_WAVE21_OPT) {
                unsafe {
                    let dead_num = *((mgr + LATENT_DEAD_OBJECTS_NUM) as *const i32);
                    let arr_num = *((mgr + LATENT_ACTIONS_NUM) as *const i32);
                    let num_free = *((mgr + LATENT_ACTIONS_NUM_FREE) as *const i32);
                    if dead_num == 0 && arr_num <= num_free {
                        return;
                    }
                }
            }
        } else if in_object >= 0x10000 {
        unsafe {
            let dead_num = *((mgr + LATENT_DEAD_OBJECTS_NUM) as *const i32);
            if dead_num == 0 {
                let hash_size = *((mgr + LATENT_ACTIONS_HASH_SIZE) as *const i32);
                if hash_size <= 0 {
                    return;
                }
                let data = *(mgr as *const *const u8);
                if active_gt_fast(BIT_WORLD_TICK_OPT) {
                    let arr_num = *((mgr + LATENT_ACTIONS_NUM) as *const i32);
                    let num_free = *((mgr + LATENT_ACTIONS_NUM_FREE) as *const i32);
                    let num_bits = *((mgr + LATENT_ACTIONS_ALLOC_NUM_BITS) as *const i32);
                    let sec_bits = *((mgr + LATENT_ACTIONS_ALLOC_SEC) as *const *const u32);
                    let bits_ptr = if sec_bits.is_null() {
                        (mgr + LATENT_ACTIONS_ALLOC_INLINE) as *const u32
                    } else {
                        sec_bits
                    };
                    let wave21 = active_gt_fast(BIT_WAVE21_OPT);
                    let max_bits = if wave21 {
                        1024
                    } else if active_gt_fast(BIT_WAVE18_OPT) {
                        512
                    } else {
                        32
                    };
                    let max_live = if wave21 { 64 } else { 32 };
                    let obj_idx = *((in_object + OBJ_INDEX) as *const i32);
                    if let Some(can_skip) = latent_sparse_scan_skip_pure(
                        arr_num,
                        num_free,
                        num_bits,
                        max_bits,
                        max_live,
                        obj_idx,
                        |wi| *bits_ptr.add(wi),
                        |slot| {
                            if data.is_null() {
                                -1
                            } else {
                                *(data.add(slot * LATENT_PAIR_STRIDE) as *const i32)
                            }
                        },
                    ) {
                        if can_skip {
                            return;
                        }
                    }
                }
                if let Some((obj_idx, serial)) = read_uobject_serial(in_object) {
                    if serial == 0 {
                        return;
                    }
                    let sec = *((mgr + LATENT_ACTIONS_SEC_HASH) as *const *const i32);
                    let hash_arr = if sec.is_null() {
                        (mgr + LATENT_ACTIONS_INLINE_HASH) as *const i32
                    } else {
                        sec
                    };
                    let skip = latent_can_skip_pure(
                        dead_num,
                        hash_size,
                        obj_idx,
                        serial,
                        |b| *hash_arr.add(b),
                        |i| {
                            if data.is_null() {
                                return (-1, 0, -1);
                            }
                            let e = data.add((i as usize) * LATENT_PAIR_STRIDE);
                            (*(e as *const i32), *(e.add(4) as *const i32), *(e.add(LATENT_PAIR_NEXT_ID) as *const i32))
                        },
                    );
                    if skip {
                        return;
                    }
                }
            }
        }
        }
    }
    let original: extern "C" fn(usize, usize, f32) =
        unsafe { std::mem::transmute(PROCESS_LATENT_ORIG.load(Ordering::Relaxed)) };
    original(mgr, in_object, delta_time);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latent_skip_handles_empty_zero_serial_miss_hit_and_dead_objects() {
        // Dead objects pending -> must never skip.
        assert!(!latent_can_skip_pure(1, 16, 42, 7, |_| -1, |_| (-1, 0, -1)));
        // Empty hash or zero serial (object never weak-referenced) -> skip.
        assert!(latent_can_skip_pure(0, 0, 42, 7, |_| -1, |_| (-1, 0, -1)));
        assert!(latent_can_skip_pure(0, 16, 42, 0, |_| 0, |_| (42, 0, -1)));

        // Hash table with 2 chained entries in bucket ((100 ^ 55) & 15) = 99 & 15 = 3.
        let entries = [(100i32, 55i32, 1i32), (200, 77, -1)];
        let bucket_for = |b: usize| if b == ((100 ^ 55) & 15) as usize { 0 } else { -1 };
        let entry_at = |i: i32| entries[i as usize];

        // Exact hit on head and tail -> must NOT skip.
        assert!(!latent_can_skip_pure(0, 16, 100, 55, bucket_for, entry_at));
        // Same bucket, second entry in chain -> must NOT skip.
        let bucket_tail = |b: usize| if b == ((200 ^ 77) & 15) as usize { 0 } else { -1 };
        assert!(!latent_can_skip_pure(0, 16, 200, 77, bucket_tail, entry_at));
        // Collision in same bucket with different serial -> skip!
        assert!(latent_can_skip_pure(0, 16, 100, 56, |b| if b == ((100 ^ 56) & 15) as usize { 0 } else { -1 }, entry_at));
        // Empty bucket -> skip!
        assert!(latent_can_skip_pure(0, 16, 999, 123, bucket_for, entry_at));
    }

    #[test]
    fn latent_small_scan_avoids_guobject_lookup_when_empty_or_absent() {
        // Empty or all slots freed -> skip immediately.
        assert_eq!(latent_small_scan_skip_pure(0, 0, 0, 0, 42, |_| panic!("must not read")), Some(true));
        assert_eq!(latent_small_scan_skip_pure(4, 4, 4, 0, 42, |_| panic!("must not read")), Some(true));
        // 2 active entries at slots 0 and 2 (bitmask 0b0101): absent -> skip, present -> Some(false).
        let ids = [100, 999, 200, 999];
        assert_eq!(latent_small_scan_skip_pure(4, 2, 4, 0b0101, 999, |s| ids[s]), Some(true));
        assert_eq!(latent_small_scan_skip_pure(4, 2, 4, 0b0101, 200, |s| ids[s]), Some(false));
        // >32 slots -> falls back to hash probe on 32-bit limit.
        assert_eq!(latent_small_scan_skip_pure(40, 0, 40, u32::MAX, 42, |_| 0), None);
        // Multi-word sparse scan (e.g. arr_num=160, 158 freed, 2 live at slots 5 and 130).
        let words = [1u32 << 5, 0, 0, 0, 1u32 << 2];
        let slot_id = |s: usize| match s { 5 => 777, 130 => 888, _ => panic!("read freed slot {s}") };
        assert_eq!(latent_sparse_scan_skip_pure(160, 158, 160, 512, 32, 999, |w| words[w], slot_id), Some(true));
        assert_eq!(latent_sparse_scan_skip_pure(160, 158, 160, 512, 32, 888, |w| words[w], slot_id), Some(false));
    }
}

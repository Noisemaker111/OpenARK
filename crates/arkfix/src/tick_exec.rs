//! Direct game-thread execution hooks for FTickTaskManager StartFrame, RunTickGroup, and EndFrame.
use crate::gt_cell::{GtLazyCell, is_game_thread, register_game_thread};
use crate::stasis_timers::actor_is_stasised;
use crate::tick_diag::ServerTickDiag;
use crate::tick_lists::{
    DirectTick, DirectTickState, NEWLY_SPAWNED_DIRTY, PREREQS_DIRTY, TICKS_DIRTY, TickFunction,
    VT_SKELMESH_END_PHYSICS_TICK, collect_tset_ptrs, group_is_direct, level_list_sig, prefetch_t0,
    rebuild_depended_on, rebuild_persistent_ticks, tset_is_empty,
};
use crate::{
    BIT_ACTIVE_LEVELS_ONLY, BIT_ADAPTIVE_TICK, BIT_CACHED_PREREQS, BIT_DIRECT_CHAINS, BIT_DIRECT_TICK,
    BIT_FAST_RUNTICKGROUP, BIT_FAST_STARTFRAME, BIT_GT_FAST_PATH, BIT_HEADLESS_VISUAL_SKIP, BIT_INCREMENTAL_TICKS,
    BIT_PERSISTENT_TICKS, BIT_POSTPHYSICS_DIRECT, BIT_SKIP_SUBLEVEL_WS, BIT_WAVE20_OPT, BIT_WAVE21_OPT,
    BIT_WORLD_TICK_OPT, active_gt_fast, adaptive, census,
};
use ark_server_abi::offsets::{TICK_MANAGER, WORLD_LEVELS};
use ark_server_abi::ue::gframe_counter;
use ark_server_abi::world::persistent_world_settings;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

const QUEUE_TICK_FN_ADDR: usize = 0x2919f90;
const SEQUENCER_START_FRAME_ADDR: usize = 0x2971750;
const FILL_LEVEL_LIST_ADDR: usize = 0x2970f30;
const RELEASE_TICK_GROUP_ADDR: usize = 0x2970750;
const QUEUE_NEWLY_SPAWNED_ADDR: usize = 0x2970940;
const DESTROY_GRAPH_EVENT_ADDR: usize = 0x1af57a0;

pub(crate) static START_FRAME_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static QUEUE_ALL_TICKS_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static RUN_TICK_GROUP_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static END_FRAME_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static REMOVE_TICK_FN_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ADD_TICK_FN_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ADD_PREREQ_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static SET_TICK_ENABLE_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ACTOR_EXEC_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COMP_EXEC_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);

static REMOVED_COUNT: AtomicUsize = AtomicUsize::new(0);
static DIRECT_BUSY: AtomicBool = AtomicBool::new(false);
static DUE_BUSY: AtomicBool = AtomicBool::new(false);

static DIRECT_STATE: GtLazyCell<DirectTickState> = GtLazyCell::new();
static SERVER_DIAG: GtLazyCell<ServerTickDiag> = GtLazyCell::new();
static CENSUS: GtLazyCell<census::CensusState> = GtLazyCell::new();
static ADAPTIVE: GtLazyCell<adaptive::AdaptiveState> = GtLazyCell::new();
static DUE_SCRATCH: GtLazyCell<Vec<(*mut TickFunction, i32)>> = GtLazyCell::new();
/// Per-batch L1-contiguous 16-byte `FastMeta` arrays (buckets 0..8 = groups, 9 = fast_a, 10 = fast_b).
static BATCH_FAST_META: GtLazyCell<[Vec<adaptive::FastMeta>; 11]> = GtLazyCell::new();

#[inline(always)]
fn with_direct<R>(f: impl FnOnce(&mut DirectTickState) -> R) -> R {
    DIRECT_BUSY.store(true, Ordering::Relaxed);
    let st = unsafe { DIRECT_STATE.get_or_init(DirectTickState::new) };
    let r = f(st);
    DIRECT_BUSY.store(false, Ordering::Relaxed);
    r
}

#[inline(always)]
fn try_with_direct(f: impl FnOnce(&mut DirectTickState)) -> bool {
    if !is_game_thread() || DIRECT_BUSY.load(Ordering::Relaxed) {
        return false;
    }
    DIRECT_BUSY.store(true, Ordering::Relaxed);
    let st = unsafe { DIRECT_STATE.get_or_init(DirectTickState::new) };
    f(st);
    DIRECT_BUSY.store(false, Ordering::Relaxed);
    true
}

#[inline(always)]
fn with_adaptive<R>(f: impl FnOnce(&mut adaptive::AdaptiveState) -> R) -> R {
    let ad = unsafe { ADAPTIVE.get_or_init(adaptive::AdaptiveState::new) };
    f(ad)
}

#[inline]
pub(crate) unsafe fn release_graph_event(ev: usize) {
    if ev == 0 {
        return;
    }
    let rc = unsafe { &*((ev + 0x38) as *const AtomicI32) };
    if rc.fetch_sub(1, Ordering::AcqRel) == 1 {
        let destroy: extern "C" fn(usize) = unsafe { std::mem::transmute(DESTROY_GRAPH_EVENT_ADDR) };
        destroy(ev);
    }
}

/// Shared execution body for direct-dispatched and fast-path `FTickFunction`s.
#[inline]
unsafe fn exec_tick_fn(
    func: *mut TickFunction,
    delta: f32,
    tick_type: i32,
    stamp_frame: Option<(u64, Option<u8>)>,
    check_parent: bool,
    skip_idle_end_physx: bool,
) -> bool {
    if REMOVED_COUNT.load(Ordering::Relaxed) != 0
        && with_direct(|st| st.removed.contains(&(func as usize)))
    {
        return false;
    }
    unsafe {
        let tf = &mut *func;
        if (tf.flags_0a & 1) == 0 || (tf.flags_09 & 0x80) == 0 {
            return false;
        }
        if check_parent && !tf.enable_parent.is_null() && ((*tf.enable_parent).flags_0a & 1) == 0 {
            return false;
        }
        if skip_idle_end_physx && tf.vtable as usize == VT_SKELMESH_END_PHYSICS_TICK {
            // 0x284cec0 returns immediately unless bBlendPhysics (+0x9d6 bit 2) or Cloth (+0xa58 > 0).
            let tgt = *((func as usize + 0x40) as *const usize);
            if tgt == 0 || ((*((tgt + 0x9d6) as *const u8) & 2) == 0 && *((tgt + 0xa58) as *const i32) <= 0) {
                return false;
            }
        }
        if let Some((frame, group_opt)) = stamp_frame {
            tf.visited_frame = frame as i32;
            tf.queued_frame = frame as i32;
            if let Some(g) = group_opt {
                tf.actual_tick_group = g;
            }
        }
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
    true
}

/// Pre-filters a slice of `FTickFunction*` with ONE `ADAPTIVE` borrow so ticks that fast-skip
/// never pay `exec_tick_fn`, indirect `vtable[2]`, `arkhook` trampoline, or per-tick `__tls_get_addr`.
#[inline]
unsafe fn exec_batch_prefiltered(
    batch: &[*mut TickFunction],
    batch_id: Option<usize>,
    frame: u64,
    delta: f32,
    tick_type: i32,
    group_opt: Option<u8>,
    check_parent: bool,
    skip_vis: bool,
) -> bool {
    let n = batch.len();
    if n == 0 {
        return false;
    }
    if crate::active_gt_fast(BIT_ADAPTIVE_TICK) && !census::is_active() {
        let fuse_hint = crate::active_gt_fast(BIT_GT_FAST_PATH);
        let skip_disabled = crate::active_gt_fast(BIT_WAVE20_OPT);
        let use_inline_meta = crate::active_gt_fast(BIT_WAVE21_OPT) && batch_id.is_some();
        let reused = !DUE_BUSY.swap(true, Ordering::Relaxed);
        let mut local_due;
        let due: &mut Vec<(*mut TickFunction, i32)> = if reused {
            unsafe { DUE_SCRATCH.get_or_init(|| Vec::with_capacity(512)) }
        } else {
            local_due = Vec::with_capacity(n.min(512));
            &mut local_due
        };
        due.clear();
        let mut inline_meta_ptr: *mut adaptive::FastMeta = std::ptr::null_mut();
        if use_inline_meta {
            let bid = batch_id.unwrap();
            let metas = unsafe { BATCH_FAST_META.get_or_init(Default::default) };
            let mvec = &mut metas[bid];
            if mvec.len() != n {
                mvec.resize(n, adaptive::FastMeta::default());
            }
            inline_meta_ptr = mvec.as_mut_ptr();
            for i in 0..n {
                let tf = batch[i];
                if !mvec[i].try_fast_skip(tf as usize, delta) {
                    if skip_disabled {
                        let tfr = unsafe { &*tf };
                        if (tfr.flags_0a & 1) == 0 || (tfr.flags_09 & 0x80) == 0 {
                            continue;
                        }
                    }
                    due.push((tf, i as i32));
                }
            }
        } else {
            with_adaptive(|ad| {
                for i in 0..n {
                    let tf = batch[i];
                    if !skip_disabled && i + 8 < n {
                        unsafe { prefetch_t0(batch[i + 8] as *const u8) };
                    }
                    if let Some(hint) = ad.accum.try_fast_skip_or_hint(tf as usize, delta, frame) {
                        if skip_disabled {
                            let tfr = unsafe { &*tf };
                            if (tfr.flags_0a & 1) == 0 || (tfr.flags_09 & 0x80) == 0 {
                                continue;
                            }
                        }
                        due.push((tf, hint));
                    }
                }
            });
        }
        let mut ran_any = false;
        let dn = due.len();
        for i in 0..dn {
            if i + 4 < dn {
                unsafe { prefetch_t0(due[i + 4].0 as *const u8) };
            }
            let (tf, hint) = due[i];
            if use_inline_meta {
                with_adaptive(|ad| ad.set_inline_meta(unsafe { inline_meta_ptr.add(hint as usize) }));
            } else if fuse_hint {
                with_adaptive(|ad| ad.set_prefilter_hint(tf as usize, hint));
            }
            if unsafe { exec_tick_fn(tf, delta, tick_type, Some((frame, group_opt)), check_parent, skip_vis) } {
                ran_any = true;
            }
        }
        if use_inline_meta {
            with_adaptive(|ad| ad.set_inline_meta(std::ptr::null_mut()));
        } else if fuse_hint {
            with_adaptive(|ad| ad.set_prefilter_hint(0, -1));
        }
        if reused {
            DUE_BUSY.store(false, Ordering::Relaxed);
        }
        return ran_any;
    }
    let mut ran_any = false;
    for i in 0..n {
        if i + 8 < n {
            unsafe { prefetch_t0(batch[i + 8] as *const u8) };
        }
        if unsafe { exec_tick_fn(batch[i], delta, tick_type, Some((frame, group_opt)), check_parent, skip_vis) } {
            ran_any = true;
        }
    }
    ran_any
}

#[inline]
unsafe fn exec_fast_slice(
    batch: &[*mut TickFunction],
    batch_id: Option<usize>,
    frame: u64,
    delta: f32,
    tick_type: i32,
    skip_vis: bool,
) -> bool {
    unsafe { exec_batch_prefiltered(batch, batch_id, frame, delta, tick_type, None, false, skip_vis) }
}

#[inline]
fn partition_level(
    st: &mut DirectTickState,
    level: usize,
    frame: u64,
    delta: f32,
    tick_type: i32,
    fallback: &mut Vec<(*mut TickFunction, usize)>,
) {
    if unsafe { tset_is_empty(level + 0x08) } {
        return;
    }
    st.scan_scratch.clear();
    unsafe { collect_tset_ptrs(level + 0x08, &mut st.scan_scratch) };
    let post_direct = active_gt_fast(BIT_POSTPHYSICS_DIRECT);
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
            let can_direct = ((*tf).flags_09 & 0x10) == 0
                && (*tf).prereq_num <= 0
                && group_is_direct(tg, post_direct)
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

/// Replaces `FTickTaskManager::StartFrame`'s two `TSet<FTickFunction*>` deep copies with
/// persistent incremental dense tick lists across all streaming levels and skips dead sublevel
/// `AWorldSettings` ticks.
pub(crate) extern "C" fn start_frame(mgr: usize, world: usize, delta: f32, tick_type: i32) {
    register_game_thread();
    let mask = crate::refresh_gt_frame_mask();
    unsafe { SERVER_DIAG.get_or_init(ServerTickDiag::new).on_start() };
    let original: extern "C" fn(usize, usize, f32, i32) =
        unsafe { std::mem::transmute(START_FRAME_ORIG.load(Ordering::Relaxed)) };
    if (mask & BIT_FAST_STARTFRAME) == 0 {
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
        *((mgr + 0x48) as *mut u8) = 1;  // bTickNewlySpawned
        let seq = *((mgr + 0x08) as *const usize);
        seq_start(seq);
    }
    let frame = gframe_counter();
    let inc_mode = (mask & BIT_INCREMENTAL_TICKS) != 0;
    let mut cached_sig_ready: Option<usize> = None;
    if inc_mode && world != 0 {
        let w_levels_data = unsafe { *((world + WORLD_LEVELS) as *const usize) };
        let w_levels_num = unsafe { *((world + WORLD_LEVELS + 8) as *const i32) };
        let used_cached = with_direct(|st| {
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
                with_direct(|st| {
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
    let direct_on = (mask & BIT_DIRECT_TICK) != 0;
    let persistent_on = (mask & BIT_PERSISTENT_TICKS) != 0;
    let active_levels_only = direct_on && persistent_on && (mask & BIT_ACTIVE_LEVELS_ONLY) != 0;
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
    if direct_on && persistent_on {
        let queue_one: extern "C" fn(*mut TickFunction, usize) = unsafe { std::mem::transmute(QUEUE_TICK_FN_ADDR) };
        let mask_sig = (mask as usize)
            & ((BIT_POSTPHYSICS_DIRECT
                | BIT_SKIP_SUBLEVEL_WS
                | BIT_PERSISTENT_TICKS
                | BIT_INCREMENTAL_TICKS
                | BIT_ACTIVE_LEVELS_ONLY
                | BIT_DIRECT_CHAINS
                | BIT_HEADLESS_VISUAL_SKIP
                | BIT_WORLD_TICK_OPT) as usize);
        let raw_ll_sig = cached_sig_ready.unwrap_or_else(|| unsafe { level_list_sig(ll_data, ll_num) });
        let sig = raw_ll_sig ^ mask_sig.wrapping_mul(0x517cc1b727220a95);
        let use_cached_prereqs = (mask & BIT_CACHED_PREREQS) != 0;
        let post_direct = (mask & BIT_POSTPHYSICS_DIRECT) != 0;
        let skip_sub_ws = (mask & BIT_SKIP_SUBLEVEL_WS) != 0;
        let skip_vis = (mask & BIT_HEADLESS_VISUAL_SKIP) != 0;
        let (pws, ws_cls) = if skip_sub_ws { unsafe { persistent_world_settings(world) } } else { (0, 0) };
        let (fallback, fast_a, fast_b, end_physx) = with_direct(|st| {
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
                rebuild_depended_on(st, ll_data, ll_num, sig);
            }
            let heal_mask = if inc_mode { 1023 } else { 63 };
            let need_rebuild = !st.cached_valid
                || prereqs_need
                || TICKS_DIRTY.load(Ordering::Relaxed)
                || sig != st.cached_sig
                || (frame & heal_mask) == 0;
            if need_rebuild {
                rebuild_persistent_ticks(st, ll_data, ll_num, sig, pws, ws_cls);
            } else if inc_mode && (!st.pending_removes.is_empty() || !st.pending_adds.is_empty()) {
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
            exec_fast_slice(&fast_a, Some(9), frame, delta, tick_type, skip_vis);
            exec_fast_slice(&fast_b, Some(10), frame, delta, tick_type, skip_vis);
        }
        let ep_ran = end_physx
            .as_deref()
            .is_some_and(|ep_slice| unsafe { exec_fast_slice(ep_slice, None, frame, delta, tick_type, true) });
        with_direct(|st| {
            if st.cached_fallback.is_empty() {
                st.cached_fallback = fallback;
            }
            if st.cached_fast.is_empty() {
                st.cached_fast = fast_a;
            }
            if st.cached_fast_after.is_empty() {
                st.cached_fast_after = fast_b;
            }
            if let Some(ep_slice) = end_physx
                && st.cached_end_physx.is_empty()
            {
                st.cached_end_physx = ep_slice;
            }
            if ep_ran {
                st.end_physx_hot_until = frame.saturating_add(600);
            }
        });
        return;
    }
    if direct_on {
        let queue_one: extern "C" fn(*mut TickFunction, usize) = unsafe { std::mem::transmute(QUEUE_TICK_FN_ADDR) };
        let sig = unsafe { level_list_sig(ll_data, ll_num) };
        let use_cached = (mask & BIT_CACHED_PREREQS) != 0;
        let fallback = with_direct(|st| {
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
                rebuild_depended_on(st, ll_data, ll_num, sig);
            }
            let mut fb = std::mem::take(&mut st.fallback_scratch);
            fb.clear();
            for li in 0..(ll_num as usize) {
                let lvl = unsafe { *ll_data.add(li) };
                if lvl != 0 {
                    partition_level(st, lvl, frame, delta, tick_type, &mut fb);
                }
            }
            fb
        });
        for &(tf, ctx_ptr) in &fallback {
            queue_one(tf, ctx_ptr);
        }
        with_direct(|st| st.fallback_scratch = fallback);
    } else {
        with_direct(|st| {
            st.in_frame = true;
            st.cached_valid = false;
            st.removed.clear();
        });
        REMOVED_COUNT.store(0, Ordering::Relaxed);
        let orig_queue: extern "C" fn(usize) = unsafe { std::mem::transmute(QUEUE_ALL_TICKS_ORIG.load(Ordering::Relaxed)) };
        for li in 0..(ll_num as usize) {
            orig_queue(unsafe { *ll_data.add(li) });
        }
    }
    for li in 0..(ll_num as usize) {
        let lvl = unsafe { *ll_data.add(li) };
        if lvl == 0 {
            continue;
        }
        for set_off in [0x58usize, 0xa8usize] {
            if unsafe { tset_is_empty(lvl + set_off) } {
                continue;
            }
            let batch = with_direct(|st| {
                let mut v = std::mem::take(&mut st.fast_scratch);
                v.clear();
                unsafe { collect_tset_ptrs(lvl + set_off, &mut v) };
                v
            });
            unsafe { exec_fast_slice(&batch, None, frame, delta, tick_type, false) };
            with_direct(|st| st.fast_scratch = batch);
        }
    }
}

pub(crate) extern "C" fn queue_all_ticks(level: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(QUEUE_ALL_TICKS_ORIG.load(Ordering::Relaxed)) };
    if !active_gt_fast(BIT_DIRECT_TICK) {
        original(level);
        return;
    }
    let queue_one: extern "C" fn(*mut TickFunction, usize) = unsafe { std::mem::transmute(QUEUE_TICK_FN_ADDR) };
    let frame = gframe_counter();
    let context_ptr = level + 0x1e8;
    let delta = unsafe { *(context_ptr as *const f32) };
    let tick_type = unsafe { *((context_ptr + 4) as *const i32) };
    let use_cached = active_gt_fast(BIT_CACHED_PREREQS);

    let fallback = with_direct(|st| {
        if st.frame != frame {
            st.frame = frame;
            st.in_frame = true;
            st.removed.clear();
            REMOVED_COUNT.store(0, Ordering::Relaxed);
            for g in &mut st.groups {
                g.clear();
            }
            let ll_data = unsafe { *((TICK_MANAGER + 0x18) as *const *const usize) };
            let ll_num = unsafe { *((TICK_MANAGER + 0x20) as *const i32) };
            let sig = unsafe { level_list_sig(ll_data, ll_num) };
            if !use_cached || PREREQS_DIRTY.load(Ordering::Relaxed) || sig != st.depended_ll_sig {
                rebuild_depended_on(st, ll_data, ll_num, sig);
            }
        }
        let mut fb = std::mem::take(&mut st.fallback_scratch);
        fb.clear();
        partition_level(st, level, frame, delta, tick_type, &mut fb);
        fb
    });
    for &(tf, ctx_ptr) in &fallback {
        queue_one(tf, ctx_ptr);
    }
    with_direct(|st| st.fallback_scratch = fallback);
}

pub(crate) extern "C" fn run_tick_group(mgr: usize, group: i32, block: u8) {
    let t0 = census::rdtsc();
    run_tick_group_inner(mgr, group, block);
    unsafe { SERVER_DIAG.get_or_init(ServerTickDiag::new).on_group_tsc(group, census::rdtsc().wrapping_sub(t0)) };
}

fn run_tick_group_inner(mgr: usize, group: i32, block: u8) {
    let original: extern "C" fn(usize, i32, u8) = unsafe { std::mem::transmute(RUN_TICK_GROUP_ORIG.load(Ordering::Relaxed)) };
    if (0..9).contains(&group) {
        let g = group as usize;
        let cached_run = with_direct(|st| {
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
            unsafe { exec_batch_prefiltered(&batch, Some(g), frame, delta, tick_type, Some(group as u8), true, false) };
            with_direct(|st| {
                if st.cached_groups[g].is_empty() {
                    st.cached_groups[g] = batch;
                }
            });
            finish_run_tick_group(mgr, group, block, original);
            return;
        }
        let mut batch = with_direct(|st| std::mem::take(&mut st.groups[g]));
        let n = batch.len();
        if n > 0 {
            for i in 0..n {
                if i + 8 < n {
                    unsafe { prefetch_t0(batch[i + 8].func as *const u8) };
                }
                let item = &batch[i];
                unsafe { exec_tick_fn(item.func, item.delta, item.tick_type, None, true, false) };
            }
            batch.clear();
            with_direct(|st| {
                if st.groups[g].is_empty() {
                    st.groups[g] = batch;
                }
            });
        }
    }
    finish_run_tick_group(mgr, group, block, original);
}

#[inline]
fn finish_run_tick_group(mgr: usize, group: i32, block: u8, original: extern "C" fn(usize, i32, u8)) {
    if !active_gt_fast(BIT_FAST_RUNTICKGROUP) || unsafe { *((mgr + 0x78) as *const i32) } != 0 {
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

pub(crate) extern "C" fn end_frame(mgr: usize) {
    let world = if mgr != 0 { unsafe { *((mgr + 0x10) as *const usize) } } else { 0 };
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(END_FRAME_ORIG.load(Ordering::Relaxed)) };
    let fast_end = active_gt_fast(BIT_DIRECT_TICK) && active_gt_fast(BIT_PERSISTENT_TICKS) && active_gt_fast(BIT_ACTIVE_LEVELS_ONLY);
    let mut did_fast = false;
    with_direct(|st| {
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
                *((mgr + 0x48) as *mut u8) = 0;
                for &lvl in &st.active_context_levels {
                    *((lvl + 0x1f8) as *mut u8) = 0;
                }
                *((mgr + 0x10) as *mut usize) = 0;
                *((mgr + 0x20) as *mut i32) = 0;
            }
            did_fast = true;
        }
    });
    REMOVED_COUNT.store(0, Ordering::Relaxed);
    NEWLY_SPAWNED_DIRTY.store(false, Ordering::Relaxed);
    if !did_fast {
        original(mgr);
    }
    unsafe { SERVER_DIAG.get_or_init(ServerTickDiag::new).on_end() };
    unsafe { CENSUS.get_or_init(census::CensusState::new).on_frame_end(world) };
}

pub(crate) extern "C" fn remove_tick_function(level: usize, tf: usize) {
    let original: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(REMOVE_TICK_FN_ORIG.load(Ordering::Relaxed)) };
    let inc = active_gt_fast(BIT_INCREMENTAL_TICKS);
    let mut need_prereq = false;
    if !try_with_direct(|st| {
        if st.in_frame {
            st.removed.push(tf);
            REMOVED_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        // Only removing a tick function that OTHER ticks depend on invalidates `depended_on`.
        // Removing a leaf tick (even with `prereq_num > 0`, e.g. a stasising dino's MovementComponent)
        // is a pure O(1) swap-remove without rebuilding all 272 sublevels!
        if st.depended_on.contains(tf) {
            need_prereq = true;
        }
        if inc && st.cached_valid && !need_prereq {
            st.pending_removes.push(tf);
        } else {
            TICKS_DIRTY.store(true, Ordering::Relaxed);
        }
    }) {
        TICKS_DIRTY.store(true, Ordering::Relaxed);
    }
    if need_prereq {
        PREREQS_DIRTY.store(true, Ordering::Relaxed);
        TICKS_DIRTY.store(true, Ordering::Relaxed);
    }
    original(level, tf);
}

pub(crate) extern "C" fn add_tick_function(level: usize, tf: usize) {
    let original: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(ADD_TICK_FN_ORIG.load(Ordering::Relaxed)) };
    let inc = active_gt_fast(BIT_INCREMENTAL_TICKS);
    let (fast_before, fast_after_before) = if inc && level != 0 {
        unsafe { (*((level + 0x58 + 8) as *const i32), *((level + 0xa8 + 8) as *const i32)) }
    } else {
        (0, 0)
    };
    if level != 0 && active_gt_fast(BIT_ACTIVE_LEVELS_ONLY) {
        let _ = try_with_direct(|st| {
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
        });
    }
    original(level, tf);
    let fast_changed = inc
        && level != 0
        && unsafe { *((level + 0x58 + 8) as *const i32) != fast_before || *((level + 0xa8 + 8) as *const i32) != fast_after_before };
    if fast_changed {
        TICKS_DIRTY.store(true, Ordering::Relaxed);
    }
    if !try_with_direct(|st| {
        if st.in_frame {
            NEWLY_SPAWNED_DIRTY.store(true, Ordering::Relaxed);
        }
        if inc && st.cached_valid && !fast_changed && tf != 0 {
            let tf_ptr = tf as *mut TickFunction;
            let pnum = unsafe { (*tf_ptr).prereq_num };
            let pdata = unsafe { (*tf_ptr).prereq_data };
            let mut need_full = false;
            if pnum > 0 && !pdata.is_null() {
                for pi in 0..(pnum as usize) {
                    let target = unsafe { *(pdata.add(pi * 16 + 8) as *const usize) };
                    if target != 0 && !st.depended_on.contains(target) {
                        st.depended_on.insert(target);
                        if st.cached_loc.contains_key(&target) {
                            st.pending_removes.push(target);
                            st.pending_adds.push(target as *mut TickFunction);
                        } else if pnum > 16 {
                            need_full = true;
                        }
                    }
                }
            }
            if need_full {
                PREREQS_DIRTY.store(true, Ordering::Relaxed);
                TICKS_DIRTY.store(true, Ordering::Relaxed);
            } else {
                st.pending_adds.push(tf_ptr);
            }
        } else if !inc {
            let has_prereq = tf != 0 && unsafe { (*(tf as *const TickFunction)).prereq_num > 0 };
            if has_prereq {
                PREREQS_DIRTY.store(true, Ordering::Relaxed);
            }
            TICKS_DIRTY.store(true, Ordering::Relaxed);
        }
    }) {
        TICKS_DIRTY.store(true, Ordering::Relaxed);
        NEWLY_SPAWNED_DIRTY.store(true, Ordering::Relaxed);
    }
}

pub(crate) extern "C" fn add_prerequisite(this: usize, target_obj: usize, target_tf: usize) {
    let original: extern "C" fn(usize, usize, usize) = unsafe { std::mem::transmute(ADD_PREREQ_ORIG.load(Ordering::Relaxed)) };
    original(this, target_obj, target_tf);
    if active_gt_fast(BIT_WAVE21_OPT) && active_gt_fast(BIT_INCREMENTAL_TICKS) && target_tf != 0 {
        let mut handled = false;
        let _ = try_with_direct(|st| {
            if st.cached_valid {
                if !st.depended_on.contains(target_tf) {
                    st.depended_on.insert(target_tf);
                    if st.cached_loc.contains_key(&target_tf) {
                        st.pending_removes.push(target_tf);
                        st.pending_adds.push(target_tf as *mut TickFunction);
                    }
                }
                if this != 0 && st.cached_loc.contains_key(&this) {
                    st.pending_removes.push(this);
                    st.pending_adds.push(this as *mut TickFunction);
                }
                handled = true;
            }
        });
        if handled {
            return;
        }
    }
    PREREQS_DIRTY.store(true, Ordering::Relaxed);
    TICKS_DIRTY.store(true, Ordering::Relaxed);
}

pub(crate) extern "C" fn set_tick_function_enable(this: usize, enabled: u8) {
    let original: extern "C" fn(usize, u8) = unsafe { std::mem::transmute(SET_TICK_ENABLE_ORIG.load(Ordering::Relaxed)) };
    original(this, enabled);
    if !active_gt_fast(BIT_INCREMENTAL_TICKS) {
        TICKS_DIRTY.store(true, Ordering::Relaxed);
        return;
    }
    if this == 0 {
        return;
    }
    if enabled == 0 {
        // Wave 21: remove disabled tick functions in O(1) so they stop wasting per-frame prefilter slots.
        if active_gt_fast(BIT_WAVE21_OPT) {
            let _ = try_with_direct(|st| {
                if st.cached_valid && st.cached_loc.contains_key(&this) {
                    st.pending_removes.push(this);
                }
            });
        }
        return;
    }
    if !try_with_direct(|st| {
        if st.cached_valid && !st.cached_loc.contains_key(&this) {
            st.pending_adds.push(this as *mut TickFunction);
        }
    }) {
        TICKS_DIRTY.store(true, Ordering::Relaxed);
    }
}

pub(crate) extern "C" fn adaptive_actor_exec_tick(tf: usize, mut delta: f32, tick_type: i32, thread: i32, comp_ev: usize) {
    let original: extern "C" fn(usize, f32, i32, i32, usize) =
        unsafe { std::mem::transmute(ACTOR_EXEC_TICK_ORIG.load(Ordering::Relaxed)) };
    let adapt_on = crate::active_gt_fast(BIT_ADAPTIVE_TICK);
    let census_on = census::is_active();
    if thread != 2 || tf < 0x10000 || (!adapt_on && !census_on) {
        original(tf, delta, tick_type, thread, comp_ev);
        return;
    }
    let actor = unsafe { *((tf + 0x40) as *const usize) };
    if actor < 0x10000 || (unsafe { *((actor + 9) as *const u8) } & 0x41) != 0 || unsafe { actor_is_stasised(actor) } {
        return;
    }
    if adapt_on {
        match with_adaptive(|ad| unsafe { ad.eval_actor_tick(tf, actor, delta) }) {
            adaptive::TickAction::Skip => return,
            adaptive::TickAction::Run(eff_dt) => delta = eff_dt,
        }
    }
    if !census_on {
        original(tf, delta, tick_type, thread, comp_ev);
        return;
    }
    let grp = unsafe { *((tf + 8) as *const u8) };
    let prep = unsafe { CENSUS.get_or_init(census::CensusState::new).before_actor_tick(tf, actor, grp) };
    original(tf, delta, tick_type, thread, comp_ev);
    unsafe { CENSUS.get_or_init(census::CensusState::new).after_tick(prep) };
}

pub(crate) extern "C" fn adaptive_comp_exec_tick(comp: usize, tick_type: i32, tf: usize, comp_ev: usize, mut delta: f32) {
    let original: extern "C" fn(usize, i32, usize, usize, f32) =
        unsafe { std::mem::transmute(COMP_EXEC_TICK_ORIG.load(Ordering::Relaxed)) };
    let adapt_on = crate::active_gt_fast(BIT_ADAPTIVE_TICK);
    let census_on = census::is_active();
    if comp < 0x10000 || tf < 0x10000 || (!adapt_on && !census_on) || !is_game_thread() {
        original(comp, tick_type, tf, comp_ev, delta);
        return;
    }
    if adapt_on {
        match with_adaptive(|ad| unsafe { ad.eval_comp_tick(tf, comp, delta) }) {
            adaptive::TickAction::Skip => return,
            adaptive::TickAction::Run(eff_dt) => delta = eff_dt,
        }
    }
    if !census_on {
        original(comp, tick_type, tf, comp_ev, delta);
        return;
    }
    let grp = unsafe { *((tf + 8) as *const u8) };
    let prep = unsafe { CENSUS.get_or_init(census::CensusState::new).before_comp_tick(tf, comp, grp) };
    original(comp, tick_type, tf, comp_ev, delta);
    unsafe { CENSUS.get_or_init(census::CensusState::new).after_tick(prep) };
}

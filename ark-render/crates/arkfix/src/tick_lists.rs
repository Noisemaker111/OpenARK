//! Persistent incremental FTickFunction buckets and same-group prerequisite chain promotion.
use crate::{
    BIT_DIRECT_CHAINS, BIT_HEADLESS_VISUAL_SKIP, BIT_POSTPHYSICS_DIRECT, BIT_SKIP_SUBLEVEL_WS, BIT_WORLD_TICK_OPT,
    active_gt_fast,
};
use ark_server_abi::hash::FastPtrSet;
use ark_server_abi::offsets::{OBJ_CLASS, OBJ_NAME};
use ark_server_abi::reflect::fname_eq_ascii;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const VT_WORLD_SETTINGS_DURING_PHYSX: usize = 0x44d0e20;
pub(crate) const VT_ACTOR_TICK_FUNCTION: usize = 0x4407380;
pub(crate) const VT_SKELMESH_END_PHYSICS_TICK: usize = 0x449d840;

pub(crate) static PREREQS_DIRTY: AtomicBool = AtomicBool::new(true);
pub(crate) static TICKS_DIRTY: AtomicBool = AtomicBool::new(true);
pub(crate) static NEWLY_SPAWNED_DIRTY: AtomicBool = AtomicBool::new(true);

#[repr(C)]
pub(crate) struct TickFunction {
    pub(crate) vtable: *const usize,
    pub(crate) tick_group: u8,         // +0x08
    pub(crate) flags_09: u8,           // +0x09 (bit 4 = bRunOnAnyThread, bit 7 = bRegistered)
    pub(crate) flags_0a: u8,           // +0x0a (bit 0 = bTickEnabled)
    pub(crate) _pad0b: u8,             // +0x0b
    pub(crate) visited_frame: i32,     // +0x0c
    pub(crate) queued_frame: i32,      // +0x10
    pub(crate) actual_tick_group: u8,  // +0x14
    pub(crate) _pad15: [u8; 3],        // +0x15
    pub(crate) completion: usize,      // +0x18
    pub(crate) prereq_data: *const u8, // +0x20 (FTickPrerequisite = 16 bytes, TargetTickFunction at +8)
    pub(crate) prereq_num: i32,        // +0x28
    pub(crate) prereq_max: i32,        // +0x2c
    pub(crate) enable_parent: *const TickFunction, // +0x30
    pub(crate) tick_task_level: usize, // +0x38
}

pub(crate) struct DirectTick {
    pub(crate) func: *mut TickFunction,
    pub(crate) delta: f32,
    pub(crate) tick_type: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TickBucket {
    Group(u8),
    Fallback,
    Fast,
    FastAfter,
    EndPhysx,
}

pub(crate) struct DirectTickState {
    pub(crate) frame: u64,
    pub(crate) in_frame: bool,
    pub(crate) cur_delta: f32,
    pub(crate) cur_tick_type: i32,
    pub(crate) depended_on: FastPtrSet,
    pub(crate) depended_ll_sig: usize,
    pub(crate) removed: Vec<usize>,
    pub(crate) groups: [Vec<DirectTick>; 9],
    pub(crate) cached_sig: usize,
    pub(crate) cached_valid: bool,
    pub(crate) cached_groups: [Vec<*mut TickFunction>; 9],
    pub(crate) cached_fallback: Vec<(*mut TickFunction, usize)>,
    pub(crate) cached_fast: Vec<*mut TickFunction>,
    pub(crate) cached_fast_after: Vec<*mut TickFunction>,
    pub(crate) cached_loc: HashMap<usize, (TickBucket, u32)>,
    pub(crate) pending_adds: Vec<*mut TickFunction>,
    pub(crate) pending_removes: Vec<usize>,
    pub(crate) cached_world: usize,
    pub(crate) cached_world_levels_num: i32,
    pub(crate) cached_world_levels_data: usize,
    pub(crate) cached_ll_frame: u64,
    pub(crate) cached_ll: Vec<usize>,
    pub(crate) cached_lo: Vec<usize>,
    pub(crate) cached_ll_sig: usize,
    /// Subset of `FTickTaskLevel*` needing per-frame context writes (`+0x1e8..+0x1f8`).
    pub(crate) active_context_levels: Vec<usize>,
    pub(crate) visual_class_cache: HashMap<usize, bool>,
    /// Separated `FSkeletalMeshComponentEndPhysicsTickFunction` ticks (checked at 15 Hz when idle).
    pub(crate) cached_end_physx: Vec<*mut TickFunction>,
    pub(crate) end_physx_hot_until: u64,
    pub(crate) fast_scratch: Vec<*mut TickFunction>,
    pub(crate) scan_scratch: Vec<*mut TickFunction>,
    pub(crate) fallback_scratch: Vec<(*mut TickFunction, usize)>,
}

impl DirectTickState {
    pub(crate) fn new() -> Self {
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
            visual_class_cache: HashMap::with_capacity(256),
            cached_end_physx: Vec::with_capacity(256),
            end_physx_hot_until: 0,
            fast_scratch: Vec::with_capacity(2048),
            scan_scratch: Vec::with_capacity(4096),
            fallback_scratch: Vec::with_capacity(256),
        }
    }

    #[inline]
    pub(crate) fn note_active_context_level(&mut self, lvl: usize) {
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
        let cls = unsafe { *((target + OBJ_CLASS) as *const usize) };
        if cls < 0x10000 {
            return false;
        }
        if let Some(&v) = self.visual_class_cache.get(&cls) {
            return v;
        }
        let name_idx = unsafe { *((cls + OBJ_NAME) as *const i32) };
        let is_vis = fname_eq_ascii(name_idx, b"CameraActor")
            || fname_eq_ascii(name_idx, b"DynamicCaptureManager")
            || fname_eq_ascii(name_idx, b"AtmosphericFog");
        self.visual_class_cache.insert(cls, is_vis);
        is_vis
    }

    #[inline]
    pub(crate) fn swap_remove_cached(&mut self, tf_addr: usize) {
        let Some((bucket, idx_u32)) = self.cached_loc.remove(&tf_addr) else {
            return;
        };
        let idx = idx_u32 as usize;
        match bucket {
            TickBucket::Group(g) if (g as usize) < 9 => {
                let v = &mut self.cached_groups[g as usize];
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        self.cached_loc.insert(v[idx] as usize, (bucket, idx_u32));
                    }
                }
            }
            TickBucket::Fallback => {
                let v = &mut self.cached_fallback;
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        self.cached_loc.insert(v[idx].0 as usize, (TickBucket::Fallback, idx_u32));
                    }
                }
            }
            TickBucket::Fast => {
                let v = &mut self.cached_fast;
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        self.cached_loc.insert(v[idx] as usize, (TickBucket::Fast, idx_u32));
                    }
                }
            }
            TickBucket::FastAfter => {
                let v = &mut self.cached_fast_after;
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        self.cached_loc.insert(v[idx] as usize, (TickBucket::FastAfter, idx_u32));
                    }
                }
            }
            TickBucket::EndPhysx => {
                let v = &mut self.cached_end_physx;
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        self.cached_loc.insert(v[idx] as usize, (TickBucket::EndPhysx, idx_u32));
                    }
                }
            }
            _ => {}
        }
    }

    #[inline]
    pub(crate) fn insert_cached_normal(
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
            let can_direct = ((*tf).flags_09 & 0x10) == 0
                && (*tf).prereq_num <= 0
                && group_is_direct(tg, post_direct)
                && !self.depended_on.contains(addr);
            if can_direct {
                let v = &mut self.cached_groups[tg as usize];
                let idx = v.len() as u32;
                v.push(tf);
                self.cached_loc.insert(addr, (TickBucket::Group(tg), idx));
            } else if lvl != 0 {
                let idx = self.cached_fallback.len() as u32;
                self.cached_fallback.push((tf, lvl + 0x1e8));
                self.cached_loc.insert(addr, (TickBucket::Fallback, idx));
                self.note_active_context_level(lvl);
            }
        }
    }
}

#[inline]
pub(crate) fn group_is_direct(tg: u8, post_direct: bool) -> bool {
    matches!(tg, 0 | 2 | 4 | 5) || (post_direct && matches!(tg, 6 | 7 | 8))
}

#[inline]
pub(crate) unsafe fn prefetch_t0(p: *const u8) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::x86_64::_mm_prefetch(p as *const i8, core::arch::x86_64::_MM_HINT_T0);
    }
}

#[inline]
pub(crate) unsafe fn tset_is_empty(tset_addr: usize) -> bool {
    let data = unsafe { *(tset_addr as *const *const usize) };
    let arr_num = unsafe { *((tset_addr + 8) as *const i32) };
    let num_bits = unsafe { *((tset_addr + 0x28) as *const i32) };
    data.is_null() || arr_num <= 0 || num_bits <= 0
}

#[inline]
pub(crate) unsafe fn collect_tset_ptrs(tset_addr: usize, out: &mut Vec<*mut TickFunction>) {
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
                // TSetElement<FTickFunction*> is 16 bytes, pointer at +0.
                let ptr = unsafe { *data.add(idx * 2) } as *mut TickFunction;
                if !ptr.is_null() {
                    out.push(ptr);
                }
            }
        }
    }
}

#[inline]
pub(crate) unsafe fn level_list_sig(ll_data: *const usize, ll_num: i32) -> usize {
    let mut sig = (ll_num as usize).wrapping_mul(0x9e3779b97f4a7c15);
    if !ll_data.is_null() && ll_num > 0 {
        for li in 0..(ll_num as usize) {
            sig ^= unsafe { *ll_data.add(li) }.rotate_left((li & 63) as u32);
        }
    }
    sig
}

pub(crate) fn rebuild_depended_on(st: &mut DirectTickState, ll_data: *const usize, ll_num: i32, sig: usize) {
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
unsafe fn is_dead_sublevel_world_settings(tf: *mut TickFunction, pws: usize, ws_cls: usize) -> bool {
    if pws == 0 || ws_cls == 0 {
        return false;
    }
    let vt = unsafe { (*tf).vtable as usize };
    if vt != VT_WORLD_SETTINGS_DURING_PHYSX && vt != VT_ACTOR_TICK_FUNCTION {
        return false;
    }
    let target = unsafe { *((tf as usize + 0x40) as *const usize) };
    target != 0 && target != pws && unsafe { *((target + OBJ_CLASS) as *const usize) } == ws_cls
}

pub(crate) fn rebuild_persistent_ticks(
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
    if !ll_data.is_null() && ll_num > 0 {
        st.note_active_context_level(unsafe { *ll_data });
    }

    let post_direct = active_gt_fast(BIT_POSTPHYSICS_DIRECT);
    let skip_sub_ws = active_gt_fast(BIT_SKIP_SUBLEVEL_WS);
    let skip_vis = active_gt_fast(BIT_HEADLESS_VISUAL_SKIP);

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
        for (set_off, bucket) in [(0x58usize, TickBucket::Fast), (0xa8usize, TickBucket::FastAfter)] {
            if unsafe { tset_is_empty(lvl + set_off) } {
                continue;
            }
            st.scan_scratch.clear();
            unsafe { collect_tset_ptrs(lvl + set_off, &mut st.scan_scratch) };
            for i in 0..st.scan_scratch.len() {
                let tf = st.scan_scratch[i];
                if skip_vis && unsafe { (*tf).vtable as usize } == VT_SKELMESH_END_PHYSICS_TICK {
                    let idx = st.cached_end_physx.len() as u32;
                    st.cached_end_physx.push(tf);
                    st.cached_loc.insert(tf as usize, (TickBucket::EndPhysx, idx));
                } else {
                    let target_vec = match bucket {
                        TickBucket::Fast => &mut st.cached_fast,
                        _ => &mut st.cached_fast_after,
                    };
                    let idx = target_vec.len() as u32;
                    target_vec.push(tf);
                    st.cached_loc.insert(tf as usize, (bucket, idx));
                }
            }
        }
    }

    if active_gt_fast(BIT_DIRECT_CHAINS) && !st.cached_fallback.is_empty() {
        promote_direct_chains(st, post_direct, active_gt_fast(BIT_WORLD_TICK_OPT));
    }

    st.cached_sig = sig;
    st.cached_valid = true;
    TICKS_DIRTY.store(false, Ordering::Relaxed);
}

/// Promotes game-thread-only ticks in `cached_fallback` whose entire prerequisite closure stays
/// inside direct-dispatched tick groups into `cached_groups[tg]` in topological order.
/// When `allow_earlier_groups` is true, prerequisites in strictly earlier direct tick groups
/// (`groups_of[ti] < groups_of[i]`) are also promoted because earlier tick groups always complete
/// on the game thread before later tick groups start.
pub(crate) fn promote_direct_chains(st: &mut DirectTickState, post_direct: bool, allow_earlier_groups: bool) {
    let fb = std::mem::take(&mut st.cached_fallback);
    let mut fb_idx: HashMap<usize, usize> = HashMap::with_capacity(fb.len() * 2);
    for (i, &(tf, _)) in fb.iter().enumerate() {
        fb_idx.insert(tf as usize, i);
    }
    let mut eligible = vec![false; fb.len()];
    let mut groups_of = vec![0u8; fb.len()];
    for (i, &(tf, _)) in fb.iter().enumerate() {
        unsafe {
            let tg = (*tf).tick_group;
            groups_of[i] = tg;
            eligible[i] = ((*tf).flags_09 & 0x10) == 0 && group_is_direct(tg, post_direct);
        }
    }
    // Fixed-point disqualification: any ineligible or reverse-group prerequisite/dependant keeps
    // the entire connected component in `cached_fallback` so no fallback task waits on a direct tick.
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
                    let group_ok = if allow_earlier_groups {
                        groups_of[ti] <= groups_of[i]
                    } else {
                        groups_of[ti] == groups_of[i]
                    };
                    if !group_ok || !eligible[i] || !eligible[ti] {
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
                    let ok = st.cached_loc.get(&target).is_some_and(|&(b, _)| match b {
                        TickBucket::Group(g_t) => {
                            if allow_earlier_groups { g_t <= groups_of[i] } else { g_t == groups_of[i] }
                        }
                        _ => false,
                    }) || unsafe { ((*(target as *const TickFunction)).flags_0a & 1) == 0 };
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
                if let Some(&ti) = fb_idx.get(&target)
                    && eligible[ti]
                    && groups_of[ti] == groups_of[i]
                {
                    adj[ti].push(i);
                    indeg[i] += 1;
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
        st.cached_loc.insert(tf as usize, (TickBucket::Group(tg), idx));
        for &w in &adj[u] {
            indeg[w] -= 1;
            if indeg[w] == 0 {
                queue.push(w);
            }
        }
    }
    let p_lvl = st.active_context_levels.first().copied().unwrap_or(0);
    st.active_context_levels.clear();
    if p_lvl != 0 {
        st.active_context_levels.push(p_lvl);
    }
    for (i, &(tf, ctx_ptr)) in fb.iter().enumerate() {
        if !promoted[i] {
            let idx = st.cached_fallback.len() as u32;
            st.cached_fallback.push((tf, ctx_ptr));
            st.cached_loc.insert(tf as usize, (TickBucket::Fallback, idx));
            if ctx_ptr >= 0x1e8 {
                st.note_active_context_level(ctx_ptr - 0x1e8);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_tf(group: u8, any_thread: bool) -> Box<TickFunction> {
        Box::new(TickFunction {
            vtable: std::ptr::null(),
            tick_group: group,
            flags_09: 0x80 | if any_thread { 0x10 } else { 0 },
            flags_0a: 1,
            _pad0b: 0,
            visited_frame: 0,
            queued_frame: 0,
            actual_tick_group: group,
            _pad15: [0; 3],
            completion: 0,
            prereq_data: std::ptr::null(),
            prereq_num: 0,
            prereq_max: 0,
            enable_parent: std::ptr::null(),
            tick_task_level: 0,
        })
    }

    fn prereq_buf(targets: &[*mut TickFunction]) -> Vec<u8> {
        let mut buf = vec![0u8; targets.len() * 16];
        for (i, &t) in targets.iter().enumerate() {
            buf[i * 16 + 8..i * 16 + 16].copy_from_slice(&(t as usize).to_ne_bytes());
        }
        buf
    }

    #[test]
    fn promotes_same_group_chain_in_topological_order() {
        let mut a = fake_tf(0, false);
        let mut b = fake_tf(0, false);
        let mut c = fake_tf(0, false);
        let pa = &mut *a as *mut TickFunction;
        let pb = &mut *b as *mut TickFunction;
        let pc = &mut *c as *mut TickFunction;

        // c depends on b, b depends on a.
        let b_pre = prereq_buf(&[pa]);
        let c_pre = prereq_buf(&[pb]);
        b.prereq_data = b_pre.as_ptr();
        b.prereq_num = 1;
        c.prereq_data = c_pre.as_ptr();
        c.prereq_num = 1;

        let mut st = DirectTickState::new();
        // Insert in reverse order to prove topological sorting orders them a -> b -> c.
        st.cached_fallback.push((pc, 0x2000));
        st.cached_fallback.push((pb, 0x2000));
        st.cached_fallback.push((pa, 0x2000));
        promote_direct_chains(&mut st, false, false);

        assert!(st.cached_fallback.is_empty());
        assert_eq!(st.cached_groups[0], vec![pa, pb, pc]);
    }

    #[test]
    fn promotes_monotonic_cross_group_chain_and_rejects_reverse_or_cycles() {
        // Forward cross-group: x (group 0) -> y (group 2) -> z (group 4) promotes when allowed!
        let mut x = fake_tf(0, false);
        let mut y = fake_tf(2, false);
        let mut z = fake_tf(4, false);
        let px = &mut *x as *mut TickFunction;
        let py = &mut *y as *mut TickFunction;
        let pz = &mut *z as *mut TickFunction;
        let y_pre = prereq_buf(&[px]);
        let z_pre = prereq_buf(&[py]);
        y.prereq_data = y_pre.as_ptr();
        y.prereq_num = 1;
        z.prereq_data = z_pre.as_ptr();
        z.prereq_num = 1;

        // Reverse cross-group: r0 (group 0) depends on r2 (group 2) -> must STAY in fallback.
        let mut r0 = fake_tf(0, false);
        let mut r2 = fake_tf(2, false);
        let pr0 = &mut *r0 as *mut TickFunction;
        let pr2 = &mut *r2 as *mut TickFunction;
        let r0_pre = prereq_buf(&[pr2]);
        r0.prereq_data = r0_pre.as_ptr();
        r0.prereq_num = 1;

        // Cycle: p <-> q (group 0) must stay in fallback.
        let mut p = fake_tf(0, false);
        let mut q = fake_tf(0, false);
        let pp = &mut *p as *mut TickFunction;
        let pq = &mut *q as *mut TickFunction;
        let p_pre = prereq_buf(&[pq]);
        let q_pre = prereq_buf(&[pp]);
        p.prereq_data = p_pre.as_ptr();
        p.prereq_num = 1;
        q.prereq_data = q_pre.as_ptr();
        q.prereq_num = 1;

        let mut st = DirectTickState::new();
        for tf in [px, py, pz, pr0, pr2, pp, pq] {
            st.cached_fallback.push((tf, 0x2000));
        }
        promote_direct_chains(&mut st, false, true);

        assert_eq!(st.cached_groups[0], vec![px]);
        assert_eq!(st.cached_groups[2], vec![py]);
        assert_eq!(st.cached_groups[4], vec![pz]);
        assert_eq!(st.cached_fallback.len(), 4);

        // When allow_earlier_groups is false, x -> y -> z stays in fallback.
        let mut st2 = DirectTickState::new();
        for tf in [px, py, pz] {
            st2.cached_fallback.push((tf, 0x2000));
        }
        promote_direct_chains(&mut st2, false, false);
        assert!(st2.cached_groups[0].is_empty());
        assert_eq!(st2.cached_fallback.len(), 3);
    }
}

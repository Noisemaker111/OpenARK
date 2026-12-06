//! Client `FTickTaskManager` engine rewrite, ported from the server's Waves 5–9 (`crates/arkfix`).
//!
//! Profiling `ShooterGame.exe` shows UE4.5's tick scheduler burning ~15–20% of the entire game
//! thread (`FTickTaskManager::StartFrame` 23.9%, `FEventWin::Wait` 5.6%, `FLockFreeVoidPointerListBase`
//! 2.2%, `QueueTickFunction`/`CreateTask`/`ExecuteTask`/`QueueTask`/`FGraphEvent::Release` 4.4%):
//! every frame it rebuilds `LevelList` across 272 streaming sublevels, deep-copies `TSet`s,
//! allocates `TGraphTask`s and `FGraphEvent`s for single-threaded game-thread ticks, and scans
//! 272 × 9 sublevels for newly-spawned ticks.
//!
//! We hook `FTickTaskManager`'s vtable (`StartFrame`, `RunTickGroup`, `EndFrame`) and detour the
//! 5 mutation points (`AddTickFunction`, `RemoveTickFunction`, `SetTickFunctionEnable`,
//! `AddPrerequisite`, `RemovePrerequisite`) to maintain persistent O(1) dense tick lists,
//! promote same-group game-thread prerequisite chains topologically once per rebuild, direct-
//! dispatch all game-thread ticks without TaskGraph/Event overhead, update only active levels'
//! tick contexts, skip empty `QueueNewlySpawned` scans, and skip dead sublevel `AWorldSettings`.
//!
//! Disable with `-noarktick` or `-noarkcpufix`.
use core::ffi::c_void;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::cpufix::{SYM_GFRAME_COUNTER, install_detour};

pub const SYM_TICK_MGR_VT: &str = "??_7FTickTaskManager@@6B@";
pub const SYM_FILL_LEVEL_LIST: &str = "?FillLevelList@FTickTaskManager@@AEAAXXZ";
pub const SYM_SEQ_START_FRAME: &str = "?StartFrame@FTickTaskSequencer@@QEAAXXZ";
pub const SYM_SEQ_RELEASE_TG: &str = "?ReleaseTickGroup@FTickTaskSequencer@@QEAAXW4ETickingGroup@@_N@Z";
pub const SYM_QUEUE_TICK_FN: &str = "?QueueTickFunction@FTickFunction@@AEAAXAEBUFTickContext@@@Z";
pub const SYM_QUEUE_NEWLY: &str = "?QueueNewlySpawned@FTickTaskLevel@@QEAAHW4ETickingGroup@@@Z";
pub const SYM_GRAPH_EVENT_REL: &str = "?Release@FGraphEvent@@QEAAIXZ";
pub const SYM_ADD_TICK_FN: &str = "?AddTickFunction@FTickTaskLevel@@QEAAXPEAUFTickFunction@@@Z";
pub const SYM_REMOVE_TICK_FN: &str = "?RemoveTickFunction@FTickTaskLevel@@QEAAXPEAUFTickFunction@@@Z";
pub const SYM_SET_TICK_ENABLE: &str = "?SetTickFunctionEnable@FTickFunction@@QEAAX_N@Z";
pub const SYM_ADD_PREREQ: &str = "?AddPrerequisite@FTickFunction@@QEAAXPEAVUObject@@AEAU1@@Z";
pub const SYM_REMOVE_PREREQ: &str = "?RemovePrerequisite@FTickFunction@@QEAAXPEAVUObject@@AEAU1@@Z";
pub const SYM_ACTOR_TICK_VT: &str = "??_7FActorTickFunction@@6B@";
pub const SYM_COMP_TICK_VT: &str = "??_7FActorComponentTickFunction@@6B@";
pub const SYM_SKEL_MESH_CLASS: &str = "?StaticClass@USkeletalMeshComponent@@SAPEAVUClass@@XZ";
pub const SYM_IS_A: &str = "?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z";

// Exact RIP-independent Win64 prologues verified from ShooterGame.exe via `pdbscan disasm`:
pub const PROLOGUE_ADD_TICK_FN: &[u8] = &[
    0x48, 0x89, 0x54, 0x24, 0x10, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x42, 0x0c, 0x48, 0x8b, 0xd9,
];
pub const PROLOGUE_REMOVE_TICK_FN: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x42, 0x0c, 0x48, 0x8b, 0xfa,
];
pub const PROLOGUE_SET_TICK_ENABLE: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0xd9, 0x8b, 0x49, 0x0c,
];
pub const PROLOGUE_ADD_PREREQ: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x30, 0x41, 0x8b, 0x40, 0x0c,
];
pub const PROLOGUE_REMOVE_PREREQ: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x30, 0x49, 0x8b, 0xd8, 0x48, 0x8b, 0xf9,
];

// FTickFunction flags at +0x0C (verified from ShooterGame.pdb + disassembly):
const FLAG_RUN_ON_ANY_THREAD: u32 = 1 << 4;
const FLAG_REGISTERED: u32 = 1 << 7;
const FLAG_TICK_ENABLED: u32 = 1 << 8;

/// Exact Windows x64 `FTickFunction` layout (72 bytes, verified from `ShooterGame.pdb`).
#[repr(C)]
struct TickFunction {
    vtable: *const usize,         // +0x00 (slot 1 = ExecuteTick)
    tick_group: u8,               // +0x08
    _pad0: [u8; 3],               // +0x09..+0x0c
    flags: u32,                   // +0x0c
    visited_frame: i32,           // +0x10
    queued_frame: i32,            // +0x14
    actual_tick_group: u8,        // +0x18
    _pad1: [u8; 7],               // +0x19..+0x20
    completion: usize,            // +0x20 TRefCountPtr<FGraphEvent>
    prereq_data: *const u8,       // +0x28 TArray<FTickPrerequisite>::Data (16B/elem, ptr at +8)
    prereq_num: i32,              // +0x30
    prereq_max: i32,              // +0x34
    enable_parent: *mut TickFunction, // +0x38
    tick_task_level: usize,       // +0x40
}

static GFRAME_COUNTER_ADDR: AtomicUsize = AtomicUsize::new(0);
static FILL_LEVEL_LIST_ADDR: AtomicUsize = AtomicUsize::new(0);
static SEQ_START_FRAME_ADDR: AtomicUsize = AtomicUsize::new(0);
static SEQ_RELEASE_TG_ADDR: AtomicUsize = AtomicUsize::new(0);
static QUEUE_TICK_FN_ADDR: AtomicUsize = AtomicUsize::new(0);
static QUEUE_NEWLY_ADDR: AtomicUsize = AtomicUsize::new(0);
static GRAPH_EVENT_REL_ADDR: AtomicUsize = AtomicUsize::new(0);
static VT_ACTOR_TICK_ADDR: AtomicUsize = AtomicUsize::new(0);
static VT_COMP_TICK_ADDR: AtomicUsize = AtomicUsize::new(0);
static SKEL_MESH_CLASS_FN: AtomicUsize = AtomicUsize::new(0);
static SKEL_MESH_CLASS_PTR: AtomicUsize = AtomicUsize::new(0);
static IS_A_FN: AtomicUsize = AtomicUsize::new(0);

static START_FRAME_ORIG: AtomicUsize = AtomicUsize::new(0);
static RUN_TICK_GROUP_ORIG: AtomicUsize = AtomicUsize::new(0);
static END_FRAME_ORIG: AtomicUsize = AtomicUsize::new(0);
static ADD_TICK_FN_ORIG: AtomicUsize = AtomicUsize::new(0);
static REMOVE_TICK_FN_ORIG: AtomicUsize = AtomicUsize::new(0);
static SET_TICK_ENABLE_ORIG: AtomicUsize = AtomicUsize::new(0);
static ADD_PREREQ_ORIG: AtomicUsize = AtomicUsize::new(0);
static REMOVE_PREREQ_ORIG: AtomicUsize = AtomicUsize::new(0);

static PREREQS_DIRTY: AtomicBool = AtomicBool::new(true);
static TICKS_DIRTY: AtomicBool = AtomicBool::new(true);
static NEWLY_SPAWNED_DIRTY: AtomicBool = AtomicBool::new(false);
static REMOVED_COUNT: AtomicUsize = AtomicUsize::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);

#[inline]
fn gframe_counter() -> u64 {
    let a = GFRAME_COUNTER_ADDR.load(Ordering::Relaxed);
    if a == 0 { 0 } else { unsafe { *(a as *const u64) } }
}

#[inline]
unsafe fn release_graph_event(ev: usize) {
    let f_addr = GRAPH_EVENT_REL_ADDR.load(Ordering::Relaxed);
    if ev != 0 && f_addr != 0 {
        let f: unsafe extern "system" fn(usize) -> u32 = unsafe { core::mem::transmute(f_addr) };
        unsafe { f(ev) };
    }
}

#[inline]
unsafe fn prefetch_t0(p: *const u8) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::x86_64::_mm_prefetch(p as *const i8, core::arch::x86_64::_MM_HINT_T0);
    }
}

struct FastPtrSet {
    slots: Vec<usize>,
    mask: usize,
    len: usize,
}

impl FastPtrSet {
    fn new(cap: usize) -> Self {
        let cap = cap.next_power_of_two().max(64);
        Self { slots: vec![0; cap], mask: cap - 1, len: 0 }
    }

    fn clear(&mut self) {
        if self.len > 0 {
            self.slots.fill(0);
            self.len = 0;
        }
    }

    fn grow(&mut self) {
        let new_len = self.slots.len() * 2;
        let old = std::mem::replace(&mut self.slots, vec![0; new_len]);
        self.mask = self.slots.len() - 1;
        self.len = 0;
        for v in old {
            if v != 0 {
                self.insert(v);
            }
        }
    }

    #[inline]
    fn hash(v: usize) -> usize {
        (v >> 4).wrapping_mul(0x9e3779b97f4a7c15)
    }

    fn insert(&mut self, v: usize) {
        if v == 0 {
            return;
        }
        if (self.len + 1) * 2 >= self.slots.len() {
            self.grow();
        }
        let mut idx = Self::hash(v) & self.mask;
        loop {
            let cur = self.slots[idx];
            if cur == 0 {
                self.slots[idx] = v;
                self.len += 1;
                return;
            }
            if cur == v {
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    fn contains(&self, v: usize) -> bool {
        if self.len == 0 || v == 0 {
            return false;
        }
        let mut idx = Self::hash(v) & self.mask;
        loop {
            let cur = self.slots[idx];
            if cur == 0 {
                return false;
            }
            if cur == v {
                return true;
            }
            idx = (idx + 1) & self.mask;
        }
    }
}

struct DirectTickState {
    frame: u64,
    in_frame: bool,
    cur_delta: f32,
    cur_tick_type: i32,
    depended_on: FastPtrSet,
    depended_ll_sig: usize,
    removed: Vec<usize>,
    cached_sig: usize,
    cached_valid: bool,
    cached_groups: [Vec<*mut TickFunction>; 9],
    cached_fallback: Vec<(*mut TickFunction, usize)>,
    cached_fast: Vec<*mut TickFunction>,
    cached_fast_after: Vec<*mut TickFunction>,
    /// `tf_addr -> (bucket, idx)`: `0..=8` = groups, `9` = fallback, `10` = fast, `11` = fast_after.
    cached_loc: HashMap<usize, (u8, u32)>,
    pending_adds: Vec<*mut TickFunction>,
    pending_removes: Vec<usize>,
    cached_world: usize,
    cached_world_levels_num: i32,
    cached_world_levels_data: usize,
    cached_ll_frame: u64,
    cached_ll: Vec<usize>,
    cached_lo: Vec<usize>,
    cached_ll_sig: usize,
    active_context_levels: Vec<usize>,
    scan_scratch: Vec<*mut TickFunction>,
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
            scan_scratch: Vec::with_capacity(4096),
        }
    }

    #[inline]
    fn note_active_context_level(&mut self, lvl: usize) {
        if lvl != 0 && !self.active_context_levels.contains(&lvl) {
            self.active_context_levels.push(lvl);
        }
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
                        self.cached_loc.insert(v[idx] as usize, (bucket, idx_u32));
                    }
                }
            }
            9 => {
                let v = &mut self.cached_fallback;
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        self.cached_loc.insert(v[idx].0 as usize, (9, idx_u32));
                    }
                }
            }
            10 => {
                let v = &mut self.cached_fast;
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        self.cached_loc.insert(v[idx] as usize, (10, idx_u32));
                    }
                }
            }
            11 => {
                let v = &mut self.cached_fast_after;
                if idx < v.len() {
                    v.swap_remove(idx);
                    if idx < v.len() {
                        self.cached_loc.insert(v[idx] as usize, (11, idx_u32));
                    }
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn insert_cached_normal(&mut self, tf: *mut TickFunction, lvl: usize, pws: usize, ws_cls: usize) {
        let addr = tf as usize;
        if addr == 0 || self.cached_loc.contains_key(&addr) {
            return;
        }
        unsafe {
            let fl = (*tf).flags;
            if (fl & FLAG_TICK_ENABLED) == 0 || (fl & FLAG_REGISTERED) == 0 {
                return;
            }
            let parent = (*tf).enable_parent;
            if !parent.is_null() && ((*parent).flags & FLAG_TICK_ENABLED) == 0 {
                return;
            }
            if is_dead_sublevel_world_settings(tf, pws, ws_cls) {
                return;
            }
            let tg = (*tf).tick_group;
            let group_ok = matches!(tg, 0 | 2 | 4 | 5 | 6 | 7 | 8);
            let can_direct = (fl & FLAG_RUN_ON_ANY_THREAD) == 0
                && (*tf).prereq_num <= 0
                && group_ok
                && !self.depended_on.contains(addr)
                && !is_parallel_skeletal_tick(tf);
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
            }
        }
    }
}

thread_local! {
    static DIRECT_STATE: RefCell<DirectTickState> = RefCell::new(DirectTickState::new());
}

#[inline]
unsafe fn tset_is_empty(tset_addr: usize) -> bool {
    let data = unsafe { *(tset_addr as *const *const usize) };
    let arr_num = unsafe { *((tset_addr + 8) as *const i32) };
    let num_bits = unsafe { *((tset_addr + 0x28) as *const i32) };
    data.is_null() || arr_num <= 0 || num_bits <= 0
}

#[inline]
unsafe fn tset_has_entries(tset_addr: usize) -> bool {
    let arr_num = unsafe { *((tset_addr + 8) as *const i32) };
    let num_free = unsafe { *((tset_addr + 0x34) as *const i32) };
    arr_num > num_free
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
    let actors_num = unsafe { *((plevel + 0x90) as *const i32) };
    if actors.is_null() || actors_num <= 0 {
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
    if vt != VT_ACTOR_TICK_ADDR.load(Ordering::Relaxed) {
        return false;
    }
    // FActorTickFunction::Target is at +0x48 in ShooterGame.pdb.
    let target = unsafe { *((tf as usize + 0x48) as *const usize) };
    target != 0 && target != pws && unsafe { *((target + 0x10) as *const usize) } == ws_cls
}

/// Returns true if `tf` is a `USkeletalMeshComponent` tick that can run UE4's built-in
/// multi-core `ParallelAnimationEvaluation`. Those MUST keep a real `FGraphEvent`
/// `CompletionHandle` (`[tf+0x20]`) so `USkeletalMeshComponent::RefreshBoneTransforms`
/// dispatches bone evaluation to worker threads instead of falling back to serial GT.
#[inline]
unsafe fn is_parallel_skeletal_tick(tf: *mut TickFunction) -> bool {
    let comp_vt = VT_COMP_TICK_ADDR.load(Ordering::Relaxed);
    if comp_vt == 0 || unsafe { (*tf).vtable as usize } != comp_vt {
        return false;
    }
    let mut skel_cls = SKEL_MESH_CLASS_PTR.load(Ordering::Relaxed);
    if skel_cls == 0 {
        let f_addr = SKEL_MESH_CLASS_FN.load(Ordering::Relaxed);
        if f_addr == 0 {
            return false;
        }
        let f: unsafe extern "system" fn() -> usize = unsafe { core::mem::transmute(f_addr) };
        skel_cls = unsafe { f() };
        if skel_cls == 0 {
            return false;
        }
        SKEL_MESH_CLASS_PTR.store(skel_cls, Ordering::Relaxed);
    }
    let is_a_addr = IS_A_FN.load(Ordering::Relaxed);
    if is_a_addr == 0 {
        return false;
    }
    // FActorComponentTickFunction::Target is at +0x48 in ShooterGame.pdb.
    let target = unsafe { *((tf as usize + 0x48) as *const usize) };
    if target == 0 {
        return false;
    }
    let is_a: unsafe extern "system" fn(usize, usize) -> u8 = unsafe { core::mem::transmute(is_a_addr) };
    if unsafe { is_a(target, skel_cls) } == 0 {
        return false;
    }
    // USkeletalMeshComponent::RefreshBoneTransforms (`02c91cfe`) checks `[rdi+0x8B4] & 0x800`.
    (unsafe { *((target + 0x8b4) as *const u32) } & 0x800) != 0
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

fn promote_same_group_chains(st: &mut DirectTickState) {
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
            let group_ok = matches!(tg, 0 | 2 | 4 | 5 | 6 | 7 | 8);
            eligible[i] = ((*tf).flags & FLAG_RUN_ON_ANY_THREAD) == 0
                && group_ok
                && !is_parallel_skeletal_tick(tf);
        }
    }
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
                    let ok = st.cached_loc.get(&target).is_some_and(|&(b, _)| b == groups_of[i])
                        || unsafe { ((*(target as *const TickFunction)).flags & FLAG_TICK_ENABLED) == 0 };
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
        }
    }
}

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
    st.cached_loc.clear();
    st.pending_adds.clear();
    st.pending_removes.clear();
    st.active_context_levels.clear();
    if !ll_data.is_null() && ll_num > 0 {
        st.note_active_context_level(unsafe { *ll_data });
    }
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
                st.insert_cached_normal(tf, lvl, pws, ws_cls);
            }
        }
        if !unsafe { tset_is_empty(lvl + 0x58) } {
            st.scan_scratch.clear();
            unsafe { collect_tset_ptrs(lvl + 0x58, &mut st.scan_scratch) };
            for i in 0..st.scan_scratch.len() {
                let tf = st.scan_scratch[i];
                let idx = st.cached_fast.len() as u32;
                st.cached_fast.push(tf);
                st.cached_loc.insert(tf as usize, (10, idx));
            }
        }
        if !unsafe { tset_is_empty(lvl + 0xa8) } {
            st.scan_scratch.clear();
            unsafe { collect_tset_ptrs(lvl + 0xa8, &mut st.scan_scratch) };
            for i in 0..st.scan_scratch.len() {
                let tf = st.scan_scratch[i];
                let idx = st.cached_fast_after.len() as u32;
                st.cached_fast_after.push(tf);
                st.cached_loc.insert(tf as usize, (11, idx));
            }
        }
    }
    if !st.cached_fallback.is_empty() {
        promote_same_group_chains(st);
    }
    st.cached_sig = sig;
    st.cached_valid = true;
    TICKS_DIRTY.store(false, Ordering::Relaxed);
}

#[inline]
unsafe fn exec_tick_slice(batch: &[*mut TickFunction], frame: u64, delta: f32, tick_type: i32, group_override: Option<u8>) {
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
            if (tf.flags & FLAG_TICK_ENABLED) == 0 || (tf.flags & FLAG_REGISTERED) == 0 {
                continue;
            }
            if !tf.enable_parent.is_null() && ((*tf.enable_parent).flags & FLAG_TICK_ENABLED) == 0 {
                continue;
            }
            tf.visited_frame = frame as i32;
            tf.queued_frame = frame as i32;
            if let Some(g) = group_override {
                tf.actual_tick_group = g;
            }
            let prev_comp = tf.completion;
            if prev_comp != 0 {
                tf.completion = 0;
                release_graph_event(prev_comp);
            }
            // MSVC vtable slot 1 = ExecuteTick(float, ELevelTick, ENamedThreads::Type, const TRefCountPtr<FGraphEvent>&)
            let exec_ptr = *tf.vtable.add(1);
            let exec: unsafe extern "system" fn(*mut TickFunction, f32, i32, i32, *const usize) =
                core::mem::transmute(exec_ptr);
            let empty_event: usize = 0;
            exec(func, delta, tick_type, 2 /* GameThread */, &empty_event);
            if empty_event != 0 {
                release_graph_event(empty_event);
            }
        }
    }
}

unsafe extern "system" fn start_frame(mgr: usize, world: usize, delta: f32, tick_type: i32) {
    let seq_start: unsafe extern "system" fn(usize) =
        unsafe { core::mem::transmute(SEQ_START_FRAME_ADDR.load(Ordering::Relaxed)) };
    let fill_levels: unsafe extern "system" fn(usize) =
        unsafe { core::mem::transmute(FILL_LEVEL_LIST_ADDR.load(Ordering::Relaxed)) };
    let queue_one: unsafe extern "system" fn(*mut TickFunction, usize) =
        unsafe { core::mem::transmute(QUEUE_TICK_FN_ADDR.load(Ordering::Relaxed)) };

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
    let mut cached_sig_ready: Option<usize> = None;
    if world != 0 {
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
            unsafe { fill_levels(mgr) };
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
        unsafe { fill_levels(mgr) };
    }

    let ll_data = unsafe { *((mgr + 0x18) as *const *const usize) };
    let ll_num = unsafe { *((mgr + 0x20) as *const i32) };
    if ll_data.is_null() || ll_num <= 0 {
        return;
    }

    let sig = cached_sig_ready.unwrap_or_else(|| unsafe { level_list_sig(ll_data, ll_num) });
    let (pws, ws_cls) = unsafe { persistent_world_settings(world) };

    let (fallback, fast_a, fast_b) = DIRECT_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.frame = frame;
        st.in_frame = true;
        st.cur_delta = delta;
        st.cur_tick_type = tick_type;
        st.removed.clear();
        REMOVED_COUNT.store(0, Ordering::Relaxed);

        let prereqs_need = PREREQS_DIRTY.load(Ordering::Relaxed) || sig != st.depended_ll_sig;
        if prereqs_need {
            rebuild_depended_on(&mut st, ll_data, ll_num, sig);
        }
        let need_rebuild = !st.cached_valid
            || prereqs_need
            || TICKS_DIRTY.load(Ordering::Relaxed)
            || sig != st.cached_sig
            || (frame & 1023) == 0;
        if need_rebuild {
            rebuild_persistent_ticks(&mut st, ll_data, ll_num, sig, pws, ws_cls);
        } else if !st.pending_removes.is_empty() || !st.pending_adds.is_empty() {
            let removes = std::mem::take(&mut st.pending_removes);
            for tf_addr in removes {
                st.swap_remove_cached(tf_addr);
            }
            let adds = std::mem::take(&mut st.pending_adds);
            for tf in adds {
                let lvl = unsafe { (*tf).tick_task_level };
                st.insert_cached_normal(tf, lvl, pws, ws_cls);
            }
        }
        for &lvl in &st.active_context_levels {
            unsafe {
                *((lvl + 0x1e8) as *mut f32) = delta;
                *((lvl + 0x1ec) as *mut i32) = tick_type;
                *((lvl + 0x1f0) as *mut i32) = 0;
                *((lvl + 0x1f4) as *mut i32) = 2;
                *((lvl + 0x1f8) as *mut u8) = 1;
            }
        }
        (
            std::mem::take(&mut st.cached_fallback),
            std::mem::take(&mut st.cached_fast),
            std::mem::take(&mut st.cached_fast_after),
        )
    });

    for &(tf, ctx_ptr) in &fallback {
        unsafe { queue_one(tf, ctx_ptr) };
    }
    unsafe {
        exec_tick_slice(&fast_a, frame, delta, tick_type, None);
        exec_tick_slice(&fast_b, frame, delta, tick_type, None);
    }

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
    });
}

unsafe extern "system" fn run_tick_group(mgr: usize, group: i32, block: u8) {
    let original: unsafe extern "system" fn(usize, i32, u8) =
        unsafe { core::mem::transmute(RUN_TICK_GROUP_ORIG.load(Ordering::Relaxed)) };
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
            unsafe { exec_tick_slice(&batch, frame, delta, tick_type, Some(group as u8)) };
            DIRECT_STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                if st.cached_groups[g].is_empty() {
                    st.cached_groups[g] = batch;
                }
            });
        }
    }
    if unsafe { *((mgr + 0x78) as *const i32) } != 0 {
        unsafe { original(mgr, group, block) };
        return;
    }
    let release_tg: unsafe extern "system" fn(usize, i32, u8) =
        unsafe { core::mem::transmute(SEQ_RELEASE_TG_ADDR.load(Ordering::Relaxed)) };
    let queue_newly: unsafe extern "system" fn(usize, i32) -> i32 =
        unsafe { core::mem::transmute(QUEUE_NEWLY_ADDR.load(Ordering::Relaxed)) };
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
            p != 0 && tset_has_entries(p + 0x148)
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
                if lvl != 0 && tset_has_entries(lvl + 0x148) {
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

unsafe extern "system" fn end_frame(mgr: usize) {
    let original: unsafe extern "system" fn(usize) =
        unsafe { core::mem::transmute(END_FRAME_ORIG.load(Ordering::Relaxed)) };
    let mut did_fast = false;
    DIRECT_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.in_frame = false;
        st.removed.clear();
        if st.cached_valid && mgr != 0 {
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
        unsafe { original(mgr) };
    }
}

unsafe extern "system" fn add_tick_function(level: usize, tf: usize) {
    let original: unsafe extern "system" fn(usize, usize) =
        unsafe { core::mem::transmute(ADD_TICK_FN_ORIG.load(Ordering::Relaxed)) };
    let (fast_before, fast_after_before) = if level != 0 {
        unsafe { (*((level + 0x58 + 8) as *const i32), *((level + 0xa8 + 8) as *const i32)) }
    } else {
        (0, 0)
    };
    if level != 0 {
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
    unsafe { original(level, tf) };
    let has_prereq = tf != 0 && unsafe { (*(tf as *const TickFunction)).prereq_num > 0 };
    if has_prereq {
        PREREQS_DIRTY.store(true, Ordering::Relaxed);
        TICKS_DIRTY.store(true, Ordering::Relaxed);
    }
    let fast_changed = level != 0
        && unsafe { *((level + 0x58 + 8) as *const i32) != fast_before || *((level + 0xa8 + 8) as *const i32) != fast_after_before };
    if fast_changed {
        TICKS_DIRTY.store(true, Ordering::Relaxed);
    }
    DIRECT_STATE.with(|cell| {
        if let Ok(mut st) = cell.try_borrow_mut() {
            if st.in_frame {
                NEWLY_SPAWNED_DIRTY.store(true, Ordering::Relaxed);
            }
            if st.cached_valid && !has_prereq && !fast_changed && tf != 0 {
                st.pending_adds.push(tf as *mut TickFunction);
            }
        } else {
            TICKS_DIRTY.store(true, Ordering::Relaxed);
            NEWLY_SPAWNED_DIRTY.store(true, Ordering::Relaxed);
        }
    });
}

unsafe extern "system" fn remove_tick_function(level: usize, tf: usize) {
    let original: unsafe extern "system" fn(usize, usize) =
        unsafe { core::mem::transmute(REMOVE_TICK_FN_ORIG.load(Ordering::Relaxed)) };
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
            if st.cached_valid && !need_prereq {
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
    unsafe { original(level, tf) };
}

unsafe extern "system" fn set_tick_function_enable(this: usize, enabled: u8) {
    let original: unsafe extern "system" fn(usize, u8) =
        unsafe { core::mem::transmute(SET_TICK_ENABLE_ORIG.load(Ordering::Relaxed)) };
    unsafe { original(this, enabled) };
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

unsafe extern "system" fn add_prerequisite(this: usize, target_obj: usize, target_tf: usize) {
    let original: unsafe extern "system" fn(usize, usize, usize) =
        unsafe { core::mem::transmute(ADD_PREREQ_ORIG.load(Ordering::Relaxed)) };
    PREREQS_DIRTY.store(true, Ordering::Relaxed);
    TICKS_DIRTY.store(true, Ordering::Relaxed);
    unsafe { original(this, target_obj, target_tf) };
}

unsafe extern "system" fn remove_prerequisite(this: usize, target_obj: usize, target_tf: usize) {
    let original: unsafe extern "system" fn(usize, usize, usize) =
        unsafe { core::mem::transmute(REMOVE_PREREQ_ORIG.load(Ordering::Relaxed)) };
    PREREQS_DIRTY.store(true, Ordering::Relaxed);
    TICKS_DIRTY.store(true, Ordering::Relaxed);
    unsafe { original(this, target_obj, target_tf) };
}

pub fn install() {
    if !crate::in_shootergame() || crate::has_switch("-noarkcpufix") || crate::has_switch("-noarktick") {
        return;
    }
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let at = |name: &str| s.rva(name).map(|r| base + r as usize);

    let (
        Some(vt),
        Some(gframe),
        Some(fill_ll),
        Some(seq_start),
        Some(seq_rel),
        Some(queue_tf),
        Some(queue_newly),
        Some(ev_rel),
        Some(actor_vt),
        Some(add_tf),
        Some(rem_tf),
        Some(set_en),
        Some(add_pr),
        Some(rem_pr),
    ) = (
        at(SYM_TICK_MGR_VT),
        at(SYM_GFRAME_COUNTER),
        at(SYM_FILL_LEVEL_LIST),
        at(SYM_SEQ_START_FRAME),
        at(SYM_SEQ_RELEASE_TG),
        at(SYM_QUEUE_TICK_FN),
        at(SYM_QUEUE_NEWLY),
        at(SYM_GRAPH_EVENT_REL),
        at(SYM_ACTOR_TICK_VT),
        at(SYM_ADD_TICK_FN),
        at(SYM_REMOVE_TICK_FN),
        at(SYM_SET_TICK_ENABLE),
        at(SYM_ADD_PREREQ),
        at(SYM_REMOVE_PREREQ),
    )
    else {
        crate::log("tickfix: missing FTickTaskManager symbols; skipped");
        return;
    };

    // Pre-verify all 5 detour prologues before mutating anything so we never install half a patch.
    let checks: [(&str, usize, &[u8]); 5] = [
        ("AddTickFunction", add_tf, PROLOGUE_ADD_TICK_FN),
        ("RemoveTickFunction", rem_tf, PROLOGUE_REMOVE_TICK_FN),
        ("SetTickFunctionEnable", set_en, PROLOGUE_SET_TICK_ENABLE),
        ("AddPrerequisite", add_pr, PROLOGUE_ADD_PREREQ),
        ("RemovePrerequisite", rem_pr, PROLOGUE_REMOVE_PREREQ),
    ];
    for (name, addr, want) in checks {
        let cur = unsafe { std::slice::from_raw_parts(addr as *const u8, want.len()) };
        if cur != want {
            crate::log(&format!("tickfix: {name} prologue mismatch; skipped"));
            return;
        }
    }

    GFRAME_COUNTER_ADDR.store(gframe, Ordering::Relaxed);
    FILL_LEVEL_LIST_ADDR.store(fill_ll, Ordering::Relaxed);
    SEQ_START_FRAME_ADDR.store(seq_start, Ordering::Relaxed);
    SEQ_RELEASE_TG_ADDR.store(seq_rel, Ordering::Relaxed);
    QUEUE_TICK_FN_ADDR.store(queue_tf, Ordering::Relaxed);
    QUEUE_NEWLY_ADDR.store(queue_newly, Ordering::Relaxed);
    GRAPH_EVENT_REL_ADDR.store(ev_rel, Ordering::Relaxed);
    VT_ACTOR_TICK_ADDR.store(actor_vt, Ordering::Relaxed);
    if let (Some(comp_vt), Some(skel_cls), Some(is_a)) = (at(SYM_COMP_TICK_VT), at(SYM_SKEL_MESH_CLASS), at(SYM_IS_A)) {
        VT_COMP_TICK_ADDR.store(comp_vt, Ordering::Relaxed);
        SKEL_MESH_CLASS_FN.store(skel_cls, Ordering::Relaxed);
        IS_A_FN.store(is_a, Ordering::Relaxed);
    }

    let detours: [(&str, usize, &[u8], usize, &AtomicUsize); 5] = [
        ("AddTickFunction", add_tf, PROLOGUE_ADD_TICK_FN, add_tick_function as *const () as usize, &ADD_TICK_FN_ORIG),
        ("RemoveTickFunction", rem_tf, PROLOGUE_REMOVE_TICK_FN, remove_tick_function as *const () as usize, &REMOVE_TICK_FN_ORIG),
        ("SetTickFunctionEnable", set_en, PROLOGUE_SET_TICK_ENABLE, set_tick_function_enable as *const () as usize, &SET_TICK_ENABLE_ORIG),
        ("AddPrerequisite", add_pr, PROLOGUE_ADD_PREREQ, add_prerequisite as *const () as usize, &ADD_PREREQ_ORIG),
        ("RemovePrerequisite", rem_pr, PROLOGUE_REMOVE_PREREQ, remove_prerequisite as *const () as usize, &REMOVE_PREREQ_ORIG),
    ];
    for (name, addr, want, hook, slot) in detours {
        match unsafe { install_detour(addr, want, hook) } {
            Ok(tramp) => slot.store(tramp, Ordering::Release),
            Err(e) => {
                crate::log(&format!("tickfix: {name} detour failed ({e}); aborting vtable hook"));
                return;
            }
        }
    }

    // Hook FTickTaskManager vtable slots 3 (StartFrame), 5 (RunTickGroup), 6 (EndFrame).
    let table = vt as *mut usize;
    let mut old = 0u32;
    if unsafe { VirtualProtect(table as *const c_void, 7 * 8, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        crate::log("tickfix: VirtualProtect on FTickTaskManager vtable failed");
        return;
    }
    unsafe {
        START_FRAME_ORIG.store(*table.add(3), Ordering::Release);
        RUN_TICK_GROUP_ORIG.store(*table.add(5), Ordering::Release);
        END_FRAME_ORIG.store(*table.add(6), Ordering::Release);
        *table.add(3) = start_frame as *const () as usize;
        *table.add(5) = run_tick_group as *const () as usize;
        *table.add(6) = end_frame as *const () as usize;
        let mut _ignored = 0u32;
        VirtualProtect(table as *const c_void, 7 * 8, old, &mut _ignored);
        FlushInstructionCache(GetCurrentProcess(), table as *const c_void, 7 * 8);
    }
    crate::log("tickfix: FTickTaskManager direct-dispatch + persistent O(1) dense lists installed");
}

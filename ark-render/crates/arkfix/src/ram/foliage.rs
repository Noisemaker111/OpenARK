//! Wave 7A: Lazy Foliage Harvesting (`FAttachedInstancedHarvestingElement`, `InstanceAttachedComponents`,
//! and `UWorld::InternalSimpleOctree`) — eliminates ~1.3 GB on Gen2 / ~225 MB on TheIsland with zero gameplay downside.
//!
//! Verified Linux ShooterGameServer (v361.7) facts:
//! - Every foliage `UInstancedStaticMeshComponent::OnRegister` (`0x269b8c0`) eagerly calls
//!   `ConstructAttachedComponent(i)` (`0x2699950`) for every single instance `0..PerInstanceSMData.Num()`,
//!   allocating 6.57M × 160 B `FAttachedInstancedHarvestingElement`s (`1,016 MB` Gen2), 6.57M pointers in
//!   `InstanceAttachedComponents` (`61 MB` Gen2), and inserting all usable foliage into
//!   `UWorld::InternalSimpleOctree` (`241 MB` Gen2).
//! - Untouched foliage instances hold zero mutable state. For any `UPrimalHarvestingComponent`-backed ISM
//!   with no `AdditionalComponentAttachments` / `AdditionalComponentAttachmentsDedicated`, we skip eager
//!   construction in `OnRegister`, index octree-enabled ISMs in a lightweight component-level 2D spatial grid
//!   (~1–2 MB), and lazily materialize individual `(ism, idx)` elements via the engine's own
//!   `ConstructAttachedComponent(ism, idx)` on first overlap, harvest, damage, multi-use, grapple, or save-hidden load.
//! - State lives in a gen-1 heap allocation exported via `arkfix_lazy_foliage_state` so `gen 1 -> gen 2`
//!   hot-swaps preserve every registered lazy ISM and materialized harvesting element seamlessly.
use crate::hook::Prologue;
use crate::hotswap::{attach_hook, attach_hook_replace};
use crate::{BIT_RAM_LAZY_FOLIAGE, BIT_RAM_OPT, active};
use ark_server_abi::offsets::{
    AACTOR_GET_NET_MODE, AGAMEMODE_STATIC_CLASS, CLASS_CDO, DAMAGE_EVENT_SENTINEL_F32, ENGINE_SCRIPT_STR,
    FHIT_RESULT_GET_COMPONENT, FMEMORY_FREE, FORCE_REPOP_BOUNDS_BYTES, FORCE_REPOP_BOUNDS_SITE,
    FORCE_REPOP_LOAD_BYTES, FORCE_REPOP_LOAD_SITE, FVECTOR_ZERO, GRAPPLED_SHOULD_TETHER_BREAK,
    GRAPPLED_SHOULD_TETHER_BREAK_PROLOGUE, INVALID_OBJ_FLAGS, ISM_CLEANUP_ATTACHED_COMPS,
    ISM_CLEANUP_ATTACHED_COMPS_PROLOGUE, ISM_CONSTRUCT_ATTACHED_COMP, ISM_CONSTRUCT_ATTACHED_COMP_PROLOGUE,
    ISM_DEAL_DIRECT_DAMAGE, ISM_DEAL_DIRECT_DAMAGE_PROLOGUE, ISM_GET_HIT_ATTACHED_COMP,
    ISM_GET_HIT_ATTACHED_COMP_PROLOGUE, ISM_GET_MULTI_USE_ENTRIES, ISM_GET_MULTI_USE_ENTRIES_PROLOGUE,
    ISM_LOADED_FROM_SAVE, ISM_LOADED_FROM_SAVE_PROLOGUE, ISM_MULTICAST_HIDE, ISM_MULTICAST_HIDE_PROLOGUE,
    ISM_MULTICAST_SHOW, ISM_MULTICAST_SHOW_MANY, ISM_MULTICAST_SHOW_MANY_PROLOGUE, ISM_MULTICAST_SHOW_PROLOGUE,
    ISM_ON_REGISTER, ISM_ON_REGISTER_PROLOGUE, ISM_RECEIVE_COMP_DAMAGE, ISM_RECEIVE_COMP_DAMAGE_PROLOGUE,
    ISM_REGISTER_ADDED_INSTANCE, ISM_REGISTER_ADDED_INSTANCE_PROLOGUE, ISM_TRY_MULTI_USE, ISM_TRY_MULTI_USE_PROLOGUE,
    OBJ_CLASS, OBJ_FLAGS, OBJ_NAME, OCTREE_OUT_ADD_UNINIT, OVERRIDE_WANDER_LOAD_BYTES, OVERRIDE_WANDER_LOAD_SITE,
    SCENE_COMP_LOC, SCENE_COMP_QUAT, SERVER_SEARCH_FOLIAGE_LOAD_BYTES, SERVER_SEARCH_FOLIAGE_LOAD_SITE, STRUCT_SUPER,
    UACTOR_COMP_GET_OWNER, UACTOR_COMP_STATIC_CLASS, UISM_STATIC_CLASS, UOBJ_ISA_FN, VICTORY_GET_HARVEST_FROM_BODY,
    VICTORY_GET_HARVEST_FROM_BODY_PROLOGUE, WILD_HARVEST_BOUNDS_BYTES, WILD_HARVEST_BOUNDS_SITE,
    WILD_HARVEST_LOAD_BYTES, WILD_HARVEST_LOAD_SITE, WORLD_AUTH_GAME_MODE, WORLD_OVERLAP_SIMPLE_OCTREE,
    WORLD_OVERLAP_SIMPLE_OCTREE_PROLOGUE, WORLD_UPDATE_SIMPLE_OCTREE, WORLD_UPDATE_SIMPLE_OCTREE_PROLOGUE,
};
use ark_server_abi::reflect::fname_eq_ascii;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

// Verified Linux UInstancedStaticMeshComponent / UHierarchicalInstancedStaticMeshComponent offsets.
const COMP_SCALE3D_OFF: usize = 0xf0;
const ISM_PER_INSTANCE_DATA: usize = 0x6e8; // TArray<FInstancedStaticMeshInstanceData> (stride 0x50)
const ISM_INSTANCE_ELEM_SIZE: usize = 0x50;
const ISM_ATTACHED_COMP_CLASS: usize = 0x740;
const ISM_FLAGS_760: usize = 0x760; // bit 2 (0x04) = bIgnoreVisibilityCheck
const ISM_FLAGS_770: usize = 0x770; // bit 0 (0x01) = bPostNetReceiveHide
const ISM_INSTANCE_ATTACHED: usize = 0x7c8; // TIndirectArray<FAttachedInstanced> (Data +0, Num +8, Max +12)
const ISM_REFERENCED_ATTACHED_OBJS: usize = 0x7d8; // TArray<UActorComponent*>
const ISM_INSTANCES_VISIBILITY: usize = 0x7f0; // TArray<u32>
const HISM_CLUSTER_TREE_PTR: usize = 0x800; // TSharedPtr<TArray<FClusterNode>> (stride 0x28)
const HISM_SORTED_INSTANCES: usize = 0x820; // TArray<i32>
const HISM_SORTED_INSTANCES_BULK: usize = 0x830; // TArray<i32>

// Verified Linux UPrimalHarvestingComponent offsets (`FAttachedInstancedHarvestingElement::SetAttachedTo` 0xb3771b..0xb37d04).
const HARVEST_FLAGS_121: usize = 0x121; // bit 1 (0x02) & bit 5 (0x20) => mask 0x22 = octree usable non-blocking
const HARVEST_USABLE_RADIUS: usize = 0x168; // f32 UsableHarvestSphereRadius
const HARVEST_ADD_ATTACH_NUM: usize = 0x230; // AdditionalComponentAttachments.Num
const HARVEST_ADD_ATTACH_DEDI_NUM: usize = 0x240; // AdditionalComponentAttachmentsDedicated.Num

// Verified Linux FAttachedInstancedHarvestingElement offsets (`SetAttachedTo` 0xb376f4..0xb37780).
const ELEM_OCTREE_MASK: usize = 0x38; // 0x4000
const ELEM_PARENT_HARVEST: usize = 0x58; // UPrimalHarvestingComponent*
const ELEM_FLAGS_6C: usize = 0x6c; // bit 1 = bUseInternalActorComponentOctree, bit 2 = bRegistered...
const OCTREE_HARVEST_MASK: u32 = 0x4000;

// Verified Linux vtable offsets.
const VOFF_GET_WORLD: usize = 0x110;
const VOFF_ISM_REMOVE_INSTANCE: usize = 0x860;
const VOFF_GAMEMODE_SERVER_HIDDEN_FOLIAGE: usize = 0xcd8;
const VOFF_ELEM_RECEIVE_DAMAGE: usize = 0x00;
const VOFF_ELEM_GET_MULTI_USE: usize = 0x08;
const VOFF_ELEM_TRY_MULTI_USE: usize = 0x10;
const VOFF_ELEM_DEAL_DIRECT_DAMAGE: usize = 0x18;
const VOFF_ELEM_CLEANUP: usize = 0x28;
const VOFF_ELEM_HIDDEN: usize = 0x38;
const VOFF_ELEM_SHOWN: usize = 0x40;

/// Spatial grid cell width (16,384 cm = 163.84 m). Covers a 16 km ARK map in ~100×100 cells (~1–2 MB total).
pub const GRID_CELL_SIZE: f32 = 16_384.0;
const INV_GRID_CELL_SIZE: f32 = 1.0 / GRID_CELL_SIZE;
const HIT_BODY_OFFSET: i32 = 1_000_000; // 0xf4240

const STATE_MAGIC: u64 = 0x4152_4B46_4F4C_3031; // "ARKFOL01"
const STATE_VERSION: u32 = 1;

/// Process-wide gen-1 lazy foliage state pointer so `gen 1 -> gen 2` hot-swaps keep every
/// registered lazy ISM and materialized harvesting element intact.
#[unsafe(no_mangle)]
pub static arkfix_lazy_foliage_state: AtomicUsize = AtomicUsize::new(0);

static LOCAL_STATE_PTR: AtomicUsize = AtomicUsize::new(0);

static ISM_ON_REGISTER_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_REGISTER_ADDED_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_CONSTRUCT_ATTACHED_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_CLEANUP_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_GET_HIT_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_RECEIVE_DAMAGE_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_GET_MULTI_USE_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_TRY_MULTI_USE_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_DEAL_DIRECT_DAMAGE_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_LOADED_FROM_SAVE_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_MULTICAST_HIDE_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_MULTICAST_SHOW_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_MULTICAST_SHOW_MANY_ORIG: AtomicUsize = AtomicUsize::new(0);
static WORLD_UPDATE_OCTREE_ORIG: AtomicUsize = AtomicUsize::new(0);
static WORLD_OVERLAP_OCTREE_ORIG: AtomicUsize = AtomicUsize::new(0);
static VICTORY_GET_HARVEST_ORIG: AtomicUsize = AtomicUsize::new(0);
static GRAPPLED_SHOULD_BREAK_ORIG: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static ALLOW_CONSTRUCT_ATTACHED: Cell<bool> = const { Cell::new(false) };
    static SUPPRESS_OCTREE_INSERT: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Debug)]
struct LazyIsmEntry {
    world: usize,
    num_instances: i32,
    is_hism: bool,
    use_octree: bool,
    octree_radius: f32,
    world_min: [f32; 3],
    world_max: [f32; 3],
    grid_bounds: Option<(i32, i32, i32, i32)>,
    materialized_indices: Vec<i32>,
}

struct LazyFoliageInner {
    isms: HashMap<usize, LazyIsmEntry>,
    materialized: HashMap<(usize, i32), usize>,
    /// 2D spatial grid `(cell_x, cell_y) -> list of octree-enabled lazy ISM pointers`.
    grid: HashMap<(i32, i32), Vec<usize>>,
    is_harvest_cls_cache: HashMap<usize, bool>,
    is_hism_cls_cache: HashMap<usize, bool>,
}

#[repr(C)]
struct SharedFoliageState {
    magic: u64,
    version: u32,
    struct_size: u32,
    stat_lazy_isms: AtomicU64,
    stat_octree_isms: AtomicU64,
    stat_deferred_instances: AtomicU64,
    stat_materialized_instances: AtomicU64,
    stat_octree_queries: AtomicU64,
    stat_octree_hits: AtomicU64,
    stat_cluster_traversals: AtomicU64,
    stat_linear_scans: AtomicU64,
    stat_cleanup_freed: AtomicU64,
    inner: Mutex<LazyFoliageInner>,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct FoliageStats {
    pub lazy_isms: u64,
    pub octree_isms: u64,
    pub deferred_instances: u64,
    pub materialized_instances: u64,
    pub octree_queries: u64,
    pub octree_hits: u64,
    pub cluster_traversals: u64,
    pub linear_scans: u64,
    pub cleanup_freed: u64,
    pub grid_cells: u64,
}

fn shared_state() -> &'static SharedFoliageState {
    let p = LOCAL_STATE_PTR.load(Ordering::Acquire);
    if p != 0 {
        return unsafe { &*(p as *const SharedFoliageState) };
    }
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_lazy_foliage_state".as_ptr()) };
    let slot: &AtomicUsize = if !sym.is_null() {
        unsafe { &*(sym as *const AtomicUsize) }
    } else {
        &arkfix_lazy_foliage_state
    };
    let existing = slot.load(Ordering::Acquire);
    if existing != 0 {
        let hdr = unsafe { &*(existing as *const SharedFoliageState) };
        if hdr.magic == STATE_MAGIC
            && hdr.version == STATE_VERSION
            && hdr.struct_size == std::mem::size_of::<SharedFoliageState>() as u32
        {
            LOCAL_STATE_PTR.store(existing, Ordering::Release);
            return hdr;
        }
    }
    let boxed = Box::new(SharedFoliageState {
        magic: STATE_MAGIC,
        version: STATE_VERSION,
        struct_size: std::mem::size_of::<SharedFoliageState>() as u32,
        stat_lazy_isms: AtomicU64::new(0),
        stat_octree_isms: AtomicU64::new(0),
        stat_deferred_instances: AtomicU64::new(0),
        stat_materialized_instances: AtomicU64::new(0),
        stat_octree_queries: AtomicU64::new(0),
        stat_octree_hits: AtomicU64::new(0),
        stat_cluster_traversals: AtomicU64::new(0),
        stat_linear_scans: AtomicU64::new(0),
        stat_cleanup_freed: AtomicU64::new(0),
        inner: Mutex::new(LazyFoliageInner {
            isms: HashMap::with_capacity(8192),
            materialized: HashMap::with_capacity(4096),
            grid: HashMap::with_capacity(4096),
            is_harvest_cls_cache: HashMap::with_capacity(512),
            is_hism_cls_cache: HashMap::with_capacity(64),
        }),
    });
    let raw = Box::into_raw(boxed) as usize;
    match slot.compare_exchange(existing, raw, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => {
            LOCAL_STATE_PTR.store(raw, Ordering::Release);
            unsafe { &*(raw as *const SharedFoliageState) }
        }
        Err(actual) => {
            unsafe { drop(Box::from_raw(raw as *mut SharedFoliageState)) };
            LOCAL_STATE_PTR.store(actual, Ordering::Release);
            unsafe { &*(actual as *const SharedFoliageState) }
        }
    }
}

pub fn stats() -> FoliageStats {
    let st = shared_state();
    let grid_cells = st.inner.lock().map(|g| g.grid.len() as u64).unwrap_or(0);
    FoliageStats {
        lazy_isms: st.stat_lazy_isms.load(Ordering::Relaxed),
        octree_isms: st.stat_octree_isms.load(Ordering::Relaxed),
        deferred_instances: st.stat_deferred_instances.load(Ordering::Relaxed),
        materialized_instances: st.stat_materialized_instances.load(Ordering::Relaxed),
        octree_queries: st.stat_octree_queries.load(Ordering::Relaxed),
        octree_hits: st.stat_octree_hits.load(Ordering::Relaxed),
        cluster_traversals: st.stat_cluster_traversals.load(Ordering::Relaxed),
        linear_scans: st.stat_linear_scans.load(Ordering::Relaxed),
        cleanup_freed: st.stat_cleanup_freed.load(Ordering::Relaxed),
        grid_cells,
    }
}

fn lazy_foliage_enabled() -> bool {
    active(BIT_RAM_OPT)
        && active(BIT_RAM_LAZY_FOLIAGE)
        && !std::env::var("ARKFIX_NO_LAZY_FOLIAGE")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

// ---------------------------------------------------------------------------
// Pure geometry / bitset helpers (unit-tested offline!)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct Transform3 {
    pub rot: [f32; 4], // (x, y, z, w)
    pub trans: [f32; 3],
    pub scale: [f32; 3],
}

#[inline]
pub fn quat_rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    // UE4 FQuat::RotateVector: t = 2 * cross(q.xyz, v); v + q.w * t + cross(q.xyz, t)
    let tx = 2.0 * (q[1] * v[2] - q[2] * v[1]);
    let ty = 2.0 * (q[2] * v[0] - q[0] * v[2]);
    let tz = 2.0 * (q[0] * v[1] - q[1] * v[0]);
    [
        v[0] + q[3] * tx + (q[1] * tz - q[2] * ty),
        v[1] + q[3] * ty + (q[2] * tx - q[0] * tz),
        v[2] + q[3] * tz + (q[0] * ty - q[1] * tx),
    ]
}

#[inline]
pub fn transform_point(t: &Transform3, p: [f32; 3]) -> [f32; 3] {
    let scaled = [p[0] * t.scale[0], p[1] * t.scale[1], p[2] * t.scale[2]];
    let r = quat_rotate(t.rot, scaled);
    [r[0] + t.trans[0], r[1] + t.trans[1], r[2] + t.trans[2]]
}

#[inline]
pub fn inverse_transform_point(t: &Transform3, p: [f32; 3]) -> [f32; 3] {
    let d = [p[0] - t.trans[0], p[1] - t.trans[1], p[2] - t.trans[2]];
    let conj = [-t.rot[0], -t.rot[1], -t.rot[2], t.rot[3]];
    let r = quat_rotate(conj, d);
    let inv_s = |s: f32| if s.abs() > 1e-8 { 1.0 / s } else { 0.0 };
    [r[0] * inv_s(t.scale[0]), r[1] * inv_s(t.scale[1]), r[2] * inv_s(t.scale[2])]
}

pub fn transform_aabb(t: &Transform3, bmin: [f32; 3], bmax: [f32; 3], pad: f32) -> ([f32; 3], [f32; 3]) {
    let mut wmin = [f32::INFINITY; 3];
    let mut wmax = [f32::NEG_INFINITY; 3];
    for ix in 0..2 {
        let x = if ix == 0 { bmin[0] } else { bmax[0] };
        for iy in 0..2 {
            let y = if iy == 0 { bmin[1] } else { bmax[1] };
            for iz in 0..2 {
                let z = if iz == 0 { bmin[2] } else { bmax[2] };
                let w = transform_point(t, [x, y, z]);
                for a in 0..3 {
                    if w[a] < wmin[a] {
                        wmin[a] = w[a];
                    }
                    if w[a] > wmax[a] {
                        wmax[a] = w[a];
                    }
                }
            }
        }
    }
    let p = pad.max(0.0);
    ([wmin[0] - p, wmin[1] - p, wmin[2] - p], [wmax[0] + p, wmax[1] + p, wmax[2] + p])
}

pub fn inverse_transform_aabb(t: &Transform3, wmin: [f32; 3], wmax: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let mut lmin = [f32::INFINITY; 3];
    let mut lmax = [f32::NEG_INFINITY; 3];
    for ix in 0..2 {
        let x = if ix == 0 { wmin[0] } else { wmax[0] };
        for iy in 0..2 {
            let y = if iy == 0 { wmin[1] } else { wmax[1] };
            for iz in 0..2 {
                let z = if iz == 0 { wmin[2] } else { wmax[2] };
                let l = inverse_transform_point(t, [x, y, z]);
                for a in 0..3 {
                    if l[a] < lmin[a] {
                        lmin[a] = l[a];
                    }
                    if l[a] > lmax[a] {
                        lmax[a] = l[a];
                    }
                }
            }
        }
    }
    (lmin, lmax)
}

#[inline]
pub fn aabb_overlaps(amin: [f32; 3], amax: [f32; 3], bmin: [f32; 3], bmax: [f32; 3]) -> bool {
    amin[0] <= bmax[0]
        && amax[0] >= bmin[0]
        && amin[1] <= bmax[1]
        && amax[1] >= bmin[1]
        && amin[2] <= bmax[2]
        && amax[2] >= bmin[2]
}

#[inline]
pub fn point_within_expanded_box(pos: [f32; 3], center: [f32; 3], extent: [f32; 3]) -> bool {
    (pos[0] - center[0]).abs() <= extent[0]
        && (pos[1] - center[1]).abs() <= extent[1]
        && (pos[2] - center[2]).abs() <= extent[2]
}

#[inline]
pub fn cell_bounds_2d(wmin: [f32; 3], wmax: [f32; 3]) -> (i32, i32, i32, i32) {
    let cx0 = (wmin[0] * INV_GRID_CELL_SIZE).floor() as i32;
    let cx1 = (wmax[0] * INV_GRID_CELL_SIZE).floor() as i32;
    let cy0 = (wmin[1] * INV_GRID_CELL_SIZE).floor() as i32;
    let cy1 = (wmax[1] * INV_GRID_CELL_SIZE).floor() as i32;
    // Clamp pathological degenerate bounds so a single bogus component can't explode grid memory.
    (cx0.clamp(-256, 256), cx1.clamp(-256, 256), cy0.clamp(-256, 256), cy1.clamp(-256, 256))
}

#[inline]
pub fn is_instance_visible_bits(ignore_vis: bool, words: &[u32], idx: i32) -> bool {
    if ignore_vis || idx < -31 {
        return true;
    }
    if idx < 0 {
        return true;
    }
    let wi = (idx as usize) >> 5;
    if wi >= words.len() {
        return true;
    }
    let bit = (idx as u32) & 31;
    (words[wi] & (1u32 << bit)) != 0
}

#[inline]
pub fn resolve_hit_body_index(hit_body_index: i32, num_instances: i32) -> Option<i32> {
    if hit_body_index < 0 {
        return None;
    }
    if hit_body_index >= HIT_BODY_OFFSET {
        let idx = hit_body_index - HIT_BODY_OFFSET;
        if idx >= 0 && idx < num_instances { Some(idx) } else { None }
    } else if hit_body_index < num_instances {
        Some(hit_body_index)
    } else {
        None
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FClusterNode {
    pub bound_min: [f32; 3],
    pub first_child: i32,
    pub bound_max: [f32; 3],
    pub last_child: i32,
    pub first_instance: i32,
    pub last_instance: i32,
}

/// Pure HISM `ClusterTree` AABB traversal calling `on_leaf(first_instance, last_instance)` for every
/// leaf overlapping `[local_min, local_max]`.
pub fn traverse_cluster_tree(
    nodes: &[FClusterNode],
    local_min: [f32; 3],
    local_max: [f32; 3],
    mut on_leaf: impl FnMut(i32, i32),
) {
    if nodes.is_empty() {
        return;
    }
    let mut stack = [0usize; 128];
    let mut sp = 1usize;
    stack[0] = 0;
    while sp > 0 {
        sp -= 1;
        let ni = stack[sp];
        if ni >= nodes.len() {
            continue;
        }
        let n = &nodes[ni];
        if !aabb_overlaps(n.bound_min, n.bound_max, local_min, local_max) {
            continue;
        }
        if n.first_child < 0 {
            on_leaf(n.first_instance, n.last_instance);
        } else {
            let fc = n.first_child as usize;
            let lc = (n.last_child as usize).min(nodes.len().saturating_sub(1));
            for c in fc..=lc {
                if sp < stack.len() {
                    stack[sp] = c;
                    sp += 1;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Live UE4 memory helpers
// ---------------------------------------------------------------------------

#[inline]
unsafe fn ue_free(ptr: usize) {
    let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    free_fn(ptr);
}

#[inline]
unsafe fn ism_get_world(ism: usize) -> usize {
    if ism < 0x10000 {
        return 0;
    }
    let vt = unsafe { *(ism as *const usize) };
    if vt < 0x10000 {
        return 0;
    }
    let f: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(*((vt + VOFF_GET_WORLD) as *const usize)) };
    f(ism)
}

#[inline]
unsafe fn read_comp_transform(comp: usize) -> Transform3 {
    unsafe {
        let q = *((comp + SCENE_COMP_QUAT) as *const [f32; 4]);
        let t = *((comp + SCENE_COMP_LOC) as *const [f32; 3]);
        let s = *((comp + COMP_SCALE3D_OFF) as *const [f32; 3]);
        Transform3 { rot: q, trans: t, scale: s }
    }
}

#[inline]
unsafe fn ism_is_visible(ism: usize, idx: i32) -> bool {
    let ignore_vis = (unsafe { *((ism + ISM_FLAGS_760) as *const u8) } & 0x04) != 0;
    if ignore_vis {
        return true;
    }
    let vis_data = unsafe { *((ism + ISM_INSTANCES_VISIBILITY) as *const usize) };
    let vis_num = unsafe { *((ism + ISM_INSTANCES_VISIBILITY + 8) as *const i32) };
    if vis_data < 0x10000 || vis_num <= 0 || vis_num > 4_000_000 {
        return true;
    }
    let words = unsafe { std::slice::from_raw_parts(vis_data as *const u32, vis_num as usize) };
    is_instance_visible_bits(false, words, idx)
}

#[inline]
unsafe fn ism_is_visibility_slot_present_and_visible(ism: usize, idx: i32) -> Option<bool> {
    if idx < -31 {
        return None;
    }
    let wi = idx >> 5;
    let vis_num = unsafe { *((ism + ISM_INSTANCES_VISIBILITY + 8) as *const i32) };
    if wi < 0 || wi >= vis_num {
        return None;
    }
    let ignore_vis = (unsafe { *((ism + ISM_FLAGS_760) as *const u8) } & 0x04) != 0;
    if ignore_vis {
        return Some(true);
    }
    let vis_data = unsafe { *((ism + ISM_INSTANCES_VISIBILITY) as *const usize) };
    if vis_data < 0x10000 {
        return None;
    }
    let word = unsafe { *((vis_data as *const u32).add(wi as usize)) };
    Some((word & (1u32 << ((idx as u32) & 31))) != 0)
}

fn class_is_a_cached(cls: usize, target: &[u8], cache: &mut HashMap<usize, bool>) -> bool {
    if cls < 0x10000 {
        return false;
    }
    if let Some(&v) = cache.get(&cls) {
        return v;
    }
    let mut cur = cls;
    let mut found = false;
    for _ in 0..32 {
        if cur < 0x10000 {
            break;
        }
        let name_idx = unsafe { *((cur + OBJ_NAME) as *const i32) };
        if fname_eq_ascii(name_idx, target) {
            found = true;
            break;
        }
        cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
    }
    cache.insert(cls, found);
    found
}

unsafe fn compute_ism_world_aabb(
    ism: usize,
    is_hism: bool,
    num_instances: i32,
    pad: f32,
) -> Option<([f32; 3], [f32; 3])> {
    let tf = unsafe { read_comp_transform(ism) };
    // Fast O(1) path for HISM: root cluster node bounds all instances in local space (40 B read, 0 ArkCas scan).
    if is_hism {
        let cluster_arr = unsafe { *((ism + HISM_CLUSTER_TREE_PTR) as *const usize) };
        if cluster_arr >= 0x10000 {
            let c_data = unsafe { *(cluster_arr as *const usize) };
            let c_num = unsafe { *((cluster_arr + 8) as *const i32) };
            if c_data >= 0x10000 && c_num > 0 && c_num <= 2_000_000 {
                let root = unsafe { &*(c_data as *const FClusterNode) };
                if root.bound_min[0].is_finite()
                    && root.bound_max[0].is_finite()
                    && root.bound_min[0] <= root.bound_max[0]
                {
                    return Some(transform_aabb(&tf, root.bound_min, root.bound_max, pad));
                }
            }
        }
    }
    // Fallback: compute exact AABB from PerInstanceSMData local origins.
    let data = unsafe { *((ism + ISM_PER_INSTANCE_DATA) as *const usize) };
    if data < 0x10000 || num_instances <= 0 || num_instances > 5_000_000 {
        return None;
    }
    let mut wmin = [f32::INFINITY; 3];
    let mut wmax = [f32::NEG_INFINITY; 3];
    for i in 0..(num_instances as usize) {
        let loc = unsafe { *((data + i * ISM_INSTANCE_ELEM_SIZE + 0x30) as *const [f32; 3]) };
        let w = transform_point(&tf, loc);
        for a in 0..3 {
            if w[a] < wmin[a] {
                wmin[a] = w[a];
            }
            if w[a] > wmax[a] {
                wmax[a] = w[a];
            }
        }
    }
    if !wmin[0].is_finite() {
        return None;
    }
    let p = pad.max(0.0);
    Some(([wmin[0] - p, wmin[1] - p, wmin[2] - p], [wmax[0] + p, wmax[1] + p, wmax[2] + p]))
}

fn grid_insert(grid: &mut HashMap<(i32, i32), Vec<usize>>, ism: usize, bounds: (i32, i32, i32, i32)) {
    let (cx0, cx1, cy0, cy1) = bounds;
    for cx in cx0..=cx1 {
        for cy in cy0..=cy1 {
            let v = grid.entry((cx, cy)).or_default();
            if !v.contains(&ism) {
                v.push(ism);
            }
        }
    }
}

fn grid_remove(grid: &mut HashMap<(i32, i32), Vec<usize>>, ism: usize, bounds: (i32, i32, i32, i32)) {
    let (cx0, cx1, cy0, cy1) = bounds;
    for cx in cx0..=cx1 {
        for cy in cy0..=cy1 {
            if let Some(v) = grid.get_mut(&(cx, cy)) {
                if let Some(pos) = v.iter().position(|&x| x == ism) {
                    v.swap_remove(pos);
                }
                if v.is_empty() {
                    grid.remove(&(cx, cy));
                }
            }
        }
    }
}

/// Checks if `ism` is registered lazy.
#[inline]
fn is_lazy_ism(ism: usize) -> bool {
    if ism < 0x10000 {
        return false;
    }
    let st = shared_state();
    if st.stat_lazy_isms.load(Ordering::Relaxed) == 0 {
        return false;
    }
    st.inner.lock().map(|g| g.isms.contains_key(&ism)).unwrap_or(false)
}

/// Looks up an already-materialized lazy element without constructing one.
fn get_materialized_only(ism: usize, idx: i32) -> usize {
    if ism < 0x10000 || idx < 0 {
        return 0;
    }
    let st = shared_state();
    st.inner.lock().ok().and_then(|g| g.materialized.get(&(ism, idx)).copied()).unwrap_or(0)
}

/// Returns the `FAttachedInstancedHarvestingElement*` for `(ism, idx)`:
/// - If `ism` is NOT lazy: reads `ism->InstanceAttachedComponents[idx]` directly if in bounds.
/// - If `ism` IS lazy: returns cached materialized element, or constructs it on demand via
///   the engine's own `ConstructAttachedComponent(ism, idx)` while keeping `InstanceAttachedComponents` empty.
pub unsafe fn get_or_materialize(ism: usize, idx: i32) -> usize {
    if ism < 0x10000 || idx < 0 {
        return 0;
    }
    // Fast path for non-lazy ISMs: check native InstanceAttachedComponents first.
    let native_num = unsafe { *((ism + ISM_INSTANCE_ATTACHED + 8) as *const i32) };
    if idx < native_num {
        let data = unsafe { *((ism + ISM_INSTANCE_ATTACHED) as *const usize) };
        if data >= 0x10000 {
            return unsafe { *((data + (idx as usize) * 8) as *const usize) };
        }
        return 0;
    }

    let st = shared_state();
    if st.stat_lazy_isms.load(Ordering::Relaxed) == 0 {
        return 0;
    }
    let (is_lazy, existing) = {
        let Ok(g) = st.inner.lock() else { return 0 };
        if !g.isms.contains_key(&ism) {
            (false, 0)
        } else {
            (true, g.materialized.get(&(ism, idx)).copied().unwrap_or(0))
        }
    };
    if !is_lazy {
        return 0;
    }
    if existing != 0 {
        return existing;
    }

    let per_inst_num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
    if idx >= per_inst_num {
        return 0;
    }
    let orig_addr = ISM_CONSTRUCT_ATTACHED_ORIG.load(Ordering::Acquire);
    if orig_addr < 0x10000 {
        return 0;
    }
    let orig_construct: extern "C" fn(usize, i32) = unsafe { std::mem::transmute(orig_addr) };

    // Call the engine's exact ConstructAttachedComponent(ism, idx) while suppressing InternalSimpleOctree insert.
    let prev_num = unsafe { *((ism + ISM_INSTANCE_ATTACHED + 8) as *const i32) };
    ALLOW_CONSTRUCT_ATTACHED.with(|c| c.set(true));
    SUPPRESS_OCTREE_INSERT.with(|c| c.set(true));
    orig_construct(ism, idx);
    SUPPRESS_OCTREE_INSERT.with(|c| c.set(false));
    ALLOW_CONSTRUCT_ATTACHED.with(|c| c.set(false));

    let new_num = unsafe { *((ism + ISM_INSTANCE_ATTACHED + 8) as *const i32) };
    if new_num <= prev_num {
        return 0;
    }
    let data = unsafe { *((ism + ISM_INSTANCE_ATTACHED) as *const usize) };
    if data < 0x10000 {
        return 0;
    }
    let elem = unsafe { *((data + ((new_num - 1) as usize) * 8) as *const usize) };
    // Restore InstanceAttachedComponents to empty so it holds 0 bytes and CleanUp never double-frees.
    unsafe {
        *((ism + ISM_INSTANCE_ATTACHED + 8) as *mut i32) = prev_num;
        if prev_num == 0 {
            ue_free(data);
            *((ism + ISM_INSTANCE_ATTACHED) as *mut usize) = 0;
            *((ism + ISM_INSTANCE_ATTACHED + 12) as *mut i32) = 0;
        }
    }
    if elem < 0x10000 {
        return 0;
    }
    // Clear bRegisteredInternalActorComponentOctree (bit 2) since we suppressed World->InternalSimpleOctree insert.
    unsafe {
        let f = *((elem + ELEM_FLAGS_6C) as *const u8);
        *((elem + ELEM_FLAGS_6C) as *mut u8) = f & !0x04;
    }

    let Ok(mut g) = st.inner.lock() else { return elem };
    if let Some(&race_elem) = g.materialized.get(&(ism, idx)) {
        // Unlikely on single game thread, but clean up duplicate safely.
        drop(g);
        unsafe {
            let vt = *(elem as *const usize);
            let cleanup: extern "C" fn(usize) = std::mem::transmute(*((vt + VOFF_ELEM_CLEANUP) as *const usize));
            cleanup(elem);
            ue_free(elem);
        }
        return race_elem;
    }
    g.materialized.insert((ism, idx), elem);
    if let Some(entry) = g.isms.get_mut(&ism) {
        entry.materialized_indices.push(idx);
    }
    st.stat_materialized_instances.fetch_add(1, Ordering::Relaxed);
    elem
}

/// Returns `PerInstanceSMData.Num` if `ism` is lazy, else `InstanceAttachedComponents.Num`.
extern "C" fn helper_effective_attached_num(ism: usize) -> i32 {
    if ism < 0x10000 {
        return 0;
    }
    let native_num = unsafe { *((ism + ISM_INSTANCE_ATTACHED + 8) as *const i32) };
    if native_num > 0 {
        return native_num;
    }
    if is_lazy_ism(ism) {
        return unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
    }
    0
}

extern "C" fn helper_get_or_materialize(ism: usize, idx: i32) -> usize {
    unsafe { get_or_materialize(ism, idx) }
}

// ---------------------------------------------------------------------------
// Core ISM / World hooks
// ---------------------------------------------------------------------------

extern "C" fn hook_ism_on_register(ism: usize) {
    let orig: extern "C" fn(usize) = unsafe { std::mem::transmute(ISM_ON_REGISTER_ORIG.load(Ordering::Relaxed)) };
    if !lazy_foliage_enabled() || ism < 0x10000 {
        orig(ism);
        return;
    }
    let cls = unsafe { *((ism + ISM_ATTACHED_COMP_CLASS) as *const usize) };
    let num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
    let attached_num = unsafe { *((ism + ISM_INSTANCE_ATTACHED + 8) as *const i32) };
    if cls < 0x10000 || num <= 0 || num > 5_000_000 || attached_num != 0 {
        orig(ism);
        return;
    }
    let st = shared_state();
    let (is_harvest, is_hism) = {
        let Ok(mut g) = st.inner.lock() else {
            orig(ism);
            return;
        };
        let is_h = class_is_a_cached(cls, b"PrimalHarvestingComponent", &mut g.is_harvest_cls_cache);
        let ism_cls = unsafe { *((ism + OBJ_CLASS) as *const usize) };
        let hism = class_is_a_cached(ism_cls, b"HierarchicalInstancedStaticMeshComponent", &mut g.is_hism_cls_cache);
        (is_h, hism)
    };
    if !is_harvest {
        orig(ism);
        return;
    }
    let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
    if cdo < 0x10000 {
        orig(ism);
        return;
    }
    let add_att = unsafe { *((cdo + HARVEST_ADD_ATTACH_NUM) as *const i32) };
    let add_att_dedi = unsafe { *((cdo + HARVEST_ADD_ATTACH_DEDI_NUM) as *const i32) };
    if add_att != 0 || add_att_dedi != 0 {
        // Rare harvesting component that spawns extra UActorComponents per instance: keep eager.
        orig(ism);
        return;
    }
    let world = unsafe { ism_get_world(ism) };
    if world < 0x10000 || (unsafe { *((world + 0x248) as *const u8) } & 8) != 0 {
        orig(ism);
        return;
    }

    // Temporarily clear AttachedComponentClass so OnRegister runs SetIsReplicated, bFromNonCriticalLevel,
    // MeshUnscaledBounds, and UStaticMeshComponent::OnRegister while skipping the 0..N ConstructAttachedComponent loop.
    unsafe { *((ism + ISM_ATTACHED_COMP_CLASS) as *mut usize) = 0 };
    orig(ism);
    unsafe { *((ism + ISM_ATTACHED_COMP_CLASS) as *mut usize) = cls };

    let use_octree = (unsafe { *((cdo + HARVEST_FLAGS_121) as *const u8) } & 0x22) == 0x22;
    let octree_radius = if use_octree {
        unsafe { *((cdo + HARVEST_USABLE_RADIUS) as *const f32) }.max(0.0)
    } else {
        0.0
    };
    let (world_min, world_max, grid_bounds) = if use_octree {
        if let Some((wmin, wmax)) = unsafe { compute_ism_world_aabb(ism, is_hism, num, octree_radius) } {
            (wmin, wmax, Some(cell_bounds_2d(wmin, wmax)))
        } else {
            ([0.0; 3], [0.0; 3], None)
        }
    } else {
        ([0.0; 3], [0.0; 3], None)
    };

    if let Ok(mut g) = st.inner.lock() {
        if let Some(old) = g.isms.remove(&ism)
            && let Some(gb) = old.grid_bounds
        {
            grid_remove(&mut g.grid, ism, gb);
        } else {
            st.stat_lazy_isms.fetch_add(1, Ordering::Relaxed);
            st.stat_deferred_instances.fetch_add(num as u64, Ordering::Relaxed);
            if use_octree {
                st.stat_octree_isms.fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some(gb) = grid_bounds {
            grid_insert(&mut g.grid, ism, gb);
        }
        g.isms.insert(
            ism,
            LazyIsmEntry {
                world,
                num_instances: num,
                is_hism,
                use_octree,
                octree_radius,
                world_min,
                world_max,
                grid_bounds,
                materialized_indices: Vec::new(),
            },
        );
    }
}

extern "C" fn hook_ism_construct_attached_comp(ism: usize, idx: i32) {
    if !ALLOW_CONSTRUCT_ATTACHED.with(|c| c.get()) && is_lazy_ism(ism) {
        return;
    }
    let orig: extern "C" fn(usize, i32) =
        unsafe { std::mem::transmute(ISM_CONSTRUCT_ATTACHED_ORIG.load(Ordering::Relaxed)) };
    orig(ism, idx);
}

extern "C" fn hook_ism_register_added_instance(ism: usize) {
    let orig: extern "C" fn(usize) = unsafe { std::mem::transmute(ISM_REGISTER_ADDED_ORIG.load(Ordering::Relaxed)) };
    orig(ism);
    if !is_lazy_ism(ism) {
        return;
    }
    let num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
    let st = shared_state();
    if let Ok(mut g) = st.inner.lock() {
        let ism_cls = unsafe { *((ism + OBJ_CLASS) as *const usize) };
        let is_hism = class_is_a_cached(ism_cls, b"HierarchicalInstancedStaticMeshComponent", &mut g.is_hism_cls_cache);
        let Some(entry) = g.isms.get(&ism).cloned() else { return };
        if entry.use_octree
            && let Some((wmin, wmax)) = unsafe { compute_ism_world_aabb(ism, is_hism, num, entry.octree_radius) }
        {
            if let Some(old_gb) = entry.grid_bounds {
                grid_remove(&mut g.grid, ism, old_gb);
            }
            let new_gb = cell_bounds_2d(wmin, wmax);
            grid_insert(&mut g.grid, ism, new_gb);
            if let Some(e) = g.isms.get_mut(&ism) {
                e.num_instances = num;
                e.world_min = wmin;
                e.world_max = wmax;
                e.grid_bounds = Some(new_gb);
            }
        } else if let Some(e) = g.isms.get_mut(&ism) {
            e.num_instances = num;
        }
    }
}

extern "C" fn hook_ism_cleanup_attached(ism: usize) {
    let orig: extern "C" fn(usize) = unsafe { std::mem::transmute(ISM_CLEANUP_ORIG.load(Ordering::Relaxed)) };
    orig(ism);
    if ism < 0x10000 {
        return;
    }
    let st = shared_state();
    if st.stat_lazy_isms.load(Ordering::Relaxed) == 0 {
        return;
    }
    let elems_to_free: Vec<usize> = {
        let Ok(mut g) = st.inner.lock() else { return };
        let Some(entry) = g.isms.remove(&ism) else { return };
        if let Some(gb) = entry.grid_bounds {
            grid_remove(&mut g.grid, ism, gb);
        }
        let mut out = Vec::with_capacity(entry.materialized_indices.len());
        for idx in entry.materialized_indices {
            if let Some(elem) = g.materialized.remove(&(ism, idx)) {
                out.push(elem);
            }
        }
        out
    };
    for elem in elems_to_free {
        if elem >= 0x10000 {
            unsafe {
                let vt = *(elem as *const usize);
                if vt >= 0x10000 {
                    let cleanup: extern "C" fn(usize) =
                        std::mem::transmute(*((vt + VOFF_ELEM_CLEANUP) as *const usize));
                    cleanup(elem);
                }
                ue_free(elem);
            }
            st.stat_cleanup_freed.fetch_add(1, Ordering::Relaxed);
        }
    }
}

extern "C" fn hook_world_update_simple_octree(world: usize, elem_simple: usize) {
    if SUPPRESS_OCTREE_INSERT.with(|c| c.get()) {
        return;
    }
    let orig: extern "C" fn(usize, usize) =
        unsafe { std::mem::transmute(WORLD_UPDATE_OCTREE_ORIG.load(Ordering::Relaxed)) };
    orig(world, elem_simple);
}

#[inline]
unsafe fn append_octree_out(out_elements: usize, elem_simple: usize) {
    let add_uninit: extern "C" fn(usize, i32) -> i32 = unsafe { std::mem::transmute(OCTREE_OUT_ADD_UNINIT) };
    let idx = add_uninit(out_elements, 1);
    let data = unsafe { *(out_elements as *const usize) };
    if data >= 0x10000 && idx >= 0 {
        unsafe { *((data + (idx as usize) * 8) as *mut usize) = elem_simple };
    }
}

extern "C" fn hook_world_overlap_simple_octree(
    world: usize,
    out_elements: usize,
    query_box: usize,
    mask: u32,
    b_append: u8,
) -> u8 {
    let orig: extern "C" fn(usize, usize, usize, u32, u8) -> u8 =
        unsafe { std::mem::transmute(WORLD_OVERLAP_OCTREE_ORIG.load(Ordering::Relaxed)) };
    let mut any = orig(world, out_elements, query_box, mask, b_append);
    if (mask & OCTREE_HARVEST_MASK) == 0 || query_box < 0x10000 || out_elements < 0x10000 {
        return any;
    }
    let st = shared_state();
    if st.stat_octree_isms.load(Ordering::Relaxed) == 0 {
        return any;
    }
    st.stat_octree_queries.fetch_add(1, Ordering::Relaxed);

    let q_center = unsafe { *(query_box as *const [f32; 3]) };
    let q_extent = unsafe { *((query_box + 0x10) as *const [f32; 3]) };
    let q_min = [q_center[0] - q_extent[0], q_center[1] - q_extent[1], q_center[2] - q_extent[2]];
    let q_max = [q_center[0] + q_extent[0], q_center[1] + q_extent[1], q_center[2] + q_extent[2]];
    let (cx0, cx1, cy0, cy1) = cell_bounds_2d(q_min, q_max);

    let mut candidates: Vec<(usize, f32, bool)> = Vec::new();
    {
        let Ok(g) = st.inner.lock() else { return any };
        let mut seen: HashSet<usize> = HashSet::new();
        for cx in cx0..=cx1 {
            for cy in cy0..=cy1 {
                let Some(bucket) = g.grid.get(&(cx, cy)) else { continue };
                for &ism in bucket {
                    if !seen.insert(ism) {
                        continue;
                    }
                    let Some(e) = g.isms.get(&ism) else { continue };
                    if e.world == world && e.use_octree && aabb_overlaps(e.world_min, e.world_max, q_min, q_max) {
                        candidates.push((ism, e.octree_radius, e.is_hism));
                    }
                }
            }
        }
    }

    if candidates.is_empty() {
        return any;
    }

    let mut hitting_pairs: Vec<(usize, i32)> = Vec::new();
    for (ism, radius, is_hism) in candidates {
        let flags = unsafe { *((ism + OBJ_FLAGS) as *const u32) };
        if (flags & INVALID_OBJ_FLAGS) != 0 {
            continue;
        }
        let inst_data = unsafe { *((ism + ISM_PER_INSTANCE_DATA) as *const usize) };
        let inst_num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
        if inst_data < 0x10000 || inst_num <= 0 || inst_num > 5_000_000 {
            continue;
        }
        let tf = unsafe { read_comp_transform(ism) };
        let exp_ext = [q_extent[0] + radius, q_extent[1] + radius, q_extent[2] + radius];

        // Try HISM O(log N) ClusterTree pruning when SortedInstances or SortedInstancesBulk matches PerInstanceSMData.
        let mut used_cluster = false;
        if is_hism {
            let cluster_arr = unsafe { *((ism + HISM_CLUSTER_TREE_PTR) as *const usize) };
            let sorted_ptr_num = unsafe {
                let d1 = *((ism + HISM_SORTED_INSTANCES) as *const usize);
                let n1 = *((ism + HISM_SORTED_INSTANCES + 8) as *const i32);
                if d1 >= 0x10000 && n1 == inst_num {
                    Some((d1 as *const i32, n1 as usize))
                } else {
                    let d2 = *((ism + HISM_SORTED_INSTANCES_BULK) as *const usize);
                    let n2 = *((ism + HISM_SORTED_INSTANCES_BULK + 8) as *const i32);
                    if d2 >= 0x10000 && n2 == inst_num {
                        Some((d2 as *const i32, n2 as usize))
                    } else {
                        None
                    }
                }
            };
            if cluster_arr >= 0x10000
                && let Some((sorted_ptr, sorted_len)) = sorted_ptr_num
            {
                let c_data = unsafe { *(cluster_arr as *const usize) };
                let c_num = unsafe { *((cluster_arr + 8) as *const i32) };
                if c_data >= 0x10000 && c_num > 0 && c_num <= 2_000_000 {
                    let nodes = unsafe { std::slice::from_raw_parts(c_data as *const FClusterNode, c_num as usize) };
                    let wmin_exp = [q_center[0] - exp_ext[0], q_center[1] - exp_ext[1], q_center[2] - exp_ext[2]];
                    let wmax_exp = [q_center[0] + exp_ext[0], q_center[1] + exp_ext[1], q_center[2] + exp_ext[2]];
                    let (lmin, lmax) = inverse_transform_aabb(&tf, wmin_exp, wmax_exp);
                    traverse_cluster_tree(nodes, lmin, lmax, |first, last| {
                        let s0 = first.max(0) as usize;
                        let s1 = (last.max(-1) as usize).min(sorted_len.saturating_sub(1));
                        if first <= last && s0 < sorted_len {
                            for k in s0..=s1 {
                                let idx = unsafe { *sorted_ptr.add(k) };
                                if idx >= 0 && idx < inst_num {
                                    let loc = unsafe {
                                        *((inst_data + (idx as usize) * ISM_INSTANCE_ELEM_SIZE + 0x30) as *const [f32; 3])
                                    };
                                    let wp = transform_point(&tf, loc);
                                    if point_within_expanded_box(wp, q_center, exp_ext) {
                                        hitting_pairs.push((ism, idx));
                                    }
                                }
                            }
                        }
                    });
                    used_cluster = true;
                    st.stat_cluster_traversals.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        if !used_cluster {
            st.stat_linear_scans.fetch_add(1, Ordering::Relaxed);
            for idx in 0..inst_num {
                let loc = unsafe { *((inst_data + (idx as usize) * ISM_INSTANCE_ELEM_SIZE + 0x30) as *const [f32; 3]) };
                let wp = transform_point(&tf, loc);
                if point_within_expanded_box(wp, q_center, exp_ext) {
                    hitting_pairs.push((ism, idx));
                }
            }
        }
    }

    for (ism, idx) in hitting_pairs {
        let elem = unsafe { get_or_materialize(ism, idx) };
        if elem >= 0x10000 {
            let e_flags = unsafe { *((elem + ELEM_FLAGS_6C) as *const u8) };
            let e_mask = unsafe { *((elem + ELEM_OCTREE_MASK) as *const u32) };
            if (e_flags & 0x02) != 0 && (e_mask & mask) != 0 {
                unsafe { append_octree_out(out_elements, elem + 8) };
                st.stat_octree_hits.fetch_add(1, Ordering::Relaxed);
                any = 1;
            }
        }
    }

    if unsafe { *((out_elements + 8) as *const i32) } > 0 { 1 } else { any }
}

// ---------------------------------------------------------------------------
// ISM interaction / lifecycle hooks
// ---------------------------------------------------------------------------

extern "C" fn hook_ism_get_hit_attached(hit: usize) -> usize {
    let orig: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(ISM_GET_HIT_ORIG.load(Ordering::Relaxed)) };
    let res = orig(hit);
    if res != 0 || hit < 0x10000 {
        return res;
    }
    let st = shared_state();
    if st.stat_lazy_isms.load(Ordering::Relaxed) == 0 {
        return 0;
    }
    // Check Hit.PhysMaterial_or_ItemPtr (+0x70) and resolve component via FHitResult::GetComponent.
    let item_ptr = unsafe { *((hit + 0x70) as *const usize) };
    if item_ptr < 0x10000 {
        return 0;
    }
    let get_comp: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(FHIT_RESULT_GET_COMPONENT) };
    let comp = get_comp(hit);
    if comp < 0x10000 || !is_lazy_ism(comp) {
        return 0;
    }
    let idx = unsafe { *(item_ptr as *const i32) };
    if idx < 0 {
        return 0;
    }
    unsafe { get_or_materialize(comp, idx) }
}

extern "C" fn hook_ism_receive_comp_damage(
    ism: usize,
    damage: f32,
    damage_event: usize,
    instigator: usize,
    causer: usize,
) {
    if !is_lazy_ism(ism) {
        let orig: extern "C" fn(usize, f32, usize, usize, usize) =
            unsafe { std::mem::transmute(ISM_RECEIVE_DAMAGE_ORIG.load(Ordering::Relaxed)) };
        orig(ism, damage, damage_event, instigator, causer);
        return;
    }
    if damage_event < 0x10000 {
        return;
    }
    let evt_vt = unsafe { *(damage_event as *const usize) };
    if evt_vt < 0x10000 {
        return;
    }
    let is_of_type: extern "C" fn(usize, i32) -> u8 = unsafe { std::mem::transmute(*((evt_vt + 8) as *const usize)) };
    let is_point = is_of_type(damage_event, 1) != 0;
    let body_idx = unsafe { *((damage_event + 0x10) as *const i32) };
    if !is_point && body_idx == -1 {
        return;
    }
    let get_owner: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(UACTOR_COMP_GET_OWNER) };
    let owner = get_owner(ism);
    if owner < 0x10000 {
        return;
    }
    let get_net_mode: extern "C" fn(usize) -> i32 = unsafe { std::mem::transmute(AACTOR_GET_NET_MODE) };
    if get_net_mode(owner) == 3 {
        let orig_dmg = unsafe { *((damage_event + 0x0c) as *const f32) };
        if orig_dmg != 0.0 {
            return;
        }
    }
    let idx = if body_idx != -1 {
        body_idx
    } else if is_point {
        let hit = damage_event + 0x30;
        let sentinel = unsafe { *(DAMAGE_EVENT_SENTINEL_F32 as *const f32) };
        let time_or_flag = unsafe { *((damage_event + 0x34) as *const f32) };
        if time_or_flag == sentinel {
            unsafe { *((hit + 0x54) as *const i32) }
        } else {
            let p = unsafe { *((hit + 0x70) as *const usize) };
            if p < 0x10000 {
                return;
            }
            unsafe { *(p as *const i32) }
        }
    } else {
        body_idx
    };
    if idx < 0 {
        return;
    }
    let elem = unsafe { get_or_materialize(ism, idx) };
    if elem >= 0x10000 {
        let vt = unsafe { *(elem as *const usize) };
        if vt >= 0x10000 {
            let f: extern "C" fn(usize, f32, usize, usize, usize) =
                unsafe { std::mem::transmute(*((vt + VOFF_ELEM_RECEIVE_DAMAGE) as *const usize)) };
            f(elem, damage, damage_event, instigator, causer);
        }
    }
}

extern "C" fn hook_ism_get_multi_use(ism: usize, pc: usize, entries: usize, hit_body_index: i32) {
    if !is_lazy_ism(ism) {
        let orig: extern "C" fn(usize, usize, usize, i32) =
            unsafe { std::mem::transmute(ISM_GET_MULTI_USE_ORIG.load(Ordering::Relaxed)) };
        orig(ism, pc, entries, hit_body_index);
        return;
    }
    let num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
    let Some(idx) = resolve_hit_body_index(hit_body_index, num) else { return };
    if !unsafe { ism_is_visible(ism, idx) } {
        return;
    }
    let elem = unsafe { get_or_materialize(ism, idx) };
    if elem >= 0x10000 {
        let vt = unsafe { *(elem as *const usize) };
        if vt >= 0x10000 {
            let f: extern "C" fn(usize, usize, usize, i32) =
                unsafe { std::mem::transmute(*((vt + VOFF_ELEM_GET_MULTI_USE) as *const usize)) };
            f(elem, pc, entries, hit_body_index);
        }
    }
}

extern "C" fn hook_ism_try_multi_use(ism: usize, pc: usize, use_index: i32, hit_body_index: i32) -> u8 {
    if !is_lazy_ism(ism) {
        let orig: extern "C" fn(usize, usize, i32, i32) -> u8 =
            unsafe { std::mem::transmute(ISM_TRY_MULTI_USE_ORIG.load(Ordering::Relaxed)) };
        return orig(ism, pc, use_index, hit_body_index);
    }
    let num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
    let Some(idx) = resolve_hit_body_index(hit_body_index, num) else { return 0 };
    if !unsafe { ism_is_visible(ism, idx) } {
        return 0;
    }
    let elem = unsafe { get_or_materialize(ism, idx) };
    if elem >= 0x10000 {
        let vt = unsafe { *(elem as *const usize) };
        if vt >= 0x10000 {
            let f: extern "C" fn(usize, usize, i32, i32) -> u8 =
                unsafe { std::mem::transmute(*((vt + VOFF_ELEM_TRY_MULTI_USE) as *const usize)) };
            let _ = f(elem, pc, use_index, hit_body_index);
        }
    }
    // Matches Linux `0x269b487: xor %eax,%eax; ret` verbatim.
    0
}

extern "C" fn hook_ism_deal_direct_damage(
    ism: usize,
    pc: usize,
    damage: f32,
    damage_type: usize,
    hit_body_index: i32,
) {
    if !is_lazy_ism(ism) {
        let orig: extern "C" fn(usize, usize, f32, usize, i32) =
            unsafe { std::mem::transmute(ISM_DEAL_DIRECT_DAMAGE_ORIG.load(Ordering::Relaxed)) };
        orig(ism, pc, damage, damage_type, hit_body_index);
        return;
    }
    let num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
    let Some(idx) = resolve_hit_body_index(hit_body_index, num) else { return };
    if !unsafe { ism_is_visible(ism, idx) } {
        return;
    }
    let elem = unsafe { get_or_materialize(ism, idx) };
    if elem >= 0x10000 {
        let vt = unsafe { *(elem as *const usize) };
        if vt >= 0x10000 {
            let f: extern "C" fn(usize, usize, f32, usize, i32) =
                unsafe { std::mem::transmute(*((vt + VOFF_ELEM_DEAL_DIRECT_DAMAGE) as *const usize)) };
            f(elem, pc, damage, damage_type, hit_body_index);
        }
    }
}

extern "C" fn hook_ism_loaded_from_save(ism: usize) {
    if !is_lazy_ism(ism) {
        let orig: extern "C" fn(usize) =
            unsafe { std::mem::transmute(ISM_LOADED_FROM_SAVE_ORIG.load(Ordering::Relaxed)) };
        orig(ism);
        return;
    }
    let vis_num = unsafe { *((ism + ISM_INSTANCES_VISIBILITY + 8) as *const i32) };
    if vis_num <= 0 {
        return;
    }
    unsafe {
        let f = *((ism + ISM_FLAGS_770) as *const u8);
        *((ism + ISM_FLAGS_770) as *mut u8) = f | 1;
    }
    let num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
    let ignore_vis = (unsafe { *((ism + ISM_FLAGS_760) as *const u8) } & 0x04) != 0;
    let vis_data = unsafe { *((ism + ISM_INSTANCES_VISIBILITY) as *const usize) };
    if !ignore_vis && vis_data >= 0x10000 && num > 0 && num <= 5_000_000 {
        let vt = unsafe { *(ism as *const usize) };
        let remove_inst: extern "C" fn(usize, i32, usize) =
            unsafe { std::mem::transmute(*((vt + VOFF_ISM_REMOVE_INSTANCE) as *const usize)) };
        let gm_static_cls: extern "C" fn(u32) -> usize = unsafe { std::mem::transmute(AGAMEMODE_STATIC_CLASS) };
        let is_a_fn: extern "C" fn(usize, usize) -> u8 = unsafe { std::mem::transmute(UOBJ_ISA_FN) };
        let words = unsafe { std::slice::from_raw_parts(vis_data as *const u32, vis_num as usize) };

        let mut i = num - 1;
        while i >= 0 {
            let wi = (i as usize) >> 5;
            if wi < words.len() && (words[wi] & (1u32 << ((i as u32) & 31))) == 0 {
                remove_inst(ism, i, FVECTOR_ZERO);
                let elem = unsafe { get_or_materialize(ism, i) };
                if elem >= 0x10000 {
                    let world = unsafe { ism_get_world(ism) };
                    if world >= 0x10000 {
                        let gm = unsafe { *((world + WORLD_AUTH_GAME_MODE) as *const usize) };
                        if gm >= 0x10000 {
                            let gm_cls = gm_static_cls(ENGINE_SCRIPT_STR as u32);
                            if gm_cls >= 0x10000 && is_a_fn(gm, gm_cls) != 0 {
                                let gm_vt = unsafe { *(gm as *const usize) };
                                if gm_vt >= 0x10000 {
                                    let on_hidden: extern "C" fn(usize, usize) = unsafe {
                                        std::mem::transmute(
                                            *((gm_vt + VOFF_GAMEMODE_SERVER_HIDDEN_FOLIAGE) as *const usize),
                                        )
                                    };
                                    on_hidden(gm, elem);
                                }
                            }
                        }
                    }
                }
            }
            i -= 1;
        }
    }
    unsafe {
        let f = *((ism + ISM_FLAGS_770) as *const u8);
        *((ism + ISM_FLAGS_770) as *mut u8) = f & !1;
    }
}

extern "C" fn hook_ism_multicast_hide(ism: usize, idx: i32, impulse_xy: f64, impulse_z: f32) {
    let lazy = is_lazy_ism(ism);
    let was_vis = lazy && matches!(unsafe { ism_is_visibility_slot_present_and_visible(ism, idx) }, Some(true));
    let orig: extern "C" fn(usize, i32, f64, f32) =
        unsafe { std::mem::transmute(ISM_MULTICAST_HIDE_ORIG.load(Ordering::Relaxed)) };
    orig(ism, idx, impulse_xy, impulse_z);
    if lazy && was_vis && idx >= 0 {
        let elem = unsafe { get_or_materialize(ism, idx) };
        if elem >= 0x10000 {
            let vt = unsafe { *(elem as *const usize) };
            if vt >= 0x10000 {
                let f: extern "C" fn(usize) = unsafe { std::mem::transmute(*((vt + VOFF_ELEM_HIDDEN) as *const usize)) };
                f(elem);
            }
        }
    }
}

extern "C" fn hook_ism_multicast_show(ism: usize, idx: i32) {
    let lazy = is_lazy_ism(ism);
    let was_hidden = lazy && matches!(unsafe { ism_is_visibility_slot_present_and_visible(ism, idx) }, Some(false));
    let orig: extern "C" fn(usize, i32) =
        unsafe { std::mem::transmute(ISM_MULTICAST_SHOW_ORIG.load(Ordering::Relaxed)) };
    orig(ism, idx);
    if lazy && was_hidden && idx >= 0 {
        let elem = get_materialized_only(ism, idx);
        if elem >= 0x10000 {
            let vt = unsafe { *(elem as *const usize) };
            if vt >= 0x10000 {
                let f: extern "C" fn(usize) = unsafe { std::mem::transmute(*((vt + VOFF_ELEM_SHOWN) as *const usize)) };
                f(elem);
            }
        }
    }
}

extern "C" fn hook_ism_multicast_show_many(ism: usize, indices_arr: usize, mark_dirty: u8) {
    let lazy = is_lazy_ism(ism);
    let mut to_notify: Vec<usize> = Vec::new();
    if lazy && indices_arr >= 0x10000 {
        let data = unsafe { *(indices_arr as *const usize) };
        let num = unsafe { *((indices_arr + 8) as *const i32) };
        if data >= 0x10000 && num > 0 && num <= 1_000_000 {
            for k in 0..(num as usize) {
                let idx = unsafe { *((data + k * 4) as *const i32) };
                if idx >= 0 && unsafe { ism_is_visibility_slot_present_and_visible(ism, idx) } == Some(false) {
                    let elem = get_materialized_only(ism, idx);
                    if elem >= 0x10000 {
                        to_notify.push(elem);
                    }
                }
            }
        }
    }
    let orig: extern "C" fn(usize, usize, u8) =
        unsafe { std::mem::transmute(ISM_MULTICAST_SHOW_MANY_ORIG.load(Ordering::Relaxed)) };
    orig(ism, indices_arr, mark_dirty);
    for elem in to_notify {
        let vt = unsafe { *(elem as *const usize) };
        if vt >= 0x10000 {
            let f: extern "C" fn(usize) = unsafe { std::mem::transmute(*((vt + VOFF_ELEM_SHOWN) as *const usize)) };
            f(elem);
        }
    }
}

extern "C" fn hook_victory_get_harvest_from_body(ism: usize, hit_body_index: i32) -> usize {
    if !is_lazy_ism(ism) {
        let orig: extern "C" fn(usize, i32) -> usize =
            unsafe { std::mem::transmute(VICTORY_GET_HARVEST_ORIG.load(Ordering::Relaxed)) };
        return orig(ism, hit_body_index);
    }
    let cls = unsafe { *((ism + ISM_ATTACHED_COMP_CLASS) as *const usize) };
    if cls < 0x10000 {
        return 0;
    }
    let ac_cls_fn: extern "C" fn(u32) -> usize = unsafe { std::mem::transmute(UACTOR_COMP_STATIC_CLASS) };
    let ac_cls = ac_cls_fn(ENGINE_SCRIPT_STR as u32);
    let mut cur = cls;
    let mut is_ac = false;
    while cur >= 0x10000 {
        if cur == ac_cls {
            is_ac = true;
            break;
        }
        cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
    }
    if !is_ac {
        return 0;
    }
    let num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
    let Some(idx) = resolve_hit_body_index(hit_body_index, num) else { return 0 };
    if !unsafe { ism_is_visible(ism, idx) } {
        return 0;
    }
    // Fast path: if ReferencedAttachedComponentObjects already has the shared parent component, return it with 0 alloc!
    let ref_data = unsafe { *((ism + ISM_REFERENCED_ATTACHED_OBJS) as *const usize) };
    let ref_num = unsafe { *((ism + ISM_REFERENCED_ATTACHED_OBJS + 8) as *const i32) };
    if ref_data >= 0x10000 && ref_num > 0 {
        let parent = unsafe { *(ref_data as *const usize) };
        if parent >= 0x10000 {
            return parent;
        }
    }
    let elem = unsafe { get_or_materialize(ism, idx) };
    if elem >= 0x10000 {
        unsafe { *((elem + ELEM_PARENT_HARVEST) as *const usize) }
    } else {
        0
    }
}

extern "C" fn hook_grappled_should_tether_break(this: usize, tether: usize, owner_char: usize, dist_delta: f32) -> u8 {
    if tether >= 0x10000 && owner_char >= 0x10000 {
        let comp = unsafe { *((tether + 0x60) as *const usize) };
        let idx = unsafe { *((tether + 0x68) as *const i32) };
        if comp >= 0x10000 && idx >= 0 && is_lazy_ism(comp) {
            let ism_cls_fn: extern "C" fn(u32) -> usize = unsafe { std::mem::transmute(UISM_STATIC_CLASS) };
            let is_a_fn: extern "C" fn(usize, usize) -> u8 = unsafe { std::mem::transmute(UOBJ_ISA_FN) };
            let ism_cls = ism_cls_fn(ENGINE_SCRIPT_STR as u32);
            if ism_cls >= 0x10000 && is_a_fn(comp, ism_cls) != 0 {
                if !unsafe { ism_is_visible(comp, idx) } {
                    return 1;
                }
            }
        }
    }
    let orig: extern "C" fn(usize, usize, usize, f32) -> u8 =
        unsafe { std::mem::transmute(GRAPPLED_SHOULD_BREAK_ORIG.load(Ordering::Relaxed)) };
    orig(this, tether, owner_char, dist_delta)
}

// ---------------------------------------------------------------------------
// 5 verified Linux external mid-function `InstanceAttachedComponents` stubs
// ---------------------------------------------------------------------------

const WILD_HARVEST_LOAD_RESUME: usize = 0xaf4986;
const WILD_HARVEST_BOUNDS_OK: usize = 0xaf4af5;
const WILD_HARVEST_BOUNDS_FAIL: usize = 0xaf4b70;
const OVERRIDE_WANDER_RESUME: usize = 0xaf553b;
const OVERRIDE_WANDER_SKIP: usize = 0xaf5640;
const SERVER_SEARCH_RESUME: usize = 0x12ae43e;
const SERVER_SEARCH_SKIP: usize = 0x12ae450;
const FORCE_REPOP_BOUNDS_OK: usize = 0xe7c09d;
const FORCE_REPOP_BOUNDS_SKIP: usize = 0xe7c0db;
const FORCE_REPOP_LOAD_OK: usize = 0xe7bfb4;
const FORCE_REPOP_LOAD_SKIP: usize = 0xe7c0db;

// 1. CheckForWildAmbientHarvesting @ 0xaf4978: r15 = ism, eax = idx -> rbx = elem, test rbx, rbx -> 0xaf4986
// 2. CheckForWildAmbientHarvesting @ 0xaf4ae6: r14 = ism, eax = idx -> ok 0xaf4af5 / fail 0xaf4b70
// 3. OverrideRandomWanderLocation  @ 0xaf5523: r14 = ism, eax = idx -> rbx = elem (0 -> 0xaf5640, non-0 -> 0xaf553b)
// 4. ServerSearchFoliage           @ 0x12ae42a: rbx = ism, r12d = idx -> rsi = elem (0 -> 0x12ae450, non-0 -> 0x12ae43e)
// 5. ForceRepopulateAllHarvest     @ 0xe7c08e: rbx = ism, rcx = idx -> eax = eff_num (invalid -> 0xe7c0db, valid -> 0xe7c09d)
// 6. ForceRepopulateAllHarvest     @ 0xe7bf98: rbx = ism, rcx = idx, eax = eff_num -> r13 = elem (0 -> 0xe7c0db, non-0 -> 0xe7bfb4)
#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    // --- Stub 1: CheckForWildAmbientHarvesting load elem ---
    ".globl arkfix_fol_wild_load",
    ".hidden arkfix_fol_wild_load",
    ".type arkfix_fol_wild_load, @function",
    "arkfix_fol_wild_load:",
    "lea rsp, [rsp - 128]",
    "push rax",
    "push rcx",
    "push rdx",
    "push rsi",
    "push rdi",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "push rbp",
    "mov rbp, rsp",
    "and rsp, -16",
    "mov rdi, r15",
    "mov esi, eax",
    "call {get_elem}@PLT",
    "mov rbx, rax",
    "mov rsp, rbp",
    "pop rbp",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rdi",
    "pop rsi",
    "pop rdx",
    "pop rcx",
    "pop rax",
    "lea rsp, [rsp + 128]",
    "test rbx, rbx",
    "jmp qword ptr [rip + 10f]",
    ".p2align 3",
    "10: .quad {wild_load_resume}",

    // --- Stub 2: CheckForWildAmbientHarvesting bounds check ---
    ".globl arkfix_fol_wild_bounds",
    ".hidden arkfix_fol_wild_bounds",
    ".type arkfix_fol_wild_bounds, @function",
    "arkfix_fol_wild_bounds:",
    "test eax, eax",
    "js 21f",
    "lea rsp, [rsp - 128]",
    "push rax",
    "push rcx",
    "push rdx",
    "push rsi",
    "push rdi",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "push rbp",
    "mov rbp, rsp",
    "and rsp, -16",
    "mov rdi, r14",
    "call {eff_num}@PLT",
    "mov r11d, eax",
    "mov rsp, rbp",
    "pop rbp",
    "mov ecx, r11d",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rdi",
    "pop rsi",
    "pop rdx",
    "add rsp, 8", // skip saved rcx, keep eff_num in ecx
    "pop rax",
    "lea rsp, [rsp + 128]",
    "cmp eax, ecx",
    "jge 21f",
    "jmp qword ptr [rip + 22f]",
    "21: jmp qword ptr [rip + 23f]",
    ".p2align 3",
    "22: .quad {wild_bounds_ok}",
    "23: .quad {wild_bounds_fail}",

    // --- Stub 3: OverrideRandomWanderLocation load elem ---
    ".globl arkfix_fol_wander_load",
    ".hidden arkfix_fol_wander_load",
    ".type arkfix_fol_wander_load, @function",
    "arkfix_fol_wander_load:",
    "lea rsp, [rsp - 128]",
    "push rax",
    "push rcx",
    "push rdx",
    "push rsi",
    "push rdi",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "push rbp",
    "mov rbp, rsp",
    "and rsp, -16",
    "mov rdi, r14",
    "mov esi, eax",
    "call {get_elem}@PLT",
    "mov rbx, rax",
    "mov rsp, rbp",
    "pop rbp",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rdi",
    "pop rsi",
    "pop rdx",
    "pop rcx",
    "pop rax",
    "lea rsp, [rsp + 128]",
    "test rbx, rbx",
    "jz 31f",
    "jmp qword ptr [rip + 32f]",
    "31: jmp qword ptr [rip + 33f]",
    ".p2align 3",
    "32: .quad {wander_resume}",
    "33: .quad {wander_skip}",

    // --- Stub 4: ServerSearchFoliage load elem ---
    ".globl arkfix_fol_search_load",
    ".hidden arkfix_fol_search_load",
    ".type arkfix_fol_search_load, @function",
    "arkfix_fol_search_load:",
    "lea rsp, [rsp - 128]",
    "push rax",
    "push rcx",
    "push rdx",
    "push rdi",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "push rbp",
    "mov rbp, rsp",
    "and rsp, -16",
    "mov rdi, rbx",
    "mov esi, r12d",
    "call {get_elem}@PLT",
    "mov rsi, rax",
    "mov rsp, rbp",
    "pop rbp",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rdi",
    "pop rdx",
    "pop rcx",
    "pop rax",
    "lea rsp, [rsp + 128]",
    "test rsi, rsi",
    "jz 41f",
    "jmp qword ptr [rip + 42f]",
    "41: jmp qword ptr [rip + 43f]",
    ".p2align 3",
    "42: .quad {search_resume}",
    "43: .quad {search_skip}",

    // --- Stub 5: ForceRepopulateAllHarvestElements bounds check ---
    ".globl arkfix_fol_repop_bounds",
    ".hidden arkfix_fol_repop_bounds",
    ".type arkfix_fol_repop_bounds, @function",
    "arkfix_fol_repop_bounds:",
    "test rcx, rcx",
    "js 51f",
    "lea rsp, [rsp - 128]",
    "push rcx",
    "push rdx",
    "push rsi",
    "push rdi",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "push rbp",
    "mov rbp, rsp",
    "and rsp, -16",
    "mov rdi, rbx",
    "call {eff_num}@PLT",
    "mov rsp, rbp",
    "pop rbp",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rdi",
    "pop rsi",
    "pop rdx",
    "pop rcx",
    "lea rsp, [rsp + 128]",
    "cmp eax, ecx",
    "jle 51f",
    "jmp qword ptr [rip + 52f]",
    "51: jmp qword ptr [rip + 53f]",
    ".p2align 3",
    "52: .quad {repop_bounds_ok}",
    "53: .quad {repop_bounds_skip}",

    // --- Stub 6: ForceRepopulateAllHarvestElements load elem ---
    ".globl arkfix_fol_repop_load",
    ".hidden arkfix_fol_repop_load",
    ".type arkfix_fol_repop_load, @function",
    "arkfix_fol_repop_load:",
    "test rcx, rcx",
    "js 61f",
    "cmp eax, ecx",
    "jle 61f",
    "lea rsp, [rsp - 128]",
    "push rax",
    "push rcx",
    "push rdx",
    "push rsi",
    "push rdi",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "push rbp",
    "mov rbp, rsp",
    "and rsp, -16",
    "mov rdi, rbx",
    "mov esi, ecx",
    "call {get_elem}@PLT",
    "mov r13, rax",
    "mov rsp, rbp",
    "pop rbp",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rdi",
    "pop rsi",
    "pop rdx",
    "pop rcx",
    "pop rax",
    "lea rsp, [rsp + 128]",
    "test r13, r13",
    "jz 61f",
    "jmp qword ptr [rip + 62f]",
    "61: jmp qword ptr [rip + 63f]",
    ".p2align 3",
    "62: .quad {repop_load_ok}",
    "63: .quad {repop_load_skip}",

    get_elem = sym helper_get_or_materialize,
    eff_num = sym helper_effective_attached_num,
    wild_load_resume = const WILD_HARVEST_LOAD_RESUME,
    wild_bounds_ok = const WILD_HARVEST_BOUNDS_OK,
    wild_bounds_fail = const WILD_HARVEST_BOUNDS_FAIL,
    wander_resume = const OVERRIDE_WANDER_RESUME,
    wander_skip = const OVERRIDE_WANDER_SKIP,
    search_resume = const SERVER_SEARCH_RESUME,
    search_skip = const SERVER_SEARCH_SKIP,
    repop_bounds_ok = const FORCE_REPOP_BOUNDS_OK,
    repop_bounds_skip = const FORCE_REPOP_BOUNDS_SKIP,
    repop_load_ok = const FORCE_REPOP_LOAD_OK,
    repop_load_skip = const FORCE_REPOP_LOAD_SKIP,
);

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn arkfix_fol_wild_load();
    fn arkfix_fol_wild_bounds();
    fn arkfix_fol_wander_load();
    fn arkfix_fol_search_load();
    fn arkfix_fol_repop_bounds();
    fn arkfix_fol_repop_load();
}

/// Self-check comparing our HISM/grid spatial query against brute-force `PerInstanceSMData` scan
/// over up to `sample_isms` octree-enabled lazy ISMs (verifies 0 false negatives, read-only).
pub unsafe fn self_check_spatial_index(sample_isms: usize) -> (u64, u64) {
    let st = shared_state();
    let samples: Vec<(usize, usize, f32, bool)> = {
        let Ok(g) = st.inner.lock() else { return (0, 0) };
        let mut out = Vec::new();
        for (&ism, e) in &g.isms {
            if !e.use_octree || e.num_instances <= 0 {
                continue;
            }
            out.push((ism, e.world, e.octree_radius, e.is_hism));
            if out.len() >= sample_isms {
                break;
            }
        }
        out
    };
    let mut checked = 0u64;
    let mut mismatches = 0u64;
    for (ism, _world, radius, is_hism) in samples {
        let inst_data = unsafe { *((ism + ISM_PER_INSTANCE_DATA) as *const usize) };
        let inst_num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
        if inst_data < 0x10000 || inst_num <= 0 || inst_num > 5_000_000 {
            continue;
        }
        let tf = unsafe { read_comp_transform(ism) };
        let probe_idx = inst_num / 2;
        let loc = unsafe { *((inst_data + (probe_idx as usize) * ISM_INSTANCE_ELEM_SIZE + 0x30) as *const [f32; 3]) };
        let q_center = transform_point(&tf, loc);
        let q_extent = [250.0f32, 250.0f32, 250.0f32];
        let exp_ext = [q_extent[0] + radius, q_extent[1] + radius, q_extent[2] + radius];
        // Verify grid contains this ISM for q_center.
        let (cx0, cx1, cy0, cy1) = cell_bounds_2d(
            [q_center[0] - q_extent[0], q_center[1] - q_extent[1], q_center[2] - q_extent[2]],
            [q_center[0] + q_extent[0], q_center[1] + q_extent[1], q_center[2] + q_extent[2]],
        );
        let in_grid = st
            .inner
            .lock()
            .map(|g| {
                (cx0..=cx1).any(|cx| {
                    (cy0..=cy1).any(|cy| g.grid.get(&(cx, cy)).is_some_and(|v| v.contains(&ism)))
                })
            })
            .unwrap_or(false);
        checked += 1;
        if !in_grid {
            mismatches += 1;
            continue;
        }
        // If HISM ClusterTree is active, verify ClusterTree traversal finds probe_idx too.
        if is_hism {
            let cluster_arr = unsafe { *((ism + HISM_CLUSTER_TREE_PTR) as *const usize) };
            let sorted_ptr = unsafe {
                let d1 = *((ism + HISM_SORTED_INSTANCES) as *const usize);
                let n1 = *((ism + HISM_SORTED_INSTANCES + 8) as *const i32);
                if d1 >= 0x10000 && n1 == inst_num {
                    Some((d1 as *const i32, n1 as usize))
                } else {
                    let d2 = *((ism + HISM_SORTED_INSTANCES_BULK) as *const usize);
                    let n2 = *((ism + HISM_SORTED_INSTANCES_BULK + 8) as *const i32);
                    if d2 >= 0x10000 && n2 == inst_num { Some((d2 as *const i32, n2 as usize)) } else { None }
                }
            };
            if cluster_arr >= 0x10000
                && let Some((sp, sl)) = sorted_ptr
            {
                let c_data = unsafe { *(cluster_arr as *const usize) };
                let c_num = unsafe { *((cluster_arr + 8) as *const i32) };
                if c_data >= 0x10000 && c_num > 0 && c_num <= 2_000_000 {
                    let nodes = unsafe { std::slice::from_raw_parts(c_data as *const FClusterNode, c_num as usize) };
                    let wmin_exp = [q_center[0] - exp_ext[0], q_center[1] - exp_ext[1], q_center[2] - exp_ext[2]];
                    let wmax_exp = [q_center[0] + exp_ext[0], q_center[1] + exp_ext[1], q_center[2] + exp_ext[2]];
                    let (lmin, lmax) = inverse_transform_aabb(&tf, wmin_exp, wmax_exp);
                    let mut found_probe = false;
                    traverse_cluster_tree(nodes, lmin, lmax, |first, last| {
                        let s0 = first.max(0) as usize;
                        let s1 = (last.max(-1) as usize).min(sl.saturating_sub(1));
                        if first <= last && s0 < sl {
                            for k in s0..=s1 {
                                if unsafe { *sp.add(k) } == probe_idx {
                                    found_probe = true;
                                }
                            }
                        }
                    });
                    if !found_probe {
                        mismatches += 1;
                    }
                }
            }
        }
    }
    (checked, mismatches)
}

pub fn activate() -> u32 {
    let _ = shared_state();
    let mut ok = 0u32;
    let specs: &[(&str, usize, &[u8], usize, &AtomicUsize)] = &[
        (
            "UInstancedStaticMeshComponent::OnRegister defers harvesting element creation",
            ISM_ON_REGISTER,
            ISM_ON_REGISTER_PROLOGUE,
            hook_ism_on_register as *const () as usize,
            &ISM_ON_REGISTER_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::ConstructAttachedComponent lazy gate",
            ISM_CONSTRUCT_ATTACHED_COMP,
            ISM_CONSTRUCT_ATTACHED_COMP_PROLOGUE,
            hook_ism_construct_attached_comp as *const () as usize,
            &ISM_CONSTRUCT_ATTACHED_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::RegisterAddedInstance lazy bounds refresh",
            ISM_REGISTER_ADDED_INSTANCE,
            ISM_REGISTER_ADDED_INSTANCE_PROLOGUE,
            hook_ism_register_added_instance as *const () as usize,
            &ISM_REGISTER_ADDED_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::CleanUpInstanceAttachedComponents lazy teardown",
            ISM_CLEANUP_ATTACHED_COMPS,
            ISM_CLEANUP_ATTACHED_COMPS_PROLOGUE,
            hook_ism_cleanup_attached as *const () as usize,
            &ISM_CLEANUP_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::GetHitInstanceAttachedComponent lazy materialize",
            ISM_GET_HIT_ATTACHED_COMP,
            ISM_GET_HIT_ATTACHED_COMP_PROLOGUE,
            hook_ism_get_hit_attached as *const () as usize,
            &ISM_GET_HIT_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::ReceiveComponentDamage lazy materialize",
            ISM_RECEIVE_COMP_DAMAGE,
            ISM_RECEIVE_COMP_DAMAGE_PROLOGUE,
            hook_ism_receive_comp_damage as *const () as usize,
            &ISM_RECEIVE_DAMAGE_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::GetMultiUseEntries lazy materialize",
            ISM_GET_MULTI_USE_ENTRIES,
            ISM_GET_MULTI_USE_ENTRIES_PROLOGUE,
            hook_ism_get_multi_use as *const () as usize,
            &ISM_GET_MULTI_USE_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::TryMultiUse lazy materialize",
            ISM_TRY_MULTI_USE,
            ISM_TRY_MULTI_USE_PROLOGUE,
            hook_ism_try_multi_use as *const () as usize,
            &ISM_TRY_MULTI_USE_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::DealDirectDamage lazy materialize",
            ISM_DEAL_DIRECT_DAMAGE,
            ISM_DEAL_DIRECT_DAMAGE_PROLOGUE,
            hook_ism_deal_direct_damage as *const () as usize,
            &ISM_DEAL_DIRECT_DAMAGE_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::LoadedComponentFromSaveGame lazy hidden-only materialize",
            ISM_LOADED_FROM_SAVE,
            ISM_LOADED_FROM_SAVE_PROLOGUE,
            hook_ism_loaded_from_save as *const () as usize,
            &ISM_LOADED_FROM_SAVE_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::MulticastHideInstance lazy materialize",
            ISM_MULTICAST_HIDE,
            ISM_MULTICAST_HIDE_PROLOGUE,
            hook_ism_multicast_hide as *const () as usize,
            &ISM_MULTICAST_HIDE_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::MulticastShowInstance lazy notify",
            ISM_MULTICAST_SHOW,
            ISM_MULTICAST_SHOW_PROLOGUE,
            hook_ism_multicast_show as *const () as usize,
            &ISM_MULTICAST_SHOW_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::MulticastShowInstances lazy notify",
            ISM_MULTICAST_SHOW_MANY,
            ISM_MULTICAST_SHOW_MANY_PROLOGUE,
            hook_ism_multicast_show_many as *const () as usize,
            &ISM_MULTICAST_SHOW_MANY_ORIG,
        ),
        (
            "UWorld::UpdateInternalSimpleOctreeTransform suppress during lazy materialize",
            WORLD_UPDATE_SIMPLE_OCTREE,
            WORLD_UPDATE_SIMPLE_OCTREE_PROLOGUE,
            hook_world_update_simple_octree as *const () as usize,
            &WORLD_UPDATE_OCTREE_ORIG,
        ),
        (
            "UWorld::OverlapMultiInternalSimpleOctree on-demand spatial grid + HISM query",
            WORLD_OVERLAP_SIMPLE_OCTREE,
            WORLD_OVERLAP_SIMPLE_OCTREE_PROLOGUE,
            hook_world_overlap_simple_octree as *const () as usize,
            &WORLD_OVERLAP_OCTREE_ORIG,
        ),
        (
            "UVictoryCore::GetHarvestingComponentFromHitBodyIndex lazy zero-alloc parent",
            VICTORY_GET_HARVEST_FROM_BODY,
            VICTORY_GET_HARVEST_FROM_BODY_PROLOGUE,
            hook_victory_get_harvest_from_body as *const () as usize,
            &VICTORY_GET_HARVEST_ORIG,
        ),
        (
            "APrimalBuff_Grappled::ShouldTetherBreak lazy visibility check",
            GRAPPLED_SHOULD_TETHER_BREAK,
            GRAPPLED_SHOULD_TETHER_BREAK_PROLOGUE,
            hook_grappled_should_tether_break as *const () as usize,
            &GRAPPLED_SHOULD_BREAK_ORIG,
        ),
    ];
    for &(name, addr, prologue, replacement, orig) in specs {
        match unsafe { attach_hook(addr, &Prologue(prologue), replacement, orig) } {
            Ok(()) => ok += 1,
            Err(e) => eprintln!("arkfix: foliage skipped \"{name}\": {e}"),
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        let replace_specs: &[(&str, usize, &[u8], usize)] = &[
            ("CheckForWildAmbientHarvesting load", WILD_HARVEST_LOAD_SITE, &WILD_HARVEST_LOAD_BYTES, arkfix_fol_wild_load as *const () as usize),
            ("CheckForWildAmbientHarvesting bounds", WILD_HARVEST_BOUNDS_SITE, &WILD_HARVEST_BOUNDS_BYTES, arkfix_fol_wild_bounds as *const () as usize),
            ("OverrideRandomWanderLocation load", OVERRIDE_WANDER_LOAD_SITE, &OVERRIDE_WANDER_LOAD_BYTES, arkfix_fol_wander_load as *const () as usize),
            ("ServerSearchFoliage load", SERVER_SEARCH_FOLIAGE_LOAD_SITE, &SERVER_SEARCH_FOLIAGE_LOAD_BYTES, arkfix_fol_search_load as *const () as usize),
            ("ForceRepopulateAllHarvest bounds", FORCE_REPOP_BOUNDS_SITE, &FORCE_REPOP_BOUNDS_BYTES, arkfix_fol_repop_bounds as *const () as usize),
            ("ForceRepopulateAllHarvest load", FORCE_REPOP_LOAD_SITE, &FORCE_REPOP_LOAD_BYTES, arkfix_fol_repop_load as *const () as usize),
        ];
        for &(name, addr, expected, replacement) in replace_specs {
            match unsafe { attach_hook_replace(addr, expected, replacement) } {
                Ok(()) => ok += 1,
                Err(e) => eprintln!("arkfix: foliage replace skipped \"{name}\": {e}"),
            }
        }
    }
    eprintln!("arkfix: ram/foliage lazy harvesting active ({ok} hooks)");
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transform_and_inverse_aabb_roundtrip_with_rotation_and_scale() {
        let angle = std::f32::consts::FRAC_PI_4;
        let tf = Transform3 {
            rot: [0.0, 0.0, (angle * 0.5).sin(), (angle * 0.5).cos()],
            trans: [1200.0, -3400.0, 500.0],
            scale: [2.0, 1.5, 0.75],
        };
        let p = [10.0, -25.0, 40.0];
        let w = transform_point(&tf, p);
        let back = inverse_transform_point(&tf, w);
        for a in 0..3 {
            assert!((back[a] - p[a]).abs() < 1e-3, "axis {a}: got {} expected {}", back[a], p[a]);
        }
        // Any world box containing w must map to a local AABB containing p.
        let (lmin, lmax) = inverse_transform_aabb(&tf, [w[0] - 50.0, w[1] - 50.0, w[2] - 50.0], [w[0] + 50.0, w[1] + 50.0, w[2] + 50.0]);
        for a in 0..3 {
            assert!(p[a] >= lmin[a] && p[a] <= lmax[a], "local aabb missed point on axis {a}");
        }
    }

    #[test]
    fn cluster_tree_traversal_prunes_and_finds_overlapping_leaves() {
        let nodes = vec![
            FClusterNode {
                bound_min: [0.0, 0.0, 0.0],
                first_child: 1,
                bound_max: [1000.0, 1000.0, 100.0],
                last_child: 2,
                first_instance: 0,
                last_instance: 9,
            },
            FClusterNode {
                bound_min: [0.0, 0.0, 0.0],
                first_child: -1,
                bound_max: [400.0, 400.0, 100.0],
                last_child: -1,
                first_instance: 0,
                last_instance: 4,
            },
            FClusterNode {
                bound_min: [600.0, 600.0, 0.0],
                first_child: -1,
                bound_max: [1000.0, 1000.0, 100.0],
                last_child: -1,
                first_instance: 5,
                last_instance: 9,
            },
        ];
        let mut ranges = Vec::new();
        traverse_cluster_tree(&nodes, [650.0, 650.0, 0.0], [700.0, 700.0, 50.0], |a, b| ranges.push((a, b)));
        assert_eq!(ranges, vec![(5, 9)]);

        ranges.clear();
        traverse_cluster_tree(&nodes, [450.0, 450.0, 0.0], [550.0, 550.0, 50.0], |a, b| ranges.push((a, b)));
        assert!(ranges.is_empty());
    }

    #[test]
    fn visibility_bits_and_hit_body_index_match_engine_rules() {
        assert_eq!(resolve_hit_body_index(5, 10), Some(5));
        assert_eq!(resolve_hit_body_index(1_000_005, 10), Some(5));
        assert_eq!(resolve_hit_body_index(1_000_010, 10), None);
        assert_eq!(resolve_hit_body_index(-1, 10), None);
        assert_eq!(resolve_hit_body_index(10, 10), None);

        let words = [0b1010_0101u32, 0xffff_fffeu32];
        assert!(is_instance_visible_bits(false, &words, 0));
        assert!(!is_instance_visible_bits(false, &words, 1));
        assert!(is_instance_visible_bits(false, &words, 2));
        assert!(!is_instance_visible_bits(false, &words, 32));
        assert!(is_instance_visible_bits(false, &words, 33));
        assert!(is_instance_visible_bits(false, &words, 999)); // out of range defaults visible
        assert!(is_instance_visible_bits(true, &words, 1)); // bIgnoreVisibilityCheck
    }

    #[test]
    fn spatial_grid_insert_query_remove() {
        let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        let gb = cell_bounds_2d([-100.0, -100.0, 0.0], [20_000.0, 100.0, 0.0]);
        assert_eq!(gb, (-1, 1, -1, 0));
        grid_insert(&mut grid, 0x1234, gb);
        assert_eq!(grid.len(), 6);
        assert!(grid[&(0, 0)].contains(&0x1234));
        grid_remove(&mut grid, 0x1234, gb);
        assert!(grid.is_empty());
    }
}

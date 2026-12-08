//! Wave 23 active-CPU wins (`BIT_WAVE23_OPT = 1 << 44`):
//! - L1-resident spatial AABB pre-index for non-default `APhysicsVolume` actors in
//!   `USceneComponent::UpdatePhysicsVolume` (`0x27ded30`): skips full PhysX AABB-tree overlap
//!   queries for every moving component outside non-default physics volumes (zero approximation).
//! - L1-resident spatial AABB pre-index for `APrimalStructureUnderwaterBase` (Tek Vacuum
//!   Compartments) in `APrimalCharacter::CheckIsInUnderwaterBase` (`0xa123e0`): skips per-tick
//!   10 m `World->SubOctrees[13]` octree walks for every swimming/wading creature when no Tek
//!   Vacuum Compartment is within 11 m (or none exist on the map).
//! - 2 Hz pacing for `FUnixPlatformTime::UpdateCPUTime` (`0x1b84690`) and one-shot caching for
//!   `FUnixPlatformMisc::NumberOfCoresIncludingHyperthreads` (`0x1b7c830`), eliminating 120 Hz
//!   `clock_gettime` + 40 Hz `getrusage`/`sched_getaffinity` syscalls.
use crate::gt_cell::{GtConstCell, is_game_thread};
use crate::{BIT_WAVE23_OPT, active_gt_fast};
use ark_server_abi::offsets::{
    ACTOR_GET_ACTOR_BOUNDS, ACTOR_ROOT_COMPONENT, APHYSICS_VOLUME_STATIC_CLASS_PTR, DEAD_FLAGS,
    LEVEL_ACTORS, OBJ_CLASS, OBJ_FLAGS, PRIMAL_CHAR_FLAGS_8D9, PRIMAL_SHIP_STATIC_CLASS_PTR,
    PRIMAL_STINGER_SHIP_STATIC_CLASS_PTR, SCENE_COMP_BOUNDS_EXTENT, SCENE_COMP_BOUNDS_ORIGIN,
    SCENE_COMP_CUSTOM_LOC_BYTE, SCENE_COMP_FLAGS_101, SCENE_COMP_LOC, SCENE_COMP_PHYSICS_VOLUME,
    SET_PHYSICS_VOLUME, STRUCT_SUPER, UNDERWATER_BASE_STATIC_CLASS_PTR, VOLUME_BRUSH_COMPONENT,
    WORLD_DEFAULT_PHYSICS_VOLUME, WORLD_LEVELS_DATA, WORLD_LEVELS_NUM, WORLD_PERSISTENT_LEVEL,
};
use ark_server_abi::ue::gframe_counter;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};

pub(crate) static UPDATE_PHYSICS_VOLUME_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static CHECK_UNDERWATER_BASE_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static CHECK_PRIMAL_SHIP_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static UPDATE_CPU_TIME_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static NUM_CORES_HT_ORIG: AtomicUsize = AtomicUsize::new(0);

static REMOVE_EPOCH: AtomicU64 = AtomicU64::new(0);
static CACHED_CORES_HT: AtomicI32 = AtomicI32::new(0);
static LAST_CPU_TIME_BITS: AtomicU64 = AtomicU64::new(0);
static LAST_CPU_TIME_FRAME: AtomicU64 = AtomicU64::new(0);
static CPU_TIME_INIT: AtomicU32 = AtomicU32::new(0);

/// Full-scan safety interval in game frames (~15 s at 120 Hz). Structural spawns in
/// `PersistentLevel` are checked incrementally on frame 0 (`O(new)`), sublevel streams
/// trigger an immediate full rebuild via `levels_num`/`levels_data`, and volume/base removals
/// trigger an immediate rebuild via filtered `note_actor_removed(actor)`.
const REFRESH_INTERVAL_FRAMES: u64 = 1800;
/// Generous safety margin (cm) added around every `APhysicsVolume` world AABB.
const VOLUME_MARGIN_CM: f32 = 50.0;
/// Margin (cm) around every `APrimalStructureUnderwaterBase` (engine queries a 1000 cm sphere).
const UNDERWATER_BASE_MARGIN_CM: f32 = 1100.0;
/// Margin (cm) around every `APrimalShip` (engine `0x857220` queries a 300 cm sphere).
const PRIMAL_SHIP_MARGIN_CM: f32 = 400.0;
/// `UpdateCPUTime` cadence in frames (~2 Hz at 120 Hz).
const CPU_TIME_STRIDE_FRAMES: u64 = 60;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min_x: f32,
    pub max_x: f32,
    pub min_y: f32,
    pub max_y: f32,
    pub min_z: f32,
    pub max_z: f32,
}

impl Aabb {
    #[inline]
    pub fn from_center_extent(origin: [f32; 3], extent: [f32; 3], margin: f32) -> Option<Self> {
        if !origin.iter().all(|v| v.is_finite()) || !extent.iter().all(|v| v.is_finite() && *v >= 0.0) {
            return None;
        }
        let ex = extent[0] + margin;
        let ey = extent[1] + margin;
        let ez = extent[2] + margin;
        Some(Self {
            min_x: origin[0] - ex,
            max_x: origin[0] + ex,
            min_y: origin[1] - ey,
            max_y: origin[1] + ey,
            min_z: origin[2] - ez,
            max_z: origin[2] + ez,
        })
    }

    #[inline]
    pub fn union(self, other: Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            max_x: self.max_x.max(other.max_x),
            min_y: self.min_y.min(other.min_y),
            max_y: self.max_y.max(other.max_y),
            min_z: self.min_z.min(other.min_z),
            max_z: self.max_z.max(other.max_z),
        }
    }

    #[inline(always)]
    pub fn overlaps(&self, min: [f32; 3], max: [f32; 3]) -> bool {
        max[0] >= self.min_x
            && min[0] <= self.max_x
            && max[1] >= self.min_y
            && min[1] <= self.max_y
            && max[2] >= self.min_z
            && min[2] <= self.max_z
    }

    #[inline(always)]
    pub fn contains_point(&self, p: [f32; 3]) -> bool {
        p[0] >= self.min_x
            && p[0] <= self.max_x
            && p[1] >= self.min_y
            && p[1] <= self.max_y
            && p[2] >= self.min_z
            && p[2] <= self.max_z
    }
}

#[inline]
pub fn aabb_overlaps_any(boxes: &[Aabb], min: [f32; 3], max: [f32; 3]) -> bool {
    for b in boxes {
        if b.overlaps(min, max) {
            return true;
        }
    }
    false
}

#[inline]
pub fn point_in_any(boxes: &[Aabb], p: [f32; 3]) -> bool {
    for b in boxes {
        if b.contains_point(p) {
            return true;
        }
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexRefresh {
    None,
    IncrementalTail { from: usize, to: usize },
    Full,
}

#[inline]
pub fn classify_index_refresh(
    cached_world: usize,
    world: usize,
    cached_levels_data: usize,
    levels_data: usize,
    cached_levels_num: i32,
    levels_num: i32,
    cached_plevel_num: i32,
    plevel_num: i32,
    cached_remove_epoch: u64,
    remove_epoch: u64,
    last_frame: u64,
    now_frame: u64,
) -> IndexRefresh {
    if cached_world != world
        || cached_levels_data != levels_data
        || cached_levels_num != levels_num
        || cached_remove_epoch != remove_epoch
        || cached_plevel_num < 0
        || plevel_num < cached_plevel_num
        || now_frame.wrapping_sub(last_frame) >= REFRESH_INTERVAL_FRAMES
    {
        return IndexRefresh::Full;
    }
    if plevel_num > cached_plevel_num {
        return IndexRefresh::IncrementalTail {
            from: cached_plevel_num as usize,
            to: plevel_num as usize,
        };
    }
    IndexRefresh::None
}

#[inline]
pub fn should_step_cpu_time(initialized: bool, last_frame: u64, now_frame: u64) -> bool {
    !initialized || now_frame.wrapping_sub(last_frame) >= CPU_TIME_STRIDE_FRAMES
}

#[inline]
pub fn clear_underwater_base_flag(byte: u8) -> u8 {
    byte & 0x7f
}

/// Called from `cpu_wave21::fast_world_remove_actor`: only invalidates the spatial index when
/// the removed actor is actually an `APhysicsVolume` or `APrimalStructureUnderwaterBase`.
#[inline]
pub(crate) fn note_actor_removed(actor: usize) {
    if actor < 0x10000 {
        return;
    }
    unsafe {
        let phys_vol_cls = *(APHYSICS_VOLUME_STATIC_CLASS_PTR as *const usize);
        let uwb_cls = *(UNDERWATER_BASE_STATIC_CLASS_PTR as *const usize);
        let ship_cls = *(PRIMAL_SHIP_STATIC_CLASS_PTR as *const usize);
        if (phys_vol_cls >= 0x10000 && obj_is_a(actor, phys_vol_cls))
            || (uwb_cls >= 0x10000 && obj_is_a(actor, uwb_cls))
            || (ship_cls >= 0x10000 && obj_is_a(actor, ship_cls))
        {
            REMOVE_EPOCH.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct SpatialWorldIndex {
    world: usize,
    levels_data: usize,
    levels_num: i32,
    plevel_num: i32,
    remove_epoch: u64,
    last_refresh_frame: u64,
    volumes_complete: bool,
    underwater_complete: bool,
    ships_complete: bool,
    volumes: Vec<Aabb>,
    underwater_bases: Vec<Aabb>,
    ships: Vec<Aabb>,
    logged_stats: bool,
    upv_fast_same: u64,
    upv_fast_set: u64,
    upv_fallback: u64,
    uwb_fast: u64,
    uwb_fallback: u64,
    ship_fast: u64,
    ship_fallback: u64,
}

impl SpatialWorldIndex {
    const fn new() -> Self {
        Self {
            world: 0,
            levels_data: 0,
            levels_num: -1,
            plevel_num: -1,
            remove_epoch: u64::MAX,
            last_refresh_frame: 0,
            volumes_complete: false,
            underwater_complete: false,
            ships_complete: false,
            volumes: Vec::new(),
            underwater_bases: Vec::new(),
            ships: Vec::new(),
            logged_stats: false,
            upv_fast_same: 0,
            upv_fast_set: 0,
            upv_fallback: 0,
            uwb_fast: 0,
            uwb_fallback: 0,
            ship_fast: 0,
            ship_fallback: 0,
        }
    }
}

static SPATIAL_INDEX: GtConstCell<SpatialWorldIndex> = GtConstCell::new(SpatialWorldIndex::new());

/// Fast `UObject::IsA` check walking `UClass::SuperStruct` (`+0x30`) without engine calls.
#[inline]
unsafe fn obj_is_a(obj: usize, target_class: usize) -> bool {
    if obj < 0x10000 || target_class < 0x10000 {
        return false;
    }
    let mut cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
    let mut depth = 0u32;
    while cls >= 0x10000 && depth < 32 {
        if cls == target_class {
            return true;
        }
        cls = unsafe { *((cls + STRUCT_SUPER) as *const usize) };
        depth += 1;
    }
    false
}

/// Computes a conservative world AABB for an actor by combining `AActor::GetActorBounds(false)`
/// and optional `BrushComponent->Bounds` (`+0x488 -> +0x104..+0x11c`).
unsafe fn actor_world_aabb(actor: usize, check_brush: bool, margin: f32) -> Option<Aabb> {
    let mut out: Option<Aabb> = None;
    let get_bounds: extern "C" fn(usize, u8, *mut [f32; 3], *mut [f32; 3]) =
        unsafe { std::mem::transmute(ACTOR_GET_ACTOR_BOUNDS) };
    let mut origin = [0.0f32; 3];
    let mut extent = [0.0f32; 3];
    get_bounds(actor, 0, &mut origin, &mut extent);
    if (extent[0] > 0.0 || extent[1] > 0.0 || extent[2] > 0.0)
        && let Some(b) = Aabb::from_center_extent(origin, extent, margin)
    {
        out = Some(b);
    }
    if check_brush {
        let brush = unsafe { *((actor + VOLUME_BRUSH_COMPONENT) as *const usize) };
        if brush >= 0x10000 {
            let bo = unsafe { *((brush + SCENE_COMP_BOUNDS_ORIGIN) as *const [f32; 3]) };
            let be = unsafe { *((brush + SCENE_COMP_BOUNDS_EXTENT) as *const [f32; 3]) };
            if (be[0] > 0.0 || be[1] > 0.0 || be[2] > 0.0)
                && let Some(b) = Aabb::from_center_extent(bo, be, margin)
            {
                out = Some(match out {
                    Some(prev) => prev.union(b),
                    None => b,
                });
            }
        }
    }
    if out.is_none() {
        let root = unsafe { *((actor + ACTOR_ROOT_COMPONENT) as *const usize) };
        if root >= 0x10000 {
            let bo = unsafe { *((root + SCENE_COMP_BOUNDS_ORIGIN) as *const [f32; 3]) };
            let be = unsafe { *((root + SCENE_COMP_BOUNDS_EXTENT) as *const [f32; 3]) };
            if (be[0] > 0.0 || be[1] > 0.0 || be[2] > 0.0)
                && let Some(b) = Aabb::from_center_extent(bo, be, margin)
            {
                out = Some(b);
            } else if unsafe { *((root + SCENE_COMP_CUSTOM_LOC_BYTE) as *const u8) & 1 } == 0 {
                let loc = unsafe { *((root + SCENE_COMP_LOC) as *const [f32; 3]) };
                if let Some(b) = Aabb::from_center_extent(loc, [500.0, 500.0, 500.0], margin) {
                    out = Some(b);
                }
            }
        }
    }
    out
}

unsafe fn ensure_spatial_index(st: &mut SpatialWorldIndex, world: usize) {
    if world < 0x10000 {
        st.volumes_complete = false;
        st.underwater_complete = false;
        return;
    }
    let levels_data = unsafe { *((world + WORLD_LEVELS_DATA) as *const usize) };
    let levels_num = unsafe { *((world + WORLD_LEVELS_NUM) as *const i32) };
    let plevel = unsafe { *((world + WORLD_PERSISTENT_LEVEL) as *const usize) };
    let plevel_num = if plevel >= 0x10000 {
        unsafe { *((plevel + LEVEL_ACTORS + 8) as *const i32) }
    } else {
        -1
    };
    let rem_epoch = REMOVE_EPOCH.load(Ordering::Relaxed);
    let now = gframe_counter();
    let action = classify_index_refresh(
        st.world,
        world,
        st.levels_data,
        levels_data,
        st.levels_num,
        levels_num,
        st.plevel_num,
        plevel_num,
        st.remove_epoch,
        rem_epoch,
        st.last_refresh_frame,
        now,
    );
    match action {
        IndexRefresh::None => return,
        IndexRefresh::IncrementalTail { from, to } => {
            st.plevel_num = plevel_num;
            if plevel >= 0x10000 {
                let adata = unsafe { *((plevel + LEVEL_ACTORS) as *const usize) };
                if adata >= 0x10000 && to <= 500_000 {
                    let phys_vol_cls = unsafe { *(APHYSICS_VOLUME_STATIC_CLASS_PTR as *const usize) };
                    let uwb_cls = unsafe { *(UNDERWATER_BASE_STATIC_CLASS_PTR as *const usize) };
                    let ship_cls = unsafe { *(PRIMAL_SHIP_STATIC_CLASS_PTR as *const usize) };
                    let stinger_cls = unsafe { *(PRIMAL_STINGER_SHIP_STATIC_CLASS_PTR as *const usize) };
                    let default_vol = unsafe { *((world + WORLD_DEFAULT_PHYSICS_VOLUME) as *const usize) };
                    let actors = unsafe { std::slice::from_raw_parts(adata as *const usize, to) };
                    for &a in &actors[from..to] {
                        if a < 0x10000 || a == default_vol {
                            continue;
                        }
                        let flags = unsafe { *((a + OBJ_FLAGS) as *const u32) };
                        if (flags & DEAD_FLAGS) != 0 {
                            continue;
                        }
                        if st.volumes_complete && phys_vol_cls >= 0x10000 && unsafe { obj_is_a(a, phys_vol_cls) } {
                            if let Some(b) = unsafe { actor_world_aabb(a, true, VOLUME_MARGIN_CM) } {
                                st.volumes.push(b);
                            } else {
                                st.volumes_complete = false;
                            }
                        }
                        if st.underwater_complete && uwb_cls >= 0x10000 && unsafe { obj_is_a(a, uwb_cls) } {
                            if let Some(b) = unsafe { actor_world_aabb(a, false, UNDERWATER_BASE_MARGIN_CM) } {
                                st.underwater_bases.push(b);
                            } else {
                                st.underwater_complete = false;
                            }
                        }
                        if st.ships_complete
                            && ship_cls >= 0x10000
                            && unsafe { obj_is_a(a, ship_cls) }
                            && !(stinger_cls >= 0x10000 && unsafe { obj_is_a(a, stinger_cls) })
                        {
                            if let Some(b) = unsafe { actor_world_aabb(a, false, PRIMAL_SHIP_MARGIN_CM) } {
                                st.ships.push(b);
                            } else {
                                st.ships_complete = false;
                            }
                        }
                    }
                }
            }
            return;
        }
        IndexRefresh::Full => {}
    }

    st.world = world;
    st.levels_data = levels_data;
    st.levels_num = levels_num;
    st.plevel_num = plevel_num;
    st.remove_epoch = rem_epoch;
    st.last_refresh_frame = now;
    st.volumes.clear();
    st.underwater_bases.clear();
    st.ships.clear();

    let phys_vol_cls = unsafe { *(APHYSICS_VOLUME_STATIC_CLASS_PTR as *const usize) };
    let uwb_cls = unsafe { *(UNDERWATER_BASE_STATIC_CLASS_PTR as *const usize) };
    let ship_cls = unsafe { *(PRIMAL_SHIP_STATIC_CLASS_PTR as *const usize) };
    let stinger_cls = unsafe { *(PRIMAL_STINGER_SHIP_STATIC_CLASS_PTR as *const usize) };
    let default_vol = unsafe { *((world + WORLD_DEFAULT_PHYSICS_VOLUME) as *const usize) };

    st.volumes_complete = phys_vol_cls >= 0x10000 && default_vol >= 0x10000;
    // Note: if `uwb_cls == 0` / `ship_cls == 0`, that class has never been constructed in this
    // process, so zero instances exist on the map.
    st.underwater_complete = true;
    st.ships_complete = true;

    if levels_data < 0x10000 || levels_num <= 0 || levels_num > 4096 {
        st.volumes_complete = false;
        st.underwater_complete = false;
        st.ships_complete = false;
        return;
    }

    let levels = unsafe { std::slice::from_raw_parts(levels_data as *const usize, levels_num as usize) };
    for &lvl in levels {
        if lvl < 0x10000 {
            continue;
        }
        let adata = unsafe { *((lvl + LEVEL_ACTORS) as *const usize) };
        let anum = unsafe { *((lvl + LEVEL_ACTORS + 8) as *const i32) };
        if adata < 0x10000 || anum <= 0 || anum > 500_000 {
            continue;
        }
        let actors = unsafe { std::slice::from_raw_parts(adata as *const usize, anum as usize) };
        for &a in actors {
            if a < 0x10000 || a == default_vol {
                continue;
            }
            let flags = unsafe { *((a + OBJ_FLAGS) as *const u32) };
            if (flags & DEAD_FLAGS) != 0 {
                continue;
            }
            if st.volumes_complete && unsafe { obj_is_a(a, phys_vol_cls) } {
                if let Some(b) = unsafe { actor_world_aabb(a, true, VOLUME_MARGIN_CM) } {
                    st.volumes.push(b);
                } else {
                    st.volumes_complete = false;
                }
            }
            if uwb_cls >= 0x10000 && st.underwater_complete && unsafe { obj_is_a(a, uwb_cls) } {
                if let Some(b) = unsafe { actor_world_aabb(a, false, UNDERWATER_BASE_MARGIN_CM) } {
                    st.underwater_bases.push(b);
                } else {
                    st.underwater_complete = false;
                }
            }
            if ship_cls >= 0x10000
                && st.ships_complete
                && unsafe { obj_is_a(a, ship_cls) }
                && !(stinger_cls >= 0x10000 && unsafe { obj_is_a(a, stinger_cls) })
            {
                if let Some(b) = unsafe { actor_world_aabb(a, false, PRIMAL_SHIP_MARGIN_CM) } {
                    st.ships.push(b);
                } else {
                    st.ships_complete = false;
                }
            }
        }
    }

    if !st.logged_stats
        && (st.upv_fast_same + st.upv_fallback >= 2000
            || st.uwb_fast + st.uwb_fallback >= 2000
            || st.ship_fast + st.ship_fallback >= 2000)
    {
        st.logged_stats = true;
        eprintln!(
            "arkfix: wave23 spatial index: phys_vols={} (ok={}) uwb={} (ok={}) ships={} (ok={}) upv_same={} upv_set={} upv_fb={} uwb_fast={} ship_fast={}",
            st.volumes.len(),
            st.volumes_complete,
            st.underwater_bases.len(),
            st.underwater_complete,
            st.ships.len(),
            st.ships_complete,
            st.upv_fast_same,
            st.upv_fast_set,
            st.upv_fallback,
            st.uwb_fast,
            st.ship_fast,
        );
    }
}

/// Hook for `USceneComponent::UpdatePhysicsVolume(bool bTriggerNotifiers)` (`0x27ded30`).
pub(crate) extern "C" fn fast_update_physics_volume(comp: usize, b_trigger_notifiers: u8) {
    let original: extern "C" fn(usize, u8) =
        unsafe { std::mem::transmute(UPDATE_PHYSICS_VOLUME_ORIG.load(Ordering::Relaxed)) };
    if !active_gt_fast(BIT_WAVE23_OPT) || comp < 0x10000 || !is_game_thread() {
        original(comp, b_trigger_notifiers);
        return;
    }
    unsafe {
        // Exact entry guards from `0x27ded4a..0x27ded5f`:
        // `bShouldUpdatePhysicsVolume` (bit 1 of +0x101) && `!PendingKill` (bit 6 of +0x09).
        if (*((comp + SCENE_COMP_FLAGS_101) as *const u8) & 0x02) == 0
            || (*((comp + 0x09) as *const u8) & 0x40) != 0
        {
            return;
        }
        // Custom location getter (`+0x100` bit 0): fall back to original.
        if (*((comp + SCENE_COMP_CUSTOM_LOC_BYTE) as *const u8) & 0x01) != 0 {
            original(comp, b_trigger_notifiers);
            return;
        }
        let vtbl = *(comp as *const usize);
        if vtbl < 0x10000 {
            original(comp, b_trigger_notifiers);
            return;
        }
        let get_world: extern "C" fn(usize) -> usize = std::mem::transmute(*((vtbl + 0x110) as *const usize));
        let world = get_world(comp);
        if world < 0x10000 {
            return;
        }

        let st = SPATIAL_INDEX.get_mut();
        ensure_spatial_index(st, world);
        if !st.volumes_complete {
            st.upv_fallback += 1;
            original(comp, b_trigger_notifiers);
            return;
        }

        // Conservative component AABB = union of `ComponentToWorld.Translation` (+0xe0) and
        // `Bounds` (`Origin ± BoxExtent` at +0x104..+0x11c). Covers both 0-radius sphere and
        // `ComponentOverlapMulti` primitive-shape branches of `UpdatePhysicsVolume`.
        let loc = *((comp + SCENE_COMP_LOC) as *const [f32; 3]);
        let bo = *((comp + SCENE_COMP_BOUNDS_ORIGIN) as *const [f32; 3]);
        let be = *((comp + SCENE_COMP_BOUNDS_EXTENT) as *const [f32; 3]);
        if !loc.iter().all(|v| v.is_finite()) {
            st.upv_fallback += 1;
            original(comp, b_trigger_notifiers);
            return;
        }
        let (min, max) = if bo.iter().all(|v| v.is_finite()) && be.iter().all(|v| v.is_finite() && *v >= 0.0) {
            (
                [loc[0].min(bo[0] - be[0]), loc[1].min(bo[1] - be[1]), loc[2].min(bo[2] - be[2])],
                [loc[0].max(bo[0] + be[0]), loc[1].max(bo[1] + be[1]), loc[2].max(bo[2] + be[2])],
            )
        } else {
            (loc, loc)
        };

        if !aabb_overlaps_any(&st.volumes, min, max) {
            let default_vol = *((world + WORLD_DEFAULT_PHYSICS_VOLUME) as *const usize);
            let cur_vol = *((comp + SCENE_COMP_PHYSICS_VOLUME) as *const usize);
            if cur_vol == default_vol {
                st.upv_fast_same += 1;
                return;
            }
            st.upv_fast_set += 1;
            let set_vol: extern "C" fn(usize, usize, u8) = std::mem::transmute(SET_PHYSICS_VOLUME);
            set_vol(comp, default_vol, b_trigger_notifiers);
            return;
        }
        st.upv_fallback += 1;
    }
    original(comp, b_trigger_notifiers);
}

/// Hook for `APrimalCharacter::CheckIsInUnderwaterBase()` (`0xa123e0`).
pub(crate) extern "C" fn fast_check_underwater_base(character: usize) -> u8 {
    let original: extern "C" fn(usize) -> u8 =
        unsafe { std::mem::transmute(CHECK_UNDERWATER_BASE_ORIG.load(Ordering::Relaxed)) };
    if !active_gt_fast(BIT_WAVE23_OPT) || character < 0x10000 || !is_game_thread() {
        return original(character);
    }
    unsafe {
        let vtbl = *(character as *const usize);
        if vtbl < 0x10000 {
            return original(character);
        }
        let get_world: extern "C" fn(usize) -> usize = std::mem::transmute(*((vtbl + 0x110) as *const usize));
        let world = get_world(character);
        if world < 0x10000 {
            return original(character);
        }

        let st = SPATIAL_INDEX.get_mut();
        ensure_spatial_index(st, world);
        if !st.underwater_complete {
            st.uwb_fallback += 1;
            return original(character);
        }

        if st.underwater_bases.is_empty() {
            let p = (character + PRIMAL_CHAR_FLAGS_8D9) as *mut u8;
            *p = clear_underwater_base_flag(*p);
            st.uwb_fast += 1;
            return 0;
        }

        let root = *((character + ACTOR_ROOT_COMPONENT) as *const usize);
        if root >= 0x10000 && (*((root + SCENE_COMP_CUSTOM_LOC_BYTE) as *const u8) & 1) == 0 {
            let loc = *((root + SCENE_COMP_LOC) as *const [f32; 3]);
            if loc.iter().all(|v| v.is_finite()) && !point_in_any(&st.underwater_bases, loc) {
                let p = (character + PRIMAL_CHAR_FLAGS_8D9) as *mut u8;
                *p = clear_underwater_base_flag(*p);
                st.uwb_fast += 1;
                return 0;
            }
        }
        st.uwb_fallback += 1;
    }
    original(character)
}

/// Hook for `IsPointInsidePrimalShip(UWorld* World, FVector Loc)` (`0x857220`), called per-tick
/// by `APrimalCharacter::IsSubmerged` (`0xa12374`). On System V AMD64 ABI, `FVector` (3 x f32) is
/// passed as `(x, y)` packed in `xmm0` (`f64` bits) and `z` in `xmm1` (`f32`).
/// Skips the 300 cm PhysX `OverlapMulti` sphere query whenever zero `APrimalShip` instances exist
/// in the world (true on every standard ARK map) or none are within 400 cm of `Loc`.
pub(crate) extern "C" fn fast_check_point_in_primal_ship(world: usize, xy_bits: f64, z: f32) -> u8 {
    let original: extern "C" fn(usize, f64, f32) -> u8 =
        unsafe { std::mem::transmute(CHECK_PRIMAL_SHIP_ORIG.load(Ordering::Relaxed)) };
    if !active_gt_fast(BIT_WAVE23_OPT) || world < 0x10000 || !is_game_thread() {
        return original(world, xy_bits, z);
    }
    unsafe {
        let st = SPATIAL_INDEX.get_mut();
        ensure_spatial_index(st, world);
        if !st.ships_complete {
            st.ship_fallback += 1;
            return original(world, xy_bits, z);
        }
        if st.ships.is_empty() {
            st.ship_fast += 1;
            return 0;
        }
        let bits = xy_bits.to_bits();
        let x = f32::from_bits(bits as u32);
        let y = f32::from_bits((bits >> 32) as u32);
        let loc = [x, y, z];
        if loc.iter().all(|v| v.is_finite()) && !point_in_any(&st.ships, loc) {
            st.ship_fast += 1;
            return 0;
        }
        st.ship_fallback += 1;
    }
    original(world, xy_bits, z)
}

/// Hook for `FUnixPlatformTime::UpdateCPUTime(float DeltaTime)` (`0x1b84690`).
/// Returns `FCPUTime` (two `f32`s packed in low 64 bits of `xmm0`, represented as `f64` bits in
/// System V AMD64 ABI). Samples real `clock_gettime` + `getrusage` at 2 Hz instead of 120 Hz.
pub(crate) extern "C" fn fast_update_cpu_time(delta: f32) -> f64 {
    let original: extern "C" fn(f32) -> f64 =
        unsafe { std::mem::transmute(UPDATE_CPU_TIME_ORIG.load(Ordering::Relaxed)) };
    if !active_gt_fast(BIT_WAVE23_OPT) {
        return original(delta);
    }
    let now = gframe_counter();
    let inited = CPU_TIME_INIT.load(Ordering::Relaxed) != 0;
    let last = LAST_CPU_TIME_FRAME.load(Ordering::Relaxed);
    if !should_step_cpu_time(inited, last, now) {
        return f64::from_bits(LAST_CPU_TIME_BITS.load(Ordering::Relaxed));
    }
    let val = original(delta);
    LAST_CPU_TIME_BITS.store(val.to_bits(), Ordering::Relaxed);
    LAST_CPU_TIME_FRAME.store(now, Ordering::Relaxed);
    CPU_TIME_INIT.store(1, Ordering::Relaxed);
    val
}

/// Hook for `FUnixPlatformMisc::NumberOfCoresIncludingHyperthreads()` (`0x1b7c830`).
/// Caches the process CPU affinity core count after the first positive call (eliminates repeated
/// `sched_getaffinity` syscalls).
pub(crate) extern "C" fn fast_num_cores_ht() -> i32 {
    let original: extern "C" fn() -> i32 =
        unsafe { std::mem::transmute(NUM_CORES_HT_ORIG.load(Ordering::Relaxed)) };
    if !active_gt_fast(BIT_WAVE23_OPT) {
        return original();
    }
    let cached = CACHED_CORES_HT.load(Ordering::Relaxed);
    if cached > 0 {
        return cached;
    }
    let n = original();
    if n > 0 {
        CACHED_CORES_HT.store(n, Ordering::Relaxed);
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aabb_overlap_and_point_containment() {
        let ocean = Aabb::from_center_extent([0.0, 0.0, -20000.0], [400000.0, 400000.0, 6000.0], 50.0).unwrap();
        let cave = Aabb::from_center_extent([5000.0, -3000.0, 2000.0], [1000.0, 1000.0, 500.0], 50.0).unwrap();
        let vols = [ocean, cave];

        // Land dino above ocean (z = 1000) and away from cave -> zero overlaps.
        assert!(!aabb_overlaps_any(&vols, [-100.0, -100.0, 900.0], [100.0, 100.0, 1100.0]));
        // Swimming dino inside ocean -> overlaps ocean.
        assert!(aabb_overlaps_any(&vols, [0.0, 0.0, -15000.0], [100.0, 100.0, -14800.0]));
        // Dino touching ocean safety margin (max_z = -13950) -> conservatively overlaps.
        assert!(aabb_overlaps_any(&vols, [0.0, 0.0, -13960.0], [10.0, 10.0, -13900.0]));
        // Cave interior -> overlaps.
        assert!(aabb_overlaps_any(&vols, [4500.0, -3200.0, 1800.0], [4600.0, -3100.0, 1900.0]));

        // Tek Vacuum Compartment point check with 1100 cm margin.
        let uwb = Aabb::from_center_extent([1000.0, 2000.0, -16000.0], [300.0, 300.0, 300.0], 1100.0).unwrap();
        assert!(point_in_any(&[uwb], [2399.0, 2000.0, -16000.0]));
        assert!(!point_in_any(&[uwb], [2401.0, 2000.0, -16000.0]));
        assert!(!point_in_any(&[], [0.0, 0.0, 0.0]));
    }

    #[test]
    fn aabb_rejects_non_finite_and_negative_extent() {
        assert!(Aabb::from_center_extent([f32::NAN, 0.0, 0.0], [10.0, 10.0, 10.0], 50.0).is_none());
        assert!(Aabb::from_center_extent([0.0, 0.0, 0.0], [-1.0, 10.0, 10.0], 50.0).is_none());
        let a = Aabb::from_center_extent([0.0, 0.0, 0.0], [10.0, 10.0, 10.0], 0.0).unwrap();
        let b = Aabb::from_center_extent([20.0, 0.0, 0.0], [5.0, 5.0, 5.0], 0.0).unwrap();
        let u = a.union(b);
        assert_eq!(u.min_x, -10.0);
        assert_eq!(u.max_x, 25.0);
    }

    #[test]
    fn spatial_index_refresh_triggers_immediately_on_topology_or_interval() {
        assert_eq!(
            classify_index_refresh(1, 1, 2, 2, 3, 3, 100, 100, 5, 5, 1000, 2799),
            IndexRefresh::None
        );
        // Frame interval reached -> Full.
        assert_eq!(
            classify_index_refresh(1, 1, 2, 2, 3, 3, 100, 100, 5, 5, 1000, 2800),
            IndexRefresh::Full
        );
        // PersistentLevel actor count grew -> O(new) incremental tail scan on frame 0!
        assert_eq!(
            classify_index_refresh(1, 1, 2, 2, 3, 3, 100, 103, 5, 5, 1000, 1000),
            IndexRefresh::IncrementalTail { from: 100, to: 103 }
        );
        // PersistentLevel shrank -> Full.
        assert_eq!(
            classify_index_refresh(1, 1, 2, 2, 3, 3, 100, 99, 5, 5, 1000, 1000),
            IndexRefresh::Full
        );
        // Relevant volume/base removed -> Full on frame 0!
        assert_eq!(
            classify_index_refresh(1, 1, 2, 2, 3, 3, 100, 100, 5, 6, 1000, 1000),
            IndexRefresh::Full
        );
        // Sublevel streamed in -> Full on frame 0!
        assert_eq!(
            classify_index_refresh(1, 1, 2, 2, 3, 4, 100, 100, 5, 5, 1000, 1000),
            IndexRefresh::Full
        );
        // World changed -> Full.
        assert_eq!(
            classify_index_refresh(1, 9, 2, 2, 3, 3, 100, 100, 5, 5, 1000, 1000),
            IndexRefresh::Full
        );
    }

    #[test]
    fn cpu_time_pacing_and_underwater_flag_clear() {
        assert!(should_step_cpu_time(false, 0, 0));
        assert!(!should_step_cpu_time(true, 100, 159));
        assert!(should_step_cpu_time(true, 100, 160));
        assert!(should_step_cpu_time(true, u64::MAX - 10, 50));

        assert_eq!(clear_underwater_base_flag(0xff), 0x7f);
        assert_eq!(clear_underwater_base_flag(0x80), 0x00);
        assert_eq!(clear_underwater_base_flag(0x5a), 0x5a);
    }
}

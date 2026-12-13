//! Wave 8A: Lazy `QueryOnly` ISM PhysX Bodies & Spatial Query Bridge (`crates/arkfix/src/ram/ism_physx.rs`).
//!
//! Verified Linux ShooterGameServer (v361.7) facts:
//! - On Genesis Part 2, `1,832,260` of `2,014,073` ISM/HISM PhysX bodies (`90.9%`) have
//!   `CollisionEnabled == ECollisionEnabled::QueryOnly` (`1`), consuming `~2.1 GB` uncompressed RAM across
//!   `FBodyInstance`, `NpRigidStatic`, `NpShape`, `PreallocatingRegionManager`, `PruningPool`,
//!   `BroadPhaseSap`, and `AABBTree`, while never participating in rigid-body simulation.
//! - Only `183,124` (`9.1%`) are solid `QueryAndPhysics` blockers (`CollisionEnabled == 3`).
//! - This module keeps 100% of solid `QueryAndPhysics`/`PhysicsOnly` ISM instances as native PhysX bodies,
//!   skips eager `FBodyInstance` + `NpRigidStatic` + `NpShape` creation for `QueryOnly` ISM instances inside
//!   `UInstancedStaticMeshComponent::CreateAllInstanceBodies` (`0x2698930`), indexes them in a lightweight
//!   per-scene 2D spatial grid + HISM `ClusterTree` (in `ArkCas`) / compact flat BVH, and bridges all three
//!   PhysX scene query entry points (`NpSceneQueries::multiQuery<PxRaycastHit/PxOverlapHit/PxSweepHit>`)
//!   using PhysX's own `PxGeometryQuery::{raycast, overlap, sweep}` narrowphase.
//! - On an actual query hit (rare, `<0.01%` of instances), a genuine detached `(FBodyInstance, NpRigidStatic,
//!   NpShape*)` is lazily materialized once (with `NpScene::addActor` suppressed so it never enters PhysX
//!   broadphase/pruner) and returned to `PxHitCallback`, guaranteeing 100% ABI parity with
//!   `ConvertQueryImpactHit`, `ConvertQueryOverlap`, `FHitResult::BodyInstance`, `bStartPenetrating` MTD,
//!   physical materials, harvesting, and `foliage.rs`.
//! - All state lives in a gen-1 heap allocation exported via `arkfix_lazy_ism_physx_state` so `gen 1 -> gen 2`
//!   hot-swaps preserve every registered ISM and detached hit body seamlessly.
use crate::hook::Prologue;
use crate::hotswap::attach_hook;
use crate::ram::cas;
use crate::ram::foliage::{
    FClusterNode, Transform3, aabb_overlaps, inverse_transform_aabb, is_instance_visible_bits, transform_aabb,
};
use crate::{BIT_RAM_OPT, active};
use ark_server_abi::offsets::{
    FBODY_INSTANCE_COPY_PROPS, FBODY_INSTANCE_CTOR, FBODY_INSTANCE_INIT_BODY, FBODY_INSTANCE_IS_SILENCED,
    FBODY_INSTANCE_RIGID_ACTOR_SYNC, FBODY_INSTANCE_SET_COLL_ENABLED, FBODY_INSTANCE_SIZE, FBODY_INSTANCE_TERM_BODY,
    FMEMORY_FREE, FMEMORY_REALLOC, FPHYS_SCENE_GET_PX_SCENE, FTRANSFORM_FROM_MATRIX, HISM_HIDE_INSTANCE,
    HISM_HIDE_INSTANCE_PROLOGUE, HISM_REMOVE_INSTANCE, HISM_REMOVE_INSTANCE_PROLOGUE, HISM_SHOW_INSTANCE,
    HISM_SHOW_INSTANCE_PROLOGUE, INVALID_OBJ_FLAGS, ISM_ADD_INSTANCE, ISM_ADD_INSTANCE_PROLOGUE,
    ISM_CLEAR_ALL_INSTANCE_BODIES, ISM_CLEAR_ALL_INSTANCE_BODIES_PROLOGUE, ISM_CREATE_ALL_INSTANCE_BODIES,
    ISM_CREATE_ALL_INSTANCE_BODIES_PROLOGUE, ISM_INIT_INSTANCE_BODY, ISM_TICK_COMPONENT, ISM_TICK_COMPONENT_PROLOGUE,
    ISM_UPDATE_INSTANCE_TRANSFORM, ISM_UPDATE_INSTANCE_TRANSFORM_PROLOGUE, OBJ_CLASS, OBJ_FLAGS, OBJ_NAME,
    OPERATOR_DELETE, OPERATOR_NEW, PHYSX_GEOM_QUERY_OVERLAP, PHYSX_GEOM_QUERY_RAYCAST, PHYSX_GEOM_QUERY_SWEEP,
    PHYSX_GEOM_QUERY_WORLD_BOUNDS, PHYSX_MULTIQUERY_OVERLAP, PHYSX_MULTIQUERY_OVERLAP_PROLOGUE,
    PHYSX_MULTIQUERY_RAYCAST, PHYSX_MULTIQUERY_RAYCAST_PROLOGUE, PHYSX_MULTIQUERY_SWEEP,
    PHYSX_MULTIQUERY_SWEEP_PROLOGUE, PHYSX_NPSCENE_ADD_ACTOR, PHYSX_NPSCENE_ADD_ACTOR_PROLOGUE,
    PHYSX_NPSCENE_GET_NB_ACTORS, PHYSX_RIGID_STATIC_GET_NB_SHAPES, PHYSX_RIGID_STATIC_GET_SHAPES,
    PHYSX_RIGID_STATIC_SET_GLOBAL_POSE, PHYSX_SHAPE_GET_BOX_GEOM, PHYSX_SHAPE_GET_CAPSULE_GEOM,
    PHYSX_SHAPE_GET_CONVEX_GEOM, PHYSX_SHAPE_GET_FLAGS, PHYSX_SHAPE_GET_GEOM_TYPE, PHYSX_SHAPE_GET_LOCAL_POSE,
    PHYSX_SHAPE_GET_QUERY_FILTER_DATA, PHYSX_SHAPE_GET_SPHERE_GEOM, PHYSX_SHAPE_GET_TRIMESH_GEOM,
    PRIM_COMP_BODY_INSTANCE, SCENE_COMP_LOC, SCENE_COMP_QUAT, STRUCT_SUPER, WORLD_PHYS_SCENE,
};
use ark_server_abi::reflect::fname_eq_ascii;
use game_toolkit::call::{OrigSlot, fn_addr, transmute_addr};
use game_toolkit::hook::HookSpec;
use game_toolkit::ptr::GamePtr;
use game_toolkit::{Quat, Vec3};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

// Verified Linux UInstancedStaticMeshComponent / UHierarchicalInstancedStaticMeshComponent / UBodySetup offsets.
const COMP_SCALE3D_OFF: usize = 0xf0;
const COMP_MOBILITY_OFF: usize = 0x102; // 0=Static, 1=Stationary, 2=Movable
const COMP_PHYS_CREATED_OFF: usize = 0xc0; // bit 1 (0x02) = bPhysicsStateCreated
const COMP_TICK_FLAGS_39: usize = 0x39; // bit 7 (0x80) = registered tick
const STATIC_MESH_PTR_OFF: usize = 0x668;
const ISM_PER_INSTANCE_DATA: usize = 0x6e8; // TArray<FInstancedStaticMeshInstanceData> (stride 0x50)
const ISM_INSTANCE_ELEM_SIZE: usize = 0x50;
const ISM_FLAGS_760: usize = 0x760; // bit 1 (0x02) = bIsFallingTree, bit 2 (0x04) = bIgnoreVisibilityCheck
const ISM_MESH_UNSCALED_BOUNDS: usize = 0x788; // f32
const ISM_INSTANCE_BODIES: usize = 0x7b8; // TArray<FBodyInstance*>
const ISM_CURRENT_ATTACHED_IDX: usize = 0x7e8; // i32
const ISM_INSTANCES_VISIBILITY: usize = 0x7f0; // TArray<u32>
const HISM_CLUSTER_TREE_PTR: usize = 0x800; // TSharedPtr<TArray<FClusterNode>> (stride 0x28)
const HISM_SORTED_INSTANCES: usize = 0x820; // TArray<i32>
const HISM_SORTED_INSTANCES_BULK: usize = 0x830; // TArray<i32>
const BODY_INST_COLLISION_ENABLED: usize = 0x60;
const BODY_INST_RESPONSE_ARRAY: usize = 0x88;
const BODY_INST_FLAGS_98: usize = 0x98; // bit 2 = bSimulatePhysics, bit 3 = bAutoWeld
const BODY_INST_CHAR_DEBUG_REF: usize = 0x128; // SharedReferenceCount* (Linux -0x08 vs Win)
const BODY_SETUP_FLAGS_79: usize = 0x79; // bit 3 = bIsPlayerRagdoll, bit 4 = bDoubleSided, bit 5 = bGenerateNonMirrored, bit 6 = bGenerateMirrored
const FRESPONSE_CHANNEL_SIZE: usize = 12;

// Verified Linux vtable byte offsets.
const VOFF_GET_WORLD: usize = 0x110;
const VOFF_GET_BODY_SETUP: usize = 0x668;

// PhysX 3.4 flags.
const PX_QUERY_FLAG_STATIC: u16 = 0x0001;
const PX_QUERY_FLAG_PREFILTER: u16 = 0x0004;
const PX_QUERY_FLAG_POSTFILTER: u16 = 0x0008;
const PX_QUERY_FLAG_ANY_HIT: u16 = 0x0010;
const PX_QUERY_FLAG_NO_BLOCK: u16 = 0x0020;
const PX_HIT_FLAG_DISTANCE: u16 = 0x0004;
const PX_HIT_FLAG_MESH_MULTIPLE: u16 = 0x0020;
const PX_HIT_FLAG_MESH_ANY: u16 = 0x0040;
const PX_SHAPE_FLAG_SCENE_QUERY: u8 = 0x02;
const PX_HIT_NONE: u32 = 0;
const PX_HIT_TOUCH: u32 = 1;
const PX_HIT_BLOCK: u32 = 2;

/// World 2D grid cell size (8,192 cm = 81.92 m). Fine enough for tight raycast/overlap culling,
/// coarse enough to keep total grid RAM under ~3 MB across a 16 km ARK map.
pub const PHYSX_GRID_CELL_SIZE: f32 = 8_192.0;
const INV_PHYSX_GRID_CELL_SIZE: f32 = 1.0 / PHYSX_GRID_CELL_SIZE;
const MAX_CELL_COORD: i32 = 512;
const CLUSTER_LOCAL_PAD: f32 = 2.0;
const SWEEP_MAX_DIST: f32 = 100_000_000.0;
const FALLING_QUERY_ONLY_THRESHOLD: f32 = 250.0;

const STATE_MAGIC: u64 = 0x4152_4B50_5851_3031; // "ARKPXQ01"
const STATE_VERSION: u32 = 1;

/// Process-wide gen-1 shared state so `gen 1 -> gen 2` hot-swaps keep every registered lazy
/// `QueryOnly` ISM and materialized detached body intact.
#[unsafe(no_mangle)]
pub static arkfix_lazy_ism_physx_state: AtomicUsize = AtomicUsize::new(0);

static LOCAL_STATE_PTR: AtomicUsize = AtomicUsize::new(0);

type OrigOne = extern "C" fn(usize);
type OrigAdd = extern "C" fn(usize, usize) -> i32;
type OrigUpdate = extern "C" fn(usize, i32, usize, u8) -> u8;
type OrigTick = extern "C" fn(usize, f32, i32, usize);
type OrigShow = extern "C" fn(usize, i32);
type OrigRemove = extern "C" fn(usize, i32, usize) -> u8;
type OrigAddActor = extern "C" fn(usize, usize, usize);
type OrigMultiQuery<C> = extern "C" fn(
    usize,
    *const MultiQueryInput,
    *mut C,
    *const u16,
    usize,
    *const PxQueryFilterData,
    usize,
    usize,
) -> u8;

static ISM_CREATE_BODIES_ORIG: OrigSlot<OrigOne> = OrigSlot::new();
static ISM_CLEAR_BODIES_ORIG: OrigSlot<OrigOne> = OrigSlot::new();
static ISM_ADD_INSTANCE_ORIG: OrigSlot<OrigAdd> = OrigSlot::new();
static ISM_UPDATE_TRANSFORM_ORIG: OrigSlot<OrigUpdate> = OrigSlot::new();
static ISM_TICK_COMPONENT_ORIG: OrigSlot<OrigTick> = OrigSlot::new();
static HISM_SHOW_ORIG: OrigSlot<OrigShow> = OrigSlot::new();
static HISM_HIDE_ORIG: OrigSlot<OrigShow> = OrigSlot::new();
static HISM_REMOVE_ORIG: OrigSlot<OrigRemove> = OrigSlot::new();
static NPSCENE_ADD_ACTOR_ORIG: OrigSlot<OrigAddActor> = OrigSlot::new();
static MULTIQUERY_RAYCAST_ORIG: OrigSlot<OrigMultiQuery<PxRaycastCallback>> = OrigSlot::new();
static MULTIQUERY_OVERLAP_ORIG: OrigSlot<OrigMultiQuery<PxOverlapCallback>> = OrigSlot::new();
static MULTIQUERY_SWEEP_ORIG: OrigSlot<OrigMultiQuery<PxSweepCallback>> = OrigSlot::new();

thread_local! {
    static SUPPRESS_SCENE_ADD_ACTOR: Cell<bool> = const { Cell::new(false) };
    static IN_BRIDGE_QUERY: Cell<bool> = const { Cell::new(false) };
}

/// Resolves a game function address to F (same contract as 	ransmute_addr:
/// the caller guarantees ddr holds a valid F, as with the game's own ABIs).
#[inline]
fn xfn<F: Copy>(addr: usize) -> F {
    unsafe { transmute_addr(addr) }
}

#[inline]
fn load_orig<F: Copy>(slot: &OrigSlot<F>) -> F {
    slot.load().expect("ism_physx: original hook not installed")
}

/// Unaligned fail-closed read at `addr` via `GamePtr` (invalid -> `Default`).
#[inline]
unsafe fn rd<T: Copy + Default>(addr: usize) -> T {
    GamePtr::<u8>::new(addr).and_then(|g| g.read_at(0)).unwrap_or_default()
}

/// Unaligned fail-closed write at `addr` via `GamePtr`.
#[inline]
unsafe fn wr<T: Copy>(addr: usize, v: T) {
    if let Some(g) = GamePtr::<u8>::new(addr) {
        let _ = g.write_at(0, v);
    }
}

/// UE `TArray` header `(data, num)` at `base + off`.
#[inline]
unsafe fn tarray_at(base: usize, off: usize) -> (usize, i32) {
    (unsafe { rd(base + off) }, unsafe { rd(base + off + 8) })
}

#[inline]
unsafe fn set_tarray(base: usize, off: usize, data: usize, num: i32) {
    unsafe {
        wr(base + off, data);
        wr(base + off + 8, num);
        wr(base + off + 12, num);
    }
}

/// Borrowed live slice at `base + off` when its header validates against `cap`.
#[inline]
unsafe fn slice_at<T>(base: usize, off: usize, cap: usize) -> Option<&'static [T]> {
    let (data, num) = unsafe { tarray_at(base, off) };
    if data >= 0x10000 && num > 0 && (num as usize) <= cap {
        Some(unsafe { std::slice::from_raw_parts(data as *const T, num as usize) })
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Disassembly-verified PhysX 3.4 & UE4 C-ABI structs
// ---------------------------------------------------------------------------

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PxTransform { pub q: [f32; 4], pub p: [f32; 3] } // q = x,y,z,w; p = x,y,z

impl PxTransform {
    pub const IDENTITY: Self = Self {
        q: [0.0, 0.0, 0.0, 1.0],
        p: [0.0, 0.0, 0.0],
    };
}

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PxBounds3 { pub min: [f32; 3], pub max: [f32; 3] }

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PxFilterData { pub word0: u32, pub word1: u32, pub word2: u32, pub word3: u32 }

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PxQueryFilterData { pub data: PxFilterData, pub flags: u16, pub client_id: u8, pub pad: u8 }

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MultiQueryInput { pub ray_origin: *const [f32; 3], pub unit_dir: *const [f32; 3], pub max_dist: f32, pub _pad0: u32, pub geometry: *const u8, pub pose: *const PxTransform, pub inflation: f32, pub _pad1: u32 }

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxOverlapHit { pub actor: usize, pub shape: usize, pub face_index: u32, pub _pad: u32 }

#[rustfmt::skip]
impl Default for PxOverlapHit {
    fn default() -> Self { Self { actor: 0, shape: 0, face_index: u32::MAX, _pad: 0 } }
}

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxSweepHit { pub actor: usize, pub shape: usize, pub face_index: u32, pub flags: u16, pub _pad0: u16, pub position: [f32; 3], pub normal: [f32; 3], pub distance: f32, pub _pad1: u32 }

#[rustfmt::skip]
impl Default for PxSweepHit {
    fn default() -> Self { Self { actor: 0, shape: 0, face_index: u32::MAX, flags: 0, _pad0: 0, position: [0.0; 3], normal: [0.0; 3], distance: f32::MAX, _pad1: 0 } }
}

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxRaycastHit { pub actor: usize, pub shape: usize, pub face_index: u32, pub flags: u16, pub _pad0: u16, pub position: [f32; 3], pub normal: [f32; 3], pub distance: f32, pub u: f32, pub v: f32, pub _pad1: u32 }

#[rustfmt::skip]
impl Default for PxRaycastHit {
    fn default() -> Self { Self { actor: 0, shape: 0, face_index: u32::MAX, flags: 0, _pad0: 0, position: [0.0; 3], normal: [0.0; 3], distance: f32::MAX, u: 0.0, v: 0.0, _pad1: 0 } }
}

#[rustfmt::skip]
#[repr(C)]
pub struct PxRaycastCallback { pub vtable: usize, pub block: PxRaycastHit, pub has_block: u8, pub _pad: [u8; 7], pub touches: *mut PxRaycastHit, pub max_nb_touches: u32, pub nb_touches: u32 }

#[rustfmt::skip]
#[repr(C)]
pub struct PxOverlapCallback { pub vtable: usize, pub block: PxOverlapHit, pub has_block: u8, pub _pad: [u8; 7], pub touches: *mut PxOverlapHit, pub max_nb_touches: u32, pub nb_touches: u32 }

#[rustfmt::skip]
#[repr(C)]
pub struct PxSweepCallback { pub vtable: usize, pub block: PxSweepHit, pub has_block: u8, pub _pad: [u8; 7], pub touches: *mut PxSweepHit, pub max_nb_touches: u32, pub nb_touches: u32 }

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxSphereGeom { pub geom_type: i32, pub radius: f32 } // geom_type 0

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxCapsuleGeom { pub geom_type: i32, pub radius: f32, pub half_height: f32 } // geom_type 2

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxBoxGeom { pub geom_type: i32, pub half_extents: [f32; 3] } // geom_type 3

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxConvexMeshGeom { pub geom_type: i32, pub scale: [f32; 3], pub rotation: [f32; 4], pub convex_mesh: usize, pub mesh_flags: u8, pub _pad: [u8; 7] } // geom_type 4

#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxTriangleMeshGeom { pub geom_type: i32, pub scale: [f32; 3], pub rotation: [f32; 4], pub mesh_flags: u8, pub _pad: [u8; 7], pub triangle_mesh: usize } // geom_type 5

#[rustfmt::skip]
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub union ScaledPxGeom { pub sphere: PxSphereGeom, pub capsule: PxCapsuleGeom, pub bx: PxBoxGeom, pub convex: PxConvexMeshGeom, pub trimesh: PxTriangleMeshGeom, pub raw: [u8; 48] }

impl ScaledPxGeom {
    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self as *const Self as *const u8
    }
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
struct UeTransform {
    rot: [f32; 4],
    trans: [f32; 4],
    scale: [f32; 4],
}

impl UeTransform {
    fn identity_with_scale(scale: [f32; 3]) -> Self {
        Self {
            rot: [0.0, 0.0, 0.0, 1.0],
            trans: [0.0, 0.0, 0.0, 0.0],
            scale: [scale[0], scale[1], scale[2], 0.0],
        }
    }

    #[inline]
    fn to_tf3(&self) -> Transform3 {
        Transform3 {
            rot: self.rot,
            trans: [self.trans[0], self.trans[1], self.trans[2]],
            scale: [self.scale[0], self.scale[1], self.scale[2]],
        }
    }
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct AlignedFMatrix([f32; 16]);

// ---------------------------------------------------------------------------
// Pure Geometry, Scaling, Filter, DDA & Compact BVH (unit-tested offline!)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub enum ProtoGeom {
    Sphere {
        radius: f32,
    },
    Capsule {
        radius: f32,
        half_height: f32,
        is_player_ragdoll: bool,
    },
    Box {
        half_extents: [f32; 3],
    },
    Convex {
        mesh: usize,
        mesh_flags: u8,
        base_scale: [f32; 3],
    },
    TriMesh {
        mesh: usize,
        mesh_flags: u8,
    },
}

#[rustfmt::skip]
#[derive(Clone, Debug)]
pub struct ProtoShape { pub geom: ProtoGeom, pub local_pose: PxTransform, pub filter_data: PxFilterData, pub shape_flags: u8, pub proto_shape_ptr: usize, pub local_aabb: ([f32; 3], [f32; 3]) }

#[inline]
fn v3(a: [f32; 3]) -> Vec3 {
    Vec3::from_array(a)
}

#[inline]
fn q4(a: [f32; 4]) -> Quat {
    Quat::from_array(a)
}

/// Exact `UInstancedStaticMeshComponent::InitInstanceBody` (`0x2698874..0x26988bc`) +
/// `FBodyInstance::SetCollisionEnabled` (`0x2c51cc0`) classification.
#[inline]
#[rustfmt::skip]
pub fn is_query_only_instance(comp_coll: u8, is_falling_tree: bool, mesh_unscaled_bounds: f32, world_scale: [f32; 3]) -> bool { let max_s = world_scale[0].abs().max(world_scale[1].abs()).max(world_scale[2].abs()); is_falling_tree || max_s * mesh_unscaled_bounds < FALLING_QUERY_ONLY_THRESHOLD || comp_coll == 1 }

/// Exact `FBodyInstance::InitBody` (`0x2c53fa3..0x2c54015`) scale validity gate.
#[rustfmt::skip]
#[inline]
pub fn is_valid_body_scale(scale: [f32; 3], body_setup_flags_79: u8) -> bool { let s = v3(scale); if s.abs().max_element() < 1e-4 || !s.is_finite() { return false; } let det = s.x * s.y * s.z; (det >= 0.0 || (body_setup_flags_79 & 0x40) != 0) && (det <= 0.0 || (body_setup_flags_79 & 0x20) != 0) }

/// Exact `UBodySetup::AddShapesToRigidActor` (`0x2c5676b..0x2c567a9`, `0x4548a10..0x4548a30`)
/// mirror quaternion for negative Y/Z scale components on convex & triangle meshes.
#[rustfmt::skip]
#[inline]
pub fn mirror_quat_for_scale(sy: f32, sz: f32) -> [f32; 4] { match (sy > 0.0, sz > 0.0) { (true, true) => [0.0, 0.0, 0.0, 1.0], (false, false) => [1.0, 0.0, 0.0, -4.371139e-8], (false, true) => [0.0, 0.0, 1.0, -4.371139e-8], (true, false) => [0.0, 1.0, 0.0, -4.371139e-8] } }

#[rustfmt::skip]
#[inline]
pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] { (q4(a) * q4(b)).to_array() }

#[rustfmt::skip]
#[inline]
pub fn quat_normalize(q: [f32; 4]) -> [f32; 4] { if q4(q).length_squared() > 1e-12 { q4(q).normalize().to_array() } else { [0.0, 0.0, 0.0, 1.0] } }

#[rustfmt::skip]
#[inline]
pub fn compose_transform(comp: &Transform3, inst: &Transform3) -> Transform3 { let r = q4(comp.rot) * (v3(inst.trans) * v3(comp.scale)); Transform3 { rot: quat_mul(comp.rot, inst.rot), trans: (r + v3(comp.trans)).to_array(), scale: (v3(inst.scale) * v3(comp.scale)).to_array() } }

#[rustfmt::skip]
#[inline]
pub fn px_transform_mul(parent: &PxTransform, local: &PxTransform) -> PxTransform { PxTransform { q: quat_normalize(quat_mul(parent.q, local.q)), p: (v3(parent.p) + q4(parent.q) * v3(local.p)).to_array() } }

/// Scales an unscaled prototype shape to an instance's exact `world_scale` and computes its
/// world `PxTransform`, matching `UBodySetup::AddShapesToRigidActor` (`0x2c55160..0x2c56956`).
#[rustfmt::skip]
pub fn scale_proto_shape(proto: &ProtoShape, world_tf: &Transform3, neg_mesh_override: Option<usize>) -> Option<(ScaledPxGeom, PxTransform)> {
    let mut s = v3(world_tf.scale); if s.abs().max_element() < 1e-4 { s = Vec3::splat(0.1); }
    let (sx, sy, sz) = (s.x, s.y, s.z); let abs = s.abs(); let det = sx * sy * sz;
    let actor_pose = PxTransform { q: quat_normalize(world_tf.rot), p: world_tf.trans };
    let scaled_lp = |q: [f32; 4]| PxTransform { q, p: (v3(proto.local_pose.p) * s).to_array() };
    let (geom, local_pose) = match proto.geom {
        ProtoGeom::Sphere { radius } => { let min_abs = abs.min_element(); let r = radius * if min_abs < 1e-8 { 0.1 } else { min_abs }; if !r.is_finite() || r <= 0.0 { return None; } (ScaledPxGeom { sphere: PxSphereGeom { geom_type: 0, radius: r } }, scaled_lp(proto.local_pose.q)) }
        ProtoGeom::Capsule { radius, half_height, is_player_ragdoll } => { let rad_scale = abs.x.max(abs.y); let mut r = (radius * rad_scale).max(0.1); let hh = if is_player_ragdoll { (half_height * sz.abs()).max(0.1) } else { let total_half = (half_height + radius) * sz.abs(); if r > total_half { r = total_half.max(0.1); } (total_half - r).max(0.1) }; if !r.is_finite() || !hh.is_finite() { return None; } (ScaledPxGeom { capsule: PxCapsuleGeom { geom_type: 2, radius: r, half_height: hh } }, scaled_lp(proto.local_pose.q)) }
        ProtoGeom::Box { half_extents } => { let he = v3(half_extents) * abs; if !he.is_finite() || he.x <= 0.0 || he.y <= 0.0 || he.z <= 0.0 { return None; } (ScaledPxGeom { bx: PxBoxGeom { geom_type: 3, half_extents: he.to_array() } }, scaled_lp(proto.local_pose.q)) }
        ProtoGeom::Convex { mesh, mesh_flags, base_scale } => { let use_mesh = if det < 0.0 { neg_mesh_override? } else { mesh }; if use_mesh < 0x10000 || abs.x <= 0.0 || abs.y <= 0.0 || abs.z <= 0.0 { return None; }
            // Exact `UBodySetup::AddShapesToRigidActor` (`0x2c55225..0x2c55433`, `0x2c5612e..0x2c5646c`): geom scale = base_scale * |world_scale|; pose quat = mq * proto q; pose p = proto p * signed min-abs uniform scale.
            let min_abs = abs.min_element(); let min_signed = sx.min(sy).min(sz); let signed_min_abs = if min_signed < 0.0 { -min_abs } else { min_abs }; let uniform_scale = if signed_min_abs.abs() < 1e-8 { 0.1 } else { signed_min_abs }; let mq = mirror_quat_for_scale(sy, sz);
            let lp = PxTransform { q: quat_normalize(quat_mul(mq, proto.local_pose.q)), p: (v3(proto.local_pose.p) * uniform_scale).to_array() }; (ScaledPxGeom { convex: PxConvexMeshGeom { geom_type: 4, scale: (v3(base_scale) * abs).to_array(), rotation: [0.0, 0.0, 0.0, 1.0], convex_mesh: use_mesh, mesh_flags, _pad: [0; 7] } }, lp) }
        ProtoGeom::TriMesh { mesh, mesh_flags } => { let use_mesh = if det < 0.0 { neg_mesh_override? } else { mesh }; if use_mesh < 0x10000 || abs.x <= 0.0 || abs.y <= 0.0 || abs.z <= 0.0 { return None; } let mq = mirror_quat_for_scale(sy, sz); let lp = PxTransform { q: mq, p: [0.0, 0.0, 0.0] }; (ScaledPxGeom { trimesh: PxTriangleMeshGeom { geom_type: 5, scale: abs.to_array(), rotation: [0.0, 0.0, 0.0, 1.0], mesh_flags, _pad: [0; 7], triangle_mesh: use_mesh } }, lp) }
    };
    Some((geom, px_transform_mul(&actor_pose, &local_pose)))
}

/// Exact PhysX `0x3aed00f..0x3aed03a` `PxFilterData` word-mask test.
#[rustfmt::skip]
#[inline]
pub fn px_filter_data_match(query: PxFilterData, shape: PxFilterData) -> bool { (query.word0 | query.word1 | query.word2 | query.word3) == 0 || ((query.word0 & shape.word0) | (query.word1 & shape.word1) | (query.word2 & shape.word2) | (query.word3 & shape.word3)) != 0 }

/// Exact slab ray-AABB intersection returning `Some(t_enter)` in `[0.0, max_t]` on hit.
#[rustfmt::skip]
#[inline]
pub fn ray_aabb_intersect(origin: [f32; 3], dir: [f32; 3], max_t: f32, bmin: [f32; 3], bmax: [f32; 3]) -> Option<f32> {
    let (o, d, lo, hi) = (v3(origin), v3(dir), v3(bmin), v3(bmax)); let (mut tmin, mut tmax) = (0.0f32, max_t);
    for a in 0..3 { let (oa, da, loa, hia) = (o[a], d[a], lo[a], hi[a]); if da.abs() < 1e-12 { if oa < loa || oa > hia { return None; } } else { let inv = 1.0 / da; let mut t0 = (loa - oa) * inv; let mut t1 = (hia - oa) * inv; if t0 > t1 { std::mem::swap(&mut t0, &mut t1); } tmin = tmin.max(t0); tmax = tmax.min(t1); if tmin > tmax { return None; } } }
    Some(tmin)
}

/// Exact swept-AABB vs static-AABB intersection (Minkowski sum ray-vs-expanded-box) returning
/// `Some(t_enter)` in `[0.0, max_t]` on hit. Handles initial overlap (`t_enter == 0.0`).
#[rustfmt::skip]
#[inline]
pub fn swept_aabb_intersect(qmin: [f32; 3], qmax: [f32; 3], dir: [f32; 3], max_t: f32, bmin: [f32; 3], bmax: [f32; 3]) -> Option<f32> { let half = (v3(qmax) - v3(qmin)) * 0.5; ray_aabb_intersect(((v3(qmin) + v3(qmax)) * 0.5).to_array(), dir, max_t, (v3(bmin) - half).to_array(), (v3(bmax) + half).to_array()) }

/// Transforms a world ray `(origin, dir, max_t)` into component-local space.
/// Returns `(local_origin, local_dir, local_max_t)` where `local_dir` is NOT normalized so that
/// parameter `t` stays in world distance units `[0.0, max_t]`!
#[rustfmt::skip]
#[inline]
pub fn inverse_transform_ray(tf: &Transform3, origin: [f32; 3], dir: [f32; 3]) -> ([f32; 3], [f32; 3]) { let conj = q4(tf.rot).conjugate(); let inv_s = |x: f32| if x.abs() > 1e-8 { 1.0 / x } else { 0.0 }; let sc = v3(tf.scale); let inv = v3([inv_s(sc.x), inv_s(sc.y), inv_s(sc.z)]); (((conj * (v3(origin) - v3(tf.trans))) * inv).to_array(), ((conj * v3(dir)) * inv).to_array()) }

#[rustfmt::skip]
#[inline]
pub fn grid_bounds_2d(wmin: [f32; 3], wmax: [f32; 3]) -> (i32, i32, i32, i32) { let lo = (v3(wmin) * INV_PHYSX_GRID_CELL_SIZE).floor(); let hi = (v3(wmax) * INV_PHYSX_GRID_CELL_SIZE).floor(); let c = |v: i32| v.clamp(-MAX_CELL_COORD, MAX_CELL_COORD); (c(lo.x as i32), c(hi.x as i32), c(lo.y as i32), c(hi.y as i32)) }

/// 2D Amanatides-Woo DDA grid traversal along `(origin.xy, dir.xy)` up to `max_t`.
/// Calls `visit(cx, cy, t_enter)` in front-to-back order; stops early if `visit` returns `false`.
#[rustfmt::skip]
pub fn dda_2d_ray(origin: [f32; 3], dir: [f32; 3], max_t: f32, mut visit: impl FnMut(i32, i32, f32) -> bool) {
    let (o, d) = (v3(origin), v3(dir)); let (cs, inv_cs) = (PHYSX_GRID_CELL_SIZE, INV_PHYSX_GRID_CELL_SIZE);
    let (mut cx, mut cy) = ((o.x * inv_cs).floor() as i32, (o.y * inv_cs).floor() as i32);
    let (end_cx, end_cy) = (((o.x + d.x * max_t) * inv_cs).floor() as i32, ((o.y + d.y * max_t) * inv_cs).floor() as i32);
    let clamp_cell = |cx: i32, cy: i32| (cx.clamp(-MAX_CELL_COORD, MAX_CELL_COORD), cy.clamp(-MAX_CELL_COORD, MAX_CELL_COORD));
    if cx == end_cx && cy == end_cy { let (ccx, ccy) = clamp_cell(cx, cy); let _ = visit(ccx, ccy, 0.0); return; }
    let (step_x, step_y) = ((d.x > 0.0) as i32 - (d.x < 0.0) as i32, (d.y > 0.0) as i32 - (d.y < 0.0) as i32);
    let axis = |oc: f32, dc: f32, c: i32, step: i32| if step != 0 { let next = if step > 0 { (c + 1) as f32 * cs } else { c as f32 * cs }; (((next - oc) / dc).max(0.0), (cs / dc).abs()) } else { (f32::INFINITY, f32::INFINITY) };
    let (mut t_max_x, t_delta_x) = axis(o.x, d.x, cx, step_x); let (mut t_max_y, t_delta_y) = axis(o.y, d.y, cy, step_y);
    let mut t_cur = 0.0f32;
    for _ in 0..2048 { if t_cur > max_t { break; } let (ccx, ccy) = clamp_cell(cx, cy); if !visit(ccx, ccy, t_cur) { break; } if cx == end_cx && cy == end_cy { break; } if t_max_x < t_max_y { t_cur = t_max_x; t_max_x += t_delta_x; cx += step_x; } else { t_cur = t_max_y; t_max_y += t_delta_y; cy += step_y; } }
}

/// Exact PhysX `0x3aeb280` / `0x3aebb60` swap-remove of touches with `distance > block_dist`.
#[rustfmt::skip]
pub fn prune_touches_beyond_block<T: Copy>(touches: &mut [T], nb_touches: &mut u32, block_dist: f32, dist_of: impl Fn(&T) -> f32) { let mut n = (*nb_touches as usize).min(touches.len()); let mut i = 0usize; while i < n { if dist_of(&touches[i]) > block_dist { n -= 1; touches[i] = touches[n]; } else { i += 1; } } *nb_touches = n as u32; }

#[rustfmt::skip]
#[derive(Clone, Copy, Debug)]
pub struct BvhNode { pub min: [f32; 3], pub first_or_left: u32, pub max: [f32; 3], pub count: u32 }

#[derive(Clone, Debug, Default)]
pub struct CompactBvh {
    pub nodes: Vec<BvhNode>,
    pub right_child: Vec<u32>,
    pub indices: Vec<i32>,
}

impl CompactBvh {
    #[rustfmt::skip]
    pub fn build(items: &[(i32, [f32; 3], [f32; 3])]) -> Self { if items.is_empty() { return Self::default(); } let mut work: Vec<(i32, [f32; 3], [f32; 3], [f32; 3])> = items.iter().map(|&(idx, bmin, bmax)| (idx, bmin, bmax, ((v3(bmin) + v3(bmax)) * 0.5).to_array())).collect(); let mut nodes = Vec::with_capacity((items.len() / 4).max(1)); let mut right_child = Vec::with_capacity((items.len() / 4).max(1)); let mut indices = Vec::with_capacity(items.len()); Self::build_rec(&mut work, &mut nodes, &mut right_child, &mut indices, 0); Self { nodes, right_child, indices } }

    #[rustfmt::skip]
    fn push_leaf(nodes: &mut Vec<BvhNode>, right_child: &mut Vec<u32>, indices: &mut Vec<i32>, slice: &[(i32, [f32; 3], [f32; 3], [f32; 3])], bmin: Vec3, bmax: Vec3) -> u32 { let node_idx = nodes.len() as u32; let first = indices.len() as u32; indices.extend(slice.iter().map(|t| t.0)); nodes.push(BvhNode { min: bmin.to_array(), first_or_left: first, max: bmax.to_array(), count: slice.len() as u32 }); right_child.push(0); node_idx }

    #[rustfmt::skip]
    fn build_rec(slice: &mut [(i32, [f32; 3], [f32; 3], [f32; 3])], nodes: &mut Vec<BvhNode>, right_child: &mut Vec<u32>, indices: &mut Vec<i32>, depth: u32) -> u32 {
        let (mut bmin, mut bmax, mut cmin, mut cmax) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY), Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        for &(_, imin, imax, c) in slice.iter() { bmin = bmin.min(v3(imin)); bmax = bmax.max(v3(imax)); cmin = cmin.min(v3(c)); cmax = cmax.max(v3(c)); }
        let ext = cmax - cmin; let axis = if ext.x >= ext.y && ext.x >= ext.z { 0 } else if ext.y >= ext.z { 1 } else { 2 };
        if slice.len() <= 8 || depth >= 28 || ext[axis] < 1e-4 { return Self::push_leaf(nodes, right_child, indices, slice, bmin, bmax); }
        let mid_val = (cmin[axis] + cmax[axis]) * 0.5; let mut mid = 0usize;
        for i in 0..slice.len() { if slice[i].3[axis] < mid_val { slice.swap(i, mid); mid += 1; } }
        if mid == 0 || mid == slice.len() { mid = slice.len() / 2; }
        let node_idx = nodes.len() as u32; nodes.push(BvhNode { min: bmin.to_array(), first_or_left: 0, max: bmax.to_array(), count: 0 }); right_child.push(0);
        let (left_s, right_s) = slice.split_at_mut(mid); let left_idx = Self::build_rec(left_s, nodes, right_child, indices, depth + 1); let right_idx = Self::build_rec(right_s, nodes, right_child, indices, depth + 1);
        nodes[node_idx as usize].first_or_left = left_idx; right_child[node_idx as usize] = right_idx; node_idx
    }

    #[rustfmt::skip]
    pub fn traverse_aabb(&self, qmin: [f32; 3], qmax: [f32; 3], mut on_inst: impl FnMut(i32) -> bool) { if self.nodes.is_empty() { return; } let mut stack = [0u32; 64]; let mut sp = 1usize; stack[0] = 0; while sp > 0 { sp -= 1; let ni = stack[sp] as usize; let n = &self.nodes[ni]; if !aabb_overlaps(n.min, n.max, qmin, qmax) { continue; } if n.count > 0 { let s = n.first_or_left as usize; for &idx in &self.indices[s..s + n.count as usize] { if !on_inst(idx) { return; } } } else if sp + 2 <= stack.len() { stack[sp] = self.right_child[ni]; stack[sp + 1] = n.first_or_left; sp += 2; } } }

    /// Shared front-to-back traversal for ray and sweep queries: `hit` returns the node's
    /// `t_enter` under the (possibly shrinking) `max_t`; nearer children pop first.
    #[rustfmt::skip]
    #[inline(always)]
    fn traverse_t(&self, hit: impl Fn(&BvhNode, f32) -> Option<f32>, max_t: &mut f32, mut on_inst: impl FnMut(i32, &mut f32) -> bool) {
        if self.nodes.is_empty() { return; } let Some(t0) = hit(&self.nodes[0], *max_t) else { return };
        let mut stack = [(0u32, 0.0f32); 64]; let mut sp = 1usize; stack[0] = (0, t0);
        while sp > 0 { sp -= 1; let (ni_u, nt) = stack[sp]; if nt > *max_t { continue; } let (ni, n) = (ni_u as usize, &self.nodes[ni_u as usize]);
            if n.count > 0 { let s = n.first_or_left as usize; for &idx in &self.indices[s..s + n.count as usize] { if !on_inst(idx, max_t) { return; } } } else { let li = n.first_or_left as usize; let ri = self.right_child[ni] as usize; let tl = hit(&self.nodes[li], *max_t); let tr = hit(&self.nodes[ri], *max_t);
                match (tl, tr) { (Some(a), Some(b)) => { if sp + 2 <= stack.len() { if a <= b { stack[sp] = (ri as u32, b); stack[sp + 1] = (li as u32, a); } else { stack[sp] = (li as u32, a); stack[sp + 1] = (ri as u32, b); } sp += 2; } } (Some(a), None) => { if sp < stack.len() { stack[sp] = (li as u32, a); sp += 1; } } (None, Some(b)) => { if sp < stack.len() { stack[sp] = (ri as u32, b); sp += 1; } } (None, None) => {} } } }
    }

    #[rustfmt::skip]
    pub fn traverse_ray(&self, origin: [f32; 3], dir: [f32; 3], max_t: &mut f32, on_inst: impl FnMut(i32, &mut f32) -> bool) { self.traverse_t(|n, mt| ray_aabb_intersect(origin, dir, mt, n.min, n.max), max_t, on_inst) }

    #[rustfmt::skip]
    pub fn traverse_sweep(&self, qmin: [f32; 3], qmax: [f32; 3], dir: [f32; 3], max_t: &mut f32, on_inst: impl FnMut(i32, &mut f32) -> bool) { self.traverse_t(|n, mt| swept_aabb_intersect(qmin, qmax, dir, mt, n.min, n.max), max_t, on_inst) }
}

#[rustfmt::skip]
#[inline]
fn pad_lo(n: &FClusterNode, pad: f32) -> [f32; 3] { (v3(n.bound_min) - Vec3::splat(pad)).to_array() }

#[rustfmt::skip]
#[inline]
fn pad_hi(n: &FClusterNode, pad: f32) -> [f32; 3] { (v3(n.bound_max) + Vec3::splat(pad)).to_array() }

/// Shared `FClusterNode` tree walk: `hit(node, *max_t)` gates entry (at `Some(t)`),
/// leaves call `on_leaf(first, last, max_t)`; with `sort`, newly pushed children are
/// ordered so the nearest `t` pops first (ray/sweep), otherwise plain LIFO (AABB).
#[rustfmt::skip]
#[inline(always)]
fn traverse_cluster_gen<F: Fn(&FClusterNode, f32) -> Option<f32>, L: FnMut(i32, i32, &mut f32) -> bool>(nodes: &[FClusterNode], sort: bool, max_t: &mut f32, hit: F, mut on_leaf: L) {
    if nodes.is_empty() { return; } let mut stack = [(0usize, 0.0f32); 128]; let Some(t0) = hit(&nodes[0], *max_t) else { return }; let mut sp = 1usize; stack[0] = (0, t0);
    while sp > 0 { sp -= 1; let (ni, nt) = stack[sp]; if nt > *max_t || ni >= nodes.len() { continue; } let n = &nodes[ni];
        if n.first_child < 0 { if !on_leaf(n.first_instance, n.last_instance, max_t) { return; } } else { let fc = n.first_child as usize; let lc = (n.last_child as usize).min(nodes.len().saturating_sub(1)); let base_sp = sp; for c in fc..=lc { if let Some(tc) = hit(&nodes[c], *max_t) && sp < stack.len() { stack[sp] = (c, tc); sp += 1; } } if sort && sp > base_sp + 1 { stack[base_sp..sp].sort_unstable_by(|a, b| b.1.total_cmp(&a.1)); } } }
}

/// Traverses an HISM `FClusterNode` tree against a component-local ray `(origin, dir, max_t)`.
#[rustfmt::skip]
pub fn traverse_cluster_tree_ray(nodes: &[FClusterNode], origin: [f32; 3], dir: [f32; 3], pad: f32, max_t: &mut f32, on_leaf: impl FnMut(i32, i32, &mut f32) -> bool) { traverse_cluster_gen(nodes, true, max_t, |n, mt| ray_aabb_intersect(origin, dir, mt, pad_lo(n, pad), pad_hi(n, pad)), on_leaf) }

/// Traverses an HISM `FClusterNode` tree against a component-local swept AABB `(qmin, qmax, dir, max_t)`.
#[rustfmt::skip]
pub fn traverse_cluster_tree_sweep(nodes: &[FClusterNode], qmin: [f32; 3], qmax: [f32; 3], dir: [f32; 3], pad: f32, max_t: &mut f32, on_leaf: impl FnMut(i32, i32, &mut f32) -> bool) { traverse_cluster_gen(nodes, true, max_t, |n, mt| swept_aabb_intersect(qmin, qmax, dir, mt, pad_lo(n, pad), pad_hi(n, pad)), on_leaf) }

/// Traverses an HISM `FClusterNode` tree against a component-local query AABB `[lmin, lmax]`.
#[rustfmt::skip]
pub fn traverse_cluster_tree_aabb(nodes: &[FClusterNode], lmin: [f32; 3], lmax: [f32; 3], pad: f32, mut on_leaf: impl FnMut(i32, i32) -> bool) { let mut dummy = 0.0f32; traverse_cluster_gen(nodes, false, &mut dummy, |n, _| aabb_overlaps(pad_lo(n, pad), pad_hi(n, pad), lmin, lmax).then_some(0.0), |f, l, _| on_leaf(f, l)) }

// ---------------------------------------------------------------------------
// Shared Gen-1 State
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct DetachedHitBody {
    body_inst: usize,
    actor: usize,
    /// Up to 8 inline shape pointers (covers 99.99% of meshes without heap allocation).
    shapes: [usize; 8],
    nb_shapes: u8,
}

enum AccelMode {
    /// Use the HISM's `ClusterTree` + `SortedInstances` / `SortedInstancesBulk` directly in `ArkCas`.
    HismClusterTree,
    /// Compact flat BVH built over `QueryOnly` instances' component-local AABBs.
    CompactBvh(CompactBvh),
    /// Tiny component (`<= 16` QueryOnly instances): direct index list.
    SmallList(Vec<i32>),
}

#[rustfmt::skip]
struct IsmPhysxEntry {
    ism: usize, px_scene: usize, phys_scene: usize, body_setup: usize, body_setup_flags_79: u8, num_instances: i32,
    all_query_only: bool, query_only_bits: Vec<u64>, world_min: [f32; 3], world_max: [f32; 3],
    grid_bounds: (i32, i32, i32, i32), proto_body: usize, proto_actor: usize, proto_shapes: Vec<ProtoShape>,
    neg_proto_body: usize, neg_mesh_ptrs: Vec<Option<usize>>, mesh_local_min: [f32; 3], mesh_local_max: [f32; 3],
    cluster_pad: f32, accel: AccelMode,
}

impl IsmPhysxEntry {
    #[inline]
    fn is_query_only(&self, idx: i32) -> bool {
        if idx < 0 || idx >= self.num_instances {
            return false;
        }
        if self.all_query_only {
            return true;
        }
        let wi = (idx as usize) >> 6;
        let bit = (idx as u32) & 63;
        self.query_only_bits.get(wi).is_some_and(|w| (*w & (1u64 << bit)) != 0)
    }
}

#[rustfmt::skip]
struct LazyIsmPhysxInner {
    entries: Vec<Option<Arc<IsmPhysxEntry>>>, free_ids: Vec<u32>, ism_to_id: HashMap<usize, u32>,
    grid: HashMap<(usize, i32, i32), Vec<u32>>, scene_counts: HashMap<usize, u32>, is_hism_cls_cache: HashMap<usize, bool>,
}

#[rustfmt::skip]
struct DetachedCacheInner {
    bodies: HashMap<(usize, i32), DetachedHitBody>, by_ism: HashMap<usize, Vec<i32>>, silenced_overrides: HashSet<(usize, i32)>,
}

game_toolkit::counters!(
    StatCounters,
    StatCountersSnapshot,
    stat_isms_registered,
    stat_isms_pure,
    stat_isms_mixed,
    stat_isms_empty,
    stat_deferred_bodies,
    stat_empty_bodies_skipped,
    stat_solid_bodies,
    stat_detached_materialized,
    stat_raycast_queries,
    stat_overlap_queries,
    stat_sweep_queries,
    stat_raycast_hits,
    stat_overlap_hits,
    stat_sweep_hits,
    stat_prefilter_skips,
    stat_bvh_nodes,
    stat_resp_freed_bytes
);

#[repr(C)]
struct SharedIsmPhysxState {
    magic: u64,
    version: u32,
    struct_size: u32,
    counters: StatCounters,
    inner: RwLock<LazyIsmPhysxInner>,
    detached: Mutex<DetachedCacheInner>,
}

#[rustfmt::skip]
#[derive(Default, Debug, Clone, Copy)]
pub struct IsmPhysxStats { pub isms_registered: u64, pub isms_pure: u64, pub isms_mixed: u64, pub isms_empty: u64, pub deferred_bodies: u64, pub empty_bodies_skipped: u64, pub solid_bodies: u64, pub detached_materialized: u64, pub raycast_queries: u64, pub overlap_queries: u64, pub sweep_queries: u64, pub raycast_hits: u64, pub overlap_hits: u64, pub sweep_hits: u64, pub prefilter_skips: u64, pub bvh_nodes: u64, pub grid_cells: u64, pub resp_freed_bytes: u64 }

fn shared_state() -> &'static SharedIsmPhysxState {
    let p = LOCAL_STATE_PTR.load(Ordering::Acquire);
    if p != 0 {
        return unsafe { &*(p as *const SharedIsmPhysxState) };
    }
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_lazy_ism_physx_state".as_ptr()) };
    let slot: &AtomicUsize = if !sym.is_null() {
        unsafe { &*(sym as *const AtomicUsize) }
    } else {
        &arkfix_lazy_ism_physx_state
    };
    let existing = slot.load(Ordering::Acquire);
    if existing != 0 {
        let hdr = unsafe { &*(existing as *const SharedIsmPhysxState) };
        if hdr.magic == STATE_MAGIC
            && hdr.version == STATE_VERSION
            && hdr.struct_size == std::mem::size_of::<SharedIsmPhysxState>() as u32
        {
            LOCAL_STATE_PTR.store(existing, Ordering::Release);
            return hdr;
        }
    }
    let boxed = Box::new(SharedIsmPhysxState {
        magic: STATE_MAGIC,
        version: STATE_VERSION,
        struct_size: std::mem::size_of::<SharedIsmPhysxState>() as u32,
        counters: StatCounters::new(),
        inner: RwLock::new(LazyIsmPhysxInner {
            entries: Vec::with_capacity(8192),
            free_ids: Vec::new(),
            ism_to_id: HashMap::with_capacity(8192),
            grid: HashMap::with_capacity(8192),
            scene_counts: HashMap::with_capacity(8),
            is_hism_cls_cache: HashMap::with_capacity(64),
        }),
        detached: Mutex::new(DetachedCacheInner {
            bodies: HashMap::with_capacity(1024),
            by_ism: HashMap::with_capacity(256),
            silenced_overrides: HashSet::new(),
        }),
    });
    let raw = Box::into_raw(boxed) as usize;
    match slot.compare_exchange(existing, raw, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => {
            LOCAL_STATE_PTR.store(raw, Ordering::Release);
            unsafe { &*(raw as *const SharedIsmPhysxState) }
        }
        Err(actual) => {
            unsafe { drop(Box::from_raw(raw as *mut SharedIsmPhysxState)) };
            LOCAL_STATE_PTR.store(actual, Ordering::Release);
            unsafe { &*(actual as *const SharedIsmPhysxState) }
        }
    }
}

pub fn stats() -> IsmPhysxStats {
    let st = shared_state();
    let s = st.counters.snapshot();
    let grid_cells = st.inner.read().map(|g| g.grid.len() as u64).unwrap_or(0);
    IsmPhysxStats {
        isms_registered: s.stat_isms_registered,
        isms_pure: s.stat_isms_pure,
        isms_mixed: s.stat_isms_mixed,
        isms_empty: s.stat_isms_empty,
        deferred_bodies: s.stat_deferred_bodies,
        empty_bodies_skipped: s.stat_empty_bodies_skipped,
        solid_bodies: s.stat_solid_bodies,
        detached_materialized: s.stat_detached_materialized,
        raycast_queries: s.stat_raycast_queries,
        overlap_queries: s.stat_overlap_queries,
        sweep_queries: s.stat_sweep_queries,
        raycast_hits: s.stat_raycast_hits,
        overlap_hits: s.stat_overlap_hits,
        sweep_hits: s.stat_sweep_hits,
        prefilter_skips: s.stat_prefilter_skips,
        bvh_nodes: s.stat_bvh_nodes,
        grid_cells,
        resp_freed_bytes: s.stat_resp_freed_bytes,
    }
}

fn lazy_ism_physx_enabled() -> bool {
    active(BIT_RAM_OPT)
        && !std::env::var("ARKFIX_NO_LAZY_ISM_PHYSX")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

// ---------------------------------------------------------------------------
// Live UE4 & PhysX C-ABI wrappers
// ---------------------------------------------------------------------------

#[rustfmt::skip]
#[inline]
unsafe fn ue_free(ptr: usize) { xfn::<extern "C" fn(usize)>(FMEMORY_FREE)(ptr) }
#[rustfmt::skip]
#[inline]
unsafe fn ue_realloc(ptr: usize, bytes: usize, align: u32) -> usize { xfn::<extern "C" fn(usize, usize, u32) -> usize>(FMEMORY_REALLOC)(ptr, bytes, align) }
#[rustfmt::skip]
#[inline]
unsafe fn cpp_new(size: usize) -> usize { xfn::<extern "C" fn(usize) -> usize>(OPERATOR_NEW)(size) }
#[rustfmt::skip]
#[inline]
unsafe fn cpp_delete(ptr: usize) { xfn::<extern "C" fn(usize)>(OPERATOR_DELETE)(ptr) }
#[rustfmt::skip]
#[inline]
unsafe fn ism_get_world(ism: usize) -> usize { let Some(gp) = GamePtr::<u8>::new(ism) else { return 0 }; let Some(f) = gp.vcall::<extern "C" fn(usize) -> usize>(VOFF_GET_WORLD) else { return 0 }; f(ism) }
#[rustfmt::skip]
#[inline]
unsafe fn ism_get_body_setup(ism: usize) -> usize { let Some(gp) = GamePtr::<u8>::new(ism) else { return 0 }; let Some(f) = gp.vcall::<extern "C" fn(usize) -> usize>(VOFF_GET_BODY_SETUP) else { return 0 }; f(ism) }
#[rustfmt::skip]
#[inline]
unsafe fn phys_scene_get_px_scene(phys_scene: usize, scene_type: u32) -> usize { if phys_scene < 0x10000 { return 0; } xfn::<extern "C" fn(usize, u32) -> usize>(FPHYS_SCENE_GET_PX_SCENE)(phys_scene, scene_type) }

/// Returns `(static_actors, dynamic_actors)` in the live game world's `PST_Sync` PhysX scene.
#[rustfmt::skip]
pub unsafe fn game_world_px_actor_counts() -> (u32, u32) { let world = ark_server_abi::world::game_world(); if world < 0x10000 { return (0, 0); } let phys_scene: usize = unsafe { rd(world + WORLD_PHYS_SCENE) }; let px_scene = unsafe { phys_scene_get_px_scene(phys_scene, 0) }; if px_scene < 0x10000 { return (0, 0); } let get_nb = xfn::<extern "C" fn(usize, *const u16) -> u32>(PHYSX_NPSCENE_GET_NB_ACTORS); let flag_static: u16 = 1; let flag_dynamic: u16 = 2; (get_nb(px_scene, &flag_static), get_nb(px_scene, &flag_dynamic)) }

#[rustfmt::skip]
#[inline]
unsafe fn read_comp_transform(comp: usize) -> Transform3 { Transform3 { rot: unsafe { rd(comp + SCENE_COMP_QUAT) }, trans: unsafe { rd(comp + SCENE_COMP_LOC) }, scale: unsafe { rd(comp + COMP_SCALE3D_OFF) } } }

#[rustfmt::skip]
#[inline]
unsafe fn read_instance_local_tf(inst_data: usize, idx: i32) -> Transform3 { let src = (inst_data + (idx as usize) * ISM_INSTANCE_ELEM_SIZE) as *const f32; let mut mat = AlignedFMatrix([0.0; 16]); unsafe { std::ptr::copy_nonoverlapping(src, mat.0.as_mut_ptr(), 16) }; let mut out = UeTransform { rot: [0.0; 4], trans: [0.0; 4], scale: [1.0; 4] }; xfn::<extern "C" fn(*mut UeTransform, *const AlignedFMatrix)>(FTRANSFORM_FROM_MATRIX)(&mut out, &mat); out.to_tf3() }

#[rustfmt::skip]
#[inline]
unsafe fn ism_is_visible(ism: usize, idx: i32) -> bool { if (unsafe { rd::<u8>(ism + ISM_FLAGS_760) } & 0x04) != 0 { return true; } match unsafe { slice_at::<u32>(ism, ISM_INSTANCES_VISIBILITY, 4_000_000) } { Some(words) => is_instance_visible_bits(false, words, idx), None => true } }

#[rustfmt::skip]
#[inline]
unsafe fn free_body_response_array(body: usize) -> u64 { if body < 0x10000 { return 0; } let (r_data, r_num) = unsafe { tarray_at(body, BODY_INST_RESPONSE_ARRAY) }; let r_max: i32 = unsafe { rd(body + BODY_INST_RESPONSE_ARRAY + 12) }; if r_data >= 0x10000 && !cas::is_cas_ptr(r_data) && r_num >= 0 && r_max >= r_num && r_max <= 64 { unsafe { ue_free(r_data); set_tarray(body, BODY_INST_RESPONSE_ARRAY, 0, 0); } return (r_max as u64) * (FRESPONSE_CHANNEL_SIZE as u64); } 0 }

/// Exact destruction of a heap-allocated `FBodyInstance` matching `ClearAllInstanceBodies` (`0x2698aa0..0x2698af5`).
#[rustfmt::skip]
unsafe fn destroy_body_instance(body: usize) {
    if body < 0x10000 { return; } xfn::<extern "C" fn(usize)>(FBODY_INSTANCE_TERM_BODY)(body);
    let ref_cnt: usize = unsafe { rd(body + BODY_INST_CHAR_DEBUG_REF) };
    if ref_cnt >= 0x10000 { let strong = unsafe { rd::<i32>(ref_cnt) } - 1; unsafe { wr(ref_cnt, strong) }; if strong == 0 { let obj: usize = unsafe { rd(ref_cnt + 8) }; let dtor_addr: usize = unsafe { rd(ref_cnt + 16) }; if dtor_addr >= 0x10000 { xfn::<extern "C" fn(usize)>(dtor_addr)(obj); } let weak = unsafe { rd::<i32>(ref_cnt + 4) } - 1; unsafe { wr(ref_cnt + 4, weak) }; if weak == 0 { unsafe { cpp_delete(ref_cnt) }; } } }
    let r_data: usize = unsafe { rd(body + BODY_INST_RESPONSE_ARRAY) }; if r_data >= 0x10000 && !cas::is_cas_ptr(r_data) { unsafe { ue_free(r_data) }; } unsafe { cpp_delete(body) };
}

#[rustfmt::skip]
#[inline]
unsafe fn px_shape_get_local_pose(shape: usize) -> PxTransform { let mut out = PxTransform::IDENTITY; xfn::<extern "C" fn(*mut PxTransform, usize) -> *mut PxTransform>(PHYSX_SHAPE_GET_LOCAL_POSE)(&mut out, shape); out }
#[rustfmt::skip]
#[inline]
unsafe fn px_shape_get_flags(shape: usize) -> u8 { let mut out = 0u8; xfn::<extern "C" fn(*mut u8, usize) -> *mut u8>(PHYSX_SHAPE_GET_FLAGS)(&mut out, shape); out }
#[rustfmt::skip]
#[inline]
unsafe fn px_shape_get_query_filter_data(shape: usize) -> PxFilterData { xfn::<extern "C" fn(usize) -> PxFilterData>(PHYSX_SHAPE_GET_QUERY_FILTER_DATA)(shape) } // Verified `0x3aee9e0`: reads `[shape + 0x50]` / `[shape + 0x58]`.
#[rustfmt::skip]
#[inline]
unsafe fn px_shape_get_geom_type(shape: usize) -> i32 { xfn::<extern "C" fn(usize) -> i32>(PHYSX_SHAPE_GET_GEOM_TYPE)(shape) }
#[rustfmt::skip]
#[inline]
unsafe fn px_shape_get_geom<T>(addr: usize, shape: usize, out: *mut T) -> bool { xfn::<extern "C" fn(usize, *mut T) -> bool>(addr)(shape, out) }
#[rustfmt::skip]
#[inline]
unsafe fn px_geom_world_bounds(geom_ptr: *const u8, pose: &PxTransform, inflation: f32) -> PxBounds3 { let mut out = PxBounds3::default(); xfn::<extern "C" fn(*mut PxBounds3, *const u8, *const PxTransform, f32) -> *mut PxBounds3>(PHYSX_GEOM_QUERY_WORLD_BOUNDS)(&mut out, geom_ptr, pose as *const PxTransform, inflation); out }

type GeomRaycastFn = extern "C" fn(
    *const [f32; 3],
    *const [f32; 3],
    *const u8,
    *const PxTransform,
    f32,
    *const u16,
    u32,
    *mut PxRaycastHit,
) -> u32;
type GeomSweepFn = extern "C" fn(
    *const [f32; 3],
    f32,
    *const u8,
    *const PxTransform,
    *const u8,
    *const PxTransform,
    *mut PxSweepHit,
    *const u16,
    f32,
) -> bool;

#[rustfmt::skip]
#[inline]
unsafe fn px_geom_raycast(origin: &[f32; 3], unit_dir: &[f32; 3], geom: *const u8, pose: &PxTransform, max_dist: f32, hit_flags: &u16, max_hits: u32, out_hits: *mut PxRaycastHit) -> u32 { xfn::<GeomRaycastFn>(PHYSX_GEOM_QUERY_RAYCAST)(origin, unit_dir, geom, pose, max_dist, hit_flags, max_hits, out_hits) }
#[rustfmt::skip]
#[inline]
unsafe fn px_geom_overlap(geom0: *const u8, pose0: &PxTransform, geom1: *const u8, pose1: &PxTransform) -> bool { xfn::<extern "C" fn(*const u8, *const PxTransform, *const u8, *const PxTransform) -> bool>(PHYSX_GEOM_QUERY_OVERLAP)(geom0, pose0, geom1, pose1) }
#[rustfmt::skip]
#[inline]
unsafe fn px_geom_sweep(unit_dir: &[f32; 3], distance: f32, geom0: *const u8, pose0: &PxTransform, geom1: *const u8, pose1: &PxTransform, out_hit: *mut PxSweepHit, hit_flags: &u16, inflation: f32) -> bool { xfn::<GeomSweepFn>(PHYSX_GEOM_QUERY_SWEEP)(unit_dir, distance, geom0, pose0, geom1, pose1, out_hit, hit_flags, inflation) }
#[rustfmt::skip]
#[inline]
unsafe fn px_prefilter(filter_call: usize, query_data: &PxFilterData, shape: usize, actor: usize, hit_flags: &mut u16) -> u32 { type PrefilterFn = extern "C" fn(usize, *const PxFilterData, usize, usize, *mut u16) -> u32; let Some(f) = GamePtr::<u8>::new(filter_call).and_then(|g| g.vcall::<PrefilterFn>(0)) else { return PX_HIT_BLOCK; }; f(filter_call, query_data, shape, actor, hit_flags) }
#[rustfmt::skip]
#[inline]
unsafe fn px_postfilter(filter_call: usize, query_data: &PxFilterData, hit_ptr: *const u8) -> u32 { type PostfilterFn = extern "C" fn(usize, *const PxFilterData, *const u8) -> u32; let Some(f) = GamePtr::<u8>::new(filter_call).and_then(|g| g.vcall::<PostfilterFn>(8)) else { return PX_HIT_BLOCK; }; f(filter_call, query_data, hit_ptr) }

enum ProtoBuildResult {
    Ok(usize, usize, Vec<usize>),
    /// `InitBody` created no `PxRigidActor` / 0 collision shapes for this `BodySetup` + scale.
    NoShapes,
    /// Allocation failure or >64 shapes (fall back to native).
    Unsupported,
}

/// Builds a detached `FBodyInstance` + `NpRigidStatic` + `NpShape`s (NOT inserted into `PxScene`)
/// at the given `UeTransform` and `QueryOnly` collision enabled.
#[rustfmt::skip]
unsafe fn build_detached_proto_body_detailed(ism: usize, body_setup: usize, phys_scene: usize, tf: &UeTransform, instance_idx: i32) -> ProtoBuildResult {
    let body = unsafe { cpp_new(FBODY_INSTANCE_SIZE) }; if body < 0x10000 { return ProtoBuildResult::Unsupported; }
    xfn::<extern "C" fn(usize)>(FBODY_INSTANCE_CTOR)(body); xfn::<extern "C" fn(usize, usize)>(FBODY_INSTANCE_COPY_PROPS)(body, ism + PRIM_COMP_BODY_INSTANCE); xfn::<extern "C" fn(usize, i32, u8)>(FBODY_INSTANCE_SET_COLL_ENABLED)(body, 1, 0); // QueryOnly
    let init_body = xfn::<extern "C" fn(usize, usize, *const UeTransform, usize, usize, usize)>(FBODY_INSTANCE_INIT_BODY);
    unsafe { wr::<i32>(body, instance_idx); let f98: u8 = rd(body + BODY_INST_FLAGS_98); wr(body + BODY_INST_FLAGS_98, f98 & !0x0c); } // !bSimulatePhysics & !bAutoWeld
    SUPPRESS_SCENE_ADD_ACTOR.with(|c| c.set(true)); init_body(body, body_setup, tf as *const UeTransform, ism, phys_scene, 0); SUPPRESS_SCENE_ADD_ACTOR.with(|c| c.set(false));
    let _ = unsafe { free_body_response_array(body) };
    let actor: usize = unsafe { rd(body + FBODY_INSTANCE_RIGID_ACTOR_SYNC) }; if actor < 0x10000 { unsafe { destroy_body_instance(body) }; return ProtoBuildResult::NoShapes; }
    let get_nb = xfn::<extern "C" fn(usize) -> u32>(PHYSX_RIGID_STATIC_GET_NB_SHAPES); let get_shapes = xfn::<extern "C" fn(usize, *mut usize, u32, u32) -> u32>(PHYSX_RIGID_STATIC_GET_SHAPES);
    let nb = get_nb(actor) as usize; if nb == 0 { unsafe { destroy_body_instance(body) }; return ProtoBuildResult::NoShapes; } if nb > 64 { unsafe { destroy_body_instance(body) }; return ProtoBuildResult::Unsupported; }
    let mut shapes = vec![0usize; nb]; let got = get_shapes(actor, shapes.as_mut_ptr(), nb as u32, 0) as usize; shapes.truncate(got);
    if shapes.is_empty() { unsafe { destroy_body_instance(body) }; return ProtoBuildResult::NoShapes; }
    ProtoBuildResult::Ok(body, actor, shapes)
}

#[rustfmt::skip]
unsafe fn build_detached_proto_body(ism: usize, body_setup: usize, phys_scene: usize, tf: &UeTransform, instance_idx: i32) -> Option<(usize, usize, Vec<usize>)> { match unsafe { build_detached_proto_body_detailed(ism, body_setup, phys_scene, tf, instance_idx) } { ProtoBuildResult::Ok(b, a, s) => Some((b, a, s)), _ => None } }

#[rustfmt::skip]
unsafe fn extract_proto_shapes(shapes: &[usize], body_setup_flags_79: u8) -> Option<Vec<ProtoShape>> {
    let is_ragdoll = (body_setup_flags_79 & 0x08) != 0; let mut out = Vec::with_capacity(shapes.len());
    for &s in shapes { if s < 0x10000 { return None; } let local_pose = unsafe { px_shape_get_local_pose(s) }; let filter_data = unsafe { px_shape_get_query_filter_data(s) }; let shape_flags = unsafe { px_shape_get_flags(s) }; let mut g = ScaledPxGeom { raw: [0u8; 48] };
        let geom = match unsafe { px_shape_get_geom_type(s) } {
            0 => { if !unsafe { px_shape_get_geom(PHYSX_SHAPE_GET_SPHERE_GEOM, s, &mut g.sphere) } { return None; } ProtoGeom::Sphere { radius: unsafe { g.sphere.radius } } }
            2 => { if !unsafe { px_shape_get_geom(PHYSX_SHAPE_GET_CAPSULE_GEOM, s, &mut g.capsule) } { return None; } ProtoGeom::Capsule { radius: unsafe { g.capsule.radius }, half_height: unsafe { g.capsule.half_height }, is_player_ragdoll: is_ragdoll } }
            3 => { if !unsafe { px_shape_get_geom(PHYSX_SHAPE_GET_BOX_GEOM, s, &mut g.bx) } { return None; } ProtoGeom::Box { half_extents: unsafe { g.bx.half_extents } } }
            4 => { if !unsafe { px_shape_get_geom(PHYSX_SHAPE_GET_CONVEX_GEOM, s, &mut g.convex) } || unsafe { g.convex.convex_mesh } < 0x10000 { return None; } ProtoGeom::Convex { mesh: unsafe { g.convex.convex_mesh }, mesh_flags: unsafe { g.convex.mesh_flags }, base_scale: unsafe { g.convex.scale } } }
            5 => { if !unsafe { px_shape_get_geom(PHYSX_SHAPE_GET_TRIMESH_GEOM, s, &mut g.trimesh) } || unsafe { g.trimesh.triangle_mesh } < 0x10000 { return None; } ProtoGeom::TriMesh { mesh: unsafe { g.trimesh.triangle_mesh }, mesh_flags: unsafe { g.trimesh.mesh_flags } } }
            _ => return None,
        };
        let b = unsafe { px_geom_world_bounds(g.as_ptr(), &local_pose, 1.0) }; out.push(ProtoShape { geom, local_pose, filter_data, shape_flags, proto_shape_ptr: s, local_aabb: (b.min, b.max) }); }
    Some(out)
}

/// Lazily materializes a real detached `(FBodyInstance, NpRigidStatic, NpShape*)` for `(ism, idx)`
/// on an actual scene-query hit, and caches it for future hits & `FHitResult::BodyInstance` lifetime.
#[rustfmt::skip]
unsafe fn get_or_materialize_detached_body(entry: &IsmPhysxEntry, idx: i32) -> Option<DetachedHitBody> {
    let st = shared_state(); if let Ok(g) = st.detached.lock() && let Some(&cached) = g.bodies.get(&(entry.ism, idx)) { return Some(cached); }
    let (inst_data, inst_num) = unsafe { tarray_at(entry.ism, ISM_PER_INSTANCE_DATA) }; if inst_data < 0x10000 || idx < 0 || idx >= inst_num { return None; }
    let comp_tf = unsafe { read_comp_transform(entry.ism) }; let inst_tf = unsafe { read_instance_local_tf(inst_data, idx) }; let world_tf = compose_transform(&comp_tf, &inst_tf);
    let ue_tf = UeTransform { rot: world_tf.rot, trans: [world_tf.trans[0], world_tf.trans[1], world_tf.trans[2], 0.0], scale: [world_tf.scale[0], world_tf.scale[1], world_tf.scale[2], 0.0] };
    let (body, actor, shape_vec) = unsafe { build_detached_proto_body(entry.ism, entry.body_setup, entry.phys_scene, &ue_tf, idx)? };
    let mut shapes = [0usize; 8]; let nb = shape_vec.len().min(8); shapes[..nb].copy_from_slice(&shape_vec[..nb]);
    let rec = DetachedHitBody { body_inst: body, actor, shapes, nb_shapes: nb as u8 };
    let Ok(mut g) = st.detached.lock() else { unsafe { destroy_body_instance(body) }; return None };
    if let Some(&race) = g.bodies.get(&(entry.ism, idx)) { drop(g); unsafe { destroy_body_instance(body) }; return Some(race); }
    g.bodies.insert((entry.ism, idx), rec); g.by_ism.entry(entry.ism).or_default().push(idx); st.counters.stat_detached_materialized.fetch_add(1, Ordering::Relaxed); Some(rec)
}

#[rustfmt::skip]
fn class_is_hism_cached(cls: usize, cache: &mut HashMap<usize, bool>) -> bool { if cls < 0x10000 { return false; } if let Some(&v) = cache.get(&cls) { return v; } let mut cur = cls; let mut found = false; for _ in 0..32 { if cur < 0x10000 { break; } let name_idx: i32 = unsafe { rd(cur + OBJ_NAME) }; if fname_eq_ascii(name_idx, b"HierarchicalInstancedStaticMeshComponent") { found = true; break; } cur = unsafe { rd(cur + STRUCT_SUPER) }; } cache.insert(cls, found); found }

#[rustfmt::skip]
#[inline]
fn for_each_cell(gb: (i32, i32, i32, i32), mut f: impl FnMut(i32, i32)) { let (cx0, cx1, cy0, cy1) = gb; for cx in cx0..=cx1 { for cy in cy0..=cy1 { f(cx, cy); } } }

#[rustfmt::skip]
fn grid_insert_entry(grid: &mut HashMap<(usize, i32, i32), Vec<u32>>, px_scene: usize, id: u32, gb: (i32, i32, i32, i32)) { for_each_cell(gb, |cx, cy| { let v = grid.entry((px_scene, cx, cy)).or_default(); if !v.contains(&id) { v.push(id); } }); }

#[rustfmt::skip]
fn grid_remove_entry(grid: &mut HashMap<(usize, i32, i32), Vec<u32>>, px_scene: usize, id: u32, gb: (i32, i32, i32, i32)) { for_each_cell(gb, |cx, cy| { if let Some(v) = grid.get_mut(&(px_scene, cx, cy)) { if let Some(pos) = v.iter().position(|&x| x == id) { v.swap_remove(pos); } if v.is_empty() { grid.remove(&(px_scene, cx, cy)); } } }); }

#[rustfmt::skip]
unsafe fn unregister_ism(ism: usize) {
    let st = shared_state(); if st.counters.stat_isms_registered.load(Ordering::Relaxed) == 0 { return; }
    let removed_entry: Option<Arc<IsmPhysxEntry>> = { let Ok(mut g) = st.inner.write() else { return }; let Some(id) = g.ism_to_id.remove(&ism) else { return }; let entry = g.entries[id as usize].take(); g.free_ids.push(id); if let Some(ref e) = entry && !e.proto_shapes.is_empty() { grid_remove_entry(&mut g.grid, e.px_scene, id, e.grid_bounds); if let Some(cnt) = g.scene_counts.get_mut(&e.px_scene) { *cnt = cnt.saturating_sub(1); if *cnt == 0 { g.scene_counts.remove(&e.px_scene); } } } entry };
    let detached_to_free: Vec<usize> = { let Ok(mut d) = st.detached.lock() else { return }; let mut out = Vec::new(); if let Some(idxs) = d.by_ism.remove(&ism) { for idx in idxs { d.silenced_overrides.remove(&(ism, idx)); if let Some(rec) = d.bodies.remove(&(ism, idx)) { out.push(rec.body_inst); } } } out };
    for body in detached_to_free { unsafe { destroy_body_instance(body) }; }
    if let Some(e) = removed_entry { unsafe { if e.proto_body >= 0x10000 { destroy_body_instance(e.proto_body); } if e.neg_proto_body >= 0x10000 { destroy_body_instance(e.neg_proto_body); } } }
}

/// Checks whether `ism` currently has a valid HISM `ClusterTree` + `SortedInstances`/`SortedInstancesBulk`.
#[rustfmt::skip]
unsafe fn read_hism_cluster_tree(ism: usize, inst_num: i32) -> Option<(&'static [FClusterNode], &'static [i32])> { let cluster_arr: usize = unsafe { rd(ism + HISM_CLUSTER_TREE_PTR) }; if cluster_arr < 0x10000 { return None; } let nodes = unsafe { slice_at::<FClusterNode>(cluster_arr, 0, 2_000_000) }?; let sorted = unsafe { slice_at::<i32>(ism, HISM_SORTED_INSTANCES, 2_000_000) }.filter(|s| s.len() as i32 == inst_num).or_else(|| unsafe { slice_at::<i32>(ism, HISM_SORTED_INSTANCES_BULK, 2_000_000) }.filter(|s| s.len() as i32 == inst_num))?; Some((nodes, sorted)) }

// ---------------------------------------------------------------------------
// Core ISM Lifecycle Hooks
// ---------------------------------------------------------------------------

#[rustfmt::skip]
extern "C" fn hook_npscene_add_actor(scene: usize, actor: usize, bvh: usize) { if SUPPRESS_SCENE_ADD_ACTOR.with(|c| c.get()) { return; } load_orig(&NPSCENE_ADD_ACTOR_ORIG)(scene, actor, bvh); }

#[rustfmt::skip]
#[inline]
unsafe fn set_instance_bodies_empty(ism: usize) { let (old_data, _) = unsafe { tarray_at(ism, ISM_INSTANCE_BODIES) }; if old_data >= 0x10000 { let _ = unsafe { ue_realloc(old_data, 0, 0) }; } unsafe { set_tarray(ism, ISM_INSTANCE_BODIES, 0, 0) }; }

#[rustfmt::skip]
fn insert_entry(st: &SharedIsmPhysxState, entry: Arc<IsmPhysxEntry>, to_grid: bool) { let (ism, px_scene, gb) = (entry.ism, entry.px_scene, entry.grid_bounds); if let Ok(mut g) = st.inner.write() { let id = if let Some(fid) = g.free_ids.pop() { g.entries[fid as usize] = Some(entry); fid } else { let id = g.entries.len() as u32; g.entries.push(Some(entry)); id }; g.ism_to_id.insert(ism, id); if to_grid { grid_insert_entry(&mut g.grid, px_scene, id, gb); *g.scene_counts.entry(px_scene).or_insert(0) += 1; } } }

/// Registers an ISM whose `BodySetup` produces zero PhysX actors/shapes across all `num` instances
/// (e.g., `(bs_flags_79 & 0x20) == 0` with all positive scales, or `InitBody` producing 0 shapes).
/// Leaves `InstanceBodies` empty (0 B) instead of allocating `num * 344 B` dead `FBodyInstance`
/// shells with `RigidActorSync == NULL`. Not inserted into the 2D query grid (0 query overhead),
/// yet registered in `ism_to_id` so `with_empty_bodies_guard` protects all ISM/HISM lifecycle hooks.
#[rustfmt::skip]
unsafe fn register_zero_shape_ism(ism: usize, px_scene: usize, phys_scene: usize, body_setup: usize, bs_flags_79: u8, num: i32) {
    unsafe { set_instance_bodies_empty(ism) };
    #[rustfmt::skip]
    let entry = Arc::new(IsmPhysxEntry { ism, px_scene, phys_scene, body_setup, body_setup_flags_79: bs_flags_79, num_instances: num, all_query_only: false, query_only_bits: Vec::new(), world_min: [0.0; 3], world_max: [0.0; 3], grid_bounds: (0, -1, 0, -1), proto_body: 0, proto_actor: 0, proto_shapes: Vec::new(), neg_proto_body: 0, neg_mesh_ptrs: Vec::new(), mesh_local_min: [0.0; 3], mesh_local_max: [0.0; 3], cluster_pad: 0.0, accel: AccelMode::SmallList(Vec::new()) });
    let st = shared_state(); insert_entry(st, entry, false);
    st.counters.stat_isms_registered.fetch_add(1, Ordering::Relaxed); st.counters.stat_isms_empty.fetch_add(1, Ordering::Relaxed); st.counters.stat_empty_bodies_skipped.fetch_add(num.max(0) as u64, Ordering::Relaxed);
}

/// Replaces `UInstancedStaticMeshComponent::CreateAllInstanceBodies` (`0x2698930`):
/// - Keeps 100% of solid `QueryAndPhysics` / `PhysicsOnly` instances as native PhysX bodies (and frees
///   their dead `ResponseArray` copies).
/// - Defers all `QueryOnly` instances to our spatial query bridge with 0 per-instance PhysX allocation.
#[rustfmt::skip]
extern "C" fn hook_ism_create_all_instance_bodies(ism: usize) {
    let orig: OrigOne = load_orig(&ISM_CREATE_BODIES_ORIG);
    macro_rules! bail { () => {{ orig(ism); unsafe { free_all_ism_response_arrays(ism) }; return; }}; }
    if !lazy_ism_physx_enabled() || ism < 0x10000 { orig(ism); if active(BIT_RAM_OPT) && ism >= 0x10000 { unsafe { free_all_ism_response_arrays(ism) }; } return; }
    unsafe { unregister_ism(ism) }; // Always unregister any prior registration on rebuild.
    let static_mesh: usize = unsafe { rd(ism + STATIC_MESH_PTR_OFF) }; let (inst_data, num) = unsafe { tarray_at(ism, ISM_PER_INSTANCE_DATA) };
    let mobility: u8 = unsafe { rd(ism + COMP_MOBILITY_OFF) }; let tick_reg = (unsafe { rd::<u8>(ism + COMP_TICK_FLAGS_39) } & 0x80) != 0; let cur_attached: i32 = unsafe { rd(ism + ISM_CURRENT_ATTACHED_IDX) };
    if static_mesh < 0x10000 || inst_data < 0x10000 || num <= 0 || num > 5_000_000 || mobility == 2 || (tick_reg && cur_attached == 0) { bail!(); } // Movable uses PxAggregate; keep native
    let body_setup = unsafe { ism_get_body_setup(ism) }; let world = unsafe { ism_get_world(ism) }; if body_setup < 0x10000 || world < 0x10000 { bail!(); }
    let phys_scene: usize = unsafe { rd(world + WORLD_PHYS_SCENE) }; let px_scene = unsafe { phys_scene_get_px_scene(phys_scene, 0) }; if phys_scene < 0x10000 || px_scene < 0x10000 { bail!(); }
    let comp_coll: u8 = unsafe { rd(ism + PRIM_COMP_BODY_INSTANCE + BODY_INST_COLLISION_ENABLED) }; let is_falling_tree = (unsafe { rd::<u8>(ism + ISM_FLAGS_760) } & 0x02) != 0;
    let mesh_unscaled_bounds: f32 = unsafe { rd(ism + ISM_MESH_UNSCALED_BOUNDS) }; let bs_flags_79: u8 = unsafe { rd(body_setup + BODY_SETUP_FLAGS_79) }; let comp_tf = unsafe { read_comp_transform(ism) };
    // Fast pre-pass: classify each instance into QueryOnly vs Solid vs Invalid.
    let n = num as usize; let mut query_only_indices: Vec<i32> = Vec::new(); let mut solid_indices: Vec<i32> = Vec::new(); let (mut any_neg_det, mut all_valid_are_qo) = (false, true);
    for i in 0..num { let inst_tf = unsafe { read_instance_local_tf(inst_data, i) }; let world_tf = compose_transform(&comp_tf, &inst_tf); if !is_valid_body_scale(world_tf.scale, bs_flags_79) { continue; } if is_query_only_instance(comp_coll, is_falling_tree, mesh_unscaled_bounds, world_tf.scale) { query_only_indices.push(i); if world_tf.scale[0] * world_tf.scale[1] * world_tf.scale[2] < 0.0 { any_neg_det = true; } } else { all_valid_are_qo = false; solid_indices.push(i); } }
    if query_only_indices.is_empty() && solid_indices.is_empty() { unsafe { register_zero_shape_ism(ism, px_scene, phys_scene, body_setup, bs_flags_79, num) }; return; } // All failed scale validity: skip dead FBodyInstance shells.
    if query_only_indices.is_empty() { orig(ism); unsafe { free_all_ism_response_arrays(ism) }; shared_state().counters.stat_solid_bodies.fetch_add(solid_indices.len() as u64, Ordering::Relaxed); return; } // 100% solid: native untouched.
    // Build ONE detached prototype FBodyInstance + PxShape(s) at Scale3D = (1, 1, 1).
    let pos_tf = UeTransform::identity_with_scale([1.0, 1.0, 1.0]);
    let (proto_body, proto_actor, proto_shape_ptrs) = match unsafe { build_detached_proto_body_detailed(ism, body_setup, phys_scene, &pos_tf, 0) } {
        ProtoBuildResult::Ok(b, a, s) => (b, a, s),
        ProtoBuildResult::NoShapes => { let neg_also_empty = if any_neg_det { match unsafe { build_detached_proto_body_detailed(ism, body_setup, phys_scene, &UeTransform::identity_with_scale([-1.0, 1.0, 1.0]), 0) } { ProtoBuildResult::NoShapes => true, ProtoBuildResult::Ok(nb, _, _) => { unsafe { destroy_body_instance(nb) }; false } ProtoBuildResult::Unsupported => false } } else { true }; if neg_also_empty { unsafe { register_zero_shape_ism(ism, px_scene, phys_scene, body_setup, bs_flags_79, num) }; return; } orig(ism); unsafe { free_all_ism_response_arrays(ism) }; return; }
        ProtoBuildResult::Unsupported => { orig(ism); unsafe { free_all_ism_response_arrays(ism) }; return; } // >64 shapes / alloc failure: native fallback.
    };
    let Some(proto_shapes) = (unsafe { extract_proto_shapes(&proto_shape_ptrs, bs_flags_79) }) else { unsafe { destroy_body_instance(proto_body) }; bail!(); };
    // If any QueryOnly instance has negative determinant scale, also extract mirrored meshes once.
    let mut neg_proto_body = 0usize; let mut neg_mesh_ptrs: Vec<Option<usize>> = vec![None; proto_shapes.len()];
    if any_neg_det { let neg_tf = UeTransform::identity_with_scale([-1.0, 1.0, 1.0]); if let Some((nb, _na, nshapes)) = unsafe { build_detached_proto_body(ism, body_setup, phys_scene, &neg_tf, 0) } { if let Some(np) = unsafe { extract_proto_shapes(&nshapes, bs_flags_79) } && np.len() == proto_shapes.len() { neg_proto_body = nb; for (i, s) in np.iter().enumerate() { neg_mesh_ptrs[i] = match s.geom { ProtoGeom::Convex { mesh, .. } => Some(mesh), ProtoGeom::TriMesh { mesh, .. } => Some(mesh), _ => None }; } } else { unsafe { destroy_body_instance(nb) }; } } }
    // Union of unscaled prototype shapes' local AABBs.
    let (mut mesh_local_min, mut mesh_local_max) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    for ps in &proto_shapes { mesh_local_min = mesh_local_min.min(v3(ps.local_aabb.0)); mesh_local_max = mesh_local_max.max(v3(ps.local_aabb.1)); }
    if !mesh_local_min.x.is_finite() { mesh_local_min = Vec3::splat(-100.0); mesh_local_max = Vec3::splat(100.0); }
    let (mesh_local_min, mesh_local_max) = (mesh_local_min.to_array(), mesh_local_max.to_array());
    let st = shared_state(); let ism_cls: usize = unsafe { rd(ism + OBJ_CLASS) }; let is_hism = st.inner.write().map(|mut g| class_is_hism_cached(ism_cls, &mut g.is_hism_cls_cache)).unwrap_or(false);
    // Determine acceleration structure & component world AABB.
    let has_cluster_tree = is_hism && unsafe { read_hism_cluster_tree(ism, num) }.is_some(); let mut cluster_pad = CLUSTER_LOCAL_PAD;
    let (accel, world_min, world_max) = if has_cluster_tree { let (nodes, _) = unsafe { read_hism_cluster_tree(ism, num) }.unwrap(); let root = &nodes[0]; let shape_extent = (v3(mesh_local_max) - v3(mesh_local_min)).max_element(); cluster_pad = (shape_extent * 0.05).clamp(CLUSTER_LOCAL_PAD, 128.0); let (wmin, wmax) = transform_aabb(&comp_tf, root.bound_min, root.bound_max, cluster_pad); (AccelMode::HismClusterTree, wmin, wmax) } else { let (mut wmin, mut wmax) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)); let mut items = Vec::with_capacity(query_only_indices.len()); for &i in &query_only_indices { let inst_tf = unsafe { read_instance_local_tf(inst_data, i) }; let (lmin, lmax) = transform_aabb(&inst_tf, mesh_local_min, mesh_local_max, 1.0); items.push((i, lmin, lmax)); let world_tf = compose_transform(&comp_tf, &inst_tf); let (imin, imax) = transform_aabb(&world_tf, mesh_local_min, mesh_local_max, 1.0); wmin = wmin.min(v3(imin)); wmax = wmax.max(v3(imax)); } let accel = if query_only_indices.len() <= 16 { AccelMode::SmallList(query_only_indices.clone()) } else { let bvh = CompactBvh::build(&items); st.counters.stat_bvh_nodes.fetch_add(bvh.nodes.len() as u64, Ordering::Relaxed); AccelMode::CompactBvh(bvh) }; (accel, wmin.to_array(), wmax.to_array()) };
    if !world_min[0].is_finite() || !world_max[0].is_finite() { unsafe { destroy_body_instance(proto_body); if neg_proto_body >= 0x10000 { destroy_body_instance(neg_proto_body); } } bail!(); }
    // InstanceBodies: pure QueryOnly -> 0-byte empty; mixed -> native solid bodies only.
    let mut resp_freed = 0u64;
    if solid_indices.is_empty() { unsafe { set_instance_bodies_empty(ism) }; } else { let bytes = n * 8; let (old_data, _) = unsafe { tarray_at(ism, ISM_INSTANCE_BODIES) }; let new_data = unsafe { ue_realloc(old_data, bytes, 0) }; if new_data < 0x10000 { unsafe { destroy_body_instance(proto_body); if neg_proto_body >= 0x10000 { destroy_body_instance(neg_proto_body); } } bail!(); } unsafe { std::ptr::write_bytes(new_data as *mut u8, 0, bytes); set_tarray(ism, ISM_INSTANCE_BODIES, new_data, num); } let ctor = xfn::<extern "C" fn(usize)>(FBODY_INSTANCE_CTOR); let init_inst = xfn::<extern "C" fn(usize, i32, usize)>(ISM_INIT_INSTANCE_BODY); for &si in &solid_indices { let body = unsafe { cpp_new(FBODY_INSTANCE_SIZE) }; if body < 0x10000 { continue; } ctor(body); unsafe { wr(new_data + (si as usize) * 8, body) }; init_inst(ism, si, body); resp_freed += unsafe { free_body_response_array(body) }; } }
    if resp_freed > 0 { st.counters.stat_resp_freed_bytes.fetch_add(resp_freed, Ordering::Relaxed); }
    let query_only_bits = if all_valid_are_qo && query_only_indices.len() == n { Vec::new() } else { let mut bits = vec![0u64; (n + 63) / 64]; for &qi in &query_only_indices { let u = qi as usize; bits[u >> 6] |= 1u64 << (u & 63); } bits };
    let all_query_only = query_only_bits.is_empty(); let grid_bounds = grid_bounds_2d(world_min, world_max);
    #[rustfmt::skip]
    let entry = Arc::new(IsmPhysxEntry { ism, px_scene, phys_scene, body_setup, body_setup_flags_79: bs_flags_79, num_instances: num, all_query_only, query_only_bits, world_min, world_max, grid_bounds, proto_body, proto_actor, proto_shapes, neg_proto_body, neg_mesh_ptrs, mesh_local_min, mesh_local_max, cluster_pad, accel });
    insert_entry(st, entry, true);
    st.counters.stat_isms_registered.fetch_add(1, Ordering::Relaxed);
    if solid_indices.is_empty() { st.counters.stat_isms_pure.fetch_add(1, Ordering::Relaxed); } else { st.counters.stat_isms_mixed.fetch_add(1, Ordering::Relaxed); }
    st.counters.stat_deferred_bodies.fetch_add(query_only_indices.len() as u64, Ordering::Relaxed); st.counters.stat_solid_bodies.fetch_add(solid_indices.len() as u64, Ordering::Relaxed);
}

#[rustfmt::skip]
unsafe fn free_all_ism_response_arrays(ism: usize) { let (bodies_data, bodies_num) = unsafe { tarray_at(ism, ISM_INSTANCE_BODIES) }; if bodies_data < 0x10000 || bodies_num <= 0 || bodies_num > 10_000_000 { return; } let mut freed = 0u64; for i in 0..(bodies_num as usize) { let body: usize = unsafe { rd(bodies_data + i * 8) }; freed += unsafe { free_body_response_array(body) }; } if freed > 0 { shared_state().counters.stat_resp_freed_bytes.fetch_add(freed, Ordering::Relaxed); } }

#[rustfmt::skip]
extern "C" fn hook_ism_clear_all_instance_bodies(ism: usize) { if ism >= 0x10000 { unsafe { unregister_ism(ism) }; } load_orig(&ISM_CLEAR_BODIES_ORIG)(ism); }

#[rustfmt::skip]
#[inline]
fn is_registered_ism(ism: usize) -> bool { if ism < 0x10000 { return false; } let st = shared_state(); if st.counters.stat_isms_registered.load(Ordering::Relaxed) == 0 { return false; } st.inner.read().map(|g| g.ism_to_id.contains_key(&ism)).unwrap_or(false) }

/// Temporarily clears `bPhysicsStateCreated` (`[ism+0xc0] & 2`) around `f` when `ism` is a pure
/// `QueryOnly` ISM with 0-byte `InstanceBodies` so HISM `ShowInstance`/`HideInstance`/`RemoveInstance`
/// and `ISM::TickComponent` never dereference NULL `InstanceBodies.Data`.
#[rustfmt::skip]
#[inline]
unsafe fn with_empty_bodies_guard<R>(ism: usize, f: impl FnOnce() -> R) -> R { let bodies_num: i32 = unsafe { rd(ism + ISM_INSTANCE_BODIES + 8) }; let phys_byte: u8 = unsafe { rd(ism + COMP_PHYS_CREATED_OFF) }; if bodies_num == 0 && (phys_byte & 0x02) != 0 && is_registered_ism(ism) { unsafe { wr(ism + COMP_PHYS_CREATED_OFF, phys_byte & !0x02) }; let r = f(); let cur: u8 = unsafe { rd(ism + COMP_PHYS_CREATED_OFF) }; unsafe { wr(ism + COMP_PHYS_CREATED_OFF, cur | 0x02) }; r } else { f() } }

#[rustfmt::skip]
fn set_silenced(ism: usize, idx: i32, silenced: bool) { if ism >= 0x10000 && idx >= 0 && is_registered_ism(ism) { if let Ok(mut d) = shared_state().detached.lock() { if silenced { d.silenced_overrides.insert((ism, idx)); } else { d.silenced_overrides.remove(&(ism, idx)); } if let Some(&rec) = d.bodies.get(&(ism, idx)) { unsafe { wr(rec.body_inst + FBODY_INSTANCE_IS_SILENCED, silenced as u8) }; } } } }

#[rustfmt::skip]
extern "C" fn hook_hism_show_instance(ism: usize, idx: i32) { let orig: OrigShow = load_orig(&HISM_SHOW_ORIG); unsafe { with_empty_bodies_guard(ism, || orig(ism, idx)) }; set_silenced(ism, idx, false); }
#[rustfmt::skip]
extern "C" fn hook_hism_hide_instance(ism: usize, idx: i32) { let orig: OrigShow = load_orig(&HISM_HIDE_ORIG); unsafe { with_empty_bodies_guard(ism, || orig(ism, idx)) }; set_silenced(ism, idx, true); }
#[rustfmt::skip]
extern "C" fn hook_hism_remove_instance(ism: usize, idx: i32, force: usize) -> u8 { let orig: OrigRemove = load_orig(&HISM_REMOVE_ORIG); let r = unsafe { with_empty_bodies_guard(ism, || orig(ism, idx, force)) }; set_silenced(ism, idx, true); r }
#[rustfmt::skip]
extern "C" fn hook_ism_tick_component(ism: usize, dt: f32, tick_type: i32, tick_fn: usize) { let orig: OrigTick = load_orig(&ISM_TICK_COMPONENT_ORIG); unsafe { with_empty_bodies_guard(ism, || orig(ism, dt, tick_type, tick_fn)) }; }

#[rustfmt::skip]
extern "C" fn hook_ism_add_instance(ism: usize, tf: usize) -> i32 {
    let orig: OrigAdd = load_orig(&ISM_ADD_INSTANCE_ORIG);
    if ism >= 0x10000 && is_registered_ism(ism) { let bodies_num: i32 = unsafe { rd(ism + ISM_INSTANCE_BODIES + 8) }; let inst_num: i32 = unsafe { rd(ism + ISM_PER_INSTANCE_DATA + 8) };
        if bodies_num < inst_num { let idx = unsafe { with_empty_bodies_guard(ism, || orig(ism, tf)) }; if (unsafe { rd::<u8>(ism + COMP_PHYS_CREATED_OFF) } & 0x02) != 0 { hook_ism_create_all_instance_bodies(ism); } return idx; } // Append with phys-created cleared, then rebuild.
        let idx = orig(ism, tf); if (unsafe { rd::<u8>(ism + COMP_PHYS_CREATED_OFF) } & 0x02) != 0 { hook_ism_create_all_instance_bodies(ism); } return idx; }
    orig(ism, tf)
}

#[rustfmt::skip]
extern "C" fn hook_ism_update_instance_transform(ism: usize, idx: i32, new_tf: usize, world_space: u8) -> u8 {
    let orig: OrigUpdate = load_orig(&ISM_UPDATE_TRANSFORM_ORIG);
    if ism >= 0x10000 && idx >= 0 && is_registered_ism(ism) { let (bodies_data, bodies_num) = unsafe { tarray_at(ism, ISM_INSTANCE_BODIES) }; let has_native_body = idx < bodies_num && bodies_data >= 0x10000 && unsafe { rd::<usize>(bodies_data + (idx as usize) * 8) } >= 0x10000;
        if !has_native_body { let phys_byte: u8 = unsafe { rd(ism + COMP_PHYS_CREATED_OFF) }; unsafe { wr(ism + COMP_PHYS_CREATED_OFF, phys_byte & !0x02) }; let r = orig(ism, idx, new_tf, world_space); let cur: u8 = unsafe { rd(ism + COMP_PHYS_CREATED_OFF) }; unsafe { wr(ism + COMP_PHYS_CREATED_OFF, cur | (phys_byte & 0x02)) };
            if r != 0 { let (inst_data, inst_num) = unsafe { tarray_at(ism, ISM_PER_INSTANCE_DATA) }; if inst_data >= 0x10000 && idx < inst_num { let comp_tf = unsafe { read_comp_transform(ism) }; let inst_tf = unsafe { read_instance_local_tf(inst_data, idx) }; let wtf = compose_transform(&comp_tf, &inst_tf); if let Ok(d) = shared_state().detached.lock() && let Some(&rec) = d.bodies.get(&(ism, idx)) { let pose = PxTransform { q: quat_normalize(wtf.rot), p: wtf.trans }; xfn::<extern "C" fn(usize, *const PxTransform, u8)>(PHYSX_RIGID_STATIC_SET_GLOBAL_POSE)(rec.actor, &pose, 1); } } }
            return r; } }
    orig(ism, idx, new_tf, world_space)
}

// ---------------------------------------------------------------------------
// Component-level PreFilter & Per-Instance Spatial Bridge Queries
// ---------------------------------------------------------------------------

#[inline]
#[rustfmt::skip]
fn is_instance_silenced_override(ism: usize, idx: i32) -> bool { shared_state().detached.lock().map(|d| !d.silenced_overrides.is_empty() && d.silenced_overrides.contains(&(ism, idx))).unwrap_or(false) }

/// Evaluates component-level `PxFilterData` + `PxQueryFilterCallback::preFilter` ONCE per shape
/// on an ISM component. Returns `false` if ALL shapes are rejected (`eNONE`), allowing us to skip
/// an entire 10,000-instance HISM in ~10 ns without touching `ClusterTree` or `PerInstanceSMData`!
#[rustfmt::skip]
unsafe fn eval_component_prefilter(entry: &IsmPhysxEntry, filter_data: &PxQueryFilterData, filter_call: usize, base_hit_flags: u16, max_nb_touches: u32, out_hit_types: &mut [u32; 16], out_hit_flags: &mut [u16; 16]) -> bool {
    let n = entry.proto_shapes.len().min(16); let do_prefilter = (filter_data.flags & PX_QUERY_FLAG_PREFILTER) != 0 && filter_call >= 0x10000;
    let default_type = if (filter_data.flags & PX_QUERY_FLAG_NO_BLOCK) != 0 || max_nb_touches > 0 { PX_HIT_TOUCH } else { PX_HIT_BLOCK }; let mut any_pass = false;
    for i in 0..n { let ps = &entry.proto_shapes[i]; if (ps.shape_flags & PX_SHAPE_FLAG_SCENE_QUERY) == 0 { out_hit_types[i] = PX_HIT_NONE; continue; } if !px_filter_data_match(filter_data.data, ps.filter_data) { out_hit_types[i] = PX_HIT_NONE; continue; }
        let mut hf = base_hit_flags; let ht = if do_prefilter { unsafe { px_prefilter(filter_call, &filter_data.data, ps.proto_shape_ptr, entry.proto_actor, &mut hf) } } else { default_type };
        let ht = if ht == PX_HIT_BLOCK && (filter_data.flags & PX_QUERY_FLAG_NO_BLOCK) != 0 { PX_HIT_TOUCH } else { ht }; out_hit_types[i] = ht; out_hit_flags[i] = hf; if ht != PX_HIT_NONE { any_pass = true; } }
    any_pass
}

/// Calls `hit_call->processTouches(slice, count)` through its virtual table slot 0.
#[rustfmt::skip]
#[inline]
unsafe fn call_process_touches<H>(vtable: usize, hit_call: usize, ptr: *const H, count: u32) -> bool { if vtable < 0x10000 || count == 0 { return false; } let f = xfn::<extern "C" fn(usize, *const H, u32) -> bool>(unsafe { rd(vtable) }); f(hit_call, ptr, count) }

#[rustfmt::skip]
struct Prep { ism: usize, inst_data: usize, inst_num: i32, shape_ht: [u32; 16], shape_hf: [u16; 16] }

/// Per-entry preamble shared by all three query hooks: invalid-object / instance-array
/// guards plus the component-level prefilter. `None` skips the entry (counting prefilter
/// skips exactly as the original inline code did).
#[rustfmt::skip]
unsafe fn prep_entry(entry: &IsmPhysxEntry, filter_data: &PxQueryFilterData, filter_call: usize, base_hit_flags: u16, max_nb_touches: u32, st: &SharedIsmPhysxState) -> Option<Prep> {
    let ism = entry.ism; if (unsafe { rd::<u32>(ism + OBJ_FLAGS) } & INVALID_OBJ_FLAGS) != 0 { return None; }
    let (inst_data, inst_num) = unsafe { tarray_at(ism, ISM_PER_INSTANCE_DATA) }; if inst_data < 0x10000 || inst_num <= 0 || inst_num > 5_000_000 { return None; }
    let mut prep = Prep { ism, inst_data, inst_num, shape_ht: [0; 16], shape_hf: [0; 16] };
    if !unsafe { eval_component_prefilter(entry, filter_data, filter_call, base_hit_flags, max_nb_touches, &mut prep.shape_ht, &mut prep.shape_hf) } { st.counters.stat_prefilter_skips.fetch_add(1, Ordering::Relaxed); return None; }
    Some(prep)
}

/// Instance prologue shared by all query test closures: query-only + visibility +
/// silenced-override gates, then the instance world transform.
#[rustfmt::skip]
unsafe fn instance_world_tf(entry: &IsmPhysxEntry, prep: &Prep, comp_tf: &Transform3, idx: i32) -> Option<Transform3> { if !entry.is_query_only(idx) || idx >= prep.inst_num { return None; } if !unsafe { ism_is_visible(prep.ism, idx) } || is_instance_silenced_override(prep.ism, idx) { return None; } let inst_tf = unsafe { read_instance_local_tf(prep.inst_data, idx) }; Some(compose_transform(comp_tf, &inst_tf)) }

/// Lazily materializes the detached body for `(entry, idx)` (retrying while uncached,
/// exactly like the original per-shape `detached_opt` pattern) and selects its shape.
#[rustfmt::skip]
#[inline]
fn det_actor_shape(entry: &IsmPhysxEntry, idx: i32, cache: &mut Option<DetachedHitBody>, si: usize) -> Option<(usize, usize)> { if cache.is_none() { *cache = unsafe { get_or_materialize_detached_body(entry, idx) }; } let det = cache.as_ref()?; Some((det.actor, if si < det.nb_shapes as usize { det.shapes[si] } else { det.shapes[0] })) }

/// Postfilter + `NO_BLOCK` downgrade shared by all three hooks; `PX_HIT_NONE` rejects.
#[rustfmt::skip]
#[inline]
unsafe fn resolve_ht(do_postfilter: bool, filter_call: usize, fd: &PxFilterData, hit_ptr: *const u8, ht_pre: u32, no_block: bool) -> u32 { let ht = if do_postfilter { unsafe { px_postfilter(filter_call, fd, hit_ptr) } } else { ht_pre }; if ht == PX_HIT_BLOCK && no_block { PX_HIT_TOUCH } else { ht } }

/// Serves one resolved hit into a PhysX callback (block or touch, with touch flushing).
/// Returns `false` when traversal must stop (`anyHit`, or an overlap block).
/// `max_t` is nullable: raycast/sweep pass their live distance cap, overlap passes null.
#[rustfmt::skip]
#[allow(clippy::too_many_arguments)]
unsafe fn serve_hit<H: Copy>(cb_ptr: usize, vtable: usize, touches: *mut H, max_nb: u32, nb: &mut u32, block: &mut H, has_block: &mut u8, hit: H, ht: u32, dist: f32, max_t: *mut f32, block_ok: bool, touch_ok: bool, any_hit: bool, block_stops: bool, stat: &AtomicU64, added: &mut bool, flushed: &mut bool, updated_block: &mut bool, stop: &mut bool) -> bool {
    if ht == PX_HIT_BLOCK { if block_ok { *block = hit; *has_block = 1; if !max_t.is_null() { unsafe { *max_t = dist }; } *updated_block = true; *added = true; stat.fetch_add(1, Ordering::Relaxed); if any_hit || block_stops { *stop = true; return false; } } true }
    else if ht == PX_HIT_TOUCH { if max_nb > 0 && !touches.is_null() && touch_ok { if *nb >= max_nb { if unsafe { call_process_touches(vtable, cb_ptr, touches, *nb) } { *nb = 0; *flushed = true; } else { return true; } } unsafe { *touches.add(*nb as usize) = hit }; *nb += 1; *added = true; stat.fetch_add(1, Ordering::Relaxed); if any_hit { *stop = true; return false; } } else if any_hit { *added = true; *stop = true; return false; } true }
    else { true }
}

/// End-of-query touch handling shared by all three hooks: prune touches beyond the
/// block (raycast/sweep only, `prune_dist = Some(..)`), then flush newly added touches.
#[rustfmt::skip]
unsafe fn finalize_touches<H: Copy>(cb_ptr: usize, vtable: usize, touches: *mut H, max_nb: u32, nb: &mut u32, initial: u32, flushed: bool, prune_dist: Option<f32>, dist_of: impl Fn(&H) -> f32) {
    if let Some(bd) = prune_dist && *nb > 0 && !touches.is_null() { let slice = unsafe { std::slice::from_raw_parts_mut(touches, max_nb as usize) }; prune_touches_beyond_block(slice, nb, bd, dist_of); }
    let start_i = if flushed { 0 } else { initial.min(*nb) }; if *nb > start_i && !touches.is_null() { let ptr = unsafe { touches.add(start_i as usize) }; if unsafe { call_process_touches(vtable, cb_ptr, ptr, *nb - start_i) } { *nb = start_i; } }
}

/// Visits `sorted[f..=l]` (clamped) instance ids; stops early when `visit` returns `false`.
#[rustfmt::skip]
#[inline]
fn for_sorted_range(sorted: &[i32], f: i32, l: i32, visit: &mut impl FnMut(i32) -> bool) -> bool { let s0 = f.max(0) as usize; if f > l || s0 >= sorted.len() { return true; } let s1 = (l.max(-1) as usize).min(sorted.len() - 1); for &idx in &sorted[s0..=s1] { if !visit(idx) { return false; } } true }

/// Collects scene entries whose world AABB passes `pred`, walking grid cells via `visit`
/// (rect loop, DDA ray, or DDA-with-pad sweep). Results carry the `pred` entry distance.
#[rustfmt::skip]
fn collect_entries<F: FnMut(&mut dyn FnMut(i32, i32) -> bool)>(px_scene: usize, mut visit: F, pred: impl Fn(&IsmPhysxEntry) -> Option<f32>, out: &mut Vec<(Arc<IsmPhysxEntry>, f32)>) {
    let st = shared_state(); let Ok(g) = st.inner.read() else { return }; if g.scene_counts.get(&px_scene).copied().unwrap_or(0) == 0 { return; }
    let mut seen: HashSet<u32> = HashSet::new(); let mut visit_cell = |cx: i32, cy: i32| -> bool { if let Some(bucket) = g.grid.get(&(px_scene, cx, cy)) { for &id in bucket { if seen.insert(id) && let Some(Some(e)) = g.entries.get(id as usize) && let Some(te) = pred(e) { out.push((Arc::clone(e), te)); } } } true };
    visit(&mut visit_cell);
}

#[derive(Clone, Copy)]
enum LocalQuery {
    Ray {
        origin: [f32; 3],
        dir: [f32; 3],
    },
    Sweep {
        qmin: [f32; 3],
        qmax: [f32; 3],
        dir: [f32; 3],
    },
}

/// Timed (raycast/sweep) acceleration dispatch for one entry.
#[rustfmt::skip]
unsafe fn dispatch_timed(entry: &IsmPhysxEntry, ism: usize, inst_num: i32, q: &LocalQuery, max_t: &mut f32, test: &mut impl FnMut(i32, &mut f32) -> bool) {
    match &entry.accel { AccelMode::HismClusterTree => { if let Some((nodes, sorted)) = unsafe { read_hism_cluster_tree(ism, inst_num) } { match q { LocalQuery::Ray { origin, dir } => traverse_cluster_tree_ray(nodes, *origin, *dir, entry.cluster_pad, max_t, |f, l, mt| for_sorted_range(sorted, f, l, &mut |idx| test(idx, &mut *mt))), LocalQuery::Sweep { qmin, qmax, dir } => traverse_cluster_tree_sweep(nodes, *qmin, *qmax, *dir, entry.cluster_pad, max_t, |f, l, mt| for_sorted_range(sorted, f, l, &mut |idx| test(idx, &mut *mt))) } } else { for idx in 0..inst_num { if !test(idx, max_t) { break; } } } }
        AccelMode::CompactBvh(bvh) => match q { LocalQuery::Ray { origin, dir } => bvh.traverse_ray(*origin, *dir, max_t, |idx, mt| test(idx, mt)), LocalQuery::Sweep { qmin, qmax, dir } => bvh.traverse_sweep(*qmin, *qmax, *dir, max_t, |idx, mt| test(idx, mt)) },
        AccelMode::SmallList(list) => { for &idx in list { if !test(idx, max_t) { break; } } } }
}

/// Narrowphase inputs shared by the raycast/sweep `TimedHit::narrowcast` impls.
#[rustfmt::skip]
struct NarrowCtx { origin: [f32; 3], dir: [f32; 3], q_geom: *const u8, q_pose: PxTransform, inflation: f32 }

#[rustfmt::skip]
trait TimedHit: Copy + Default { fn dist(self) -> f32; fn set_actor_shape(&mut self, actor: usize, shape: usize); fn as_bytes(&self) -> *const u8 { std::ptr::from_ref(self).cast::<u8>() } unsafe fn narrowcast(ctx: &NarrowCtx, geom: *const u8, pose: &PxTransform, hf: &u16, max_t: f32, max_hits: u32) -> ([Self; 16], u32); }

#[rustfmt::skip]
impl TimedHit for PxRaycastHit { fn dist(self) -> f32 { self.distance } fn set_actor_shape(&mut self, actor: usize, shape: usize) { self.actor = actor; self.shape = shape; } unsafe fn narrowcast(ctx: &NarrowCtx, geom: *const u8, pose: &PxTransform, hf: &u16, max_t: f32, max_hits: u32) -> ([Self; 16], u32) { let mut hits = [Self::default(); 16]; let n = unsafe { px_geom_raycast(&ctx.origin, &ctx.dir, geom, pose, max_t, hf, max_hits, hits.as_mut_ptr()) }; (hits, n.min(16)) } }

#[rustfmt::skip]
impl TimedHit for PxSweepHit { fn dist(self) -> f32 { self.distance } fn set_actor_shape(&mut self, actor: usize, shape: usize) { self.actor = actor; self.shape = shape; } unsafe fn narrowcast(ctx: &NarrowCtx, geom: *const u8, pose: &PxTransform, hf: &u16, max_t: f32, _max_hits: u32) -> ([Self; 16], u32) { let mut h = Self::default(); let ok = unsafe { px_geom_sweep(&ctx.dir, max_t, ctx.q_geom, &ctx.q_pose, geom, pose, &mut h, hf, ctx.inflation) }; ([h; 16], if ok { 1 } else { 0 }) } }

#[rustfmt::skip]
trait TimedCallback<H: TimedHit> { fn parts(&mut self) -> (usize, *mut H, u32, &mut u32, &mut H, &mut u8); fn has_block(&self) -> bool; fn block_dist(&self) -> f32; }
#[rustfmt::skip]
impl TimedCallback<PxRaycastHit> for PxRaycastCallback { fn parts(&mut self) -> (usize, *mut PxRaycastHit, u32, &mut u32, &mut PxRaycastHit, &mut u8) { (self.vtable, self.touches, self.max_nb_touches, &mut self.nb_touches, &mut self.block, &mut self.has_block) } fn has_block(&self) -> bool { self.has_block != 0 } fn block_dist(&self) -> f32 { self.block.distance } }
#[rustfmt::skip]
impl TimedCallback<PxSweepHit> for PxSweepCallback { fn parts(&mut self) -> (usize, *mut PxSweepHit, u32, &mut u32, &mut PxSweepHit, &mut u8) { (self.vtable, self.touches, self.max_nb_touches, &mut self.nb_touches, &mut self.block, &mut self.has_block) } fn has_block(&self) -> bool { self.has_block != 0 } fn block_dist(&self) -> f32 { self.block.distance } }

#[derive(Clone, Copy)]
enum TimedMode {
    Ray {
        origin: [f32; 3],
        dir: [f32; 3],
    },
    Sweep {
        dir: [f32; 3],
        geometry: *const u8,
        pose: PxTransform,
        inflation: f32,
        qmin: [f32; 3],
        qmax: [f32; 3],
    },
}

/// Shared body of the raycast and sweep `multiQuery` hooks (the two were ~89% identical):
/// candidate collection, per-entry prefilter, component-local traversal, narrowphase via
/// `H::narrowcast`, detached-body materialization, and block/touch serving.
#[rustfmt::skip]
#[allow(clippy::too_many_arguments)]
unsafe fn run_timed_query<H: TimedHit, C: TimedCallback<H>>(scene: usize, orig_ret: u8, cb_ptr: *mut C, filter_data: PxQueryFilterData, filter_call: usize, base_hit_flags: u16, any_hit: bool, no_block: bool, mode_max: f32, mode: &TimedMode, query_stat: &'static AtomicU64, hit_stat: &'static AtomicU64, st: &'static SharedIsmPhysxState) -> u8 {
    let cb: &mut C = unsafe { &mut *cb_ptr }; let cb_addr = cb_ptr as usize;
    let mut cur_max_dist = if cb.has_block() && !no_block { cb.block_dist().min(mode_max) } else { mode_max };
    if matches!(mode, TimedMode::Ray { .. }) && cur_max_dist <= 0.0 { return orig_ret; }
    let mut candidates: Vec<(Arc<IsmPhysxEntry>, f32)> = Vec::new();
    match mode { TimedMode::Ray { origin, dir } => { let (origin, dir) = (*origin, *dir); collect_entries(scene, |v| dda_2d_ray(origin, dir, cur_max_dist, |cx, cy, _t| v(cx, cy)), |e| ray_aabb_intersect(origin, dir, cur_max_dist, e.world_min, e.world_max), &mut candidates); }
        TimedMode::Sweep { dir, qmin, qmax, .. } => { let (dir, qmin, qmax) = (*dir, *qmin, *qmax); let end_min = v3(qmin) + v3(dir) * cur_max_dist; let end_max = v3(qmax) + v3(dir) * cur_max_dist; let smin = v3(qmin).min(end_min); let smax = v3(qmax).max(end_max); let (cx0, cx1, cy0, cy1) = grid_bounds_2d(smin.to_array(), smax.to_array()); let cell_count = ((cx1 - cx0 + 1) as i64) * ((cy1 - cy0 + 1) as i64);
            collect_entries(scene, |v| { if cell_count <= 25 { for cx in cx0..=cx1 { for cy in cy0..=cy1 { v(cx, cy); } } } else { let center = (v3(qmin) + v3(qmax)) * 0.5; let half_cells = v3(qmax) - v3(qmin); let hx = (half_cells.x * 0.5 * INV_PHYSX_GRID_CELL_SIZE).ceil() as i32; let hy = (half_cells.y * 0.5 * INV_PHYSX_GRID_CELL_SIZE).ceil() as i32; let pad_c = hx.max(hy).clamp(0, 4); dda_2d_ray(center.to_array(), dir, cur_max_dist, |cx, cy, _t| { for dx in -pad_c..=pad_c { for dy in -pad_c..=pad_c { v(cx + dx, cy + dy); } } true }); } }, |e| swept_aabb_intersect(qmin, qmax, dir, cur_max_dist, e.world_min, e.world_max), &mut candidates); } }
    if candidates.is_empty() { return orig_ret; } if candidates.len() > 1 { candidates.sort_unstable_by(|a, b| a.1.total_cmp(&b.1)); }
    query_stat.fetch_add(1, Ordering::Relaxed); IN_BRIDGE_QUERY.with(|c| c.set(true));
    let do_postfilter = (filter_data.flags & PX_QUERY_FLAG_POSTFILTER) != 0 && filter_call >= 0x10000;
    let extra_flags: u16 = if (base_hit_flags & PX_HIT_FLAG_MESH_ANY) != 0 || any_hit { PX_HIT_FLAG_MESH_ANY } else { PX_HIT_FLAG_DISTANCE };
    let initial_nb_touches = *cb.parts().3; let (mut added_any, mut updated_block, mut flushed_touches, mut stop_all) = (false, false, false, false);
    for (entry, comp_t) in candidates { if stop_all || comp_t > cur_max_dist { break; }
        let max_nb_touches = cb.parts().2; let Some(prep) = (unsafe { prep_entry(&entry, &filter_data, filter_call, base_hit_flags, max_nb_touches, st) }) else { continue; };
        let (ism, inst_num) = (prep.ism, prep.inst_num); let comp_tf = unsafe { read_comp_transform(ism) };
        let narrow_ctx = match mode { TimedMode::Ray { origin, dir } => NarrowCtx { origin: *origin, dir: *dir, q_geom: std::ptr::null(), q_pose: PxTransform::IDENTITY, inflation: 0.0 }, TimedMode::Sweep { dir, geometry, pose, inflation, .. } => NarrowCtx { origin: [0.0; 3], dir: *dir, q_geom: *geometry, q_pose: *pose, inflation: *inflation } };
        let local_query = match mode { TimedMode::Ray { origin, dir } => { let (l_orig, l_dir) = inverse_transform_ray(&comp_tf, *origin, *dir); LocalQuery::Ray { origin: l_orig, dir: l_dir } } TimedMode::Sweep { dir, qmin, qmax, .. } => { let (lqmin, lqmax) = inverse_transform_aabb(&comp_tf, *qmin, *qmax); let (_, l_dir) = inverse_transform_ray(&comp_tf, [0.0; 3], *dir); LocalQuery::Sweep { qmin: lqmin, qmax: lqmax, dir: l_dir } } };
        let nb_shapes = entry.proto_shapes.len().min(16);
        let mut test_instance = |idx: i32, max_t: &mut f32| -> bool { let Some(world_tf) = (unsafe { instance_world_tf(&entry, &prep, &comp_tf, idx) }) else { return true; }; let (imin, imax) = transform_aabb(&world_tf, entry.mesh_local_min, entry.mesh_local_max, 1.0);
            let culled = match mode { TimedMode::Ray { origin, dir } => ray_aabb_intersect(*origin, *dir, *max_t, imin, imax).is_none(), TimedMode::Sweep { dir, qmin, qmax, .. } => swept_aabb_intersect(*qmin, *qmax, *dir, *max_t, imin, imax).is_none() }; if culled { return true; }
            let mut detached_opt: Option<DetachedHitBody> = None;
            for si in 0..nb_shapes { let ht_pre = prep.shape_ht[si]; if ht_pre == PX_HIT_NONE { continue; } let ps = &entry.proto_shapes[si]; let Some((scaled_geom, world_pose)) = scale_proto_shape(ps, &world_tf, entry.neg_mesh_ptrs.get(si).copied().flatten()) else { continue; }; let hf = prep.shape_hf[si] | extra_flags;
                let max_hits = if matches!(mode, TimedMode::Ray { .. }) && ht_pre == PX_HIT_TOUCH && (hf & PX_HIT_FLAG_MESH_MULTIPLE) != 0 && matches!(ps.geom, ProtoGeom::TriMesh { .. }) && cb.parts().2 > 0 { 16 } else { 1 };
                let (tmp_hits, n_hits) = unsafe { H::narrowcast(&narrow_ctx, scaled_geom.as_ptr(), &world_pose, &hf, *max_t, max_hits) };
                for h_i in 0..(n_hits as usize).min(16) { let mut h = tmp_hits[h_i]; let Some((det_actor, det_shape)) = det_actor_shape(&entry, idx, &mut detached_opt, si) else { continue; }; h.set_actor_shape(det_actor, det_shape);
                    let ht = unsafe { resolve_ht(do_postfilter, filter_call, &filter_data.data, h.as_bytes(), ht_pre, no_block) }; if ht == PX_HIT_NONE { continue; } let dist = h.dist();
                    let block_ok = dist <= *max_t && (!cb.has_block() || dist < cb.block_dist()); let touch_ok = dist <= *max_t; let (vtable, touches, max_nb, nb, block, has_block) = cb.parts();
                    if !unsafe { serve_hit(cb_addr, vtable, touches, max_nb, nb, block, has_block, h, ht, dist, max_t as *mut f32, block_ok, touch_ok, any_hit, false, hit_stat, &mut added_any, &mut flushed_touches, &mut updated_block, &mut stop_all) } { return false; } } }
            true };
        unsafe { dispatch_timed(&entry, ism, inst_num, &local_query, &mut cur_max_dist, &mut test_instance) }; }
    let prune_dist = if updated_block && cb.has_block() { Some(cb.block_dist()) } else { None }; let (vtable, touches, max_nb, nb, _, _) = cb.parts();
    unsafe { finalize_touches(cb_addr, vtable, touches, max_nb, nb, initial_nb_touches, flushed_touches, prune_dist, |h: &H| h.dist()) };
    IN_BRIDGE_QUERY.with(|c| c.set(false)); if orig_ret != 0 || added_any { 1 } else { 0 }
}

// ---------------------------------------------------------------------------
// 3 PhysX Scene Query Hooks (`NpSceneQueries::multiQuery<Raycast/Overlap/Sweep>`)
// ---------------------------------------------------------------------------

#[rustfmt::skip]
extern "C" fn hook_multi_query_raycast(scene: usize, input_ptr: *const MultiQueryInput, hit_call_ptr: *mut PxRaycastCallback, hit_flags_ptr: *const u16, cache: usize, filter_data_ptr: *const PxQueryFilterData, filter_call: usize, batch_data: usize) -> u8 {
    let orig: OrigMultiQuery<PxRaycastCallback> = load_orig(&MULTIQUERY_RAYCAST_ORIG); let orig_ret = orig(scene, input_ptr, hit_call_ptr, hit_flags_ptr, cache, filter_data_ptr, filter_call, batch_data);
    if IN_BRIDGE_QUERY.with(|c| c.get()) || input_ptr.is_null() || hit_call_ptr.is_null() || hit_flags_ptr.is_null() || filter_data_ptr.is_null() || batch_data != 0 { return orig_ret; }
    let st = shared_state(); if st.counters.stat_isms_registered.load(Ordering::Relaxed) == 0 { return orig_ret; }
    let filter_data = unsafe { *filter_data_ptr }; if (filter_data.flags & PX_QUERY_FLAG_STATIC) == 0 { return orig_ret; }
    let any_hit = (filter_data.flags & PX_QUERY_FLAG_ANY_HIT) != 0; if any_hit && orig_ret != 0 { return orig_ret; }
    let input = unsafe { *input_ptr }; if input.ray_origin.is_null() || input.unit_dir.is_null() || input.max_dist <= 0.0 { return orig_ret; }
    let mode = TimedMode::Ray { origin: unsafe { *input.ray_origin }, dir: unsafe { *input.unit_dir } }; let base_hit_flags = unsafe { *hit_flags_ptr }; let no_block = (filter_data.flags & PX_QUERY_FLAG_NO_BLOCK) != 0;
    unsafe { run_timed_query::<PxRaycastHit, PxRaycastCallback>(scene, orig_ret, hit_call_ptr, filter_data, filter_call, base_hit_flags, any_hit, no_block, input.max_dist, &mode, &st.counters.stat_raycast_queries, &st.counters.stat_raycast_hits, st) }
}

#[rustfmt::skip]
extern "C" fn hook_multi_query_overlap(scene: usize, input_ptr: *const MultiQueryInput, hit_call_ptr: *mut PxOverlapCallback, hit_flags_ptr: *const u16, cache: usize, filter_data_ptr: *const PxQueryFilterData, filter_call: usize, batch_data: usize) -> u8 {
    let orig: OrigMultiQuery<PxOverlapCallback> = load_orig(&MULTIQUERY_OVERLAP_ORIG); let orig_ret = orig(scene, input_ptr, hit_call_ptr, hit_flags_ptr, cache, filter_data_ptr, filter_call, batch_data);
    if IN_BRIDGE_QUERY.with(|c| c.get()) || input_ptr.is_null() || hit_call_ptr.is_null() || hit_flags_ptr.is_null() || filter_data_ptr.is_null() || batch_data != 0 { return orig_ret; }
    let st = shared_state(); if st.counters.stat_isms_registered.load(Ordering::Relaxed) == 0 { return orig_ret; }
    let filter_data = unsafe { *filter_data_ptr }; if (filter_data.flags & PX_QUERY_FLAG_STATIC) == 0 { return orig_ret; }
    let any_hit = (filter_data.flags & PX_QUERY_FLAG_ANY_HIT) != 0; let no_block = (filter_data.flags & PX_QUERY_FLAG_NO_BLOCK) != 0; let hit_call = unsafe { &mut *hit_call_ptr };
    if (any_hit && orig_ret != 0) || (hit_call.has_block != 0 && !no_block) { return orig_ret; }
    let input = unsafe { *input_ptr }; if input.geometry.is_null() || input.pose.is_null() { return orig_ret; }
    let q_pose = unsafe { *input.pose }; let q_bounds = unsafe { px_geom_world_bounds(input.geometry, &q_pose, 1.0) };
    let mut candidates: Vec<(Arc<IsmPhysxEntry>, f32)> = Vec::new();
    collect_entries(scene, |v| { let (cx0, cx1, cy0, cy1) = grid_bounds_2d(q_bounds.min, q_bounds.max); for cx in cx0..=cx1 { for cy in cy0..=cy1 { v(cx, cy); } } }, |e| aabb_overlaps(e.world_min, e.world_max, q_bounds.min, q_bounds.max).then_some(0.0), &mut candidates);
    if candidates.is_empty() { return orig_ret; } st.counters.stat_overlap_queries.fetch_add(1, Ordering::Relaxed); IN_BRIDGE_QUERY.with(|c| c.set(true));
    let base_hit_flags = unsafe { *hit_flags_ptr }; let do_postfilter = (filter_data.flags & PX_QUERY_FLAG_POSTFILTER) != 0 && filter_call >= 0x10000; let initial_nb_touches = hit_call.nb_touches;
    let (mut added_any, mut flushed_touches, mut stop_all, mut updated_block) = (false, false, false, false);
    for (entry, _t) in candidates { if stop_all { break; } let ism = entry.ism; let Some(prep) = (unsafe { prep_entry(&entry, &filter_data, filter_call, base_hit_flags, hit_call.max_nb_touches, st) }) else { continue; }; let inst_num = prep.inst_num;
        let comp_tf = unsafe { read_comp_transform(ism) }; let (lmin, lmax) = inverse_transform_aabb(&comp_tf, q_bounds.min, q_bounds.max); let nb_shapes = entry.proto_shapes.len().min(16);
        let mut test_instance = |idx: i32| -> bool { let Some(world_tf) = (unsafe { instance_world_tf(&entry, &prep, &comp_tf, idx) }) else { return true; }; let (imin, imax) = transform_aabb(&world_tf, entry.mesh_local_min, entry.mesh_local_max, 1.0); if !aabb_overlaps(imin, imax, q_bounds.min, q_bounds.max) { return true; } let mut detached_opt: Option<DetachedHitBody> = None;
            for si in 0..nb_shapes { let ht_pre = prep.shape_ht[si]; if ht_pre == PX_HIT_NONE { continue; } let ps = &entry.proto_shapes[si]; let Some((scaled_geom, world_pose)) = scale_proto_shape(ps, &world_tf, entry.neg_mesh_ptrs.get(si).copied().flatten()) else { continue; }; if !unsafe { px_geom_overlap(input.geometry, &q_pose, scaled_geom.as_ptr(), &world_pose) } { continue; } let Some((det_actor, det_shape)) = det_actor_shape(&entry, idx, &mut detached_opt, si) else { continue; }; let h = PxOverlapHit { actor: det_actor, shape: det_shape, face_index: u32::MAX, _pad: 0 };
                let ht = unsafe { resolve_ht(do_postfilter, filter_call, &filter_data.data, &h as *const _ as *const u8, ht_pre, no_block) }; if ht == PX_HIT_NONE { continue; }
                if !unsafe { serve_hit(hit_call_ptr as usize, hit_call.vtable, hit_call.touches, hit_call.max_nb_touches, &mut hit_call.nb_touches, &mut hit_call.block, &mut hit_call.has_block, h, ht, 0.0, std::ptr::null_mut(), true, true, any_hit, true, &st.counters.stat_overlap_hits, &mut added_any, &mut flushed_touches, &mut updated_block, &mut stop_all) } { return false; } }
            true };
        match &entry.accel { AccelMode::HismClusterTree => { if let Some((nodes, sorted)) = unsafe { read_hism_cluster_tree(ism, inst_num) } { traverse_cluster_tree_aabb(nodes, lmin, lmax, entry.cluster_pad, |f, l| for_sorted_range(sorted, f, l, &mut |idx| test_instance(idx))); } else { for idx in 0..inst_num { if !test_instance(idx) { break; } } } } AccelMode::CompactBvh(bvh) => { bvh.traverse_aabb(lmin, lmax, |idx| test_instance(idx)); } AccelMode::SmallList(list) => { for &idx in list { if !test_instance(idx) { break; } } } } }
    unsafe { finalize_touches(hit_call_ptr as usize, hit_call.vtable, hit_call.touches, hit_call.max_nb_touches, &mut hit_call.nb_touches, initial_nb_touches, flushed_touches, None, |_h: &PxOverlapHit| 0.0) };
    IN_BRIDGE_QUERY.with(|c| c.set(false)); if orig_ret != 0 || added_any { 1 } else { 0 }
}

#[rustfmt::skip]
extern "C" fn hook_multi_query_sweep(scene: usize, input_ptr: *const MultiQueryInput, hit_call_ptr: *mut PxSweepCallback, hit_flags_ptr: *const u16, cache: usize, filter_data_ptr: *const PxQueryFilterData, filter_call: usize, batch_data: usize) -> u8 {
    let orig: OrigMultiQuery<PxSweepCallback> = load_orig(&MULTIQUERY_SWEEP_ORIG); let orig_ret = orig(scene, input_ptr, hit_call_ptr, hit_flags_ptr, cache, filter_data_ptr, filter_call, batch_data);
    if IN_BRIDGE_QUERY.with(|c| c.get()) || input_ptr.is_null() || hit_call_ptr.is_null() || hit_flags_ptr.is_null() || filter_data_ptr.is_null() || batch_data != 0 { return orig_ret; }
    let st = shared_state(); if st.counters.stat_isms_registered.load(Ordering::Relaxed) == 0 { return orig_ret; }
    let filter_data = unsafe { *filter_data_ptr }; if (filter_data.flags & PX_QUERY_FLAG_STATIC) == 0 { return orig_ret; }
    let any_hit = (filter_data.flags & PX_QUERY_FLAG_ANY_HIT) != 0; if any_hit && orig_ret != 0 { return orig_ret; }
    let input = unsafe { *input_ptr }; if input.unit_dir.is_null() || input.geometry.is_null() || input.pose.is_null() || input.max_dist < 0.0 { return orig_ret; }
    let dir = unsafe { *input.unit_dir }; let q_pose = unsafe { *input.pose }; let clamped_max = input.max_dist.min(SWEEP_MAX_DIST); let infl = input.inflation.max(0.0);
    let qb = unsafe { px_geom_world_bounds(input.geometry, &q_pose, 1.0) }; let qmin = (v3(qb.min) - Vec3::splat(infl)).to_array(); let qmax = (v3(qb.max) + Vec3::splat(infl)).to_array();
    let base_hit_flags = unsafe { *hit_flags_ptr }; let no_block = (filter_data.flags & PX_QUERY_FLAG_NO_BLOCK) != 0;
    let mode = TimedMode::Sweep { dir, geometry: input.geometry, pose: q_pose, inflation: input.inflation, qmin, qmax };
    unsafe { run_timed_query::<PxSweepHit, PxSweepCallback>(scene, orig_ret, hit_call_ptr, filter_data, filter_call, base_hit_flags, any_hit, no_block, clamped_max, &mode, &st.counters.stat_sweep_queries, &st.counters.stat_sweep_hits, st) }
}

// ---------------------------------------------------------------------------
// Live Ground-Truth Query Parity Self-Check (`ism_physx_check`)
// ---------------------------------------------------------------------------

#[rustfmt::skip]
#[derive(Default, Debug, Clone)]
pub struct ParityCheckReport { pub samples: u64, pub raycast_checks: u64, pub raycast_hits: u64, pub raycast_mismatches: u64, pub overlap_checks: u64, pub overlap_hits: u64, pub overlap_mismatches: u64, pub sweep_checks: u64, pub sweep_hits: u64, pub sweep_mismatches: u64, pub e2e_scene_checks: u64, pub e2e_scene_mismatches: u64, pub grid_mismatches: u64, pub accel_mismatches: u64, pub total_mismatches: u64, pub first_error: String }

extern "C" fn noop_process_touches(_this: usize, _buf: usize, _nb: u32) -> bool {
    false
}
extern "C" fn noop_finalize_query(_this: usize) {}

#[repr(C)]
struct TestHitCallbackVtable {
    process_touches: extern "C" fn(usize, usize, u32) -> bool,
    finalize_query: extern "C" fn(usize),
}

static TEST_HIT_CALLBACK_VTABLE: TestHitCallbackVtable = TestHitCallbackVtable {
    process_touches: noop_process_touches,
    finalize_query: noop_finalize_query,
};

impl MultiQueryInput {
    fn ray(origin: &[f32; 3], dir: &[f32; 3], max_dist: f32) -> Self {
        Self {
            ray_origin: origin,
            unit_dir: dir,
            max_dist,
            _pad0: 0,
            geometry: std::ptr::null(),
            pose: std::ptr::null(),
            inflation: 0.0,
            _pad1: 0,
        }
    }
    fn geom(geometry: *const u8, pose: *const PxTransform) -> Self {
        Self {
            ray_origin: std::ptr::null(),
            unit_dir: std::ptr::null(),
            max_dist: 0.0,
            _pad0: 0,
            geometry,
            pose,
            inflation: 0.0,
            _pad1: 0,
        }
    }
    fn sweep(dir: &[f32; 3], geometry: *const u8, pose: *const PxTransform, max_dist: f32) -> Self {
        Self {
            ray_origin: std::ptr::null(),
            unit_dir: dir,
            max_dist,
            _pad0: 0,
            geometry,
            pose,
            inflation: 0.0,
            _pad1: 0,
        }
    }
}

impl PxRaycastCallback {
    fn new(vtable: usize, touches: *mut PxRaycastHit) -> Self {
        Self {
            vtable,
            block: PxRaycastHit::default(),
            has_block: 0,
            _pad: [0; 7],
            touches,
            max_nb_touches: 64,
            nb_touches: 0,
        }
    }
}

impl PxOverlapCallback {
    fn new(vtable: usize, touches: *mut PxOverlapHit) -> Self {
        Self {
            vtable,
            block: PxOverlapHit::default(),
            has_block: 0,
            _pad: [0; 7],
            touches,
            max_nb_touches: 64,
            nb_touches: 0,
        }
    }
}

impl PxSweepCallback {
    fn new(vtable: usize, touches: *mut PxSweepHit) -> Self {
        Self {
            vtable,
            block: PxSweepHit::default(),
            has_block: 0,
            _pad: [0; 7],
            touches,
            max_nb_touches: 64,
            nb_touches: 0,
        }
    }
}

#[inline]
unsafe fn actor_matches_ism_idx(actor: usize, expected_ism: usize, expected_idx: i32) -> bool {
    if actor < 0x10000 {
        return false;
    }
    let ud: usize = unsafe { rd(actor + 0x10) };
    if ud < 0x10000 {
        return false;
    }
    if unsafe { rd::<i32>(ud) } != 1 {
        return false;
    }
    let body: usize = unsafe { rd(ud + 8) };
    if body < 0x10000 {
        return false;
    }
    if unsafe { rd::<i32>(body) } != expected_idx {
        return false;
    }
    // Check OwnerComponent (TWeakObjectPtr at +0x130) matches expected_ism via FWeakObjectPtr::Get.
    let get_weak = xfn::<extern "C" fn(usize) -> usize>(ark_server_abi::offsets::WEAK_PTR_GET);
    get_weak(body + 0x130) == expected_ism
}

/// Runs `sample_count` (>=256) randomized raycast + overlap + sweep parity checks across registered
/// `QueryOnly` ISMs comparing our spatial bridge (scaled `PxGeometry` + `PxTransform` + grid +
/// `ClusterTree`/BVH) directly against fresh engine-constructed PhysX `InitBody` ground-truth actors
/// & shapes. Cleans up every temporary ground-truth body immediately (0 memory retained).
pub unsafe fn self_check_query_parity(sample_count: usize) -> ParityCheckReport {
    let mut rep = ParityCheckReport::default();
    let st = shared_state();
    let entries: Vec<Arc<IsmPhysxEntry>> = {
        let Ok(g) = st.inner.read() else { return rep };
        g.entries
            .iter()
            .filter_map(|o| o.clone())
            .filter(|e| !e.proto_shapes.is_empty())
            .collect()
    };
    if entries.is_empty() {
        return rep;
    }
    // Deterministic xorshift64 PRNG so every run is reproducible yet covers the whole map.
    let mut seed: u64 = 0x5eed_cafe_beef_8801;
    let mut next_u64 = || -> u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let target = sample_count.max(256);
    let mut attempts = 0usize;
    while (rep.samples as usize) < target && attempts < target * 12 {
        attempts += 1;
        let ei = (next_u64() as usize) % entries.len();
        let entry = &entries[ei];
        let ism = entry.ism;
        if (unsafe { rd::<u32>(ism + OBJ_FLAGS) } & INVALID_OBJ_FLAGS) != 0 || entry.num_instances <= 0 {
            continue;
        }
        let (inst_data, inst_num) = unsafe { tarray_at(ism, ISM_PER_INSTANCE_DATA) };
        if inst_data < 0x10000 || inst_num <= 0 || inst_num > 5_000_000 {
            continue;
        }
        let idx = ((next_u64() as usize) % (inst_num as usize)) as i32;
        if !entry.is_query_only(idx) || !unsafe { ism_is_visible(ism, idx) } {
            continue;
        }
        let comp_tf = unsafe { read_comp_transform(ism) };
        let inst_tf = unsafe { read_instance_local_tf(inst_data, idx) };
        let world_tf = compose_transform(&comp_tf, &inst_tf);
        if !is_valid_body_scale(world_tf.scale, entry.body_setup_flags_79) {
            continue;
        }
        // Construct ground-truth PhysX detached actor via the engine's exact InitBody.
        let ue_tf = UeTransform {
            rot: world_tf.rot,
            trans: [world_tf.trans[0], world_tf.trans[1], world_tf.trans[2], 0.0],
            scale: [world_tf.scale[0], world_tf.scale[1], world_tf.scale[2], 0.0],
        };
        let Some((gt_body, _gt_actor, gt_shapes)) =
            (unsafe { build_detached_proto_body(ism, entry.body_setup, entry.phys_scene, &ue_tf, idx) })
        else {
            continue;
        };
        // Compute true world AABB of the ground-truth shapes, and pre-scale our own geometries once.
        let actor_pose = PxTransform {
            q: quat_normalize(world_tf.rot),
            p: world_tf.trans,
        };
        let (mut gt_min, mut gt_max) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        let mut gt_geoms: Vec<(ScaledPxGeom, PxTransform)> = Vec::with_capacity(gt_shapes.len());
        let mut our_geoms: Vec<Option<(ScaledPxGeom, PxTransform)>> = Vec::with_capacity(gt_shapes.len());
        let mut gt_ok = gt_shapes.len() == entry.proto_shapes.len();
        for (si, &s) in gt_shapes.iter().enumerate() {
            let lp = unsafe { px_shape_get_local_pose(s) };
            let wp = px_transform_mul(&actor_pose, &lp);
            let mut g = ScaledPxGeom { raw: [0u8; 48] };
            let ok = match unsafe { px_shape_get_geom_type(s) } {
                0 => unsafe { px_shape_get_geom(PHYSX_SHAPE_GET_SPHERE_GEOM, s, &mut g.sphere) },
                2 => unsafe { px_shape_get_geom(PHYSX_SHAPE_GET_CAPSULE_GEOM, s, &mut g.capsule) },
                3 => unsafe { px_shape_get_geom(PHYSX_SHAPE_GET_BOX_GEOM, s, &mut g.bx) },
                4 => unsafe { px_shape_get_geom(PHYSX_SHAPE_GET_CONVEX_GEOM, s, &mut g.convex) },
                5 => unsafe { px_shape_get_geom(PHYSX_SHAPE_GET_TRIMESH_GEOM, s, &mut g.trimesh) },
                _ => false,
            };
            if !ok {
                gt_ok = false;
                break;
            }
            let b = unsafe { px_geom_world_bounds(g.as_ptr(), &wp, 1.0) };
            gt_min = gt_min.min(v3(b.min));
            gt_max = gt_max.max(v3(b.max));
            gt_geoms.push((g, wp));
            our_geoms.push(scale_proto_shape(
                &entry.proto_shapes[si],
                &world_tf,
                entry.neg_mesh_ptrs.get(si).copied().flatten(),
            ));
        }
        if !gt_ok || !gt_min.x.is_finite() {
            unsafe { destroy_body_instance(gt_body) };
            continue;
        }
        rep.samples += 1;
        let gt_min_a = gt_min.to_array();
        let gt_max_a = gt_max.to_array();
        let center = (gt_min + gt_max) * 0.5;
        let half = ((gt_max - gt_min) * 0.5).max(Vec3::splat(5.0));
        // 1. Verify 2D grid + component AABB + HISM ClusterTree / BVH finds `(ism, idx)`.
        let mut grid_cands: Vec<(Arc<IsmPhysxEntry>, f32)> = Vec::new();
        collect_entries(
            entry.px_scene,
            |v| {
                let (cx0, cx1, cy0, cy1) = grid_bounds_2d(gt_min_a, gt_max_a);
                for cx in cx0..=cx1 {
                    for cy in cy0..=cy1 {
                        v(cx, cy);
                    }
                }
            },
            |e| aabb_overlaps(e.world_min, e.world_max, gt_min_a, gt_max_a).then_some(0.0),
            &mut grid_cands,
        );
        if !grid_cands.iter().any(|(e, _)| e.ism == ism) {
            rep.grid_mismatches += 1;
            if rep.first_error.is_empty() {
                rep.first_error = format!("grid missed ism={ism:#x} idx={idx}");
            }
        }
        let (lmin, lmax) = inverse_transform_aabb(&comp_tf, gt_min_a, gt_max_a);
        let mut accel_found = false;
        match &entry.accel {
            AccelMode::HismClusterTree => {
                if let Some((nodes, sorted)) = unsafe { read_hism_cluster_tree(ism, inst_num) } {
                    traverse_cluster_tree_aabb(nodes, lmin, lmax, entry.cluster_pad, |f, l| {
                        for_sorted_range(sorted, f, l, &mut |i| {
                            if i == idx {
                                accel_found = true;
                                return false;
                            }
                            true
                        })
                    });
                } else {
                    accel_found = true;
                }
            }
            AccelMode::CompactBvh(bvh) => {
                bvh.traverse_aabb(lmin, lmax, |i| {
                    if i == idx {
                        accel_found = true;
                        false
                    } else {
                        true
                    }
                });
            }
            AccelMode::SmallList(list) => {
                accel_found = list.contains(&idx);
            }
        }
        if !accel_found {
            rep.accel_mismatches += 1;
            if rep.first_error.is_empty() {
                rep.first_error = format!("accel missed ism={ism:#x} idx={idx}");
            }
        }
        // Pseudo-random unit direction + jittered aim point inside the ground-truth AABB.
        let u01 = |v: u64| (v & 0xffff) as f32 / 65535.0;
        let rv = Vec3::new(
            u01(next_u64()) * 2.0 - 1.0,
            u01(next_u64()) * 2.0 - 1.0,
            u01(next_u64()) * 2.0 - 1.0,
        );
        let dir_v = rv / rv.length().max(1e-4);
        let dir = dir_v.to_array();
        let jitter = (Vec3::new(u01(next_u64()), u01(next_u64()), u01(next_u64())) - Vec3::splat(0.5)) * half * 1.2;
        let aim = center + jitter;
        let stand_off = (half.x + half.y + half.z).max(50.0) + 200.0;
        let ray_orig_v = aim - dir_v * stand_off;
        let ray_orig = ray_orig_v.to_array();
        let aim_a = aim.to_array();
        let ray_len = stand_off * 2.0;
        // 2. Raycast parity across all shapes of `(ism, idx)`.
        let hf_ray: u16 = 0x0007; // POSITION | NORMAL | DISTANCE
        let (mut gt_ray_best, mut our_ray_best) = (f32::MAX, f32::MAX);
        for (si, (gg, gp)) in gt_geoms.iter().enumerate() {
            let mut h_gt = PxRaycastHit::default();
            if unsafe { px_geom_raycast(&ray_orig, &dir, gg.as_ptr(), gp, ray_len, &hf_ray, 1, &mut h_gt) } > 0
                && h_gt.distance < gt_ray_best
            {
                gt_ray_best = h_gt.distance;
            }
            if let Some((og, op)) = &our_geoms[si] {
                let mut h_our = PxRaycastHit::default();
                if unsafe { px_geom_raycast(&ray_orig, &dir, og.as_ptr(), op, ray_len, &hf_ray, 1, &mut h_our) } > 0
                    && h_our.distance < our_ray_best
                {
                    our_ray_best = h_our.distance;
                }
            }
        }
        rep.raycast_checks += 1;
        let gt_rhit = gt_ray_best < f32::MAX;
        let our_rhit = our_ray_best < f32::MAX;
        if gt_rhit {
            rep.raycast_hits += 1;
        }
        if gt_rhit != our_rhit || (gt_rhit && (gt_ray_best - our_ray_best).abs() > 0.05) {
            rep.raycast_mismatches += 1;
            if rep.first_error.len() < 1024 {
                let gtypes: Vec<i32> = gt_shapes
                    .iter()
                    .map(|&s| unsafe { px_shape_get_geom_type(s) })
                    .collect();
                let gt_lps: Vec<[f32; 3]> = gt_shapes
                    .iter()
                    .map(|&s| unsafe { px_shape_get_local_pose(s).p })
                    .collect();
                let pr_lps: Vec<[f32; 3]> = entry.proto_shapes.iter().map(|p| p.local_pose.p).collect();
                let _ = std::fmt::Write::write_fmt(
                    &mut rep.first_error,
                    format_args!(
                        "raycast mismatch ism={ism:#x} idx={idx} gtypes={gtypes:?} scale={:?} gt={gt_ray_best:.3} our={our_ray_best:.3} gt_lp={gt_lps:?} pr_lp={pr_lps:?}\n",
                        world_tf.scale
                    ),
                );
            }
        }
        // 3. Overlap parity (randomized Sphere / Box probe around `aim`).
        let q_pose = PxTransform {
            q: [0.0, 0.0, 0.0, 1.0],
            p: aim_a,
        };
        let q_rad = half.min_element() * 0.8;
        let q_rad = q_rad.clamp(10.0, 150.0);
        let q_geom = if (rep.samples & 1) == 0 {
            ScaledPxGeom {
                sphere: PxSphereGeom {
                    geom_type: 0,
                    radius: q_rad,
                },
            }
        } else {
            ScaledPxGeom {
                bx: PxBoxGeom {
                    geom_type: 3,
                    half_extents: [q_rad, q_rad, q_rad],
                },
            }
        };
        let (mut gt_ov, mut our_ov) = (false, false);
        for (si, (gg, gp)) in gt_geoms.iter().enumerate() {
            if unsafe { px_geom_overlap(q_geom.as_ptr(), &q_pose, gg.as_ptr(), gp) } {
                gt_ov = true;
            }
            if let Some((og, op)) = &our_geoms[si]
                && unsafe { px_geom_overlap(q_geom.as_ptr(), &q_pose, og.as_ptr(), op) }
            {
                our_ov = true;
            }
        }
        rep.overlap_checks += 1;
        if gt_ov {
            rep.overlap_hits += 1;
        }
        if gt_ov != our_ov {
            rep.overlap_mismatches += 1;
            if rep.first_error.is_empty() {
                rep.first_error = format!(
                    "overlap mismatch ism={ism:#x} idx={idx} scale={:?} gt={gt_ov} our={our_ov}",
                    world_tf.scale
                );
            }
        }
        // 4. Sweep parity (Sphere sweep along `ray_orig -> aim`).
        let sw_pose = PxTransform {
            q: [0.0, 0.0, 0.0, 1.0],
            p: ray_orig,
        };
        let sw_geom = ScaledPxGeom {
            sphere: PxSphereGeom {
                geom_type: 0,
                radius: 25.0,
            },
        };
        let (mut gt_sw_best, mut our_sw_best) = (f32::MAX, f32::MAX);
        for (si, (gg, gp)) in gt_geoms.iter().enumerate() {
            let mut h_gt = PxSweepHit::default();
            if unsafe {
                px_geom_sweep(
                    &dir,
                    ray_len,
                    sw_geom.as_ptr(),
                    &sw_pose,
                    gg.as_ptr(),
                    gp,
                    &mut h_gt,
                    &hf_ray,
                    0.0,
                )
            } && h_gt.distance < gt_sw_best
            {
                gt_sw_best = h_gt.distance;
            }
            if let Some((og, op)) = &our_geoms[si] {
                let mut h_our = PxSweepHit::default();
                if unsafe {
                    px_geom_sweep(
                        &dir,
                        ray_len,
                        sw_geom.as_ptr(),
                        &sw_pose,
                        og.as_ptr(),
                        op,
                        &mut h_our,
                        &hf_ray,
                        0.0,
                    )
                } && h_our.distance < our_sw_best
                {
                    our_sw_best = h_our.distance;
                }
            }
        }
        rep.sweep_checks += 1;
        let gt_shit = gt_sw_best < f32::MAX;
        let our_shit = our_sw_best < f32::MAX;
        if gt_shit {
            rep.sweep_hits += 1;
        }
        if gt_shit != our_shit || (gt_shit && (gt_sw_best - our_sw_best).abs() > 0.05) {
            rep.sweep_mismatches += 1;
            if rep.first_error.is_empty() {
                rep.first_error = format!(
                    "sweep mismatch ism={ism:#x} idx={idx} scale={:?} gt={gt_sw_best:.3} our={our_sw_best:.3}",
                    world_tf.scale
                );
            }
        }
        // 5. End-to-end live `PxScene` multiQuery test on hitting samples (first 64) exercising
        //    the real installed `hook_multi_query_*` + detached materialization + `FBodyInstance` userData!
        if rep.e2e_scene_checks < 64 && (gt_rhit || gt_ov || gt_shit) {
            let fdata = PxQueryFilterData {
                data: PxFilterData::default(),
                flags: PX_QUERY_FLAG_STATIC | PX_QUERY_FLAG_NO_BLOCK,
                client_id: 0,
                pad: 0,
            };
            let vtbl = &TEST_HIT_CALLBACK_VTABLE as *const TestHitCallbackVtable as usize;
            let mut e2e_ok = true;
            if gt_rhit {
                let mut touches = [PxRaycastHit::default(); 64];
                let mut cb = PxRaycastCallback::new(vtbl, touches.as_mut_ptr());
                let inp = MultiQueryInput::ray(&ray_orig, &dir, ray_len);
                let _ = hook_multi_query_raycast(entry.px_scene, &inp, &mut cb, &hf_ray, 0, &fdata, 0, 0);
                let found = (0..(cb.nb_touches as usize).min(64)).any(|k| {
                    (touches[k].distance - gt_ray_best).abs() <= 0.05
                        && unsafe { actor_matches_ism_idx(touches[k].actor, ism, idx) }
                });
                if !found {
                    e2e_ok = false;
                    if rep.first_error.len() < 1024 {
                        let _ = std::fmt::Write::write_fmt(
                            &mut rep.first_error,
                            format_args!("e2e raycast missed ism={ism:#x} idx={idx} (nb={})\n", cb.nb_touches),
                        );
                    }
                }
            }
            if gt_ov && e2e_ok {
                let mut touches = [PxOverlapHit::default(); 64];
                let mut cb = PxOverlapCallback::new(vtbl, touches.as_mut_ptr());
                let inp = MultiQueryInput::geom(q_geom.as_ptr(), &q_pose);
                let hf0: u16 = 0;
                let _ = hook_multi_query_overlap(entry.px_scene, &inp, &mut cb, &hf0, 0, &fdata, 0, 0);
                let found = (0..(cb.nb_touches as usize).min(64))
                    .any(|k| unsafe { actor_matches_ism_idx(touches[k].actor, ism, idx) });
                if !found {
                    e2e_ok = false;
                    if rep.first_error.is_empty() {
                        rep.first_error = format!("e2e overlap missed ism={ism:#x} idx={idx} (nb={})", cb.nb_touches);
                    }
                }
            }
            if gt_shit && e2e_ok {
                let mut touches = [PxSweepHit::default(); 64];
                let mut cb = PxSweepCallback::new(vtbl, touches.as_mut_ptr());
                let inp = MultiQueryInput::sweep(&dir, sw_geom.as_ptr(), &sw_pose, ray_len);
                let _ = hook_multi_query_sweep(entry.px_scene, &inp, &mut cb, &hf_ray, 0, &fdata, 0, 0);
                let found = (0..(cb.nb_touches as usize).min(64)).any(|k| {
                    (touches[k].distance - gt_sw_best).abs() <= 0.05
                        && unsafe { actor_matches_ism_idx(touches[k].actor, ism, idx) }
                });
                if !found {
                    e2e_ok = false;
                    if rep.first_error.is_empty() {
                        rep.first_error = format!("e2e sweep missed ism={ism:#x} idx={idx} (nb={})", cb.nb_touches);
                    }
                }
            }
            rep.e2e_scene_checks += 1;
            if !e2e_ok {
                rep.e2e_scene_mismatches += 1;
            }
        }
        unsafe { destroy_body_instance(gt_body) };
    }
    rep.total_mismatches = rep.raycast_mismatches
        + rep.overlap_mismatches
        + rep.sweep_mismatches
        + rep.e2e_scene_mismatches
        + rep.grid_mismatches
        + rep.accel_mismatches;
    rep
}

pub fn activate() -> u32 {
    let _ = shared_state();
    #[rustfmt::skip]
    let specs: &[HookSpec] = &[
        HookSpec::new("UInstancedStaticMeshComponent::CreateAllInstanceBodies lazy QueryOnly deferral", ISM_CREATE_ALL_INSTANCE_BODIES, ISM_CREATE_ALL_INSTANCE_BODIES_PROLOGUE, false),
        HookSpec::new("UInstancedStaticMeshComponent::ClearAllInstanceBodies lazy QueryOnly teardown", ISM_CLEAR_ALL_INSTANCE_BODIES, ISM_CLEAR_ALL_INSTANCE_BODIES_PROLOGUE, false),
        HookSpec::new("UInstancedStaticMeshComponent::AddInstance lazy QueryOnly refresh", ISM_ADD_INSTANCE, ISM_ADD_INSTANCE_PROLOGUE, false),
        HookSpec::new("UInstancedStaticMeshComponent::UpdateInstanceTransform lazy QueryOnly sync", ISM_UPDATE_INSTANCE_TRANSFORM, ISM_UPDATE_INSTANCE_TRANSFORM_PROLOGUE, false),
        HookSpec::new("UInstancedStaticMeshComponent::TickComponent empty InstanceBodies guard", ISM_TICK_COMPONENT, ISM_TICK_COMPONENT_PROLOGUE, false),
        HookSpec::new("UHierarchicalInstancedStaticMeshComponent::ShowInstance lazy QueryOnly sync", HISM_SHOW_INSTANCE, HISM_SHOW_INSTANCE_PROLOGUE, false),
        HookSpec::new("UHierarchicalInstancedStaticMeshComponent::HideInstance lazy QueryOnly sync", HISM_HIDE_INSTANCE, HISM_HIDE_INSTANCE_PROLOGUE, false),
        HookSpec::new("UHierarchicalInstancedStaticMeshComponent::RemoveInstance lazy QueryOnly sync", HISM_REMOVE_INSTANCE, HISM_REMOVE_INSTANCE_PROLOGUE, false),
        HookSpec::new("physx::NpScene::addActor suppress for detached prototype/hit bodies", PHYSX_NPSCENE_ADD_ACTOR, PHYSX_NPSCENE_ADD_ACTOR_PROLOGUE, false),
        HookSpec::new("physx::NpSceneQueries::multiQuery<PxRaycastHit> QueryOnly ISM bridge", PHYSX_MULTIQUERY_RAYCAST, PHYSX_MULTIQUERY_RAYCAST_PROLOGUE, false),
        HookSpec::new("physx::NpSceneQueries::multiQuery<PxOverlapHit> QueryOnly ISM bridge", PHYSX_MULTIQUERY_OVERLAP, PHYSX_MULTIQUERY_OVERLAP_PROLOGUE, false),
        HookSpec::new("physx::NpSceneQueries::multiQuery<PxSweepHit> QueryOnly ISM bridge", PHYSX_MULTIQUERY_SWEEP, PHYSX_MULTIQUERY_SWEEP_PROLOGUE, false),
    ];
    #[rustfmt::skip]
    // Typed fn pointers: fn_addr of a bare fn item is a compile error (it used to return 0).
    let detours: [usize; 12] = [fn_addr(hook_ism_create_all_instance_bodies as extern "C" fn(usize)), fn_addr(hook_ism_clear_all_instance_bodies as extern "C" fn(usize)), fn_addr(hook_ism_add_instance as extern "C" fn(usize, usize) -> i32), fn_addr(hook_ism_update_instance_transform as extern "C" fn(usize, i32, usize, u8) -> u8), fn_addr(hook_ism_tick_component as extern "C" fn(usize, f32, i32, usize)), fn_addr(hook_hism_show_instance as extern "C" fn(usize, i32)), fn_addr(hook_hism_hide_instance as extern "C" fn(usize, i32)), fn_addr(hook_hism_remove_instance as extern "C" fn(usize, i32, usize) -> u8), fn_addr(hook_npscene_add_actor as extern "C" fn(usize, usize, usize)), fn_addr(hook_multi_query_raycast as extern "C" fn(usize, *const MultiQueryInput, *mut PxRaycastCallback, *const u16, usize, *const PxQueryFilterData, usize, usize) -> u8), fn_addr(hook_multi_query_overlap as extern "C" fn(usize, *const MultiQueryInput, *mut PxOverlapCallback, *const u16, usize, *const PxQueryFilterData, usize, usize) -> u8), fn_addr(hook_multi_query_sweep as extern "C" fn(usize, *const MultiQueryInput, *mut PxSweepCallback, *const u16, usize, *const PxQueryFilterData, usize, usize) -> u8)];
    #[rustfmt::skip]
    let slots: [&AtomicUsize; 12] = [ISM_CREATE_BODIES_ORIG.slot(), ISM_CLEAR_BODIES_ORIG.slot(), ISM_ADD_INSTANCE_ORIG.slot(), ISM_UPDATE_TRANSFORM_ORIG.slot(), ISM_TICK_COMPONENT_ORIG.slot(), HISM_SHOW_ORIG.slot(), HISM_HIDE_ORIG.slot(), HISM_REMOVE_ORIG.slot(), NPSCENE_ADD_ACTOR_ORIG.slot(), MULTIQUERY_RAYCAST_ORIG.slot(), MULTIQUERY_OVERLAP_ORIG.slot(), MULTIQUERY_SWEEP_ORIG.slot()];
    let mut ok = 0u32;
    for (i, spec) in specs.iter().enumerate() {
        match unsafe { attach_hook(spec.target, &Prologue(spec.prologue), detours[i], slots[i]) } {
            Ok(()) => ok += 1,
            Err(e) => eprintln!("arkfix: ism_physx skipped \"{}\": {e}", spec.name),
        }
    }
    eprintln!("arkfix: ram/ism_physx lazy QueryOnly PhysX bridge active ({ok} hooks)");
    ok
}

// ---------------------------------------------------------------------------
// Offline Unit Tests (pure geometry, ABI sizes, DDA, BVH, ClusterTree, filter, pruning)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physx_abi_struct_sizes_and_offsets_match_linux_binary() {
        assert_eq!(std::mem::size_of::<PxTransform>(), 28);
        assert_eq!(std::mem::size_of::<PxFilterData>(), 16);
        assert_eq!(std::mem::size_of::<PxQueryFilterData>(), 20);
        assert_eq!(std::mem::size_of::<PxOverlapHit>(), 24);
        assert_eq!(std::mem::size_of::<PxSweepHit>(), 56);
        assert_eq!(std::mem::size_of::<PxRaycastHit>(), 64);
        assert_eq!(std::mem::offset_of!(PxRaycastCallback, has_block), 0x48);
        assert_eq!(std::mem::offset_of!(PxRaycastCallback, touches), 0x50);
        assert_eq!(std::mem::offset_of!(PxRaycastCallback, max_nb_touches), 0x58);
        assert_eq!(std::mem::offset_of!(PxRaycastCallback, nb_touches), 0x5c);
        assert_eq!(std::mem::offset_of!(PxOverlapCallback, has_block), 0x20);
        assert_eq!(std::mem::offset_of!(PxOverlapCallback, touches), 0x28);
        assert_eq!(std::mem::offset_of!(PxOverlapCallback, max_nb_touches), 0x30);
        assert_eq!(std::mem::offset_of!(PxOverlapCallback, nb_touches), 0x34);
        assert_eq!(std::mem::offset_of!(PxSweepCallback, has_block), 0x40);
        assert_eq!(std::mem::offset_of!(PxSweepCallback, touches), 0x48);
        assert_eq!(std::mem::offset_of!(PxSweepCallback, max_nb_touches), 0x50);
        assert_eq!(std::mem::offset_of!(PxSweepCallback, nb_touches), 0x54);
        assert_eq!(std::mem::offset_of!(PxConvexMeshGeom, convex_mesh), 0x20);
        assert_eq!(std::mem::offset_of!(PxConvexMeshGeom, mesh_flags), 0x28);
        assert_eq!(std::mem::offset_of!(PxTriangleMeshGeom, mesh_flags), 0x20);
        assert_eq!(std::mem::offset_of!(PxTriangleMeshGeom, triangle_mesh), 0x28);
    }

    #[test]
    fn query_only_classification_matches_init_instance_body() {
        // Large QueryAndPhysics rock (scale 2.0 * bounds 200 = 400 >= 250) stays solid.
        assert!(!is_query_only_instance(3, false, 200.0, [2.0, 1.0, 1.0]));
        // Small rock/bush (scale 1.0 * bounds 180 = 180 < 250) forced QueryOnly even if comp is QueryAndPhysics!
        assert!(is_query_only_instance(3, false, 180.0, [1.0, 1.0, 1.0]));
        // Falling tree always QueryOnly regardless of size.
        assert!(is_query_only_instance(3, true, 1000.0, [5.0, 5.0, 5.0]));
        // Component natively QueryOnly (1) is always QueryOnly.
        assert!(is_query_only_instance(1, false, 1000.0, [5.0, 5.0, 5.0]));
        // NoCollision (0) with large bounds stays non-QueryOnly (0).
        assert!(!is_query_only_instance(0, false, 500.0, [1.0, 1.0, 1.0]));
        // NoCollision (0) with small bounds (<250) gets upgraded to QueryOnly by SetCollisionEnabled(1)!
        assert!(is_query_only_instance(0, false, 100.0, [1.0, 1.0, 1.0]));
    }

    #[test]
    fn scale_proto_shape_handles_all_geoms_and_negative_scales() {
        let tf_pos = Transform3 {
            rot: [0.0, 0.0, 0.0, 1.0],
            trans: [100.0, 200.0, 300.0],
            scale: [2.0, 3.0, 4.0],
        };
        let bx = ProtoShape {
            geom: ProtoGeom::Box {
                half_extents: [10.0, 20.0, 30.0],
            },
            local_pose: PxTransform {
                q: [0.0, 0.0, 0.0, 1.0],
                p: [1.0, 2.0, 3.0],
            },
            filter_data: PxFilterData::default(),
            shape_flags: PX_SHAPE_FLAG_SCENE_QUERY,
            proto_shape_ptr: 0,
            local_aabb: ([-10.0; 3], [10.0; 3]),
        };
        let (sg, wp) = scale_proto_shape(&bx, &tf_pos, None).unwrap();
        let g = unsafe { sg.bx };
        assert_eq!(g.geom_type, 3);
        assert_eq!(g.half_extents, [20.0, 60.0, 120.0]);
        assert_eq!(wp.p, [102.0, 206.0, 312.0]);

        // Capsule non-uniform scaling matches AddShapesToRigidActor (rad_scale = max(|sx|,|sy|)).
        let cap = ProtoShape {
            geom: ProtoGeom::Capsule {
                radius: 10.0,
                half_height: 20.0,
                is_player_ragdoll: false,
            },
            local_pose: PxTransform::IDENTITY,
            filter_data: PxFilterData::default(),
            shape_flags: PX_SHAPE_FLAG_SCENE_QUERY,
            proto_shape_ptr: 0,
            local_aabb: ([-10.0; 3], [10.0; 3]),
        };
        let (sgc, _) = scale_proto_shape(&cap, &tf_pos, None).unwrap();
        let gc = unsafe { sgc.capsule };
        assert_eq!(gc.radius, 30.0); // 10 * max(2, 3) = 30
        assert_eq!(gc.half_height, 90.0); // (20 + 10) * 4 - 30 = 90

        // Negative determinant TriMesh switches to neg_mesh_override and applies mirror quat.
        let tf_neg = Transform3 {
            rot: [0.0, 0.0, 0.0, 1.0],
            trans: [0.0; 3],
            scale: [1.0, -2.0, 3.0],
        };
        let tri = ProtoShape {
            geom: ProtoGeom::TriMesh {
                mesh: 0x20000,
                mesh_flags: 2,
            },
            local_pose: PxTransform::IDENTITY,
            filter_data: PxFilterData::default(),
            shape_flags: PX_SHAPE_FLAG_SCENE_QUERY,
            proto_shape_ptr: 0,
            local_aabb: ([-10.0; 3], [10.0; 3]),
        };
        let (sgt, wpt) = scale_proto_shape(&tri, &tf_neg, Some(0x30000)).unwrap();
        let gt = unsafe { sgt.trimesh };
        assert_eq!(gt.triangle_mesh, 0x30000);
        assert_eq!(gt.scale, [1.0, 2.0, 3.0]);
        assert_eq!(gt.mesh_flags, 2);
        // sy <= 0, sz > 0 -> 180 deg around Z: (0, 0, 1, ~0).
        assert!((wpt.q[2] - 1.0).abs() < 1e-5);

        // Convex with non-zero local_pose.p, non-identity local_pose.q, and base_scale matches
        // `UBodySetup::AddShapesToRigidActor` (`0x2c55225..0x2c5646c`):
        // - geom.scale = base_scale * |world_scale|
        // - local_pose.p = proto.local_pose.p * signed_min_abs(world_scale)
        let q90z = [
            0.0,
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
        ];
        let cvx = ProtoShape {
            geom: ProtoGeom::Convex {
                mesh: 0x40000,
                mesh_flags: 0,
                base_scale: [1.5, 2.0, 0.5],
            },
            local_pose: PxTransform {
                q: q90z,
                p: [10.0, -4.0, 2.0],
            },
            filter_data: PxFilterData::default(),
            shape_flags: PX_SHAPE_FLAG_SCENE_QUERY,
            proto_shape_ptr: 0,
            local_aabb: ([-10.0; 3], [10.0; 3]),
        };
        let (sgv, wpv) = scale_proto_shape(&cvx, &tf_pos, None).unwrap();
        let gv = unsafe { sgv.convex };
        assert_eq!(gv.geom_type, 4);
        assert_eq!(gv.convex_mesh, 0x40000);
        assert_eq!(gv.scale, [3.0, 6.0, 2.0]);
        // min_abs([2, 3, 4]) = 2.0 -> p = [100 + 20, 200 - 8, 300 + 4]
        assert_eq!(wpv.p, [120.0, 192.0, 304.0]);
        assert!((wpv.q[2] - q90z[2]).abs() < 1e-5 && (wpv.q[3] - q90z[3]).abs() < 1e-5);

        // Negative-determinant Convex uses neg_mesh_override, negates uniform_scale, and composes mq * local_pose.q.
        let (sgvn, wpvn) = scale_proto_shape(&cvx, &tf_neg, Some(0x50000)).unwrap();
        let gvn = unsafe { sgvn.convex };
        assert_eq!(gvn.convex_mesh, 0x50000);
        assert_eq!(gvn.scale, [1.5, 4.0, 1.5]);
        // min_signed([1, -2, 3]) < 0, min_abs = 1.0 -> uniform_scale = -1.0 -> p = [-10, 4, -2]
        assert_eq!(wpvn.p, [-10.0, 4.0, -2.0]);
        let expected_q = quat_normalize(quat_mul(mirror_quat_for_scale(-2.0, 3.0), q90z));
        for k in 0..4 {
            assert!((wpvn.q[k] - expected_q[k]).abs() < 1e-5);
        }
    }

    #[test]
    fn ray_and_swept_aabb_and_dda_2d_exact() {
        let hit = ray_aabb_intersect(
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            100.0,
            [20.0, -5.0, -5.0],
            [40.0, 5.0, 5.0],
        );
        assert_eq!(hit, Some(20.0));
        let miss = ray_aabb_intersect(
            [0.0, 10.0, 0.0],
            [1.0, 0.0, 0.0],
            100.0,
            [20.0, -5.0, -5.0],
            [40.0, 5.0, 5.0],
        );
        assert_eq!(miss, None);

        // Swept box of half-extent 5 from x=0 to x=100 hits box at x=[20, 40] at t=15.
        let sw = swept_aabb_intersect(
            [-5.0, -5.0, -5.0],
            [5.0, 5.0, 5.0],
            [1.0, 0.0, 0.0],
            100.0,
            [20.0, -5.0, -5.0],
            [40.0, 5.0, 5.0],
        );
        assert_eq!(sw, Some(15.0));

        // 2D DDA across 3 grid cells along diagonal visits monotonically increasing t_enter.
        let mut cells = Vec::new();
        let d = std::f32::consts::FRAC_1_SQRT_2;
        dda_2d_ray([100.0, 100.0, 0.0], [d, d, 0.0], 30_000.0, |cx, cy, t| {
            cells.push((cx, cy, t));
            true
        });
        assert!(cells.contains(&(0, 0, 0.0)));
        assert!(cells.iter().any(|&(cx, cy, _)| cx == 2 && cy == 2));
        for w in cells.windows(2) {
            assert!(w[1].2 >= w[0].2 - 1e-4);
        }
    }

    #[test]
    fn compact_bvh_matches_bruteforce_for_ray_overlap_and_sweep() {
        let mut items = Vec::new();
        for i in 0..200i32 {
            let x = (i % 20) as f32 * 50.0;
            let y = (i / 20) as f32 * 50.0;
            items.push((i, [x, y, 0.0], [x + 20.0, y + 20.0, 20.0]));
        }
        let bvh = CompactBvh::build(&items);
        assert!(!bvh.nodes.is_empty());

        // Overlap check
        let qmin = [140.0, 90.0, -5.0];
        let qmax = [260.0, 160.0, 25.0];
        let mut bvh_hits: Vec<i32> = Vec::new();
        bvh.traverse_aabb(qmin, qmax, |idx| {
            bvh_hits.push(idx);
            true
        });
        bvh_hits.sort();
        for &(i, bmin, bmax) in &items {
            if aabb_overlaps(bmin, bmax, qmin, qmax) {
                assert!(bvh_hits.contains(&i), "BVH overlap missed {i}");
            }
        }

        // Ray check
        let orig = [-50.0, 10.0, 10.0];
        let dir = [1.0, 0.0, 0.0];
        let mut max_t = 2000.0;
        let mut ray_hits = Vec::new();
        bvh.traverse_ray(orig, dir, &mut max_t, |idx, _mt| {
            ray_hits.push(idx);
            true
        });
        for &(i, bmin, bmax) in &items {
            if ray_aabb_intersect(orig, dir, 2000.0, bmin, bmax).is_some() {
                assert!(ray_hits.contains(&i), "BVH ray missed {i}");
            }
        }

        // Sweep check
        let mut smax_t = 2000.0;
        let mut sw_hits = Vec::new();
        bvh.traverse_sweep([-55.0, 5.0, 5.0], [-45.0, 15.0, 15.0], dir, &mut smax_t, |idx, _mt| {
            sw_hits.push(idx);
            true
        });
        for &(i, bmin, bmax) in &items {
            if swept_aabb_intersect([-55.0, 5.0, 5.0], [-45.0, 15.0, 15.0], dir, 2000.0, bmin, bmax).is_some() {
                assert!(sw_hits.contains(&i), "BVH sweep missed {i}");
            }
        }
    }

    #[test]
    fn cluster_tree_ray_and_sweep_prune_correctly() {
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
                bound_max: [200.0, 200.0, 100.0],
                last_child: -1,
                first_instance: 0,
                last_instance: 4,
            },
            FClusterNode {
                bound_min: [600.0, 0.0, 0.0],
                first_child: -1,
                bound_max: [800.0, 200.0, 100.0],
                last_child: -1,
                first_instance: 5,
                last_instance: 9,
            },
        ];
        let mut max_t = 1000.0;
        let mut order = Vec::new();
        traverse_cluster_tree_ray(
            &nodes,
            [-50.0, 50.0, 50.0],
            [1.0, 0.0, 0.0],
            0.0,
            &mut max_t,
            |f, l, mt| {
                order.push((f, l));
                // Simulate a blocking hit at distance 150 inside first leaf -> prunes second leaf (at x=600)!
                *mt = 150.0;
                true
            },
        );
        assert_eq!(order, vec![(0, 4)]);
    }

    #[test]
    fn filter_data_and_touch_pruning_match_physx() {
        let zero = PxFilterData {
            word0: 0,
            word1: 0,
            word2: 0,
            word3: 0,
        };
        let shape = PxFilterData {
            word0: 123,
            word1: 0x04,
            word2: 0x08,
            word3: 0x01,
        };
        assert!(px_filter_data_match(zero, shape));
        assert!(px_filter_data_match(
            PxFilterData {
                word0: 0,
                word1: 0x04,
                word2: 0,
                word3: 0
            },
            shape
        ));
        assert!(!px_filter_data_match(
            PxFilterData {
                word0: 0,
                word1: 0x10,
                word2: 0,
                word3: 0
            },
            shape
        ));

        let mut touches = [
            PxRaycastHit {
                distance: 100.0,
                ..Default::default()
            },
            PxRaycastHit {
                distance: 500.0,
                ..Default::default()
            },
            PxRaycastHit {
                distance: 200.0,
                ..Default::default()
            },
            PxRaycastHit {
                distance: 900.0,
                ..Default::default()
            },
        ];
        let mut nb = 4u32;
        prune_touches_beyond_block(&mut touches, &mut nb, 250.0, |h| h.distance);
        assert_eq!(nb, 2);
        let mut kept: Vec<f32> = touches[..2].iter().map(|h| h.distance).collect();
        kept.sort_by(|a, b| a.total_cmp(b));
        assert_eq!(kept, vec![100.0, 200.0]);
    }

    #[test]
    fn mixed_bitmap_visibility_and_hotswap_shared_state_invariants() {
        let entry = IsmPhysxEntry {
            ism: 0x100000,
            px_scene: 0x200000,
            phys_scene: 0x300000,
            body_setup: 0x400000,
            body_setup_flags_79: 0x60,
            num_instances: 130,
            all_query_only: false,
            query_only_bits: vec![0b1010_0101u64, 0x0000_0001u64, 0b10u64],
            world_min: [0.0; 3],
            world_max: [100.0; 3],
            grid_bounds: (0, 0, 0, 0),
            proto_body: 0,
            proto_actor: 0,
            proto_shapes: Vec::new(),
            neg_proto_body: 0,
            neg_mesh_ptrs: Vec::new(),
            mesh_local_min: [0.0; 3],
            mesh_local_max: [0.0; 3],
            cluster_pad: 2.0,
            accel: AccelMode::SmallList(Vec::new()),
        };
        assert!(entry.is_query_only(0));
        assert!(!entry.is_query_only(1));
        assert!(entry.is_query_only(2));
        assert!(entry.is_query_only(64));
        assert!(!entry.is_query_only(65));
        assert!(!entry.is_query_only(128));
        assert!(entry.is_query_only(129));
        assert!(!entry.is_query_only(130));
        assert!(!entry.is_query_only(-1));

        // Verify hot-swap shared state singleton initializes and round-trips cleanly.
        let s1 = shared_state() as *const SharedIsmPhysxState as usize;
        let s2 = shared_state() as *const SharedIsmPhysxState as usize;
        assert_eq!(s1, s2);
        assert_eq!(unsafe { (*(s1 as *const SharedIsmPhysxState)).magic }, STATE_MAGIC);
    }

    #[test]
    fn zero_shape_body_setup_scale_gate_matches_init_body() {
        // Positive scale requires bit 0x20; negative determinant requires bit 0x40 (`0x2c53ffe..0x2c54015`).
        assert!(!is_valid_body_scale([1.0, 1.0, 1.0], 0x00));
        assert!(!is_valid_body_scale([1.0, 1.0, 1.0], 0x40));
        assert!(is_valid_body_scale([1.0, 1.0, 1.0], 0x20));
        assert!(!is_valid_body_scale([-1.0, 1.0, 1.0], 0x20));
        assert!(is_valid_body_scale([-1.0, 1.0, 1.0], 0x40));
        assert!(!is_valid_body_scale([0.0, 0.0, 0.0], 0x60));
        assert!(!is_valid_body_scale([f32::NAN, 1.0, 1.0], 0x60));
    }
}

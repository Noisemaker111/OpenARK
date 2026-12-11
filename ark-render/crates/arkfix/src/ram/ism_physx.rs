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
    FClusterNode, Transform3, aabb_overlaps, inverse_transform_aabb, is_instance_visible_bits, quat_rotate,
    transform_aabb,
};
use crate::{BIT_RAM_OPT, active};
use ark_server_abi::offsets::{
    FBODY_INSTANCE_COPY_PROPS, FBODY_INSTANCE_CTOR, FBODY_INSTANCE_INIT_BODY, FBODY_INSTANCE_IS_SILENCED,
    FBODY_INSTANCE_RIGID_ACTOR_SYNC, FBODY_INSTANCE_SET_COLL_ENABLED, FBODY_INSTANCE_SIZE, FBODY_INSTANCE_TERM_BODY,
    FMEMORY_FREE, FMEMORY_REALLOC, FPHYS_SCENE_GET_PX_SCENE, FTRANSFORM_FROM_MATRIX, HISM_HIDE_INSTANCE,
    HISM_HIDE_INSTANCE_PROLOGUE, HISM_REMOVE_INSTANCE, HISM_REMOVE_INSTANCE_PROLOGUE, HISM_SHOW_INSTANCE,
    HISM_SHOW_INSTANCE_PROLOGUE, INVALID_OBJ_FLAGS, ISM_ADD_INSTANCE, ISM_ADD_INSTANCE_PROLOGUE,
    ISM_CLEAR_ALL_INSTANCE_BODIES, ISM_CLEAR_ALL_INSTANCE_BODIES_PROLOGUE, ISM_CREATE_ALL_INSTANCE_BODIES,
    ISM_CREATE_ALL_INSTANCE_BODIES_PROLOGUE, ISM_INIT_INSTANCE_BODY, ISM_TICK_COMPONENT,
    ISM_TICK_COMPONENT_PROLOGUE, ISM_UPDATE_INSTANCE_TRANSFORM, ISM_UPDATE_INSTANCE_TRANSFORM_PROLOGUE, OBJ_CLASS,
    OBJ_FLAGS, OBJ_NAME, OPERATOR_DELETE, OPERATOR_NEW, PHYSX_GEOM_QUERY_OVERLAP, PHYSX_GEOM_QUERY_RAYCAST,
    PHYSX_GEOM_QUERY_SWEEP, PHYSX_GEOM_QUERY_WORLD_BOUNDS, PHYSX_MULTIQUERY_OVERLAP,
    PHYSX_MULTIQUERY_OVERLAP_PROLOGUE, PHYSX_MULTIQUERY_RAYCAST, PHYSX_MULTIQUERY_RAYCAST_PROLOGUE,
    PHYSX_MULTIQUERY_SWEEP, PHYSX_MULTIQUERY_SWEEP_PROLOGUE, PHYSX_NPSCENE_ADD_ACTOR,
    PHYSX_NPSCENE_ADD_ACTOR_PROLOGUE, PHYSX_NPSCENE_GET_NB_ACTORS, PHYSX_RIGID_STATIC_GET_NB_SHAPES,
    PHYSX_RIGID_STATIC_GET_SHAPES, PHYSX_RIGID_STATIC_SET_GLOBAL_POSE, PHYSX_SHAPE_GET_BOX_GEOM,
    PHYSX_SHAPE_GET_CAPSULE_GEOM, PHYSX_SHAPE_GET_CONVEX_GEOM, PHYSX_SHAPE_GET_FLAGS, PHYSX_SHAPE_GET_GEOM_TYPE,
    PHYSX_SHAPE_GET_LOCAL_POSE, PHYSX_SHAPE_GET_QUERY_FILTER_DATA, PHYSX_SHAPE_GET_SPHERE_GEOM,
    PHYSX_SHAPE_GET_TRIMESH_GEOM, PRIM_COMP_BODY_INSTANCE, SCENE_COMP_LOC, SCENE_COMP_QUAT, STRUCT_SUPER,
    WORLD_PHYS_SCENE,
};
use ark_server_abi::reflect::fname_eq_ascii;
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

static ISM_CREATE_BODIES_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_CLEAR_BODIES_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_ADD_INSTANCE_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_UPDATE_TRANSFORM_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_TICK_COMPONENT_ORIG: AtomicUsize = AtomicUsize::new(0);
static HISM_SHOW_ORIG: AtomicUsize = AtomicUsize::new(0);
static HISM_HIDE_ORIG: AtomicUsize = AtomicUsize::new(0);
static HISM_REMOVE_ORIG: AtomicUsize = AtomicUsize::new(0);
static NPSCENE_ADD_ACTOR_ORIG: AtomicUsize = AtomicUsize::new(0);
static MULTIQUERY_RAYCAST_ORIG: AtomicUsize = AtomicUsize::new(0);
static MULTIQUERY_OVERLAP_ORIG: AtomicUsize = AtomicUsize::new(0);
static MULTIQUERY_SWEEP_ORIG: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static SUPPRESS_SCENE_ADD_ACTOR: Cell<bool> = const { Cell::new(false) };
    static IN_BRIDGE_QUERY: Cell<bool> = const { Cell::new(false) };
}

// ---------------------------------------------------------------------------
// Disassembly-verified PhysX 3.4 & UE4 C-ABI structs
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PxTransform {
    pub q: [f32; 4], // x, y, z, w
    pub p: [f32; 3], // x, y, z
}

impl PxTransform {
    pub const IDENTITY: Self = Self { q: [0.0, 0.0, 0.0, 1.0], p: [0.0, 0.0, 0.0] };
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PxBounds3 {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PxFilterData {
    pub word0: u32,
    pub word1: u32,
    pub word2: u32,
    pub word3: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PxQueryFilterData {
    pub data: PxFilterData,
    pub flags: u16,
    pub client_id: u8,
    pub pad: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MultiQueryInput {
    pub ray_origin: *const [f32; 3],
    pub unit_dir: *const [f32; 3],
    pub max_dist: f32,
    pub _pad0: u32,
    pub geometry: *const u8,
    pub pose: *const PxTransform,
    pub inflation: f32,
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxOverlapHit {
    pub actor: usize,
    pub shape: usize,
    pub face_index: u32,
    pub _pad: u32,
}

impl Default for PxOverlapHit {
    fn default() -> Self {
        Self { actor: 0, shape: 0, face_index: u32::MAX, _pad: 0 }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxSweepHit {
    pub actor: usize,
    pub shape: usize,
    pub face_index: u32,
    pub flags: u16,
    pub _pad0: u16,
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub distance: f32,
    pub _pad1: u32,
}

impl Default for PxSweepHit {
    fn default() -> Self {
        Self {
            actor: 0,
            shape: 0,
            face_index: u32::MAX,
            flags: 0,
            _pad0: 0,
            position: [0.0; 3],
            normal: [0.0; 3],
            distance: f32::MAX,
            _pad1: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxRaycastHit {
    pub actor: usize,
    pub shape: usize,
    pub face_index: u32,
    pub flags: u16,
    pub _pad0: u16,
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub distance: f32,
    pub u: f32,
    pub v: f32,
    pub _pad1: u32,
}

impl Default for PxRaycastHit {
    fn default() -> Self {
        Self {
            actor: 0,
            shape: 0,
            face_index: u32::MAX,
            flags: 0,
            _pad0: 0,
            position: [0.0; 3],
            normal: [0.0; 3],
            distance: f32::MAX,
            u: 0.0,
            v: 0.0,
            _pad1: 0,
        }
    }
}

#[repr(C)]
pub struct PxRaycastCallback {
    pub vtable: usize,
    pub block: PxRaycastHit,
    pub has_block: u8,
    pub _pad: [u8; 7],
    pub touches: *mut PxRaycastHit,
    pub max_nb_touches: u32,
    pub nb_touches: u32,
}

#[repr(C)]
pub struct PxOverlapCallback {
    pub vtable: usize,
    pub block: PxOverlapHit,
    pub has_block: u8,
    pub _pad: [u8; 7],
    pub touches: *mut PxOverlapHit,
    pub max_nb_touches: u32,
    pub nb_touches: u32,
}

#[repr(C)]
pub struct PxSweepCallback {
    pub vtable: usize,
    pub block: PxSweepHit,
    pub has_block: u8,
    pub _pad: [u8; 7],
    pub touches: *mut PxSweepHit,
    pub max_nb_touches: u32,
    pub nb_touches: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxSphereGeom {
    pub geom_type: i32, // 0
    pub radius: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxCapsuleGeom {
    pub geom_type: i32, // 2
    pub radius: f32,
    pub half_height: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxBoxGeom {
    pub geom_type: i32, // 3
    pub half_extents: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxConvexMeshGeom {
    pub geom_type: i32, // 4
    pub scale: [f32; 3],
    pub rotation: [f32; 4],
    pub convex_mesh: usize,
    pub mesh_flags: u8,
    pub _pad: [u8; 7],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PxTriangleMeshGeom {
    pub geom_type: i32, // 5
    pub scale: [f32; 3],
    pub rotation: [f32; 4],
    pub mesh_flags: u8,
    pub _pad: [u8; 7],
    pub triangle_mesh: usize,
}

#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub union ScaledPxGeom {
    pub sphere: PxSphereGeom,
    pub capsule: PxCapsuleGeom,
    pub bx: PxBoxGeom,
    pub convex: PxConvexMeshGeom,
    pub trimesh: PxTriangleMeshGeom,
    pub raw: [u8; 48],
}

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
        Self { rot: [0.0, 0.0, 0.0, 1.0], trans: [0.0, 0.0, 0.0, 0.0], scale: [scale[0], scale[1], scale[2], 0.0] }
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
    Sphere { radius: f32 },
    Capsule { radius: f32, half_height: f32, is_player_ragdoll: bool },
    Box { half_extents: [f32; 3] },
    Convex { mesh: usize, mesh_flags: u8, base_scale: [f32; 3] },
    TriMesh { mesh: usize, mesh_flags: u8 },
}

#[derive(Clone, Debug)]
pub struct ProtoShape {
    pub geom: ProtoGeom,
    pub local_pose: PxTransform,
    pub filter_data: PxFilterData,
    pub shape_flags: u8,
    pub proto_shape_ptr: usize,
    pub local_aabb: ([f32; 3], [f32; 3]),
}

/// Exact `UInstancedStaticMeshComponent::InitInstanceBody` (`0x2698874..0x26988bc`) +
/// `FBodyInstance::SetCollisionEnabled` (`0x2c51cc0`) classification.
#[inline]
pub fn is_query_only_instance(
    comp_coll: u8,
    is_falling_tree: bool,
    mesh_unscaled_bounds: f32,
    world_scale: [f32; 3],
) -> bool {
    if is_falling_tree {
        return true;
    }
    let max_s = world_scale[0].abs().max(world_scale[1].abs()).max(world_scale[2].abs());
    if max_s * mesh_unscaled_bounds < FALLING_QUERY_ONLY_THRESHOLD {
        return true;
    }
    comp_coll == 1
}

/// Exact `FBodyInstance::InitBody` (`0x2c53fa3..0x2c54015`) scale validity gate.
#[inline]
pub fn is_valid_body_scale(scale: [f32; 3], body_setup_flags_79: u8) -> bool {
    if scale[0].abs() < 1e-4 && scale[1].abs() < 1e-4 && scale[2].abs() < 1e-4 {
        return false;
    }
    if !scale[0].is_finite() || !scale[1].is_finite() || !scale[2].is_finite() {
        return false;
    }
    let det = scale[0] * scale[1] * scale[2];
    if det < 0.0 && (body_setup_flags_79 & 0x40) == 0 {
        return false;
    }
    if det > 0.0 && (body_setup_flags_79 & 0x20) == 0 {
        return false;
    }
    true
}

/// Exact `UBodySetup::AddShapesToRigidActor` (`0x2c5676b..0x2c567a9`, `0x4548a10..0x4548a30`)
/// mirror quaternion for negative Y/Z scale components on convex & triangle meshes.
#[inline]
pub fn mirror_quat_for_scale(sy: f32, sz: f32) -> [f32; 4] {
    if sy > 0.0 && sz > 0.0 {
        [0.0, 0.0, 0.0, 1.0]
    } else if sy <= 0.0 && sz <= 0.0 {
        [1.0, 0.0, 0.0, -4.371139e-8]
    } else if sy <= 0.0 {
        [0.0, 0.0, 1.0, -4.371139e-8]
    } else {
        [0.0, 1.0, 0.0, -4.371139e-8]
    }
}

#[inline]
pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

#[inline]
pub fn quat_normalize(q: [f32; 4]) -> [f32; 4] {
    let n2 = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if n2 > 1e-12 {
        let inv = n2.sqrt().recip();
        [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

#[inline]
pub fn compose_transform(comp: &Transform3, inst: &Transform3) -> Transform3 {
    let rot = quat_mul(comp.rot, inst.rot);
    let scaled_t = [inst.trans[0] * comp.scale[0], inst.trans[1] * comp.scale[1], inst.trans[2] * comp.scale[2]];
    let r = quat_rotate(comp.rot, scaled_t);
    Transform3 {
        rot,
        trans: [r[0] + comp.trans[0], r[1] + comp.trans[1], r[2] + comp.trans[2]],
        scale: [inst.scale[0] * comp.scale[0], inst.scale[1] * comp.scale[1], inst.scale[2] * comp.scale[2]],
    }
}

#[inline]
pub fn px_transform_mul(parent: &PxTransform, local: &PxTransform) -> PxTransform {
    let q = quat_normalize(quat_mul(parent.q, local.q));
    let rp = quat_rotate(parent.q, local.p);
    PxTransform { q, p: [parent.p[0] + rp[0], parent.p[1] + rp[1], parent.p[2] + rp[2]] }
}

/// Scales an unscaled prototype shape to an instance's exact `world_scale` and computes its
/// world `PxTransform`, matching `UBodySetup::AddShapesToRigidActor` (`0x2c55160..0x2c56956`).
pub fn scale_proto_shape(
    proto: &ProtoShape,
    world_tf: &Transform3,
    neg_mesh_override: Option<usize>,
) -> Option<(ScaledPxGeom, PxTransform)> {
    let mut sx = world_tf.scale[0];
    let mut sy = world_tf.scale[1];
    let mut sz = world_tf.scale[2];
    if sx.abs() < 1e-4 && sy.abs() < 1e-4 && sz.abs() < 1e-4 {
        sx = 0.1;
        sy = 0.1;
        sz = 0.1;
    }
    let ax = sx.abs();
    let ay = sy.abs();
    let az = sz.abs();
    let actor_pose = PxTransform { q: quat_normalize(world_tf.rot), p: world_tf.trans };

    let (geom, local_pose) = match proto.geom {
        ProtoGeom::Sphere { radius } => {
            let min_abs = ax.min(ay).min(az);
            let s = if min_abs < 1e-8 { 0.1 } else { min_abs };
            let r = radius * s;
            if !r.is_finite() || r <= 0.0 {
                return None;
            }
            let lp = PxTransform {
                q: proto.local_pose.q,
                p: [proto.local_pose.p[0] * sx, proto.local_pose.p[1] * sy, proto.local_pose.p[2] * sz],
            };
            (ScaledPxGeom { sphere: PxSphereGeom { geom_type: 0, radius: r } }, lp)
        }
        ProtoGeom::Capsule { radius, half_height, is_player_ragdoll } => {
            let rad_scale = ax.max(ay);
            let mut r = (radius * rad_scale).max(0.1);
            let hh = if is_player_ragdoll {
                (half_height * az).max(0.1)
            } else {
                let total_half = (half_height + radius) * az;
                if r > total_half {
                    r = total_half.max(0.1);
                }
                (total_half - r).max(0.1)
            };
            if !r.is_finite() || !hh.is_finite() {
                return None;
            }
            let lp = PxTransform {
                q: proto.local_pose.q,
                p: [proto.local_pose.p[0] * sx, proto.local_pose.p[1] * sy, proto.local_pose.p[2] * sz],
            };
            (ScaledPxGeom { capsule: PxCapsuleGeom { geom_type: 2, radius: r, half_height: hh } }, lp)
        }
        ProtoGeom::Box { half_extents } => {
            let hx = half_extents[0] * ax;
            let hy = half_extents[1] * ay;
            let hz = half_extents[2] * az;
            if !hx.is_finite() || !hy.is_finite() || !hz.is_finite() || hx <= 0.0 || hy <= 0.0 || hz <= 0.0 {
                return None;
            }
            let lp = PxTransform {
                q: proto.local_pose.q,
                p: [proto.local_pose.p[0] * sx, proto.local_pose.p[1] * sy, proto.local_pose.p[2] * sz],
            };
            (ScaledPxGeom { bx: PxBoxGeom { geom_type: 3, half_extents: [hx, hy, hz] } }, lp)
        }
        ProtoGeom::Convex { mesh, mesh_flags, base_scale } => {
            let det = sx * sy * sz;
            let use_mesh = if det < 0.0 { neg_mesh_override? } else { mesh };
            if use_mesh < 0x10000 || ax <= 0.0 || ay <= 0.0 || az <= 0.0 {
                return None;
            }
            // Exact `UBodySetup::AddShapesToRigidActor` (`0x2c55225..0x2c55433`, `0x2c5612e..0x2c5646c`):
            // - Convex geometry scale multiplies element's `base_scale` by `(|sx|, |sy|, |sz|)`.
            // - Local pose quaternion composes `mq * proto.local_pose.q`.
            // - Local pose translation multiplies `proto.local_pose.p` by the signed min-abs uniform scale.
            let min_abs = ax.min(ay).min(az);
            let min_signed = sx.min(sy).min(sz);
            let signed_min_abs = if min_signed < 0.0 { -min_abs } else { min_abs };
            let uniform_scale = if signed_min_abs.abs() < 1e-8 { 0.1 } else { signed_min_abs };
            let mq = mirror_quat_for_scale(sy, sz);
            let lp = PxTransform {
                q: quat_normalize(quat_mul(mq, proto.local_pose.q)),
                p: [
                    proto.local_pose.p[0] * uniform_scale,
                    proto.local_pose.p[1] * uniform_scale,
                    proto.local_pose.p[2] * uniform_scale,
                ],
            };
            (
                ScaledPxGeom {
                    convex: PxConvexMeshGeom {
                        geom_type: 4,
                        scale: [base_scale[0] * ax, base_scale[1] * ay, base_scale[2] * az],
                        rotation: [0.0, 0.0, 0.0, 1.0],
                        convex_mesh: use_mesh,
                        mesh_flags,
                        _pad: [0; 7],
                    },
                },
                lp,
            )
        }
        ProtoGeom::TriMesh { mesh, mesh_flags } => {
            let det = sx * sy * sz;
            let use_mesh = if det < 0.0 { neg_mesh_override? } else { mesh };
            if use_mesh < 0x10000 || ax <= 0.0 || ay <= 0.0 || az <= 0.0 {
                return None;
            }
            let mq = mirror_quat_for_scale(sy, sz);
            let lp = PxTransform { q: mq, p: [0.0, 0.0, 0.0] };
            (
                ScaledPxGeom {
                    trimesh: PxTriangleMeshGeom {
                        geom_type: 5,
                        scale: [ax, ay, az],
                        rotation: [0.0, 0.0, 0.0, 1.0],
                        mesh_flags,
                        _pad: [0; 7],
                        triangle_mesh: use_mesh,
                    },
                },
                lp,
            )
        }
    };
    Some((geom, px_transform_mul(&actor_pose, &local_pose)))
}

/// Exact PhysX `0x3aed00f..0x3aed03a` `PxFilterData` word-mask test.
#[inline]
pub fn px_filter_data_match(query: PxFilterData, shape: PxFilterData) -> bool {
    if (query.word0 | query.word1 | query.word2 | query.word3) == 0 {
        return true;
    }
    ((query.word0 & shape.word0)
        | (query.word1 & shape.word1)
        | (query.word2 & shape.word2)
        | (query.word3 & shape.word3))
        != 0
}

/// Exact slab ray-AABB intersection returning `Some(t_enter)` in `[0.0, max_t]` on hit.
#[inline]
pub fn ray_aabb_intersect(
    origin: [f32; 3],
    dir: [f32; 3],
    max_t: f32,
    bmin: [f32; 3],
    bmax: [f32; 3],
) -> Option<f32> {
    let mut tmin = 0.0f32;
    let mut tmax = max_t;
    for a in 0..3 {
        let d = dir[a];
        if d.abs() < 1e-12 {
            if origin[a] < bmin[a] || origin[a] > bmax[a] {
                return None;
            }
        } else {
            let inv = 1.0 / d;
            let mut t0 = (bmin[a] - origin[a]) * inv;
            let mut t1 = (bmax[a] - origin[a]) * inv;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            if t0 > tmin {
                tmin = t0;
            }
            if t1 < tmax {
                tmax = t1;
            }
            if tmin > tmax {
                return None;
            }
        }
    }
    Some(tmin)
}

/// Exact swept-AABB vs static-AABB intersection (Minkowski sum ray-vs-expanded-box) returning
/// `Some(t_enter)` in `[0.0, max_t]` on hit. Handles initial overlap (`t_enter == 0.0`).
#[inline]
pub fn swept_aabb_intersect(
    qmin: [f32; 3],
    qmax: [f32; 3],
    dir: [f32; 3],
    max_t: f32,
    bmin: [f32; 3],
    bmax: [f32; 3],
) -> Option<f32> {
    let q_center = [(qmin[0] + qmax[0]) * 0.5, (qmin[1] + qmax[1]) * 0.5, (qmin[2] + qmax[2]) * 0.5];
    let q_half = [(qmax[0] - qmin[0]) * 0.5, (qmax[1] - qmin[1]) * 0.5, (qmax[2] - qmin[2]) * 0.5];
    let emin = [bmin[0] - q_half[0], bmin[1] - q_half[1], bmin[2] - q_half[2]];
    let emax = [bmax[0] + q_half[0], bmax[1] + q_half[1], bmax[2] + q_half[2]];
    ray_aabb_intersect(q_center, dir, max_t, emin, emax)
}

/// Transforms a world ray `(origin, dir, max_t)` into component-local space.
/// Returns `(local_origin, local_dir, local_max_t)` where `local_dir` is NOT normalized so that
/// parameter `t` stays in world distance units `[0.0, max_t]`!
#[inline]
pub fn inverse_transform_ray(tf: &Transform3, origin: [f32; 3], dir: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let conj = [-tf.rot[0], -tf.rot[1], -tf.rot[2], tf.rot[3]];
    let inv_s = |s: f32| if s.abs() > 1e-8 { 1.0 / s } else { 0.0 };
    let isx = inv_s(tf.scale[0]);
    let isy = inv_s(tf.scale[1]);
    let isz = inv_s(tf.scale[2]);
    let ro = quat_rotate(conj, [origin[0] - tf.trans[0], origin[1] - tf.trans[1], origin[2] - tf.trans[2]]);
    let rd = quat_rotate(conj, dir);
    ([ro[0] * isx, ro[1] * isy, ro[2] * isz], [rd[0] * isx, rd[1] * isy, rd[2] * isz])
}

#[inline]
pub fn grid_bounds_2d(wmin: [f32; 3], wmax: [f32; 3]) -> (i32, i32, i32, i32) {
    let cx0 = (wmin[0] * INV_PHYSX_GRID_CELL_SIZE).floor() as i32;
    let cx1 = (wmax[0] * INV_PHYSX_GRID_CELL_SIZE).floor() as i32;
    let cy0 = (wmin[1] * INV_PHYSX_GRID_CELL_SIZE).floor() as i32;
    let cy1 = (wmax[1] * INV_PHYSX_GRID_CELL_SIZE).floor() as i32;
    (
        cx0.clamp(-MAX_CELL_COORD, MAX_CELL_COORD),
        cx1.clamp(-MAX_CELL_COORD, MAX_CELL_COORD),
        cy0.clamp(-MAX_CELL_COORD, MAX_CELL_COORD),
        cy1.clamp(-MAX_CELL_COORD, MAX_CELL_COORD),
    )
}

/// 2D Amanatides-Woo DDA grid traversal along `(origin.xy, dir.xy)` up to `max_t`.
/// Calls `visit(cx, cy, t_enter)` in front-to-back order; stops early if `visit` returns `false`.
pub fn dda_2d_ray(
    origin: [f32; 3],
    dir: [f32; 3],
    max_t: f32,
    mut visit: impl FnMut(i32, i32, f32) -> bool,
) {
    let cs = PHYSX_GRID_CELL_SIZE;
    let inv_cs = INV_PHYSX_GRID_CELL_SIZE;
    let mut cx = (origin[0] * inv_cs).floor() as i32;
    let mut cy = (origin[1] * inv_cs).floor() as i32;
    let end_x = origin[0] + dir[0] * max_t;
    let end_y = origin[1] + dir[1] * max_t;
    let end_cx = (end_x * inv_cs).floor() as i32;
    let end_cy = (end_y * inv_cs).floor() as i32;

    if cx == end_cx && cy == end_cy {
        let _ = visit(cx.clamp(-MAX_CELL_COORD, MAX_CELL_COORD), cy.clamp(-MAX_CELL_COORD, MAX_CELL_COORD), 0.0);
        return;
    }

    let step_x = if dir[0] > 0.0 { 1 } else if dir[0] < 0.0 { -1 } else { 0 };
    let step_y = if dir[1] > 0.0 { 1 } else if dir[1] < 0.0 { -1 } else { 0 };

    let (mut t_max_x, t_delta_x) = if step_x != 0 {
        let next_bx = if step_x > 0 { (cx + 1) as f32 * cs } else { cx as f32 * cs };
        (((next_bx - origin[0]) / dir[0]).max(0.0), (cs / dir[0]).abs())
    } else {
        (f32::INFINITY, f32::INFINITY)
    };
    let (mut t_max_y, t_delta_y) = if step_y != 0 {
        let next_by = if step_y > 0 { (cy + 1) as f32 * cs } else { cy as f32 * cs };
        (((next_by - origin[1]) / dir[1]).max(0.0), (cs / dir[1]).abs())
    } else {
        (f32::INFINITY, f32::INFINITY)
    };

    let mut t_cur = 0.0f32;
    for _ in 0..2048 {
        if t_cur > max_t {
            break;
        }
        let ccx = cx.clamp(-MAX_CELL_COORD, MAX_CELL_COORD);
        let ccy = cy.clamp(-MAX_CELL_COORD, MAX_CELL_COORD);
        if !visit(ccx, ccy, t_cur) {
            break;
        }
        if cx == end_cx && cy == end_cy {
            break;
        }
        if t_max_x < t_max_y {
            t_cur = t_max_x;
            t_max_x += t_delta_x;
            cx += step_x;
        } else {
            t_cur = t_max_y;
            t_max_y += t_delta_y;
            cy += step_y;
        }
    }
}

/// Exact PhysX `0x3aeb280` / `0x3aebb60` swap-remove of touches with `distance > block_dist`.
pub fn prune_touches_beyond_block<T: Copy>(
    touches: &mut [T],
    nb_touches: &mut u32,
    block_dist: f32,
    dist_of: impl Fn(&T) -> f32,
) {
    let mut n = (*nb_touches as usize).min(touches.len());
    let mut i = 0usize;
    while i < n {
        if dist_of(&touches[i]) > block_dist {
            n -= 1;
            touches[i] = touches[n];
        } else {
            i += 1;
        }
    }
    *nb_touches = n as u32;
}

/// Compact 32-byte flat BVH node for non-HISM `QueryOnly` ISMs (or HISMs without matching `ClusterTree`).
#[derive(Clone, Copy, Debug)]
pub struct BvhNode {
    pub min: [f32; 3],
    /// If `count > 0`, leaf starting index in `indices`; else left child node index.
    pub first_or_left: u32,
    pub max: [f32; 3],
    /// If `> 0`, leaf instance count; if `0`, internal node (`right = first_or_left + 1` or stored via `right_child`).
    pub count: u32,
}

#[derive(Clone, Debug, Default)]
pub struct CompactBvh {
    pub nodes: Vec<BvhNode>,
    pub right_child: Vec<u32>,
    pub indices: Vec<i32>,
}

impl CompactBvh {
    pub fn build(items: &[(i32, [f32; 3], [f32; 3])]) -> Self {
        if items.is_empty() {
            return Self::default();
        }
        let mut work: Vec<(i32, [f32; 3], [f32; 3], [f32; 3])> = items
            .iter()
            .map(|&(idx, bmin, bmax)| {
                let c = [(bmin[0] + bmax[0]) * 0.5, (bmin[1] + bmax[1]) * 0.5, (bmin[2] + bmax[2]) * 0.5];
                (idx, bmin, bmax, c)
            })
            .collect();
        let mut nodes = Vec::with_capacity((items.len() / 4).max(1));
        let mut right_child = Vec::with_capacity((items.len() / 4).max(1));
        let mut indices = Vec::with_capacity(items.len());
        Self::build_rec(&mut work, &mut nodes, &mut right_child, &mut indices, 0);
        Self { nodes, right_child, indices }
    }

    fn build_rec(
        slice: &mut [(i32, [f32; 3], [f32; 3], [f32; 3])],
        nodes: &mut Vec<BvhNode>,
        right_child: &mut Vec<u32>,
        indices: &mut Vec<i32>,
        depth: u32,
    ) -> u32 {
        let mut bmin = [f32::INFINITY; 3];
        let mut bmax = [f32::NEG_INFINITY; 3];
        let mut cmin = [f32::INFINITY; 3];
        let mut cmax = [f32::NEG_INFINITY; 3];
        for &(_, imin, imax, c) in slice.iter() {
            for a in 0..3 {
                if imin[a] < bmin[a] {
                    bmin[a] = imin[a];
                }
                if imax[a] > bmax[a] {
                    bmax[a] = imax[a];
                }
                if c[a] < cmin[a] {
                    cmin[a] = c[a];
                }
                if c[a] > cmax[a] {
                    cmax[a] = c[a];
                }
            }
        }
        let node_idx = nodes.len() as u32;
        if slice.len() <= 8 || depth >= 28 {
            let first = indices.len() as u32;
            for &(idx, _, _, _) in slice.iter() {
                indices.push(idx);
            }
            nodes.push(BvhNode { min: bmin, first_or_left: first, max: bmax, count: slice.len() as u32 });
            right_child.push(0);
            return node_idx;
        }
        let ext = [cmax[0] - cmin[0], cmax[1] - cmin[1], cmax[2] - cmin[2]];
        let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] {
            0
        } else if ext[1] >= ext[2] {
            1
        } else {
            2
        };
        if ext[axis] < 1e-4 {
            let first = indices.len() as u32;
            for &(idx, _, _, _) in slice.iter() {
                indices.push(idx);
            }
            nodes.push(BvhNode { min: bmin, first_or_left: first, max: bmax, count: slice.len() as u32 });
            right_child.push(0);
            return node_idx;
        }
        let mid_val = (cmin[axis] + cmax[axis]) * 0.5;
        let mut mid = 0usize;
        for i in 0..slice.len() {
            if slice[i].3[axis] < mid_val {
                slice.swap(i, mid);
                mid += 1;
            }
        }
        if mid == 0 || mid == slice.len() {
            mid = slice.len() / 2;
        }
        nodes.push(BvhNode { min: bmin, first_or_left: 0, max: bmax, count: 0 });
        right_child.push(0);
        let (left_s, right_s) = slice.split_at_mut(mid);
        let left_idx = Self::build_rec(left_s, nodes, right_child, indices, depth + 1);
        let right_idx = Self::build_rec(right_s, nodes, right_child, indices, depth + 1);
        nodes[node_idx as usize].first_or_left = left_idx;
        right_child[node_idx as usize] = right_idx;
        node_idx
    }

    pub fn traverse_aabb(&self, qmin: [f32; 3], qmax: [f32; 3], mut on_inst: impl FnMut(i32) -> bool) {
        if self.nodes.is_empty() {
            return;
        }
        let mut stack = [0u32; 64];
        let mut sp = 1usize;
        stack[0] = 0;
        while sp > 0 {
            sp -= 1;
            let ni = stack[sp] as usize;
            let n = &self.nodes[ni];
            if !aabb_overlaps(n.min, n.max, qmin, qmax) {
                continue;
            }
            if n.count > 0 {
                let s = n.first_or_left as usize;
                let e = s + n.count as usize;
                for &idx in &self.indices[s..e] {
                    if !on_inst(idx) {
                        return;
                    }
                }
            } else if sp + 2 <= stack.len() {
                stack[sp] = self.right_child[ni];
                stack[sp + 1] = n.first_or_left;
                sp += 2;
            }
        }
    }

    pub fn traverse_ray(
        &self,
        origin: [f32; 3],
        dir: [f32; 3],
        max_t: &mut f32,
        mut on_inst: impl FnMut(i32, &mut f32) -> bool,
    ) {
        if self.nodes.is_empty() {
            return;
        }
        let mut stack = [(0u32, 0.0f32); 64];
        let Some(t0) = ray_aabb_intersect(origin, dir, *max_t, self.nodes[0].min, self.nodes[0].max) else {
            return;
        };
        let mut sp = 1usize;
        stack[0] = (0, t0);
        while sp > 0 {
            sp -= 1;
            let (ni_u, nt) = stack[sp];
            if nt > *max_t {
                continue;
            }
            let ni = ni_u as usize;
            let n = &self.nodes[ni];
            if n.count > 0 {
                let s = n.first_or_left as usize;
                let e = s + n.count as usize;
                for &idx in &self.indices[s..e] {
                    if !on_inst(idx, max_t) {
                        return;
                    }
                }
            } else {
                let li = n.first_or_left as usize;
                let ri = self.right_child[ni] as usize;
                let tl = ray_aabb_intersect(origin, dir, *max_t, self.nodes[li].min, self.nodes[li].max);
                let tr = ray_aabb_intersect(origin, dir, *max_t, self.nodes[ri].min, self.nodes[ri].max);
                match (tl, tr) {
                    (Some(a), Some(b)) => {
                        if sp + 2 <= stack.len() {
                            if a <= b {
                                stack[sp] = (ri as u32, b);
                                stack[sp + 1] = (li as u32, a);
                            } else {
                                stack[sp] = (li as u32, a);
                                stack[sp + 1] = (ri as u32, b);
                            }
                            sp += 2;
                        }
                    }
                    (Some(a), None) => {
                        if sp < stack.len() {
                            stack[sp] = (li as u32, a);
                            sp += 1;
                        }
                    }
                    (None, Some(b)) => {
                        if sp < stack.len() {
                            stack[sp] = (ri as u32, b);
                            sp += 1;
                        }
                    }
                    (None, None) => {}
                }
            }
        }
    }

    pub fn traverse_sweep(
        &self,
        qmin: [f32; 3],
        qmax: [f32; 3],
        dir: [f32; 3],
        max_t: &mut f32,
        mut on_inst: impl FnMut(i32, &mut f32) -> bool,
    ) {
        if self.nodes.is_empty() {
            return;
        }
        let mut stack = [(0u32, 0.0f32); 64];
        let Some(t0) = swept_aabb_intersect(qmin, qmax, dir, *max_t, self.nodes[0].min, self.nodes[0].max) else {
            return;
        };
        let mut sp = 1usize;
        stack[0] = (0, t0);
        while sp > 0 {
            sp -= 1;
            let (ni_u, nt) = stack[sp];
            if nt > *max_t {
                continue;
            }
            let ni = ni_u as usize;
            let n = &self.nodes[ni];
            if n.count > 0 {
                let s = n.first_or_left as usize;
                let e = s + n.count as usize;
                for &idx in &self.indices[s..e] {
                    if !on_inst(idx, max_t) {
                        return;
                    }
                }
            } else {
                let li = n.first_or_left as usize;
                let ri = self.right_child[ni] as usize;
                let tl = swept_aabb_intersect(qmin, qmax, dir, *max_t, self.nodes[li].min, self.nodes[li].max);
                let tr = swept_aabb_intersect(qmin, qmax, dir, *max_t, self.nodes[ri].min, self.nodes[ri].max);
                match (tl, tr) {
                    (Some(a), Some(b)) => {
                        if sp + 2 <= stack.len() {
                            if a <= b {
                                stack[sp] = (ri as u32, b);
                                stack[sp + 1] = (li as u32, a);
                            } else {
                                stack[sp] = (li as u32, a);
                                stack[sp + 1] = (ri as u32, b);
                            }
                            sp += 2;
                        }
                    }
                    (Some(a), None) => {
                        if sp < stack.len() {
                            stack[sp] = (li as u32, a);
                            sp += 1;
                        }
                    }
                    (None, Some(b)) => {
                        if sp < stack.len() {
                            stack[sp] = (ri as u32, b);
                            sp += 1;
                        }
                    }
                    (None, None) => {}
                }
            }
        }
    }
}

/// Traverses an HISM `FClusterNode` tree against a component-local ray `(origin, dir, max_t)`.
pub fn traverse_cluster_tree_ray(
    nodes: &[FClusterNode],
    origin: [f32; 3],
    dir: [f32; 3],
    pad: f32,
    max_t: &mut f32,
    mut on_leaf: impl FnMut(i32, i32, &mut f32) -> bool,
) {
    if nodes.is_empty() {
        return;
    }
    let mut stack = [(0usize, 0.0f32); 128];
    let r = &nodes[0];
    let Some(t0) = ray_aabb_intersect(
        origin,
        dir,
        *max_t,
        [r.bound_min[0] - pad, r.bound_min[1] - pad, r.bound_min[2] - pad],
        [r.bound_max[0] + pad, r.bound_max[1] + pad, r.bound_max[2] + pad],
    ) else {
        return;
    };
    let mut sp = 1usize;
    stack[0] = (0, t0);
    while sp > 0 {
        sp -= 1;
        let (ni, nt) = stack[sp];
        if nt > *max_t || ni >= nodes.len() {
            continue;
        }
        let n = &nodes[ni];
        if n.first_child < 0 {
            if !on_leaf(n.first_instance, n.last_instance, max_t) {
                return;
            }
        } else {
            let fc = n.first_child as usize;
            let lc = (n.last_child as usize).min(nodes.len().saturating_sub(1));
            let base_sp = sp;
            for c in fc..=lc {
                let cn = &nodes[c];
                if let Some(tc) = ray_aabb_intersect(
                    origin,
                    dir,
                    *max_t,
                    [cn.bound_min[0] - pad, cn.bound_min[1] - pad, cn.bound_min[2] - pad],
                    [cn.bound_max[0] + pad, cn.bound_max[1] + pad, cn.bound_max[2] + pad],
                ) && sp < stack.len()
                {
                    stack[sp] = (c, tc);
                    sp += 1;
                }
            }
            // Sort newly pushed children descending by t so nearest pops first.
            if sp > base_sp + 1 {
                stack[base_sp..sp].sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
            }
        }
    }
}

/// Traverses an HISM `FClusterNode` tree against a component-local swept AABB `(qmin, qmax, dir, max_t)`.
pub fn traverse_cluster_tree_sweep(
    nodes: &[FClusterNode],
    qmin: [f32; 3],
    qmax: [f32; 3],
    dir: [f32; 3],
    pad: f32,
    max_t: &mut f32,
    mut on_leaf: impl FnMut(i32, i32, &mut f32) -> bool,
) {
    if nodes.is_empty() {
        return;
    }
    let mut stack = [(0usize, 0.0f32); 128];
    let r = &nodes[0];
    let Some(t0) = swept_aabb_intersect(
        qmin,
        qmax,
        dir,
        *max_t,
        [r.bound_min[0] - pad, r.bound_min[1] - pad, r.bound_min[2] - pad],
        [r.bound_max[0] + pad, r.bound_max[1] + pad, r.bound_max[2] + pad],
    ) else {
        return;
    };
    let mut sp = 1usize;
    stack[0] = (0, t0);
    while sp > 0 {
        sp -= 1;
        let (ni, nt) = stack[sp];
        if nt > *max_t || ni >= nodes.len() {
            continue;
        }
        let n = &nodes[ni];
        if n.first_child < 0 {
            if !on_leaf(n.first_instance, n.last_instance, max_t) {
                return;
            }
        } else {
            let fc = n.first_child as usize;
            let lc = (n.last_child as usize).min(nodes.len().saturating_sub(1));
            let base_sp = sp;
            for c in fc..=lc {
                let cn = &nodes[c];
                if let Some(tc) = swept_aabb_intersect(
                    qmin,
                    qmax,
                    dir,
                    *max_t,
                    [cn.bound_min[0] - pad, cn.bound_min[1] - pad, cn.bound_min[2] - pad],
                    [cn.bound_max[0] + pad, cn.bound_max[1] + pad, cn.bound_max[2] + pad],
                ) && sp < stack.len()
                {
                    stack[sp] = (c, tc);
                    sp += 1;
                }
            }
            if sp > base_sp + 1 {
                stack[base_sp..sp].sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
            }
        }
    }
}

/// Traverses an HISM `FClusterNode` tree against a component-local query AABB `[lmin, lmax]`.
pub fn traverse_cluster_tree_aabb(
    nodes: &[FClusterNode],
    lmin: [f32; 3],
    lmax: [f32; 3],
    pad: f32,
    mut on_leaf: impl FnMut(i32, i32) -> bool,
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
        if !aabb_overlaps(
            [n.bound_min[0] - pad, n.bound_min[1] - pad, n.bound_min[2] - pad],
            [n.bound_max[0] + pad, n.bound_max[1] + pad, n.bound_max[2] + pad],
            lmin,
            lmax,
        ) {
            continue;
        }
        if n.first_child < 0 {
            if !on_leaf(n.first_instance, n.last_instance) {
                return;
            }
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

struct IsmPhysxEntry {
    ism: usize,
    px_scene: usize,
    phys_scene: usize,
    body_setup: usize,
    body_setup_flags_79: u8,
    num_instances: i32,
    all_query_only: bool,
    /// Compact 1-bit-per-instance bitmap for mixed ISMs (`bit i == 1` iff instance `i` is QueryOnly).
    query_only_bits: Vec<u64>,
    world_min: [f32; 3],
    world_max: [f32; 3],
    grid_bounds: (i32, i32, i32, i32),
    proto_body: usize,
    proto_actor: usize,
    proto_shapes: Vec<ProtoShape>,
    neg_proto_body: usize,
    /// Parallel to `proto_shapes`: mirrored `PxConvexMesh*` / `PxTriangleMesh*` when `det(scale) < 0`.
    neg_mesh_ptrs: Vec<Option<usize>>,
    /// Union of all `proto_shapes` local AABBs (unscaled mesh space).
    mesh_local_min: [f32; 3],
    mesh_local_max: [f32; 3],
    /// Extra pad over `StaticMesh` render bounds if collision extends slightly past cluster bounds.
    cluster_pad: f32,
    accel: AccelMode,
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

struct LazyIsmPhysxInner {
    entries: Vec<Option<Arc<IsmPhysxEntry>>>,
    free_ids: Vec<u32>,
    ism_to_id: HashMap<usize, u32>,
    /// `(px_scene, cell_x, cell_y) -> list of entry IDs`.
    grid: HashMap<(usize, i32, i32), Vec<u32>>,
    /// Number of registered ISMs per `PxScene*` (O(1) fast-skip for scenes with 0 lazy ISMs).
    scene_counts: HashMap<usize, u32>,
    is_hism_cls_cache: HashMap<usize, bool>,
}

struct DetachedCacheInner {
    bodies: HashMap<(usize, i32), DetachedHitBody>,
    by_ism: HashMap<usize, Vec<i32>>,
    silenced_overrides: HashSet<(usize, i32)>,
}

#[repr(C)]
struct SharedIsmPhysxState {
    magic: u64,
    version: u32,
    struct_size: u32,
    stat_isms_registered: AtomicU64,
    stat_isms_pure: AtomicU64,
    stat_isms_mixed: AtomicU64,
    stat_isms_empty: AtomicU64,
    stat_deferred_bodies: AtomicU64,
    stat_empty_bodies_skipped: AtomicU64,
    stat_solid_bodies: AtomicU64,
    stat_detached_materialized: AtomicU64,
    stat_raycast_queries: AtomicU64,
    stat_overlap_queries: AtomicU64,
    stat_sweep_queries: AtomicU64,
    stat_raycast_hits: AtomicU64,
    stat_overlap_hits: AtomicU64,
    stat_sweep_hits: AtomicU64,
    stat_prefilter_skips: AtomicU64,
    stat_bvh_nodes: AtomicU64,
    stat_resp_freed_bytes: AtomicU64,
    inner: RwLock<LazyIsmPhysxInner>,
    detached: Mutex<DetachedCacheInner>,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct IsmPhysxStats {
    pub isms_registered: u64,
    pub isms_pure: u64,
    pub isms_mixed: u64,
    pub isms_empty: u64,
    pub deferred_bodies: u64,
    pub empty_bodies_skipped: u64,
    pub solid_bodies: u64,
    pub detached_materialized: u64,
    pub raycast_queries: u64,
    pub overlap_queries: u64,
    pub sweep_queries: u64,
    pub raycast_hits: u64,
    pub overlap_hits: u64,
    pub sweep_hits: u64,
    pub prefilter_skips: u64,
    pub bvh_nodes: u64,
    pub grid_cells: u64,
    pub resp_freed_bytes: u64,
}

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
        stat_isms_registered: AtomicU64::new(0),
        stat_isms_pure: AtomicU64::new(0),
        stat_isms_mixed: AtomicU64::new(0),
        stat_isms_empty: AtomicU64::new(0),
        stat_deferred_bodies: AtomicU64::new(0),
        stat_empty_bodies_skipped: AtomicU64::new(0),
        stat_solid_bodies: AtomicU64::new(0),
        stat_detached_materialized: AtomicU64::new(0),
        stat_raycast_queries: AtomicU64::new(0),
        stat_overlap_queries: AtomicU64::new(0),
        stat_sweep_queries: AtomicU64::new(0),
        stat_raycast_hits: AtomicU64::new(0),
        stat_overlap_hits: AtomicU64::new(0),
        stat_sweep_hits: AtomicU64::new(0),
        stat_prefilter_skips: AtomicU64::new(0),
        stat_bvh_nodes: AtomicU64::new(0),
        stat_resp_freed_bytes: AtomicU64::new(0),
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
    let grid_cells = st.inner.read().map(|g| g.grid.len() as u64).unwrap_or(0);
    IsmPhysxStats {
        isms_registered: st.stat_isms_registered.load(Ordering::Relaxed),
        isms_pure: st.stat_isms_pure.load(Ordering::Relaxed),
        isms_mixed: st.stat_isms_mixed.load(Ordering::Relaxed),
        isms_empty: st.stat_isms_empty.load(Ordering::Relaxed),
        deferred_bodies: st.stat_deferred_bodies.load(Ordering::Relaxed),
        empty_bodies_skipped: st.stat_empty_bodies_skipped.load(Ordering::Relaxed),
        solid_bodies: st.stat_solid_bodies.load(Ordering::Relaxed),
        detached_materialized: st.stat_detached_materialized.load(Ordering::Relaxed),
        raycast_queries: st.stat_raycast_queries.load(Ordering::Relaxed),
        overlap_queries: st.stat_overlap_queries.load(Ordering::Relaxed),
        sweep_queries: st.stat_sweep_queries.load(Ordering::Relaxed),
        raycast_hits: st.stat_raycast_hits.load(Ordering::Relaxed),
        overlap_hits: st.stat_overlap_hits.load(Ordering::Relaxed),
        sweep_hits: st.stat_sweep_hits.load(Ordering::Relaxed),
        prefilter_skips: st.stat_prefilter_skips.load(Ordering::Relaxed),
        bvh_nodes: st.stat_bvh_nodes.load(Ordering::Relaxed),
        grid_cells,
        resp_freed_bytes: st.stat_resp_freed_bytes.load(Ordering::Relaxed),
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

#[inline]
unsafe fn ue_free(ptr: usize) {
    let f: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    f(ptr);
}

#[inline]
unsafe fn ue_realloc(ptr: usize, bytes: usize, align: u32) -> usize {
    let f: extern "C" fn(usize, usize, u32) -> usize = unsafe { std::mem::transmute(FMEMORY_REALLOC) };
    f(ptr, bytes, align)
}

#[inline]
unsafe fn cpp_new(size: usize) -> usize {
    let f: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(OPERATOR_NEW) };
    f(size)
}

#[inline]
unsafe fn cpp_delete(ptr: usize) {
    let f: extern "C" fn(usize) = unsafe { std::mem::transmute(OPERATOR_DELETE) };
    f(ptr);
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
unsafe fn ism_get_body_setup(ism: usize) -> usize {
    if ism < 0x10000 {
        return 0;
    }
    let vt = unsafe { *(ism as *const usize) };
    if vt < 0x10000 {
        return 0;
    }
    let f: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(*((vt + VOFF_GET_BODY_SETUP) as *const usize)) };
    f(ism)
}

#[inline]
unsafe fn phys_scene_get_px_scene(phys_scene: usize, scene_type: u32) -> usize {
    if phys_scene < 0x10000 {
        return 0;
    }
    let f: extern "C" fn(usize, u32) -> usize = unsafe { std::mem::transmute(FPHYS_SCENE_GET_PX_SCENE) };
    f(phys_scene, scene_type)
}

/// Returns `(static_actors, dynamic_actors)` in the live game world's `PST_Sync` PhysX scene.
pub unsafe fn game_world_px_actor_counts() -> (u32, u32) {
    let world = ark_server_abi::world::game_world();
    if world < 0x10000 {
        return (0, 0);
    }
    let phys_scene = unsafe { *((world + WORLD_PHYS_SCENE) as *const usize) };
    let px_scene = unsafe { phys_scene_get_px_scene(phys_scene, 0) };
    if px_scene < 0x10000 {
        return (0, 0);
    }
    let get_nb: extern "C" fn(usize, *const u16) -> u32 = unsafe { std::mem::transmute(PHYSX_NPSCENE_GET_NB_ACTORS) };
    let flag_static: u16 = 1; // PxActorTypeSelectionFlag::eRIGID_STATIC = 1
    let flag_dynamic: u16 = 2; // eRIGID_DYNAMIC = 2
    let statics = get_nb(px_scene, &flag_static);
    let dynamics = get_nb(px_scene, &flag_dynamic);
    (statics, dynamics)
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
unsafe fn read_instance_local_tf(inst_data: usize, idx: i32) -> Transform3 {
    let src = (inst_data + (idx as usize) * ISM_INSTANCE_ELEM_SIZE) as *const f32;
    let mut mat = AlignedFMatrix([0.0; 16]);
    unsafe { std::ptr::copy_nonoverlapping(src, mat.0.as_mut_ptr(), 16) };
    let mut out = UeTransform { rot: [0.0; 4], trans: [0.0; 4], scale: [1.0; 4] };
    let f: extern "C" fn(*mut UeTransform, *const AlignedFMatrix) =
        unsafe { std::mem::transmute(FTRANSFORM_FROM_MATRIX) };
    f(&mut out, &mat);
    out.to_tf3()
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
unsafe fn free_body_response_array(body: usize) -> u64 {
    if body < 0x10000 {
        return 0;
    }
    let r_data = unsafe { *((body + BODY_INST_RESPONSE_ARRAY) as *const usize) };
    let r_num = unsafe { *((body + BODY_INST_RESPONSE_ARRAY + 8) as *const i32) };
    let r_max = unsafe { *((body + BODY_INST_RESPONSE_ARRAY + 12) as *const i32) };
    if r_data >= 0x10000 && !cas::is_cas_ptr(r_data) && r_num >= 0 && r_max >= r_num && r_max <= 64 {
        unsafe {
            ue_free(r_data);
            *((body + BODY_INST_RESPONSE_ARRAY) as *mut usize) = 0;
            *((body + BODY_INST_RESPONSE_ARRAY + 8) as *mut i32) = 0;
            *((body + BODY_INST_RESPONSE_ARRAY + 12) as *mut i32) = 0;
        }
        return (r_max as u64) * (FRESPONSE_CHANNEL_SIZE as u64);
    }
    0
}

/// Exact destruction of a heap-allocated `FBodyInstance` matching `ClearAllInstanceBodies` (`0x2698aa0..0x2698af5`).
unsafe fn destroy_body_instance(body: usize) {
    if body < 0x10000 {
        return;
    }
    let term: extern "C" fn(usize) = unsafe { std::mem::transmute(FBODY_INSTANCE_TERM_BODY) };
    term(body);
    let ref_cnt = unsafe { *((body + BODY_INST_CHAR_DEBUG_REF) as *const usize) };
    if ref_cnt >= 0x10000 {
        let strong = unsafe { *(ref_cnt as *mut i32) } - 1;
        unsafe { *(ref_cnt as *mut i32) = strong };
        if strong == 0 {
            let obj = unsafe { *((ref_cnt + 8) as *const usize) };
            let dtor_addr = unsafe { *((ref_cnt + 16) as *const usize) };
            if dtor_addr >= 0x10000 {
                let dtor: extern "C" fn(usize) = unsafe { std::mem::transmute(dtor_addr) };
                dtor(obj);
            }
            let weak = unsafe { *((ref_cnt + 4) as *mut i32) } - 1;
            unsafe { *((ref_cnt + 4) as *mut i32) = weak };
            if weak == 0 {
                unsafe { cpp_delete(ref_cnt) };
            }
        }
    }
    let r_data = unsafe { *((body + BODY_INST_RESPONSE_ARRAY) as *const usize) };
    if r_data >= 0x10000 && !cas::is_cas_ptr(r_data) {
        unsafe { ue_free(r_data) };
    }
    unsafe { cpp_delete(body) };
}

#[inline]
unsafe fn px_shape_get_local_pose(shape: usize) -> PxTransform {
    let mut out = PxTransform::IDENTITY;
    let f: extern "C" fn(*mut PxTransform, usize) -> *mut PxTransform =
        unsafe { std::mem::transmute(PHYSX_SHAPE_GET_LOCAL_POSE) };
    f(&mut out, shape);
    out
}

#[inline]
unsafe fn px_shape_get_flags(shape: usize) -> u8 {
    let mut out = 0u8;
    let f: extern "C" fn(*mut u8, usize) -> *mut u8 = unsafe { std::mem::transmute(PHYSX_SHAPE_GET_FLAGS) };
    f(&mut out, shape);
    out
}

#[inline]
unsafe fn px_shape_get_query_filter_data(shape: usize) -> PxFilterData {
    // Verified `0x3aee9e0`: reads `[shape + 0x50]` (word0/word1) and `[shape + 0x58]` (word2/word3).
    let f: extern "C" fn(usize) -> PxFilterData = unsafe { std::mem::transmute(PHYSX_SHAPE_GET_QUERY_FILTER_DATA) };
    f(shape)
}

#[inline]
unsafe fn px_geom_world_bounds(geom_ptr: *const u8, pose: &PxTransform, inflation: f32) -> PxBounds3 {
    let mut out = PxBounds3::default();
    let f: extern "C" fn(*mut PxBounds3, *const u8, *const PxTransform, f32) -> *mut PxBounds3 =
        unsafe { std::mem::transmute(PHYSX_GEOM_QUERY_WORLD_BOUNDS) };
    f(&mut out, geom_ptr, pose as *const PxTransform, inflation);
    out
}

#[inline]
unsafe fn px_geom_raycast(
    origin: &[f32; 3],
    unit_dir: &[f32; 3],
    geom: *const u8,
    pose: &PxTransform,
    max_dist: f32,
    hit_flags: &u16,
    max_hits: u32,
    out_hits: *mut PxRaycastHit,
) -> u32 {
    let f: extern "C" fn(
        *const [f32; 3],
        *const [f32; 3],
        *const u8,
        *const PxTransform,
        f32,
        *const u16,
        u32,
        *mut PxRaycastHit,
    ) -> u32 = unsafe { std::mem::transmute(PHYSX_GEOM_QUERY_RAYCAST) };
    f(origin, unit_dir, geom, pose, max_dist, hit_flags, max_hits, out_hits)
}

#[inline]
unsafe fn px_geom_overlap(
    geom0: *const u8,
    pose0: &PxTransform,
    geom1: *const u8,
    pose1: &PxTransform,
) -> bool {
    let f: extern "C" fn(*const u8, *const PxTransform, *const u8, *const PxTransform) -> bool =
        unsafe { std::mem::transmute(PHYSX_GEOM_QUERY_OVERLAP) };
    f(geom0, pose0, geom1, pose1)
}

#[inline]
unsafe fn px_geom_sweep(
    unit_dir: &[f32; 3],
    distance: f32,
    geom0: *const u8,
    pose0: &PxTransform,
    geom1: *const u8,
    pose1: &PxTransform,
    out_hit: *mut PxSweepHit,
    hit_flags: &u16,
    inflation: f32,
) -> bool {
    let f: extern "C" fn(
        *const [f32; 3],
        f32,
        *const u8,
        *const PxTransform,
        *const u8,
        *const PxTransform,
        *mut PxSweepHit,
        *const u16,
        f32,
    ) -> bool = unsafe { std::mem::transmute(PHYSX_GEOM_QUERY_SWEEP) };
    f(unit_dir, distance, geom0, pose0, geom1, pose1, out_hit, hit_flags, inflation)
}

#[inline]
unsafe fn px_prefilter(
    filter_call: usize,
    query_data: &PxFilterData,
    shape: usize,
    actor: usize,
    hit_flags: &mut u16,
) -> u32 {
    let vt = unsafe { *(filter_call as *const usize) };
    if vt < 0x10000 {
        return PX_HIT_BLOCK;
    }
    let f: extern "C" fn(usize, *const PxFilterData, usize, usize, *mut u16) -> u32 =
        unsafe { std::mem::transmute(*(vt as *const usize)) };
    f(filter_call, query_data, shape, actor, hit_flags)
}

#[inline]
unsafe fn px_postfilter(filter_call: usize, query_data: &PxFilterData, hit_ptr: *const u8) -> u32 {
    let vt = unsafe { *(filter_call as *const usize) };
    if vt < 0x10000 {
        return PX_HIT_BLOCK;
    }
    let f: extern "C" fn(usize, *const PxFilterData, *const u8) -> u32 =
        unsafe { std::mem::transmute(*((vt + 8) as *const usize)) };
    f(filter_call, query_data, hit_ptr)
}

enum ProtoBuildResult {
    Ok(usize, usize, Vec<usize>),
    /// `InitBody` created no `PxRigidActor` / 0 collision shapes for this `BodySetup` + scale.
    NoShapes,
    /// Allocation failure or >64 shapes (fall back to native).
    Unsupported,
}

/// Builds a detached `FBodyInstance` + `NpRigidStatic` + `NpShape`s (NOT inserted into `PxScene`)
/// at the given `UeTransform` and `QueryOnly` collision enabled.
unsafe fn build_detached_proto_body_detailed(
    ism: usize,
    body_setup: usize,
    phys_scene: usize,
    tf: &UeTransform,
    instance_idx: i32,
) -> ProtoBuildResult {
    let body = unsafe { cpp_new(FBODY_INSTANCE_SIZE) };
    if body < 0x10000 {
        return ProtoBuildResult::Unsupported;
    }
    let ctor: extern "C" fn(usize) = unsafe { std::mem::transmute(FBODY_INSTANCE_CTOR) };
    let copy_props: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(FBODY_INSTANCE_COPY_PROPS) };
    let set_coll: extern "C" fn(usize, i32, u8) = unsafe { std::mem::transmute(FBODY_INSTANCE_SET_COLL_ENABLED) };
    let init_body: extern "C" fn(usize, usize, *const UeTransform, usize, usize, usize) =
        unsafe { std::mem::transmute(FBODY_INSTANCE_INIT_BODY) };

    ctor(body);
    copy_props(body, ism + PRIM_COMP_BODY_INSTANCE);
    unsafe {
        *(body as *mut i32) = instance_idx;
        let f98 = *((body + BODY_INST_FLAGS_98) as *const u8);
        *((body + BODY_INST_FLAGS_98) as *mut u8) = f98 & !0x0c; // !bSimulatePhysics & !bAutoWeld
    }
    set_coll(body, 1, 0); // QueryOnly

    SUPPRESS_SCENE_ADD_ACTOR.with(|c| c.set(true));
    init_body(body, body_setup, tf as *const UeTransform, ism, phys_scene, 0);
    SUPPRESS_SCENE_ADD_ACTOR.with(|c| c.set(false));

    let _ = unsafe { free_body_response_array(body) };

    let actor = unsafe { *((body + FBODY_INSTANCE_RIGID_ACTOR_SYNC) as *const usize) };
    if actor < 0x10000 {
        unsafe { destroy_body_instance(body) };
        return ProtoBuildResult::NoShapes;
    }
    let get_nb: extern "C" fn(usize) -> u32 = unsafe { std::mem::transmute(PHYSX_RIGID_STATIC_GET_NB_SHAPES) };
    let get_shapes: extern "C" fn(usize, *mut usize, u32, u32) -> u32 =
        unsafe { std::mem::transmute(PHYSX_RIGID_STATIC_GET_SHAPES) };
    let nb = get_nb(actor) as usize;
    if nb == 0 {
        unsafe { destroy_body_instance(body) };
        return ProtoBuildResult::NoShapes;
    }
    if nb > 64 {
        unsafe { destroy_body_instance(body) };
        return ProtoBuildResult::Unsupported;
    }
    let mut shapes = vec![0usize; nb];
    let got = get_shapes(actor, shapes.as_mut_ptr(), nb as u32, 0) as usize;
    shapes.truncate(got);
    if shapes.is_empty() {
        unsafe { destroy_body_instance(body) };
        return ProtoBuildResult::NoShapes;
    }
    ProtoBuildResult::Ok(body, actor, shapes)
}

unsafe fn build_detached_proto_body(
    ism: usize,
    body_setup: usize,
    phys_scene: usize,
    tf: &UeTransform,
    instance_idx: i32,
) -> Option<(usize, usize, Vec<usize>)> {
    match unsafe { build_detached_proto_body_detailed(ism, body_setup, phys_scene, tf, instance_idx) } {
        ProtoBuildResult::Ok(b, a, s) => Some((b, a, s)),
        _ => None,
    }
}

unsafe fn extract_proto_shapes(shapes: &[usize], body_setup_flags_79: u8) -> Option<Vec<ProtoShape>> {
    let get_type: extern "C" fn(usize) -> i32 = unsafe { std::mem::transmute(PHYSX_SHAPE_GET_GEOM_TYPE) };
    let get_sphere: extern "C" fn(usize, *mut PxSphereGeom) -> bool =
        unsafe { std::mem::transmute(PHYSX_SHAPE_GET_SPHERE_GEOM) };
    let get_capsule: extern "C" fn(usize, *mut PxCapsuleGeom) -> bool =
        unsafe { std::mem::transmute(PHYSX_SHAPE_GET_CAPSULE_GEOM) };
    let get_box: extern "C" fn(usize, *mut PxBoxGeom) -> bool =
        unsafe { std::mem::transmute(PHYSX_SHAPE_GET_BOX_GEOM) };
    let get_convex: extern "C" fn(usize, *mut PxConvexMeshGeom) -> bool =
        unsafe { std::mem::transmute(PHYSX_SHAPE_GET_CONVEX_GEOM) };
    let get_trimesh: extern "C" fn(usize, *mut PxTriangleMeshGeom) -> bool =
        unsafe { std::mem::transmute(PHYSX_SHAPE_GET_TRIMESH_GEOM) };
    let is_ragdoll = (body_setup_flags_79 & 0x08) != 0;

    let mut out = Vec::with_capacity(shapes.len());
    for &s in shapes {
        if s < 0x10000 {
            return None;
        }
        let gtype = get_type(s);
        let local_pose = unsafe { px_shape_get_local_pose(s) };
        let filter_data = unsafe { px_shape_get_query_filter_data(s) };
        let shape_flags = unsafe { px_shape_get_flags(s) };
        let (geom, bounds) = match gtype {
            0 => {
                let mut g = PxSphereGeom { geom_type: 0, radius: 0.0 };
                if !get_sphere(s, &mut g) {
                    return None;
                }
                let b = unsafe { px_geom_world_bounds(&g as *const _ as *const u8, &local_pose, 1.0) };
                (ProtoGeom::Sphere { radius: g.radius }, b)
            }
            2 => {
                let mut g = PxCapsuleGeom { geom_type: 2, radius: 0.0, half_height: 0.0 };
                if !get_capsule(s, &mut g) {
                    return None;
                }
                let b = unsafe { px_geom_world_bounds(&g as *const _ as *const u8, &local_pose, 1.0) };
                (ProtoGeom::Capsule { radius: g.radius, half_height: g.half_height, is_player_ragdoll: is_ragdoll }, b)
            }
            3 => {
                let mut g = PxBoxGeom { geom_type: 3, half_extents: [0.0; 3] };
                if !get_box(s, &mut g) {
                    return None;
                }
                let b = unsafe { px_geom_world_bounds(&g as *const _ as *const u8, &local_pose, 1.0) };
                (ProtoGeom::Box { half_extents: g.half_extents }, b)
            }
            4 => {
                let mut g = PxConvexMeshGeom {
                    geom_type: 4,
                    scale: [1.0; 3],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    convex_mesh: 0,
                    mesh_flags: 0,
                    _pad: [0; 7],
                };
                if !get_convex(s, &mut g) || g.convex_mesh < 0x10000 {
                    return None;
                }
                let b = unsafe { px_geom_world_bounds(&g as *const _ as *const u8, &local_pose, 1.0) };
                (ProtoGeom::Convex { mesh: g.convex_mesh, mesh_flags: g.mesh_flags, base_scale: g.scale }, b)
            }
            5 => {
                let mut g = PxTriangleMeshGeom {
                    geom_type: 5,
                    scale: [1.0; 3],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    mesh_flags: 0,
                    _pad: [0; 7],
                    triangle_mesh: 0,
                };
                if !get_trimesh(s, &mut g) || g.triangle_mesh < 0x10000 {
                    return None;
                }
                let b = unsafe { px_geom_world_bounds(&g as *const _ as *const u8, &local_pose, 1.0) };
                (ProtoGeom::TriMesh { mesh: g.triangle_mesh, mesh_flags: g.mesh_flags }, b)
            }
            _ => return None,
        };
        out.push(ProtoShape {
            geom,
            local_pose,
            filter_data,
            shape_flags,
            proto_shape_ptr: s,
            local_aabb: (bounds.min, bounds.max),
        });
    }
    Some(out)
}

/// Lazily materializes a real detached `(FBodyInstance, NpRigidStatic, NpShape*)` for `(ism, idx)`
/// on an actual scene-query hit, and caches it for future hits & `FHitResult::BodyInstance` lifetime.
unsafe fn get_or_materialize_detached_body(entry: &IsmPhysxEntry, idx: i32) -> Option<DetachedHitBody> {
    let st = shared_state();
    if let Ok(g) = st.detached.lock()
        && let Some(&cached) = g.bodies.get(&(entry.ism, idx))
    {
        return Some(cached);
    }
    let inst_data = unsafe { *((entry.ism + ISM_PER_INSTANCE_DATA) as *const usize) };
    let inst_num = unsafe { *((entry.ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
    if inst_data < 0x10000 || idx < 0 || idx >= inst_num {
        return None;
    }
    let comp_tf = unsafe { read_comp_transform(entry.ism) };
    let inst_tf = unsafe { read_instance_local_tf(inst_data, idx) };
    let world_tf = compose_transform(&comp_tf, &inst_tf);
    let ue_tf = UeTransform {
        rot: world_tf.rot,
        trans: [world_tf.trans[0], world_tf.trans[1], world_tf.trans[2], 0.0],
        scale: [world_tf.scale[0], world_tf.scale[1], world_tf.scale[2], 0.0],
    };
    let (body, actor, shape_vec) =
        unsafe { build_detached_proto_body(entry.ism, entry.body_setup, entry.phys_scene, &ue_tf, idx)? };
    let mut shapes = [0usize; 8];
    let nb = shape_vec.len().min(8);
    for (i, &s) in shape_vec.iter().take(nb).enumerate() {
        shapes[i] = s;
    }
    let rec = DetachedHitBody { body_inst: body, actor, shapes, nb_shapes: nb as u8 };

    let Ok(mut g) = st.detached.lock() else {
        unsafe { destroy_body_instance(body) };
        return None;
    };
    if let Some(&race) = g.bodies.get(&(entry.ism, idx)) {
        drop(g);
        unsafe { destroy_body_instance(body) };
        return Some(race);
    }
    g.bodies.insert((entry.ism, idx), rec);
    g.by_ism.entry(entry.ism).or_default().push(idx);
    st.stat_detached_materialized.fetch_add(1, Ordering::Relaxed);
    Some(rec)
}

fn class_is_hism_cached(cls: usize, cache: &mut HashMap<usize, bool>) -> bool {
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
        if fname_eq_ascii(name_idx, b"HierarchicalInstancedStaticMeshComponent") {
            found = true;
            break;
        }
        cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
    }
    cache.insert(cls, found);
    found
}

fn grid_insert_entry(
    grid: &mut HashMap<(usize, i32, i32), Vec<u32>>,
    px_scene: usize,
    id: u32,
    gb: (i32, i32, i32, i32),
) {
    let (cx0, cx1, cy0, cy1) = gb;
    for cx in cx0..=cx1 {
        for cy in cy0..=cy1 {
            let v = grid.entry((px_scene, cx, cy)).or_default();
            if !v.contains(&id) {
                v.push(id);
            }
        }
    }
}

fn grid_remove_entry(
    grid: &mut HashMap<(usize, i32, i32), Vec<u32>>,
    px_scene: usize,
    id: u32,
    gb: (i32, i32, i32, i32),
) {
    let (cx0, cx1, cy0, cy1) = gb;
    for cx in cx0..=cx1 {
        for cy in cy0..=cy1 {
            if let Some(v) = grid.get_mut(&(px_scene, cx, cy)) {
                if let Some(pos) = v.iter().position(|&x| x == id) {
                    v.swap_remove(pos);
                }
                if v.is_empty() {
                    grid.remove(&(px_scene, cx, cy));
                }
            }
        }
    }
}

unsafe fn unregister_ism(ism: usize) {
    let st = shared_state();
    if st.stat_isms_registered.load(Ordering::Relaxed) == 0 {
        return;
    }
    let removed_entry: Option<Arc<IsmPhysxEntry>> = {
        let Ok(mut g) = st.inner.write() else { return };
        let Some(id) = g.ism_to_id.remove(&ism) else { return };
        let entry = g.entries[id as usize].take();
        g.free_ids.push(id);
        if let Some(ref e) = entry {
            if !e.proto_shapes.is_empty() {
                grid_remove_entry(&mut g.grid, e.px_scene, id, e.grid_bounds);
                if let Some(cnt) = g.scene_counts.get_mut(&e.px_scene) {
                    *cnt = cnt.saturating_sub(1);
                    if *cnt == 0 {
                        g.scene_counts.remove(&e.px_scene);
                    }
                }
            }
        }
        entry
    };
    let detached_to_free: Vec<usize> = {
        let Ok(mut d) = st.detached.lock() else {
            return;
        };
        let mut out = Vec::new();
        if let Some(idxs) = d.by_ism.remove(&ism) {
            for idx in idxs {
                d.silenced_overrides.remove(&(ism, idx));
                if let Some(rec) = d.bodies.remove(&(ism, idx)) {
                    out.push(rec.body_inst);
                }
            }
        }
        out
    };
    for body in detached_to_free {
        unsafe { destroy_body_instance(body) };
    }
    if let Some(e) = removed_entry {
        unsafe {
            if e.proto_body >= 0x10000 {
                destroy_body_instance(e.proto_body);
            }
            if e.neg_proto_body >= 0x10000 {
                destroy_body_instance(e.neg_proto_body);
            }
        }
    }
}

/// Checks whether `ism` currently has a valid HISM `ClusterTree` + `SortedInstances`/`SortedInstancesBulk`.
unsafe fn read_hism_cluster_tree(ism: usize, inst_num: i32) -> Option<(&'static [FClusterNode], &'static [i32])> {
    let cluster_arr = unsafe { *((ism + HISM_CLUSTER_TREE_PTR) as *const usize) };
    if cluster_arr < 0x10000 {
        return None;
    }
    let c_data = unsafe { *(cluster_arr as *const usize) };
    let c_num = unsafe { *((cluster_arr + 8) as *const i32) };
    if c_data < 0x10000 || c_num <= 0 || c_num > 2_000_000 {
        return None;
    }
    let d1 = unsafe { *((ism + HISM_SORTED_INSTANCES) as *const usize) };
    let n1 = unsafe { *((ism + HISM_SORTED_INSTANCES + 8) as *const i32) };
    let sorted = if d1 >= 0x10000 && n1 == inst_num {
        unsafe { std::slice::from_raw_parts(d1 as *const i32, n1 as usize) }
    } else {
        let d2 = unsafe { *((ism + HISM_SORTED_INSTANCES_BULK) as *const usize) };
        let n2 = unsafe { *((ism + HISM_SORTED_INSTANCES_BULK + 8) as *const i32) };
        if d2 >= 0x10000 && n2 == inst_num {
            unsafe { std::slice::from_raw_parts(d2 as *const i32, n2 as usize) }
        } else {
            return None;
        }
    };
    let nodes = unsafe { std::slice::from_raw_parts(c_data as *const FClusterNode, c_num as usize) };
    Some((nodes, sorted))
}

// ---------------------------------------------------------------------------
// Core ISM Lifecycle Hooks
// ---------------------------------------------------------------------------

extern "C" fn hook_npscene_add_actor(scene: usize, actor: usize, bvh: usize) {
    if SUPPRESS_SCENE_ADD_ACTOR.with(|c| c.get()) {
        return;
    }
    let orig: extern "C" fn(usize, usize, usize) =
        unsafe { std::mem::transmute(NPSCENE_ADD_ACTOR_ORIG.load(Ordering::Relaxed)) };
    orig(scene, actor, bvh);
}

/// Registers an ISM whose `BodySetup` produces zero PhysX actors/shapes across all `num` instances
/// (e.g., `(bs_flags_79 & 0x20) == 0` with all positive scales, or `InitBody` producing 0 shapes).
/// Leaves `InstanceBodies` empty (0 B) instead of allocating `num * 344 B` dead `FBodyInstance`
/// shells with `RigidActorSync == NULL`. Not inserted into the 2D query grid (0 query overhead),
/// yet registered in `ism_to_id` so `with_empty_bodies_guard` protects all ISM/HISM lifecycle hooks.
unsafe fn register_zero_shape_ism(
    ism: usize,
    px_scene: usize,
    phys_scene: usize,
    body_setup: usize,
    bs_flags_79: u8,
    num: i32,
) {
    unsafe {
        let old_data = *((ism + ISM_INSTANCE_BODIES) as *const usize);
        if old_data >= 0x10000 {
            let _ = ue_realloc(old_data, 0, 0);
        }
        *((ism + ISM_INSTANCE_BODIES) as *mut usize) = 0;
        *((ism + ISM_INSTANCE_BODIES + 8) as *mut i32) = 0;
        *((ism + ISM_INSTANCE_BODIES + 12) as *mut i32) = 0;
    }
    let entry = Arc::new(IsmPhysxEntry {
        ism,
        px_scene,
        phys_scene,
        body_setup,
        body_setup_flags_79: bs_flags_79,
        num_instances: num,
        all_query_only: false,
        query_only_bits: Vec::new(),
        world_min: [0.0; 3],
        world_max: [0.0; 3],
        grid_bounds: (0, -1, 0, -1),
        proto_body: 0,
        proto_actor: 0,
        proto_shapes: Vec::new(),
        neg_proto_body: 0,
        neg_mesh_ptrs: Vec::new(),
        mesh_local_min: [0.0; 3],
        mesh_local_max: [0.0; 3],
        cluster_pad: 0.0,
        accel: AccelMode::SmallList(Vec::new()),
    });
    let st = shared_state();
    if let Ok(mut g) = st.inner.write() {
        let id = if let Some(fid) = g.free_ids.pop() {
            g.entries[fid as usize] = Some(entry);
            fid
        } else {
            let id = g.entries.len() as u32;
            g.entries.push(Some(entry));
            id
        };
        g.ism_to_id.insert(ism, id);
    }
    st.stat_isms_registered.fetch_add(1, Ordering::Relaxed);
    st.stat_isms_empty.fetch_add(1, Ordering::Relaxed);
    st.stat_empty_bodies_skipped.fetch_add(num.max(0) as u64, Ordering::Relaxed);
}

/// Replaces `UInstancedStaticMeshComponent::CreateAllInstanceBodies` (`0x2698930`):
/// - Keeps 100% of solid `QueryAndPhysics` / `PhysicsOnly` instances as native PhysX bodies (and frees
///   their dead `ResponseArray` copies).
/// - Defers all `QueryOnly` instances to our spatial query bridge with 0 per-instance PhysX allocation.
extern "C" fn hook_ism_create_all_instance_bodies(ism: usize) {
    let orig: extern "C" fn(usize) =
        unsafe { std::mem::transmute(ISM_CREATE_BODIES_ORIG.load(Ordering::Relaxed)) };
    if !lazy_ism_physx_enabled() || ism < 0x10000 {
        orig(ism);
        if active(BIT_RAM_OPT) && ism >= 0x10000 {
            unsafe { free_all_ism_response_arrays(ism) };
        }
        return;
    }
    // Always unregister any prior registration on rebuild.
    unsafe { unregister_ism(ism) };

    let static_mesh = unsafe { *((ism + STATIC_MESH_PTR_OFF) as *const usize) };
    let inst_data = unsafe { *((ism + ISM_PER_INSTANCE_DATA) as *const usize) };
    let num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
    let mobility = unsafe { *((ism + COMP_MOBILITY_OFF) as *const u8) };
    let tick_reg = (unsafe { *((ism + COMP_TICK_FLAGS_39) as *const u8) } & 0x80) != 0;
    let cur_attached = unsafe { *((ism + ISM_CURRENT_ATTACHED_IDX) as *const i32) };

    if static_mesh < 0x10000
        || inst_data < 0x10000
        || num <= 0
        || num > 5_000_000
        || mobility == 2 // Movable uses PxAggregate; keep native
        || (tick_reg && cur_attached == 0)
    {
        orig(ism);
        unsafe { free_all_ism_response_arrays(ism) };
        return;
    }

    let body_setup = unsafe { ism_get_body_setup(ism) };
    let world = unsafe { ism_get_world(ism) };
    if body_setup < 0x10000 || world < 0x10000 {
        orig(ism);
        unsafe { free_all_ism_response_arrays(ism) };
        return;
    }
    let phys_scene = unsafe { *((world + WORLD_PHYS_SCENE) as *const usize) };
    let px_scene = unsafe { phys_scene_get_px_scene(phys_scene, 0) };
    if phys_scene < 0x10000 || px_scene < 0x10000 {
        orig(ism);
        unsafe { free_all_ism_response_arrays(ism) };
        return;
    }

    let comp_coll = unsafe { *((ism + PRIM_COMP_BODY_INSTANCE + BODY_INST_COLLISION_ENABLED) as *const u8) };
    let is_falling_tree = (unsafe { *((ism + ISM_FLAGS_760) as *const u8) } & 0x02) != 0;
    let mesh_unscaled_bounds = unsafe { *((ism + ISM_MESH_UNSCALED_BOUNDS) as *const f32) };
    let bs_flags_79 = unsafe { *((body_setup + BODY_SETUP_FLAGS_79) as *const u8) };
    let comp_tf = unsafe { read_comp_transform(ism) };

    // Fast pre-pass: classify each instance into QueryOnly vs Solid (QueryAndPhysics/PhysicsOnly) vs Invalid.
    let n = num as usize;
    let mut query_only_indices: Vec<i32> = Vec::new();
    let mut solid_indices: Vec<i32> = Vec::new();
    let mut any_neg_det = false;
    let mut all_valid_are_qo = true;

    // Fast path: if `is_falling_tree || comp_coll == 1`, EVERY valid instance is QueryOnly — we can
    // skip checking `solid_indices` unless scale fails `InitBody` validity.
    for i in 0..num {
        let inst_tf = unsafe { read_instance_local_tf(inst_data, i) };
        let world_tf = compose_transform(&comp_tf, &inst_tf);
        if !is_valid_body_scale(world_tf.scale, bs_flags_79) {
            continue;
        }
        if is_query_only_instance(comp_coll, is_falling_tree, mesh_unscaled_bounds, world_tf.scale) {
            query_only_indices.push(i);
            if world_tf.scale[0] * world_tf.scale[1] * world_tf.scale[2] < 0.0 {
                any_neg_det = true;
            }
        } else {
            all_valid_are_qo = false;
            solid_indices.push(i);
        }
    }

    if query_only_indices.is_empty() && solid_indices.is_empty() {
        // Every instance failed `is_valid_body_scale` (e.g. BodySetup has no cooked collision for its
        // scale sign) -> native InitBody exits early with RigidActorSync==NULL for all `num` instances.
        // Skip allocating `num * 344 B` dead FBodyInstance shells!
        unsafe { register_zero_shape_ism(ism, px_scene, phys_scene, body_setup, bs_flags_79, num) };
        return;
    }

    if query_only_indices.is_empty() {
        // 100% solid ISM -> run native CreateAllInstanceBodies untouched!
        orig(ism);
        unsafe { free_all_ism_response_arrays(ism) };
        shared_state().stat_solid_bodies.fetch_add(solid_indices.len() as u64, Ordering::Relaxed);
        return;
    }

    // Build ONE detached prototype FBodyInstance + PxShape(s) at Scale3D = (1, 1, 1).
    let pos_tf = UeTransform::identity_with_scale([1.0, 1.0, 1.0]);
    let (proto_body, proto_actor, proto_shape_ptrs) =
        match unsafe { build_detached_proto_body_detailed(ism, body_setup, phys_scene, &pos_tf, 0) } {
            ProtoBuildResult::Ok(b, a, s) => (b, a, s),
            ProtoBuildResult::NoShapes => {
                // Confirm mirrored scale also has no shapes if any negative-determinant instance exists.
                let neg_also_empty = if any_neg_det {
                    let neg_tf = UeTransform::identity_with_scale([-1.0, 1.0, 1.0]);
                    match unsafe { build_detached_proto_body_detailed(ism, body_setup, phys_scene, &neg_tf, 0) } {
                        ProtoBuildResult::NoShapes => true,
                        ProtoBuildResult::Ok(nb, _, _) => {
                            unsafe { destroy_body_instance(nb) };
                            false
                        }
                        ProtoBuildResult::Unsupported => false,
                    }
                } else {
                    true
                };
                if neg_also_empty {
                    unsafe { register_zero_shape_ism(ism, px_scene, phys_scene, body_setup, bs_flags_79, num) };
                    return;
                }
                orig(ism);
                unsafe { free_all_ism_response_arrays(ism) };
                return;
            }
            ProtoBuildResult::Unsupported => {
                // >64 shapes or alloc failure -> fall back to native cleanly.
                orig(ism);
                unsafe { free_all_ism_response_arrays(ism) };
                return;
            }
        };
    let Some(proto_shapes) = (unsafe { extract_proto_shapes(&proto_shape_ptrs, bs_flags_79) }) else {
        unsafe { destroy_body_instance(proto_body) };
        orig(ism);
        unsafe { free_all_ism_response_arrays(ism) };
        return;
    };

    // If any QueryOnly instance has negative determinant scale, also extract mirrored meshes once.
    let mut neg_proto_body = 0usize;
    let mut neg_mesh_ptrs: Vec<Option<usize>> = vec![None; proto_shapes.len()];
    if any_neg_det {
        let neg_tf = UeTransform::identity_with_scale([-1.0, 1.0, 1.0]);
        if let Some((nb, _na, nshapes)) = unsafe { build_detached_proto_body(ism, body_setup, phys_scene, &neg_tf, 0) }
        {
            if let Some(np) = unsafe { extract_proto_shapes(&nshapes, bs_flags_79) }
                && np.len() == proto_shapes.len()
            {
                neg_proto_body = nb;
                for (i, s) in np.iter().enumerate() {
                    neg_mesh_ptrs[i] = match s.geom {
                        ProtoGeom::Convex { mesh, .. } => Some(mesh),
                        ProtoGeom::TriMesh { mesh, .. } => Some(mesh),
                        _ => None,
                    };
                }
            } else {
                unsafe { destroy_body_instance(nb) };
            }
        }
    }

    // Union of unscaled prototype shapes' local AABBs.
    let mut mesh_local_min = [f32::INFINITY; 3];
    let mut mesh_local_max = [f32::NEG_INFINITY; 3];
    for ps in &proto_shapes {
        for a in 0..3 {
            if ps.local_aabb.0[a] < mesh_local_min[a] {
                mesh_local_min[a] = ps.local_aabb.0[a];
            }
            if ps.local_aabb.1[a] > mesh_local_max[a] {
                mesh_local_max[a] = ps.local_aabb.1[a];
            }
        }
    }
    if !mesh_local_min[0].is_finite() {
        mesh_local_min = [-100.0; 3];
        mesh_local_max = [100.0; 3];
    }

    let st = shared_state();
    let is_hism = {
        let ism_cls = unsafe { *((ism + OBJ_CLASS) as *const usize) };
        st.inner
            .write()
            .map(|mut g| class_is_hism_cached(ism_cls, &mut g.is_hism_cls_cache))
            .unwrap_or(false)
    };

    // Determine acceleration structure & component world AABB.
    let has_cluster_tree = is_hism && unsafe { read_hism_cluster_tree(ism, num) }.is_some();
    let mut cluster_pad = CLUSTER_LOCAL_PAD;
    let (accel, world_min, world_max) = if has_cluster_tree {
        let (nodes, _) = unsafe { read_hism_cluster_tree(ism, num) }.unwrap();
        let root = &nodes[0];
        // Compute exact worst-case collision overhang beyond cluster bounds?
        // For HISM, ClusterTree bounds already encompass StaticMesh bounds * instance transforms;
        // add a small safety pad for collision shapes that protrude slightly beyond visual bounds.
        let shape_extent = (mesh_local_max[0] - mesh_local_min[0])
            .max(mesh_local_max[1] - mesh_local_min[1])
            .max(mesh_local_max[2] - mesh_local_min[2]);
        cluster_pad = (shape_extent * 0.05).clamp(CLUSTER_LOCAL_PAD, 128.0);
        let (wmin, wmax) = transform_aabb(&comp_tf, root.bound_min, root.bound_max, cluster_pad);
        (AccelMode::HismClusterTree, wmin, wmax)
    } else if query_only_indices.len() <= 16 {
        let mut wmin = [f32::INFINITY; 3];
        let mut wmax = [f32::NEG_INFINITY; 3];
        for &i in &query_only_indices {
            let inst_tf = unsafe { read_instance_local_tf(inst_data, i) };
            let world_tf = compose_transform(&comp_tf, &inst_tf);
            let (imin, imax) = transform_aabb(&world_tf, mesh_local_min, mesh_local_max, 1.0);
            for a in 0..3 {
                if imin[a] < wmin[a] {
                    wmin[a] = imin[a];
                }
                if imax[a] > wmax[a] {
                    wmax[a] = imax[a];
                }
            }
        }
        (AccelMode::SmallList(query_only_indices.clone()), wmin, wmax)
    } else {
        let mut items = Vec::with_capacity(query_only_indices.len());
        let mut wmin = [f32::INFINITY; 3];
        let mut wmax = [f32::NEG_INFINITY; 3];
        for &i in &query_only_indices {
            let inst_tf = unsafe { read_instance_local_tf(inst_data, i) };
            let (lmin, lmax) = transform_aabb(&inst_tf, mesh_local_min, mesh_local_max, 1.0);
            items.push((i, lmin, lmax));
            let world_tf = compose_transform(&comp_tf, &inst_tf);
            let (imin, imax) = transform_aabb(&world_tf, mesh_local_min, mesh_local_max, 1.0);
            for a in 0..3 {
                if imin[a] < wmin[a] {
                    wmin[a] = imin[a];
                }
                if imax[a] > wmax[a] {
                    wmax[a] = imax[a];
                }
            }
        }
        let bvh = CompactBvh::build(&items);
        st.stat_bvh_nodes.fetch_add(bvh.nodes.len() as u64, Ordering::Relaxed);
        (AccelMode::CompactBvh(bvh), wmin, wmax)
    };

    if !world_min[0].is_finite() || !world_max[0].is_finite() {
        unsafe {
            destroy_body_instance(proto_body);
            if neg_proto_body >= 0x10000 {
                destroy_body_instance(neg_proto_body);
            }
        }
        orig(ism);
        unsafe { free_all_ism_response_arrays(ism) };
        return;
    }

    // Set up `ism->InstanceBodies`:
    // - Pure QueryOnly (`solid_indices.is_empty()`): leave `InstanceBodies` 0-byte empty!
    // - Mixed: allocate `n` slots, zero-filled, and natively construct ONLY the solid `QueryAndPhysics` bodies!
    let mut resp_freed = 0u64;
    if solid_indices.is_empty() {
        unsafe {
            let old_data = *((ism + ISM_INSTANCE_BODIES) as *const usize);
            if old_data >= 0x10000 {
                let _ = ue_realloc(old_data, 0, 0);
            }
            *((ism + ISM_INSTANCE_BODIES) as *mut usize) = 0;
            *((ism + ISM_INSTANCE_BODIES + 8) as *mut i32) = 0;
            *((ism + ISM_INSTANCE_BODIES + 12) as *mut i32) = 0;
        }
    } else {
        let bytes = n * 8;
        let old_data = unsafe { *((ism + ISM_INSTANCE_BODIES) as *const usize) };
        let new_data = unsafe { ue_realloc(old_data, bytes, 0) };
        if new_data < 0x10000 {
            unsafe {
                destroy_body_instance(proto_body);
                if neg_proto_body >= 0x10000 {
                    destroy_body_instance(neg_proto_body);
                }
            }
            orig(ism);
            unsafe { free_all_ism_response_arrays(ism) };
            return;
        }
        unsafe {
            std::ptr::write_bytes(new_data as *mut u8, 0, bytes);
            *((ism + ISM_INSTANCE_BODIES) as *mut usize) = new_data;
            *((ism + ISM_INSTANCE_BODIES + 8) as *mut i32) = num;
            *((ism + ISM_INSTANCE_BODIES + 12) as *mut i32) = num;
        }
        let ctor: extern "C" fn(usize) = unsafe { std::mem::transmute(FBODY_INSTANCE_CTOR) };
        let init_inst: extern "C" fn(usize, i32, usize) = unsafe { std::mem::transmute(ISM_INIT_INSTANCE_BODY) };
        for &si in &solid_indices {
            let body = unsafe { cpp_new(FBODY_INSTANCE_SIZE) };
            if body < 0x10000 {
                continue;
            }
            ctor(body);
            unsafe { *((new_data + (si as usize) * 8) as *mut usize) = body };
            init_inst(ism, si, body);
            resp_freed += unsafe { free_body_response_array(body) };
        }
    }
    if resp_freed > 0 {
        st.stat_resp_freed_bytes.fetch_add(resp_freed, Ordering::Relaxed);
    }

    let query_only_bits = if all_valid_are_qo && query_only_indices.len() == n {
        Vec::new()
    } else {
        let mut bits = vec![0u64; (n + 63) / 64];
        for &qi in &query_only_indices {
            let u = qi as usize;
            bits[u >> 6] |= 1u64 << (u & 63);
        }
        bits
    };
    let all_query_only = query_only_bits.is_empty();
    let grid_bounds = grid_bounds_2d(world_min, world_max);

    let entry = Arc::new(IsmPhysxEntry {
        ism,
        px_scene,
        phys_scene,
        body_setup,
        body_setup_flags_79: bs_flags_79,
        num_instances: num,
        all_query_only,
        query_only_bits,
        world_min,
        world_max,
        grid_bounds,
        proto_body,
        proto_actor,
        proto_shapes,
        neg_proto_body,
        neg_mesh_ptrs,
        mesh_local_min,
        mesh_local_max,
        cluster_pad,
        accel,
    });

    if let Ok(mut g) = st.inner.write() {
        let id = if let Some(fid) = g.free_ids.pop() {
            g.entries[fid as usize] = Some(entry);
            fid
        } else {
            let id = g.entries.len() as u32;
            g.entries.push(Some(entry));
            id
        };
        g.ism_to_id.insert(ism, id);
        grid_insert_entry(&mut g.grid, px_scene, id, grid_bounds);
        *g.scene_counts.entry(px_scene).or_insert(0) += 1;
    }

    st.stat_isms_registered.fetch_add(1, Ordering::Relaxed);
    if solid_indices.is_empty() {
        st.stat_isms_pure.fetch_add(1, Ordering::Relaxed);
    } else {
        st.stat_isms_mixed.fetch_add(1, Ordering::Relaxed);
    }
    st.stat_deferred_bodies.fetch_add(query_only_indices.len() as u64, Ordering::Relaxed);
    st.stat_solid_bodies.fetch_add(solid_indices.len() as u64, Ordering::Relaxed);
}

unsafe fn free_all_ism_response_arrays(ism: usize) {
    let bodies_data = unsafe { *((ism + ISM_INSTANCE_BODIES) as *const usize) };
    let bodies_num = unsafe { *((ism + ISM_INSTANCE_BODIES + 8) as *const i32) };
    if bodies_data < 0x10000 || bodies_num <= 0 || bodies_num > 10_000_000 {
        return;
    }
    let mut freed = 0u64;
    for i in 0..(bodies_num as usize) {
        let body = unsafe { *((bodies_data + i * 8) as *const usize) };
        freed += unsafe { free_body_response_array(body) };
    }
    if freed > 0 {
        shared_state().stat_resp_freed_bytes.fetch_add(freed, Ordering::Relaxed);
    }
}

extern "C" fn hook_ism_clear_all_instance_bodies(ism: usize) {
    if ism >= 0x10000 {
        unsafe { unregister_ism(ism) };
    }
    let orig: extern "C" fn(usize) = unsafe { std::mem::transmute(ISM_CLEAR_BODIES_ORIG.load(Ordering::Relaxed)) };
    orig(ism);
}

#[inline]
fn is_registered_ism(ism: usize) -> bool {
    if ism < 0x10000 {
        return false;
    }
    let st = shared_state();
    if st.stat_isms_registered.load(Ordering::Relaxed) == 0 {
        return false;
    }
    st.inner.read().map(|g| g.ism_to_id.contains_key(&ism)).unwrap_or(false)
}

/// Temporarily clears `bPhysicsStateCreated` (`[ism+0xc0] & 2`) around `f` when `ism` is a pure
/// `QueryOnly` ISM with 0-byte `InstanceBodies` so HISM `ShowInstance`/`HideInstance`/`RemoveInstance`
/// and `ISM::TickComponent` never dereference NULL `InstanceBodies.Data`.
#[inline]
unsafe fn with_empty_bodies_guard<R>(ism: usize, f: impl FnOnce() -> R) -> R {
    let bodies_num = unsafe { *((ism + ISM_INSTANCE_BODIES + 8) as *const i32) };
    let phys_byte = unsafe { *((ism + COMP_PHYS_CREATED_OFF) as *const u8) };
    if bodies_num == 0 && (phys_byte & 0x02) != 0 && is_registered_ism(ism) {
        unsafe { *((ism + COMP_PHYS_CREATED_OFF) as *mut u8) = phys_byte & !0x02 };
        let r = f();
        let cur = unsafe { *((ism + COMP_PHYS_CREATED_OFF) as *const u8) };
        unsafe { *((ism + COMP_PHYS_CREATED_OFF) as *mut u8) = cur | 0x02 };
        r
    } else {
        f()
    }
}

extern "C" fn hook_hism_show_instance(ism: usize, idx: i32) {
    let orig: extern "C" fn(usize, i32) = unsafe { std::mem::transmute(HISM_SHOW_ORIG.load(Ordering::Relaxed)) };
    unsafe { with_empty_bodies_guard(ism, || orig(ism, idx)) };
    if ism >= 0x10000 && idx >= 0 && is_registered_ism(ism) {
        if let Ok(mut d) = shared_state().detached.lock() {
            d.silenced_overrides.remove(&(ism, idx));
            if let Some(&rec) = d.bodies.get(&(ism, idx)) {
                unsafe { *((rec.body_inst + FBODY_INSTANCE_IS_SILENCED) as *mut u8) = 0 };
            }
        }
    }
}

extern "C" fn hook_hism_hide_instance(ism: usize, idx: i32) {
    let orig: extern "C" fn(usize, i32) = unsafe { std::mem::transmute(HISM_HIDE_ORIG.load(Ordering::Relaxed)) };
    unsafe { with_empty_bodies_guard(ism, || orig(ism, idx)) };
    if ism >= 0x10000 && idx >= 0 && is_registered_ism(ism) {
        if let Ok(mut d) = shared_state().detached.lock() {
            d.silenced_overrides.insert((ism, idx));
            if let Some(&rec) = d.bodies.get(&(ism, idx)) {
                unsafe { *((rec.body_inst + FBODY_INSTANCE_IS_SILENCED) as *mut u8) = 1 };
            }
        }
    }
}

extern "C" fn hook_hism_remove_instance(ism: usize, idx: i32, force: usize) -> u8 {
    let orig: extern "C" fn(usize, i32, usize) -> u8 =
        unsafe { std::mem::transmute(HISM_REMOVE_ORIG.load(Ordering::Relaxed)) };
    let r = unsafe { with_empty_bodies_guard(ism, || orig(ism, idx, force)) };
    if ism >= 0x10000 && idx >= 0 && is_registered_ism(ism) {
        if let Ok(mut d) = shared_state().detached.lock() {
            d.silenced_overrides.insert((ism, idx));
            if let Some(&rec) = d.bodies.get(&(ism, idx)) {
                unsafe { *((rec.body_inst + FBODY_INSTANCE_IS_SILENCED) as *mut u8) = 1 };
            }
        }
    }
    r
}

extern "C" fn hook_ism_tick_component(ism: usize, dt: f32, tick_type: i32, tick_fn: usize) {
    let orig: extern "C" fn(usize, f32, i32, usize) =
        unsafe { std::mem::transmute(ISM_TICK_COMPONENT_ORIG.load(Ordering::Relaxed)) };
    unsafe { with_empty_bodies_guard(ism, || orig(ism, dt, tick_type, tick_fn)) };
}

extern "C" fn hook_ism_add_instance(ism: usize, tf: usize) -> i32 {
    let orig: extern "C" fn(usize, usize) -> i32 =
        unsafe { std::mem::transmute(ISM_ADD_INSTANCE_ORIG.load(Ordering::Relaxed)) };
    if ism >= 0x10000 && is_registered_ism(ism) {
        // Rare runtime AddInstance on a lazy ISM: ensure InstanceBodies has room or rebuild cleanly.
        let bodies_num = unsafe { *((ism + ISM_INSTANCE_BODIES + 8) as *const i32) };
        let inst_num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
        if bodies_num < inst_num {
            // Let AddInstance append to PerInstanceSMData with bPhysicsStateCreated cleared, then rebuild!
            let idx = unsafe { with_empty_bodies_guard(ism, || orig(ism, tf)) };
            if (unsafe { *((ism + COMP_PHYS_CREATED_OFF) as *const u8) } & 0x02) != 0 {
                hook_ism_create_all_instance_bodies(ism);
            }
            return idx;
        }
        let idx = orig(ism, tf);
        // Refresh registration so new instance is indexed.
        if (unsafe { *((ism + COMP_PHYS_CREATED_OFF) as *const u8) } & 0x02) != 0 {
            hook_ism_create_all_instance_bodies(ism);
        }
        return idx;
    }
    orig(ism, tf)
}

extern "C" fn hook_ism_update_instance_transform(ism: usize, idx: i32, new_tf: usize, world_space: u8) -> u8 {
    let orig: extern "C" fn(usize, i32, usize, u8) -> u8 =
        unsafe { std::mem::transmute(ISM_UPDATE_TRANSFORM_ORIG.load(Ordering::Relaxed)) };
    if ism >= 0x10000 && idx >= 0 && is_registered_ism(ism) {
        // Check whether `InstanceBodies[idx]` is NULL or empty (QueryOnly instance!).
        let bodies_num = unsafe { *((ism + ISM_INSTANCE_BODIES + 8) as *const i32) };
        let has_native_body = if idx < bodies_num {
            let data = unsafe { *((ism + ISM_INSTANCE_BODIES) as *const usize) };
            data >= 0x10000 && unsafe { *((data + (idx as usize) * 8) as *const usize) } >= 0x10000
        } else {
            false
        };
        if !has_native_body {
            // Temporarily clear bPhysicsStateCreated so UpdateInstanceTransform updates PerInstanceSMData
            // and bounds without calling SetBodyTransform(NULL)!
            let phys_byte = unsafe { *((ism + COMP_PHYS_CREATED_OFF) as *const u8) };
            unsafe { *((ism + COMP_PHYS_CREATED_OFF) as *mut u8) = phys_byte & !0x02 };
            let r = orig(ism, idx, new_tf, world_space);
            let cur = unsafe { *((ism + COMP_PHYS_CREATED_OFF) as *const u8) };
            unsafe { *((ism + COMP_PHYS_CREATED_OFF) as *mut u8) = cur | (phys_byte & 0x02) };
            // Update detached actor pose if already materialized, and refresh entry bounds.
            if r != 0 {
                let inst_data = unsafe { *((ism + ISM_PER_INSTANCE_DATA) as *const usize) };
                let inst_num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
                if inst_data >= 0x10000 && idx < inst_num {
                    let comp_tf = unsafe { read_comp_transform(ism) };
                    let inst_tf = unsafe { read_instance_local_tf(inst_data, idx) };
                    let wtf = compose_transform(&comp_tf, &inst_tf);
                    if let Ok(d) = shared_state().detached.lock()
                        && let Some(&rec) = d.bodies.get(&(ism, idx))
                    {
                        let pose = PxTransform { q: quat_normalize(wtf.rot), p: wtf.trans };
                        let set_pose: extern "C" fn(usize, *const PxTransform, u8) =
                            unsafe { std::mem::transmute(PHYSX_RIGID_STATIC_SET_GLOBAL_POSE) };
                        set_pose(rec.actor, &pose, 1);
                    }
                }
            }
            return r;
        }
    }
    orig(ism, idx, new_tf, world_space)
}

// ---------------------------------------------------------------------------
// Component-level PreFilter & Per-Instance Spatial Bridge Queries
// ---------------------------------------------------------------------------

#[inline]
fn is_instance_silenced_override(ism: usize, idx: i32) -> bool {
    shared_state()
        .detached
        .lock()
        .map(|d| !d.silenced_overrides.is_empty() && d.silenced_overrides.contains(&(ism, idx)))
        .unwrap_or(false)
}

/// Evaluates component-level `PxFilterData` + `PxQueryFilterCallback::preFilter` ONCE per shape
/// on an ISM component. Returns `false` if ALL shapes are rejected (`eNONE`), allowing us to skip
/// an entire 10,000-instance HISM in ~10 ns without touching `ClusterTree` or `PerInstanceSMData`!
unsafe fn eval_component_prefilter(
    entry: &IsmPhysxEntry,
    filter_data: &PxQueryFilterData,
    filter_call: usize,
    base_hit_flags: u16,
    max_nb_touches: u32,
    out_hit_types: &mut [u32; 16],
    out_hit_flags: &mut [u16; 16],
) -> bool {
    let n = entry.proto_shapes.len().min(16);
    let do_prefilter = (filter_data.flags & PX_QUERY_FLAG_PREFILTER) != 0 && filter_call >= 0x10000;
    let default_type = if (filter_data.flags & PX_QUERY_FLAG_NO_BLOCK) != 0 || max_nb_touches > 0 {
        PX_HIT_TOUCH
    } else {
        PX_HIT_BLOCK
    };
    let mut any_pass = false;
    for i in 0..n {
        let ps = &entry.proto_shapes[i];
        if (ps.shape_flags & PX_SHAPE_FLAG_SCENE_QUERY) == 0 {
            out_hit_types[i] = PX_HIT_NONE;
            continue;
        }
        if !px_filter_data_match(filter_data.data, ps.filter_data) {
            out_hit_types[i] = PX_HIT_NONE;
            continue;
        }
        let mut hf = base_hit_flags;
        let ht = if do_prefilter {
            unsafe { px_prefilter(filter_call, &filter_data.data, ps.proto_shape_ptr, entry.proto_actor, &mut hf) }
        } else {
            default_type
        };
        let ht = if ht == PX_HIT_BLOCK && (filter_data.flags & PX_QUERY_FLAG_NO_BLOCK) != 0 {
            PX_HIT_TOUCH
        } else {
            ht
        };
        out_hit_types[i] = ht;
        out_hit_flags[i] = hf;
        if ht != PX_HIT_NONE {
            any_pass = true;
        }
    }
    any_pass
}

/// Calls `hit_call->processTouches(slice, count)` through its virtual table slot 0.
#[inline]
unsafe fn call_process_touches<H>(vtable: usize, hit_call: usize, ptr: *const H, count: u32) -> bool {
    if vtable < 0x10000 || count == 0 {
        return false;
    }
    let f: extern "C" fn(usize, *const H, u32) -> bool = unsafe { std::mem::transmute(*(vtable as *const usize)) };
    f(hit_call, ptr, count)
}

fn collect_scene_entries_for_aabb(
    px_scene: usize,
    qmin: [f32; 3],
    qmax: [f32; 3],
    out: &mut Vec<Arc<IsmPhysxEntry>>,
) {
    let st = shared_state();
    let Ok(g) = st.inner.read() else { return };
    if g.scene_counts.get(&px_scene).copied().unwrap_or(0) == 0 {
        return;
    }
    let (cx0, cx1, cy0, cy1) = grid_bounds_2d(qmin, qmax);
    let mut seen: HashSet<u32> = HashSet::new();
    for cx in cx0..=cx1 {
        for cy in cy0..=cy1 {
            let Some(bucket) = g.grid.get(&(px_scene, cx, cy)) else { continue };
            for &id in bucket {
                if !seen.insert(id) {
                    continue;
                }
                if let Some(Some(e)) = g.entries.get(id as usize)
                    && aabb_overlaps(e.world_min, e.world_max, qmin, qmax)
                {
                    out.push(Arc::clone(e));
                }
            }
        }
    }
}

fn collect_scene_entries_for_ray(
    px_scene: usize,
    origin: [f32; 3],
    dir: [f32; 3],
    max_t: f32,
    out: &mut Vec<(Arc<IsmPhysxEntry>, f32)>,
) {
    let st = shared_state();
    let Ok(g) = st.inner.read() else { return };
    if g.scene_counts.get(&px_scene).copied().unwrap_or(0) == 0 {
        return;
    }
    let mut seen: HashSet<u32> = HashSet::new();
    dda_2d_ray(origin, dir, max_t, |cx, cy, _t_enter| {
        if let Some(bucket) = g.grid.get(&(px_scene, cx, cy)) {
            for &id in bucket {
                if !seen.insert(id) {
                    continue;
                }
                if let Some(Some(e)) = g.entries.get(id as usize)
                    && let Some(te) = ray_aabb_intersect(origin, dir, max_t, e.world_min, e.world_max)
                {
                    out.push((Arc::clone(e), te));
                }
            }
        }
        true
    });
    if out.len() > 1 {
        out.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
    }
}

fn collect_scene_entries_for_sweep(
    px_scene: usize,
    qmin: [f32; 3],
    qmax: [f32; 3],
    dir: [f32; 3],
    max_t: f32,
    out: &mut Vec<(Arc<IsmPhysxEntry>, f32)>,
) {
    let st = shared_state();
    let Ok(g) = st.inner.read() else { return };
    if g.scene_counts.get(&px_scene).copied().unwrap_or(0) == 0 {
        return;
    }
    let end_min = [qmin[0] + dir[0] * max_t, qmin[1] + dir[1] * max_t, qmin[2] + dir[2] * max_t];
    let end_max = [qmax[0] + dir[0] * max_t, qmax[1] + dir[1] * max_t, qmax[2] + dir[2] * max_t];
    let smin = [qmin[0].min(end_min[0]), qmin[1].min(end_min[1]), qmin[2].min(end_min[2])];
    let smax = [qmax[0].max(end_max[0]), qmax[1].max(end_max[1]), qmax[2].max(end_max[2])];
    let (cx0, cx1, cy0, cy1) = grid_bounds_2d(smin, smax);
    let cell_count = ((cx1 - cx0 + 1) as i64) * ((cy1 - cy0 + 1) as i64);
    let mut seen: HashSet<u32> = HashSet::new();
    if cell_count <= 25 {
        for cx in cx0..=cx1 {
            for cy in cy0..=cy1 {
                let Some(bucket) = g.grid.get(&(px_scene, cx, cy)) else { continue };
                for &id in bucket {
                    if !seen.insert(id) {
                        continue;
                    }
                    if let Some(Some(e)) = g.entries.get(id as usize)
                        && let Some(te) = swept_aabb_intersect(qmin, qmax, dir, max_t, e.world_min, e.world_max)
                    {
                        out.push((Arc::clone(e), te));
                    }
                }
            }
        }
    } else {
        // Long sweep: inflate DDA cells by query half-extent in cells (usually <= 1).
        let q_center = [(qmin[0] + qmax[0]) * 0.5, (qmin[1] + qmax[1]) * 0.5, (qmin[2] + qmax[2]) * 0.5];
        let hx = ((qmax[0] - qmin[0]) * 0.5 * INV_PHYSX_GRID_CELL_SIZE).ceil() as i32;
        let hy = ((qmax[1] - qmin[1]) * 0.5 * INV_PHYSX_GRID_CELL_SIZE).ceil() as i32;
        let pad_c = hx.max(hy).clamp(0, 4);
        dda_2d_ray(q_center, dir, max_t, |cx, cy, _t_enter| {
            for dx in -pad_c..=pad_c {
                for dy in -pad_c..=pad_c {
                    if let Some(bucket) = g.grid.get(&(px_scene, cx + dx, cy + dy)) {
                        for &id in bucket {
                            if !seen.insert(id) {
                                continue;
                            }
                            if let Some(Some(e)) = g.entries.get(id as usize)
                                && let Some(te) =
                                    swept_aabb_intersect(qmin, qmax, dir, max_t, e.world_min, e.world_max)
                            {
                                out.push((Arc::clone(e), te));
                            }
                        }
                    }
                }
            }
            true
        });
    }
    if out.len() > 1 {
        out.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
    }
}

// ---------------------------------------------------------------------------
// 3 PhysX Scene Query Hooks (`NpSceneQueries::multiQuery<Raycast/Overlap/Sweep>`)
// ---------------------------------------------------------------------------

extern "C" fn hook_multi_query_raycast(
    scene: usize,
    input_ptr: *const MultiQueryInput,
    hit_call_ptr: *mut PxRaycastCallback,
    hit_flags_ptr: *const u16,
    cache: usize,
    filter_data_ptr: *const PxQueryFilterData,
    filter_call: usize,
    batch_data: usize,
) -> u8 {
    let orig: extern "C" fn(
        usize,
        *const MultiQueryInput,
        *mut PxRaycastCallback,
        *const u16,
        usize,
        *const PxQueryFilterData,
        usize,
        usize,
    ) -> u8 = unsafe { std::mem::transmute(MULTIQUERY_RAYCAST_ORIG.load(Ordering::Relaxed)) };
    let orig_ret = orig(scene, input_ptr, hit_call_ptr, hit_flags_ptr, cache, filter_data_ptr, filter_call, batch_data);

    if IN_BRIDGE_QUERY.with(|c| c.get())
        || input_ptr.is_null()
        || hit_call_ptr.is_null()
        || hit_flags_ptr.is_null()
        || filter_data_ptr.is_null()
        || batch_data != 0
    {
        return orig_ret;
    }
    let st = shared_state();
    if st.stat_isms_registered.load(Ordering::Relaxed) == 0 {
        return orig_ret;
    }
    let filter_data = unsafe { *filter_data_ptr };
    if (filter_data.flags & PX_QUERY_FLAG_STATIC) == 0 {
        return orig_ret;
    }
    let any_hit = (filter_data.flags & PX_QUERY_FLAG_ANY_HIT) != 0;
    if any_hit && orig_ret != 0 {
        return orig_ret;
    }
    let input = unsafe { *input_ptr };
    if input.ray_origin.is_null() || input.unit_dir.is_null() || input.max_dist <= 0.0 {
        return orig_ret;
    }
    let origin = unsafe { *input.ray_origin };
    let dir = unsafe { *input.unit_dir };
    let base_hit_flags = unsafe { *hit_flags_ptr };
    let hit_call = unsafe { &mut *hit_call_ptr };
    let no_block = (filter_data.flags & PX_QUERY_FLAG_NO_BLOCK) != 0;
    let mut cur_max_dist = if hit_call.has_block != 0 && !no_block {
        hit_call.block.distance.min(input.max_dist)
    } else {
        input.max_dist
    };
    if cur_max_dist <= 0.0 {
        return orig_ret;
    }

    let mut candidates: Vec<(Arc<IsmPhysxEntry>, f32)> = Vec::new();
    collect_scene_entries_for_ray(scene, origin, dir, cur_max_dist, &mut candidates);
    if candidates.is_empty() {
        return orig_ret;
    }

    st.stat_raycast_queries.fetch_add(1, Ordering::Relaxed);
    IN_BRIDGE_QUERY.with(|c| c.set(true));

    let do_postfilter = (filter_data.flags & PX_QUERY_FLAG_POSTFILTER) != 0 && filter_call >= 0x10000;
    let extra_flags: u16 = if (base_hit_flags & PX_HIT_FLAG_MESH_ANY) != 0 || any_hit {
        PX_HIT_FLAG_MESH_ANY
    } else {
        PX_HIT_FLAG_DISTANCE
    };
    let initial_nb_touches = hit_call.nb_touches;
    let mut added_any = false;
    let mut updated_block = false;
    let mut flushed_touches = false;
    let mut stop_all = false;

    for (entry, comp_t) in candidates {
        if stop_all || comp_t > cur_max_dist {
            break;
        }
        let ism = entry.ism;
        let flags = unsafe { *((ism + OBJ_FLAGS) as *const u32) };
        if (flags & INVALID_OBJ_FLAGS) != 0 {
            continue;
        }
        let inst_data = unsafe { *((ism + ISM_PER_INSTANCE_DATA) as *const usize) };
        let inst_num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
        if inst_data < 0x10000 || inst_num <= 0 || inst_num > 5_000_000 {
            continue;
        }

        let mut shape_ht = [0u32; 16];
        let mut shape_hf = [0u16; 16];
        if !unsafe {
            eval_component_prefilter(
                &entry,
                &filter_data,
                filter_call,
                base_hit_flags,
                hit_call.max_nb_touches,
                &mut shape_ht,
                &mut shape_hf,
            )
        } {
            st.stat_prefilter_skips.fetch_add(1, Ordering::Relaxed);
            continue;
        }

        let comp_tf = unsafe { read_comp_transform(ism) };
        let (l_orig, l_dir) = inverse_transform_ray(&comp_tf, origin, dir);
        let nb_shapes = entry.proto_shapes.len().min(16);

        let mut test_instance = |idx: i32, max_t: &mut f32| -> bool {
            if !entry.is_query_only(idx) || idx >= inst_num {
                return true;
            }
            if !unsafe { ism_is_visible(ism, idx) } || is_instance_silenced_override(ism, idx) {
                return true;
            }
            let inst_tf = unsafe { read_instance_local_tf(inst_data, idx) };
            let world_tf = compose_transform(&comp_tf, &inst_tf);
            let (imin, imax) = transform_aabb(&world_tf, entry.mesh_local_min, entry.mesh_local_max, 1.0);
            if ray_aabb_intersect(origin, dir, *max_t, imin, imax).is_none() {
                return true;
            }
            let mut detached_opt: Option<DetachedHitBody> = None;
            for si in 0..nb_shapes {
                let ht_pre = shape_ht[si];
                if ht_pre == PX_HIT_NONE {
                    continue;
                }
                let ps = &entry.proto_shapes[si];
                let Some((scaled_geom, world_pose)) =
                    scale_proto_shape(ps, &world_tf, entry.neg_mesh_ptrs.get(si).copied().flatten())
                else {
                    continue;
                };
                let hf = shape_hf[si] | extra_flags;
                let max_hits = if ht_pre == PX_HIT_TOUCH
                    && (hf & PX_HIT_FLAG_MESH_MULTIPLE) != 0
                    && matches!(ps.geom, ProtoGeom::TriMesh { .. })
                    && hit_call.max_nb_touches > 0
                {
                    16u32
                } else {
                    1u32
                };
                let mut tmp_hits = [PxRaycastHit::default(); 16];
                let n_hits = unsafe {
                    px_geom_raycast(
                        &origin,
                        &dir,
                        scaled_geom.as_ptr(),
                        &world_pose,
                        *max_t,
                        &hf,
                        max_hits,
                        tmp_hits.as_mut_ptr(),
                    )
                };
                if n_hits == 0 {
                    continue;
                }
                if detached_opt.is_none() {
                    detached_opt = unsafe { get_or_materialize_detached_body(&entry, idx) };
                }
                let Some(det) = detached_opt else { continue };
                let det_shape = if si < det.nb_shapes as usize { det.shapes[si] } else { det.shapes[0] };
                for h_i in 0..(n_hits as usize).min(16) {
                    let mut h = tmp_hits[h_i];
                    h.actor = det.actor;
                    h.shape = det_shape;
                    let mut ht = if do_postfilter {
                        unsafe { px_postfilter(filter_call, &filter_data.data, &h as *const _ as *const u8) }
                    } else {
                        ht_pre
                    };
                    if ht == PX_HIT_NONE {
                        continue;
                    }
                    if ht == PX_HIT_BLOCK && no_block {
                        ht = PX_HIT_TOUCH;
                    }
                    if ht == PX_HIT_BLOCK {
                        if h.distance <= *max_t && (hit_call.has_block == 0 || h.distance < hit_call.block.distance) {
                            hit_call.block = h;
                            hit_call.has_block = 1;
                            *max_t = h.distance;
                            updated_block = true;
                            added_any = true;
                            st.stat_raycast_hits.fetch_add(1, Ordering::Relaxed);
                            if any_hit {
                                stop_all = true;
                                return false;
                            }
                        }
                    } else if ht == PX_HIT_TOUCH {
                        if hit_call.max_nb_touches > 0 && !hit_call.touches.is_null() && h.distance <= *max_t {
                            if hit_call.nb_touches >= hit_call.max_nb_touches {
                                let flushed = unsafe {
                                    call_process_touches(
                                        hit_call.vtable,
                                        hit_call_ptr as usize,
                                        hit_call.touches,
                                        hit_call.nb_touches,
                                    )
                                };
                                if flushed {
                                    hit_call.nb_touches = 0;
                                    flushed_touches = true;
                                } else {
                                    continue;
                                }
                            }
                            let slot_i = hit_call.nb_touches as usize;
                            unsafe { *hit_call.touches.add(slot_i) = h };
                            hit_call.nb_touches += 1;
                            added_any = true;
                            st.stat_raycast_hits.fetch_add(1, Ordering::Relaxed);
                            if any_hit {
                                stop_all = true;
                                return false;
                            }
                        } else if any_hit {
                            added_any = true;
                            stop_all = true;
                            return false;
                        }
                    }
                }
            }
            true
        };

        match &entry.accel {
            AccelMode::HismClusterTree => {
                if let Some((nodes, sorted)) = unsafe { read_hism_cluster_tree(ism, inst_num) } {
                    traverse_cluster_tree_ray(nodes, l_orig, l_dir, entry.cluster_pad, &mut cur_max_dist, |f, l, mt| {
                        let s0 = f.max(0) as usize;
                        let s1 = (l.max(-1) as usize).min(sorted.len().saturating_sub(1));
                        if f <= l && s0 < sorted.len() {
                            for &idx in &sorted[s0..=s1] {
                                if !test_instance(idx, mt) {
                                    return false;
                                }
                            }
                        }
                        true
                    });
                } else {
                    for idx in 0..inst_num {
                        if !test_instance(idx, &mut cur_max_dist) {
                            break;
                        }
                    }
                }
            }
            AccelMode::CompactBvh(bvh) => {
                bvh.traverse_ray(l_orig, l_dir, &mut cur_max_dist, |idx, mt| test_instance(idx, mt));
            }
            AccelMode::SmallList(list) => {
                for &idx in list {
                    if !test_instance(idx, &mut cur_max_dist) {
                        break;
                    }
                }
            }
        }
    }

    if updated_block && hit_call.has_block != 0 && hit_call.nb_touches > 0 && !hit_call.touches.is_null() {
        let slice = unsafe { std::slice::from_raw_parts_mut(hit_call.touches, hit_call.max_nb_touches as usize) };
        prune_touches_beyond_block(slice, &mut hit_call.nb_touches, hit_call.block.distance, |h| h.distance);
    }
    let start_i = if flushed_touches { 0 } else { initial_nb_touches.min(hit_call.nb_touches) };
    if hit_call.nb_touches > start_i && !hit_call.touches.is_null() {
        let new_cnt = hit_call.nb_touches - start_i;
        let ptr = unsafe { hit_call.touches.add(start_i as usize) };
        let consumed = unsafe { call_process_touches(hit_call.vtable, hit_call_ptr as usize, ptr, new_cnt) };
        if consumed {
            hit_call.nb_touches = start_i;
        }
    }

    IN_BRIDGE_QUERY.with(|c| c.set(false));
    if orig_ret != 0 || added_any { 1 } else { 0 }
}

extern "C" fn hook_multi_query_overlap(
    scene: usize,
    input_ptr: *const MultiQueryInput,
    hit_call_ptr: *mut PxOverlapCallback,
    hit_flags_ptr: *const u16,
    cache: usize,
    filter_data_ptr: *const PxQueryFilterData,
    filter_call: usize,
    batch_data: usize,
) -> u8 {
    let orig: extern "C" fn(
        usize,
        *const MultiQueryInput,
        *mut PxOverlapCallback,
        *const u16,
        usize,
        *const PxQueryFilterData,
        usize,
        usize,
    ) -> u8 = unsafe { std::mem::transmute(MULTIQUERY_OVERLAP_ORIG.load(Ordering::Relaxed)) };
    let orig_ret = orig(scene, input_ptr, hit_call_ptr, hit_flags_ptr, cache, filter_data_ptr, filter_call, batch_data);

    if IN_BRIDGE_QUERY.with(|c| c.get())
        || input_ptr.is_null()
        || hit_call_ptr.is_null()
        || hit_flags_ptr.is_null()
        || filter_data_ptr.is_null()
        || batch_data != 0
    {
        return orig_ret;
    }
    let st = shared_state();
    if st.stat_isms_registered.load(Ordering::Relaxed) == 0 {
        return orig_ret;
    }
    let filter_data = unsafe { *filter_data_ptr };
    if (filter_data.flags & PX_QUERY_FLAG_STATIC) == 0 {
        return orig_ret;
    }
    let any_hit = (filter_data.flags & PX_QUERY_FLAG_ANY_HIT) != 0;
    let no_block = (filter_data.flags & PX_QUERY_FLAG_NO_BLOCK) != 0;
    let hit_call = unsafe { &mut *hit_call_ptr };
    if (any_hit && orig_ret != 0) || (hit_call.has_block != 0 && !no_block) {
        return orig_ret;
    }
    let input = unsafe { *input_ptr };
    if input.geometry.is_null() || input.pose.is_null() {
        return orig_ret;
    }
    let q_pose = unsafe { *input.pose };
    let q_bounds = unsafe { px_geom_world_bounds(input.geometry, &q_pose, 1.0) };

    let mut candidates: Vec<Arc<IsmPhysxEntry>> = Vec::new();
    collect_scene_entries_for_aabb(scene, q_bounds.min, q_bounds.max, &mut candidates);
    if candidates.is_empty() {
        return orig_ret;
    }

    st.stat_overlap_queries.fetch_add(1, Ordering::Relaxed);
    IN_BRIDGE_QUERY.with(|c| c.set(true));

    let base_hit_flags = unsafe { *hit_flags_ptr };
    let do_postfilter = (filter_data.flags & PX_QUERY_FLAG_POSTFILTER) != 0 && filter_call >= 0x10000;
    let initial_nb_touches = hit_call.nb_touches;
    let mut added_any = false;
    let mut flushed_touches = false;
    let mut stop_all = false;

    for entry in candidates {
        if stop_all {
            break;
        }
        let ism = entry.ism;
        let flags = unsafe { *((ism + OBJ_FLAGS) as *const u32) };
        if (flags & INVALID_OBJ_FLAGS) != 0 {
            continue;
        }
        let inst_data = unsafe { *((ism + ISM_PER_INSTANCE_DATA) as *const usize) };
        let inst_num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
        if inst_data < 0x10000 || inst_num <= 0 || inst_num > 5_000_000 {
            continue;
        }

        let mut shape_ht = [0u32; 16];
        let mut shape_hf = [0u16; 16];
        if !unsafe {
            eval_component_prefilter(
                &entry,
                &filter_data,
                filter_call,
                base_hit_flags,
                hit_call.max_nb_touches,
                &mut shape_ht,
                &mut shape_hf,
            )
        } {
            st.stat_prefilter_skips.fetch_add(1, Ordering::Relaxed);
            continue;
        }

        let comp_tf = unsafe { read_comp_transform(ism) };
        let (lmin, lmax) = inverse_transform_aabb(&comp_tf, q_bounds.min, q_bounds.max);
        let nb_shapes = entry.proto_shapes.len().min(16);

        let mut test_instance = |idx: i32| -> bool {
            if !entry.is_query_only(idx) || idx >= inst_num {
                return true;
            }
            if !unsafe { ism_is_visible(ism, idx) } || is_instance_silenced_override(ism, idx) {
                return true;
            }
            let inst_tf = unsafe { read_instance_local_tf(inst_data, idx) };
            let world_tf = compose_transform(&comp_tf, &inst_tf);
            let (imin, imax) = transform_aabb(&world_tf, entry.mesh_local_min, entry.mesh_local_max, 1.0);
            if !aabb_overlaps(imin, imax, q_bounds.min, q_bounds.max) {
                return true;
            }
            let mut detached_opt: Option<DetachedHitBody> = None;
            for si in 0..nb_shapes {
                let ht_pre = shape_ht[si];
                if ht_pre == PX_HIT_NONE {
                    continue;
                }
                let ps = &entry.proto_shapes[si];
                let Some((scaled_geom, world_pose)) =
                    scale_proto_shape(ps, &world_tf, entry.neg_mesh_ptrs.get(si).copied().flatten())
                else {
                    continue;
                };
                if !unsafe { px_geom_overlap(input.geometry, &q_pose, scaled_geom.as_ptr(), &world_pose) } {
                    continue;
                }
                if detached_opt.is_none() {
                    detached_opt = unsafe { get_or_materialize_detached_body(&entry, idx) };
                }
                let Some(det) = detached_opt else { continue };
                let det_shape = if si < det.nb_shapes as usize { det.shapes[si] } else { det.shapes[0] };
                let h = PxOverlapHit { actor: det.actor, shape: det_shape, face_index: u32::MAX, _pad: 0 };
                let mut ht = if do_postfilter {
                    unsafe { px_postfilter(filter_call, &filter_data.data, &h as *const _ as *const u8) }
                } else {
                    ht_pre
                };
                if ht == PX_HIT_NONE {
                    continue;
                }
                if ht == PX_HIT_BLOCK && no_block {
                    ht = PX_HIT_TOUCH;
                }
                if ht == PX_HIT_BLOCK {
                    hit_call.block = h;
                    hit_call.has_block = 1;
                    added_any = true;
                    st.stat_overlap_hits.fetch_add(1, Ordering::Relaxed);
                    stop_all = true;
                    return false;
                } else if ht == PX_HIT_TOUCH {
                    if hit_call.max_nb_touches > 0 && !hit_call.touches.is_null() {
                        if hit_call.nb_touches >= hit_call.max_nb_touches {
                            let flushed = unsafe {
                                call_process_touches(
                                    hit_call.vtable,
                                    hit_call_ptr as usize,
                                    hit_call.touches,
                                    hit_call.nb_touches,
                                )
                            };
                            if flushed {
                                hit_call.nb_touches = 0;
                                flushed_touches = true;
                            } else {
                                continue;
                            }
                        }
                        let slot_i = hit_call.nb_touches as usize;
                        unsafe { *hit_call.touches.add(slot_i) = h };
                        hit_call.nb_touches += 1;
                        added_any = true;
                        st.stat_overlap_hits.fetch_add(1, Ordering::Relaxed);
                        if any_hit {
                            stop_all = true;
                            return false;
                        }
                    } else if any_hit {
                        added_any = true;
                        stop_all = true;
                        return false;
                    }
                }
            }
            true
        };

        match &entry.accel {
            AccelMode::HismClusterTree => {
                if let Some((nodes, sorted)) = unsafe { read_hism_cluster_tree(ism, inst_num) } {
                    traverse_cluster_tree_aabb(nodes, lmin, lmax, entry.cluster_pad, |f, l| {
                        let s0 = f.max(0) as usize;
                        let s1 = (l.max(-1) as usize).min(sorted.len().saturating_sub(1));
                        if f <= l && s0 < sorted.len() {
                            for &idx in &sorted[s0..=s1] {
                                if !test_instance(idx) {
                                    return false;
                                }
                            }
                        }
                        true
                    });
                } else {
                    for idx in 0..inst_num {
                        if !test_instance(idx) {
                            break;
                        }
                    }
                }
            }
            AccelMode::CompactBvh(bvh) => {
                bvh.traverse_aabb(lmin, lmax, |idx| test_instance(idx));
            }
            AccelMode::SmallList(list) => {
                for &idx in list {
                    if !test_instance(idx) {
                        break;
                    }
                }
            }
        }
    }

    let start_i = if flushed_touches { 0 } else { initial_nb_touches.min(hit_call.nb_touches) };
    if hit_call.nb_touches > start_i && !hit_call.touches.is_null() {
        let new_cnt = hit_call.nb_touches - start_i;
        let ptr = unsafe { hit_call.touches.add(start_i as usize) };
        let consumed = unsafe { call_process_touches(hit_call.vtable, hit_call_ptr as usize, ptr, new_cnt) };
        if consumed {
            hit_call.nb_touches = start_i;
        }
    }

    IN_BRIDGE_QUERY.with(|c| c.set(false));
    if orig_ret != 0 || added_any { 1 } else { 0 }
}

extern "C" fn hook_multi_query_sweep(
    scene: usize,
    input_ptr: *const MultiQueryInput,
    hit_call_ptr: *mut PxSweepCallback,
    hit_flags_ptr: *const u16,
    cache: usize,
    filter_data_ptr: *const PxQueryFilterData,
    filter_call: usize,
    batch_data: usize,
) -> u8 {
    let orig: extern "C" fn(
        usize,
        *const MultiQueryInput,
        *mut PxSweepCallback,
        *const u16,
        usize,
        *const PxQueryFilterData,
        usize,
        usize,
    ) -> u8 = unsafe { std::mem::transmute(MULTIQUERY_SWEEP_ORIG.load(Ordering::Relaxed)) };
    let orig_ret = orig(scene, input_ptr, hit_call_ptr, hit_flags_ptr, cache, filter_data_ptr, filter_call, batch_data);

    if IN_BRIDGE_QUERY.with(|c| c.get())
        || input_ptr.is_null()
        || hit_call_ptr.is_null()
        || hit_flags_ptr.is_null()
        || filter_data_ptr.is_null()
        || batch_data != 0
    {
        return orig_ret;
    }
    let st = shared_state();
    if st.stat_isms_registered.load(Ordering::Relaxed) == 0 {
        return orig_ret;
    }
    let filter_data = unsafe { *filter_data_ptr };
    if (filter_data.flags & PX_QUERY_FLAG_STATIC) == 0 {
        return orig_ret;
    }
    let any_hit = (filter_data.flags & PX_QUERY_FLAG_ANY_HIT) != 0;
    if any_hit && orig_ret != 0 {
        return orig_ret;
    }
    let input = unsafe { *input_ptr };
    if input.unit_dir.is_null() || input.geometry.is_null() || input.pose.is_null() || input.max_dist < 0.0 {
        return orig_ret;
    }
    let dir = unsafe { *input.unit_dir };
    let q_pose = unsafe { *input.pose };
    let clamped_max = input.max_dist.min(SWEEP_MAX_DIST);
    let hit_call = unsafe { &mut *hit_call_ptr };
    let no_block = (filter_data.flags & PX_QUERY_FLAG_NO_BLOCK) != 0;
    let mut cur_max_dist = if hit_call.has_block != 0 && !no_block {
        hit_call.block.distance.min(clamped_max)
    } else {
        clamped_max
    };
    let infl = input.inflation.max(0.0);
    let qb = unsafe { px_geom_world_bounds(input.geometry, &q_pose, 1.0) };
    let qmin = [qb.min[0] - infl, qb.min[1] - infl, qb.min[2] - infl];
    let qmax = [qb.max[0] + infl, qb.max[1] + infl, qb.max[2] + infl];

    let mut candidates: Vec<(Arc<IsmPhysxEntry>, f32)> = Vec::new();
    collect_scene_entries_for_sweep(scene, qmin, qmax, dir, cur_max_dist, &mut candidates);
    if candidates.is_empty() {
        return orig_ret;
    }

    st.stat_sweep_queries.fetch_add(1, Ordering::Relaxed);
    IN_BRIDGE_QUERY.with(|c| c.set(true));

    let base_hit_flags = unsafe { *hit_flags_ptr };
    let do_postfilter = (filter_data.flags & PX_QUERY_FLAG_POSTFILTER) != 0 && filter_call >= 0x10000;
    let extra_flags: u16 = if (base_hit_flags & PX_HIT_FLAG_MESH_ANY) != 0 || any_hit {
        PX_HIT_FLAG_MESH_ANY
    } else {
        PX_HIT_FLAG_DISTANCE
    };
    let initial_nb_touches = hit_call.nb_touches;
    let mut added_any = false;
    let mut updated_block = false;
    let mut flushed_touches = false;
    let mut stop_all = false;

    for (entry, comp_t) in candidates {
        if stop_all || comp_t > cur_max_dist {
            break;
        }
        let ism = entry.ism;
        let flags = unsafe { *((ism + OBJ_FLAGS) as *const u32) };
        if (flags & INVALID_OBJ_FLAGS) != 0 {
            continue;
        }
        let inst_data = unsafe { *((ism + ISM_PER_INSTANCE_DATA) as *const usize) };
        let inst_num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
        if inst_data < 0x10000 || inst_num <= 0 || inst_num > 5_000_000 {
            continue;
        }

        let mut shape_ht = [0u32; 16];
        let mut shape_hf = [0u16; 16];
        if !unsafe {
            eval_component_prefilter(
                &entry,
                &filter_data,
                filter_call,
                base_hit_flags,
                hit_call.max_nb_touches,
                &mut shape_ht,
                &mut shape_hf,
            )
        } {
            st.stat_prefilter_skips.fetch_add(1, Ordering::Relaxed);
            continue;
        }

        let comp_tf = unsafe { read_comp_transform(ism) };
        let (lqmin, lqmax) = inverse_transform_aabb(&comp_tf, qmin, qmax);
        let (_, l_dir) = inverse_transform_ray(&comp_tf, [0.0; 3], dir);
        let nb_shapes = entry.proto_shapes.len().min(16);

        let mut test_instance = |idx: i32, max_t: &mut f32| -> bool {
            if !entry.is_query_only(idx) || idx >= inst_num {
                return true;
            }
            if !unsafe { ism_is_visible(ism, idx) } || is_instance_silenced_override(ism, idx) {
                return true;
            }
            let inst_tf = unsafe { read_instance_local_tf(inst_data, idx) };
            let world_tf = compose_transform(&comp_tf, &inst_tf);
            let (imin, imax) = transform_aabb(&world_tf, entry.mesh_local_min, entry.mesh_local_max, 1.0);
            if swept_aabb_intersect(qmin, qmax, dir, *max_t, imin, imax).is_none() {
                return true;
            }
            let mut detached_opt: Option<DetachedHitBody> = None;
            for si in 0..nb_shapes {
                let ht_pre = shape_ht[si];
                if ht_pre == PX_HIT_NONE {
                    continue;
                }
                let ps = &entry.proto_shapes[si];
                let Some((scaled_geom, world_pose)) =
                    scale_proto_shape(ps, &world_tf, entry.neg_mesh_ptrs.get(si).copied().flatten())
                else {
                    continue;
                };
                let hf = shape_hf[si] | extra_flags;
                let mut h = PxSweepHit::default();
                let hit_ok = unsafe {
                    px_geom_sweep(
                        &dir,
                        *max_t,
                        input.geometry,
                        &q_pose,
                        scaled_geom.as_ptr(),
                        &world_pose,
                        &mut h,
                        &hf,
                        input.inflation,
                    )
                };
                if !hit_ok {
                    continue;
                }
                if detached_opt.is_none() {
                    detached_opt = unsafe { get_or_materialize_detached_body(&entry, idx) };
                }
                let Some(det) = detached_opt else { continue };
                let det_shape = if si < det.nb_shapes as usize { det.shapes[si] } else { det.shapes[0] };
                h.actor = det.actor;
                h.shape = det_shape;
                let mut ht = if do_postfilter {
                    unsafe { px_postfilter(filter_call, &filter_data.data, &h as *const _ as *const u8) }
                } else {
                    ht_pre
                };
                if ht == PX_HIT_NONE {
                    continue;
                }
                if ht == PX_HIT_BLOCK && no_block {
                    ht = PX_HIT_TOUCH;
                }
                if ht == PX_HIT_BLOCK {
                    if h.distance <= *max_t && (hit_call.has_block == 0 || h.distance < hit_call.block.distance) {
                        hit_call.block = h;
                        hit_call.has_block = 1;
                        *max_t = h.distance;
                        updated_block = true;
                        added_any = true;
                        st.stat_sweep_hits.fetch_add(1, Ordering::Relaxed);
                        if any_hit {
                            stop_all = true;
                            return false;
                        }
                    }
                } else if ht == PX_HIT_TOUCH {
                    if hit_call.max_nb_touches > 0 && !hit_call.touches.is_null() && h.distance <= *max_t {
                        if hit_call.nb_touches >= hit_call.max_nb_touches {
                            let flushed = unsafe {
                                call_process_touches(
                                    hit_call.vtable,
                                    hit_call_ptr as usize,
                                    hit_call.touches,
                                    hit_call.nb_touches,
                                )
                            };
                            if flushed {
                                hit_call.nb_touches = 0;
                                flushed_touches = true;
                            } else {
                                continue;
                            }
                        }
                        let slot_i = hit_call.nb_touches as usize;
                        unsafe { *hit_call.touches.add(slot_i) = h };
                        hit_call.nb_touches += 1;
                        added_any = true;
                        st.stat_sweep_hits.fetch_add(1, Ordering::Relaxed);
                        if any_hit {
                            stop_all = true;
                            return false;
                        }
                    } else if any_hit {
                        added_any = true;
                        stop_all = true;
                        return false;
                    }
                }
            }
            true
        };

        match &entry.accel {
            AccelMode::HismClusterTree => {
                if let Some((nodes, sorted)) = unsafe { read_hism_cluster_tree(ism, inst_num) } {
                    traverse_cluster_tree_sweep(
                        nodes,
                        lqmin,
                        lqmax,
                        l_dir,
                        entry.cluster_pad,
                        &mut cur_max_dist,
                        |f, l, mt| {
                            let s0 = f.max(0) as usize;
                            let s1 = (l.max(-1) as usize).min(sorted.len().saturating_sub(1));
                            if f <= l && s0 < sorted.len() {
                                for &idx in &sorted[s0..=s1] {
                                    if !test_instance(idx, mt) {
                                        return false;
                                    }
                                }
                            }
                            true
                        },
                    );
                } else {
                    for idx in 0..inst_num {
                        if !test_instance(idx, &mut cur_max_dist) {
                            break;
                        }
                    }
                }
            }
            AccelMode::CompactBvh(bvh) => {
                bvh.traverse_sweep(lqmin, lqmax, l_dir, &mut cur_max_dist, |idx, mt| test_instance(idx, mt));
            }
            AccelMode::SmallList(list) => {
                for &idx in list {
                    if !test_instance(idx, &mut cur_max_dist) {
                        break;
                    }
                }
            }
        }
    }

    if updated_block && hit_call.has_block != 0 && hit_call.nb_touches > 0 && !hit_call.touches.is_null() {
        let slice = unsafe { std::slice::from_raw_parts_mut(hit_call.touches, hit_call.max_nb_touches as usize) };
        prune_touches_beyond_block(slice, &mut hit_call.nb_touches, hit_call.block.distance, |h| h.distance);
    }
    let start_i = if flushed_touches { 0 } else { initial_nb_touches.min(hit_call.nb_touches) };
    if hit_call.nb_touches > start_i && !hit_call.touches.is_null() {
        let new_cnt = hit_call.nb_touches - start_i;
        let ptr = unsafe { hit_call.touches.add(start_i as usize) };
        let consumed = unsafe { call_process_touches(hit_call.vtable, hit_call_ptr as usize, ptr, new_cnt) };
        if consumed {
            hit_call.nb_touches = start_i;
        }
    }

    IN_BRIDGE_QUERY.with(|c| c.set(false));
    if orig_ret != 0 || added_any { 1 } else { 0 }
}

// ---------------------------------------------------------------------------
// Live Ground-Truth Query Parity Self-Check (`ism_physx_check`)
// ---------------------------------------------------------------------------

#[derive(Default, Debug, Clone)]
pub struct ParityCheckReport {
    pub samples: u64,
    pub raycast_checks: u64,
    pub raycast_hits: u64,
    pub raycast_mismatches: u64,
    pub overlap_checks: u64,
    pub overlap_hits: u64,
    pub overlap_mismatches: u64,
    pub sweep_checks: u64,
    pub sweep_hits: u64,
    pub sweep_mismatches: u64,
    pub e2e_scene_checks: u64,
    pub e2e_scene_mismatches: u64,
    pub grid_mismatches: u64,
    pub accel_mismatches: u64,
    pub total_mismatches: u64,
    pub first_error: String,
}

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

#[inline]
unsafe fn actor_matches_ism_idx(actor: usize, expected_ism: usize, expected_idx: i32) -> bool {
    if actor < 0x10000 {
        return false;
    }
    let ud = unsafe { *((actor + 0x10) as *const usize) };
    if ud < 0x10000 {
        return false;
    }
    let ud_type = unsafe { *(ud as *const i32) };
    if ud_type != 1 {
        return false;
    }
    let body = unsafe { *((ud + 8) as *const usize) };
    if body < 0x10000 {
        return false;
    }
    let body_idx = unsafe { *(body as *const i32) };
    if body_idx != expected_idx {
        return false;
    }
    // Check OwnerComponent (TWeakObjectPtr at +0x130) matches expected_ism via FWeakObjectPtr::Get.
    let get_weak: extern "C" fn(usize) -> usize =
        unsafe { std::mem::transmute(ark_server_abi::offsets::WEAK_PTR_GET) };
    let owner = get_weak(body + 0x130);
    owner == expected_ism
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

    let get_type: extern "C" fn(usize) -> i32 = unsafe { std::mem::transmute(PHYSX_SHAPE_GET_GEOM_TYPE) };
    let get_sphere: extern "C" fn(usize, *mut PxSphereGeom) -> bool =
        unsafe { std::mem::transmute(PHYSX_SHAPE_GET_SPHERE_GEOM) };
    let get_capsule: extern "C" fn(usize, *mut PxCapsuleGeom) -> bool =
        unsafe { std::mem::transmute(PHYSX_SHAPE_GET_CAPSULE_GEOM) };
    let get_box: extern "C" fn(usize, *mut PxBoxGeom) -> bool =
        unsafe { std::mem::transmute(PHYSX_SHAPE_GET_BOX_GEOM) };
    let get_convex: extern "C" fn(usize, *mut PxConvexMeshGeom) -> bool =
        unsafe { std::mem::transmute(PHYSX_SHAPE_GET_CONVEX_GEOM) };
    let get_trimesh: extern "C" fn(usize, *mut PxTriangleMeshGeom) -> bool =
        unsafe { std::mem::transmute(PHYSX_SHAPE_GET_TRIMESH_GEOM) };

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
        let flags = unsafe { *((ism + OBJ_FLAGS) as *const u32) };
        if (flags & INVALID_OBJ_FLAGS) != 0 || entry.num_instances <= 0 {
            continue;
        }
        let inst_data = unsafe { *((ism + ISM_PER_INSTANCE_DATA) as *const usize) };
        let inst_num = unsafe { *((ism + ISM_PER_INSTANCE_DATA + 8) as *const i32) };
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

        // Compute true world AABB of the ground-truth shapes.
        let actor_pose = PxTransform { q: quat_normalize(world_tf.rot), p: world_tf.trans };
        let mut gt_min = [f32::INFINITY; 3];
        let mut gt_max = [f32::NEG_INFINITY; 3];
        let mut gt_geoms: Vec<(ScaledPxGeom, PxTransform)> = Vec::with_capacity(gt_shapes.len());
        let mut gt_ok = gt_shapes.len() == entry.proto_shapes.len();
        for &s in &gt_shapes {
            let lp = unsafe { px_shape_get_local_pose(s) };
            let wp = px_transform_mul(&actor_pose, &lp);
            let mut g = ScaledPxGeom { raw: [0u8; 48] };
            let ok = match get_type(s) {
                0 => get_sphere(s, unsafe { &mut g.sphere }),
                2 => get_capsule(s, unsafe { &mut g.capsule }),
                3 => get_box(s, unsafe { &mut g.bx }),
                4 => get_convex(s, unsafe { &mut g.convex }),
                5 => get_trimesh(s, unsafe { &mut g.trimesh }),
                _ => false,
            };
            if !ok {
                gt_ok = false;
                break;
            }
            let b = unsafe { px_geom_world_bounds(g.as_ptr(), &wp, 1.0) };
            for a in 0..3 {
                if b.min[a] < gt_min[a] {
                    gt_min[a] = b.min[a];
                }
                if b.max[a] > gt_max[a] {
                    gt_max[a] = b.max[a];
                }
            }
            gt_geoms.push((g, wp));
        }
        if !gt_ok || !gt_min[0].is_finite() {
            unsafe { destroy_body_instance(gt_body) };
            continue;
        }
        rep.samples += 1;

        let center = [(gt_min[0] + gt_max[0]) * 0.5, (gt_min[1] + gt_max[1]) * 0.5, (gt_min[2] + gt_max[2]) * 0.5];
        let half = [
            ((gt_max[0] - gt_min[0]) * 0.5).max(5.0),
            ((gt_max[1] - gt_min[1]) * 0.5).max(5.0),
            ((gt_max[2] - gt_min[2]) * 0.5).max(5.0),
        ];

        // 1. Verify 2D grid + component AABB + HISM ClusterTree / BVH finds `(ism, idx)`.
        let mut grid_cands = Vec::new();
        collect_scene_entries_for_aabb(entry.px_scene, gt_min, gt_max, &mut grid_cands);
        if !grid_cands.iter().any(|e| e.ism == ism) {
            rep.grid_mismatches += 1;
            if rep.first_error.is_empty() {
                rep.first_error = format!("grid missed ism={ism:#x} idx={idx}");
            }
        }
        let (lmin, lmax) = inverse_transform_aabb(&comp_tf, gt_min, gt_max);
        let mut accel_found = false;
        match &entry.accel {
            AccelMode::HismClusterTree => {
                if let Some((nodes, sorted)) = unsafe { read_hism_cluster_tree(ism, inst_num) } {
                    traverse_cluster_tree_aabb(nodes, lmin, lmax, entry.cluster_pad, |f, l| {
                        let s0 = f.max(0) as usize;
                        let s1 = (l.max(-1) as usize).min(sorted.len().saturating_sub(1));
                        if f <= l && s0 < sorted.len() && sorted[s0..=s1].contains(&idx) {
                            accel_found = true;
                            return false;
                        }
                        true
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

        // Helper to generate pseudo-random unit direction.
        let r0 = ((next_u64() & 0xffff) as f32 / 65535.0) * 2.0 - 1.0;
        let r1 = ((next_u64() & 0xffff) as f32 / 65535.0) * 2.0 - 1.0;
        let r2 = ((next_u64() & 0xffff) as f32 / 65535.0) * 2.0 - 1.0;
        let len = (r0 * r0 + r1 * r1 + r2 * r2).sqrt().max(1e-4);
        let dir = [r0 / len, r1 / len, r2 / len];
        let jitter = [
            (((next_u64() & 0xffff) as f32 / 65535.0) - 0.5) * half[0] * 1.2,
            (((next_u64() & 0xffff) as f32 / 65535.0) - 0.5) * half[1] * 1.2,
            (((next_u64() & 0xffff) as f32 / 65535.0) - 0.5) * half[2] * 1.2,
        ];
        let aim = [center[0] + jitter[0], center[1] + jitter[1], center[2] + jitter[2]];
        let stand_off = (half[0] + half[1] + half[2]).max(50.0) + 200.0;
        let ray_orig = [aim[0] - dir[0] * stand_off, aim[1] - dir[1] * stand_off, aim[2] - dir[2] * stand_off];
        let ray_len = stand_off * 2.0;

        // 2. Raycast parity across all shapes of `(ism, idx)`.
        let hf_ray: u16 = 0x0007; // POSITION | NORMAL | DISTANCE
        let mut gt_ray_best = f32::MAX;
        let mut our_ray_best = f32::MAX;
        for si in 0..gt_geoms.len() {
            let mut h_gt = PxRaycastHit::default();
            if unsafe {
                px_geom_raycast(&ray_orig, &dir, gt_geoms[si].0.as_ptr(), &gt_geoms[si].1, ray_len, &hf_ray, 1, &mut h_gt)
            } > 0
                && h_gt.distance < gt_ray_best
            {
                gt_ray_best = h_gt.distance;
            }
            if let Some((our_g, our_p)) = scale_proto_shape(
                &entry.proto_shapes[si],
                &world_tf,
                entry.neg_mesh_ptrs.get(si).copied().flatten(),
            ) {
                let mut h_our = PxRaycastHit::default();
                if unsafe {
                    px_geom_raycast(&ray_orig, &dir, our_g.as_ptr(), &our_p, ray_len, &hf_ray, 1, &mut h_our)
                } > 0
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
                let gtypes: Vec<i32> = gt_shapes.iter().map(|&s| get_type(s)).collect();
                let gt_lps: Vec<[f32; 3]> = gt_shapes.iter().map(|&s| unsafe { px_shape_get_local_pose(s).p }).collect();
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
        let q_pose = PxTransform { q: [0.0, 0.0, 0.0, 1.0], p: aim };
        let q_rad = (half[0].min(half[1]).min(half[2]) * 0.8).clamp(10.0, 150.0);
        let q_geom = if (rep.samples & 1) == 0 {
            ScaledPxGeom { sphere: PxSphereGeom { geom_type: 0, radius: q_rad } }
        } else {
            ScaledPxGeom { bx: PxBoxGeom { geom_type: 3, half_extents: [q_rad, q_rad, q_rad] } }
        };
        let mut gt_ov = false;
        let mut our_ov = false;
        for si in 0..gt_geoms.len() {
            if unsafe { px_geom_overlap(q_geom.as_ptr(), &q_pose, gt_geoms[si].0.as_ptr(), &gt_geoms[si].1) } {
                gt_ov = true;
            }
            if let Some((our_g, our_p)) = scale_proto_shape(
                &entry.proto_shapes[si],
                &world_tf,
                entry.neg_mesh_ptrs.get(si).copied().flatten(),
            ) && unsafe { px_geom_overlap(q_geom.as_ptr(), &q_pose, our_g.as_ptr(), &our_p) }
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
        let sw_pose = PxTransform { q: [0.0, 0.0, 0.0, 1.0], p: ray_orig };
        let sw_geom = ScaledPxGeom { sphere: PxSphereGeom { geom_type: 0, radius: 25.0 } };
        let mut gt_sw_best = f32::MAX;
        let mut our_sw_best = f32::MAX;
        for si in 0..gt_geoms.len() {
            let mut h_gt = PxSweepHit::default();
            if unsafe {
                px_geom_sweep(
                    &dir,
                    ray_len,
                    sw_geom.as_ptr(),
                    &sw_pose,
                    gt_geoms[si].0.as_ptr(),
                    &gt_geoms[si].1,
                    &mut h_gt,
                    &hf_ray,
                    0.0,
                )
            } && h_gt.distance < gt_sw_best
            {
                gt_sw_best = h_gt.distance;
            }
            if let Some((our_g, our_p)) = scale_proto_shape(
                &entry.proto_shapes[si],
                &world_tf,
                entry.neg_mesh_ptrs.get(si).copied().flatten(),
            ) {
                let mut h_our = PxSweepHit::default();
                if unsafe {
                    px_geom_sweep(
                        &dir,
                        ray_len,
                        sw_geom.as_ptr(),
                        &sw_pose,
                        our_g.as_ptr(),
                        &our_p,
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
                let mut cb = PxRaycastCallback {
                    vtable: vtbl,
                    block: PxRaycastHit::default(),
                    has_block: 0,
                    _pad: [0; 7],
                    touches: touches.as_mut_ptr(),
                    max_nb_touches: 64,
                    nb_touches: 0,
                };
                let inp = MultiQueryInput {
                    ray_origin: &ray_orig,
                    unit_dir: &dir,
                    max_dist: ray_len,
                    _pad0: 0,
                    geometry: std::ptr::null(),
                    pose: std::ptr::null(),
                    inflation: 0.0,
                    _pad1: 0,
                };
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
                let mut cb = PxOverlapCallback {
                    vtable: vtbl,
                    block: PxOverlapHit::default(),
                    has_block: 0,
                    _pad: [0; 7],
                    touches: touches.as_mut_ptr(),
                    max_nb_touches: 64,
                    nb_touches: 0,
                };
                let inp = MultiQueryInput {
                    ray_origin: std::ptr::null(),
                    unit_dir: std::ptr::null(),
                    max_dist: 0.0,
                    _pad0: 0,
                    geometry: q_geom.as_ptr(),
                    pose: &q_pose,
                    inflation: 0.0,
                    _pad1: 0,
                };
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
                let mut cb = PxSweepCallback {
                    vtable: vtbl,
                    block: PxSweepHit::default(),
                    has_block: 0,
                    _pad: [0; 7],
                    touches: touches.as_mut_ptr(),
                    max_nb_touches: 64,
                    nb_touches: 0,
                };
                let inp = MultiQueryInput {
                    ray_origin: std::ptr::null(),
                    unit_dir: &dir,
                    max_dist: ray_len,
                    _pad0: 0,
                    geometry: sw_geom.as_ptr(),
                    pose: &sw_pose,
                    inflation: 0.0,
                    _pad1: 0,
                };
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
    let mut ok = 0u32;
    let specs: &[(&str, usize, &[u8], usize, &AtomicUsize)] = &[
        (
            "UInstancedStaticMeshComponent::CreateAllInstanceBodies lazy QueryOnly deferral",
            ISM_CREATE_ALL_INSTANCE_BODIES,
            ISM_CREATE_ALL_INSTANCE_BODIES_PROLOGUE,
            hook_ism_create_all_instance_bodies as *const () as usize,
            &ISM_CREATE_BODIES_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::ClearAllInstanceBodies lazy QueryOnly teardown",
            ISM_CLEAR_ALL_INSTANCE_BODIES,
            ISM_CLEAR_ALL_INSTANCE_BODIES_PROLOGUE,
            hook_ism_clear_all_instance_bodies as *const () as usize,
            &ISM_CLEAR_BODIES_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::AddInstance lazy QueryOnly refresh",
            ISM_ADD_INSTANCE,
            ISM_ADD_INSTANCE_PROLOGUE,
            hook_ism_add_instance as *const () as usize,
            &ISM_ADD_INSTANCE_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::UpdateInstanceTransform lazy QueryOnly sync",
            ISM_UPDATE_INSTANCE_TRANSFORM,
            ISM_UPDATE_INSTANCE_TRANSFORM_PROLOGUE,
            hook_ism_update_instance_transform as *const () as usize,
            &ISM_UPDATE_TRANSFORM_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::TickComponent empty InstanceBodies guard",
            ISM_TICK_COMPONENT,
            ISM_TICK_COMPONENT_PROLOGUE,
            hook_ism_tick_component as *const () as usize,
            &ISM_TICK_COMPONENT_ORIG,
        ),
        (
            "UHierarchicalInstancedStaticMeshComponent::ShowInstance lazy QueryOnly sync",
            HISM_SHOW_INSTANCE,
            HISM_SHOW_INSTANCE_PROLOGUE,
            hook_hism_show_instance as *const () as usize,
            &HISM_SHOW_ORIG,
        ),
        (
            "UHierarchicalInstancedStaticMeshComponent::HideInstance lazy QueryOnly sync",
            HISM_HIDE_INSTANCE,
            HISM_HIDE_INSTANCE_PROLOGUE,
            hook_hism_hide_instance as *const () as usize,
            &HISM_HIDE_ORIG,
        ),
        (
            "UHierarchicalInstancedStaticMeshComponent::RemoveInstance lazy QueryOnly sync",
            HISM_REMOVE_INSTANCE,
            HISM_REMOVE_INSTANCE_PROLOGUE,
            hook_hism_remove_instance as *const () as usize,
            &HISM_REMOVE_ORIG,
        ),
        (
            "physx::NpScene::addActor suppress for detached prototype/hit bodies",
            PHYSX_NPSCENE_ADD_ACTOR,
            PHYSX_NPSCENE_ADD_ACTOR_PROLOGUE,
            hook_npscene_add_actor as *const () as usize,
            &NPSCENE_ADD_ACTOR_ORIG,
        ),
        (
            "physx::NpSceneQueries::multiQuery<PxRaycastHit> QueryOnly ISM bridge",
            PHYSX_MULTIQUERY_RAYCAST,
            PHYSX_MULTIQUERY_RAYCAST_PROLOGUE,
            hook_multi_query_raycast as *const () as usize,
            &MULTIQUERY_RAYCAST_ORIG,
        ),
        (
            "physx::NpSceneQueries::multiQuery<PxOverlapHit> QueryOnly ISM bridge",
            PHYSX_MULTIQUERY_OVERLAP,
            PHYSX_MULTIQUERY_OVERLAP_PROLOGUE,
            hook_multi_query_overlap as *const () as usize,
            &MULTIQUERY_OVERLAP_ORIG,
        ),
        (
            "physx::NpSceneQueries::multiQuery<PxSweepHit> QueryOnly ISM bridge",
            PHYSX_MULTIQUERY_SWEEP,
            PHYSX_MULTIQUERY_SWEEP_PROLOGUE,
            hook_multi_query_sweep as *const () as usize,
            &MULTIQUERY_SWEEP_ORIG,
        ),
    ];
    for &(name, addr, prologue, replacement, orig) in specs {
        match unsafe { attach_hook(addr, &Prologue(prologue), replacement, orig) } {
            Ok(()) => ok += 1,
            Err(e) => eprintln!("arkfix: ism_physx skipped \"{name}\": {e}"),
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
        let tf_pos = Transform3 { rot: [0.0, 0.0, 0.0, 1.0], trans: [100.0, 200.0, 300.0], scale: [2.0, 3.0, 4.0] };
        let bx = ProtoShape {
            geom: ProtoGeom::Box { half_extents: [10.0, 20.0, 30.0] },
            local_pose: PxTransform { q: [0.0, 0.0, 0.0, 1.0], p: [1.0, 2.0, 3.0] },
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
            geom: ProtoGeom::Capsule { radius: 10.0, half_height: 20.0, is_player_ragdoll: false },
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
        let tf_neg = Transform3 { rot: [0.0, 0.0, 0.0, 1.0], trans: [0.0; 3], scale: [1.0, -2.0, 3.0] };
        let tri = ProtoShape {
            geom: ProtoGeom::TriMesh { mesh: 0x20000, mesh_flags: 2 },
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
        let q90z = [0.0, 0.0, std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2];
        let cvx = ProtoShape {
            geom: ProtoGeom::Convex { mesh: 0x40000, mesh_flags: 0, base_scale: [1.5, 2.0, 0.5] },
            local_pose: PxTransform { q: q90z, p: [10.0, -4.0, 2.0] },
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
        let hit = ray_aabb_intersect([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], 100.0, [20.0, -5.0, -5.0], [40.0, 5.0, 5.0]);
        assert_eq!(hit, Some(20.0));
        let miss = ray_aabb_intersect([0.0, 10.0, 0.0], [1.0, 0.0, 0.0], 100.0, [20.0, -5.0, -5.0], [40.0, 5.0, 5.0]);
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
        traverse_cluster_tree_ray(&nodes, [-50.0, 50.0, 50.0], [1.0, 0.0, 0.0], 0.0, &mut max_t, |f, l, mt| {
            order.push((f, l));
            // Simulate a blocking hit at distance 150 inside first leaf -> prunes second leaf (at x=600)!
            *mt = 150.0;
            true
        });
        assert_eq!(order, vec![(0, 4)]);
    }

    #[test]
    fn filter_data_and_touch_pruning_match_physx() {
        let zero = PxFilterData { word0: 0, word1: 0, word2: 0, word3: 0 };
        let shape = PxFilterData { word0: 123, word1: 0x04, word2: 0x08, word3: 0x01 };
        assert!(px_filter_data_match(zero, shape));
        assert!(px_filter_data_match(PxFilterData { word0: 0, word1: 0x04, word2: 0, word3: 0 }, shape));
        assert!(!px_filter_data_match(PxFilterData { word0: 0, word1: 0x10, word2: 0, word3: 0 }, shape));

        let mut touches = [
            PxRaycastHit { distance: 100.0, ..Default::default() },
            PxRaycastHit { distance: 500.0, ..Default::default() },
            PxRaycastHit { distance: 200.0, ..Default::default() },
            PxRaycastHit { distance: 900.0, ..Default::default() },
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

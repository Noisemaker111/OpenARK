//! Engine-level static structure chunk merging (`FLocalVertexFactory`).
//!
//! In heavy ARK bases (3,000–15,000+ structures), every wall/floor/ceiling/foundation is a
//! separate `APrimalStructure` + `UStaticMeshComponent` + `FPrimitiveSceneInfo`. Even with
//! GPU instancing, the render thread still runs per-primitive frustum culling, distance
//! culling, hardware occlusion queries (`RHIGetRenderQueryResult`), and 4× CSM shadow
//! gathering (`GatherShadowPrimitives` / `AddSubjectPrimitive`) on thousands of individual
//! proxies every frame. Worse, 5/5 cooked ARK building materials only compile shaders for
//! `FLocalVertexFactory` (0/5 have `FInstancedStaticMeshVertexFactory`), so UE4's built-in
//! `UHierarchicalInstancedStaticMeshComponent` falls back to `WorldGridMaterial`.
//!
//! Architecture:
//! 1. Detour `FStaticMeshLODResources::InitResources` (on Game Thread, before `BeginInitResource`
//!    discards CPU vertex/index buffers on the Render Thread) to snapshot LOD0 CPU geometry
//!    (positions, packed tangents, UVs, optional colors, indices, sections) for small static
//!    meshes (capped at 64 MiB total).
//! 2. Detour `UStaticMeshComponent::CreateSceneProxy`, `UPrimitiveComponent::DestroyRenderState_Concurrent`,
//!    `UPrimitiveComponent::SendRenderTransform_Concurrent`, and `UWorld::CleanupWorld`.
//! 3. Eligible stationary, unpainted, uncolored, unattached `APrimalStructure::MyStaticMesh`
//!    components (excluding doors, turrets, elevators, placers, holograms, raft/saddle builds)
//!    are grouped into 32 m × 32 m × 32 m chunks keyed by `(world, cx, cy, cz, cast_shadow, full_uvs)`.
//! 4. Once a chunk accumulates `>= MIN_CHUNK_MEMBERS` (4) pieces and settles for 2 ticks, on
//!    the Game Thread (`UWorld::Tick`) we merge their transformed LOD0 vertices in chunk-local
//!    coordinates, group triangles by `(UMaterialInterface*, bCastShadow)` into contiguous
//!    `FStaticMeshSection`s, build a real engine `UStaticMesh` (`FLocalVertexFactory`) +
//!    transient no-collision `UStaticMeshComponent`, register it with the world, and hide the
//!    individual constituent `UStaticMeshComponent` proxies (`CreateSceneProxy` -> `NULL`).
//! 5. Original `APrimalStructure` actors keep 100% of their PhysX collision, snapping, damage,
//!    interaction, and replication. Any demolition, movement, painting, coloring, or material
//!    change immediately unmerges or dirties only that single 32 m chunk.
//!
//! Result: collapses 3,000–15,000 `FPrimitiveSceneInfo`s -> ~15–50 chunk proxies (100–250× fewer
//! draws, occlusion queries, and shadow primitives) on BOTH D3D11 and Vulkan with 100% of
//! cooked materials intact.
//!
//! Disable with `-noarkchunkmerge` or `-noarkcpufix`.
use core::ffi::c_void;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::cpufix::{SYM_GFRAME_COUNTER, install_detour};

// ---------------------------------------------------------------------------
// PDB-verified symbols (ShooterGame.exe / ShooterGame.pdb)
// ---------------------------------------------------------------------------
pub const SYM_LOD_INIT_RESOURCES: &str = "?InitResources@FStaticMeshLODResources@@QEAAXPEAVUStaticMesh@@@Z";
pub const SYM_CREATE_SCENE_PROXY: &str = "?CreateSceneProxy@UStaticMeshComponent@@UEAAPEAVFPrimitiveSceneProxy@@XZ";
pub const SYM_DESTROY_RENDER_STATE: &str = "?DestroyRenderState_Concurrent@UPrimitiveComponent@@MEAAXXZ";
pub const SYM_SEND_RENDER_TRANSFORM: &str = "?SendRenderTransform_Concurrent@UPrimitiveComponent@@MEAAXXZ";
pub const SYM_CLEANUP_WORLD: &str = "?CleanupWorld@UWorld@@QEAAX_N0PEAV1@@Z";
pub const SYM_WORLD_TICK: &str = "?Tick@UWorld@@QEAAXW4ELevelTick@@M@Z";

pub const SYM_FMEMORY_MALLOC: &str = "?Malloc@FMemory@@SAPEAX_KI@Z";
pub const SYM_FMEMORY_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
pub const SYM_STATIC_CONSTRUCT_OBJECT: &str = "?StaticConstructObject@@YAPEAVUObject@@PEAVUClass@@PEAV1@VFName@@W4EObjectFlags@@1_NPEAUFObjectInstancingGraph@@@Z";
pub const SYM_GET_TRANSIENT_PACKAGE: &str = "?GetTransientPackage@@YAPEAVUPackage@@XZ";
pub const SYM_IS_A: &str = "?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z";
pub const SYM_GET_OWNER: &str = "?GetOwner@UActorComponent@@QEBAPEAVAActor@@XZ";
pub const SYM_SHOULD_RENDER: &str = "?ShouldRender@USceneComponent@@QEBA_NXZ";
pub const SYM_GET_MATERIAL: &str = "?GetMaterial@UStaticMeshComponent@@UEBAPEAVUMaterialInterface@@H@Z";
pub const SYM_SET_STATIC_MESH: &str = "?SetStaticMesh@UStaticMeshComponent@@UEAA_NPEAVUStaticMesh@@@Z";
pub const SYM_SET_COLLISION_ENABLED: &str = "?SetCollisionEnabled@UPrimitiveComponent@@UEAAXW4Type@ECollisionEnabled@@@Z";
pub const SYM_SET_CAST_SHADOW: &str = "?SetCastShadow@UPrimitiveComponent@@QEAAX_N@Z";
pub const SYM_SET_MOBILITY: &str = "?SetMobility@USceneComponent@@UEAAXW4Type@EComponentMobility@@@Z";
pub const SYM_REGISTER_COMP: &str = "?RegisterComponentWithWorld@UActorComponent@@QEAAXPEAVUWorld@@@Z";
pub const SYM_UNREGISTER_COMP: &str = "?UnregisterComponent@UActorComponent@@QEAAXXZ";
pub const SYM_MARK_RENDER_STATE_DIRTY: &str = "?MarkRenderStateDirty@UActorComponent@@QEAAXXZ";

pub const SYM_STATIC_MESH_CLASS: &str = "?StaticClass@UStaticMesh@@SAPEAVUClass@@XZ";
pub const SYM_STATIC_MESH_COMP_CLASS: &str = "?StaticClass@UStaticMeshComponent@@SAPEAVUClass@@XZ";
pub const SYM_PRIMAL_STRUCT_CLASS: &str = "?StaticClass@APrimalStructure@@SAPEAVUClass@@XZ";
pub const SYM_STRUCT_DOOR_CLASS: &str = "?StaticClass@APrimalStructureDoor@@SAPEAVUClass@@XZ";
pub const SYM_STRUCT_SKEL_DOOR_CLASS: &str = "?StaticClass@APrimalStructureSkeletalDoor@@SAPEAVUClass@@XZ";
pub const SYM_STRUCT_TURRET_CLASS: &str = "?StaticClass@APrimalStructureTurret@@SAPEAVUClass@@XZ";
pub const SYM_STRUCT_ELEV_PLAT_CLASS: &str = "?StaticClass@APrimalStructureElevatorPlatform@@SAPEAVUClass@@XZ";
pub const SYM_STRUCT_ELEV_TRACK_CLASS: &str = "?StaticClass@APrimalStructureElevatorTrack@@SAPEAVUClass@@XZ";
pub const SYM_STRUCT_PLACER_CLASS: &str = "?StaticClass@APrimalStructurePlacer@@SAPEAVUClass@@XZ";

pub const SYM_SM_RENDER_DATA_CTOR: &str = "??0FStaticMeshRenderData@@QEAA@XZ";
pub const SYM_SM_LOD_CTOR: &str = "??0FStaticMeshLODResources@@QEAA@XZ";
pub const SYM_POS_VB_ALLOC_DATA: &str = "?AllocateData@FPositionVertexBuffer@@AEAAX_N@Z";
pub const SYM_SM_VB_ALLOC_DATA: &str = "?AllocateData@FStaticMeshVertexBuffer@@AEAAX_N@Z";
pub const SYM_COLOR_VB_INIT_ARRAY: &str = "?InitFromColorArray@FColorVertexBuffer@@QEAAXPEBVFColor@@II@Z";
pub const SYM_INDEX_SET_INDICES: &str = "?SetIndices@FRawStaticIndexBuffer@@QEAAXAEBV?$TArray@IV?$TSizedDefaultAllocator@$0CA@@@@@W4Type@EIndexBufferStride@@@Z";
pub const SYM_STATIC_MESH_INIT_RES: &str = "?InitResources@UStaticMesh@@UEAAXXZ";
pub const SYM_STATIC_MESH_REL_RES: &str = "?ReleaseResources@UStaticMesh@@UEAAXXZ";

// Exact RIP-independent Win64 prologues verified from ShooterGame.exe via `pdbscan disasm`.
pub const PROLOGUE_LOD_INIT_RESOURCES: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x74, 0x24, 0x10, 0x57, 0x48, 0x83, 0xec, 0x30,
];
pub const PROLOGUE_CREATE_SCENE_PROXY: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0x81, 0x98, 0x06, 0x00, 0x00, 0x48, 0x8b, 0xd9,
];
pub const PROLOGUE_DESTROY_RENDER_STATE: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0xd9, 0x48, 0x8b, 0x89, 0xd0, 0x00, 0x00, 0x00,
];
pub const PROLOGUE_SEND_RENDER_TRANSFORM: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0x01, 0x48, 0x8b, 0xd9, 0xff, 0x90, 0x98, 0x04, 0x00, 0x00,
];
pub const PROLOGUE_CLEANUP_WORLD: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x6c, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18,
];
pub const PROLOGUE_WORLD_TICK: &[u8] = &[
    0x48, 0x8b, 0xc4, 0x48, 0x89, 0x58, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57,
];

// Tunables
const CHUNK_SIZE_UU: f32 = 3200.0; // 32 m × 32 m × 32 m
const MIN_CHUNK_MEMBERS: usize = 4;
const MAX_CHUNK_VERTS: usize = 120_000;
const MAX_CACHED_MESH_VERTS: usize = 8192;
const MAX_MESH_CACHE_BYTES: usize = 64 * 1024 * 1024; // 64 MiB cap
const DIRTY_SETTLE_FRAMES: u64 = 2;
const MAX_REBUILDS_PER_FRAME: usize = 8;

// UObject::ObjectFlags bits (verified via `pdbscan enum EObjectFlags`)
const RF_TRANSIENT: u32 = 0x0000_0040;
const RF_ROOT_SET: u32 = 0x0000_0080;
const RF_PENDING_KILL: u32 = 0x0000_4000;

// Verified PDB field offsets
const OFF_UOBJ_FLAGS: usize = 0x08;
const OFF_ACTOR_ROOT_COMP: usize = 0x250;
const OFF_COMP_WORLD_PRIVATE: usize = 0xD0;
const OFF_SCENE_COMP_TO_WORLD: usize = 0xE0;
const OFF_SCENE_ATTACH_PARENT: usize = 0x138;
const OFF_SCENE_REL_LOC: usize = 0x158;
const OFF_PRIM_RENDER_CUSTOM_DEPTH: usize = 0x1F4;
const OFF_PRIM_CAST_SHADOW_WORD: usize = 0x1FC; // bit 12 = 0x1000
const OFF_PRIM_COLLISION_ENABLED: usize = 0x3E0;
const OFF_SMC_STATIC_MESH: usize = 0x698;
const OFF_STRUCT_MY_STATIC_MESH: usize = 0x6B0;
const OFF_STRUCT_COLOR_FLAGS: usize = 0x6CA; // bit 5 = 0x20 = bUsingStructureColors
const OFF_STRUCT_PAINTING_COMP: usize = 0x9A8;
const OFF_SM_RENDER_DATA: usize = 0x40;
const OFF_SM_MATERIALS: usize = 0x50;
const OFF_RD_LOD_RESOURCES: usize = 0x10;
const OFF_RD_SCREEN_SIZE: usize = 0x20;
const OFF_RD_BOUNDS: usize = 0x6C;
const OFF_LOD_SM_VB: usize = 0x08;
const OFF_LOD_POS_VB: usize = 0x68;
const OFF_LOD_COLOR_VB: usize = 0xB8;
const OFF_LOD_INDEX_BUF: usize = 0x108;
const OFF_LOD_SECTIONS: usize = 0x678;
const SIZEOF_SM_RENDER_DATA: usize = 144;
const SIZEOF_SM_LOD_RESOURCES: usize = 1688;

// ---------------------------------------------------------------------------
// Engine function pointers & cached UClass pointers
// ---------------------------------------------------------------------------
struct EngineFns {
    gframe_counter: usize,
    malloc: unsafe extern "system" fn(usize, u32) -> *mut c_void,
    free: unsafe extern "system" fn(*mut c_void),
    static_construct_object: unsafe extern "system" fn(
        *mut c_void, *mut c_void, u64, u32, *mut c_void, u8, *mut c_void,
    ) -> *mut c_void,
    get_transient_package: unsafe extern "system" fn() -> *mut c_void,
    is_a: unsafe extern "system" fn(*const c_void, *const c_void) -> u8,
    get_owner: unsafe extern "system" fn(*const c_void) -> *mut c_void,
    should_render: unsafe extern "system" fn(*const c_void) -> u8,
    get_material: unsafe extern "system" fn(*const c_void, i32) -> *mut c_void,
    set_static_mesh: unsafe extern "system" fn(*mut c_void, *mut c_void) -> u8,
    set_collision_enabled: unsafe extern "system" fn(*mut c_void, u8),
    set_cast_shadow: unsafe extern "system" fn(*mut c_void, u8),
    set_mobility: unsafe extern "system" fn(*mut c_void, u8),
    register_comp: unsafe extern "system" fn(*mut c_void, *mut c_void),
    unregister_comp: unsafe extern "system" fn(*mut c_void),
    mark_render_state_dirty: unsafe extern "system" fn(*mut c_void),
    sm_class_fn: unsafe extern "system" fn() -> *mut c_void,
    smc_class_fn: unsafe extern "system" fn() -> *mut c_void,
    struct_class_fn: unsafe extern "system" fn() -> *mut c_void,
    door_class_fn: Option<unsafe extern "system" fn() -> *mut c_void>,
    skel_door_class_fn: Option<unsafe extern "system" fn() -> *mut c_void>,
    turret_class_fn: Option<unsafe extern "system" fn() -> *mut c_void>,
    elev_plat_class_fn: Option<unsafe extern "system" fn() -> *mut c_void>,
    elev_track_class_fn: Option<unsafe extern "system" fn() -> *mut c_void>,
    placer_class_fn: Option<unsafe extern "system" fn() -> *mut c_void>,
    rd_ctor: unsafe extern "system" fn(*mut c_void) -> *mut c_void,
    lod_ctor: unsafe extern "system" fn(*mut c_void) -> *mut c_void,
    pos_vb_alloc: unsafe extern "system" fn(*mut c_void, u8),
    sm_vb_alloc: unsafe extern "system" fn(*mut c_void, u8),
    color_vb_init: unsafe extern "system" fn(*mut c_void, *const u8, u32, u32),
    idx_set_indices: unsafe extern "system" fn(*mut c_void, *const TArrayU32, i32),
    sm_init_res: unsafe extern "system" fn(*mut c_void),
    sm_rel_res: unsafe extern "system" fn(*mut c_void),
}

struct CachedClasses {
    sm: *mut c_void,
    smc: *mut c_void,
    primal_struct: *mut c_void,
    excluded: [*mut c_void; 6],
    excluded_len: usize,
}
unsafe impl Send for CachedClasses {}
unsafe impl Sync for CachedClasses {}

static FNS: std::sync::OnceLock<EngineFns> = std::sync::OnceLock::new();
static CLASSES: std::sync::OnceLock<CachedClasses> = std::sync::OnceLock::new();
static INSTALLED: AtomicBool = AtomicBool::new(false);
static TRACKED_COUNT: AtomicUsize = AtomicUsize::new(0);

static ORIG_LOD_INIT: AtomicUsize = AtomicUsize::new(0);
static ORIG_CREATE_PROXY: AtomicUsize = AtomicUsize::new(0);
static ORIG_DESTROY_RS: AtomicUsize = AtomicUsize::new(0);
static ORIG_SEND_XFORM: AtomicUsize = AtomicUsize::new(0);
static ORIG_CLEANUP_WORLD: AtomicUsize = AtomicUsize::new(0);
static ORIG_WORLD_TICK: AtomicUsize = AtomicUsize::new(0);

// Counters for benchmark reporting
static STAT_MERGED_COMPS: AtomicU64 = AtomicU64::new(0);
static STAT_ACTIVE_CHUNKS: AtomicU64 = AtomicU64::new(0);
static STAT_CHUNKS_BUILT: AtomicU64 = AtomicU64::new(0);
static STAT_PROXIES_SUPPRESSED: AtomicU64 = AtomicU64::new(0);
static STAT_MESHES_CACHED: AtomicU64 = AtomicU64::new(0);
static STAT_STRUCT_PROXIES_SEEN: AtomicU64 = AtomicU64::new(0);
static STAT_REJ_ATTACH: AtomicU64 = AtomicU64::new(0);
static STAT_REJ_COLL: AtomicU64 = AtomicU64::new(0);
static STAT_REJ_MY_SM: AtomicU64 = AtomicU64::new(0);
static STAT_REJ_PAINT_COLOR: AtomicU64 = AtomicU64::new(0);
static STAT_REJ_SUBCLASS: AtomicU64 = AtomicU64::new(0);
static STAT_REJ_UNCACHED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static BUILDING_MERGED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn gframe_counter() -> u64 {
    let Some(fns) = FNS.get() else { return 0 };
    if fns.gframe_counter == 0 {
        0
    } else {
        unsafe { *(fns.gframe_counter as *const u64) }
    }
}

fn classes(fns: &EngineFns) -> &'static CachedClasses {
    CLASSES.get_or_init(|| unsafe {
        let mut excluded = [core::ptr::null_mut(); 6];
        let mut n = 0usize;
        for opt in [
            fns.door_class_fn,
            fns.skel_door_class_fn,
            fns.turret_class_fn,
            fns.elev_plat_class_fn,
            fns.elev_track_class_fn,
            fns.placer_class_fn,
        ] {
            if let Some(f) = opt {
                let c = f();
                if !c.is_null() {
                    excluded[n] = c;
                    n += 1;
                }
            }
        }
        CachedClasses {
            sm: (fns.sm_class_fn)(),
            smc: (fns.smc_class_fn)(),
            primal_struct: (fns.struct_class_fn)(),
            excluded,
            excluded_len: n,
        }
    })
}

// ---------------------------------------------------------------------------
// Engine ABI structs
// ---------------------------------------------------------------------------
#[repr(C)]
struct TArrayU32 {
    data: *mut u32,
    num: i32,
    max: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct FStaticMeshSection {
    material_index: i32,
    first_index: u32,
    num_triangles: u32,
    min_vertex_index: u32,
    max_vertex_index: u32,
    enable_collision: u8,
    cast_shadow: u8,
    _pad: [u8; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct FBoxSphereBounds {
    origin: [f32; 3],
    box_extent: [f32; 3],
    sphere_radius: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Transform {
    rot: [f32; 4],   // x, y, z, w
    trans: [f32; 3], // x, y, z
    scale: [f32; 3], // x, y, z
}

// ---------------------------------------------------------------------------
// Cached LOD0 CPU geometry & pure-Rust geometry merger
// ---------------------------------------------------------------------------
#[derive(Clone, Debug)]
struct CachedSection {
    material_index: i32,
    first_index: u32,
    num_triangles: u32,
    cast_shadow: bool,
}

#[derive(Clone, Debug)]
struct CachedLod0 {
    positions: Vec<[f32; 3]>,
    tangents_x: Vec<[u8; 4]>,
    tangents_z: Vec<[u8; 4]>,
    num_uvs: u32,
    full_precision_uvs: bool,
    uv_bytes_per_vert: usize,
    uvs: Vec<u8>,
    colors: Option<Vec<[u8; 4]>>,
    indices: Vec<u32>,
    sections: Vec<CachedSection>,
    approx_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ChunkKey {
    world: usize,
    cx: i32,
    cy: i32,
    cz: i32,
    cast_shadow: bool,
    full_uvs: bool,
}

#[derive(Clone, Debug)]
struct MemberEntry {
    comp: usize,
    static_mesh: usize,
    transform: Transform,
    materials: Vec<usize>, // UMaterialInterface* per section
    chunk_key: ChunkKey,
    hidden_in_chunk: bool,
}

struct ChunkState {
    members: Vec<usize>, // UStaticMeshComponent* pointers
    dirty: bool,
    dirty_frame: u64,
    chunk_comp: usize, // transient UStaticMeshComponent*
    chunk_mesh: usize, // transient UStaticMesh*
    active: bool,
}

struct MergeState {
    mesh_cache: HashMap<usize, CachedLod0>,
    mesh_cache_bytes: usize,
    members: HashMap<usize, MemberEntry>,
    excluded_comps: HashSet<usize>,
    chunks: HashMap<ChunkKey, ChunkState>,
    our_chunk_comps: HashSet<usize>,
}

impl MergeState {
    fn new() -> Self {
        Self {
            mesh_cache: HashMap::with_capacity(512),
            mesh_cache_bytes: 0,
            members: HashMap::with_capacity(4096),
            excluded_comps: HashSet::with_capacity(256),
            chunks: HashMap::with_capacity(256),
            our_chunk_comps: HashSet::with_capacity(256),
        }
    }
}

static STATE: std::sync::OnceLock<Mutex<MergeState>> = std::sync::OnceLock::new();

fn state() -> &'static Mutex<MergeState> {
    STATE.get_or_init(|| Mutex::new(MergeState::new()))
}

// ---------------------------------------------------------------------------
// Math helpers (verified against ShooterGame.exe `FPackedNormal(FVector)` @ 02bdd730)
// ---------------------------------------------------------------------------
#[inline]
fn unpack_normal(p: [u8; 4]) -> [f32; 3] {
    const INV: f32 = 1.0 / 127.5;
    [
        p[0] as f32 * INV - 1.0,
        p[1] as f32 * INV - 1.0,
        p[2] as f32 * INV - 1.0,
    ]
}

#[inline]
fn pack_normal(v: [f32; 3], w: u8) -> [u8; 4] {
    let enc = |c: f32| -> u8 {
        let i = ((c + 1.0) * 127.5) as i32;
        i.clamp(0, 255) as u8
    };
    [enc(v[0]), enc(v[1]), enc(v[2]), w]
}

#[inline]
fn rotate_vec_by_quat(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let (qx, qy, qz, qw) = (q[0], q[1], q[2], q[3]);
    let tx = 2.0 * (qy * v[2] - qz * v[1]);
    let ty = 2.0 * (qz * v[0] - qx * v[2]);
    let tz = 2.0 * (qx * v[1] - qy * v[0]);
    [
        v[0] + qw * tx + (qy * tz - qz * ty),
        v[1] + qw * ty + (qz * tx - qx * tz),
        v[2] + qw * tz + (qx * ty - qy * tx),
    ]
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len_sq = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if len_sq > 1e-12 {
        let inv = len_sq.sqrt().recip();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        [0.0, 0.0, 1.0]
    }
}

#[inline]
fn transform_point_rel(xf: &Transform, p: [f32; 3], chunk_origin: [f32; 3]) -> [f32; 3] {
    let scaled = [p[0] * xf.scale[0], p[1] * xf.scale[1], p[2] * xf.scale[2]];
    let rot = rotate_vec_by_quat(xf.rot, scaled);
    [
        rot[0] + (xf.trans[0] - chunk_origin[0]),
        rot[1] + (xf.trans[1] - chunk_origin[1]),
        rot[2] + (xf.trans[2] - chunk_origin[2]),
    ]
}

#[inline]
fn transform_tangent_x(xf: &Transform, p: [u8; 4]) -> [u8; 4] {
    let v = unpack_normal(p);
    let scaled = [v[0] * xf.scale[0], v[1] * xf.scale[1], v[2] * xf.scale[2]];
    let rot = normalize3(rotate_vec_by_quat(xf.rot, scaled));
    pack_normal(rot, p[3])
}

#[inline]
fn transform_tangent_z(xf: &Transform, p: [u8; 4], flipped: bool) -> [u8; 4] {
    let v = unpack_normal(p);
    let inv_s = |s: f32| if s.abs() > 1e-6 { 1.0 / s } else { 1.0 };
    let scaled = [v[0] * inv_s(xf.scale[0]), v[1] * inv_s(xf.scale[1]), v[2] * inv_s(xf.scale[2])];
    let rot = normalize3(rotate_vec_by_quat(xf.rot, scaled));
    let w = if flipped { 255u8.wrapping_sub(p[3]) } else { p[3] };
    pack_normal(rot, w)
}

#[inline]
fn chunk_coords(trans: [f32; 3]) -> (i32, i32, i32) {
    (
        (trans[0] / CHUNK_SIZE_UU).floor() as i32,
        (trans[1] / CHUNK_SIZE_UU).floor() as i32,
        (trans[2] / CHUNK_SIZE_UU).floor() as i32,
    )
}

#[inline]
fn chunk_origin(cx: i32, cy: i32, cz: i32) -> [f32; 3] {
    [cx as f32 * CHUNK_SIZE_UU, cy as f32 * CHUNK_SIZE_UU, cz as f32 * CHUNK_SIZE_UU]
}

struct MergedChunkData {
    positions: Vec<[f32; 3]>,
    tangents_x: Vec<[u8; 4]>,
    tangents_z: Vec<[u8; 4]>,
    num_uvs: u32,
    full_precision_uvs: bool,
    uvs: Vec<u8>,
    colors: Option<Vec<[u8; 4]>>,
    indices: Vec<u32>,
    sections: Vec<FStaticMeshSection>,
    materials: Vec<usize>,
    bounds: FBoxSphereBounds,
    included_comps: Vec<usize>,
}

/// Pure-Rust geometry merge: combines all member meshes into one chunk-local mesh with
/// triangles grouped by `(UMaterialInterface*, bCastShadow)` so each material is 1 draw.
fn merge_chunk_geometry(
    origin: [f32; 3],
    full_uvs: bool,
    items: &[(&MemberEntry, &CachedLod0)],
) -> Option<MergedChunkData> {
    if items.is_empty() {
        return None;
    }
    let mut max_uvs = 1u32;
    let mut any_colors = false;
    let mut total_verts = 0usize;
    let mut kept_count = 0usize;

    for &(_, lod) in items {
        if total_verts + lod.positions.len() > MAX_CHUNK_VERTS {
            break;
        }
        total_verts += lod.positions.len();
        max_uvs = max_uvs.max(lod.num_uvs.clamp(1, 4));
        any_colors |= lod.colors.is_some();
        kept_count += 1;
    }
    if total_verts == 0 || kept_count == 0 {
        return None;
    }

    let uv_elem_bytes = if full_uvs { 8usize } else { 4usize };
    let dst_uv_stride = uv_elem_bytes * max_uvs as usize;

    let mut positions = Vec::with_capacity(total_verts);
    let mut tangents_x = Vec::with_capacity(total_verts);
    let mut tangents_z = Vec::with_capacity(total_verts);
    let mut uvs = vec![0u8; total_verts * dst_uv_stride];
    let mut colors = if any_colors { Some(Vec::with_capacity(total_verts)) } else { None };

    // Group triangles by (material_ptr, cast_shadow) so each unique material becomes 1 section.
    let mut buckets: HashMap<(usize, bool), Vec<u32>> = HashMap::new();
    let mut bucket_order: Vec<(usize, bool)> = Vec::new();
    let mut included_comps = Vec::with_capacity(kept_count);

    let mut min_p = [f32::INFINITY; 3];
    let mut max_p = [f32::NEG_INFINITY; 3];

    for &(member, lod) in &items[..kept_count] {
        let base_vert = positions.len() as u32;
        let xf = &member.transform;
        let det = xf.scale[0] * xf.scale[1] * xf.scale[2];
        let flipped = det < 0.0;

        for (vi, &p) in lod.positions.iter().enumerate() {
            let wp = transform_point_rel(xf, p, origin);
            for a in 0..3 {
                if wp[a] < min_p[a] {
                    min_p[a] = wp[a];
                }
                if wp[a] > max_p[a] {
                    max_p[a] = wp[a];
                }
            }
            positions.push(wp);
            tangents_x.push(transform_tangent_x(xf, lod.tangents_x[vi]));
            tangents_z.push(transform_tangent_z(xf, lod.tangents_z[vi], flipped));

            let dst_off = (base_vert as usize + vi) * dst_uv_stride;
            let src_off = vi * lod.uv_bytes_per_vert;
            let copy_len = lod.uv_bytes_per_vert.min(dst_uv_stride);
            uvs[dst_off..dst_off + copy_len].copy_from_slice(&lod.uvs[src_off..src_off + copy_len]);
        }

        if let Some(ref mut cols) = colors {
            if let Some(ref src_cols) = lod.colors {
                cols.extend_from_slice(src_cols);
            } else {
                cols.resize(cols.len() + lod.positions.len(), [255, 255, 255, 255]);
            }
        }

        for (si, sec) in lod.sections.iter().enumerate() {
            let mat_ptr = member.materials.get(si).copied().unwrap_or(0);
            if mat_ptr == 0 || sec.num_triangles == 0 {
                continue;
            }
            let start = sec.first_index as usize;
            let count = (sec.num_triangles as usize) * 3;
            if start + count > lod.indices.len() {
                continue;
            }
            let key = (mat_ptr, sec.cast_shadow);
            let list = buckets.entry(key).or_insert_with(|| {
                bucket_order.push(key);
                Vec::with_capacity(count)
            });
            if !flipped {
                for &idx in &lod.indices[start..start + count] {
                    list.push(base_vert + idx);
                }
            } else {
                for tri in lod.indices[start..start + count].chunks_exact(3) {
                    list.push(base_vert + tri[0]);
                    list.push(base_vert + tri[2]);
                    list.push(base_vert + tri[1]);
                }
            }
        }
        included_comps.push(member.comp);
    }

    if bucket_order.is_empty() {
        return None;
    }

    let total_indices: usize = buckets.values().map(|v| v.len()).sum();
    let mut indices = Vec::with_capacity(total_indices);
    let mut sections = Vec::with_capacity(bucket_order.len());
    let mut materials = Vec::with_capacity(bucket_order.len());

    for key in bucket_order.into_iter() {
        let list = buckets.remove(&key).unwrap();
        if list.is_empty() {
            continue;
        }
        let mat_idx = materials.len() as i32;
        let first_index = indices.len() as u32;
        let mut min_v = u32::MAX;
        let mut max_v = 0u32;
        for &i in &list {
            if i < min_v {
                min_v = i;
            }
            if i > max_v {
                max_v = i;
            }
        }
        let num_tris = (list.len() / 3) as u32;
        indices.extend_from_slice(&list);
        materials.push(key.0);
        sections.push(FStaticMeshSection {
            material_index: mat_idx,
            first_index,
            num_triangles: num_tris,
            min_vertex_index: min_v,
            max_vertex_index: max_v,
            enable_collision: 0,
            cast_shadow: if key.1 { 1 } else { 0 },
            _pad: [0, 0],
        });
    }

    if sections.is_empty() || indices.is_empty() {
        return None;
    }

    let b_origin = [
        0.5 * (min_p[0] + max_p[0]),
        0.5 * (min_p[1] + max_p[1]),
        0.5 * (min_p[2] + max_p[2]),
    ];
    let b_extent = [
        (0.5 * (max_p[0] - min_p[0])).max(1.0),
        (0.5 * (max_p[1] - min_p[1])).max(1.0),
        (0.5 * (max_p[2] - min_p[2])).max(1.0),
    ];
    let b_radius = (b_extent[0] * b_extent[0] + b_extent[1] * b_extent[1] + b_extent[2] * b_extent[2]).sqrt();

    Some(MergedChunkData {
        positions,
        tangents_x,
        tangents_z,
        num_uvs: max_uvs,
        full_precision_uvs: full_uvs,
        uvs,
        colors,
        indices,
        sections,
        materials,
        bounds: FBoxSphereBounds {
            origin: b_origin,
            box_extent: b_extent,
            sphere_radius: b_radius,
        },
        included_comps,
    })
}

// ---------------------------------------------------------------------------
// Engine UStaticMesh + UStaticMeshComponent builder (Game Thread only!)
// ---------------------------------------------------------------------------
unsafe fn build_engine_static_mesh(fns: &EngineFns, cls: &CachedClasses, data: &MergedChunkData) -> *mut c_void {
    let pkg = unsafe { (fns.get_transient_package)() };
    if pkg.is_null() || cls.sm.is_null() {
        return core::ptr::null_mut();
    }
    let mesh = unsafe {
        (fns.static_construct_object)(
            cls.sm,
            pkg,
            0, // NAME_None
            RF_TRANSIENT | RF_ROOT_SET,
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
        )
    };
    if mesh.is_null() {
        return core::ptr::null_mut();
    }

    // Allocate and construct FStaticMeshRenderData + 1 FStaticMeshLODResources using engine GMalloc.
    let rd = unsafe { (fns.malloc)(SIZEOF_SM_RENDER_DATA, 16) };
    if rd.is_null() {
        return core::ptr::null_mut();
    }
    unsafe { (fns.rd_ctor)(rd) };

    let lod = unsafe { (fns.malloc)(SIZEOF_SM_LOD_RESOURCES, 16) };
    if lod.is_null() {
        return core::ptr::null_mut();
    }
    unsafe { (fns.lod_ctor)(lod) };

    // rd->LODResources (TIndirectArray<FStaticMeshLODResources> at +0x10) = 1 element pointing to `lod`.
    let lod_arr = unsafe { (fns.malloc)(8, 8) } as *mut *mut c_void;
    unsafe {
        *lod_arr = lod;
        *((rd as usize + OFF_RD_LOD_RESOURCES) as *mut *mut *mut c_void) = lod_arr;
        *((rd as usize + OFF_RD_LOD_RESOURCES + 8) as *mut i32) = 1;
        *((rd as usize + OFF_RD_LOD_RESOURCES + 12) as *mut i32) = 1;
        // ScreenSize[0] = 1.0f, rest 0.0f
        *((rd as usize + OFF_RD_SCREEN_SIZE) as *mut f32) = 1.0;
        // Bounds (+0x6C)
        *((rd as usize + OFF_RD_BOUNDS) as *mut FBoxSphereBounds) = data.bounds;
    }

    let num_verts = data.positions.len() as u32;

    // 1. PositionVertexBuffer (+0x68)
    let pos_vb = (lod as usize + OFF_LOD_POS_VB) as *mut c_void;
    unsafe {
        (fns.pos_vb_alloc)(pos_vb, 0);
        let vdata = *((pos_vb as usize + 0x38) as *const *mut c_void);
        let vt = *(vdata as *const *const usize);
        let resize: unsafe extern "system" fn(*mut c_void, u32) = core::mem::transmute(*vt.add(1));
        let get_ptr: unsafe extern "system" fn(*mut c_void) -> *mut u8 = core::mem::transmute(*vt.add(3));
        resize(vdata, num_verts);
        let dst = get_ptr(vdata);
        *((pos_vb as usize + 0x40) as *mut *mut u8) = dst;
        *((pos_vb as usize + 0x48) as *mut u32) = 12;
        *((pos_vb as usize + 0x4C) as *mut u32) = num_verts;
        core::ptr::copy_nonoverlapping(
            data.positions.as_ptr() as *const u8,
            dst,
            data.positions.len() * 12,
        );
    }

    // 2. FStaticMeshVertexBuffer (+0x08)
    let sm_vb = (lod as usize + OFF_LOD_SM_VB) as *mut c_void;
    unsafe {
        *((sm_vb as usize + 0x40) as *mut u32) = data.num_uvs;
        *((sm_vb as usize + 0x58) as *mut u8) = if data.full_precision_uvs { 1 } else { 0 };
        (fns.sm_vb_alloc)(sm_vb, 0);
        let vdata = *((sm_vb as usize + 0x38) as *const *mut c_void);
        let vt = *(vdata as *const *const usize);
        let resize: unsafe extern "system" fn(*mut c_void, u32) = core::mem::transmute(*vt.add(1));
        let get_stride: unsafe extern "system" fn(*mut c_void) -> u32 = core::mem::transmute(*vt.add(2));
        let get_ptr: unsafe extern "system" fn(*mut c_void) -> *mut u8 = core::mem::transmute(*vt.add(3));
        resize(vdata, num_verts);
        let stride = get_stride(vdata) as usize;
        let dst = get_ptr(vdata);
        *((sm_vb as usize + 0x48) as *mut *mut u8) = dst;
        *((sm_vb as usize + 0x50) as *mut u32) = stride as u32;
        *((sm_vb as usize + 0x54) as *mut u32) = num_verts;

        let uv_stride = stride - 8;
        for vi in 0..data.positions.len() {
            let vptr = dst.add(vi * stride);
            core::ptr::copy_nonoverlapping(data.tangents_x[vi].as_ptr(), vptr, 4);
            core::ptr::copy_nonoverlapping(data.tangents_z[vi].as_ptr(), vptr.add(4), 4);
            core::ptr::copy_nonoverlapping(
                data.uvs.as_ptr().add(vi * uv_stride),
                vptr.add(8),
                uv_stride,
            );
        }
    }

    // 3. FColorVertexBuffer (+0xB8) if any constituent mesh used vertex colors
    if let Some(ref cols) = data.colors {
        let color_vb = (lod as usize + OFF_LOD_COLOR_VB) as *mut c_void;
        unsafe { (fns.color_vb_init)(color_vb, cols.as_ptr() as *const u8, cols.len() as u32, 4) };
    }

    // 4. FRawStaticIndexBuffer (+0x108) via engine SetIndices(TArray<u32>, AutoDetect=0)
    unsafe {
        let idx_count = data.indices.len();
        let tmp_buf = (fns.malloc)(idx_count * 4, 16) as *mut u32;
        core::ptr::copy_nonoverlapping(data.indices.as_ptr(), tmp_buf, idx_count);
        let tarr = TArrayU32 {
            data: tmp_buf,
            num: idx_count as i32,
            max: idx_count as i32,
        };
        let idx_buf = (lod as usize + OFF_LOD_INDEX_BUF) as *mut c_void;
        (fns.idx_set_indices)(idx_buf, &tarr, 0); // EIndexBufferStride::AutoDetect
        (fns.free)(tmp_buf as *mut c_void);
    }

    // 5. lod->Sections (+0x678)
    unsafe {
        let n_sec = data.sections.len();
        let sec_buf = (fns.malloc)(n_sec * core::mem::size_of::<FStaticMeshSection>(), 8)
            as *mut FStaticMeshSection;
        core::ptr::copy_nonoverlapping(data.sections.as_ptr(), sec_buf, n_sec);
        *((lod as usize + OFF_LOD_SECTIONS) as *mut *mut FStaticMeshSection) = sec_buf;
        *((lod as usize + OFF_LOD_SECTIONS + 8) as *mut i32) = n_sec as i32;
        *((lod as usize + OFF_LOD_SECTIONS + 12) as *mut i32) = n_sec as i32;
    }

    // 6. mesh->Materials (+0x50)
    unsafe {
        let n_mat = data.materials.len();
        let mat_buf = (fns.malloc)(n_mat * 8, 8) as *mut usize;
        core::ptr::copy_nonoverlapping(data.materials.as_ptr(), mat_buf, n_mat);
        *((mesh as usize + OFF_SM_MATERIALS) as *mut *mut usize) = mat_buf;
        *((mesh as usize + OFF_SM_MATERIALS + 8) as *mut i32) = n_mat as i32;
        *((mesh as usize + OFF_SM_MATERIALS + 12) as *mut i32) = n_mat as i32;
    }

    // 7. Attach RenderData (+0x40) and initialize RHI resources (guarded against self-caching)
    unsafe {
        *((mesh as usize + OFF_SM_RENDER_DATA) as *mut *mut c_void) = rd;
    }
    BUILDING_MERGED.with(|b| b.set(true));
    unsafe { (fns.sm_init_res)(mesh) };
    BUILDING_MERGED.with(|b| b.set(false));

    mesh
}

unsafe fn release_engine_static_mesh(fns: &EngineFns, mesh: *mut c_void) {
    if mesh.is_null() {
        return;
    }
    unsafe {
        (fns.sm_rel_res)(mesh);
        // Clear RF_RootSet so UE4 GC destroys the mesh once ReleaseResourcesFence completes.
        let flags_ptr = (mesh as usize + OFF_UOBJ_FLAGS) as *mut u32;
        *flags_ptr &= !RF_ROOT_SET;
    }
}

unsafe fn create_chunk_component(
    fns: &EngineFns,
    cls: &CachedClasses,
    world: *mut c_void,
    origin: [f32; 3],
    cast_shadow: bool,
    mesh: *mut c_void,
) -> *mut c_void {
    let pkg = unsafe { (fns.get_transient_package)() };
    if pkg.is_null() || cls.smc.is_null() || world.is_null() {
        return core::ptr::null_mut();
    }
    let comp = unsafe {
        (fns.static_construct_object)(
            cls.smc,
            pkg,
            0,
            RF_TRANSIENT | RF_ROOT_SET,
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
        )
    };
    if comp.is_null() {
        return core::ptr::null_mut();
    }
    unsafe {
        (fns.set_collision_enabled)(comp, 0); // NoCollision — original actors keep full PhysX collision
        (fns.set_mobility)(comp, 0);          // EComponentMobility::Static
        (fns.set_cast_shadow)(comp, if cast_shadow { 1 } else { 0 });
        *((comp as usize + OFF_SCENE_REL_LOC) as *mut [f32; 3]) = origin;
        (fns.set_static_mesh)(comp, mesh);
        (fns.register_comp)(comp, world);
    }
    comp
}

unsafe fn destroy_chunk_component(fns: &EngineFns, comp: *mut c_void, mesh: *mut c_void) {
    if !comp.is_null() {
        unsafe {
            (fns.set_static_mesh)(comp, core::ptr::null_mut());
            (fns.unregister_comp)(comp);
            let flags_ptr = (comp as usize + OFF_UOBJ_FLAGS) as *mut u32;
            *flags_ptr &= !RF_ROOT_SET;
        }
    }
    if !mesh.is_null() {
        unsafe { release_engine_static_mesh(fns, mesh) };
    }
}

// ---------------------------------------------------------------------------
// Component inspection & eligibility
// ---------------------------------------------------------------------------
#[inline]
unsafe fn read_transform(comp: *const c_void) -> Transform {
    let base = comp as usize + OFF_SCENE_COMP_TO_WORLD;
    let rot = unsafe { *(base as *const [f32; 4]) };
    let t4 = unsafe { *((base + 16) as *const [f32; 4]) };
    let s4 = unsafe { *((base + 32) as *const [f32; 4]) };
    Transform {
        rot,
        trans: [t4[0], t4[1], t4[2]],
        scale: [s4[0], s4[1], s4[2]],
    }
}

#[inline]
fn is_valid_transform(xf: &Transform) -> bool {
    xf.rot.iter().all(|v| v.is_finite())
        && xf.trans.iter().all(|v| v.is_finite())
        && xf.scale.iter().all(|v| v.is_finite() && v.abs() > 1e-4 && v.abs() < 1e4)
}

unsafe fn check_eligible_structure(
    fns: &EngineFns,
    cls: &CachedClasses,
    comp: *const c_void,
) -> Option<(usize, usize, bool, Transform)> {
    if comp.is_null() {
        return None;
    }
    let flags = unsafe { *((comp as usize + OFF_UOBJ_FLAGS) as *const u32) };
    if (flags & RF_PENDING_KILL) != 0 {
        return None;
    }
    let world = unsafe { *((comp as usize + OFF_COMP_WORLD_PRIVATE) as *const usize) };
    if world == 0 {
        return None;
    }
    let owner = unsafe { (fns.get_owner)(comp) };
    if owner.is_null() {
        return None;
    }
    let owner_flags = unsafe { *((owner as usize + OFF_UOBJ_FLAGS) as *const u32) };
    if (owner_flags & RF_PENDING_KILL) != 0 {
        return None;
    }
    if unsafe { (fns.is_a)(owner, cls.primal_struct) } == 0 {
        return None;
    }
    STAT_STRUCT_PROXIES_SEEN.fetch_add(1, Ordering::Relaxed);
    // Exclude structures attached to a different actor (rafts/platform saddles), while
    // allowing MyStaticMesh -> MyRootTransform on the same APrimalStructure actor.
    let ap = unsafe { *((comp as usize + OFF_SCENE_ATTACH_PARENT) as *const *const c_void) };
    if !ap.is_null() && unsafe { (fns.get_owner)(ap) } != owner {
        STAT_REJ_ATTACH.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let root = unsafe { *((owner as usize + OFF_ACTOR_ROOT_COMP) as *const *const c_void) };
    if !root.is_null() && unsafe { *((root as usize + OFF_SCENE_ATTACH_PARENT) as *const usize) } != 0 {
        STAT_REJ_ATTACH.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // Must have collision enabled (excludes green/red placement preview holograms).
    if unsafe { *((comp as usize + OFF_PRIM_COLLISION_ENABLED) as *const u8) } == 0 {
        STAT_REJ_COLL.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // Must not render custom depth (bit 19 = 0x80000 at +0x1F4, verified from SetRenderCustomDepth).
    if (unsafe { *((comp as usize + OFF_PRIM_RENDER_CUSTOM_DEPTH) as *const u32) } & 0x0008_0000) != 0 {
        return None;
    }
    // Only merge the structure's primary static mesh (`APrimalStructure::MyStaticMesh`).
    let my_sm = unsafe { *((owner as usize + OFF_STRUCT_MY_STATIC_MESH) as *const usize) };
    if my_sm != comp as usize {
        STAT_REJ_MY_SM.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // Exclude painted or custom-colored structures so their per-instance colors/paints stay exact.
    let color_flags = unsafe { *((owner as usize + OFF_STRUCT_COLOR_FLAGS) as *const u8) };
    if (color_flags & 0x20) != 0 || unsafe { *((owner as usize + OFF_STRUCT_PAINTING_COMP) as *const usize) } != 0 {
        STAT_REJ_PAINT_COLOR.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // Exclude moving/interactive subclasses (doors, turrets, elevators, placers).
    for i in 0..cls.excluded_len {
        if unsafe { (fns.is_a)(owner, cls.excluded[i]) } != 0 {
            STAT_REJ_SUBCLASS.fetch_add(1, Ordering::Relaxed);
            return None;
        }
    }
    if unsafe { (fns.should_render)(comp) } == 0 {
        return None;
    }
    let sm = unsafe { *((comp as usize + OFF_SMC_STATIC_MESH) as *const usize) };
    if sm == 0 {
        return None;
    }
    let xf = unsafe { read_transform(comp) };
    if !is_valid_transform(&xf) {
        return None;
    }
    let cast_shadow = (unsafe { *((comp as usize + OFF_PRIM_CAST_SHADOW_WORD) as *const u32) } & 0x1000) != 0;
    Some((world, sm, cast_shadow, xf))
}

// ---------------------------------------------------------------------------
// Detours
// ---------------------------------------------------------------------------

/// Detour on `FStaticMeshLODResources::InitResources(FStaticMeshLODResources* this, UStaticMesh* Parent)`.
/// Runs on Game Thread before `BeginInitResource` queues GPU upload & CPU discard.
unsafe extern "system" fn hook_lod_init_resources(lod: *mut c_void, parent: *mut c_void) {
    let orig: unsafe extern "system" fn(*mut c_void, *mut c_void) =
        unsafe { core::mem::transmute(ORIG_LOD_INIT.load(Ordering::Relaxed)) };

    if !BUILDING_MERGED.with(|b| b.get()) && !lod.is_null() && !parent.is_null() {
        unsafe { try_cache_lod0(lod, parent) };
    }
    unsafe { orig(lod, parent) };
}

unsafe fn try_cache_lod0(lod: *const c_void, parent: *const c_void) {
    // Only cache LOD 0 of this UStaticMesh.
    let rd = unsafe { *((parent as usize + OFF_SM_RENDER_DATA) as *const usize) };
    if rd == 0 {
        return;
    }
    let lod_data = unsafe { *((rd + OFF_RD_LOD_RESOURCES) as *const *const usize) };
    let lod_num = unsafe { *((rd + OFF_RD_LOD_RESOURCES + 8) as *const i32) };
    if lod_data.is_null() || lod_num <= 0 || unsafe { *lod_data } != lod as usize {
        return;
    }

    // Read PositionVertexBuffer (+0x68)
    let pos_vb = lod as usize + OFF_LOD_POS_VB;
    let pos_ptr = unsafe { *((pos_vb + 0x40) as *const *const [f32; 3]) };
    let pos_stride = unsafe { *((pos_vb + 0x48) as *const u32) };
    let num_verts = unsafe { *((pos_vb + 0x4C) as *const u32) } as usize;
    if pos_ptr.is_null() || pos_stride != 12 || num_verts == 0 || num_verts > MAX_CACHED_MESH_VERTS {
        return;
    }

    // Read FStaticMeshVertexBuffer (+0x08)
    let sm_vb = lod as usize + OFF_LOD_SM_VB;
    let num_uvs = unsafe { *((sm_vb + 0x40) as *const u32) };
    let sm_ptr = unsafe { *((sm_vb + 0x48) as *const *const u8) };
    let sm_stride = unsafe { *((sm_vb + 0x50) as *const u32) } as usize;
    let sm_num_verts = unsafe { *((sm_vb + 0x54) as *const u32) } as usize;
    let full_uvs = unsafe { *((sm_vb + 0x58) as *const u8) } != 0;
    let uv_bytes = (if full_uvs { 8 } else { 4 }) * num_uvs as usize;
    if sm_ptr.is_null()
        || sm_num_verts != num_verts
        || num_uvs == 0
        || num_uvs > 4
        || sm_stride != 8 + uv_bytes
    {
        return;
    }

    // Read FRawStaticIndexBuffer (+0x108)
    let idx_buf = lod as usize + OFF_LOD_INDEX_BUF;
    let idx_data = unsafe { *((idx_buf + 0x40) as *const *const u8) }; // TResourceArray::Data
    let idx_bytes = unsafe { *((idx_buf + 0x48) as *const i32) };      // TResourceArray::ArrayNum (bytes)
    let is_32bit = unsafe { *((idx_buf + 0x58) as *const u8) } != 0;
    if idx_data.is_null() || idx_bytes <= 0 {
        return;
    }

    // Read Sections (+0x678)
    let sec_ptr = unsafe { *((lod as usize + OFF_LOD_SECTIONS) as *const *const FStaticMeshSection) };
    let sec_num = unsafe { *((lod as usize + OFF_LOD_SECTIONS + 8) as *const i32) };
    if sec_ptr.is_null() || sec_num <= 0 || sec_num > 16 {
        return;
    }

    // Read optional FColorVertexBuffer (+0xB8)
    let col_vb = lod as usize + OFF_LOD_COLOR_VB;
    let col_ptr = unsafe { *((col_vb + 0x40) as *const *const [u8; 4]) };
    let col_stride = unsafe { *((col_vb + 0x48) as *const u32) };
    let col_num = unsafe { *((col_vb + 0x4C) as *const u32) } as usize;

    let approx_bytes = num_verts * (12 + 8 + uv_bytes + if col_num == num_verts { 4 } else { 0 })
        + (idx_bytes as usize) * if is_32bit { 1 } else { 2 };

    // Copy geometry under brief lock (bounded by MAX_MESH_CACHE_BYTES).
    let mut positions = Vec::with_capacity(num_verts);
    positions.extend_from_slice(unsafe { core::slice::from_raw_parts(pos_ptr, num_verts) });

    let mut tangents_x = Vec::with_capacity(num_verts);
    let mut tangents_z = Vec::with_capacity(num_verts);
    let mut uvs = Vec::with_capacity(num_verts * uv_bytes);
    for vi in 0..num_verts {
        let p = unsafe { sm_ptr.add(vi * sm_stride) };
        let tx = unsafe { *(p as *const [u8; 4]) };
        let tz = unsafe { *(p.add(4) as *const [u8; 4]) };
        tangents_x.push(tx);
        tangents_z.push(tz);
        uvs.extend_from_slice(unsafe { core::slice::from_raw_parts(p.add(8), uv_bytes) });
    }

    let colors = if !col_ptr.is_null() && col_stride == 4 && col_num == num_verts {
        Some(unsafe { core::slice::from_raw_parts(col_ptr, num_verts) }.to_vec())
    } else {
        None
    };

    let indices = if is_32bit {
        let n = (idx_bytes as usize) / 4;
        unsafe { core::slice::from_raw_parts(idx_data as *const u32, n) }.to_vec()
    } else {
        let n = (idx_bytes as usize) / 2;
        unsafe { core::slice::from_raw_parts(idx_data as *const u16, n) }
            .iter()
            .map(|&v| v as u32)
            .collect()
    };

    let raw_secs = unsafe { core::slice::from_raw_parts(sec_ptr, sec_num as usize) };
    let sections: Vec<CachedSection> = raw_secs
        .iter()
        .map(|s| CachedSection {
            material_index: s.material_index,
            first_index: s.first_index,
            num_triangles: s.num_triangles,
            cast_shadow: s.cast_shadow != 0,
        })
        .collect();

    if let Ok(mut st) = state().lock() {
        let key = parent as usize;
        if let Some(old) = st.mesh_cache.remove(&key) {
            st.mesh_cache_bytes = st.mesh_cache_bytes.saturating_sub(old.approx_bytes);
        }
        if st.mesh_cache_bytes + approx_bytes <= MAX_MESH_CACHE_BYTES {
            st.mesh_cache_bytes += approx_bytes;
            st.mesh_cache.insert(
                key,
                CachedLod0 {
                    positions,
                    tangents_x,
                    tangents_z,
                    num_uvs,
                    full_precision_uvs: full_uvs,
                    uv_bytes_per_vert: uv_bytes,
                    uvs,
                    colors,
                    indices,
                    sections,
                    approx_bytes,
                },
            );
            STAT_MESHES_CACHED.store(st.mesh_cache.len() as u64, Ordering::Relaxed);
        }
    }
}

/// Detour on `UStaticMeshComponent::CreateSceneProxy()`.
/// Returns `NULL` for components whose geometry is already baked into a live merged chunk.
unsafe extern "system" fn hook_create_scene_proxy(comp: *mut c_void) -> *mut c_void {
    let orig: unsafe extern "system" fn(*mut c_void) -> *mut c_void =
        unsafe { core::mem::transmute(ORIG_CREATE_PROXY.load(Ordering::Relaxed)) };
    let Some(fns) = FNS.get() else {
        return unsafe { orig(comp) };
    };
    if comp.is_null() {
        return unsafe { orig(comp) };
    }
    // Fast path: our own chunk components have Owner == NULL, so check Owner before taking any lock.
    let owner = unsafe { (fns.get_owner)(comp) };
    if owner.is_null() {
        return unsafe { orig(comp) };
    }
    let cls = classes(fns);
    if unsafe { (fns.is_a)(owner, cls.primal_struct) } == 0 {
        return unsafe { orig(comp) };
    }

    let comp_addr = comp as usize;
    let eligible = unsafe { check_eligible_structure(fns, cls, comp) };

    let mut suppress = false;
    if let Ok(mut st) = state().lock() {
        if st.excluded_comps.contains(&comp_addr) {
            // Component previously moved or became ineligible; remove if still present.
            remove_member_locked(&mut st, comp_addr, gframe_counter());
            return unsafe { orig(comp) };
        }
        let Some((world, sm, cast_shadow, xf)) = eligible else {
            remove_member_locked(&mut st, comp_addr, gframe_counter());
            return unsafe { orig(comp) };
        };
        let Some(lod) = st.mesh_cache.get(&sm) else {
            STAT_REJ_UNCACHED.fetch_add(1, Ordering::Relaxed);
            remove_member_locked(&mut st, comp_addr, gframe_counter());
            return unsafe { orig(comp) };
        };
        let full_uvs = lod.full_precision_uvs;
        let mats: Vec<usize> = lod
            .sections
            .iter()
            .map(|s| unsafe { (fns.get_material)(comp, s.material_index) as usize })
            .collect();
        if mats.is_empty() || mats.iter().all(|&m| m == 0) {
            remove_member_locked(&mut st, comp_addr, gframe_counter());
            return unsafe { orig(comp) };
        }
        let (cx, cy, cz) = chunk_coords(xf.trans);
        let key = ChunkKey {
            world,
            cx,
            cy,
            cz,
            cast_shadow,
            full_uvs,
        };
        let frame = gframe_counter();

        if let Some(existing) = st.members.get(&comp_addr) {
            if existing.hidden_in_chunk
                && existing.chunk_key == key
                && existing.static_mesh == sm
                && existing.transform == xf
                && existing.materials == mats
            {
                // Already live in the merged chunk with identical mesh, materials, and transform!
                suppress = true;
            } else {
                // Mesh, material, or transform changed: dirty old chunk and re-insert.
                remove_member_locked(&mut st, comp_addr, frame);
                insert_member_locked(&mut st, MemberEntry {
                    comp: comp_addr,
                    static_mesh: sm,
                    transform: xf,
                    materials: mats,
                    chunk_key: key,
                    hidden_in_chunk: false,
                }, frame);
            }
        } else {
            insert_member_locked(&mut st, MemberEntry {
                comp: comp_addr,
                static_mesh: sm,
                transform: xf,
                materials: mats,
                chunk_key: key,
                hidden_in_chunk: false,
            }, frame);
        }
    }

    if suppress {
        STAT_PROXIES_SUPPRESSED.fetch_add(1, Ordering::Relaxed);
        core::ptr::null_mut()
    } else {
        unsafe { orig(comp) }
    }
}

/// Detour on `UPrimitiveComponent::DestroyRenderState_Concurrent()`.
/// Note: when WE call `MarkRenderStateDirty()` to hide a newly-merged member, UE4 calls
/// `DestroyRenderState_Concurrent()` followed by `CreateRenderState_Concurrent()` -> `CreateSceneProxy()`.
/// We distinguish that from real destruction/unregistration by checking `bRegistered` (`+0xA8` bit 0)
/// and `RF_PendingKill` (`+0x08` bit 14) and `bRenderStateDirty` (`+0xA8` bit 1)!
unsafe extern "system" fn hook_destroy_render_state(comp: *mut c_void) {
    let orig: unsafe extern "system" fn(*mut c_void) =
        unsafe { core::mem::transmute(ORIG_DESTROY_RS.load(Ordering::Relaxed)) };
    if !comp.is_null() && TRACKED_COUNT.load(Ordering::Relaxed) != 0 {
        let comp_addr = comp as usize;
        // Check if component is actually unregistering / dying (not just recreating render state).
        let flags = unsafe { *((comp_addr + OFF_UOBJ_FLAGS) as *const u32) };
        let reg_bits = unsafe { *((comp_addr + 0xA8) as *const u32) };
        let is_registered = (reg_bits & 1) != 0;
        let is_dying = (flags & RF_PENDING_KILL) != 0;
        let is_recreating = is_registered && !is_dying && (reg_bits & 2) != 0;
        if !is_recreating {
            if let Ok(mut st) = state().lock() {
                if st.members.contains_key(&comp_addr) {
                    remove_member_locked(&mut st, comp_addr, gframe_counter());
                }
                st.excluded_comps.remove(&comp_addr);
            }
        }
    }
    unsafe { orig(comp) };
}

/// Detour on `UPrimitiveComponent::SendRenderTransform_Concurrent()`.
/// If a merged structure actually moves in the world, unmerge it immediately and mark it excluded.
unsafe extern "system" fn hook_send_render_transform(comp: *mut c_void) {
    let orig: unsafe extern "system" fn(*mut c_void) =
        unsafe { core::mem::transmute(ORIG_SEND_XFORM.load(Ordering::Relaxed)) };
    if !comp.is_null() && TRACKED_COUNT.load(Ordering::Relaxed) != 0 {
        let comp_addr = comp as usize;
        let mut need_recreate = false;
        if let Ok(mut st) = state().lock() {
            if let Some(m) = st.members.get(&comp_addr) {
                let xf = unsafe { read_transform(comp) };
                if xf != m.transform {
                    need_recreate = m.hidden_in_chunk;
                    remove_member_locked(&mut st, comp_addr, gframe_counter());
                    st.excluded_comps.insert(comp_addr);
                }
            }
        }
        if need_recreate {
            if let Some(fns) = FNS.get() {
                unsafe { (fns.mark_render_state_dirty)(comp) };
            }
        }
    }
    unsafe { orig(comp) };
}

/// Detour on `UWorld::CleanupWorld(bool, bool, UWorld*)`.
/// Unregisters and releases all merged chunk components belonging to `world`.
unsafe extern "system" fn hook_cleanup_world(world: *mut c_void, b_session: u8, b_cleanup_res: u8, new_world: *mut c_void) {
    let orig: unsafe extern "system" fn(*mut c_void, u8, u8, *mut c_void) =
        unsafe { core::mem::transmute(ORIG_CLEANUP_WORLD.load(Ordering::Relaxed)) };
    if !world.is_null() {
        let world_addr = world as usize;
        let mut to_destroy: Vec<(usize, usize)> = Vec::new();
        if let Ok(mut st) = state().lock() {
            let keys: Vec<ChunkKey> = st.chunks.keys().copied().filter(|k| k.world == world_addr).collect();
            for k in keys {
                if let Some(ch) = st.chunks.remove(&k) {
                    if ch.chunk_comp != 0 || ch.chunk_mesh != 0 {
                        st.our_chunk_comps.remove(&ch.chunk_comp);
                        to_destroy.push((ch.chunk_comp, ch.chunk_mesh));
                    }
                }
            }
            st.members.retain(|_, m| m.chunk_key.world != world_addr);
            TRACKED_COUNT.store(st.members.len(), Ordering::Relaxed);
            STAT_ACTIVE_CHUNKS.store(
                st.chunks.values().filter(|c| c.active).count() as u64,
                Ordering::Relaxed,
            );
            STAT_MERGED_COMPS.store(
                st.members.values().filter(|m| m.hidden_in_chunk).count() as u64,
                Ordering::Relaxed,
            );
        }
        if let Some(fns) = FNS.get() {
            for (comp, mesh) in to_destroy {
                unsafe { destroy_chunk_component(fns, comp as *mut c_void, mesh as *mut c_void) };
            }
        }
    }
    unsafe { orig(world, b_session, b_cleanup_res, new_world) };
}

/// Detour on `UWorld::Tick(ELevelTick, float)`.
/// Flushes settled dirty chunks once per frame on the Game Thread.
unsafe extern "system" fn hook_world_tick(world: *mut c_void, tick_type: i32, dt: f32) {
    let orig: unsafe extern "system" fn(*mut c_void, i32, f32) =
        unsafe { core::mem::transmute(ORIG_WORLD_TICK.load(Ordering::Relaxed)) };
    if !world.is_null() && TRACKED_COUNT.load(Ordering::Relaxed) >= MIN_CHUNK_MEMBERS {
        flush_dirty_chunks(world as usize);
    }
    unsafe { orig(world, tick_type, dt) };
}

// ---------------------------------------------------------------------------
// State management & per-frame chunk flush (Game Thread)
// ---------------------------------------------------------------------------
fn insert_member_locked(st: &mut MergeState, entry: MemberEntry, frame: u64) {
    let comp = entry.comp;
    let key = entry.chunk_key;
    st.members.insert(comp, entry);
    let ch = st.chunks.entry(key).or_insert_with(|| ChunkState {
        members: Vec::with_capacity(16),
        dirty: false,
        dirty_frame: frame,
        chunk_comp: 0,
        chunk_mesh: 0,
        active: false,
    });
    ch.members.push(comp);
    ch.dirty = true;
    ch.dirty_frame = frame;
    TRACKED_COUNT.store(st.members.len(), Ordering::Relaxed);
}

fn remove_member_locked(st: &mut MergeState, comp: usize, frame: u64) {
    let Some(old) = st.members.remove(&comp) else {
        return;
    };
    if let Some(ch) = st.chunks.get_mut(&old.chunk_key) {
        if let Some(pos) = ch.members.iter().position(|&c| c == comp) {
            ch.members.swap_remove(pos);
        }
        ch.dirty = true;
        ch.dirty_frame = frame;
    }
    TRACKED_COUNT.store(st.members.len(), Ordering::Relaxed);
}

enum ChunkPlan {
    Destroy {
        old_comp: usize,
        old_mesh: usize,
        unhide: Vec<usize>,
    },
    Rebuild {
        key: ChunkKey,
        origin: [f32; 3],
        old_comp: usize,
        old_mesh: usize,
        merged: MergedChunkData,
    },
}

fn flush_dirty_chunks(world: usize) {
    let Some(fns) = FNS.get() else { return };
    let cls = classes(fns);
    let frame = gframe_counter();

    let mut plans: Vec<ChunkPlan> = Vec::new();
    {
        let Ok(mut st) = state().lock() else { return };
        let due_keys: Vec<ChunkKey> = st
            .chunks
            .iter()
            .filter(|(k, ch)| {
                k.world == world
                    && ch.dirty
                    && (frame.wrapping_sub(ch.dirty_frame) >= DIRTY_SETTLE_FRAMES || ch.members.is_empty())
            })
            .map(|(k, _)| *k)
            .take(MAX_REBUILDS_PER_FRAME)
            .collect();

        for key in due_keys {
            let member_list = match st.chunks.get(&key) {
                Some(ch) => ch.members.clone(),
                None => continue,
            };
            // Prune any member that has since become pending-kill or ineligible.
            let mut valid_members = Vec::with_capacity(member_list.len());
            for comp in member_list {
                let alive = unsafe {
                    let flags = *((comp + OFF_UOBJ_FLAGS) as *const u32);
                    let reg = *((comp + 0xA8) as *const u32);
                    (flags & RF_PENDING_KILL) == 0 && (reg & 1) != 0
                };
                if alive && st.members.contains_key(&comp) {
                    valid_members.push(comp);
                } else {
                    st.members.remove(&comp);
                }
            }
            if let Some(ch) = st.chunks.get_mut(&key) {
                ch.members = valid_members.clone();
                ch.dirty = false;
            }
            if valid_members.len() < MIN_CHUNK_MEMBERS {
                let Some(ch) = st.chunks.get_mut(&key) else { continue };
                let old_comp = ch.chunk_comp;
                let old_mesh = ch.chunk_mesh;
                ch.chunk_comp = 0;
                ch.chunk_mesh = 0;
                ch.active = false;
                if old_comp != 0 {
                    st.our_chunk_comps.remove(&old_comp);
                }
                let mut unhide = Vec::new();
                for &c in &valid_members {
                    if let Some(m) = st.members.get_mut(&c) {
                        if m.hidden_in_chunk {
                            m.hidden_in_chunk = false;
                            unhide.push(c);
                        }
                    }
                }
                if valid_members.is_empty() {
                    st.chunks.remove(&key);
                }
                if old_comp != 0 || old_mesh != 0 || !unhide.is_empty() {
                    plans.push(ChunkPlan::Destroy { old_comp, old_mesh, unhide });
                }
                continue;
            }

            let origin = chunk_origin(key.cx, key.cy, key.cz);
            let mut items: Vec<(&MemberEntry, &CachedLod0)> = Vec::with_capacity(valid_members.len());
            for &c in &valid_members {
                if let Some(m) = st.members.get(&c) {
                    if let Some(lod) = st.mesh_cache.get(&m.static_mesh) {
                        items.push((m, lod));
                    }
                }
            }
            let Some(merged) = merge_chunk_geometry(origin, key.full_uvs, &items) else {
                continue;
            };
            let Some(ch) = st.chunks.get(&key) else { continue };
            plans.push(ChunkPlan::Rebuild {
                key,
                origin,
                old_comp: ch.chunk_comp,
                old_mesh: ch.chunk_mesh,
                merged,
            });
        }
    }

    if plans.is_empty() {
        return;
    }

    for plan in plans {
        match plan {
            ChunkPlan::Destroy { old_comp, old_mesh, unhide } => {
                unsafe { destroy_chunk_component(fns, old_comp as *mut c_void, old_mesh as *mut c_void) };
                for c in unhide {
                    unsafe { (fns.mark_render_state_dirty)(c as *mut c_void) };
                }
            }
            ChunkPlan::Rebuild { key, origin, old_comp, old_mesh, merged } => {
                let new_mesh = unsafe { build_engine_static_mesh(fns, cls, &merged) };
                if new_mesh.is_null() {
                    continue;
                }
                let comp = if old_comp != 0 {
                    unsafe {
                        (fns.set_static_mesh)(old_comp as *mut c_void, new_mesh);
                        release_engine_static_mesh(fns, old_mesh as *mut c_void);
                    }
                    old_comp
                } else {
                    let created = unsafe {
                        create_chunk_component(
                            fns,
                            cls,
                            key.world as *mut c_void,
                            origin,
                            key.cast_shadow,
                            new_mesh,
                        )
                    };
                    if created.is_null() {
                        unsafe { release_engine_static_mesh(fns, new_mesh) };
                        continue;
                    }
                    created as usize
                };

                let mut to_hide = Vec::new();
                if let Ok(mut st) = state().lock() {
                    if let Some(ch) = st.chunks.get_mut(&key) {
                        ch.chunk_comp = comp;
                        ch.chunk_mesh = new_mesh as usize;
                        ch.active = true;
                        st.our_chunk_comps.insert(comp);
                    }
                    for &c in &merged.included_comps {
                        if let Some(m) = st.members.get_mut(&c) {
                            if !m.hidden_in_chunk {
                                m.hidden_in_chunk = true;
                                to_hide.push(c);
                            }
                        }
                    }
                    STAT_ACTIVE_CHUNKS.store(
                        st.chunks.values().filter(|c| c.active).count() as u64,
                        Ordering::Relaxed,
                    );
                    STAT_MERGED_COMPS.store(
                        st.members.values().filter(|m| m.hidden_in_chunk).count() as u64,
                        Ordering::Relaxed,
                    );
                }
                STAT_CHUNKS_BUILT.fetch_add(1, Ordering::Relaxed);
                for c in to_hide {
                    unsafe { (fns.mark_render_state_dirty)(c as *mut c_void) };
                }
            }
        }
    }
}

pub fn stats_summary() -> String {
    let active_chunks = STAT_ACTIVE_CHUNKS.load(Ordering::Relaxed);
    let merged_comps = STAT_MERGED_COMPS.load(Ordering::Relaxed);
    let built = STAT_CHUNKS_BUILT.load(Ordering::Relaxed);
    let suppressed = STAT_PROXIES_SUPPRESSED.load(Ordering::Relaxed);
    let cached = STAT_MESHES_CACHED.load(Ordering::Relaxed);
    let seen = STAT_STRUCT_PROXIES_SEEN.load(Ordering::Relaxed);
    if built == 0 && merged_comps == 0 && seen == 0 && cached == 0 {
        return String::new();
    }
    let rej_a = STAT_REJ_ATTACH.load(Ordering::Relaxed);
    let rej_c = STAT_REJ_COLL.load(Ordering::Relaxed);
    let rej_m = STAT_REJ_MY_SM.load(Ordering::Relaxed);
    let rej_p = STAT_REJ_PAINT_COLOR.load(Ordering::Relaxed);
    let rej_s = STAT_REJ_SUBCLASS.load(Ordering::Relaxed);
    let rej_u = STAT_REJ_UNCACHED.load(Ordering::Relaxed);
    format!(
        "chunkmerge: {merged_comps} structures merged into {active_chunks} chunks ({built} builds, {suppressed} suppressed; {cached} meshes cached, {seen} struct proxies seen, rej attach={rej_a} coll={rej_c} mysm={rej_m} paint={rej_p} subcls={rej_s} uncached={rej_u})\n"
    )
}

pub fn install() {
    if !crate::in_shootergame() || crate::has_switch("-noarkcpufix") || crate::has_switch("-noarkchunkmerge") {
        return;
    }
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let at = |name: &str| s.rva(name).map(|r| base + r as usize);

    let (
        Some(lod_init),
        Some(create_proxy),
        Some(destroy_rs),
        Some(send_xform),
        Some(cleanup_world),
        Some(world_tick),
        Some(malloc),
        Some(free),
        Some(construct_obj),
        Some(transient_pkg),
        Some(is_a),
        Some(get_owner),
        Some(should_render),
        Some(get_material),
        Some(set_sm),
        Some(set_coll),
        Some(set_shadow),
        Some(set_mob),
        Some(reg_comp),
        Some(unreg_comp),
        Some(mark_dirty),
        Some(sm_cls),
        Some(smc_cls),
        Some(struct_cls),
        Some(rd_ctor),
        Some(lod_ctor),
        Some(pos_alloc),
        Some(sm_alloc),
        Some(col_init),
        Some(idx_set),
        Some(sm_init_res),
        Some(sm_rel_res),
    ) = (
        at(SYM_LOD_INIT_RESOURCES),
        at(SYM_CREATE_SCENE_PROXY),
        at(SYM_DESTROY_RENDER_STATE),
        at(SYM_SEND_RENDER_TRANSFORM),
        at(SYM_CLEANUP_WORLD),
        at(SYM_WORLD_TICK),
        at(SYM_FMEMORY_MALLOC),
        at(SYM_FMEMORY_FREE),
        at(SYM_STATIC_CONSTRUCT_OBJECT),
        at(SYM_GET_TRANSIENT_PACKAGE),
        at(SYM_IS_A),
        at(SYM_GET_OWNER),
        at(SYM_SHOULD_RENDER),
        at(SYM_GET_MATERIAL),
        at(SYM_SET_STATIC_MESH),
        at(SYM_SET_COLLISION_ENABLED),
        at(SYM_SET_CAST_SHADOW),
        at(SYM_SET_MOBILITY),
        at(SYM_REGISTER_COMP),
        at(SYM_UNREGISTER_COMP),
        at(SYM_MARK_RENDER_STATE_DIRTY),
        at(SYM_STATIC_MESH_CLASS),
        at(SYM_STATIC_MESH_COMP_CLASS),
        at(SYM_PRIMAL_STRUCT_CLASS),
        at(SYM_SM_RENDER_DATA_CTOR),
        at(SYM_SM_LOD_CTOR),
        at(SYM_POS_VB_ALLOC_DATA),
        at(SYM_SM_VB_ALLOC_DATA),
        at(SYM_COLOR_VB_INIT_ARRAY),
        at(SYM_INDEX_SET_INDICES),
        at(SYM_STATIC_MESH_INIT_RES),
        at(SYM_STATIC_MESH_REL_RES),
    )
    else {
        crate::log("chunkmerge: missing required ShooterGame symbols; skipped");
        return;
    };

    // Pre-verify all 6 detour prologues before mutating any code.
    let checks: [(&str, usize, &[u8]); 6] = [
        ("FStaticMeshLODResources::InitResources", lod_init, PROLOGUE_LOD_INIT_RESOURCES),
        ("UStaticMeshComponent::CreateSceneProxy", create_proxy, PROLOGUE_CREATE_SCENE_PROXY),
        ("UPrimitiveComponent::DestroyRenderState_Concurrent", destroy_rs, PROLOGUE_DESTROY_RENDER_STATE),
        ("UPrimitiveComponent::SendRenderTransform_Concurrent", send_xform, PROLOGUE_SEND_RENDER_TRANSFORM),
        ("UWorld::CleanupWorld", cleanup_world, PROLOGUE_CLEANUP_WORLD),
        ("UWorld::Tick", world_tick, PROLOGUE_WORLD_TICK),
    ];
    for (name, addr, want) in checks {
        let cur = unsafe { core::slice::from_raw_parts(addr as *const u8, want.len()) };
        if cur != want {
            crate::log(&format!("chunkmerge: {name} prologue mismatch; skipped"));
            return;
        }
    }

    let _ = FNS.set(unsafe {
        EngineFns {
            gframe_counter: at(SYM_GFRAME_COUNTER).unwrap_or(0),
            malloc: core::mem::transmute(malloc),
            free: core::mem::transmute(free),
            static_construct_object: core::mem::transmute(construct_obj),
            get_transient_package: core::mem::transmute(transient_pkg),
            is_a: core::mem::transmute(is_a),
            get_owner: core::mem::transmute(get_owner),
            should_render: core::mem::transmute(should_render),
            get_material: core::mem::transmute(get_material),
            set_static_mesh: core::mem::transmute(set_sm),
            set_collision_enabled: core::mem::transmute(set_coll),
            set_cast_shadow: core::mem::transmute(set_shadow),
            set_mobility: core::mem::transmute(set_mob),
            register_comp: core::mem::transmute(reg_comp),
            unregister_comp: core::mem::transmute(unreg_comp),
            mark_render_state_dirty: core::mem::transmute(mark_dirty),
            sm_class_fn: core::mem::transmute(sm_cls),
            smc_class_fn: core::mem::transmute(smc_cls),
            struct_class_fn: core::mem::transmute(struct_cls),
            door_class_fn: at(SYM_STRUCT_DOOR_CLASS).map(|a| core::mem::transmute(a)),
            skel_door_class_fn: at(SYM_STRUCT_SKEL_DOOR_CLASS).map(|a| core::mem::transmute(a)),
            turret_class_fn: at(SYM_STRUCT_TURRET_CLASS).map(|a| core::mem::transmute(a)),
            elev_plat_class_fn: at(SYM_STRUCT_ELEV_PLAT_CLASS).map(|a| core::mem::transmute(a)),
            elev_track_class_fn: at(SYM_STRUCT_ELEV_TRACK_CLASS).map(|a| core::mem::transmute(a)),
            placer_class_fn: at(SYM_STRUCT_PLACER_CLASS).map(|a| core::mem::transmute(a)),
            rd_ctor: core::mem::transmute(rd_ctor),
            lod_ctor: core::mem::transmute(lod_ctor),
            pos_vb_alloc: core::mem::transmute(pos_alloc),
            sm_vb_alloc: core::mem::transmute(sm_alloc),
            color_vb_init: core::mem::transmute(col_init),
            idx_set_indices: core::mem::transmute(idx_set),
            sm_init_res: core::mem::transmute(sm_init_res),
            sm_rel_res: core::mem::transmute(sm_rel_res),
        }
    });

    let detours: [(&str, usize, &[u8], usize, &AtomicUsize); 6] = [
        ("InitResources", lod_init, PROLOGUE_LOD_INIT_RESOURCES, hook_lod_init_resources as *const () as usize, &ORIG_LOD_INIT),
        ("CreateSceneProxy", create_proxy, PROLOGUE_CREATE_SCENE_PROXY, hook_create_scene_proxy as *const () as usize, &ORIG_CREATE_PROXY),
        ("DestroyRenderState", destroy_rs, PROLOGUE_DESTROY_RENDER_STATE, hook_destroy_render_state as *const () as usize, &ORIG_DESTROY_RS),
        ("SendRenderTransform", send_xform, PROLOGUE_SEND_RENDER_TRANSFORM, hook_send_render_transform as *const () as usize, &ORIG_SEND_XFORM),
        ("CleanupWorld", cleanup_world, PROLOGUE_CLEANUP_WORLD, hook_cleanup_world as *const () as usize, &ORIG_CLEANUP_WORLD),
        ("UWorld::Tick", world_tick, PROLOGUE_WORLD_TICK, hook_world_tick as *const () as usize, &ORIG_WORLD_TICK),
    ];
    for (name, addr, want, hook, slot) in detours {
        match unsafe { install_detour(addr, want, hook) } {
            Ok(tramp) => slot.store(tramp, Ordering::Release),
            Err(e) => {
                crate::log(&format!("chunkmerge: {name} detour failed ({e})"));
                return;
            }
        }
    }
    crate::log("chunkmerge: 32m FLocalVertexFactory static structure chunk merger installed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_normal_roundtrip_matches_ue45() {
        assert_eq!(pack_normal([0.0, 0.0, 1.0], 255), [127, 127, 255, 255]);
        assert_eq!(pack_normal([-1.0, 1.0, 0.0], 128), [0, 255, 127, 128]);
        let u = unpack_normal([128, 128, 255, 255]);
        assert!((u[0]).abs() < 0.01 && (u[1]).abs() < 0.01 && (u[2] - 1.0).abs() < 0.01);
    }

    #[test]
    fn transform_rotates_90deg_z_and_keeps_chunk_relative_precision() {
        // 90 deg rotation around +Z: q = (0, 0, sin(45°), cos(45°))
        let s = core::f32::consts::FRAC_1_SQRT_2;
        let xf = Transform {
            rot: [0.0, 0.0, s, s],
            trans: [320_100.0, -320_200.0, 50.0],
            scale: [2.0, 1.0, 1.0],
        };
        let (cx, cy, cz) = chunk_coords(xf.trans);
        assert_eq!((cx, cy, cz), (100, -101, 0));
        let orig = chunk_origin(cx, cy, cz);
        let p = transform_point_rel(&xf, [10.0, 0.0, 5.0], orig);
        // Scale -> (20, 0, 5), rot90Z -> (0, 20, 5), + (100, 3000, 50) = (100, 3020, 55)
        assert!((p[0] - 100.0).abs() < 1e-3);
        assert!((p[1] - 3020.0).abs() < 1e-3);
        assert!((p[2] - 55.0).abs() < 1e-3);

        // Normal (1, 0, 0) scaled by inv(2,1,1) -> (0.5, 0, 0) -> rot90Z -> (0, 1, 0)
        let n = transform_tangent_z(&xf, pack_normal([1.0, 0.0, 0.0], 255), false);
        let nu = unpack_normal(n);
        assert!(nu[0].abs() < 0.02 && (nu[1] - 1.0).abs() < 0.02 && nu[2].abs() < 0.02);
        assert_eq!(n[3], 255);
    }

    #[test]
    fn merge_groups_materials_and_flips_negative_scale_winding() {
        let lod = CachedLod0 {
            positions: vec![[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 100.0, 0.0]],
            tangents_x: vec![pack_normal([1.0, 0.0, 0.0], 128); 3],
            tangents_z: vec![pack_normal([0.0, 0.0, 1.0], 255); 3],
            num_uvs: 1,
            full_precision_uvs: false,
            uv_bytes_per_vert: 4,
            uvs: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
            colors: None,
            indices: vec![0, 1, 2],
            sections: vec![CachedSection {
                material_index: 0,
                first_index: 0,
                num_triangles: 1,
                cast_shadow: true,
            }],
            approx_bytes: 128,
        };
        let key = ChunkKey { world: 1, cx: 0, cy: 0, cz: 0, cast_shadow: true, full_uvs: false };
        let m1 = MemberEntry {
            comp: 100,
            static_mesh: 1,
            transform: Transform { rot: [0.0, 0.0, 0.0, 1.0], trans: [0.0, 0.0, 0.0], scale: [1.0, 1.0, 1.0] },
            materials: vec![0xA000],
            chunk_key: key,
            hidden_in_chunk: false,
        };
        let m2 = MemberEntry {
            comp: 101,
            static_mesh: 1,
            transform: Transform { rot: [0.0, 0.0, 0.0, 1.0], trans: [300.0, 0.0, 0.0], scale: [-1.0, 1.0, 1.0] },
            materials: vec![0xA000],
            chunk_key: key,
            hidden_in_chunk: false,
        };
        let m3 = MemberEntry {
            comp: 102,
            static_mesh: 1,
            transform: Transform { rot: [0.0, 0.0, 0.0, 1.0], trans: [600.0, 0.0, 0.0], scale: [1.0, 1.0, 1.0] },
            materials: vec![0xB000],
            chunk_key: key,
            hidden_in_chunk: false,
        };

        let merged = merge_chunk_geometry([0.0, 0.0, 0.0], false, &[(&m1, &lod), (&m2, &lod), (&m3, &lod)]).unwrap();
        // 3 structures with 2 unique materials -> 2 sections (1 draw per material!)
        assert_eq!(merged.sections.len(), 2);
        assert_eq!(merged.materials, vec![0xA000, 0xB000]);
        assert_eq!(merged.sections[0].num_triangles, 2);
        assert_eq!(merged.sections[1].num_triangles, 1);
        // m2 has negative scale -> triangle (3, 4, 5) must be wound (3, 5, 4) and TangentZ.w flipped 255 -> 0
        assert_eq!(&merged.indices[0..6], &[0, 1, 2, 3, 5, 4]);
        assert_eq!(merged.tangents_z[3][3], 0);
        assert_eq!(merged.included_comps, vec![100, 101, 102]);
    }
}

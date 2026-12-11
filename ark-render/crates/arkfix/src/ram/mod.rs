//! Server RAM audit, jemalloc stats/profile trigger, and Wave 1–3 root memory reduction (`crates/arkfix/src/ram`).
pub mod cas;
pub mod cold;
pub mod cold_sets;
pub mod dino_dehydrate;
pub mod foliage;
pub mod ism_physx;
pub mod malloc_opt;
pub mod trim;

use crate::hook::Prologue;
use crate::hotswap::attach_hook;
use crate::{BIT_RAM_OPT, active};
use ark_contracts::kv::{atomic_write_logged, json_escape};
use ark_contracts::paths::{LIVEMODS_LOADED_JSON, resolve_state_dir};
use ark_server_abi::offsets::{
    ACTOR_ROOT_COMPONENT, ANIM_SEQ_SERIALIZE as ANIM_SEQ_SERIALIZE_ADDR, ANIM_SEQ_SERIALIZE_PROLOGUE,
    ANIM_TRACK_TO_SKEL_MAP_OFF, ARRAY_INNER, BOOL_BYTE_MASK, BOOL_BYTE_OFFSET, CLASS_CDO, DT_ALLOC_FUNC_PTR,
    DT_FREE_FUNC_PTR, FMEMORY_FREE, GAMEMODE_LAST_SAVE_TIME, GOBJ_LINKER_ARRAY, GUOBJECT_CHUNKS, GUOBJECT_NUM,
    HISM_SERIALIZE_TREE as HISM_SERIALIZE_TREE_ADDR, HISM_SERIALIZE_TREE_PROLOGUE, INVALID_OBJ_FLAGS,
    ISM_SERIALIZE as ISM_SERIALIZE_ADDR,
    ISM_SERIALIZE_PROLOGUE, NAMES_PTR, OBJ_CLASS, OBJ_FLAGS, OBJ_NAME, OBJ_OUTER,
    PHYSX_CONVEX_MESH_LOAD as CONVEX_LOAD_ADDR, PHYSX_CONVEX_MESH_LOAD_PROLOGUE as CONVEX_LOAD_PROLOGUE,
    PHYSX_CREATE_TRIANGLE_MESH as CREATE_TM_ADDR, PHYSX_CREATE_TRIANGLE_MESH_PROLOGUE as CREATE_TM_PROLOGUE,
    PHYSX_HF_LOAD as HF_LOAD_ADDR, PHYSX_HF_LOAD_PROLOGUE as HF_LOAD_PROLOGUE,
    PHYSX_RTREE_LOAD as RTREE_LOAD_ADDR, PHYSX_RTREE_LOAD_PROLOGUE as RTREE_LOAD_PROLOGUE, PROP_ELEM_SIZE,
    PROP_LINK_NEXT, PROP_OFFSET, RECAST_NAV_SERIALIZE as RECAST_NAV_SERIALIZE_ADDR, RECAST_NAV_SERIALIZE_PROLOGUE,
    RF_PENDING_KILL, STRUCT_PROPERTY_LINK, STRUCT_SCRIPT, STRUCT_SUPER, TELEMETRY_STARTUP as TELEMETRY_STARTUP_ADDR,
    TELEMETRY_STARTUP_PROLOGUE,
};
use ark_server_abi::reflect::name as fname_name;
use ark_server_abi::watch::DirWatch;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const RAM_AUDIT_REQ: &str = "ram-audit.req";
const RAM_AUDIT_TXT: &str = "ram-audit.txt";
const RAM_AUDIT_JSON: &str = "ram-audit.json";
const RAM_AUDIT_JEPROF: &str = "ram-audit.jeprof";

/// Verified Linux struct offsets.
const STRUCT_PROPERTIES_SIZE: usize = 0x40;
const ANIM_COMPRESSED_BYTES: usize = 0x100;
const ANIM_COMPRESSED_TRACK_OFFSETS: usize = 0xd8;
const BODY_SETUP_TRIMESH: usize = 0x268;
const BODY_SETUP_TRIMESH_NEGX: usize = 0x270;
const BODY_SETUP_HAS_COOKED: usize = 0x279;
const LINKER_IMPORT_MAP: usize = 0x28;
const LINKER_EXPORT_MAP: usize = 0x38;
const LINKER_DEPENDS_MAP: usize = 0x48;
/// Verified Linux `UHierarchicalInstancedStaticMeshComponent` `ClusterTreePtr` (+0x800) & `OctreePtr` (+0x810).
const HISM_CLUSTER_TREE_PTR: usize = 0x800;
const HISM_OCTREE_PTR: usize = 0x810;
const FCLUSTER_NODE_SIZE: usize = 0x28;
const FEXPANDED_OCTREE_NODE_SIZE: usize = 0x4c;
/// Verified Linux `UInstancedStaticMeshComponent::PerInstanceSMData` (+0x6e8, stride 0x50),
/// `InstanceReorderTableBulk` (+0x718, stride 4), `InstanceBodies` (+0x7b8, stride 8), and
/// `InstanceAttachedComponents` (+0x7c8, stride 8).
const ISM_PER_INSTANCE_DATA: usize = 0x6e8;
const ISM_INSTANCE_ELEM_SIZE: usize = 0x50;
const ISM_REORDER_TABLE_BULK: usize = 0x718;
const ISM_INSTANCE_BODIES: usize = 0x7b8;
const ISM_INSTANCE_ATTACHED: usize = 0x7c8;
/// Verified Linux `FBodyInstance` fields (`0x2c8aac0`, `0x2ae2620`):
/// `+0x60`: `CollisionEnabled`, `+0x88`: `CollisionResponses.ResponseArray` (`TArray<FResponseChannel>`, stride 12 B),
/// `+0x108`? (Win `+0x110`, checked via `RigidActorSync`).
const BODY_INST_COLLISION_ENABLED: usize = 0x60;
const BODY_INST_RESPONSE_ARRAY: usize = 0x88;
const FRESPONSE_CHANNEL_SIZE: usize = 12;
/// Verified Linux `FPImplRecastNavMesh` (`0x29de5e0`), `dtNavMesh` (`0x2221790`), and `dtMeshTile` (`0x2221d10`, `0x22216b0`).
const PIMPL_RECAST_DETOUR_NAVMESH: usize = 0x10;
const DT_NAVMESH_MAX_TILES: usize = 0x30;
const DT_NAVMESH_TILES_PTR: usize = 0x50;
const DT_MESH_TILE_SIZE: usize = 0xb0;
const DT_TILE_DATA_OFF: usize = 0x58;
const DT_TILE_DATA_SIZE_OFF: usize = 0x60;
const DT_TILE_FLAGS_OFF: usize = 0x64;
const DT_TILE_DYN_LINKS_O_OFF: usize = 0x80; // dtChunkArray<dtLink> (data +0, size +8, cap +12, stride 16 B)
const DT_TILE_DYN_LINKS_C_OFF: usize = 0x98; // dtChunkArray<dtClusterLink> (data +0, size +8, cap +12, stride 16 B)
const DT_LINK_STRIDE: usize = 16;
const DT_TILE_FREE_DATA: i32 = 1;
/// All 12 interior pointer fields inside `dtMeshTile` (`0xB0` B) pointing into `tile->data`.
const DT_TILE_INTERIOR_PTR_OFFS: [usize; 12] = [
    0x08, // header
    0x10, // polys
    0x18, // verts
    0x20, // links
    0x28, // detailMeshes
    0x30, // detailVerts
    0x38, // detailTris
    0x40, // bvTree (0 when bvNodeCount == 0)
    0x48, // offMeshCons
    0x50, // offMeshSeg
    0x70, // clusters
    0x78, // polyClusters
];
/// Verified Linux `FArchive::ArIsLoading` (+0x38) and `ArIsSaving` (+0x39).
const ARCHIVE_IS_LOADING: usize = 0x38;
const ARCHIVE_IS_SAVING: usize = 0x39;
/// Verified Linux `physx::Gu::HeightField` fields (`0x3c3a3e3`, `0x3c39840`).
const HF_FLAGS_OFF: usize = 0x0a;
const HF_COLS_OFF: usize = 0x38;
const HF_ROWS_OFF: usize = 0x3c;
const HF_SAMPLES_OFF: usize = 0x50;
/// Verified Linux `physx::Gu::RTree` fields (`0x3c64080`, `0x3c6c900`).
const RTREE_TOTAL_PAGES_OFF: usize = 0x50;
const RTREE_FLAGS_OFF: usize = 0x54;
const RTREE_PAGES_OFF: usize = 0x58;
const RTREE_PAGE_STRIDE: usize = 0x70;
const RTREE_FLAG_USER_ALLOCATED: u32 = 1;
/// Verified Linux `physx::Gu::TriangleMesh` fields (`0x3c00620`, `0x3c69f10`, `0x3c6a090`, `0x3c6c180`).
const TM_BASE_FLAGS_OFF: usize = 0x0a;
const TM_NB_VERTICES_OFF: usize = 0x1c;
const TM_NB_TRIANGLES_OFF: usize = 0x20;
const TM_VERTICES_OFF: usize = 0x28;
const TM_TRIANGLES_OFF: usize = 0x30;
const TM_EXTRA_TRIG_OFF: usize = 0x50;
const TM_MESH_FLAGS_OFF: usize = 0x5c;
const TM_MATERIAL_INDICES_OFF: usize = 0x60;
const TM_FACE_REMAP_OFF: usize = 0x68;
const TM_ADJACENCIES_OFF: usize = 0x70;
const TM_FLAG_16BIT_INDICES: u8 = 2;
/// Verified Linux `physx::Gu::ConvexMesh` fields (`0x3c2ee20`, `0x3c2ea00`).
const CM_BASE_FLAGS_OFF: usize = 0x0a;
const CM_NB_EDGES_RAW_OFF: usize = 0x44;
const CM_NB_VERTS_OFF: usize = 0x46;
const CM_NB_POLYS_OFF: usize = 0x47;
const CM_HULL_DATA_OFF: usize = 0x48;
const CM_NB_INDICES_OFF: usize = 0x68;

static ANIM_SEQ_SERIALIZE_ORIG: AtomicUsize = AtomicUsize::new(0);
static HF_LOAD_ORIG: AtomicUsize = AtomicUsize::new(0);
static RTREE_LOAD_ORIG: AtomicUsize = AtomicUsize::new(0);
static CREATE_TM_ORIG: AtomicUsize = AtomicUsize::new(0);
static CONVEX_LOAD_ORIG: AtomicUsize = AtomicUsize::new(0);
static HISM_SERIALIZE_TREE_ORIG: AtomicUsize = AtomicUsize::new(0);
static ISM_SERIALIZE_ORIG: AtomicUsize = AtomicUsize::new(0);
static RECAST_NAV_SERIALIZE_ORIG: AtomicUsize = AtomicUsize::new(0);
static TELEMETRY_STARTUP_ORIG: AtomicUsize = AtomicUsize::new(0);

static OFFLOAD_ANIM_BYTES: AtomicU64 = AtomicU64::new(0);
static OFFLOAD_HF_BYTES: AtomicU64 = AtomicU64::new(0);
static OFFLOAD_TRIMESH_BYTES: AtomicU64 = AtomicU64::new(0);
static OFFLOAD_RTREE_BYTES: AtomicU64 = AtomicU64::new(0);
static OFFLOAD_CONVEX_BYTES: AtomicU64 = AtomicU64::new(0);
static OFFLOAD_HISM_BYTES: AtomicU64 = AtomicU64::new(0);
static OFFLOAD_ISM_BYTES: AtomicU64 = AtomicU64::new(0);
static OFFLOAD_SCRIPT_BYTES: AtomicU64 = AtomicU64::new(0);
static OFFLOAD_NAVMESH_BYTES: AtomicU64 = AtomicU64::new(0);
static OFFLOAD_NAVMESH_TILES: AtomicU64 = AtomicU64::new(0);
static NAVMESH_LINKS_SLACK_FREED: AtomicU64 = AtomicU64::new(0);
static TELEMETRY_SKIPPED: AtomicBool = AtomicBool::new(false);
static IS_GEN1: AtomicBool = AtomicBool::new(false);
static BOOT_CLEANUP_DONE: AtomicBool = AtomicBool::new(false);
static POST_STASIS_TRIM_DONE: AtomicBool = AtomicBool::new(false);
static BOOT_DONE_INSTANT: OnceLock<Instant> = OnceLock::new();
/// Exported by gen 1 so hot-swapped generations never re-run one-time boot cleanup / GC.
#[unsafe(no_mangle)]
pub static arkfix_ram_boot_done: AtomicBool = AtomicBool::new(false);

fn shared_ram_boot_done() -> &'static AtomicBool {
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_ram_boot_done".as_ptr()) };
    if !sym.is_null() {
        unsafe { &*(sym as *const AtomicBool) }
    } else {
        &arkfix_ram_boot_done
    }
}

/// Exported by gen 1 so hot-swapped generations share the exact last-seen `SaveWorld` timestamp.
#[unsafe(no_mangle)]
pub static arkfix_last_save_time_bits: AtomicU64 = AtomicU64::new(0);

fn shared_last_save_time_slot() -> &'static AtomicU64 {
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_last_save_time_bits".as_ptr()) };
    if !sym.is_null() {
        unsafe { &*(sym as *const AtomicU64) }
    } else {
        &arkfix_last_save_time_bits
    }
}

static SAVE_TIME_INIT: AtomicBool = AtomicBool::new(false);

fn cas_enabled() -> bool {
    active(BIT_RAM_OPT)
        && malloc_opt::is_cas_free_safe()
        && !std::env::var("ARKFIX_NO_CAS")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

#[inline]
unsafe fn ue_free(ptr: usize) {
    let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    free_fn(ptr);
}

/// Relocates a UE4 `TArray<T>`'s backing buffer into `ArkCas` (`MAP_PRIVATE` file-backed) and sets
/// `Max = Num` so any future append triggers `FMallocAnsi::Realloc` (transparent CoW to heap).
unsafe fn offload_tarray_to_cas(tarray_addr: usize, elem_size: usize, min_bytes: usize) -> u64 {
    if tarray_addr < 0x10000 || elem_size == 0 {
        return 0;
    }
    let data = unsafe { *(tarray_addr as *const usize) };
    let num = unsafe { *((tarray_addr + 8) as *const i32) };
    let max = unsafe { *((tarray_addr + 12) as *const i32) };
    if data < 0x10000 || cas::is_cas_ptr(data) || num <= 0 || max < num || num > 100_000_000 {
        return 0;
    }
    let Some(bytes) = (num as usize).checked_mul(elem_size) else { return 0 };
    if bytes < min_bytes {
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts(data as *const u8, bytes) };
    let Some(cas_ptr) = cas::store_global(slice) else { return 0 };
    unsafe {
        *(tarray_addr as *mut usize) = cas_ptr as usize;
        *((tarray_addr + 12) as *mut i32) = num;
        ue_free(data);
    }
    bytes as u64
}

extern "C" fn hook_anim_seq_serialize(this: usize, ar: usize) {
    let orig: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(ANIM_SEQ_SERIALIZE_ORIG.load(Ordering::Relaxed)) };
    orig(this, ar);
    if !cas_enabled() || this < 0x10000 || ar < 0x10000 {
        return;
    }
    if unsafe { *((ar + ARCHIVE_IS_LOADING) as *const u8) } == 0 {
        return;
    }
    let b1 = unsafe { offload_tarray_to_cas(this + ANIM_COMPRESSED_BYTES, 1, 512) };
    let b2 = unsafe { offload_tarray_to_cas(this + ANIM_COMPRESSED_TRACK_OFFSETS, 4, 512) };
    let b3 = unsafe { offload_tarray_to_cas(this + ANIM_TRACK_TO_SKEL_MAP_OFF, 8, 256) };
    if b1 + b2 + b3 > 0 {
        OFFLOAD_ANIM_BYTES.fetch_add(b1 + b2 + b3, Ordering::Relaxed);
    }
}

extern "C" fn hook_hf_load(this: usize, stream: usize) -> bool {
    let orig: extern "C" fn(usize, usize) -> bool = unsafe { std::mem::transmute(HF_LOAD_ORIG.load(Ordering::Relaxed)) };
    let ok = orig(this, stream);
    if !ok || !cas_enabled() || this < 0x10000 {
        return ok;
    }
    if (unsafe { *((this + HF_FLAGS_OFF) as *const u8) } & 1) == 0 {
        return ok;
    }
    let cols = unsafe { *((this + HF_COLS_OFF) as *const u32) } as usize;
    let rows = unsafe { *((this + HF_ROWS_OFF) as *const u32) } as usize;
    let samples = unsafe { *((this + HF_SAMPLES_OFF) as *const usize) };
    let Some(bytes) = cols.checked_mul(rows).and_then(|n| n.checked_mul(4)) else { return ok };
    if samples < 0x10000 || cas::is_cas_ptr(samples) || bytes < 4096 || bytes > 256 * 1024 * 1024 {
        return ok;
    }
    let slice = unsafe { std::slice::from_raw_parts(samples as *const u8, bytes) };
    if let Some(cas_ptr) = cas::store_global(slice) {
        unsafe {
            *((this + HF_SAMPLES_OFF) as *mut usize) = cas_ptr as usize;
            ue_free(samples);
        }
        OFFLOAD_HF_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
    }
    ok
}

extern "C" fn hook_hism_serialize_tree(this: usize, ar: usize) {
    let orig: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(HISM_SERIALIZE_TREE_ORIG.load(Ordering::Relaxed)) };
    orig(this, ar);
    if !cas_enabled() || this < 0x10000 || ar < 0x10000 {
        return;
    }
    if unsafe { *((ar + ARCHIVE_IS_LOADING) as *const u8) } == 0 {
        return;
    }
    let mut moved = 0u64;
    let cluster_arr = unsafe { *((this + HISM_CLUSTER_TREE_PTR) as *const usize) };
    if cluster_arr >= 0x10000 {
        moved += unsafe { offload_tarray_to_cas(cluster_arr, FCLUSTER_NODE_SIZE, 4096) };
    }
    let octree_arr = unsafe { *((this + HISM_OCTREE_PTR) as *const usize) };
    if octree_arr >= 0x10000 {
        moved += unsafe { offload_tarray_to_cas(octree_arr, FEXPANDED_OCTREE_NODE_SIZE, 4096) };
    }
    if moved > 0 {
        OFFLOAD_HISM_BYTES.fetch_add(moved, Ordering::Relaxed);
    }
}

extern "C" fn hook_ism_serialize(this: usize, ar: usize) {
    let orig: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(ISM_SERIALIZE_ORIG.load(Ordering::Relaxed)) };
    orig(this, ar);
    if !cas_enabled() || this < 0x10000 || ar < 0x10000 {
        return;
    }
    if unsafe { *((ar + ARCHIVE_IS_LOADING) as *const u8) } == 0
        || unsafe { *((ar + ARCHIVE_IS_SAVING) as *const u8) } != 0
    {
        return;
    }
    let moved = unsafe { offload_tarray_to_cas(this + ISM_PER_INSTANCE_DATA, ISM_INSTANCE_ELEM_SIZE, 4096) }
        + unsafe { offload_tarray_to_cas(this + ISM_REORDER_TABLE_BULK, 4, 4096) };
    if moved > 0 {
        OFFLOAD_ISM_BYTES.fetch_add(moved, Ordering::Relaxed);
    }
}

/// Relocates all 12 interior pointers of a `dtMeshTile` from `[old_data, old_data + data_size]`
/// into `[new_data, new_data + data_size]`, updates `tile->data`, and clears `DT_TILE_FREE_DATA`
/// so Detour never calls `dtFree` on an `ArkCas` pointer during teardown or `removeTile`.
pub unsafe fn relocate_dt_tile_pointers(tile_addr: usize, old_data: usize, data_size: usize, new_data: usize) {
    let old_end = old_data.saturating_add(data_size);
    for off in DT_TILE_INTERIOR_PTR_OFFS {
        let p = unsafe { *((tile_addr + off) as *const usize) };
        if p >= old_data && p <= old_end {
            unsafe { *((tile_addr + off) as *mut usize) = new_data + (p - old_data) };
        }
    }
    unsafe {
        *((tile_addr + DT_TILE_DATA_OFF) as *mut usize) = new_data;
        let flags = *((tile_addr + DT_TILE_FLAGS_OFF) as *const i32);
        *((tile_addr + DT_TILE_FLAGS_OFF) as *mut i32) = flags & !DT_TILE_FREE_DATA;
    }
}

extern "C" fn hook_recast_nav_serialize(this: usize, ar: usize) {
    let orig: extern "C" fn(usize, usize) =
        unsafe { std::mem::transmute(RECAST_NAV_SERIALIZE_ORIG.load(Ordering::Relaxed)) };
    orig(this, ar);
    if !cas_enabled() || this < 0x10000 || ar < 0x10000 {
        return;
    }
    if unsafe { *((ar + ARCHIVE_IS_LOADING) as *const u8) } == 0
        || unsafe { *((ar + ARCHIVE_IS_SAVING) as *const u8) } != 0
    {
        return;
    }
    let nav = unsafe { *((this + PIMPL_RECAST_DETOUR_NAVMESH) as *const usize) };
    if nav < 0x10000 {
        return;
    }
    let max_tiles = unsafe { *((nav + DT_NAVMESH_MAX_TILES) as *const i32) };
    let tiles_base = unsafe { *((nav + DT_NAVMESH_TILES_PTR) as *const usize) };
    if tiles_base < 0x10000 || max_tiles <= 0 || max_tiles > 4_000_000 {
        return;
    }
    let dt_alloc_addr = unsafe { *(DT_ALLOC_FUNC_PTR as *const usize) };
    let dt_free_addr = unsafe { *(DT_FREE_FUNC_PTR as *const usize) };
    if dt_free_addr < 0x10000 {
        return;
    }
    let dt_free: extern "C" fn(usize) = unsafe { std::mem::transmute(dt_free_addr) };
    let dt_alloc_opt: Option<extern "C" fn(usize, i32) -> usize> = if dt_alloc_addr >= 0x10000 {
        Some(unsafe { std::mem::transmute(dt_alloc_addr) })
    } else {
        None
    };

    let mut tile_meta: Vec<(usize, usize, usize)> = Vec::new();
    let mut slices: Vec<&[u8]> = Vec::new();
    let mut links_freed = 0u64;
    for idx in 0..(max_tiles as usize) {
        let t = tiles_base + idx * DT_MESH_TILE_SIZE;
        let data = unsafe { *((t + DT_TILE_DATA_OFF) as *const usize) };
        let data_size = unsafe { *((t + DT_TILE_DATA_SIZE_OFF) as *const i32) };
        let flags = unsafe { *((t + DT_TILE_FLAGS_OFF) as *const i32) };
        if data >= 0x10000
            && !cas::is_cas_ptr(data)
            && data_size >= 256
            && data_size <= 64 * 1024 * 1024
            && (flags & DT_TILE_FREE_DATA) != 0
        {
            let sz = data_size as usize;
            tile_meta.push((t, data, sz));
            slices.push(unsafe { std::slice::from_raw_parts(data as *const u8, sz) });
        }
        // Wave 6: shrink over-allocated 32-element (512 B) `dtChunkArray` dynamicLinksO/C chunks to exact `size`.
        if let Some(dt_alloc) = dt_alloc_opt {
            for arr_off in [DT_TILE_DYN_LINKS_O_OFF, DT_TILE_DYN_LINKS_C_OFF] {
                let l_data = unsafe { *((t + arr_off) as *const usize) };
                let l_size = unsafe { *((t + arr_off + 8) as *const i32) };
                let l_cap = unsafe { *((t + arr_off + 12) as *const i32) };
                if l_data >= 0x10000 && !cas::is_cas_ptr(l_data) && l_size >= 0 && l_cap > l_size && l_cap <= 1_000_000 {
                    let slack = (l_cap - l_size) as u64 * (DT_LINK_STRIDE as u64);
                    if l_size == 0 {
                        dt_free(l_data);
                        unsafe {
                            *((t + arr_off) as *mut usize) = 0;
                            *((t + arr_off + 12) as *mut i32) = 0;
                        }
                        links_freed += slack;
                    } else if slack >= 64 {
                        let new_bytes = (l_size as usize) * DT_LINK_STRIDE;
                        let new_p = dt_alloc(new_bytes, 0);
                        if new_p >= 0x10000 {
                            unsafe {
                                std::ptr::copy_nonoverlapping(l_data as *const u8, new_p as *mut u8, new_bytes);
                                dt_free(l_data);
                                *((t + arr_off) as *mut usize) = new_p;
                                *((t + arr_off + 12) as *mut i32) = l_size;
                            }
                            links_freed += slack;
                        }
                    }
                }
            }
        }
    }
    if links_freed > 0 {
        NAVMESH_LINKS_SLACK_FREED.fetch_add(links_freed, Ordering::Relaxed);
    }
    if slices.is_empty() {
        return;
    }
    let t0 = Instant::now();
    let Some(cas_ptrs) = cas::store_batch_global(&slices, 16) else {
        return;
    };
    let mut moved_bytes = 0u64;
    let mut moved_tiles = 0u64;
    for ((t, old_data, sz), maybe_ptr) in tile_meta.into_iter().zip(cas_ptrs.into_iter()) {
        if let Some(cas_ptr) = maybe_ptr {
            unsafe {
                relocate_dt_tile_pointers(t, old_data, sz, cas_ptr as usize);
                dt_free(old_data);
            }
            moved_bytes += sz as u64;
            moved_tiles += 1;
        }
    }
    if moved_bytes > 0 {
        OFFLOAD_NAVMESH_BYTES.fetch_add(moved_bytes, Ordering::Relaxed);
        OFFLOAD_NAVMESH_TILES.fetch_add(moved_tiles, Ordering::Relaxed);
        cas::drop_cold_pages_global();
        eprintln!(
            "arkfix: ram/navmesh offloaded {} Detour tiles ({:.1} MB) to ArkCas + shrank {:.1} MB link chunks in {:.0} ms",
            moved_tiles,
            mb(moved_bytes),
            mb(links_freed),
            t0.elapsed().as_secs_f64() * 1000.0,
        );
    }
}

/// Exact PhysX 3.4 `Gu::ConvexMesh::load` (`0x3c2ef20..0x3c2ef94`) hull data allocation size.
pub fn convex_hull_data_size(nb_verts: u8, nb_polys: u8, nb_edges_raw: u16, nb_indices: u32) -> usize {
    let nb_edges = (nb_edges_raw & 0x7fff) as usize;
    let has_edge8 = (nb_edges_raw & 0x8000) != 0;
    let raw = (nb_polys as usize) * 20
        + (nb_verts as usize) * 15
        + (nb_indices as usize)
        + nb_edges * 2
        + if has_edge8 { nb_edges * 4 } else { 0 };
    (raw + 3) & !3
}

/// Offloads a single heap buffer pointer field at `field_addr` into `ArkCas` (if >= `min_bytes`).
unsafe fn offload_raw_buf_to_cas(field_addr: usize, bytes: usize, min_bytes: usize) -> u64 {
    if field_addr < 0x10000 || bytes < min_bytes || bytes > 256 * 1024 * 1024 {
        return 0;
    }
    let ptr = unsafe { *(field_addr as *const usize) };
    if ptr < 0x10000 || cas::is_cas_ptr(ptr) {
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, bytes) };
    let Some(cas_ptr) = cas::store_global(slice) else { return 0 };
    unsafe {
        *(field_addr as *mut usize) = cas_ptr as usize;
        ue_free(ptr);
    }
    bytes as u64
}

extern "C" fn hook_rtree_load(this: usize, stream: usize, version: u32) -> bool {
    let orig: extern "C" fn(usize, usize, u32) -> bool = unsafe { std::mem::transmute(RTREE_LOAD_ORIG.load(Ordering::Relaxed)) };
    let ok = orig(this, stream, version);
    if !ok || !cas_enabled() || this < 0x10000 {
        return ok;
    }
    let flags = unsafe { *((this + RTREE_FLAGS_OFF) as *const u32) };
    if (flags & RTREE_FLAG_USER_ALLOCATED) != 0 {
        return ok;
    }
    let total_pages = unsafe { *((this + RTREE_TOTAL_PAGES_OFF) as *const u32) } as usize;
    let pages_ptr = unsafe { *((this + RTREE_PAGES_OFF) as *const usize) };
    let Some(bytes) = total_pages.checked_mul(RTREE_PAGE_STRIDE) else { return ok };
    if pages_ptr < 0x10000 || cas::is_cas_ptr(pages_ptr) || bytes < 512 || bytes > 256 * 1024 * 1024 {
        return ok;
    }
    // PhysX aligns `mPages` to 128 bytes and stores `(aligned - raw)` at `[mPages - 8]`.
    let raw_delta = unsafe { *((pages_ptr - 8) as *const usize) };
    if raw_delta == 0 || raw_delta > 0x100 || pages_ptr <= raw_delta {
        return ok;
    }
    let raw_alloc = pages_ptr - raw_delta;
    let slice = unsafe { std::slice::from_raw_parts(pages_ptr as *const u8, bytes) };
    if let Some(cas_ptr) = cas::store_aligned_global(slice, 128) {
        unsafe {
            *((this + RTREE_PAGES_OFF) as *mut usize) = cas_ptr as usize;
            *((this + RTREE_FLAGS_OFF) as *mut u32) = flags | RTREE_FLAG_USER_ALLOCATED;
            ue_free(raw_alloc);
        }
        OFFLOAD_RTREE_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
    }
    ok
}

extern "C" fn hook_create_triangle_mesh(factory: usize, data: usize) -> usize {
    let orig: extern "C" fn(usize, usize) -> usize = unsafe { std::mem::transmute(CREATE_TM_ORIG.load(Ordering::Relaxed)) };
    let tm = orig(factory, data);
    if tm < 0x10000 || !cas_enabled() {
        return tm;
    }
    if (unsafe { *((tm + TM_BASE_FLAGS_OFF) as *const u8) } & 1) == 0 {
        return tm;
    }
    let nb_verts = unsafe { *((tm + TM_NB_VERTICES_OFF) as *const u32) } as usize;
    let nb_tris = unsafe { *((tm + TM_NB_TRIANGLES_OFF) as *const u32) } as usize;
    if nb_verts == 0 || nb_tris == 0 || nb_verts > 10_000_000 || nb_tris > 10_000_000 {
        return tm;
    }
    let flags = unsafe { *((tm + TM_MESH_FLAGS_OFF) as *const u8) };
    let idx_stride = if (flags & TM_FLAG_16BIT_INDICES) != 0 { 6 } else { 12 };
    let mut moved = 0u64;
    // PhysX allocates `(nb_verts + 1) * 12` bytes for SIMD 16-byte over-read safety on the final vertex.
    if let Some(vbytes) = nb_verts.checked_add(1).and_then(|n| n.checked_mul(12)) {
        moved += unsafe { offload_raw_buf_to_cas(tm + TM_VERTICES_OFF, vbytes, 512) };
    }
    if let Some(tbytes) = nb_tris.checked_mul(idx_stride) {
        moved += unsafe { offload_raw_buf_to_cas(tm + TM_TRIANGLES_OFF, tbytes, 512) };
    }
    moved += unsafe { offload_raw_buf_to_cas(tm + TM_EXTRA_TRIG_OFF, nb_tris, 512) };
    if let Some(mbytes) = nb_tris.checked_mul(2) {
        moved += unsafe { offload_raw_buf_to_cas(tm + TM_MATERIAL_INDICES_OFF, mbytes, 512) };
    }
    if let Some(rbytes) = nb_tris.checked_mul(4) {
        moved += unsafe { offload_raw_buf_to_cas(tm + TM_FACE_REMAP_OFF, rbytes, 512) };
    }
    if let Some(abytes) = nb_tris.checked_mul(12) {
        moved += unsafe { offload_raw_buf_to_cas(tm + TM_ADJACENCIES_OFF, abytes, 512) };
    }
    if moved > 0 {
        OFFLOAD_TRIMESH_BYTES.fetch_add(moved, Ordering::Relaxed);
    }
    tm
}

extern "C" fn hook_convex_mesh_load(this: usize, stream: usize) -> bool {
    let orig: extern "C" fn(usize, usize) -> bool = unsafe { std::mem::transmute(CONVEX_LOAD_ORIG.load(Ordering::Relaxed)) };
    let ok = orig(this, stream);
    if !ok || !cas_enabled() || this < 0x10000 {
        return ok;
    }
    if (unsafe { *((this + CM_BASE_FLAGS_OFF) as *const u8) } & 1) == 0 {
        return ok;
    }
    let nb_verts = unsafe { *((this + CM_NB_VERTS_OFF) as *const u8) };
    let nb_polys = unsafe { *((this + CM_NB_POLYS_OFF) as *const u8) };
    let nb_edges_raw = unsafe { *((this + CM_NB_EDGES_RAW_OFF) as *const u16) };
    let nb_indices = unsafe { *((this + CM_NB_INDICES_OFF) as *const u32) };
    let bytes = convex_hull_data_size(nb_verts, nb_polys, nb_edges_raw, nb_indices);
    let moved = unsafe { offload_raw_buf_to_cas(this + CM_HULL_DATA_OFF, bytes, 512) };
    if moved > 0 {
        OFFLOAD_CONVEX_BYTES.fetch_add(moved, Ordering::Relaxed);
    }
    ok
}

extern "C" fn hook_telemetry_startup(this: usize) {
    if active(BIT_RAM_OPT) {
        let wants_tm = std::fs::read("/proc/self/cmdline")
            .ok()
            .is_some_and(|b| b.windows(12).any(|w| w.eq_ignore_ascii_case(b"-tmserverip=")));
        if !wants_tm {
            TELEMETRY_SKIPPED.store(true, Ordering::Relaxed);
            eprintln!("arkfix: ram/telemetry skipped unused 8 MB RAD Telemetry buffer");
            return;
        }
    }
    let orig: extern "C" fn(usize) = unsafe { std::mem::transmute(TELEMETRY_STARTUP_ORIG.load(Ordering::Relaxed)) };
    orig(this);
}

/// Installs permanent gen-1 allocator replacement before `GMalloc` exists.
pub(crate) fn init_gen1() {
    IS_GEN1.store(true, Ordering::Release);
    malloc_opt::install_once_at_boot();
}

pub(crate) fn activate() -> u32 {
    let mut ok = 0u32;
    match cold::install_gc_gate() {
        Ok(()) => {
            ok += 1;
            eprintln!("arkfix: UWorld::Tick prefaults new joins before the scheduled GC check");
        }
        Err(e) => eprintln!("arkfix: skipped the scheduled GC join guard: {e}"),
    }
    let specs: &[(&str, usize, &[u8], usize, &AtomicUsize)] = &[
        (
            "UAnimSequence::Serialize offloads CompressedByteStream+Tracks to ArkCas",
            ANIM_SEQ_SERIALIZE_ADDR,
            ANIM_SEQ_SERIALIZE_PROLOGUE,
            hook_anim_seq_serialize as *const () as usize,
            &ANIM_SEQ_SERIALIZE_ORIG,
        ),
        (
            "physx::Gu::HeightField::load offloads heightfield samples to ArkCas",
            HF_LOAD_ADDR,
            HF_LOAD_PROLOGUE,
            hook_hf_load as *const () as usize,
            &HF_LOAD_ORIG,
        ),
        (
            "physx::Gu::RTree::load offloads 128B-aligned RTree pages to ArkCas",
            RTREE_LOAD_ADDR,
            RTREE_LOAD_PROLOGUE,
            hook_rtree_load as *const () as usize,
            &RTREE_LOAD_ORIG,
        ),
        (
            "physx::GuMeshFactory::createTriangleMesh offloads mesh buffers to ArkCas",
            CREATE_TM_ADDR,
            CREATE_TM_PROLOGUE,
            hook_create_triangle_mesh as *const () as usize,
            &CREATE_TM_ORIG,
        ),
        (
            "physx::Gu::ConvexMesh::load offloads convex hull buffers to ArkCas",
            CONVEX_LOAD_ADDR,
            CONVEX_LOAD_PROLOGUE,
            hook_convex_mesh_load as *const () as usize,
            &CONVEX_LOAD_ORIG,
        ),
        (
            "UHierarchicalInstancedStaticMeshComponent::SerializeTree offloads Octree/ClusterTree to ArkCas",
            HISM_SERIALIZE_TREE_ADDR,
            HISM_SERIALIZE_TREE_PROLOGUE,
            hook_hism_serialize_tree as *const () as usize,
            &HISM_SERIALIZE_TREE_ORIG,
        ),
        (
            "UInstancedStaticMeshComponent::Serialize offloads PerInstanceSMData to ArkCas",
            ISM_SERIALIZE_ADDR,
            ISM_SERIALIZE_PROLOGUE,
            hook_ism_serialize as *const () as usize,
            &ISM_SERIALIZE_ORIG,
        ),
        (
            "FPImplRecastNavMesh::Serialize offloads Detour NavMesh tiles to ArkCas",
            RECAST_NAV_SERIALIZE_ADDR,
            RECAST_NAV_SERIALIZE_PROLOGUE,
            hook_recast_nav_serialize as *const () as usize,
            &RECAST_NAV_SERIALIZE_ORIG,
        ),
        (
            "FTelemetryModule::StartupModule skips unused 8 MB RAD Telemetry buffer",
            TELEMETRY_STARTUP_ADDR,
            TELEMETRY_STARTUP_PROLOGUE,
            hook_telemetry_startup as *const () as usize,
            &TELEMETRY_STARTUP_ORIG,
        ),
    ];
    for &(name, addr, prologue, replacement, orig) in specs {
        match unsafe { attach_hook(addr, &Prologue(prologue), replacement, orig) } {
            Ok(()) => {
                ok += 1;
                eprintln!("arkfix: {name}");
            }
            Err(e) => eprintln!("arkfix: skipped \"{name}\": {e}"),
        }
    }
    ok += trim::activate();
    ok += foliage::activate();
    ok += ism_physx::activate();
    ok += dino_dehydrate::activate();
    ok
}

pub(crate) fn deactivate() {
    cold::shutdown();
    dino_dehydrate::deactivate();
    trim::deactivate();
    if let Some(m) = RAM_RT.get()
        && let Ok(mut rt) = m.try_lock()
    {
        rt.watcher = None;
    }
}

/// Called once on the first live `GameMode::Tick` after boot finishes.
pub(crate) fn on_boot_complete(gm: usize) {
    if BOOT_CLEANUP_DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    if !IS_GEN1.load(Ordering::Acquire) || shared_ram_boot_done().swap(true, Ordering::AcqRel) {
        // Hot-swapped generation into an already-booted server: skip boot sweep/GC so we don't
        // fault cold pages back out of zswap or stall the game thread; keep SaveWorld reclaim active.
        dino_dehydrate::mark_boot_ready();
        POST_STASIS_TRIM_DONE.store(true, Ordering::Release);
        if active(BIT_RAM_OPT) {
            cold::ensure_steady_state_worker();
        }
        eprintln!("arkfix: ram hotswap active (skipped boot-time full UObject walk/GC; steady-state reclaim worker armed)");
        return;
    }
    let _ = BOOT_DONE_INSTANT.set(Instant::now());
    if cas_enabled() {
        let script_moved = unsafe { offload_all_struct_scripts() };
        OFFLOAD_SCRIPT_BYTES.fetch_add(script_moved, Ordering::Relaxed);
        cas::drop_cold_pages_global();
    }
    let mut anims_cleared = 0u64;
    let mut ov_freed = 0u64;
    let mut mat_freed = 0u64;
    let mut linker_freed = 0u64;
    let mut zone_freed = 0u64;
    let mut hash_freed = 0u64;
    let mut spawn_log_freed = 0u64;
    let mut psc_destroyed = 0u64;
    let mut audio_destroyed = 0u64;
    let mut snap_freed = 0u64;
    let mut cdo_arr_freed = 0u64;
    let mut dinos_swept = 0u64;
    dino_dehydrate::mark_boot_ready();
    if active(BIT_RAM_OPT) {
        let (ds, _dr) = unsafe { dino_dehydrate::sweep_stasised_wild_dinos(gm) };
        dinos_swept = ds;
        let (_ov_c, ov_b) = unsafe { trim::shrink_all_overlapping_infos() };
        ov_freed = ov_b;
        let (_mat_c, mat_b) = unsafe { trim::trim_material_expression_editor_buffers() };
        mat_freed = mat_b;
        spawn_log_freed = unsafe { trim::drain_spawn_actor_debug_log() };
        linker_freed = unsafe { trim::shrink_gobj_linker_array() };
        let (_zc, zb) = unsafe { trim::shrink_npc_zone_floor_arrays() };
        zone_freed = zb;
        let (_sc, sb) = unsafe { trim::trim_non_cdo_snapshot_poses() };
        snap_freed = sb;
        let (_cc, cb) = unsafe { trim::dedup_cdo_identical_dino_arrays() };
        cdo_arr_freed = cb;
        let (pn, an) = unsafe { trim::destroy_dead_headless_visual_components() };
        psc_destroyed = pn;
        audio_destroyed = an;
        anims_cleared = unsafe { trim::trim_all_stasised_wild_dino_anims() };
        if anims_cleared == 0 || psc_destroyed + audio_destroyed > 0 {
            unsafe { trim::collect_garbage_full() };
        }
        let (_hc, hb) = unsafe { trim::shrink_uobject_hash_tables() };
        hash_freed = hb;
        purge_jemalloc_arenas();
    }
    // Switch game thread to the dedicated hot arena AFTER all boot trims/GC finish so cold boot
    // buffers stay strictly inside the cold boot arena and never pollute hot working-set pages.
    let hot_arena = if active(BIT_RAM_OPT) { cold::switch_thread_to_hot_arena() } else { None };
    let cs = cas::stats();
    let fs = foliage::stats();
    let ip = ism_physx::stats();
    let dd = dino_dehydrate::stats();
    let (px_statics, px_dynamics) = unsafe { ism_physx::game_world_px_actor_counts() };
    eprintln!(
        "arkfix: ram boot summary: zero_hdr={} hot_arena={:?} telemetry_skip={} anims_trimmed={} ov_slack_freed={:.1}M mat_expr_freed={:.1}M ism_resp_freed={:.1}M nav_links_freed={:.1}M linker_slack={:.1}M zone_freed={:.1}M hash_slack={:.1}M spawn_log_freed={:.1}M wave7b(psc_del={} audio_del={} snap_freed={:.1}M cdo_arr_freed={:.1}M) wave9_dino(swept={} stasis={} rej={} hdr_dedup={:.1}M ms={}) foliage(lazy_isms={} octree_isms={} deferred={} mat={} grid={}) ism_physx(isms={} pure={} mixed={} deferred={} solid={} det={} bvh={} grid={} px_static={} px_dyn={}) cas(anim={:.1}M hf={:.1}M tri={:.1}M rtree={:.1}M cvx={:.1}M hism={:.1}M ism={:.1}M nav={:.1}M/{}t script={:.1}M total={:.1}M hits={}/{} file={:.1}M)",
        malloc_opt::is_cas_free_safe(),
        hot_arena,
        TELEMETRY_SKIPPED.load(Ordering::Relaxed),
        anims_cleared,
        mb(ov_freed),
        mb(mat_freed),
        mb(ip.resp_freed_bytes),
        mb(NAVMESH_LINKS_SLACK_FREED.load(Ordering::Relaxed)),
        mb(linker_freed),
        mb(zone_freed),
        mb(hash_freed),
        mb(spawn_log_freed),
        psc_destroyed,
        audio_destroyed,
        mb(snap_freed),
        mb(cdo_arr_freed),
        dinos_swept,
        dd.stasis_hibernated,
        dd.rejected,
        mb(dd.header_dedup_saved_bytes),
        dd.last_sweep_ms,
        fs.lazy_isms,
        fs.octree_isms,
        fs.deferred_instances,
        fs.materialized_instances,
        fs.grid_cells,
        ip.isms_registered,
        ip.isms_pure,
        ip.isms_mixed,
        ip.deferred_bodies,
        ip.solid_bodies,
        ip.detached_materialized,
        ip.bvh_nodes,
        ip.grid_cells,
        px_statics,
        px_dynamics,
        mb(OFFLOAD_ANIM_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_HF_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_TRIMESH_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_RTREE_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_CONVEX_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_HISM_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_ISM_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_NAVMESH_BYTES.load(Ordering::Relaxed)),
        OFFLOAD_NAVMESH_TILES.load(Ordering::Relaxed),
        mb(OFFLOAD_SCRIPT_BYTES.load(Ordering::Relaxed)),
        mb(cs.offloaded_bytes),
        cs.hits,
        cs.calls,
        mb(cs.file_bytes),
    );
}

unsafe fn offload_all_struct_scripts() -> u64 {
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return 0;
    }
    let mut is_script_cls: HashMap<usize, bool> = HashMap::with_capacity(256);
    let mut moved = 0u64;
    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                if cls >= 0x10000 {
                    let yes = *is_script_cls.entry(cls).or_insert_with(|| {
                        let name_idx = unsafe { *((cls + OBJ_NAME) as *const i32) };
                        matches!(
                            fname_name(name_idx).as_deref(),
                            Some("Class" | "BlueprintGeneratedClass" | "Function" | "ScriptStruct" | "Struct")
                        )
                    });
                    if yes {
                        moved += unsafe { offload_tarray_to_cas(obj + STRUCT_SCRIPT, 1, 512) };
                    }
                }
            }
        }
        i += 1;
    }
    moved
}

/// Flushes thread cache and purges dirty/muzzy pages across all jemalloc arenas (`MALLCTL_ARENAS_ALL = 4096`).
pub fn purge_jemalloc_arenas() {
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mallctl".as_ptr()) };
    if sym.is_null() {
        return;
    }
    let mallctl: MallctlFn = unsafe { std::mem::transmute(sym) };
    unsafe {
        let _ = mallctl(c"thread.tcache.flush".as_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0);
        let _ = mallctl(c"arena.4096.purge".as_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0);
        let _ = mallctl(c"arena.4096.decay".as_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0);
    }
}

// ---------------------------------------------------------------------------
// On-demand RAM audit (`ram-audit.req` -> `ram-audit.txt` / `.json` / `.jeprof`)
// ---------------------------------------------------------------------------

struct RamRuntime {
    state_dir: Option<PathBuf>,
    watcher: Option<DirWatch>,
    last_poll: Instant,
}

static RAM_RT: OnceLock<Mutex<RamRuntime>> = OnceLock::new();

fn ram_rt() -> &'static Mutex<RamRuntime> {
    RAM_RT.get_or_init(|| {
        Mutex::new(RamRuntime {
            state_dir: None,
            watcher: None,
            last_poll: Instant::now() - Duration::from_secs(10),
        })
    })
}

/// Called once per server tick from `game_mode_tick`; zero-cost when idle (`inotify` throttled to 100 ms).
pub(crate) fn on_tick(gm: usize) {
    // Hot-swap safety: if this generation was hot-swapped into an already-booted server,
    // `on_boot_complete` already ran in gen 1, so enable post-SaveWorld/reload re-reclaim right away.
    if BOOT_DONE_INSTANT.get().is_none() && !POST_STASIS_TRIM_DONE.load(Ordering::Relaxed) {
        dino_dehydrate::mark_boot_ready();
        POST_STASIS_TRIM_DONE.store(true, Ordering::Release);
    }

    // Event-driven SaveWorld completion detection: `AShooterGameMode::SaveWorld` (0xe64830) updates
    // `[gm + 0xbc0]` (`GetRealTimeSeconds`) on every RCON, cheat, autosave, and handover save.
    // On the first tick after SaveWorld returns, schedule a debounced, zero-hitch re-reclaim pass
    // (+3 s settle, +8 s live-tick observe, 2 MiB micro-batched MADV_PAGEOUT -> done ~14–16 s post-save).
    if active(BIT_RAM_OPT) && gm >= 0x10000 {
        cold::observe_gc_without_gate();
        let save_t = unsafe { *((gm + GAMEMODE_LAST_SAVE_TIME) as *const f64) };
        let bits = save_t.to_bits();
        let slot = shared_last_save_time_slot();
        if !SAVE_TIME_INIT.swap(true, Ordering::AcqRel) {
            let prev = slot.load(Ordering::Acquire);
            if prev == 0 {
                slot.store(bits, Ordering::Release);
            } else if save_t > 0.0 && bits != prev {
                slot.store(bits, Ordering::Release);
                if POST_STASIS_TRIM_DONE.load(Ordering::Relaxed) {
                    eprintln!("arkfix: ram/cold detected SaveWorld completion (t={save_t:.1}s); scheduling zero-drift re-reclaim");
                    cold::notify_reclaim_needed(cold::ReclaimReason::SaveWorld, 3, 5);
                }
            }
        } else if save_t > 0.0 && bits != slot.load(Ordering::Acquire) {
            slot.store(bits, Ordering::Release);
            if POST_STASIS_TRIM_DONE.load(Ordering::Relaxed) {
                eprintln!("arkfix: ram/cold detected SaveWorld completion (t={save_t:.1}s); scheduling zero-drift re-reclaim");
                cold::notify_reclaim_needed(cold::ReclaimReason::SaveWorld, 3, 5);
            }
        }
    }

    // One-shot +25 s post-stasis trim: catches wild dinos that entered stasis after LoadWorld
    // finished, shrinks any late overlap slack, purges jemalloc, and kicks off background cold reclaim.
    if !POST_STASIS_TRIM_DONE.load(Ordering::Relaxed)
        && active(BIT_RAM_OPT)
        && let Some(t0) = BOOT_DONE_INSTANT.get()
        && t0.elapsed() >= Duration::from_secs(25)
        && !POST_STASIS_TRIM_DONE.swap(true, Ordering::AcqRel)
    {
        let (ds, _dr) = unsafe { dino_dehydrate::sweep_stasised_wild_dinos(gm) };
        let (_ov_c, ov_b) = unsafe { trim::shrink_all_overlapping_infos() };
        let (pn, an) = unsafe { trim::destroy_dead_headless_visual_components() };
        let anims = unsafe { trim::trim_all_stasised_wild_dino_anims() };
        let (total_trimmed, _) = trim::stats();
        if (anims == 0 && total_trimmed > 0) || pn + an > 0 || ds > 0 {
            unsafe { trim::collect_garbage_full() };
        }
        let (_hc, hb) = unsafe { trim::shrink_uobject_hash_tables() };
        cas::drop_cold_pages_global();
        purge_jemalloc_arenas();
        eprintln!(
            "arkfix: ram post-stasis trim: dinos_swept={ds} anims_trimmed={anims} (total={total_trimmed}) ov_slack_freed={:.1}M hash_slack_freed={:.1}M; scheduling cold reclaim (+5s clear, +15s observe)",
            mb(ov_b),
            mb(hb),
        );
        cold::schedule_post_boot_reclaim(5, 15);
    }

    let Ok(mut rt) = ram_rt().try_lock() else { return };
    if rt.state_dir.is_none() {
        rt.state_dir = resolve_state_dir();
        if let Some(ref d) = rt.state_dir {
            rt.watcher = Some(DirWatch::new(d));
        }
    }
    let Some(dir) = rt.state_dir.clone() else { return };
    let now = Instant::now();
    let rt_ref = &mut *rt;
    let (check_audit, livemods_reloaded) = match rt_ref.watcher {
        Some(ref mut w) if !w.needs_polling() => {
            if now.duration_since(rt_ref.last_poll) >= Duration::from_millis(100) {
                rt_ref.last_poll = now;
                let ch = w.drain();
                (ch.has(RAM_AUDIT_REQ), ch.has(LIVEMODS_LOADED_JSON))
            } else {
                (false, false)
            }
        }
        _ => {
            if now.duration_since(rt_ref.last_poll) >= Duration::from_millis(500) {
                rt_ref.last_poll = now;
                (true, false)
            } else {
                (false, false)
            }
        }
    };
    if livemods_reloaded && active(BIT_RAM_OPT) && POST_STASIS_TRIM_DONE.load(Ordering::Relaxed) {
        eprintln!("arkfix: ram/cold detected livemods reload; scheduling zero-drift re-reclaim");
        cold::notify_reclaim_needed(cold::ReclaimReason::LivemodsReload, 4, 8);
    }
    if !check_audit {
        return;
    }
    let req = dir.join(RAM_AUDIT_REQ);
    if !req.exists() {
        return;
    }
    let body = std::fs::read_to_string(&req).unwrap_or_default();
    let _ = std::fs::remove_file(&req);
    drop(rt);
    run_audit(&dir, body.trim());
}

#[derive(Default, Debug, Clone)]
pub struct SmapsRollup {
    pub rss_kb: u64,
    pub pss_kb: u64,
    pub shared_clean_kb: u64,
    pub shared_dirty_kb: u64,
    pub private_clean_kb: u64,
    pub private_dirty_kb: u64,
    pub referenced_kb: u64,
    pub anonymous_kb: u64,
    pub swap_kb: u64,
    pub swap_pss_kb: u64,
}

pub fn parse_smaps_rollup(text: &str) -> SmapsRollup {
    let mut out = SmapsRollup::default();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(val) = parts.next().and_then(|v| v.parse::<u64>().ok()) else { continue };
        match key {
            "Rss:" => out.rss_kb = val,
            "Pss:" => out.pss_kb = val,
            "Shared_Clean:" => out.shared_clean_kb = val,
            "Shared_Dirty:" => out.shared_dirty_kb = val,
            "Private_Clean:" => out.private_clean_kb = val,
            "Private_Dirty:" => out.private_dirty_kb = val,
            "Referenced:" => out.referenced_kb = val,
            "Anonymous:" => out.anonymous_kb = val,
            "Swap:" => out.swap_kb = val,
            "SwapPss:" => out.swap_pss_kb = val,
            _ => {}
        }
    }
    out
}

#[derive(Default, Debug, Clone)]
struct JemallocStats {
    available: bool,
    allocated: u64,
    active: u64,
    metadata: u64,
    resident: u64,
    mapped: u64,
    retained: u64,
    narenas: u32,
    prof_enabled: bool,
    prof_dumped: bool,
}

type MallctlFn = unsafe extern "C" fn(*const c_char, *mut c_void, *mut usize, *mut c_void, usize) -> c_int;

fn read_jemalloc_stats(jeprof_path: Option<&PathBuf>) -> JemallocStats {
    let mut st = JemallocStats::default();
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mallctl".as_ptr()) };
    if sym.is_null() {
        return st;
    }
    st.available = true;
    let mallctl: MallctlFn = unsafe { std::mem::transmute(sym) };

    let mut epoch: u64 = 1;
    let mut esz = std::mem::size_of::<u64>();
    let _ = unsafe {
        mallctl(
            c"epoch".as_ptr(),
            &mut epoch as *mut u64 as *mut c_void,
            &mut esz,
            &mut epoch as *mut u64 as *mut c_void,
            std::mem::size_of::<u64>(),
        )
    };

    let read_usize = |name: &CStr| -> u64 {
        let mut val: usize = 0;
        let mut sz = std::mem::size_of::<usize>();
        let rc = unsafe { mallctl(name.as_ptr(), &mut val as *mut usize as *mut c_void, &mut sz, std::ptr::null_mut(), 0) };
        if rc == 0 { val as u64 } else { 0 }
    };
    let read_u32 = |name: &CStr| -> u32 {
        let mut val: u32 = 0;
        let mut sz = std::mem::size_of::<u32>();
        let rc = unsafe { mallctl(name.as_ptr(), &mut val as *mut u32 as *mut c_void, &mut sz, std::ptr::null_mut(), 0) };
        if rc == 0 { val } else { 0 }
    };
    let read_bool = |name: &CStr| -> bool {
        let mut val: bool = false;
        let mut sz = std::mem::size_of::<bool>();
        let rc = unsafe { mallctl(name.as_ptr(), &mut val as *mut bool as *mut c_void, &mut sz, std::ptr::null_mut(), 0) };
        rc == 0 && val
    };

    st.allocated = read_usize(c"stats.allocated");
    st.active = read_usize(c"stats.active");
    st.metadata = read_usize(c"stats.metadata");
    st.resident = read_usize(c"stats.resident");
    st.mapped = read_usize(c"stats.mapped");
    st.retained = read_usize(c"stats.retained");
    st.narenas = read_u32(c"arenas.narenas");
    st.prof_enabled = read_bool(c"opt.prof");

    if st.prof_enabled
        && let Some(p) = jeprof_path
        && let Ok(cpath) = CString::new(p.as_os_str().as_encoded_bytes())
    {
        let mut ptr = cpath.as_ptr();
        let rc = unsafe {
            mallctl(
                c"prof.dump".as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ptr as *mut *const c_char as *mut c_void,
                std::mem::size_of::<*const c_char>(),
            )
        };
        st.prof_dumped = rc == 0;
    }
    st
}

#[derive(Default)]
struct ClassMem {
    name: String,
    count: u64,
    prop_size: u32,
    shallow_bytes: u64,
}

#[derive(Default)]
struct SubsystemSummary {
    total_slots: i32,
    live_objects: u64,
    pending_kill_objects: u64,
    total_shallow_bytes: u64,
    anim_count: u64,
    anim_compressed_bytes: u64,
    anim_compressed_cap_bytes: u64,
    anim_track_offsets_bytes: u64,
    body_setup_count: u64,
    body_setup_with_trimesh: u64,
    body_setup_with_trimesh_negx: u64,
    body_setup_has_cooked: u64,
    linker_count: u64,
    linker_export_bytes: u64,
    linker_import_bytes: u64,
    linker_depends_bytes: u64,
    script_owner_count: u64,
    script_bytecode_bytes: u64,
    fname_chunks: u64,
    fname_entries: u64,
    fname_bytes_est: u64,
    ism_comps: u64,
    ism_instances: u64,
    ism_bodies: u64,
    ism_bodies_nocoll: u64,
    ism_bodies_resp_bytes: u64,
    ism_attached: u64,
    linker_arr_num: i32,
    linker_arr_max: i32,
    psc_total: u64,
    psc_unregistered: u64,
    psc_replicated: u64,
    psc_cdo_arch: u64,
    psc_shallow_bytes: u64,
    audio_total: u64,
    audio_unregistered: u64,
    audio_shallow_bytes: u64,
}

unsafe fn walk_fname_pool() -> (u64, u64, u64) {
    let table = unsafe { *(NAMES_PTR as *const *const *const usize) };
    if table.is_null() {
        return (0, 0, 0);
    }
    let mut chunks = 0u64;
    let mut entries = 0u64;
    let mut bytes = 0u64;
    for ci in 0..256usize {
        let chunk = unsafe { *table.add(ci) };
        if chunk.is_null() {
            continue;
        }
        chunks += 1;
        bytes += 16_384 * 8;
        for ei in 0..16_384usize {
            let entry = unsafe { *chunk.add(ei) };
            if entry == 0 {
                continue;
            }
            entries += 1;
            let wide = (unsafe { *(entry as *const i32) } & 1) != 0;
            let mut len = 0usize;
            if wide {
                let p = (entry + 0x10) as *const u32;
                while len < 1024 && unsafe { *p.add(len) } != 0 {
                    len += 1;
                }
                bytes += 0x10 + (len as u64 + 1) * 4;
            } else {
                let p = (entry + 0x10) as *const u8;
                while len < 1024 && unsafe { *p.add(len) } != 0 {
                    len += 1;
                }
                bytes += 0x10 + (len as u64 + 1);
            }
        }
    }
    (chunks, entries, bytes)
}

#[inline]
unsafe fn read_tarray_len_cap(addr: usize) -> (u64, u64) {
    let data = unsafe { *(addr as *const usize) };
    let num = unsafe { *((addr + 8) as *const i32) };
    let max = unsafe { *((addr + 12) as *const i32) };
    if data < 0x10000 || num < 0 || max < 0 || num > 100_000_000 || max > 100_000_000 {
        return (0, 0);
    }
    (num as u64, max as u64)
}

unsafe fn walk_uobjects() -> (SubsystemSummary, Vec<ClassMem>) {
    let mut sum = SubsystemSummary::default();
    let (fc, fe, fb) = unsafe { walk_fname_pool() };
    sum.fname_chunks = fc;
    sum.fname_entries = fe;
    sum.fname_bytes_est = fb;
    sum.linker_arr_num = unsafe { *((GOBJ_LINKER_ARRAY + 8) as *const i32) };
    sum.linker_arr_max = unsafe { *((GOBJ_LINKER_ARRAY + 12) as *const i32) };

    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    sum.total_slots = total_num;
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return (sum, Vec::new());
    }

    let mut by_class: HashMap<usize, ClassMem> = HashMap::with_capacity(4096);
    let mut class_kind: HashMap<usize, u8> = HashMap::with_capacity(4096);

    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                sum.live_objects += 1;
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                if (flags & RF_PENDING_KILL) != 0 {
                    sum.pending_kill_objects += 1;
                }
                let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                if cls >= 0x10000 {
                    let entry = by_class.entry(cls).or_insert_with(|| {
                        let name_idx = unsafe { *((cls + OBJ_NAME) as *const i32) };
                        let cname = fname_name(name_idx).unwrap_or_else(|| format!("cls_{cls:#x}"));
                        let psize = unsafe { *((cls + STRUCT_PROPERTIES_SIZE) as *const i32) }.clamp(0, 1_000_000) as u32;
                        let kind = match cname.as_str() {
                            "AnimSequence" => 1,
                            "BodySetup" => 2,
                            "LinkerLoad" => 3,
                            "Class" | "BlueprintGeneratedClass" | "Function" | "ScriptStruct" | "Struct" => 4,
                            "InstancedStaticMeshComponent" | "HierarchicalInstancedStaticMeshComponent"
                            | "FoliageInstancedStaticMeshComponent" => 5,
                            "ParticleSystemComponent" => 6,
                            "AudioComponent" => 7,
                            _ => 0,
                        };
                        class_kind.insert(cls, kind);
                        ClassMem { name: cname, count: 0, prop_size: psize, shallow_bytes: 0 }
                    });
                    entry.count += 1;
                    let sz = entry.prop_size as u64;
                    entry.shallow_bytes += sz;
                    sum.total_shallow_bytes += sz;

                    match class_kind.get(&cls).copied().unwrap_or(0) {
                        1 => {
                            sum.anim_count += 1;
                            let (n, m) = unsafe { read_tarray_len_cap(obj + ANIM_COMPRESSED_BYTES) };
                            sum.anim_compressed_bytes += n;
                            sum.anim_compressed_cap_bytes += m;
                            let (tn, _) = unsafe { read_tarray_len_cap(obj + ANIM_COMPRESSED_TRACK_OFFSETS) };
                            sum.anim_track_offsets_bytes += tn * 4;
                        }
                        2 => {
                            sum.body_setup_count += 1;
                            if unsafe { *((obj + BODY_SETUP_TRIMESH) as *const usize) } >= 0x10000 {
                                sum.body_setup_with_trimesh += 1;
                            }
                            if unsafe { *((obj + BODY_SETUP_TRIMESH_NEGX) as *const usize) } >= 0x10000 {
                                sum.body_setup_with_trimesh_negx += 1;
                            }
                            if unsafe { *((obj + BODY_SETUP_HAS_COOKED) as *const u8) } != 0 {
                                sum.body_setup_has_cooked += 1;
                            }
                        }
                        3 => {
                            sum.linker_count += 1;
                            let (_, em) = unsafe { read_tarray_len_cap(obj + LINKER_EXPORT_MAP) };
                            let (_, im) = unsafe { read_tarray_len_cap(obj + LINKER_IMPORT_MAP) };
                            let (_, dm) = unsafe { read_tarray_len_cap(obj + LINKER_DEPENDS_MAP) };
                            sum.linker_export_bytes += em * 0x60;
                            sum.linker_import_bytes += im * 0x38;
                            sum.linker_depends_bytes += dm * 0x10;
                        }
                        4 => {
                            let (sn, _) = unsafe { read_tarray_len_cap(obj + STRUCT_SCRIPT) };
                            if sn > 0 {
                                sum.script_owner_count += 1;
                                sum.script_bytecode_bytes += sn;
                            }
                        }
                        5 => {
                            sum.ism_comps += 1;
                            let (in_n, _) = unsafe { read_tarray_len_cap(obj + ISM_PER_INSTANCE_DATA) };
                            sum.ism_instances += in_n;
                            let (att_n, _) = unsafe { read_tarray_len_cap(obj + ISM_INSTANCE_ATTACHED) };
                            sum.ism_attached += att_n;
                            let b_data = unsafe { *((obj + ISM_INSTANCE_BODIES) as *const usize) };
                            let b_num = unsafe { *((obj + ISM_INSTANCE_BODIES + 8) as *const i32) };
                            if b_data >= 0x10000 && b_num > 0 && b_num <= 10_000_000 {
                                sum.ism_bodies += b_num as u64;
                                for bi in 0..(b_num as usize) {
                                    let body = unsafe { *((b_data + bi * 8) as *const usize) };
                                    if body >= 0x10000 {
                                        if unsafe { *((body + BODY_INST_COLLISION_ENABLED) as *const u8) } == 0 {
                                            sum.ism_bodies_nocoll += 1;
                                        }
                                        let (_, rmax) = unsafe { read_tarray_len_cap(body + BODY_INST_RESPONSE_ARRAY) };
                                        if rmax > 0 && rmax <= 64 {
                                            sum.ism_bodies_resp_bytes += rmax * FRESPONSE_CHANNEL_SIZE as u64;
                                        }
                                    }
                                }
                            }
                        }
                        6 => {
                            sum.psc_total += 1;
                            sum.psc_shallow_bytes += sz;
                            if (flags & 0x30) != 0 {
                                sum.psc_cdo_arch += 1;
                            } else {
                                if (unsafe { *((obj + 0xa0) as *const u8) } & 1) == 0 {
                                    sum.psc_unregistered += 1;
                                }
                                if (unsafe { *((obj + 0xc0) as *const u8) } & 4) != 0 {
                                    sum.psc_replicated += 1;
                                }
                            }
                        }
                        7 => {
                            sum.audio_total += 1;
                            sum.audio_shallow_bytes += sz;
                            if (flags & 0x30) == 0 && (unsafe { *((obj + 0xa0) as *const u8) } & 1) == 0 {
                                sum.audio_unregistered += 1;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        i += 1;
    }

    let mut classes: Vec<ClassMem> = by_class.into_values().collect();
    classes.sort_by(|a, b| b.shallow_bytes.cmp(&a.shallow_bytes));
    (sum, classes)
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn kb_to_mb(kb: u64) -> f64 {
    kb as f64 / 1024.0
}

fn run_audit(dir: &PathBuf, args: &str) {
    let t0 = Instant::now();
    if args.trim() == "clock" {
        let world = ark_server_abi::world::game_world();
        let (wtime, day, dtime) = if world >= 0x10000 {
            let wt = unsafe { *((world + ark_server_abi::offsets::WORLD_TIME_SECONDS) as *const f64) };
            let gs = unsafe { *((world + ark_server_abi::offsets::WORLD_GAME_STATE) as *const usize) };
            if gs >= 0x10000 {
                let d = unsafe { *((gs + 0x590) as *const i32) };
                let dt = unsafe { *((gs + 0x594) as *const f32) };
                (wt, d, dt)
            } else {
                (wt, 0, 0.0)
            }
        } else {
            (0.0, 0, 0.0)
        };
        let line = format!("{wtime:.6} {day} {dtime:.6}\n");
        atomic_write_logged("arkfix", &dir.join(RAM_AUDIT_TXT), &line);
        atomic_write_logged("arkfix", &dir.join(RAM_AUDIT_JSON), &format!("{{\"world_time\":{wtime:.6},\"day\":{day},\"day_time\":{dtime:.6}}}\n"));
        return;
    }
    let mut action_log = String::new();
    let mut extra_sections = String::new();
    for tok in args.split_whitespace() {
        match tok {
            "trim_anims" => {
                let n = unsafe { trim::trim_all_stasised_wild_dino_anims() };
                purge_jemalloc_arenas();
                let _ = write!(action_log, "trim_anims={n} ");
            }
            "shrink_overlaps" => {
                let (c, b) = unsafe { trim::shrink_all_overlapping_infos() };
                purge_jemalloc_arenas();
                let _ = write!(action_log, "shrink_overlaps={c}({:.1}M) ", mb(b));
            }
            "gc" => {
                unsafe { trim::collect_garbage_full() };
                purge_jemalloc_arenas();
                action_log.push_str("gc=ok ");
            }
            "purge" => {
                purge_jemalloc_arenas();
                cas::drop_cold_pages_global();
                action_log.push_str("purge=ok ");
            }
            "clear_refs" => {
                let ok = cold::clear_soft_dirty();
                let _ = write!(action_log, "clear_refs={ok} ");
            }
            "cold_reclaim" => {
                let st = cold::reclaim_cold_pages(false);
                let _ = write!(
                    action_log,
                    "cold_reclaim(out={:.1}M hot={:.1}M swp={:.1}M calls={} swap_stopped={} ms={:.0}) ",
                    mb(st.paged_out_bytes),
                    mb(st.hot_dirty_bytes),
                    mb(st.already_swapped_bytes),
                    st.madvise_calls,
                    st.stopped_swap_pressure,
                    st.elapsed_ms,
                );
            }
            "foliage_check" => {
                let (checked, mismatches) = unsafe { foliage::self_check_spatial_index(256) };
                let _ = write!(action_log, "foliage_check(checked={checked} mismatches={mismatches}) ");
            }
            "ism_physx_check" => {
                let rep = unsafe { ism_physx::self_check_query_parity(256) };
                let _ = write!(
                    action_log,
                    "ism_physx_check(samples={} ray={}/{}/err={} ov={}/{}/err={} sw={}/{}/err={} e2e={}/err={} grid_err={} accel_err={} mismatches={}) ",
                    rep.samples,
                    rep.raycast_hits,
                    rep.raycast_checks,
                    rep.raycast_mismatches,
                    rep.overlap_hits,
                    rep.overlap_checks,
                    rep.overlap_mismatches,
                    rep.sweep_hits,
                    rep.sweep_checks,
                    rep.sweep_mismatches,
                    rep.e2e_scene_checks,
                    rep.e2e_scene_mismatches,
                    rep.grid_mismatches,
                    rep.accel_mismatches,
                    rep.total_mismatches,
                );
                if !rep.first_error.is_empty() {
                    let _ = writeln!(extra_sections, "\n=== ism_physx_check first_error ===\n{}", rep.first_error);
                }
            }
            "wave7b_probe" => {
                let report = unsafe { run_wave7b_probe() };
                extra_sections.push_str(&report);
                action_log.push_str("wave7b_probe=ok ");
            }
            "dino_check" => {
                let report = unsafe { dino_dehydrate::self_check_round_trip(16) };
                let _ = writeln!(extra_sections, "\n=== wave9 dino_check ===\n{report}");
                action_log.push_str("dino_check=ok ");
            }
            "dino_sweep" => {
                let world = ark_server_abi::world::game_world();
                let gm = if world >= 0x10000 {
                    unsafe { *((world + ark_server_abi::offsets::WORLD_AUTH_GAME_MODE) as *const usize) }
                } else {
                    0
                };
                let (s, r) = unsafe { dino_dehydrate::sweep_stasised_wild_dinos(gm) };
                let (_hc, hb) = unsafe { trim::shrink_uobject_hash_tables() };
                purge_jemalloc_arenas();
                let _ = write!(action_log, "dino_sweep(swept={s} rej={r} hash={:.1}M) ", mb(hb));
            }
            _ => {}
        }
    }
    let insp = unsafe { trim::inspect_trimmable() };
    let (cr_runs, cr_out, cr_hot, cr_swp) = cold::last_stats();
    let (cr_save_runs, cr_base_rss) = cold::save_reclaim_stats();
    let (stasis_cleared, ov_freed) = trim::stats();
    let smaps_raw = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let smaps = parse_smaps_rollup(&smaps_raw);
    let jeprof_path = dir.join(RAM_AUDIT_JEPROF);
    let je = read_jemalloc_stats(Some(&jeprof_path));
    let cs = cas::stats();
    let (sum, classes) = unsafe { walk_uobjects() };
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let mut txt = String::with_capacity(16384);
    let _ = writeln!(txt, "RAM Audit (pid={}, elapsed={elapsed_ms:.1} ms) {}", std::process::id(), action_log.trim());
    let _ = writeln!(
        txt,
        "smaps_rollup: Rss={:.1} MB  Pss={:.1} MB  PrivDirty={:.1} MB  PrivClean={:.1} MB  SharedClean={:.1} MB  Swap={:.1} MB  SwapPss={:.1} MB  Ref={:.1} MB  Total(Rss+Swap)={:.1} MB",
        kb_to_mb(smaps.rss_kb),
        kb_to_mb(smaps.pss_kb),
        kb_to_mb(smaps.private_dirty_kb),
        kb_to_mb(smaps.private_clean_kb),
        kb_to_mb(smaps.shared_clean_kb),
        kb_to_mb(smaps.swap_kb),
        kb_to_mb(smaps.swap_pss_kb),
        kb_to_mb(smaps.referenced_kb),
        kb_to_mb(smaps.rss_kb + smaps.swap_kb),
    );
    if je.available {
        let _ = writeln!(
            txt,
            "jemalloc: allocated={:.1} MB  active={:.1} MB  resident={:.1} MB  metadata={:.1} MB  mapped={:.1} MB  retained={:.1} MB  narenas={}  prof={} dumped={}",
            mb(je.allocated),
            mb(je.active),
            mb(je.resident),
            mb(je.metadata),
            mb(je.mapped),
            mb(je.retained),
            je.narenas,
            je.prof_enabled,
            je.prof_dumped,
        );
    }
    let _ = writeln!(
        txt,
        "ram_opt: zero_hdr={} telemetry_skip={} cas_active={} offloaded={:.1} MB (anim={:.1} hf={:.1} tri={:.1} rtree={:.1} cvx={:.1} hism={:.1} ism={:.1} nav={:.1}/{:0}t script={:.1}) hits={}/{} file={:.1} MB ({} entries)",
        malloc_opt::is_cas_free_safe(),
        TELEMETRY_SKIPPED.load(Ordering::Relaxed),
        cs.active,
        mb(cs.offloaded_bytes),
        mb(OFFLOAD_ANIM_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_HF_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_TRIMESH_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_RTREE_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_CONVEX_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_HISM_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_ISM_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_NAVMESH_BYTES.load(Ordering::Relaxed)),
        OFFLOAD_NAVMESH_TILES.load(Ordering::Relaxed),
        mb(OFFLOAD_SCRIPT_BYTES.load(Ordering::Relaxed)),
        cs.hits,
        cs.calls,
        mb(cs.file_bytes),
        cs.entries,
    );
    let (linker_freed, zone_freed) = trim::wave5_trim_stats();
    let (hash_freed, spawn_log_freed, spawn_log_patched) = trim::wave6_trim_stats();
    let _ = writeln!(
        txt,
        "wave2_6: anims_trimmed={} ov_slack_freed={:.1}M mat_expr_freed={:.1}M ism_resp_freed={:.1}M nav_links_freed={:.1}M linker_slack={:.1}M zone_slack={:.1}M hash_slack={:.1}M spawn_log(patched={} freed={:.1}M) | live_inspect(skel={}/{} wild_stasised_anim={} wild_awake_anim={} tamed_anim={} | overlaps={} num={:.1}M max={:.1}M slack={:.1}M) | cold_reclaim(runs={} save_runs={} swap_skips={} base_rss={:.1}M out={:.1}M hot={:.1}M swp={:.1}M)",
        stasis_cleared,
        mb(ov_freed),
        mb(trim::mat_expr_freed_bytes()),
        mb(ism_physx::stats().resp_freed_bytes),
        mb(NAVMESH_LINKS_SLACK_FREED.load(Ordering::Relaxed)),
        mb(linker_freed),
        mb(zone_freed),
        mb(hash_freed),
        spawn_log_patched,
        mb(spawn_log_freed),
        insp.skel_with_anim,
        insp.skel_total,
        insp.wild_dino_stasised_with_anim,
        insp.wild_dino_awake_with_anim,
        insp.tamed_dino_with_anim,
        insp.overlap_comps,
        mb(insp.overlap_num_bytes),
        mb(insp.overlap_max_bytes),
        mb(insp.overlap_slack_bytes),
        cr_runs,
        cr_save_runs,
        cold::swap_pressure_skips(),
        mb(cr_base_rss),
        mb(cr_out),
        mb(cr_hot),
        mb(cr_swp),
    );
    let fs = foliage::stats();
    let ip = ism_physx::stats();
    let dd = dino_dehydrate::stats();
    let dd_live = unsafe { dino_dehydrate::inspect_live() };
    let (px_statics, px_dynamics) = unsafe { ism_physx::game_world_px_actor_counts() };
    let (ld_calls, ld_hits, ld_uniq, ld_saved) = cas::local_dedup_stats();
    let (w7_psc_del, w7_aud_del, w7_mc_freed, w7_snap_freed, w7_cdo_freed) = trim::wave7b_trim_stats();
    let _ = writeln!(
        txt,
        "wave9_dino_dehydrate: enabled={} mgr={} octree={} hibernated={} live_wild(stasised={} awake={}) live_tamed={} | bytes(hdr_raw={:.1}M hdr_heap={:.1}M hdr_cas={} raw={:.1}M raw_cap={:.1}M avg_B={:.0}) | stats(swept={} stasis={} rej={} awakened={} awaken_calls={} throttled={} hdr_dedup={}/{:.1}M wipes={} gc_batches={} sweep_ms={}) | zones(vols={} active_w={:.1} hib_w={:.1} hib_entries={}) | rej({})",
        dd.enabled,
        dd_live.mgr_present,
        dd_live.octree_present,
        dd_live.hibernated_entities,
        dd_live.live_wild_stasised,
        dd_live.live_wild_awake,
        dd_live.live_tamed,
        mb(dd_live.header_raw_bytes),
        mb(dd_live.header_heap_bytes),
        dd_live.header_cas_count,
        mb(dd_live.rawdata_bytes),
        mb(dd_live.rawdata_cap_bytes),
        if dd_live.hibernated_entities > 0 {
            (dd_live.header_heap_bytes + dd_live.rawdata_cap_bytes + dd_live.hibernated_entities * 96) as f64
                / dd_live.hibernated_entities as f64
        } else {
            0.0
        },
        dd.boot_swept,
        dd.stasis_hibernated,
        dd.rejected,
        dd.awakened,
        dd.awaken_calls,
        dd.awaken_throttled,
        dd.header_dedup_hits,
        mb(dd.header_dedup_saved_bytes),
        dd.destroy_wild_wipes,
        dd.gc_batches,
        dd.last_sweep_ms,
        dd_live.zone_volumes,
        dd_live.zone_active_weight,
        dd_live.zone_hibernated_weight,
        dd_live.zone_hibernated_entries,
        dino_dehydrate::reject_breakdown_string(),
    );
    let _ = writeln!(
        txt,
        "wave8_ism_physx: isms={} (pure={} mixed={} empty={}) deferred={} empty_skipped={} solid={} detached_mat={} bvh_nodes={} grid_cells={} queries(ray={}/{} ov={}/{} sw={}/{}) prefilter_skips={} | px_scene(static={} dynamic={})",
        ip.isms_registered,
        ip.isms_pure,
        ip.isms_mixed,
        ip.isms_empty,
        ip.deferred_bodies,
        ip.empty_bodies_skipped,
        ip.solid_bodies,
        ip.detached_materialized,
        ip.bvh_nodes,
        ip.grid_cells,
        ip.raycast_hits,
        ip.raycast_queries,
        ip.overlap_hits,
        ip.overlap_queries,
        ip.sweep_hits,
        ip.sweep_queries,
        ip.prefilter_skips,
        px_statics,
        px_dynamics,
    );
    let _ = writeln!(
        txt,
        "wave6_probe: ism(comps={} inst={} bodies={} nocoll={} resp_left={:.1}M attached={}) | linker_arr={}/{} ({:.1}M) | wave7_foliage(lazy_isms={} octree_isms={} deferred={} mat={} queries={} hits={} cluster={} linear={} grid_cells={} freed={}) | wave7_dedup(zone_freed={:.1}M calls={} hits={} uniq={:.1}M saved={:.1}M) | wave7b(psc_del={} audio_del={} menu_cat={:.1}M snap={:.1}M cdo_arr={:.1}M) | wave7_visual(psc={}/unreg={}/repl={}/cdo={} {:.1}M | audio={}/unreg={} {:.1}M)",
        sum.ism_comps,
        sum.ism_instances,
        sum.ism_bodies,
        sum.ism_bodies_nocoll,
        mb(sum.ism_bodies_resp_bytes),
        sum.ism_attached,
        sum.linker_arr_num,
        sum.linker_arr_max,
        mb((sum.linker_arr_max.max(0) as u64) * 16),
        fs.lazy_isms,
        fs.octree_isms,
        fs.deferred_instances,
        fs.materialized_instances,
        fs.octree_queries,
        fs.octree_hits,
        fs.cluster_traversals,
        fs.linear_scans,
        fs.grid_cells,
        fs.cleanup_freed,
        mb(trim::zone_dedup_freed_bytes()),
        ld_calls,
        ld_hits,
        mb(ld_uniq),
        mb(ld_saved),
        w7_psc_del,
        w7_aud_del,
        mb(w7_mc_freed),
        mb(w7_snap_freed),
        mb(w7_cdo_freed),
        sum.psc_total,
        sum.psc_unregistered,
        sum.psc_replicated,
        sum.psc_cdo_arch,
        mb(sum.psc_shallow_bytes),
        sum.audio_total,
        sum.audio_unregistered,
        mb(sum.audio_shallow_bytes),
    );
    let _ = writeln!(
        txt,
        "UObjects: slots={} live={} pending_kill={} shallow={:.1} MB",
        sum.total_slots,
        sum.live_objects,
        sum.pending_kill_objects,
        mb(sum.total_shallow_bytes),
    );
    let _ = writeln!(
        txt,
        "Subsystems: AnimSeq={} ({:.1} MB data / {:.1} MB cap, {:.1} MB tracks) | BodySetup={} (tri={} negx={} cooked={}) | LinkerLoad={} (exp={:.1} MB imp={:.1} MB dep={:.1} MB) | Script={} ({:.1} MB) | FNames={} ({} chunks, ~{:.1} MB)",
        sum.anim_count,
        mb(sum.anim_compressed_bytes),
        mb(sum.anim_compressed_cap_bytes),
        mb(sum.anim_track_offsets_bytes),
        sum.body_setup_count,
        sum.body_setup_with_trimesh,
        sum.body_setup_with_trimesh_negx,
        sum.body_setup_has_cooked,
        sum.linker_count,
        mb(sum.linker_export_bytes),
        mb(sum.linker_import_bytes),
        mb(sum.linker_depends_bytes),
        sum.script_owner_count,
        mb(sum.script_bytecode_bytes),
        sum.fname_entries,
        sum.fname_chunks,
        mb(sum.fname_bytes_est),
    );
    let _ = writeln!(txt, "\nTop 40 UClasses by shallow struct bytes:");
    let _ = writeln!(txt, "{:<48} {:>9} {:>8} {:>10}", "class", "count", "size_B", "shallow_MB");
    for c in classes.iter().take(40) {
        let _ = writeln!(txt, "{:<48} {:>9} {:>8} {:>10.2}", c.name, c.count, c.prop_size, mb(c.shallow_bytes));
    }
    if !extra_sections.is_empty() {
        txt.push_str(&extra_sections);
    }

    let mut json = String::with_capacity(16384);
    let _ = write!(
        json,
        "{{\"pid\":{},\"elapsed_ms\":{:.2},\"smaps\":{{\"rss_kb\":{},\"pss_kb\":{},\"private_dirty_kb\":{},\"private_clean_kb\":{},\"shared_clean_kb\":{},\"swap_kb\":{},\"swap_pss_kb\":{},\"referenced_kb\":{}}},\"jemalloc\":{{\"available\":{},\"allocated\":{},\"active\":{},\"metadata\":{},\"resident\":{},\"mapped\":{},\"retained\":{},\"narenas\":{},\"prof_enabled\":{},\"prof_dumped\":{}}},\"ram_opt\":{{\"zero_hdr\":{},\"telemetry_skip\":{},\"cas_active\":{},\"offloaded_bytes\":{},\"anim_bytes\":{},\"hf_bytes\":{},\"trimesh_bytes\":{},\"rtree_bytes\":{},\"convex_bytes\":{},\"hism_bytes\":{},\"ism_bytes\":{},\"script_bytes\":{},\"cas_hits\":{},\"cas_calls\":{},\"cas_file_bytes\":{},\"cas_entries\":{},\"cold_reclaim_runs\":{},\"save_reclaim_runs\":{}}},\"uobjects\":{{\"slots\":{},\"live\":{},\"pending_kill\":{},\"shallow_bytes\":{}}},\"top_classes\":[",
        std::process::id(),
        elapsed_ms,
        smaps.rss_kb,
        smaps.pss_kb,
        smaps.private_dirty_kb,
        smaps.private_clean_kb,
        smaps.shared_clean_kb,
        smaps.swap_kb,
        smaps.swap_pss_kb,
        smaps.referenced_kb,
        je.available,
        je.allocated,
        je.active,
        je.metadata,
        je.resident,
        je.mapped,
        je.retained,
        je.narenas,
        je.prof_enabled,
        je.prof_dumped,
        malloc_opt::is_cas_free_safe(),
        TELEMETRY_SKIPPED.load(Ordering::Relaxed),
        cs.active,
        cs.offloaded_bytes,
        OFFLOAD_ANIM_BYTES.load(Ordering::Relaxed),
        OFFLOAD_HF_BYTES.load(Ordering::Relaxed),
        OFFLOAD_TRIMESH_BYTES.load(Ordering::Relaxed),
        OFFLOAD_RTREE_BYTES.load(Ordering::Relaxed),
        OFFLOAD_CONVEX_BYTES.load(Ordering::Relaxed),
        OFFLOAD_HISM_BYTES.load(Ordering::Relaxed),
        OFFLOAD_ISM_BYTES.load(Ordering::Relaxed),
        OFFLOAD_SCRIPT_BYTES.load(Ordering::Relaxed),
        cs.hits,
        cs.calls,
        cs.file_bytes,
        cs.entries,
        cr_runs,
        cr_save_runs,
        sum.total_slots,
        sum.live_objects,
        sum.pending_kill_objects,
        sum.total_shallow_bytes,
    );
    for (idx, c) in classes.iter().take(50).enumerate() {
        if idx > 0 {
            json.push(',');
        }
        let _ = write!(
            json,
            "{{\"name\":\"{}\",\"count\":{},\"prop_size\":{},\"shallow_bytes\":{}}}",
            json_escape(&c.name),
            c.count,
            c.prop_size,
            c.shallow_bytes,
        );
    }
    json.push_str("]}\n");

    atomic_write_logged("arkfix", &dir.join(RAM_AUDIT_TXT), &txt);
    atomic_write_logged("arkfix", &dir.join(RAM_AUDIT_JSON), &json);
    eprintln!("arkfix: ram-audit wrote {} (jeprof={})", dir.join(RAM_AUDIT_TXT).display(), je.prof_dumped);
}

unsafe fn find_prop_by_name(cls: usize, target: &str) -> Option<(usize, usize, u8, u8)> {
    let mut cur = cls;
    let mut depth = 0;
    while cur >= 0x10000 && depth < 32 {
        let mut p = unsafe { *((cur + STRUCT_PROPERTY_LINK) as *const usize) };
        let mut steps = 0;
        while p >= 0x10000 && steps < 4096 {
            if let Some(n) = fname_name(unsafe { *((p + OBJ_NAME) as *const i32) })
                && n == target
            {
                let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
                if off >= 0 {
                    let b_off = unsafe { *((p + BOOL_BYTE_OFFSET) as *const u8) };
                    let b_mask = unsafe { *((p + BOOL_BYTE_MASK) as *const u8) };
                    return Some((p, off as usize, b_off, b_mask));
                }
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
            steps += 1;
        }
        cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        depth += 1;
    }
    None
}

/// Read-only Wave 7B X-ray: inspects UParticleSystemComponent & UAudioComponent ownership/safety,
/// AStaticMeshActor NoCollision static props, ISM InstanceBodies collision types, non-ISM
/// ResponseArray totals, and top 30 (UClass, UArrayProperty) heap/CDO-identical/slack bytes.
unsafe fn run_wave7b_probe() -> String {
    let t0 = Instant::now();
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return "\n=== wave7b_probe: empty GUObjectArray ===\n".to_string();
    }

    let mut out = String::with_capacity(16384);
    let mut cls_name_cache: HashMap<usize, String> = HashMap::with_capacity(4096);
    let mut is_psc_cache: HashMap<usize, bool> = HashMap::new();
    let mut is_audio_cache: HashMap<usize, bool> = HashMap::new();
    let mut is_sma_cache: HashMap<usize, bool> = HashMap::new();
    let mut is_prim_cache: HashMap<usize, bool> = HashMap::new();
    let mut is_ism_cache: HashMap<usize, bool> = HashMap::new();

    let class_name = |cls: usize, cache: &mut HashMap<usize, String>| -> String {
        if let Some(s) = cache.get(&cls) {
            return s.clone();
        }
        let s = fname_name(unsafe { *((cls + OBJ_NAME) as *const i32) }).unwrap_or_else(|| format!("cls_{cls:#x}"));
        cache.insert(cls, s.clone());
        s
    };
    let class_is = |cls: usize, target: &str, cache: &mut HashMap<usize, bool>| -> bool {
        if let Some(&v) = cache.get(&cls) {
            return v;
        }
        let mut cur = cls;
        let mut hit = false;
        let mut d = 0;
        while cur >= 0x10000 && d < 32 {
            if let Some(n) = fname_name(unsafe { *((cur + OBJ_NAME) as *const i32) })
                && n == target
            {
                hit = true;
                break;
            }
            cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
            d += 1;
        }
        cache.insert(cls, hit);
        hit
    };

    // Dynamically resolve AttachChildren, bReplicates, BodyInstance once from the first matching classes.
    let mut attach_children_off: Option<usize> = None;
    let mut actor_replicates: Option<(usize, u8, u8)> = None;
    let mut prim_body_inst_off: Option<usize> = None;
    let mut sma_mesh_comp_off: Option<usize> = None;

    // PSC & Audio stats
    let mut psc_live = 0u64;
    let mut psc_preserve = 0u64;
    let mut psc_has_children = 0u64;
    let mut psc_is_root = 0u64;
    let mut psc_owner_replicates = 0u64;
    let mut psc_safe_destroy = 0u64;
    let mut psc_safe_bytes = 0u64;
    let mut psc_owners: HashMap<String, (u64, u64)> = HashMap::new();

    let mut audio_live = 0u64;
    let mut audio_has_children = 0u64;
    let mut audio_is_root = 0u64;
    let mut audio_safe_destroy = 0u64;
    let mut audio_owners: HashMap<String, u64> = HashMap::new();

    // StaticMeshActor stats
    let mut sma_total = 0u64;
    let mut sma_non_repl = 0u64;
    let mut sma_nocoll = 0u64;
    let mut sma_nocoll_nochild = 0u64;
    let mut sma_nocoll_bytes = 0u64;

    // ISM body collision breakdown
    let mut ism_body_coll = [0u64; 4];
    let mut ism_body_harv_coll = [0u64; 4];
    let mut qo_isms = 0u64;
    let mut qo_mob2 = 0u64;
    let mut qo_tick_reg = 0u64;
    let mut qo_cur_att_gt0 = 0u64;
    let mut qo_has_actor = 0u64;
    let mut qo_null_actor = 0u64;
    let mut qo_agg_isms = 0u64;
    let mut qo_falling = 0u64;
    let mut qo_comp_coll = [0u64; 4];

    // Non-ISM PrimitiveComponent ResponseArray
    let mut non_ism_resp_comps = 0u64;
    let mut non_ism_resp_bytes = 0u64;

    // UArrayProperty descriptors per UClass: (prop_name, arr_off, elem_size, inner_is_simple)
    struct ArrPropDesc {
        name: String,
        off: usize,
        elem_size: usize,
    }
    let mut arr_props_by_cls: HashMap<usize, Vec<ArrPropDesc>> = HashMap::with_capacity(4096);
    // (cls_name, prop_name) -> (count_nonempty, total_max_bytes, total_num_bytes, cdo_identical_bytes, slack_bytes)
    let mut arr_totals: HashMap<(String, String), (u64, u64, u64, u64, u64)> = HashMap::with_capacity(4096);

    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                if (flags & (INVALID_OBJ_FLAGS | 0x20)) == 0 {
                    let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                    if cls >= 0x10000 {
                        let prop_sz = unsafe { *((cls + STRUCT_PROPERTIES_SIZE) as *const i32) }.max(0) as u64;

                        // 1. ParticleSystemComponent
                        if class_is(cls, "ParticleSystemComponent", &mut is_psc_cache) {
                            if attach_children_off.is_none()
                                && let Some((_, off, _, _)) = unsafe { find_prop_by_name(cls, "AttachChildren") }
                            {
                                attach_children_off = Some(off);
                            }
                            psc_live += 1;
                            let preserve = (unsafe { *((obj + 0x679) as *const u8) } & 0x04) != 0;
                            if preserve {
                                psc_preserve += 1;
                            }
                            let n_children = attach_children_off
                                .map(|off| unsafe { *((obj + off + 8) as *const i32) })
                                .unwrap_or(0);
                            if n_children > 0 {
                                psc_has_children += 1;
                            }
                            let outer = unsafe { *((obj + OBJ_OUTER) as *const usize) };
                            let mut is_root = false;
                            let mut owner_repl = false;
                            let outer_cls_name = if outer >= 0x10000 {
                                let ocls = unsafe { *((outer + OBJ_CLASS) as *const usize) };
                                if ocls >= 0x10000 {
                                    if actor_replicates.is_none()
                                        && let Some((_, off, bo, bm)) = unsafe { find_prop_by_name(ocls, "bReplicates") }
                                    {
                                        actor_replicates = Some((off, bo, bm));
                                    }
                                    if unsafe { *((outer + ACTOR_ROOT_COMPONENT) as *const usize) } == obj {
                                        is_root = true;
                                    }
                                    if let Some((off, bo, bm)) = actor_replicates {
                                        owner_repl = (unsafe { *((outer + off + bo as usize) as *const u8) } & bm) != 0;
                                    }
                                    class_name(ocls, &mut cls_name_cache)
                                } else {
                                    "<no-cls>".to_string()
                                }
                            } else {
                                "<null>".to_string()
                            };
                            if is_root {
                                psc_is_root += 1;
                            }
                            if owner_repl {
                                psc_owner_replicates += 1;
                            }
                            let comp_repl = (unsafe { *((obj + 0xa0) as *const u8) } & 0x08) != 0;
                            if !preserve && !comp_repl && n_children == 0 {
                                psc_safe_destroy += 1;
                                psc_safe_bytes += prop_sz;
                            }
                            let e = psc_owners.entry(outer_cls_name).or_insert((0, 0));
                            e.0 += 1;
                            e.1 += prop_sz;
                        } else if class_is(cls, "AudioComponent", &mut is_audio_cache) {
                            if attach_children_off.is_none()
                                && let Some((_, off, _, _)) = unsafe { find_prop_by_name(cls, "AttachChildren") }
                            {
                                attach_children_off = Some(off);
                            }
                            audio_live += 1;
                            let n_children = attach_children_off
                                .map(|off| unsafe { *((obj + off + 8) as *const i32) })
                                .unwrap_or(0);
                            if n_children > 0 {
                                audio_has_children += 1;
                            }
                            let outer = unsafe { *((obj + OBJ_OUTER) as *const usize) };
                            let mut is_root = false;
                            let outer_cls_name = if outer >= 0x10000 {
                                let ocls = unsafe { *((outer + OBJ_CLASS) as *const usize) };
                                if ocls >= 0x10000 {
                                    if unsafe { *((outer + ACTOR_ROOT_COMPONENT) as *const usize) } == obj {
                                        is_root = true;
                                    }
                                    class_name(ocls, &mut cls_name_cache)
                                } else {
                                    "<no-cls>".to_string()
                                }
                            } else {
                                "<null>".to_string()
                            };
                            if is_root {
                                audio_is_root += 1;
                            }
                            if n_children == 0 {
                                audio_safe_destroy += 1;
                            }
                            *audio_owners.entry(outer_cls_name).or_insert(0) += 1;
                        }

                        // 2. StaticMeshActor
                        if class_is(cls, "StaticMeshActor", &mut is_sma_cache) {
                            sma_total += 1;
                            if actor_replicates.is_none()
                                && let Some((_, off, bo, bm)) = unsafe { find_prop_by_name(cls, "bReplicates") }
                            {
                                actor_replicates = Some((off, bo, bm));
                            }
                            if sma_mesh_comp_off.is_none()
                                && let Some((_, off, _, _)) = unsafe { find_prop_by_name(cls, "StaticMeshComponent") }
                            {
                                sma_mesh_comp_off = Some(off);
                            }
                            let repl = actor_replicates
                                .map(|(off, bo, bm)| (unsafe { *((obj + off + bo as usize) as *const u8) } & bm) != 0)
                                .unwrap_or(true);
                            if !repl {
                                sma_non_repl += 1;
                                let smc = sma_mesh_comp_off
                                    .map(|off| unsafe { *((obj + off) as *const usize) })
                                    .unwrap_or(0);
                                if smc >= 0x10000 {
                                    let smc_cls = unsafe { *((smc + OBJ_CLASS) as *const usize) };
                                    if prim_body_inst_off.is_none()
                                        && smc_cls >= 0x10000
                                        && let Some((_, off, _, _)) = unsafe { find_prop_by_name(smc_cls, "BodyInstance") }
                                    {
                                        prim_body_inst_off = Some(off);
                                    }
                                    if let Some(bi_off) = prim_body_inst_off {
                                        let coll = unsafe { *((smc + bi_off + BODY_INST_COLLISION_ENABLED) as *const u8) };
                                        if coll == 0 {
                                            sma_nocoll += 1;
                                            let n_ch = attach_children_off
                                                .map(|off| unsafe { *((smc + off + 8) as *const i32) })
                                                .unwrap_or(0);
                                            if n_ch == 0 {
                                                sma_nocoll_nochild += 1;
                                                let smc_sz = if smc_cls >= 0x10000 {
                                                    unsafe { *((smc_cls + STRUCT_PROPERTIES_SIZE) as *const i32) }.max(0) as u64
                                                } else {
                                                    0
                                                };
                                                sma_nocoll_bytes += prop_sz + smc_sz;
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // 3. ISM InstanceBodies breakdown & non-ISM PrimitiveComponent ResponseArray
                        if class_is(cls, "InstancedStaticMeshComponent", &mut is_ism_cache) {
                            let bd_data = unsafe { *((obj + ISM_INSTANCE_BODIES) as *const usize) };
                            let bd_num = unsafe { *((obj + ISM_INSTANCE_BODIES + 8) as *const i32) };
                            let has_harv = unsafe { *((obj + 0x740) as *const usize) } >= 0x10000
                                || foliage::stats().lazy_isms > 0 && unsafe { *((obj + ISM_PER_INSTANCE_DATA + 8) as *const i32) } > 0 && unsafe { *((obj + ISM_INSTANCE_ATTACHED + 8) as *const i32) } == 0;
                            if bd_data >= 0x10000 && bd_num > 0 && bd_num <= 2_000_000 {
                                let mob = unsafe { *((obj + 0x102) as *const u8) };
                                let tick_reg = (unsafe { *((obj + 0x39) as *const u8) } & 0x80) != 0;
                                let cur_att = unsafe { *((obj + 0x7e8) as *const i32) };
                                let agg_num = unsafe { *((obj + 0x7b0) as *const i32) };
                                let falling = (unsafe { *((obj + 0x760) as *const u8) } & 0x02) != 0;
                                let comp_ce = unsafe { *((obj + ark_server_abi::offsets::PRIM_COMP_BODY_INSTANCE + BODY_INST_COLLISION_ENABLED) as *const u8) }.min(3) as usize;
                                let mut had_qo = false;
                                for k in 0..(bd_num as usize) {
                                    let bi = unsafe { *((bd_data + k * 8) as *const usize) };
                                    if bi >= 0x10000 {
                                        let ce = unsafe { *((bi + BODY_INST_COLLISION_ENABLED) as *const u8) }.min(3) as usize;
                                        ism_body_coll[ce] += 1;
                                        if has_harv {
                                            ism_body_harv_coll[ce] += 1;
                                        }
                                        if ce == 1 {
                                            had_qo = true;
                                            if mob == 2 { qo_mob2 += 1; }
                                            if tick_reg { qo_tick_reg += 1; }
                                            if cur_att > 0 { qo_cur_att_gt0 += 1; }
                                            if falling { qo_falling += 1; }
                                            qo_comp_coll[comp_ce] += 1;
                                            let ra = unsafe { *((bi + ark_server_abi::offsets::FBODY_INSTANCE_RIGID_ACTOR_SYNC) as *const usize) };
                                            if ra >= 0x10000 { qo_has_actor += 1; } else { qo_null_actor += 1; }
                                        }
                                    }
                                }
                                if had_qo {
                                    qo_isms += 1;
                                    if agg_num > 0 { qo_agg_isms += 1; }
                                }
                            }
                        } else if class_is(cls, "PrimitiveComponent", &mut is_prim_cache) {
                            if prim_body_inst_off.is_none()
                                && let Some((_, off, _, _)) = unsafe { find_prop_by_name(cls, "BodyInstance") }
                            {
                                prim_body_inst_off = Some(off);
                            }
                            if let Some(bi_off) = prim_body_inst_off {
                                let r_data = unsafe { *((obj + bi_off + BODY_INST_RESPONSE_ARRAY) as *const usize) };
                                let r_max = unsafe { *((obj + bi_off + BODY_INST_RESPONSE_ARRAY + 12) as *const i32) };
                                if r_data >= 0x10000 && !cas::is_cas_ptr(r_data) && r_max > 0 && r_max <= 1024 {
                                    non_ism_resp_comps += 1;
                                    non_ism_resp_bytes += (r_max as u64) * (FRESPONSE_CHANNEL_SIZE as u64);
                                }
                            }
                        }

                        // 4. UArrayProperty heap & CDO-identical census
                        let descs = arr_props_by_cls.entry(cls).or_insert_with(|| {
                            let mut v = Vec::new();
                            let mut p = unsafe { *((cls + STRUCT_PROPERTY_LINK) as *const usize) };
                            let mut steps = 0;
                            while p >= 0x10000 && steps < 4096 {
                                let pcls = unsafe { *((p + OBJ_CLASS) as *const usize) };
                                if pcls >= 0x10000
                                    && let Some(pn) = fname_name(unsafe { *((pcls + OBJ_NAME) as *const i32) })
                                    && pn == "ArrayProperty"
                                {
                                    let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
                                    let inner = unsafe { *((p + ARRAY_INNER) as *const usize) };
                                    let esz = if inner >= 0x10000 {
                                        unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) }
                                    } else {
                                        0
                                    };
                                    if off >= 0 && esz > 0 && esz <= 4096 {
                                        let name = fname_name(unsafe { *((p + OBJ_NAME) as *const i32) })
                                            .unwrap_or_else(|| format!("arr_{off:#x}"));
                                        v.push(ArrPropDesc {
                                            name,
                                            off: off as usize,
                                            elem_size: esz as usize,
                                        });
                                    }
                                }
                                p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
                                steps += 1;
                            }
                            v
                        });

                        if !descs.is_empty() {
                            let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
                            let cname = class_name(cls, &mut cls_name_cache);
                            for d in descs.iter() {
                                let data = unsafe { *((obj + d.off) as *const usize) };
                                let num = unsafe { *((obj + d.off + 8) as *const i32) };
                                let max = unsafe { *((obj + d.off + 12) as *const i32) };
                                if data < 0x10000 || cas::is_cas_ptr(data) || num < 0 || max <= 0 || max < num {
                                    continue;
                                }
                                let max_bytes = (max as u64) * (d.elem_size as u64);
                                let num_bytes = (num as u64) * (d.elem_size as u64);
                                if max_bytes > 64 * 1024 * 1024 {
                                    continue;
                                }
                                let slack = max_bytes - num_bytes;
                                let mut cdo_same = 0u64;
                                if cdo >= 0x10000 && cdo != obj && num > 0 {
                                    let cdo_data = unsafe { *((cdo + d.off) as *const usize) };
                                    let cdo_num = unsafe { *((cdo + d.off + 8) as *const i32) };
                                    if cdo_data >= 0x10000 && cdo_num == num {
                                        let a = unsafe { std::slice::from_raw_parts(data as *const u8, num_bytes as usize) };
                                        let b = unsafe { std::slice::from_raw_parts(cdo_data as *const u8, num_bytes as usize) };
                                        if a == b {
                                            cdo_same = max_bytes;
                                        }
                                    }
                                }
                                let ent = arr_totals
                                    .entry((cname.clone(), d.name.clone()))
                                    .or_insert((0, 0, 0, 0, 0));
                                ent.0 += 1;
                                ent.1 += max_bytes;
                                ent.2 += num_bytes;
                                ent.3 += cdo_same;
                                ent.4 += slack;
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }

    let _ = writeln!(out, "\n=== wave7b_probe ({:.1} ms) ===", t0.elapsed().as_secs_f64() * 1000.0);
    let _ = writeln!(
        out,
        "PSC: live={} preserve={} has_children={} is_root={} owner_repl={} safe_destroy={} ({:.1}M shallow) | attach_off={:?} repl={:?}",
        psc_live,
        psc_preserve,
        psc_has_children,
        psc_is_root,
        psc_owner_replicates,
        psc_safe_destroy,
        mb(psc_safe_bytes),
        attach_children_off,
        actor_replicates,
    );
    let mut psc_v: Vec<_> = psc_owners.into_iter().collect();
    psc_v.sort_by(|a, b| b.1.0.cmp(&a.1.0));
    let _ = writeln!(out, "PSC Top 15 Outer classes:");
    for (k, (cnt, bytes)) in psc_v.iter().take(15) {
        let _ = writeln!(out, "  {:<48} {:>7}  {:>7.2} MB", k, cnt, mb(*bytes));
    }
    let _ = writeln!(
        out,
        "Audio: live={} has_children={} is_root={} safe_destroy={}",
        audio_live, audio_has_children, audio_is_root, audio_safe_destroy,
    );
    let mut aud_v: Vec<_> = audio_owners.into_iter().collect();
    aud_v.sort_by(|a, b| b.1.cmp(&a.1));
    let _ = writeln!(out, "Audio Top 10 Outer classes:");
    for (k, cnt) in aud_v.iter().take(10) {
        let _ = writeln!(out, "  {:<48} {:>7}", k, cnt);
    }
    let _ = writeln!(
        out,
        "StaticMeshActor: total={} non_repl={} nocoll={} nocoll_nochild={} ({:.1}M combined shallow) | bi_off={:?} smc_off={:?}",
        sma_total,
        sma_non_repl,
        sma_nocoll,
        sma_nocoll_nochild,
        mb(sma_nocoll_bytes),
        prim_body_inst_off,
        sma_mesh_comp_off,
    );
    let _ = writeln!(
        out,
        "ISM InstanceBodies by CollisionEnabled: NoColl={} QueryOnly={} PhysOnly={} QueryAndPhys={} | harv_like: [{},{},{},{}]",
        ism_body_coll[0],
        ism_body_coll[1],
        ism_body_coll[2],
        ism_body_coll[3],
        ism_body_harv_coll[0],
        ism_body_harv_coll[1],
        ism_body_harv_coll[2],
        ism_body_harv_coll[3],
    );
    let _ = writeln!(
        out,
        "Remaining QueryOnly ISM bodies: isms={} mob2={} tick_reg={} cur_att>0={} agg_isms={} falling={} has_actor={} null_actor={} comp_ce=[{},{},{},{}]",
        qo_isms,
        qo_mob2,
        qo_tick_reg,
        qo_cur_att_gt0,
        qo_agg_isms,
        qo_falling,
        qo_has_actor,
        qo_null_actor,
        qo_comp_coll[0],
        qo_comp_coll[1],
        qo_comp_coll[2],
        qo_comp_coll[3],
    );
    let _ = writeln!(
        out,
        "Non-ISM PrimitiveComponent ResponseArray: comps={} ({:.2} MB)",
        non_ism_resp_comps,
        mb(non_ism_resp_bytes),
    );

    // Aggregate by prop_name across all classes AND top 30 (class, prop)
    let mut by_prop: HashMap<String, (u64, u64, u64, u64, u64)> = HashMap::new();
    let mut total_arr_max = 0u64;
    let mut total_arr_cdo = 0u64;
    let mut total_arr_slack = 0u64;
    for ((_, pname), &(cnt, max_b, num_b, cdo_b, sl_b)) in &arr_totals {
        total_arr_max += max_b;
        total_arr_cdo += cdo_b;
        total_arr_slack += sl_b;
        let e = by_prop.entry(pname.clone()).or_insert((0, 0, 0, 0, 0));
        e.0 += cnt;
        e.1 += max_b;
        e.2 += num_b;
        e.3 += cdo_b;
        e.4 += sl_b;
    }
    let _ = writeln!(
        out,
        "UArrayProperty Totals (non-CAS): max={:.1} MB  cdo_identical={:.1} MB  slack={:.1} MB",
        mb(total_arr_max),
        mb(total_arr_cdo),
        mb(total_arr_slack),
    );
    let mut prop_v: Vec<_> = by_prop.into_iter().collect();
    prop_v.sort_by(|a, b| b.1.1.cmp(&a.1.1));
    let _ = writeln!(out, "Top 30 UArrayProperty names (across all classes):");
    let _ = writeln!(out, "  {:<44} {:>8} {:>8} {:>8} {:>8}", "property", "count", "max_MB", "cdo_MB", "slack_MB");
    for (pname, (cnt, max_b, _, cdo_b, sl_b)) in prop_v.iter().take(30) {
        let _ = writeln!(
            out,
            "  {:<44} {:>8} {:>8.2} {:>8.2} {:>8.2}",
            pname,
            cnt,
            mb(*max_b),
            mb(*cdo_b),
            mb(*sl_b),
        );
    }
    let mut cls_prop_v: Vec<_> = arr_totals.into_iter().collect();
    cls_prop_v.sort_by(|a, b| b.1.1.cmp(&a.1.1));
    let _ = writeln!(out, "Top 20 (UClass, UArrayProperty) pairs:");
    for ((cname, pname), (cnt, max_b, _, cdo_b, sl_b)) in cls_prop_v.iter().take(20) {
        let _ = writeln!(
            out,
            "  {:<36} {:<28} {:>7} {:>7.2}M cdo={:>6.2}M sl={:>5.2}M",
            cname,
            pname,
            cnt,
            mb(*max_b),
            mb(*cdo_b),
            mb(*sl_b),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_smaps_rollup_fields() {
        let sample = "\
00400000-7fff00000000 ---p 00000000 00:00 0 [rollup]
Rss:             4150596 kB
Pss:             4084368 kB
Shared_Clean:      76940 kB
Shared_Dirty:          0 kB
Private_Clean:     21660 kB
Private_Dirty:   4051996 kB
Referenced:      2150148 kB
Anonymous:       4053776 kB
Swap:             260124 kB
SwapPss:          260124 kB
";
        let r = parse_smaps_rollup(sample);
        assert_eq!(r.rss_kb, 4_150_596);
        assert_eq!(r.pss_kb, 4_084_368);
        assert_eq!(r.shared_clean_kb, 76_940);
        assert_eq!(r.private_dirty_kb, 4_051_996);
        assert_eq!(r.swap_pss_kb, 260_124);
    }

    #[test]
    fn convex_hull_data_size_matches_physx_formula() {
        // 8 verts, 6 polys, 12 edges (no edge8 flag), 24 indices:
        // 6*20 + 8*15 + 24 + 12*2 = 120 + 120 + 24 + 24 = 288
        assert_eq!(convex_hull_data_size(8, 6, 12, 24), 288);
        // Same with bit 15 (edge8 flag) + unaligned indices (25):
        // 288 + 1 + 12*4 = 337 -> rounded up to 4 = 340
        assert_eq!(convex_hull_data_size(8, 6, 0x8000 | 12, 25), 340);
    }

    #[test]
    fn relocate_dt_tile_pointers_updates_all_interior_fields_and_clears_free_flag() {
        let mut tile = [0u8; DT_MESH_TILE_SIZE];
        let base = tile.as_mut_ptr() as usize;
        let old_data: usize = 0x1000_0000;
        let new_data: usize = 0x7000_0000;
        let data_size: usize = 4096;
        // Set interior pointers at known byte offsets inside old_data, with bvTree (+0x40) = NULL.
        let test_offs: [(usize, usize); 12] = [
            (0x08, old_data),
            (0x10, old_data + 0x74),
            (0x18, old_data + 0x120),
            (0x20, old_data + 0x300),
            (0x28, old_data + 0x500),
            (0x30, old_data + 0x600),
            (0x38, old_data + 0x700),
            (0x40, 0), // bvTree = NULL must stay NULL
            (0x48, old_data + 0x800),
            (0x50, old_data + 0x900),
            (0x70, old_data + 0xa00),
            (0x78, old_data + data_size), // end-of-buffer empty sub-slice must relocate too
        ];
        unsafe {
            for (off, val) in test_offs {
                *((base + off) as *mut usize) = val;
            }
            *((base + DT_TILE_DATA_OFF) as *mut usize) = old_data;
            *((base + DT_TILE_DATA_SIZE_OFF) as *mut i32) = data_size as i32;
            *((base + DT_TILE_FLAGS_OFF) as *mut i32) = 0x05; // DT_TILE_FREE_DATA | bit 2
            relocate_dt_tile_pointers(base, old_data, data_size, new_data);
            assert_eq!(*((base + DT_TILE_DATA_OFF) as *const usize), new_data);
            assert_eq!(*((base + DT_TILE_FLAGS_OFF) as *const i32), 0x04);
            assert_eq!(*((base + 0x08) as *const usize), new_data);
            assert_eq!(*((base + 0x10) as *const usize), new_data + 0x74);
            assert_eq!(*((base + 0x40) as *const usize), 0);
            assert_eq!(*((base + 0x78) as *const usize), new_data + data_size);
        }
    }
}

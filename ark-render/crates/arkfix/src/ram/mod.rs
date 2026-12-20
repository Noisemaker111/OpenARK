//! Server RAM audit, jemalloc stats/profile trigger, and Wave 1–3 root memory reduction (`crates/arkfix/src/ram`).
pub mod cas;
pub mod cold;
pub mod cold_sets;
pub mod hibernation;
pub mod foliage;
pub mod ism_physx;
pub mod malloc_opt;
pub mod reload_prefault;
pub mod trim;

use crate::hook::Prologue;
use crate::hotswap::attach_hook;
use crate::{BIT_RAM_CAS, BIT_RAM_OPT, active};
use ark_contracts::kv::{atomic_write_logged, json_escape};
use ark_contracts::paths::{LIVEMODS_LOADED_JSON, resolve_state_dir};
use ark_server_abi::offsets::{
    ACTOR_ROOT_COMPONENT, ANIM_SEQ_SERIALIZE as ANIM_SEQ_SERIALIZE_ADDR, ANIM_SEQ_SERIALIZE_PROLOGUE,
    ANIM_TRACK_TO_SKEL_MAP_OFF, ARRAY_INNER, BOOL_BYTE_MASK, BOOL_BYTE_OFFSET, CLASS_CDO, DT_ALLOC_FUNC_PTR,
    DT_FREE_FUNC_PTR, FMEMORY_FREE, GAMEMODE_LAST_SAVE_TIME, GOBJ_LINKER_ARRAY, GUOBJECT_CHUNKS, GUOBJECT_NUM,
    HISM_SERIALIZE_TREE as HISM_SERIALIZE_TREE_ADDR, HISM_SERIALIZE_TREE_PROLOGUE, INVALID_OBJ_FLAGS,
    ISM_SERIALIZE as ISM_SERIALIZE_ADDR, ISM_SERIALIZE_PROLOGUE, NAMES_PTR, OBJ_CLASS, OBJ_FLAGS, OBJ_NAME, OBJ_OUTER,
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
        && active(BIT_RAM_CAS)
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
    ok += hibernation::activate();
    ok
}

pub(crate) fn deactivate() {
    cold::shutdown();
    hibernation::deactivate();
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
        hibernation::mark_boot_ready();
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
    hibernation::mark_boot_ready();
    if active(BIT_RAM_OPT) {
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
        unsafe { trim::collect_garbage_full() };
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
    let (px_statics, px_dynamics) = unsafe { ism_physx::game_world_px_actor_counts() };
    eprintln!(
        "arkfix: ram boot summary: zero_hdr={} hot_arena={:?} telemetry_skip={} ov_slack_freed={:.1}M mat_expr_freed={:.1}M ism_resp_freed={:.1}M nav_links_freed={:.1}M linker_slack={:.1}M zone_freed={:.1}M hash_slack={:.1}M spawn_log_freed={:.1}M wave7b(psc_del={} audio_del={} snap_freed={:.1}M cdo_arr_freed={:.1}M) hibernation(parked={} {}) foliage(lazy_isms={} octree_isms={} deferred={} mat={} grid={}) ism_physx(isms={} pure={} mixed={} deferred={} solid={} det={} bvh={} grid={} px_static={} px_dyn={}) cas(anim={:.1}M hf={:.1}M tri={:.1}M rtree={:.1}M cvx={:.1}M hism={:.1}M ism={:.1}M nav={:.1}M/{}t script={:.1}M total={:.1}M hits={}/{} file={:.1}M)",
        malloc_opt::is_cas_free_safe(),
        hot_arena,
        TELEMETRY_SKIPPED.load(Ordering::Relaxed),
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
        hibernation::parked_count(gm),
        hibernation::stats_line(),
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
        hibernation::mark_boot_ready();
        POST_STASIS_TRIM_DONE.store(true, Ordering::Release);
    }
    hibernation::on_tick(gm);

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
        let (_ov_c, ov_b) = unsafe { trim::shrink_all_overlapping_infos() };
        let (pn, an) = unsafe { trim::destroy_dead_headless_visual_components() };
        if pn + an > 0 {
            unsafe { trim::collect_garbage_full() };
        }
        let (_hc, hb) = unsafe { trim::shrink_uobject_hash_tables() };
        cas::drop_cold_pages_global();
        purge_jemalloc_arenas();
        eprintln!(
            "arkfix: ram post-stasis trim: ov_slack_freed={:.1}M hash_slack_freed={:.1}M; scheduling cold reclaim (+5s clear, +15s observe)",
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


mod audit;
#[allow(unused_imports)]
pub use audit::{SmapsRollup, parse_smaps_rollup};
use audit::{MallctlFn, mb, run_audit};

#[cfg(test)]
mod tests;

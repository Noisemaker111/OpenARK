//! Wave 2 in-memory trimming: stasised wild dino `UAnimInstance` release, `OverlappingInfos` slack shrink, and GC.
//!
//! Verified Linux ShooterGameServer (v361.7) facts:
//! - `APrimalDinoCharacter::HandleUnstasised` (0xa9a900, +0x4c6..0x4de) unconditionally restores
//!   `Mesh->SetAnimInstanceClass(CDO->Mesh->AnimBlueprintGeneratedClass)` on every unstasis.
//! - `USkeletalMeshComponent::SetAnimInstanceClass` (0x2849e70) with `NewClass = NULL` zeroes
//!   `[Mesh + 0x968]` (`AnimBlueprintGeneratedClass`) and `[Mesh + 0x970]` (`AnimScriptInstance`),
//!   allowing `CollectGarbage` (0x1cdb910) to reclaim ~26,800 stasised wild dino `UAnimInstance`s (~180 MB).
//! - `UPrimitiveComponent::OverlappingInfos` (+0x4f8 data, +0x500 num, +0x504 max, stride 0x98) holds
//!   significant power-of-2 growth slack after `LoadWorld` `UpdateOverlaps`; shrinking `Max -> Num`
//!   preserves every overlap entry verbatim while returning slack to `jemalloc`.
use super::{cas, malloc_opt};
use crate::hook::Prologue;
use crate::hotswap::attach_hook;
use crate::{BIT_RAM_OPT, active};
use ark_server_abi::offsets::{
    ACTOR_OWNED_COMPONENTS, ACTOR_ROOT_COMPONENT, ACTOR_STASIS_BIT, ACTOR_STASIS_OFF, ACTOR_TEAM, ARRAY_INNER,
    CLASS_CDO, COLLECT_GARBAGE as COLLECT_GARBAGE_ADDR, DINO_STASIS as DINO_STASIS_ADDR, DINO_STASIS_PROLOGUE,
    FMEMORY_FREE, FMEMORY_REALLOC as FMEMORY_REALLOC_ADDR, GOBJ_LINKER_ARRAY, GUOBJECT_CHUNKS, GUOBJECT_NUM,
    INVALID_OBJ_FLAGS, MAT_EXPR_MENU_CATEGORIES_OFF, OBJ_CLASS, OBJ_FLAGS, OBJ_NAME, OBJ_OUTER, PROP_ELEM_SIZE,
    PROP_LINK_NEXT, PROP_OFFSET, PSC_PRESERVE_DEDI_BIT, PSC_PRESERVE_DEDI_BYTE_OFF, SCENE_COMP_ATTACH_CHILDREN,
    SCENE_COMP_DESTROY_COMPONENT, SET_ANIM_INSTANCE_CLASS as SET_ANIM_INSTANCE_CLASS_ADDR,
    SPAWN_ACTOR_DEBUG_LOG_ARRAY, SPAWN_ACTOR_DEBUG_LOG_BRANCH, SPAWN_ACTOR_DEBUG_LOG_BRANCH_ORIG,
    SPAWN_ACTOR_DEBUG_LOG_BRANCH_SKIP, STRUCT_PROPERTY_LINK, STRUCT_PROP_STRUCT, STRUCT_SUPER,
    UOBJ_HASH_TABLES_CLASS_TO_CHILD, UOBJ_HASH_TABLES_CLASS_TO_OBJ, UOBJ_HASH_TABLES_HASH,
    UOBJ_HASH_TABLES_HASH_OUTER, UOBJ_HASH_TABLES_OBJECT_OUTER, WILD_TEAM_MAX,
};
use ark_server_abi::reflect::fname_eq_ascii;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const CHAR_MESH_OFF: usize = 0x4f8;
const MESH_ANIM_CLASS_OFF: usize = 0x968;
const MESH_ANIM_INST_OFF: usize = 0x970;

const OVERLAP_DATA_OFF: usize = 0x4f8;
const OVERLAP_NUM_OFF: usize = 0x500;
const OVERLAP_MAX_OFF: usize = 0x504;
const OVERLAP_STRIDE: usize = 0x98;
/// Minimum allocation size (`16 KiB` = jemalloc large-object boundary) for in-place `realloc` shrinking.
/// Below 16 KiB, shrinking across jemalloc small size-class slabs moves objects to a different slab class
/// while leaving holes in the original slabs (increasing `active`/`Rss` instead of returning OS pages).
/// Full frees (`num == 0` / empty `TSet`) always run regardless of size because they allocate nothing.
const JEMALLOC_LARGE_CLASS_BYTES: usize = 16 * 1024;

/// Verified Linux `UMaterialExpression` destructor (`0x2b4e700`, unwind `0x2b4e7f8..0x2b4e865`):
/// - `+0x40`: `FString Desc` (editor comment, never read on headless dedicated server)
/// - `+0x68`: `TArray<FExpressionOutput> Outputs` (stride `0x28`, `+0x00` is `FString OutputName`)
const MAT_EXPR_DESC_OFF: usize = 0x40;
const MAT_EXPR_OUTPUTS_OFF: usize = 0x68;
const MAT_EXPR_OUTPUT_STRIDE: usize = 0x28;

/// Verified Linux `ANPCZoneManager` offsets (`0x970630..0x97084e`):
/// - `+0x480`: `TArray<FLinkedZoneSpawnVolumeEntry> LinkedZoneSpawnVolumeEntries` (stride `0x30`, inner floor array at `+0x08`)
/// - `+0x490`: `TArray<AActor*> DefaultZoneSpawnVolumeFloors` (stride `8`)
const NPC_ZONE_ENTRIES_OFF: usize = 0x480;
const NPC_ZONE_ENTRY_STRIDE: usize = 0x30;
const NPC_ZONE_ENTRY_FLOORS_OFF: usize = 0x08;
const NPC_ZONE_DEFAULT_FLOORS_OFF: usize = 0x490;

static DINO_STASIS_ORIG: AtomicUsize = AtomicUsize::new(0);
static STAT_STASIS_ANIMS_CLEARED: AtomicU64 = AtomicU64::new(0);
static STAT_OVERLAP_SLACK_FREED: AtomicU64 = AtomicU64::new(0);
static STAT_MAT_EXPR_FREED: AtomicU64 = AtomicU64::new(0);
static STAT_LINKER_SLACK_FREED: AtomicU64 = AtomicU64::new(0);
static STAT_ZONE_SLACK_FREED: AtomicU64 = AtomicU64::new(0);
static STAT_ZONE_DEDUP_FREED: AtomicU64 = AtomicU64::new(0);
static STAT_PSC_DESTROYED: AtomicU64 = AtomicU64::new(0);
static STAT_AUDIO_DESTROYED: AtomicU64 = AtomicU64::new(0);
static STAT_SNAPSHOT_FREED: AtomicU64 = AtomicU64::new(0);
static STAT_CDO_ARR_DEDUP_FREED: AtomicU64 = AtomicU64::new(0);
static STAT_MENU_CAT_FREED: AtomicU64 = AtomicU64::new(0);
static STAT_HASH_TABLES_FREED: AtomicU64 = AtomicU64::new(0);
static STAT_SPAWN_LOG_FREED: AtomicU64 = AtomicU64::new(0);
static SPAWN_LOG_PATCHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[inline]
unsafe fn set_anim_instance_class(mesh: usize, new_class: usize) {
    let f: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(SET_ANIM_INSTANCE_CLASS_ADDR) };
    f(mesh, new_class);
}

#[inline]
pub unsafe fn collect_garbage_full() {
    let f: extern "C" fn(u32, bool) = unsafe { std::mem::transmute(COLLECT_GARBAGE_ADDR) };
    f(0, true);
}

/// Checks if a wild dino's CDO has a non-null `Mesh->AnimBlueprintGeneratedClass` so
/// `APrimalDinoCharacter::HandleUnstasised` is guaranteed to restore it cleanly on unstasis.
unsafe fn cdo_has_anim_class(dino: usize) -> bool {
    let cls = unsafe { *((dino + OBJ_CLASS) as *const usize) };
    if cls < 0x10000 {
        return false;
    }
    let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
    if cdo < 0x10000 {
        return false;
    }
    let cdo_mesh = unsafe { *((cdo + CHAR_MESH_OFF) as *const usize) };
    if cdo_mesh < 0x10000 {
        return false;
    }
    unsafe { *((cdo_mesh + MESH_ANIM_CLASS_OFF) as *const usize) >= 0x10000 }
}

unsafe fn maybe_release_wild_dino_anim(dino: usize) -> bool {
    if dino < 0x10000 {
        return false;
    }
    let flags = unsafe { *((dino + OBJ_FLAGS) as *const u32) };
    if (flags & INVALID_OBJ_FLAGS) != 0 {
        return false;
    }
    let stasised = (unsafe { *((dino + ACTOR_STASIS_OFF) as *const u8) } & ACTOR_STASIS_BIT) != 0;
    if !stasised {
        return false;
    }
    let team = unsafe { *((dino + ACTOR_TEAM) as *const i32) };
    if team >= WILD_TEAM_MAX {
        return false;
    }
    let mesh = unsafe { *((dino + CHAR_MESH_OFF) as *const usize) };
    if mesh < 0x10000 {
        return false;
    }
    let anim_inst = unsafe { *((mesh + MESH_ANIM_INST_OFF) as *const usize) };
    if anim_inst < 0x10000 {
        return false;
    }
    if !unsafe { cdo_has_anim_class(dino) } {
        return false;
    }
    unsafe { set_anim_instance_class(mesh, 0) };
    STAT_STASIS_ANIMS_CLEARED.fetch_add(1, Ordering::Relaxed);
    true
}

extern "C" fn hook_dino_stasis(dino: usize) {
    let orig: extern "C" fn(usize) = unsafe { std::mem::transmute(DINO_STASIS_ORIG.load(Ordering::Relaxed)) };
    orig(dino);
    if active(BIT_RAM_OPT) {
        unsafe {
            maybe_release_wild_dino_anim(dino);
            destroy_dino_dead_visual_components(dino);
        }
    }
}

pub fn activate() -> u32 {
    let mut ok = 0u32;
    match unsafe {
        attach_hook(
            DINO_STASIS_ADDR,
            &Prologue(DINO_STASIS_PROLOGUE),
            hook_dino_stasis as *const () as usize,
            &DINO_STASIS_ORIG,
        )
    } {
        Ok(()) => {
            eprintln!("arkfix: APrimalDinoCharacter::Stasis releases wild dino AnimInstance on stasis");
            ok += 1;
        }
        Err(e) => {
            eprintln!("arkfix: skipped APrimalDinoCharacter::Stasis anim release: {e}");
        }
    }
    if active(BIT_RAM_OPT) {
        match unsafe { patch_spawn_actor_debug_log(true) } {
            Ok(()) => {
                eprintln!("arkfix: UWorld::SpawnActor skipped dead write-only debug FString leak (0x598e6d8)");
                ok += 1;
            }
            Err(e) => eprintln!("arkfix: skipped UWorld::SpawnActor debug log patch: {e}"),
        }
    }
    ok
}

pub fn deactivate() {
    if SPAWN_LOG_PATCHED.load(Ordering::Acquire) {
        let _ = unsafe { patch_spawn_actor_debug_log(false) };
    }
}

/// Patches `UWorld::SpawnActor` (`0x26f4f89`: `je 0x26f5021` -> `jmp 0x26f5021; nop`) to stop
/// appending `GetFullName()` to the dead write-only global `TArray<FString>` at `0x598e6d8`
/// (`58.3 MB` Gen2 / `38.8 MB` TheIsland leak, 0 readers anywhere in `ShooterGameServer`).
unsafe fn patch_spawn_actor_debug_log(enable: bool) -> Result<(), &'static str> {
    let addr = SPAWN_ACTOR_DEBUG_LOG_BRANCH;
    let cur = unsafe { std::slice::from_raw_parts(addr as *const u8, 6) };
    let (expected, target) = if enable {
        (&SPAWN_ACTOR_DEBUG_LOG_BRANCH_ORIG, &SPAWN_ACTOR_DEBUG_LOG_BRANCH_SKIP)
    } else {
        (&SPAWN_ACTOR_DEBUG_LOG_BRANCH_SKIP, &SPAWN_ACTOR_DEBUG_LOG_BRANCH_ORIG)
    };
    if cur == target {
        SPAWN_LOG_PATCHED.store(enable, Ordering::Release);
        return Ok(());
    }
    if cur != expected {
        return Err("SpawnActor debug log branch bytes do not match");
    }
    let page = addr & !4095;
    let end = (addr + 6 + 4095) & !4095;
    let len = end - page;
    unsafe {
        if libc::mprotect(page as *mut std::ffi::c_void, len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC)
            != 0
        {
            return Err("mprotect RWX failed");
        }
        std::ptr::copy_nonoverlapping(target.as_ptr(), addr as *mut u8, 6);
        libc::mprotect(page as *mut std::ffi::c_void, len, libc::PROT_READ | libc::PROT_EXEC);
    }
    SPAWN_LOG_PATCHED.store(enable, Ordering::Release);
    Ok(())
}

/// Drains and frees any existing leaked `FString`s in `0x598e6d8` (e.g. after hot-swapping into an
/// already-booted server where `UWorld::SpawnActor` already accumulated entries).
pub unsafe fn drain_spawn_actor_debug_log() -> u64 {
    let data = unsafe { *(SPAWN_ACTOR_DEBUG_LOG_ARRAY as *const usize) };
    let num = unsafe { *((SPAWN_ACTOR_DEBUG_LOG_ARRAY + 8) as *const i32) };
    let max = unsafe { *((SPAWN_ACTOR_DEBUG_LOG_ARRAY + 12) as *const i32) };
    if data < 0x10000 || num < 0 || max <= 0 || max > 50_000_000 {
        return 0;
    }
    let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    let mut freed = 0u64;
    for i in 0..(num as usize) {
        let elem = data + i * 16;
        let s_data = unsafe { *(elem as *const usize) };
        let s_max = unsafe { *((elem + 12) as *const i32) };
        if s_data >= 0x10000 && !cas::is_cas_ptr(s_data) && s_max > 0 && s_max <= 65536 {
            free_fn(s_data);
            freed += (s_max as u64) * 4;
        }
    }
    if !cas::is_cas_ptr(data) {
        free_fn(data);
        freed += (max as u64) * 16;
    }
    unsafe {
        *(SPAWN_ACTOR_DEBUG_LOG_ARRAY as *mut usize) = 0;
        *((SPAWN_ACTOR_DEBUG_LOG_ARRAY + 8) as *mut i32) = 0;
        *((SPAWN_ACTOR_DEBUG_LOG_ARRAY + 12) as *mut i32) = 0;
    }
    STAT_SPAWN_LOG_FREED.fetch_add(freed, Ordering::Relaxed);
    freed
}

fn class_is_a(cls: usize, target: &[u8], cache: &mut HashMap<usize, bool>) -> bool {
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

#[derive(Default, Debug, Clone, Copy)]
pub struct InspectSummary {
    pub skel_total: u64,
    pub skel_with_anim: u64,
    pub wild_dino_stasised_with_anim: u64,
    pub wild_dino_awake_with_anim: u64,
    pub tamed_dino_with_anim: u64,
    pub overlap_comps: u64,
    pub overlap_num_bytes: u64,
    pub overlap_max_bytes: u64,
    pub overlap_slack_bytes: u64,
}

/// Read-only inspection of stasised wild dino `AnimScriptInstance`s and `OverlappingInfos` slack.
pub unsafe fn inspect_trimmable() -> InspectSummary {
    let mut out = InspectSummary::default();
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return out;
    }
    let mut is_dino: HashMap<usize, bool> = HashMap::with_capacity(1024);
    let mut is_skel: HashMap<usize, bool> = HashMap::with_capacity(256);
    let mut is_prim: HashMap<usize, bool> = HashMap::with_capacity(512);

    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                if (flags & INVALID_OBJ_FLAGS) == 0 {
                    let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                    if cls >= 0x10000 {
                        if class_is_a(cls, b"SkeletalMeshComponent", &mut is_skel) {
                            out.skel_total += 1;
                            if unsafe { *((obj + MESH_ANIM_INST_OFF) as *const usize) } >= 0x10000 {
                                out.skel_with_anim += 1;
                            }
                        } else if class_is_a(cls, b"PrimalDinoCharacter", &mut is_dino) {
                            let mesh = unsafe { *((obj + CHAR_MESH_OFF) as *const usize) };
                            if mesh >= 0x10000 && unsafe { *((mesh + MESH_ANIM_INST_OFF) as *const usize) } >= 0x10000 {
                                let team = unsafe { *((obj + ACTOR_TEAM) as *const i32) };
                                let stasised = (unsafe { *((obj + ACTOR_STASIS_OFF) as *const u8) } & ACTOR_STASIS_BIT) != 0;
                                if team >= WILD_TEAM_MAX {
                                    out.tamed_dino_with_anim += 1;
                                } else if stasised {
                                    out.wild_dino_stasised_with_anim += 1;
                                } else {
                                    out.wild_dino_awake_with_anim += 1;
                                }
                            }
                        }
                        if class_is_a(cls, b"PrimitiveComponent", &mut is_prim) {
                            let data = unsafe { *((obj + OVERLAP_DATA_OFF) as *const usize) };
                            let num = unsafe { *((obj + OVERLAP_NUM_OFF) as *const i32) };
                            let max = unsafe { *((obj + OVERLAP_MAX_OFF) as *const i32) };
                            if data >= 0x10000 && num >= 0 && max >= num && max <= 1_000_000 {
                                out.overlap_comps += 1;
                                let nb = num as u64 * OVERLAP_STRIDE as u64;
                                let mb = max as u64 * OVERLAP_STRIDE as u64;
                                out.overlap_num_bytes += nb;
                                out.overlap_max_bytes += mb;
                                out.overlap_slack_bytes += mb - nb;
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    out
}

/// Releases `AnimScriptInstance` on every currently stasised wild dino and runs a full GC pass.
pub unsafe fn trim_all_stasised_wild_dino_anims() -> u64 {
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return 0;
    }
    let mut is_dino: HashMap<usize, bool> = HashMap::with_capacity(1024);
    let mut cleared = 0u64;
    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                if cls >= 0x10000 && class_is_a(cls, b"PrimalDinoCharacter", &mut is_dino) {
                    if unsafe { maybe_release_wild_dino_anim(obj) } {
                        cleared += 1;
                    }
                }
            }
        }
        i += 1;
    }
    if cleared > 0 {
        unsafe { collect_garbage_full() };
    }
    cleared
}

/// Shrinks `UPrimitiveComponent::OverlappingInfos` capacity (`Max -> Num`) across all live components.
/// Zero gameplay change: preserves every active overlap entry identically while returning slack to jemalloc.
pub unsafe fn shrink_all_overlapping_infos() -> (u64, u64) {
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return (0, 0);
    }
    let realloc_fn: extern "C" fn(usize, usize, u32) -> usize = unsafe { std::mem::transmute(FMEMORY_REALLOC_ADDR) };
    let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    let mut is_prim: HashMap<usize, bool> = HashMap::with_capacity(512);
    let mut shrunk_comps = 0u64;
    let mut freed_bytes = 0u64;

    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                if (flags & INVALID_OBJ_FLAGS) == 0 {
                    let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                    if cls >= 0x10000 && class_is_a(cls, b"PrimitiveComponent", &mut is_prim) {
                        let data = unsafe { *((obj + OVERLAP_DATA_OFF) as *const usize) };
                        let num = unsafe { *((obj + OVERLAP_NUM_OFF) as *const i32) };
                        let max = unsafe { *((obj + OVERLAP_MAX_OFF) as *const i32) };
                        if data >= 0x10000 && !cas::is_cas_ptr(data) && num >= 0 && max > num && max <= 1_000_000 {
                            let slack = (max - num) as u64 * OVERLAP_STRIDE as u64;
                            if num == 0 {
                                free_fn(data);
                                unsafe {
                                    *((obj + OVERLAP_DATA_OFF) as *mut usize) = 0;
                                    *((obj + OVERLAP_MAX_OFF) as *mut i32) = 0;
                                }
                                shrunk_comps += 1;
                                freed_bytes += slack;
                            } else if (max as usize) * OVERLAP_STRIDE >= JEMALLOC_LARGE_CLASS_BYTES && slack >= 4096 {
                                let new_bytes = num as usize * OVERLAP_STRIDE;
                                let new_ptr = realloc_fn(data, new_bytes, 0);
                                if new_ptr >= 0x10000 {
                                    unsafe {
                                        *((obj + OVERLAP_DATA_OFF) as *mut usize) = new_ptr;
                                        *((obj + OVERLAP_MAX_OFF) as *mut i32) = num;
                                    }
                                    shrunk_comps += 1;
                                    freed_bytes += slack;
                                }
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    STAT_OVERLAP_SLACK_FREED.fetch_add(freed_bytes, Ordering::Relaxed);
    let _ = OBJ_OUTER;
    (shrunk_comps, freed_bytes)
}

/// Frees dead editor-only `UMaterialExpression::Outputs` and `Desc` arrays on headless servers.
/// Matches the exact destructor cleanup in Linux `0x2b4e7f8..0x2b4e865` (`~UMaterialExpression`).
pub unsafe fn trim_material_expression_editor_buffers() -> (u64, u64) {
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return (0, 0);
    }
    let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    let mut is_mat_expr: HashMap<usize, bool> = HashMap::with_capacity(512);
    let mut trimmed = 0u64;
    let mut freed_bytes = 0u64;

    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                if (flags & INVALID_OBJ_FLAGS) == 0 {
                    let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                    if cls >= 0x10000 && class_is_a(cls, b"MaterialExpression", &mut is_mat_expr) {
                        let mut did = false;
                        // 1. Free `Outputs` (`TArray<FExpressionOutput>` at +0x68, stride 0x28, OutputName FString at +0x00).
                        let out_data = unsafe { *((obj + MAT_EXPR_OUTPUTS_OFF) as *const usize) };
                        let out_num = unsafe { *((obj + MAT_EXPR_OUTPUTS_OFF + 8) as *const i32) };
                        let out_max = unsafe { *((obj + MAT_EXPR_OUTPUTS_OFF + 12) as *const i32) };
                        if out_data >= 0x10000
                            && !cas::is_cas_ptr(out_data)
                            && out_num >= 0
                            && out_max >= out_num
                            && out_max <= 4096
                        {
                            for k in 0..(out_num as usize) {
                                let elem = out_data + k * MAT_EXPR_OUTPUT_STRIDE;
                                let s_data = unsafe { *(elem as *const usize) };
                                let s_max = unsafe { *((elem + 12) as *const i32) };
                                if s_data >= 0x10000 && !cas::is_cas_ptr(s_data) && s_max > 0 && s_max <= 4096 {
                                    free_fn(s_data);
                                    freed_bytes += (s_max as u64) * 4;
                                }
                            }
                            free_fn(out_data);
                            freed_bytes += (out_max as u64) * (MAT_EXPR_OUTPUT_STRIDE as u64);
                            unsafe {
                                *((obj + MAT_EXPR_OUTPUTS_OFF) as *mut usize) = 0;
                                *((obj + MAT_EXPR_OUTPUTS_OFF + 8) as *mut i32) = 0;
                                *((obj + MAT_EXPR_OUTPUTS_OFF + 12) as *mut i32) = 0;
                            }
                            did = true;
                        }
                        // 2. Free `Desc` (`FString` at +0x40).
                        let desc_data = unsafe { *((obj + MAT_EXPR_DESC_OFF) as *const usize) };
                        let desc_num = unsafe { *((obj + MAT_EXPR_DESC_OFF + 8) as *const i32) };
                        let desc_max = unsafe { *((obj + MAT_EXPR_DESC_OFF + 12) as *const i32) };
                        if desc_data >= 0x10000
                            && !cas::is_cas_ptr(desc_data)
                            && desc_num >= 0
                            && desc_max >= desc_num
                            && desc_max <= 65536
                        {
                            free_fn(desc_data);
                            freed_bytes += (desc_max as u64) * 4;
                            unsafe {
                                *((obj + MAT_EXPR_DESC_OFF) as *mut usize) = 0;
                                *((obj + MAT_EXPR_DESC_OFF + 8) as *mut i32) = 0;
                                *((obj + MAT_EXPR_DESC_OFF + 12) as *mut i32) = 0;
                            }
                            did = true;
                        }
                        // 3. Wave 7B: free editor-only `MenuCategories` (`TArray<FString>` at +0x58, stride 16 B,
                        //    verified in Linux `UMaterialExpression::~UMaterialExpression` 0x2b4e828..0x2b4e859).
                        let mc_freed = unsafe { free_fstring_tarray(obj + MAT_EXPR_MENU_CATEGORIES_OFF, free_fn) };
                        if mc_freed > 0 {
                            freed_bytes += mc_freed;
                            STAT_MENU_CAT_FREED.fetch_add(mc_freed, Ordering::Relaxed);
                            did = true;
                        }
                        if did {
                            trimmed += 1;
                        }
                    }
                }
            }
        }
        i += 1;
    }
    STAT_MAT_EXPR_FREED.fetch_add(freed_bytes, Ordering::Relaxed);
    (trimmed, freed_bytes)
}

pub fn stats() -> (u64, u64) {
    (
        STAT_STASIS_ANIMS_CLEARED.load(Ordering::Relaxed),
        STAT_OVERLAP_SLACK_FREED.load(Ordering::Relaxed),
    )
}

pub fn mat_expr_freed_bytes() -> u64 {
    STAT_MAT_EXPR_FREED.load(Ordering::Relaxed)
}

/// Shrinks `GObjLinkerArray` (`0x595dfd8`, `TArray<FObjectLinkerInfo>`, stride 16 B) capacity `Max -> Num`.
/// Zero behavior change: preserves every slot `[0..Num]` verbatim while returning power-of-2 growth slack.
pub unsafe fn shrink_gobj_linker_array() -> u64 {
    let data = unsafe { *(GOBJ_LINKER_ARRAY as *const usize) };
    let num = unsafe { *((GOBJ_LINKER_ARRAY + 8) as *const i32) };
    let max = unsafe { *((GOBJ_LINKER_ARRAY + 12) as *const i32) };
    if data < 0x10000 || cas::is_cas_ptr(data) || num <= 0 || max <= num || max > 30_000_000 {
        return 0;
    }
    let slack = (max - num) as u64 * 16;
    if slack < 64 * 1024 {
        return 0;
    }
    let realloc_fn: extern "C" fn(usize, usize, u32) -> usize = unsafe { std::mem::transmute(FMEMORY_REALLOC_ADDR) };
    let new_bytes = (num as usize) * 16;
    let new_ptr = realloc_fn(data, new_bytes, 0);
    if new_ptr >= 0x10000 {
        unsafe {
            *(GOBJ_LINKER_ARRAY as *mut usize) = new_ptr;
            *((GOBJ_LINKER_ARRAY + 12) as *mut i32) = num;
        }
        STAT_LINKER_SLACK_FREED.fetch_add(slack, Ordering::Relaxed);
        return slack;
    }
    0
}

/// Shrinks and content-deduplicates `ANPCZoneManager::DefaultZoneSpawnVolumeFloors` (`+0x490`) and
/// each `LinkedZoneSpawnVolumeEntries[i].ZoneSpawnVolumeFloors` (`+0x08`).
///
/// Verified via disassembly (`ANPCZoneManager::BeginPlay` 0x3af84a..0x3af99b & `GetValidSpawnPoint`
/// 0x3b71b9..0x3b7485): `BeginPlay` copies `DefaultZoneSpawnVolumeFloors` into every empty
/// `LinkedZoneSpawnVolumeEntries[k].ZoneSpawnVolumeFloors` (creating thousands of identical copies
/// of the same `AActor*` floor list on Gen2 = ~103 MB), and after `BeginPlay` both arrays are
/// read-only (`Contains(HitActor)`).
///
/// Pass 1 collects all non-empty floor arrays and hashes their exact `AActor*` byte contents.
/// Pass 2 interns every duplicated array (count >= 2, bytes >= 32) into the process-local CoW
/// dedup pool inside the 16 GiB `ArkCas` window (`fast_ansi_free` no-op, `fast_ansi_realloc` CoW),
/// freeing the duplicate `jemalloc` heap buffers, and shrinks unique `>= 16 KiB` arrays `Max -> Num`.
pub unsafe fn shrink_npc_zone_floor_arrays() -> (u64, u64) {
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return (0, 0);
    }
    let realloc_fn: extern "C" fn(usize, usize, u32) -> usize = unsafe { std::mem::transmute(FMEMORY_REALLOC_ADDR) };
    let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    let can_dedup = malloc_opt::is_cas_free_safe() && cas::cas_base_ptr() != 0;
    let mut is_zone: HashMap<usize, bool> = HashMap::with_capacity(64);
    let mut shrunk = 0u64;
    let mut freed = 0u64;
    let mut dedup_freed = 0u64;

    struct FloorArr {
        arr_addr: usize,
        data: usize,
        num: i32,
        max: i32,
        key: (u64, u64, usize),
    }

    let hash_floor_bytes = |ptr: usize, nbytes: usize| -> (u64, u64, usize) {
        let s = unsafe { std::slice::from_raw_parts(ptr as *const u8, nbytes) };
        let mut h1 = 0xcbf2_9ce4_8422_2325u64;
        let mut h2 = 0x8422_2325_cbf2_9ce4u64;
        for chunk in s.chunks_exact(8) {
            let v = u64::from_le_bytes(chunk.try_into().unwrap());
            h1 = (h1 ^ v).wrapping_mul(0x1000_0000_01b3);
            h2 = h2.rotate_left(13).wrapping_add(v.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        }
        (h1, h2, nbytes)
    };

    let mut arrays: Vec<FloorArr> = Vec::with_capacity(4096);
    let mut key_counts: HashMap<(u64, u64, usize), u32> = HashMap::with_capacity(1024);

    let inspect_tarray = |arr_addr: usize,
                              shrunk: &mut u64,
                              freed: &mut u64,
                              arrays: &mut Vec<FloorArr>,
                              key_counts: &mut HashMap<(u64, u64, usize), u32>| {
        let data = unsafe { *(arr_addr as *const usize) };
        let num = unsafe { *((arr_addr + 8) as *const i32) };
        let max = unsafe { *((arr_addr + 12) as *const i32) };
        if data < 0x10000 || cas::is_cas_ptr(data) || num < 0 || max < num || max > 1_000_000 {
            return;
        }
        if num == 0 {
            if max > 0 {
                free_fn(data);
                unsafe {
                    *(arr_addr as *mut usize) = 0;
                    *((arr_addr + 12) as *mut i32) = 0;
                }
                *shrunk += 1;
                *freed += (max as u64) * 8;
            }
            return;
        }
        let nbytes = (num as usize) * 8;
        let key = if can_dedup && nbytes >= 32 {
            let k = hash_floor_bytes(data, nbytes);
            *key_counts.entry(k).or_insert(0) += 1;
            k
        } else {
            (0, 0, 0)
        };
        arrays.push(FloorArr { arr_addr, data, num, max, key });
    };

    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                if (flags & INVALID_OBJ_FLAGS) == 0 {
                    let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                    if cls >= 0x10000 && class_is_a(cls, b"NPCZoneManager", &mut is_zone) {
                        inspect_tarray(
                            obj + NPC_ZONE_DEFAULT_FLOORS_OFF,
                            &mut shrunk,
                            &mut freed,
                            &mut arrays,
                            &mut key_counts,
                        );
                        let ent_data = unsafe { *((obj + NPC_ZONE_ENTRIES_OFF) as *const usize) };
                        let ent_num = unsafe { *((obj + NPC_ZONE_ENTRIES_OFF + 8) as *const i32) };
                        if ent_data >= 0x10000 && ent_num > 0 && ent_num <= 100_000 {
                            for k in 0..(ent_num as usize) {
                                let entry = ent_data + k * NPC_ZONE_ENTRY_STRIDE;
                                inspect_tarray(
                                    entry + NPC_ZONE_ENTRY_FLOORS_OFF,
                                    &mut shrunk,
                                    &mut freed,
                                    &mut arrays,
                                    &mut key_counts,
                                );
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }

    for fa in arrays {
        let nbytes = (fa.num as usize) * 8;
        let is_dup = can_dedup && nbytes >= 32 && key_counts.get(&fa.key).copied().unwrap_or(0) >= 2;
        if is_dup {
            let slice = unsafe { std::slice::from_raw_parts(fa.data as *const u8, nbytes) };
            if let Some(shared) = cas::store_local_dedup(slice) {
                unsafe {
                    *(fa.arr_addr as *mut usize) = shared as usize;
                    *((fa.arr_addr + 12) as *mut i32) = fa.num;
                }
                free_fn(fa.data);
                shrunk += 1;
                dedup_freed += (fa.max as u64) * 8;
                continue;
            }
        }
        if fa.max > fa.num {
            let slack = (fa.max - fa.num) as u64 * 8;
            if (fa.max as usize) * 8 >= JEMALLOC_LARGE_CLASS_BYTES && slack >= 4096 {
                let new_ptr = realloc_fn(fa.data, nbytes, 0);
                if new_ptr >= 0x10000 {
                    unsafe {
                        *(fa.arr_addr as *mut usize) = new_ptr;
                        *((fa.arr_addr + 12) as *mut i32) = fa.num;
                    }
                    shrunk += 1;
                    freed += slack;
                }
            }
        }
    }

    STAT_ZONE_SLACK_FREED.fetch_add(freed, Ordering::Relaxed);
    STAT_ZONE_DEDUP_FREED.fetch_add(dedup_freed, Ordering::Relaxed);
    (shrunk, freed + dedup_freed)
}

pub fn zone_dedup_freed_bytes() -> u64 {
    STAT_ZONE_DEDUP_FREED.load(Ordering::Relaxed)
}

pub fn wave5_trim_stats() -> (u64, u64) {
    (
        STAT_LINKER_SLACK_FREED.load(Ordering::Relaxed),
        STAT_ZONE_SLACK_FREED.load(Ordering::Relaxed),
    )
}

pub fn wave6_trim_stats() -> (u64, u64, bool) {
    (
        STAT_HASH_TABLES_FREED.load(Ordering::Relaxed),
        STAT_SPAWN_LOG_FREED.load(Ordering::Relaxed),
        SPAWN_LOG_PATCHED.load(Ordering::Relaxed),
    )
}

/// Pure UE4 `TBitArray` (`FDefaultBitArrayAllocator`, 4 inline `u32` words at `+0x00`, secondary ptr
/// at `+0x10`, `NumBits` at `+0x18`, `MaxBits` at `+0x1c`) bit lookup inside a `TSet` (`+0x10`).
#[inline]
pub unsafe fn tset_slot_allocated(tset_addr: usize, idx: usize) -> bool {
    let num_bits = unsafe { *((tset_addr + 0x28) as *const i32) };
    if idx >= num_bits.max(0) as usize {
        return false;
    }
    let sec_ptr = unsafe { *((tset_addr + 0x20) as *const usize) };
    let words = if sec_ptr >= 0x10000 {
        sec_ptr as *const u32
    } else {
        (tset_addr + 0x10) as *const u32
    };
    let word = unsafe { *words.add(idx >> 5) };
    (word & (1u32 << (idx & 31))) != 0
}

/// Losslessly shrinks a UE4 `TSet` / `TMap` (`size = 0x50`):
/// - If `Num == NumFreeIndices` (0 live entries, e.g. GC-emptied `ClassToObjectListMap` bucket):
///   frees `Elements.Data`, `AllocationFlags.SecondaryData`, and `SecondaryHash` cleanly.
/// - Otherwise if `Elements.Max > Elements.Num`: reallocates `Elements.Data` from `Max -> Num`
///   without altering a single index, free-list link, allocation flag, or hash bucket.
unsafe fn shrink_tset_lossless(
    tset_addr: usize,
    elem_stride: usize,
    min_slack_bytes: u64,
    allow_empty_reset: bool,
    realloc_fn: extern "C" fn(usize, usize, u32) -> usize,
    free_fn: extern "C" fn(usize),
) -> u64 {
    if tset_addr < 0x10000 || elem_stride == 0 {
        return 0;
    }
    let data = unsafe { *(tset_addr as *const usize) };
    let num = unsafe { *((tset_addr + 0x08) as *const i32) };
    let max = unsafe { *((tset_addr + 0x0c) as *const i32) };
    let num_free = unsafe { *((tset_addr + 0x34) as *const i32) };
    if num < 0 || max < num || max > 30_000_000 || num_free < 0 || num_free > num {
        return 0;
    }
    let mut freed = 0u64;
    if allow_empty_reset && num == num_free && (max > 0 || unsafe { *((tset_addr + 0x40) as *const usize) } >= 0x10000) {
        if data >= 0x10000 && !cas::is_cas_ptr(data) {
            free_fn(data);
            freed += (max as u64) * (elem_stride as u64);
        }
        let sec_bits = unsafe { *((tset_addr + 0x20) as *const usize) };
        let max_bits = unsafe { *((tset_addr + 0x2c) as *const i32) };
        if sec_bits >= 0x10000 && !cas::is_cas_ptr(sec_bits) && max_bits > 0 && max_bits <= 60_000_000 {
            free_fn(sec_bits);
            freed += ((max_bits as u64 + 31) / 32) * 4;
        }
        let sec_hash = unsafe { *((tset_addr + 0x40) as *const usize) };
        let hash_sz = unsafe { *((tset_addr + 0x48) as *const i32) };
        if sec_hash >= 0x10000 && !cas::is_cas_ptr(sec_hash) && hash_sz > 0 && hash_sz <= 60_000_000 {
            free_fn(sec_hash);
            freed += (hash_sz as u64) * 4;
        }
        unsafe {
            *(tset_addr as *mut usize) = 0;
            *((tset_addr + 0x08) as *mut i32) = 0;
            *((tset_addr + 0x0c) as *mut i32) = 0;
            *((tset_addr + 0x10) as *mut [u32; 4]) = [0; 4];
            *((tset_addr + 0x20) as *mut usize) = 0;
            *((tset_addr + 0x28) as *mut i32) = 0;
            *((tset_addr + 0x2c) as *mut i32) = 128;
            *((tset_addr + 0x30) as *mut i32) = -1;
            *((tset_addr + 0x34) as *mut i32) = 0;
            *((tset_addr + 0x38) as *mut i32) = -1;
            *((tset_addr + 0x40) as *mut usize) = 0;
            *((tset_addr + 0x48) as *mut i32) = 0;
        }
        return freed;
    }
    if data >= 0x10000
        && !cas::is_cas_ptr(data)
        && max > num
        && num > 0
        && (max as usize).saturating_mul(elem_stride) >= JEMALLOC_LARGE_CLASS_BYTES
    {
        let slack = (max - num) as u64 * (elem_stride as u64);
        if slack >= min_slack_bytes {
            let new_ptr = realloc_fn(data, (num as usize) * elem_stride, 0);
            if new_ptr >= 0x10000 {
                unsafe {
                    *(tset_addr as *mut usize) = new_ptr;
                    *((tset_addr + 0x0c) as *mut i32) = num;
                }
                freed += slack;
            }
        }
    }
    freed
}

/// Losslessly shrinks `FUObjectHashTables` (`Hash`, `HashOuter`, `ObjectOuterMap`,
/// `ClassToObjectListMap`, `ClassToChildListMap`) and all ~395k inner `TSet<UObjectBase*>`s
/// (`Elements.Max -> Elements.Num` + reset GC-emptied inner sets).
/// Runs strictly on the game thread after boot / GC.
pub unsafe fn shrink_uobject_hash_tables() -> (u64, u64) {
    let realloc_fn: extern "C" fn(usize, usize, u32) -> usize = unsafe { std::mem::transmute(FMEMORY_REALLOC_ADDR) };
    let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    let mut inner_shrunk = 0u64;
    let mut freed = 0u64;

    // 1. Shrink outer maps' Elements slack (`Max -> Num`).
    for &(addr, stride) in &[
        (UOBJ_HASH_TABLES_HASH, 32usize),
        (UOBJ_HASH_TABLES_HASH_OUTER, 24usize),
        (UOBJ_HASH_TABLES_OBJECT_OUTER, 32usize),
        (UOBJ_HASH_TABLES_CLASS_TO_OBJ, 96usize),
        (UOBJ_HASH_TABLES_CLASS_TO_CHILD, 96usize),
    ] {
        freed += unsafe { shrink_tset_lossless(addr, stride, 4096, false, realloc_fn, free_fn) };
    }

    // 2. Shrink inner `FHashBucket` `TSet<UObjectBase*>`s in `Hash` and `ObjectOuterMap` (stride 32 B, bucket at +8).
    for &map_addr in &[UOBJ_HASH_TABLES_HASH, UOBJ_HASH_TABLES_OBJECT_OUTER] {
        let data = unsafe { *(map_addr as *const usize) };
        let num = unsafe { *((map_addr + 0x08) as *const i32) };
        if data >= 0x10000 && num > 0 && num <= 20_000_000 {
            for i in 0..(num as usize) {
                if !unsafe { tset_slot_allocated(map_addr, i) } {
                    continue;
                }
                let bucket = data + i * 32 + 8;
                let p0 = unsafe { *(bucket as *const usize) };
                let p1 = unsafe { *((bucket + 8) as *const usize) };
                // Verified in `HashObject` (0x1d485cd..0x1d48679): p0 == 0 && p1 != 0 means p1 is `*mut TSet<UObjectBase*>`.
                if p0 == 0 && p1 >= 0x10000 {
                    let b = unsafe { shrink_tset_lossless(p1, 16, 4096, true, realloc_fn, free_fn) };
                    if b > 0 {
                        inner_shrunk += 1;
                        freed += b;
                    }
                }
            }
        }
    }

    // 3. Shrink inner `TSet<UObjectBase*>`s in `ClassToObjectListMap` and `ClassToChildListMap` (stride 96 B, TSet at +8).
    for &map_addr in &[UOBJ_HASH_TABLES_CLASS_TO_OBJ, UOBJ_HASH_TABLES_CLASS_TO_CHILD] {
        let data = unsafe { *(map_addr as *const usize) };
        let num = unsafe { *((map_addr + 0x08) as *const i32) };
        if data >= 0x10000 && num > 0 && num <= 5_000_000 {
            for i in 0..(num as usize) {
                if !unsafe { tset_slot_allocated(map_addr, i) } {
                    continue;
                }
                let inner_tset = data + i * 96 + 8;
                let b = unsafe { shrink_tset_lossless(inner_tset, 16, 4096, true, realloc_fn, free_fn) };
                if b > 0 {
                    inner_shrunk += 1;
                    freed += b;
                }
            }
        }
    }

    STAT_HASH_TABLES_FREED.fetch_add(freed, Ordering::Relaxed);
    (inner_shrunk, freed)
}

/// Frees a `TArray<FString>` (each `FString` is `{ Data: usize, Num: i32, Max: i32 }`, 16 B, `wchar_t` = 4 B on Linux)
/// and zeroes the `TArray` header. Returns total freed bytes (inner `FString` buffers + outer array).
unsafe fn free_fstring_tarray(arr_addr: usize, free_fn: extern "C" fn(usize)) -> u64 {
    let data = unsafe { *(arr_addr as *const usize) };
    let num = unsafe { *((arr_addr + 8) as *const i32) };
    let max = unsafe { *((arr_addr + 12) as *const i32) };
    if data < 0x10000 || cas::is_cas_ptr(data) || num < 0 || max < num || max > 4096 {
        return 0;
    }
    let mut freed = 0u64;
    for k in 0..(num as usize) {
        let s_addr = data + k * 16;
        let s_data = unsafe { *(s_addr as *const usize) };
        let s_num = unsafe { *((s_addr + 8) as *const i32) };
        let s_max = unsafe { *((s_addr + 12) as *const i32) };
        if s_data >= 0x10000 && !cas::is_cas_ptr(s_data) && s_num >= 0 && s_max >= s_num && s_max <= 65536 {
            free_fn(s_data);
            freed += (s_max as u64) * 4;
        }
    }
    free_fn(data);
    freed += (max as u64) * 16;
    unsafe {
        *(arr_addr as *mut usize) = 0;
        *((arr_addr + 8) as *mut i32) = 0;
        *((arr_addr + 12) as *mut i32) = 0;
    }
    freed
}

/// Pure safety predicate for Wave 7B headless visual/audio component destruction (unit-tested).
#[inline]
pub fn is_safe_dead_visual_component(
    is_psc: bool,
    flags: u32,
    comp_flags_a0: u8,
    psc_preserve_byte: u8,
    attach_children_num: i32,
    is_root_comp: bool,
    owner_ok_for_psc: bool,
    owner_ok_for_audio: bool,
) -> bool {
    const RF_ARCHETYPE: u32 = 0x20;
    if (flags & (INVALID_OBJ_FLAGS | RF_ARCHETYPE)) != 0 {
        return false;
    }
    // Must be unregistered (bit 0 == 0) and non-replicated (bit 3 == 0).
    if (comp_flags_a0 & 0x09) != 0 {
        return false;
    }
    if attach_children_num != 0 || is_root_comp {
        return false;
    }
    if is_psc {
        if (psc_preserve_byte & PSC_PRESERVE_DEDI_BIT) != 0 {
            return false;
        }
        owner_ok_for_psc
    } else {
        owner_ok_for_audio
    }
}

/// Wave 7B: Destroys dead unregistered headless `UParticleSystemComponent`s & `UAudioComponent`s
/// that Wildcard's own `FailedToRegisterWithWorld` (`0x2bc7140` / `0x2538500`) intended to destroy
/// via `USceneComponent::DestroyComponent` (`0x27dc150`), before `AActor::IncrementalRegisterComponents`
/// (`0x2522a93`) short-circuited past it.
///
/// Must be called on the game thread right before `collect_garbage_full()`.
pub unsafe fn destroy_dead_headless_visual_components() -> (u64, u64) {
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return (0, 0);
    }
    let mut is_psc: HashMap<usize, bool> = HashMap::with_capacity(64);
    let mut is_audio: HashMap<usize, bool> = HashMap::with_capacity(64);
    let mut is_dino: HashMap<usize, bool> = HashMap::with_capacity(256);
    let mut is_buff: HashMap<usize, bool> = HashMap::with_capacity(256);
    let mut is_struct: HashMap<usize, bool> = HashMap::with_capacity(256);
    let mut is_emitter: HashMap<usize, bool> = HashMap::with_capacity(64);

    let mut targets: Vec<(usize, bool)> = Vec::with_capacity(65536);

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
                        let psc = class_is_a(cls, b"ParticleSystemComponent", &mut is_psc);
                        let aud = !psc && class_is_a(cls, b"AudioComponent", &mut is_audio);
                        if psc || aud {
                            let comp_a0 = unsafe { *((obj + 0xa0) as *const u8) };
                            let preserve_b = if psc {
                                unsafe { *((obj + PSC_PRESERVE_DEDI_BYTE_OFF) as *const u8) }
                            } else {
                                0
                            };
                            let n_children = unsafe { *((obj + SCENE_COMP_ATTACH_CHILDREN + 8) as *const i32) };
                            let outer = unsafe { *((obj + OBJ_OUTER) as *const usize) };
                            if outer >= 0x10000 {
                                let oflags = unsafe { *((outer + OBJ_FLAGS) as *const u32) };
                                if (oflags & (INVALID_OBJ_FLAGS | 0x20)) == 0 {
                                    let ocls = unsafe { *((outer + OBJ_CLASS) as *const usize) };
                                    if ocls >= 0x10000 {
                                        let is_root =
                                            unsafe { *((outer + ACTOR_ROOT_COMPONENT) as *const usize) } == obj;
                                        let ok_dino = class_is_a(ocls, b"PrimalDinoCharacter", &mut is_dino);
                                        let ok_buff = !ok_dino && class_is_a(ocls, b"PrimalBuff", &mut is_buff);
                                        let ok_psc = ok_dino
                                            || ok_buff
                                            || class_is_a(ocls, b"PrimalStructure", &mut is_struct)
                                            || class_is_a(ocls, b"Emitter", &mut is_emitter);
                                        let ok_aud = ok_dino || ok_buff;
                                        if is_safe_dead_visual_component(
                                            psc,
                                            flags,
                                            comp_a0,
                                            preserve_b,
                                            n_children,
                                            is_root,
                                            ok_psc,
                                            ok_aud,
                                        ) {
                                            targets.push((obj, psc));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }

    let destroy_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(SCENE_COMP_DESTROY_COMPONENT) };
    let mut psc_n = 0u64;
    let mut aud_n = 0u64;
    for (comp, is_p) in targets {
        let flags = unsafe { *((comp + OBJ_FLAGS) as *const u32) };
        if (flags & INVALID_OBJ_FLAGS) != 0 {
            continue;
        }
        destroy_fn(comp);
        if is_p {
            psc_n += 1;
        } else {
            aud_n += 1;
        }
    }
    STAT_PSC_DESTROYED.fetch_add(psc_n, Ordering::Relaxed);
    STAT_AUDIO_DESTROYED.fetch_add(aud_n, Ordering::Relaxed);
    (psc_n, aud_n)
}

/// Cleans any safe unregistered headless PSC/Audio components owned by a wild dino entering stasis,
/// keeping steady-state RAM flat as new wild dinos spawn over long uptime.
unsafe fn destroy_dino_dead_visual_components(dino: usize) {
    if dino < 0x10000 {
        return;
    }
    let flags = unsafe { *((dino + OBJ_FLAGS) as *const u32) };
    if (flags & INVALID_OBJ_FLAGS) != 0 {
        return;
    }
    let team = unsafe { *((dino + ACTOR_TEAM) as *const i32) };
    if team > WILD_TEAM_MAX {
        return;
    }
    let owned_data = unsafe { *((dino + ACTOR_OWNED_COMPONENTS) as *const usize) };
    let owned_num = unsafe { *((dino + ACTOR_OWNED_COMPONENTS + 8) as *const i32) };
    if owned_data < 0x10000 || owned_num <= 0 || owned_num > 512 {
        return;
    }
    let root = unsafe { *((dino + ACTOR_ROOT_COMPONENT) as *const usize) };
    let mut to_destroy = [0usize; 64];
    let mut to_psc = [false; 64];
    let mut count = 0usize;
    let mut cache_p: HashMap<usize, bool> = HashMap::new();
    let mut cache_a: HashMap<usize, bool> = HashMap::new();
    for k in 0..(owned_num as usize) {
        let comp = unsafe { *((owned_data + k * 8) as *const usize) };
        if comp < 0x10000 || comp == root {
            continue;
        }
        let cflags = unsafe { *((comp + OBJ_FLAGS) as *const u32) };
        if (cflags & (INVALID_OBJ_FLAGS | 0x20)) != 0 {
            continue;
        }
        let comp_a0 = unsafe { *((comp + 0xa0) as *const u8) };
        if (comp_a0 & 0x09) != 0 {
            continue;
        }
        let cls = unsafe { *((comp + OBJ_CLASS) as *const usize) };
        if cls < 0x10000 {
            continue;
        }
        let psc = class_is_a(cls, b"ParticleSystemComponent", &mut cache_p);
        let aud = !psc && class_is_a(cls, b"AudioComponent", &mut cache_a);
        if !psc && !aud {
            continue;
        }
        let preserve_b = if psc {
            unsafe { *((comp + PSC_PRESERVE_DEDI_BYTE_OFF) as *const u8) }
        } else {
            0
        };
        let n_children = unsafe { *((comp + SCENE_COMP_ATTACH_CHILDREN + 8) as *const i32) };
        if is_safe_dead_visual_component(psc, cflags, comp_a0, preserve_b, n_children, false, true, true)
            && count < to_destroy.len()
        {
            to_destroy[count] = comp;
            to_psc[count] = psc;
            count += 1;
        }
    }
    if count == 0 {
        return;
    }
    let destroy_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(SCENE_COMP_DESTROY_COMPONENT) };
    let mut p_n = 0u64;
    let mut a_n = 0u64;
    for idx in 0..count {
        let comp = to_destroy[idx];
        if (unsafe { *((comp + OBJ_FLAGS) as *const u32) } & INVALID_OBJ_FLAGS) == 0 {
            destroy_fn(comp);
            if to_psc[idx] {
                p_n += 1;
            } else {
                a_n += 1;
            }
        }
    }
    if p_n > 0 {
        STAT_PSC_DESTROYED.fetch_add(p_n, Ordering::Relaxed);
    }
    if a_n > 0 {
        STAT_AUDIO_DESTROYED.fetch_add(a_n, Ordering::Relaxed);
    }
}

unsafe fn find_array_prop(cls: usize, prop_name: &[u8]) -> Option<(usize, usize, usize)> {
    let mut p = unsafe { *((cls + STRUCT_PROPERTY_LINK) as *const usize) };
    let mut steps = 0;
    while p >= 0x10000 && steps < 4096 {
        if fname_eq_ascii(unsafe { *((p + OBJ_NAME) as *const i32) }, prop_name) {
            let pcls = unsafe { *((p + OBJ_CLASS) as *const usize) };
            if pcls >= 0x10000 && fname_eq_ascii(unsafe { *((pcls + OBJ_NAME) as *const i32) }, b"ArrayProperty") {
                let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
                let inner = unsafe { *((p + ARRAY_INNER) as *const usize) };
                if off >= 0 && inner >= 0x10000 {
                    let esz = unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) };
                    if esz > 0 && esz <= 4096 {
                        return Some((off as usize, esz as usize, inner));
                    }
                }
            }
        }
        p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        steps += 1;
    }
    None
}

/// Wave 7B: Empties `APrimalCharacter::SnapshotPoses` on NON-CDO live instances (leaving all CDOs
/// 100% untouched). Verified in `APrimalCharacter::StaticGetSnapshotPose` (`0x004e1704`): taxidermy
/// snapshot poses are ONLY ever read from `UClass::GetDefaultObject()`.
pub unsafe fn trim_non_cdo_snapshot_poses() -> (u64, u64) {
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return (0, 0);
    }
    let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    let mut is_char: HashMap<usize, bool> = HashMap::with_capacity(512);
    let mut snap_layout: Option<(usize, usize, usize, usize)> = None;
    let mut layout_failed = false;
    let mut trimmed = 0u64;
    let mut freed = 0u64;

    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                // STRICT: never touch CDO (0x10) or Archetype (0x20)!
                if (flags & (INVALID_OBJ_FLAGS | 0x20)) == 0 {
                    let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                    if cls >= 0x10000 && class_is_a(cls, b"PrimalCharacter", &mut is_char) {
                        if snap_layout.is_none() && !layout_failed {
                            if let Some((off, esz, inner)) = unsafe { find_array_prop(cls, b"SnapshotPoses") }
                                && esz == 64
                            {
                                let ustruct = unsafe { *((inner + STRUCT_PROP_STRUCT) as *const usize) };
                                let mut name_off: Option<usize> = None;
                                let mut ped_off: Option<usize> = None;
                                if ustruct >= 0x10000 {
                                    let mut sp = unsafe { *((ustruct + STRUCT_PROPERTY_LINK) as *const usize) };
                                    let mut ssteps = 0;
                                    while sp >= 0x10000 && ssteps < 64 {
                                        let poff = unsafe { *((sp + PROP_OFFSET) as *const i32) };
                                        if poff >= 0 {
                                            if fname_eq_ascii(unsafe { *((sp + OBJ_NAME) as *const i32) }, b"Name") {
                                                name_off = Some(poff as usize);
                                            } else if fname_eq_ascii(
                                                unsafe { *((sp + OBJ_NAME) as *const i32) },
                                                b"PedestalBone",
                                            ) {
                                                ped_off = Some(poff as usize);
                                            }
                                        }
                                        sp = unsafe { *((sp + PROP_LINK_NEXT) as *const usize) };
                                        ssteps += 1;
                                    }
                                }
                                if let (Some(no), Some(po)) = (name_off, ped_off)
                                    && no + 16 <= esz
                                    && po + 16 <= esz
                                {
                                    snap_layout = Some((off, esz, no, po));
                                } else {
                                    layout_failed = true;
                                }
                            } else {
                                layout_failed = true;
                            }
                        }
                        if let Some((arr_off, stride, name_off, ped_off)) = snap_layout {
                            let arr = obj + arr_off;
                            let data = unsafe { *(arr as *const usize) };
                            let num = unsafe { *((arr + 8) as *const i32) };
                            let max = unsafe { *((arr + 12) as *const i32) };
                            if data >= 0x10000 && !cas::is_cas_ptr(data) && num >= 0 && max >= num && max <= 256 {
                                for k in 0..(num as usize) {
                                    let elem = data + k * stride;
                                    for str_off in [name_off, ped_off] {
                                        let s_data = unsafe { *((elem + str_off) as *const usize) };
                                        let s_num = unsafe { *((elem + str_off + 8) as *const i32) };
                                        let s_max = unsafe { *((elem + str_off + 12) as *const i32) };
                                        if s_data >= 0x10000
                                            && !cas::is_cas_ptr(s_data)
                                            && s_num >= 0
                                            && s_max >= s_num
                                            && s_max <= 4096
                                        {
                                            free_fn(s_data);
                                            freed += (s_max as u64) * 4;
                                        }
                                    }
                                }
                                free_fn(data);
                                freed += (max as u64) * (stride as u64);
                                unsafe {
                                    *(arr as *mut usize) = 0;
                                    *((arr + 8) as *mut i32) = 0;
                                    *((arr + 12) as *mut i32) = 0;
                                }
                                trimmed += 1;
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    STAT_SNAPSHOT_FREED.fetch_add(freed, Ordering::Relaxed);
    (trimmed, freed)
}

/// Wave 7B: Deduplicates 5 proven 100%-CDO-identical read-only `APrimalCharacter` Blueprint config
/// `TArray` properties (`AnimationsPreventInput`, `FootStepSoundsPhysMat`, `DamageTypeAdjusters`,
/// `BoneDamageAdjusters`, `MeleeSwingSockets`) into the process-local CoW dedup pool (`LocalDedupPool`).
/// Every byte stays identical; `fast_ansi_free` is a no-op and `fast_ansi_realloc` transparently CoWs.
pub unsafe fn dedup_cdo_identical_dino_arrays() -> (u64, u64) {
    if !malloc_opt::is_cas_free_safe() || cas::cas_base_ptr() == 0 {
        return (0, 0);
    }
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return (0, 0);
    }
    const PROPS: [&[u8]; 5] = [
        b"AnimationsPreventInput",
        b"FootStepSoundsPhysMat",
        b"DamageTypeAdjusters",
        b"BoneDamageAdjusters",
        b"MeleeSwingSockets",
    ];
    let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    let mut is_char: HashMap<usize, bool> = HashMap::with_capacity(512);
    let mut props_by_cls: HashMap<usize, Vec<(usize, usize, usize, i32)>> = HashMap::with_capacity(512);
    let mut deduped = 0u64;
    let mut freed = 0u64;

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
                    if cls >= 0x10000 && class_is_a(cls, b"PrimalCharacter", &mut is_char) {
                        let list = props_by_cls.entry(cls).or_insert_with(|| {
                            let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
                            if cdo < 0x10000 {
                                return Vec::new();
                            }
                            let mut v = Vec::new();
                            for &pname in &PROPS {
                                if let Some((off, esz, _)) = unsafe { find_array_prop(cls, pname) } {
                                    let cdata = unsafe { *((cdo + off) as *const usize) };
                                    let cnum = unsafe { *((cdo + off + 8) as *const i32) };
                                    if cdata >= 0x10000 && cnum > 0 && (cnum as usize) * esz <= 65536 {
                                        v.push((off, esz, cdata, cnum));
                                    }
                                }
                            }
                            v
                        });
                        for &(off, esz, cdata, cnum) in list.iter() {
                            let arr = obj + off;
                            let data = unsafe { *(arr as *const usize) };
                            let num = unsafe { *((arr + 8) as *const i32) };
                            let max = unsafe { *((arr + 12) as *const i32) };
                            if data < 0x10000 || cas::is_cas_ptr(data) || num != cnum || max < num {
                                continue;
                            }
                            let nbytes = (num as usize) * esz;
                            let a = unsafe { std::slice::from_raw_parts(data as *const u8, nbytes) };
                            let b = unsafe { std::slice::from_raw_parts(cdata as *const u8, nbytes) };
                            if a == b
                                && let Some(shared) = cas::store_local_dedup(b)
                            {
                                unsafe {
                                    *(arr as *mut usize) = shared as usize;
                                    *((arr + 12) as *mut i32) = num;
                                }
                                free_fn(data);
                                deduped += 1;
                                freed += (max as u64) * (esz as u64);
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    STAT_CDO_ARR_DEDUP_FREED.fetch_add(freed, Ordering::Relaxed);
    (deduped, freed)
}

pub fn wave7b_trim_stats() -> (u64, u64, u64, u64, u64) {
    (
        STAT_PSC_DESTROYED.load(Ordering::Relaxed),
        STAT_AUDIO_DESTROYED.load(Ordering::Relaxed),
        STAT_MENU_CAT_FREED.load(Ordering::Relaxed),
        STAT_SNAPSHOT_FREED.load(Ordering::Relaxed),
        STAT_CDO_ARR_DEDUP_FREED.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tset_slot_allocated_reads_inline_and_secondary_bitarrays() {
        let mut tset = [0u8; 0x50];
        let base = tset.as_mut_ptr() as usize;
        unsafe {
            // Inline mode: bits 0, 5, 33 set; NumBits = 64
            *((base + 0x10) as *mut u32) = (1 << 0) | (1 << 5);
            *((base + 0x14) as *mut u32) = 1 << 1;
            *((base + 0x20) as *mut usize) = 0;
            *((base + 0x28) as *mut i32) = 64;
            assert!(tset_slot_allocated(base, 0));
            assert!(!tset_slot_allocated(base, 1));
            assert!(tset_slot_allocated(base, 5));
            assert!(tset_slot_allocated(base, 33));
            assert!(!tset_slot_allocated(base, 64));

            // Secondary heap mode: 256 bits with bit 200 set
            let mut heap_bits = [0u32; 8];
            heap_bits[200 >> 5] = 1u32 << (200 & 31);
            *((base + 0x20) as *mut usize) = heap_bits.as_ptr() as usize;
            *((base + 0x28) as *mut i32) = 256;
            assert!(!tset_slot_allocated(base, 0));
            assert!(tset_slot_allocated(base, 200));
            assert!(!tset_slot_allocated(base, 201));
        }
    }

    #[test]
    fn safe_dead_visual_component_predicate_enforces_all_guards() {
        assert!(is_safe_dead_visual_component(true, 0, 0x10, 0x00, 0, false, true, true));
        assert!(is_safe_dead_visual_component(false, 0, 0x10, 0x00, 0, false, true, true));
        assert!(!is_safe_dead_visual_component(true, 0x10, 0x10, 0x00, 0, false, true, true));
        assert!(!is_safe_dead_visual_component(true, 0x20, 0x10, 0x00, 0, false, true, true));
        assert!(!is_safe_dead_visual_component(true, 0x4000, 0x10, 0x00, 0, false, true, true));
        assert!(!is_safe_dead_visual_component(true, 0, 0x11, 0x00, 0, false, true, true));
        assert!(!is_safe_dead_visual_component(true, 0, 0x18, 0x00, 0, false, true, true));
        assert!(!is_safe_dead_visual_component(true, 0, 0x10, 0x04, 0, false, true, true));
        assert!(!is_safe_dead_visual_component(true, 0, 0x10, 0x00, 2, false, true, true));
        assert!(!is_safe_dead_visual_component(true, 0, 0x10, 0x00, 0, true, true, true));
        assert!(!is_safe_dead_visual_component(false, 0, 0x10, 0x00, 0, false, true, false));
        assert!(!is_safe_dead_visual_component(true, 0, 0x10, 0x00, 0, false, false, false));
    }

    #[test]
    fn free_fstring_tarray_frees_inner_strings_and_zeroes_header() {
        use std::sync::atomic::AtomicU64;
        static FREED_PTRS: AtomicU64 = AtomicU64::new(0);
        extern "C" fn mock_free(p: usize) {
            if p >= 0x10000 {
                FREED_PTRS.fetch_add(1, Ordering::Relaxed);
            }
        }
        FREED_PTRS.store(0, Ordering::Relaxed);
        let s1 = [0u32; 8];
        let s2 = [0u32; 16];
        #[repr(C)]
        struct FakeFString {
            data: usize,
            num: i32,
            max: i32,
        }
        let elems = [
            FakeFString { data: s1.as_ptr() as usize, num: 5, max: 8 },
            FakeFString { data: s2.as_ptr() as usize, num: 12, max: 16 },
        ];
        let mut arr = FakeFString { data: elems.as_ptr() as usize, num: 2, max: 4 };
        let bytes = unsafe { free_fstring_tarray(&mut arr as *mut FakeFString as usize, mock_free) };
        assert_eq!(FREED_PTRS.load(Ordering::Relaxed), 3); // 2 inner FStrings + 1 outer TArray
        assert_eq!(bytes, 8 * 4 + 16 * 4 + 4 * 16);
        assert_eq!(arr.data, 0);
        assert_eq!(arr.num, 0);
        assert_eq!(arr.max, 0);
    }
}

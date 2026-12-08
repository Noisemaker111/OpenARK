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
use super::cas;
use crate::hook::Prologue;
use crate::hotswap::attach_hook;
use crate::{BIT_RAM_OPT, active};
use ark_server_abi::offsets::{
    ACTOR_STASIS_BIT, ACTOR_STASIS_OFF, ACTOR_TEAM, CLASS_CDO, COLLECT_GARBAGE as COLLECT_GARBAGE_ADDR,
    DINO_STASIS as DINO_STASIS_ADDR, DINO_STASIS_PROLOGUE, FMEMORY_FREE, FMEMORY_REALLOC as FMEMORY_REALLOC_ADDR,
    GOBJ_LINKER_ARRAY, GUOBJECT_CHUNKS, GUOBJECT_NUM, INVALID_OBJ_FLAGS, OBJ_CLASS, OBJ_FLAGS, OBJ_NAME, OBJ_OUTER,
    SET_ANIM_INSTANCE_CLASS as SET_ANIM_INSTANCE_CLASS_ADDR, STRUCT_SUPER, WILD_TEAM_MAX,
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
        unsafe { maybe_release_wild_dino_anim(dino) };
    }
}

pub fn activate() -> u32 {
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
            1
        }
        Err(e) => {
            eprintln!("arkfix: skipped APrimalDinoCharacter::Stasis anim release: {e}");
            0
        }
    }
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
                            } else if slack >= 256 {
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

/// Shrinks `ANPCZoneManager::DefaultZoneSpawnVolumeFloors` (`+0x490`) and each
/// `LinkedZoneSpawnVolumeEntries[i].ZoneSpawnVolumeFloors` (`+0x08`) capacity `Max -> Num`.
/// Preserves every floor pointer verbatim while returning power-of-2 `Add()` slack.
pub unsafe fn shrink_npc_zone_floor_arrays() -> (u64, u64) {
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return (0, 0);
    }
    let realloc_fn: extern "C" fn(usize, usize, u32) -> usize = unsafe { std::mem::transmute(FMEMORY_REALLOC_ADDR) };
    let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    let mut is_zone: HashMap<usize, bool> = HashMap::with_capacity(64);
    let mut shrunk = 0u64;
    let mut freed = 0u64;

    let shrink_ptr_tarray = |arr_addr: usize, shrunk: &mut u64, freed: &mut u64| {
        let data = unsafe { *(arr_addr as *const usize) };
        let num = unsafe { *((arr_addr + 8) as *const i32) };
        let max = unsafe { *((arr_addr + 12) as *const i32) };
        if data < 0x10000 || cas::is_cas_ptr(data) || num < 0 || max <= num || max > 1_000_000 {
            return;
        }
        let slack = (max - num) as u64 * 8;
        if num == 0 {
            free_fn(data);
            unsafe {
                *(arr_addr as *mut usize) = 0;
                *((arr_addr + 12) as *mut i32) = 0;
            }
            *shrunk += 1;
            *freed += slack;
        } else if slack >= 256 {
            let new_ptr = realloc_fn(data, (num as usize) * 8, 0);
            if new_ptr >= 0x10000 {
                unsafe {
                    *(arr_addr as *mut usize) = new_ptr;
                    *((arr_addr + 12) as *mut i32) = num;
                }
                *shrunk += 1;
                *freed += slack;
            }
        }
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
                        shrink_ptr_tarray(obj + NPC_ZONE_DEFAULT_FLOORS_OFF, &mut shrunk, &mut freed);
                        let ent_data = unsafe { *((obj + NPC_ZONE_ENTRIES_OFF) as *const usize) };
                        let ent_num = unsafe { *((obj + NPC_ZONE_ENTRIES_OFF + 8) as *const i32) };
                        if ent_data >= 0x10000 && ent_num > 0 && ent_num <= 100_000 {
                            for k in 0..(ent_num as usize) {
                                let entry = ent_data + k * NPC_ZONE_ENTRY_STRIDE;
                                shrink_ptr_tarray(entry + NPC_ZONE_ENTRY_FLOORS_OFF, &mut shrunk, &mut freed);
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    STAT_ZONE_SLACK_FREED.fetch_add(freed, Ordering::Relaxed);
    (shrunk, freed)
}

pub fn wave5_trim_stats() -> (u64, u64) {
    (
        STAT_LINKER_SLACK_FREED.load(Ordering::Relaxed),
        STAT_ZONE_SLACK_FREED.load(Ordering::Relaxed),
    )
}

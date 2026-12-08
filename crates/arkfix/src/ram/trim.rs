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
    ACTOR_STASIS_BIT, ACTOR_STASIS_OFF, ACTOR_TEAM, CLASS_CDO, FMEMORY_FREE, GUOBJECT_CHUNKS, GUOBJECT_NUM,
    INVALID_OBJ_FLAGS, OBJ_CLASS, OBJ_FLAGS, OBJ_NAME, OBJ_OUTER, STRUCT_SUPER, WILD_TEAM_MAX,
};
use ark_server_abi::reflect::fname_eq_ascii;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const DINO_STASIS_ADDR: usize = 0xa9a170;
const DINO_STASIS_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53];
const SET_ANIM_INSTANCE_CLASS_ADDR: usize = 0x2849e70;
const COLLECT_GARBAGE_ADDR: usize = 0x1cdb910;
const FMEMORY_REALLOC_ADDR: usize = 0x1affe70;

const CHAR_MESH_OFF: usize = 0x4f8;
const MESH_ANIM_CLASS_OFF: usize = 0x968;
const MESH_ANIM_INST_OFF: usize = 0x970;

const OVERLAP_DATA_OFF: usize = 0x4f8;
const OVERLAP_NUM_OFF: usize = 0x500;
const OVERLAP_MAX_OFF: usize = 0x504;
const OVERLAP_STRIDE: usize = 0x98;

static DINO_STASIS_ORIG: AtomicUsize = AtomicUsize::new(0);
static STAT_STASIS_ANIMS_CLEARED: AtomicU64 = AtomicU64::new(0);
static STAT_OVERLAP_SLACK_FREED: AtomicU64 = AtomicU64::new(0);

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

pub fn stats() -> (u64, u64) {
    (
        STAT_STASIS_ANIMS_CLEARED.load(Ordering::Relaxed),
        STAT_OVERLAP_SLACK_FREED.load(Ordering::Relaxed),
    )
}

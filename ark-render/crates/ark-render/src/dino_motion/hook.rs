//! Synchronous `USkeletalMeshComponent::RefreshBoneTransforms` hook driving real-time
//! survivor FK/IK/finger poses on BOTH `Mesh` (3rd person, all players) and `Mesh1P` (1st person arms).
//!
//! When `!super::is_active()`, exits on ONE atomic load before touching any UE4 pointer or lock.
//! All game pointer reads and function calls go through `helpers/game-toolkit` (`GamePtr`, `GameFn`,
//! `OrigSlot`) with zero raw casts or transmutes.

use crate::game::field::{
    FMeshBoneInfo_Name, FMeshBoneInfo_ParentIndex, FReferenceSkeleton_RefBoneInfo,
    FReferenceSkeleton_RefBonePose, USkeletalMesh_RefSkeleton, USkeletalMeshComponent_LocalAtoms,
    USkeletalMeshComponent_SkeletalMesh, USkeletalMeshComponent_SpaceBases,
};
use crate::host::hook_detour as install_detour;
use crate::ue::{FString, read_fstring, sym};
use core::ffi::c_void;
use dino_motion::math::{Quat, Transform, Vec3};
use dino_motion::skeleton::{BoneInfo, Skeleton, SurvivorRig};
use game_toolkit::call::{GameFn, OrigSlot, fn_addr};
use game_toolkit::ptr::{GamePtr, Validity};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

const SYM_REFRESH_BONES: &str =
    "?RefreshBoneTransforms@USkeletalMeshComponent@@UEAAXPEAUFActorComponentTickFunction@@@Z";
const SYM_FILL_SPACE_BASES: &str =
    "?FillSpaceBases@USkeletalMeshComponent@@AEBAXPEBVUSkeletalMesh@@AEBV?$TArray@VFTransform@@V?$TSizedDefaultAllocator@$0CA@@@@@AEAV3@@Z";
const SYM_GET_OWNER: &str = "?GetOwner@UActorComponent@@QEBAPEAVAActor@@XZ";
const SYM_FMEMORY_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";

#[repr(C)]
#[derive(Clone, Copy)]
struct RawTArray {
    data: usize,
    num: i32,
    max: i32,
}

/// Verified 19-byte zero-branch prologue from `ShooterGame.exe` (`0x02c91bb0`).
const PROLOGUE_REFRESH_BONES: &[u8] = &[
    0x40, 0x55, 0x57, 0x41, 0x55, 0x41, 0x57, 0x48, 0x8d, 0x6c, 0x24, 0xc1, 0x48, 0x81, 0xec, 0xe8,
    0x00, 0x00, 0x00,
];

type RefreshBonesFn = unsafe extern "system" fn(*mut c_void, *mut c_void);
type FillSpaceBasesFn =
    unsafe extern "system" fn(*const c_void, *const c_void, *const c_void, *mut c_void);
type GetOwnerFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;

static INSTALLED: AtomicBool = AtomicBool::new(false);
static REFRESH_ORIG: OrigSlot<RefreshBonesFn> = OrigSlot::new();
static FILL_SPACE_ADDR: AtomicUsize = AtomicUsize::new(0);
static GET_OWNER_ADDR: AtomicUsize = AtomicUsize::new(0);

struct CachedRig {
    skel: Skeleton,
    rig: SurvivorRig,
    ref_cs: Vec<Transform>,
}

fn rig_cache() -> &'static Mutex<HashMap<usize, Option<CachedRig>>> {
    static C: OnceLock<Mutex<HashMap<usize, Option<CachedRig>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Installs the hook once (safe if called repeatedly; no-ops if symbols are absent).
pub fn install() {
    if INSTALLED.load(Ordering::Acquire) {
        return;
    }
    let (Some(refresh_addr), Some(fill_addr), Some(owner_addr)) =
        (sym(SYM_REFRESH_BONES), sym(SYM_FILL_SPACE_BASES), sym(SYM_GET_OWNER))
    else {
        crate::log("dino_motion: required skeletal-mesh symbols missing; hook skipped");
        return;
    };
    FILL_SPACE_ADDR.store(fill_addr, Ordering::Release);
    GET_OWNER_ADDR.store(owner_addr, Ordering::Release);
    match unsafe {
        install_detour(
            refresh_addr,
            PROLOGUE_REFRESH_BONES,
            fn_addr(refresh_bones_detour as RefreshBonesFn),
            REFRESH_ORIG.slot(),
        )
    } {
        Ok(_) => {
            INSTALLED.store(true, Ordering::Release);
            crate::log("dino_motion: RefreshBoneTransforms hook installed (off until enabled)");
        }
        Err(e) => crate::log(&format!("dino_motion: RefreshBoneTransforms hook failed: {e}")),
    }
}

/// Reads bone names and reference pose once per unique `USkeletalMesh*`.
unsafe fn build_cached_rig(skel_mesh: GamePtr<c_void>) -> Option<CachedRig> {
    let ref_skel_addr = skel_mesh.addr().checked_add(USkeletalMesh_RefSkeleton)?;
    let ref_skel = GamePtr::<c_void>::new(ref_skel_addr)?;
    let info_arr: RawTArray = ref_skel.read_at(FReferenceSkeleton_RefBoneInfo)?;
    let pose_arr: RawTArray = ref_skel.read_at(FReferenceSkeleton_RefBonePose)?;
    let n = info_arr.num as usize;
    if n == 0 || n > 512 || pose_arr.num as usize != n {
        return None;
    }
    let info_data = GamePtr::<u8>::new(info_arr.data)?;
    let pose_data = GamePtr::<Transform>::new(pose_arr.data)?;
    let mut bones = Vec::with_capacity(n);
    let mut ref_pose = Vec::with_capacity(n);
    // Stride of FMeshBoneInfo is 12 bytes (`FName` 8B + `i32` ParentIndex 4B).
    let entry_stride = FMeshBoneInfo_ParentIndex + 4;
    for i in 0..n {
        let entry = GamePtr::<u8>::new(info_data.addr().checked_add(i * entry_stride)?)?;
        let parent: i32 = entry.read_at(FMeshBoneInfo_ParentIndex)?;
        let fname_bits: u64 = entry.read_at(FMeshBoneInfo_Name)?;
        let name = fname_to_string_cached(fname_bits).unwrap_or_default();
        bones.push(BoneInfo { name, parent });
        let t: Transform = pose_data.read_at(i * core::mem::size_of::<Transform>())?;
        ref_pose.push(Transform::new(
            Quat::from_arr(t.rot).normalized(),
            Vec3::from_arr([t.trans[0], t.trans[1], t.trans[2]]),
            Vec3::from_arr([t.scale[0], t.scale[1], t.scale[2]]),
        ));
    }
    let skel = Skeleton { bones, ref_pose };
    let rig = SurvivorRig::from_skeleton(&skel)?;
    let ref_cs = skel.ref_space_bases();
    Some(CachedRig { skel, rig, ref_cs })
}

fn fname_to_string_cached(fname_bits: u64) -> Option<String> {
    type FNameToStr = unsafe extern "system" fn(*const u64, *mut FString);
    type FreeFn = unsafe extern "system" fn(*mut c_void);
    static F: OnceLock<Option<GameFn<FNameToStr>>> = OnceLock::new();
    static FREE: OnceLock<Option<GameFn<FreeFn>>> = OnceLock::new();
    let f = (*F.get_or_init(|| {
        sym("?ToString@FName@@QEBAXAEAVFString@@@Z").and_then(GameFn::from_addr)
    }))?;
    let mut fs = FString::empty();
    unsafe { (f.as_fn())(&fname_bits, &mut fs) };
    let out = read_fstring(&fs);
    if !fs.data.is_null() {
        if let Some(free) = *FREE.get_or_init(|| sym(SYM_FMEMORY_FREE).and_then(GameFn::from_addr)) {
            unsafe { (free.as_fn())(fs.data.cast()) };
        }
    }
    Some(out)
}

unsafe extern "system" fn refresh_bones_detour(this: *mut c_void, tick_fn: *mut c_void) {
    let Some(orig_fn) = REFRESH_ORIG.load() else { return };
    unsafe { orig_fn(this, tick_fn) };

    // The held Dino Book mid-act is posed by its own keyframes; any other mesh costs one load.
    let book_act = if crate::spell_book::dino_books_enabled() {
        crate::spell_book::held_mesh::act_for(this)
    } else {
        None
    };
    // The open map is held by the same arms, unless a book is in them.
    let map = book_act.is_none() && crate::map::held::holds(this);
    // Fast idle exit: a relaxed atomic load each for the map and for a running cast or discovery.
    if book_act.is_none() && !map && !super::is_active() {
        return;
    }
    let Some(comp) = GamePtr::<c_void>::from_ptr(this) else { return };
    let Some(skel_mesh_raw) = comp.read_at::<usize>(USkeletalMeshComponent_SkeletalMesh) else { return };
    if !game_toolkit::ptr::DefaultUserAddr::is_valid(skel_mesh_raw) {
        return;
    }
    let Some(skel_mesh) = GamePtr::<c_void>::new(skel_mesh_raw) else { return };
    let Some(owner_fn) = GameFn::<GetOwnerFn>::from_addr(GET_OWNER_ADDR.load(Ordering::Acquire)) else {
        return;
    };
    let owner = unsafe { (owner_fn.as_fn())(comp.as_ptr()) };
    let Some(owner_ptr) = GamePtr::<c_void>::from_ptr(owner) else { return };
    let owner_id = owner_ptr.addr() as u64;

    let mut cache = match rig_cache().lock() {
        Ok(c) => c,
        Err(_) => return,
    };
    let key = skel_mesh.addr();
    if !cache.contains_key(&key) {
        let built = unsafe { build_cached_rig(skel_mesh) };
        cache.insert(key, built);
    }
    let Some(Some(cached)) = cache.get(&key) else { return };

    let Some(local_arr) = comp.read_at::<RawTArray>(USkeletalMeshComponent_LocalAtoms) else {
        return;
    };
    let Some(space_arr) = comp.read_at::<RawTArray>(USkeletalMeshComponent_SpaceBases) else {
        return;
    };
    let n = cached.skel.bones.len();
    if local_arr.num as usize != n || space_arr.num as usize != n {
        return;
    }
    let Some(local_ptr) = GamePtr::<Transform>::new(local_arr.data) else { return };
    let local_slice = unsafe { core::slice::from_raw_parts_mut(local_ptr.as_mut_ptr(), n) };
    let modified = match book_act {
        Some(act) => dino_motion::spell_book::pose_held_book(&cached.skel, &cached.rig, &cached.ref_cs, local_slice, act),
        None if map => crate::map::held::pose_arms(&cached.skel, &cached.rig, &cached.ref_cs, local_slice),
        None => super::apply_to_survivor_atoms(
            owner_id,
            super::is_local_owner(owner_id),
            cached.rig.kind,
            &cached.skel,
            &cached.rig,
            &cached.ref_cs,
            local_slice,
        ),
    };
    if modified {
        if let Some(fill_fn) = GameFn::<FillSpaceBasesFn>::from_addr(FILL_SPACE_ADDR.load(Ordering::Acquire)) {
            let local_field_ptr = GamePtr::<c_void>::new(comp.addr() + USkeletalMeshComponent_LocalAtoms);
            let space_field_ptr = GamePtr::<c_void>::new(comp.addr() + USkeletalMeshComponent_SpaceBases);
            if let (Some(lp), Some(sp)) = (local_field_ptr, space_field_ptr) {
                unsafe { (fill_fn.as_fn())(comp.as_ptr(), skel_mesh.as_ptr(), lp.as_ptr(), sp.as_mut_ptr()) };
            }
        }
    }
}

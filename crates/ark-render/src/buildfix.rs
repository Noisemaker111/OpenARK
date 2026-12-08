//! Client-side unrestricted building placement parity (free-floating, underwater, zero slope/ground
//! obstruction) and gentle flicker-proof torch light brightening (+45% intensity, +35% throw radius).
//!
//! Structure placement parity runs ONLY while connected to an `arkmods`-speaking server
//! (`crate::livemods::speaks()`), matching `crates/livemods/src/build_rules.rs` field-for-field so
//! the client placement ghost turns green whenever the server permits placement.

use crate::game::field::*;
use crate::ue::{FString, TArray, pawn_of, read, read_fstring, sym};
use core::ffi::c_void;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering::Acquire, Ordering::Release};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Infinite horizontal foundation support distance (cm; 10 km), matching server `build_rules`.
pub const UNRESTRICTED_FOUNDATION_DIST: f32 = 999_999.0;

/// Maximum downward ground-trace distance (cm; 10 km) for `MaximumHeightAboveWorldGround`.
/// Verified in `APrimalStructure::IsAllowedToBuild`: ARK negates this value and traces straight down
/// (`0.0` fails with `-9`; `999_999.0` always finds ground).
pub const UNRESTRICTED_MAX_HEIGHT_ABOVE_GROUND: f32 = 999_999.0;

/// Gentle torch brightness boost (+45% intensity — warmer night/cave visibility without blowing out whites).
pub const TORCH_INTENSITY_MULT: f32 = 1.45;

/// Gentle torch throw radius boost (+35% attenuation radius).
pub const TORCH_RADIUS_MULT: f32 = 1.35;

/// Minimum/maximum valid raw light intensity accepted for torch boosting.
const TORCH_INTENSITY_MIN: f32 = 0.01;
const TORCH_INTENSITY_MAX: f32 = 1_000_000.0;

/// Minimum/maximum valid raw light attenuation radius accepted for torch boosting.
const TORCH_RADIUS_MIN: f32 = 10.0;
const TORCH_RADIUS_MAX: f32 = 20_000.0;

/// Substrings (lowercase) identifying non-player/world/crate `APrimalStructure` classes that must
/// never be modified (exact parity with `crates/livemods/src/build_rules.rs`).
pub const EXCLUDED_STRUCTURE_KEYWORDS: &[&str] = &[
    "supplycrate",
    "hordecrate",
    "artifactcrate",
    "lootcrate",
    "mission",
    "obelisk",
    "terminal",
    "bossteleporter",
    "rift",
    "explorernote",
    "deathcache",
    "itemcache",
];

/// Returns `true` when an `APrimalStructure` class is a player-buildable structure eligible for
/// unrestricted placement flags (exact parity with server `build_rules::should_patch_structure_class`).
pub fn should_patch_client_structure(class_name: &str, is_environment_structure: bool) -> bool {
    if is_environment_structure {
        return false;
    }
    let trimmed = class_name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !EXCLUDED_STRUCTURE_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// Returns `true` when an actor, class, or component name belongs to a torch (handheld, standing,
/// wall, dropped, saddle, or S+/mod torch), rejecting non-torch actors and particle/spark names.
pub fn is_torch_actor_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.contains("torch") {
        return false;
    }
    !lower.contains("torchspark") && !lower.contains("spark")
}

/// Pure boosted intensity helper with finite & range bounds guards (shared by the `SetIntensity`
/// detour and periodic scan).
pub fn compute_torch_intensity(intensity: f32) -> Option<f32> {
    if intensity.is_finite() && intensity > TORCH_INTENSITY_MIN && intensity < TORCH_INTENSITY_MAX {
        Some(intensity * TORCH_INTENSITY_MULT)
    } else {
        None
    }
}

/// Pure boosted attenuation radius helper with finite & range bounds guards.
pub fn compute_torch_radius(radius: f32) -> Option<f32> {
    if radius.is_finite() && radius > TORCH_RADIUS_MIN && radius < TORCH_RADIUS_MAX {
        Some(radius * TORCH_RADIUS_MULT)
    } else {
        None
    }
}

/// Output of [`compute_torch_boost`] for a torch `UPointLightComponent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TorchBoost {
    pub intensity: Option<f32>,
    pub radius: Option<f32>,
}

/// Computes one-shot boosted `(intensity, attenuation_radius)` for a torch light, returning `None`
/// if `already_boosted` is true (prevents compounding) or if both inputs fail safety bounds.
pub fn compute_torch_boost(intensity: f32, radius: f32, already_boosted: bool) -> Option<TorchBoost> {
    if already_boosted {
        return None;
    }
    let boosted_i = compute_torch_intensity(intensity);
    let boosted_r = compute_torch_radius(radius);
    if boosted_i.is_none() && boosted_r.is_none() {
        None
    } else {
        Some(TorchBoost { intensity: boosted_i, radius: boosted_r })
    }
}

// ---------------------------------------------------------------------------
// Verified ShooterGame.pdb symbols & prologue bytes
// ---------------------------------------------------------------------------

const SYM_SET_INTENSITY: &str = "?SetIntensity@ULightComponent@@QEAAXM@Z";
/// Verified `ShooterGame.exe` prologue at RVA `0x02b9d2f0` (18 RIP-independent bytes on exact
/// instruction boundary before `mov rbx, rcx`):
///   `push rbx; sub rsp, 30h; test byte ptr [rcx+0A8h], 1; movaps [rsp+20h], xmm6`
const SET_INTENSITY_PROLOGUE: [u8; 18] = [
    0x40, 0x53, 0x48, 0x83, 0xec, 0x30, 0xf6, 0x81, 0xa8, 0x00, 0x00, 0x00, 0x01, 0x0f, 0x29, 0x74, 0x24, 0x20,
];
const SYM_SET_ATTENUATION_RADIUS: &str = "?SetAttenuationRadius@UPointLightComponent@@QEAAXM@Z";
const SYM_GET_WORLD: &str = "?GetWorld@AActor@@UEBAPEAVUWorld@@XZ";
const SYM_GET_ALL_ACTORS: &str = "?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z";
const SYM_STRUCTURE_CLASS: &str = "?StaticClass@APrimalStructure@@SAPEAVUClass@@XZ";
const SYM_WEAPON_CLASS: &str = "?StaticClass@AShooterWeapon@@SAPEAVUClass@@XZ";
const SYM_DROPPED_TORCH_CLASS: &str = "?StaticClass@ADroppedItemTorch@@SAPEAVUClass@@XZ";
const SYM_LIGHT_CLASS: &str = "?StaticClass@ULightComponent@@SAPEAVUClass@@XZ";
const SYM_IS_A: &str = "?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z";
const SYM_COMP_GET_OWNER: &str = "?GetOwner@UActorComponent@@QEBAPEAVAActor@@XZ";
const SYM_NAME_TO_STRING: &str = "?ToString@FName@@QEBAXAEAVFString@@@Z";
const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";

/// `RF_Unreachable | RF_PendingKill | RF_BeginDestroyed | RF_FinishDestroyed` (verified `EObjectFlags`).
const DEAD_OBJ_FLAGS: u32 = 0x100 | 0x4000 | 0x8000 | 0x10000;

const STRUCTURE_SCAN_INTERVAL: Duration = Duration::from_millis(250);
const TORCH_SCAN_INTERVAL: Duration = Duration::from_millis(500);
const MAX_TRACKED_STRUCTURES: usize = 65_536;
const MAX_CACHE_ENTRIES: usize = 4_096;

type SetIntensityFn = unsafe extern "system" fn(*mut c_void, f32);
type SetAttenuationRadiusFn = unsafe extern "system" fn(*mut c_void, f32);
type GetWorldFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type GetAllActorsFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut TArray<*mut c_void>);
type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;
type IsAFn = unsafe extern "system" fn(*const c_void, *const c_void) -> bool;
type CompGetOwnerFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type NameToStringFn = unsafe extern "system" fn(*const u8, *mut FString);
type FreeFn = unsafe extern "system" fn(*mut c_void);

struct Fns {
    set_intensity: SetIntensityFn,
    set_attenuation_radius: Option<SetAttenuationRadiusFn>,
    get_world: GetWorldFn,
    get_all_actors: GetAllActorsFn,
    structure_class: StaticClassFn,
    weapon_class: Option<StaticClassFn>,
    dropped_torch_class: Option<StaticClassFn>,
    light_class: Option<StaticClassFn>,
    is_a: IsAFn,
    comp_get_owner: CompGetOwnerFn,
    name_to_string: NameToStringFn,
    free: FreeFn,
}

static FNS: OnceLock<Fns> = OnceLock::new();
static ORIG_SET_INTENSITY: AtomicUsize = AtomicUsize::new(0);
static POINT_LIGHT_CLASS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Re-entrancy guard so our initial periodic `SetIntensity` call never double-multiplies inside the hook.
    static IN_OUR_BOOST: Cell<bool> = const { Cell::new(false) };
}

struct BoostGuard;
impl BoostGuard {
    #[inline]
    fn enter() -> Self {
        IN_OUR_BOOST.with(|b| b.set(true));
        Self
    }
}
impl Drop for BoostGuard {
    #[inline]
    fn drop(&mut self) {
        IN_OUR_BOOST.with(|b| b.set(false));
    }
}

#[derive(Clone, Copy, Default)]
struct BoostState {
    intensity_boosted: bool,
    radius_boosted: bool,
}

#[derive(Default)]
struct State {
    patched_structures: HashSet<usize>,
    patched_placers: HashSet<usize>,
    torch_light_cache: HashMap<(usize, usize), bool>,
    boosted_lights: HashMap<(usize, usize), BoostState>,
    last_structure_scan: Option<Instant>,
    last_torch_scan: Option<Instant>,
    logged_build_active: bool,
    logged_torch_boost: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

#[inline]
fn is_canonical_ptr(ptr: usize) -> bool {
    ptr >= 0x10000 && ptr < 0x0000_8000_0000_0000 && (ptr & 0x7) == 0
}

#[inline]
unsafe fn is_live_uobject(obj: *const c_void) -> bool {
    if !is_canonical_ptr(obj as usize) {
        return false;
    }
    let flags: u32 = unsafe { read(obj, UObjectBase_ObjectFlags) };
    if (flags & DEAD_OBJ_FLAGS) != 0 {
        return false;
    }
    let cls: *const c_void = unsafe { read(obj, UObjectBase_Class) };
    is_canonical_ptr(cls as usize)
}

unsafe fn fname_string(f: &Fns, fname_ptr: *const u8) -> String {
    let mut out = FString::empty();
    unsafe { (f.name_to_string)(fname_ptr, &mut out) };
    let s = read_fstring(&out);
    if !out.data.is_null() {
        unsafe { (f.free)(out.data as *mut c_void) };
    }
    s
}

unsafe fn object_name(f: &Fns, obj: *const c_void) -> String {
    if !is_canonical_ptr(obj as usize) {
        return String::new();
    }
    unsafe { fname_string(f, (obj as *const u8).add(UObjectBase_Name)) }
}

unsafe fn class_name_of(f: &Fns, obj: *const c_void) -> String {
    if !is_canonical_ptr(obj as usize) {
        return String::new();
    }
    let cls: *const c_void = unsafe { read(obj, UObjectBase_Class) };
    if !is_canonical_ptr(cls as usize) {
        return String::new();
    }
    unsafe { fname_string(f, (cls as *const u8).add(UObjectBase_Name)) }
}

/// True when `comp` is a `UPointLightComponent` (or subclass). Caches `UPointLightComponent`'s
/// `UClass*` on first encounter so later checks are a single `IsA` call.
unsafe fn is_point_light_component(f: &Fns, comp: *const c_void) -> bool {
    let cached = POINT_LIGHT_CLASS.load(Acquire);
    if cached != 0 {
        return unsafe { (f.is_a)(comp, cached as *const c_void) };
    }
    if let Some(light_cls_fn) = f.light_class {
        let light_cls = unsafe { light_cls_fn() };
        if is_canonical_ptr(light_cls as usize) && !unsafe { (f.is_a)(comp, light_cls) } {
            return false;
        }
    }
    let mut cur: *const c_void = unsafe { read(comp, UObjectBase_Class) };
    for _ in 0..16 {
        if !is_canonical_ptr(cur as usize) {
            return false;
        }
        if unsafe { fname_string(f, (cur as *const u8).add(UObjectBase_Name)) } == "PointLightComponent" {
            POINT_LIGHT_CLASS.store(cur as usize, Release);
            return true;
        }
        cur = unsafe { read(cur, UStruct_SuperStruct) };
    }
    false
}

/// Checks (with caching in `st.torch_light_cache`) whether `comp` is a `UPointLightComponent`
/// owned by a torch actor or named as a torch light component (e.g. saddle torch).
unsafe fn is_torch_point_light(f: &Fns, st: &mut State, comp: *const c_void, owner: *const c_void) -> bool {
    let key = (comp as usize, owner as usize);
    if let Some(&cached) = st.torch_light_cache.get(&key) {
        return cached;
    }
    let result = if !unsafe { is_point_light_component(f, comp) } {
        false
    } else {
        let owner_cls = unsafe { class_name_of(f, owner) };
        if is_torch_actor_name(&owner_cls) {
            true
        } else {
            let owner_nm = unsafe { object_name(f, owner) };
            if is_torch_actor_name(&owner_nm) {
                true
            } else {
                let comp_nm = unsafe { object_name(f, comp) };
                is_torch_actor_name(&comp_nm)
            }
        }
    };
    if st.torch_light_cache.len() >= MAX_CACHE_ENTRIES {
        st.torch_light_cache.clear();
    }
    st.torch_light_cache.insert(key, result);
    result
}

#[inline]
unsafe fn set_bit_u8(base: *mut u8, off: usize, mask: u32, val: bool) {
    let p = unsafe { base.add(off) };
    let m = mask as u8;
    let cur = unsafe { *p };
    unsafe { *p = if val { cur | m } else { cur & !m } };
}

#[inline]
unsafe fn set_bit_u32(base: *mut u8, off: usize, mask: u32, val: bool) {
    let p = unsafe { base.add(off) as *mut u32 };
    let cur = unsafe { *p };
    unsafe { *p = if val { cur | mask } else { cur & !mask } };
}

/// Applies unrestricted free-float, underwater, and zero-obstruction flags to one client
/// `APrimalStructure` instance or CDO (using PDB-generated offsets and exact `u8`/`u32` bitmasks).
unsafe fn patch_structure_flags(f: &Fns, structure: *mut c_void) -> bool {
    if !unsafe { is_live_uobject(structure) } {
        return false;
    }
    let base = structure as *mut u8;
    // Verified ShooterGame.pdb: bIsEnvironmentStructure is UChar:1@bit2 at +0x0677.
    let is_env = (unsafe { *base.add(APrimalStructure_bIsEnvironmentStructure) }
        & (APrimalStructure_bIsEnvironmentStructure_MASK as u8))
        != 0;
    let cls_name = unsafe { class_name_of(f, structure) };
    if !should_patch_client_structure(&cls_name, is_env) {
        return false;
    }

    // --- U32:1 bitfields at +0x06d0 (4-byte aligned word) ---
    // Water placement (leaves bOnlyAllowPlacementInWater untouched!)
    unsafe { set_bit_u32(base, APrimalStructure_bPreventPlacementInWater, APrimalStructure_bPreventPlacementInWater_MASK, false) };
    // Prevention zones & snapped-to-ground
    unsafe {
        set_bit_u32(
            base,
            APrimalStructure_bAllowInRegularStructurePreventionZones,
            APrimalStructure_bAllowInRegularStructurePreventionZones_MASK,
            true,
        );
        set_bit_u32(
            base,
            APrimalStructure_bForceAllowInPreventionVolumes,
            APrimalStructure_bForceAllowInPreventionVolumes_MASK,
            true,
        );
        set_bit_u32(
            base,
            APrimalStructure_bForceSnappedStructureToGround,
            APrimalStructure_bForceSnappedStructureToGround_MASK,
            false,
        );
    }

    // --- UChar:1 bitfields (1-byte slots) ---
    unsafe {
        set_bit_u8(base, APrimalStructure_bUsePlacementCollisionCheck, APrimalStructure_bUsePlacementCollisionCheck_MASK, false);
        set_bit_u8(
            base,
            APrimalStructure_bPlacingOnGroundRequiresNoStructure,
            APrimalStructure_bPlacingOnGroundRequiresNoStructure_MASK,
            false,
        );
        set_bit_u8(
            base,
            APrimalStructure_bForceAllowNearSupplyCrateSpawns,
            APrimalStructure_bForceAllowNearSupplyCrateSpawns_MASK,
            true,
        );
        set_bit_u8(base, APrimalStructure_bRequiresGroundedPlacement, APrimalStructure_bRequiresGroundedPlacement_MASK, false);
        set_bit_u8(base, APrimalStructure_bForcePlacingOnGround, APrimalStructure_bForcePlacingOnGround_MASK, false);
        set_bit_u8(
            base,
            APrimalStructure_bSnapRequiresPlacementOnGround,
            APrimalStructure_bSnapRequiresPlacementOnGround_MASK,
            false,
        );
        set_bit_u8(
            base,
            APrimalStructure_bFoundationRequiresGroundTrace,
            APrimalStructure_bFoundationRequiresGroundTrace_MASK,
            false,
        );
        set_bit_u8(base, APrimalStructure_bForceGroundForFoundation, APrimalStructure_bForceGroundForFoundation_MASK, false);
        set_bit_u8(
            base,
            APrimalStructure_bSnappingRequiresNearbyFoundation,
            APrimalStructure_bSnappingRequiresNearbyFoundation_MASK,
            false,
        );
        set_bit_u8(
            base,
            APrimalStructure_bRequiresPlacementOnStructureFloors,
            APrimalStructure_bRequiresPlacementOnStructureFloors_MASK,
            false,
        );
        set_bit_u8(
            base,
            APrimalStructure_bDestroyStructureIfFloorDestroyed,
            APrimalStructure_bDestroyStructureIfFloorDestroyed_MASK,
            false,
        );
        set_bit_u8(
            base,
            APrimalStructure_bOnlyFoundationIfSnappedToFoundation,
            APrimalStructure_bOnlyFoundationIfSnappedToFoundation_MASK,
            false,
        );
    }

    // --- F32 support distance & downward ground-height trace limit ---
    unsafe {
        *(base.add(APrimalStructure_MaximumFoundationSupport2DBuildDistance) as *mut f32) =
            UNRESTRICTED_FOUNDATION_DIST;
        *(base.add(APrimalStructure_OverrideAttachedMaximumFoundationSupport2DBuildDistance) as *mut f32) =
            UNRESTRICTED_FOUNDATION_DIST;
        *(base.add(APrimalStructure_MaximumHeightAboveWorldGround) as *mut f32) =
            UNRESTRICTED_MAX_HEIGHT_ABOVE_GROUND;
    }

    true
}

/// Patches a structure actor AND its `UClass::ClassDefaultObject` if not yet recorded in `st`.
unsafe fn patch_structure_and_cdo(f: &Fns, st: &mut State, structure: *mut c_void) -> usize {
    if !unsafe { is_live_uobject(structure) } {
        return 0;
    }
    let mut patched = 0usize;
    let ptr = structure as usize;
    if st.patched_structures.insert(ptr) && unsafe { patch_structure_flags(f, structure) } {
        patched += 1;
    }
    let cls: *const c_void = unsafe { read(structure, UObjectBase_Class) };
    if is_canonical_ptr(cls as usize) {
        let cdo: *mut c_void = unsafe { read(cls, UClass_ClassDefaultObject) };
        if is_canonical_ptr(cdo as usize)
            && st.patched_structures.insert(cdo as usize)
            && unsafe { patch_structure_flags(f, cdo) }
        {
            patched += 1;
        }
    }
    patched
}

/// Enforces `AShooterGameState::bDisableStructurePlacementCollision = true` and
/// `bPreventFloatingFoundationsInAir = false` on the client's `GameState` so `CheckNotEncroaching`
/// and `IsPointObstructedByWorldGeometry` short-circuit immediately even before server replication.
unsafe fn patch_game_state(world: *mut c_void) {
    if !is_canonical_ptr(world as usize) {
        return;
    }
    let gs: *mut c_void = unsafe { read(world, UWorld_GameState) };
    if !unsafe { is_live_uobject(gs) } {
        return;
    }
    let base = gs as *mut u8;
    unsafe {
        *base.add(AShooterGameState_bDisableStructurePlacementCollision) = 1;
        *base.add(AShooterGameState_bPreventFloatingFoundationsInAir) = 0;
    }
}

/// Installs the `ULightComponent::SetIntensity` detour via `LoaderHostV1` and resolves client UE4
/// symbols for structure placement parity and torch brightening.
pub fn install() {
    let Some(set_intensity_addr) = sym(SYM_SET_INTENSITY) else {
        crate::log("buildfix: ULightComponent::SetIntensity symbol missing");
        return;
    };
    let need = [
        SYM_GET_WORLD,
        SYM_GET_ALL_ACTORS,
        SYM_STRUCTURE_CLASS,
        SYM_IS_A,
        SYM_COMP_GET_OWNER,
        SYM_NAME_TO_STRING,
        SYM_FREE,
    ];
    let got: Vec<Option<usize>> = need.iter().map(|n| sym(n)).collect();
    if let Some(i) = got.iter().position(Option::is_none) {
        crate::log(&format!("buildfix: symbol missing: {}", need[i]));
        return;
    }
    let a: Vec<usize> = got.into_iter().map(Option::unwrap).collect();
    let _ = FNS.set(unsafe {
        Fns {
            set_intensity: std::mem::transmute::<usize, SetIntensityFn>(set_intensity_addr),
            set_attenuation_radius: sym(SYM_SET_ATTENUATION_RADIUS)
                .map(|p| std::mem::transmute::<usize, SetAttenuationRadiusFn>(p)),
            get_world: std::mem::transmute::<usize, GetWorldFn>(a[0]),
            get_all_actors: std::mem::transmute::<usize, GetAllActorsFn>(a[1]),
            structure_class: std::mem::transmute::<usize, StaticClassFn>(a[2]),
            weapon_class: sym(SYM_WEAPON_CLASS).map(|p| std::mem::transmute::<usize, StaticClassFn>(p)),
            dropped_torch_class: sym(SYM_DROPPED_TORCH_CLASS)
                .map(|p| std::mem::transmute::<usize, StaticClassFn>(p)),
            light_class: sym(SYM_LIGHT_CLASS).map(|p| std::mem::transmute::<usize, StaticClassFn>(p)),
            is_a: std::mem::transmute::<usize, IsAFn>(a[3]),
            comp_get_owner: std::mem::transmute::<usize, CompGetOwnerFn>(a[4]),
            name_to_string: std::mem::transmute::<usize, NameToStringFn>(a[5]),
            free: std::mem::transmute::<usize, FreeFn>(a[6]),
        }
    });

    match unsafe {
        crate::host::hook_detour(
            set_intensity_addr,
            &SET_INTENSITY_PROLOGUE,
            set_intensity_hook as *const () as usize,
            &ORIG_SET_INTENSITY,
        )
    } {
        Ok(_) => crate::log("buildfix: placement parity + flicker-proof torch boost installed"),
        Err(e) => crate::log(&format!("buildfix: SetIntensity detour failed ({e}); placement parity still active")),
    }
}

/// Flicker-proof `ULightComponent::SetIntensity` detour: multiplies incoming intensity by
/// [`TORCH_INTENSITY_MULT`] for torch `UPointLightComponent`s without compounding.
unsafe extern "system" fn set_intensity_hook(comp: *mut c_void, new_intensity: f32) {
    let orig = ORIG_SET_INTENSITY.load(Acquire);
    if orig == 0 {
        return;
    }
    let orig_fn: SetIntensityFn = unsafe { std::mem::transmute(orig) };

    if IN_OUR_BOOST.with(Cell::get) || crate::host::is_deactivated() || !crate::livemods::speaks() {
        unsafe { orig_fn(comp, new_intensity) };
        return;
    }

    let mut final_intensity = new_intensity;
    let mut first_log: Option<String> = None;

    if let Some(f) = FNS.get()
        && let Some(boosted) = compute_torch_intensity(new_intensity)
        && unsafe { is_live_uobject(comp) }
    {
        let owner = unsafe { (f.comp_get_owner)(comp) };
        if unsafe { is_live_uobject(owner) }
            && let Ok(mut guard) = STATE.try_lock()
        {
            let st = guard.get_or_insert_with(State::default);
            if unsafe { is_torch_point_light(f, st, comp, owner) } {
                if st.boosted_lights.len() >= MAX_CACHE_ENTRIES {
                    st.boosted_lights.clear();
                }
                st.boosted_lights
                    .entry((comp as usize, owner as usize))
                    .or_default()
                    .intensity_boosted = true;
                final_intensity = boosted;
                if !st.logged_torch_boost {
                    st.logged_torch_boost = true;
                    let cls = unsafe { class_name_of(f, owner) };
                    first_log = Some(format!(
                        "buildfix: boosted torch light on {cls} (intensity {new_intensity:.1} -> {boosted:.1})"
                    ));
                }
            }
        }
    }

    if let Some(msg) = first_log {
        crate::log(&msg);
    }
    unsafe { orig_fn(comp, final_intensity) };
}

/// Pending one-shot torch light boost applied strictly outside `STATE`'s mutex lock.
struct PendingTorchBoost {
    comp: *mut c_void,
    new_intensity: Option<f32>,
    new_radius: Option<f32>,
    owner_class: String,
    raw_intensity: f32,
    raw_radius: f32,
}

/// Inspects an actor's `AActor::OwnedComponents` for any torch `UPointLightComponent`s that still
/// need their one-shot intensity and/or attenuation radius boost.
unsafe fn collect_actor_torch_boosts(
    f: &Fns,
    st: &mut State,
    actor: *mut c_void,
    out: &mut Vec<PendingTorchBoost>,
) {
    if !unsafe { is_live_uobject(actor) } {
        return;
    }
    let comps = unsafe { &*((actor as *const u8).add(AActor_OwnedComponents) as *const TArray<*mut c_void>) };
    if !is_canonical_ptr(comps.data as usize) || comps.num <= 0 || comps.num > 512 {
        return;
    }
    let slice = unsafe { std::slice::from_raw_parts(comps.data, comps.num as usize) };
    for &comp in slice {
        if !unsafe { is_live_uobject(comp) } {
            continue;
        }
        if !unsafe { is_torch_point_light(f, st, comp, actor) } {
            continue;
        }
        let key = (comp as usize, actor as usize);
        let cur_state = st.boosted_lights.get(&key).copied().unwrap_or_default();
        if cur_state.intensity_boosted && cur_state.radius_boosted {
            continue;
        }
        let raw_i: f32 = unsafe { read(comp, ULightComponentBase_Intensity) };
        let raw_r: f32 = unsafe { read(comp, UPointLightComponent_AttenuationRadius) };
        let (new_i, new_r) = if !cur_state.intensity_boosted && !cur_state.radius_boosted {
            let Some(b) = compute_torch_boost(raw_i, raw_r, false) else {
                continue;
            };
            (b.intensity, b.radius)
        } else {
            let ni = if cur_state.intensity_boosted {
                None
            } else {
                compute_torch_intensity(raw_i)
            };
            let nr = if cur_state.radius_boosted {
                None
            } else {
                compute_torch_radius(raw_r)
            };
            (ni, nr)
        };
        if new_i.is_none() && new_r.is_none() {
            continue;
        }
        if st.boosted_lights.len() >= MAX_CACHE_ENTRIES {
            st.boosted_lights.clear();
        }
        let entry = st.boosted_lights.entry(key).or_default();
        if new_i.is_some() {
            entry.intensity_boosted = true;
        }
        if new_r.is_some() {
            entry.radius_boosted = true;
        }
        out.push(PendingTorchBoost {
            comp,
            new_intensity: new_i,
            new_radius: new_r,
            owner_class: unsafe { class_name_of(f, actor) },
            raw_intensity: raw_i,
            raw_radius: raw_r,
        });
    }
}

/// Applies collected torch light boosts outside any lock, guarding `SetIntensity` with `BoostGuard`
/// so the detour never double-multiplies.
unsafe fn apply_torch_boosts(f: &Fns, boosts: &[PendingTorchBoost], log_first: &mut bool) {
    for b in boosts {
        if let Some(new_i) = b.new_intensity {
            let _guard = BoostGuard::enter();
            unsafe { (f.set_intensity)(b.comp, new_i) };
        }
        if let Some(new_r) = b.new_radius
            && let Some(set_radius) = f.set_attenuation_radius
        {
            unsafe { set_radius(b.comp, new_r) };
        }
        if *log_first {
            *log_first = false;
            crate::log(&format!(
                "buildfix: boosted torch light on {} (intensity {:.1} -> {:.1}, radius {:.0} -> {:.0})",
                b.owner_class,
                b.raw_intensity,
                b.new_intensity.unwrap_or(b.raw_intensity),
                b.raw_radius,
                b.new_radius.unwrap_or(b.raw_radius),
            ));
        }
    }
}

/// Game thread tick (called from `livemods::tick` ONLY while joined to an `arkmods`-speaking server).
///
/// - Every tick (~ns): enforces `GameState` build flags and patches `StructurePlacer->CurrentPlacingStructure`
///   (+ its CDO and `PlaceableStructures` CDOs once per placer) so the ghost is green on Frame 0.
/// - Every 250 ms: scans live `APrimalStructure` actors (patching actors + CDOs and collecting torch structures).
/// - Every 500 ms: scans handheld weapons, dropped torches, and the active pawn/mount for torch lights.
pub fn tick(pc: *mut c_void) {
    if crate::host::is_deactivated() || !crate::livemods::speaks() {
        return;
    }
    let Some(f) = FNS.get() else { return };
    if !unsafe { is_live_uobject(pc) } {
        return;
    }
    let world = unsafe { (f.get_world)(pc) };
    if !is_canonical_ptr(world as usize) {
        return;
    }

    // 1. Frame-0 fast path: enforce GameState flags + active StructurePlacer preview & CDOs.
    unsafe { patch_game_state(world) };

    let now = Instant::now();
    let mut do_structure_scan = false;
    let mut do_torch_scan = false;
    let mut newly_patched = 0usize;
    let mut pending_boosts: Vec<PendingTorchBoost> = Vec::new();
    let mut should_log_build = false;
    let mut should_log_torch = false;

    if let Ok(mut guard) = STATE.lock() {
        let st = guard.get_or_insert_with(State::default);
        if st.patched_structures.len() >= MAX_TRACKED_STRUCTURES {
            st.patched_structures.clear();
        }

        let placer: *mut c_void = unsafe { read(pc, AShooterPlayerController_StructurePlacer) };
        if unsafe { is_live_uobject(placer) } {
            let preview: *mut c_void = unsafe { read(placer, APrimalStructurePlacer_CurrentPlacingStructure) };
            if unsafe { is_live_uobject(preview) } {
                newly_patched += unsafe { patch_structure_and_cdo(f, st, preview) };
            }
            if st.patched_placers.insert(placer as usize) {
                let classes = unsafe {
                    &*((placer as *const u8).add(APrimalStructurePlacer_PlaceableStructures)
                        as *const TArray<*mut c_void>)
                };
                if is_canonical_ptr(classes.data as usize) && classes.num > 0 && classes.num <= 8192 {
                    let slice = unsafe { std::slice::from_raw_parts(classes.data, classes.num as usize) };
                    for &cls in slice {
                        if !is_canonical_ptr(cls as usize) {
                            continue;
                        }
                        let cdo: *mut c_void = unsafe { read(cls, UClass_ClassDefaultObject) };
                        if is_canonical_ptr(cdo as usize)
                            && st.patched_structures.insert(cdo as usize)
                            && unsafe { patch_structure_flags(f, cdo) }
                        {
                            newly_patched += 1;
                        }
                    }
                }
            }
        }

        if st
            .last_torch_scan
            .is_none_or(|t| now.duration_since(t) >= TORCH_SCAN_INTERVAL)
        {
            st.last_torch_scan = Some(now);
            do_torch_scan = true;
            // Ensure standing/wall torch structures are always visited on torch passes.
            st.last_structure_scan = Some(now);
            do_structure_scan = true;
        } else if st
            .last_structure_scan
            .is_none_or(|t| now.duration_since(t) >= STRUCTURE_SCAN_INTERVAL)
        {
            st.last_structure_scan = Some(now);
            do_structure_scan = true;
        }
    }

    // 2. Periodic 250 ms live APrimalStructure scan (also collects standing/wall torch lights!).
    if do_structure_scan {
        let cls = unsafe { (f.structure_class)() };
        if is_canonical_ptr(cls as usize) {
            let mut actors: TArray<*mut c_void> = TArray::empty();
            unsafe { (f.get_all_actors)(world, cls, &mut actors) };
            if !actors.data.is_null() && actors.num > 0 {
                let slice = unsafe { std::slice::from_raw_parts(actors.data, actors.num as usize) };
                if let Ok(mut guard) = STATE.lock() {
                    let st = guard.get_or_insert_with(State::default);
                    for &actor in slice {
                        if !unsafe { is_live_uobject(actor) } {
                            continue;
                        }
                        newly_patched += unsafe { patch_structure_and_cdo(f, st, actor) };
                        if do_torch_scan {
                            let cls_nm = unsafe { class_name_of(f, actor) };
                            if is_torch_actor_name(&cls_nm) {
                                unsafe { collect_actor_torch_boosts(f, st, actor, &mut pending_boosts) };
                            }
                        }
                    }
                }
            }
            if !actors.data.is_null() {
                unsafe { (f.free)(actors.data as *mut c_void) };
            }
        }
    }

    // 3. Periodic 500 ms torch actor scan (handheld weapons, dropped torches, active pawn/mount).
    if do_torch_scan {
        for cls_fn in [f.weapon_class, f.dropped_torch_class].into_iter().flatten() {
            let cls = unsafe { cls_fn() };
            if !is_canonical_ptr(cls as usize) {
                continue;
            }
            let mut actors: TArray<*mut c_void> = TArray::empty();
            unsafe { (f.get_all_actors)(world, cls, &mut actors) };
            if !actors.data.is_null() && actors.num > 0 {
                let slice = unsafe { std::slice::from_raw_parts(actors.data, actors.num as usize) };
                if let Ok(mut guard) = STATE.lock() {
                    let st = guard.get_or_insert_with(State::default);
                    for &actor in slice {
                        unsafe { collect_actor_torch_boosts(f, st, actor, &mut pending_boosts) };
                    }
                }
            }
            if !actors.data.is_null() {
                unsafe { (f.free)(actors.data as *mut c_void) };
            }
        }

        let pawn = pawn_of(pc);
        if unsafe { is_live_uobject(pawn) }
            && let Ok(mut guard) = STATE.lock()
        {
            let st = guard.get_or_insert_with(State::default);
            unsafe { collect_actor_torch_boosts(f, st, pawn, &mut pending_boosts) };
        }
    }

    if let Ok(mut guard) = STATE.lock() {
        let st = guard.get_or_insert_with(State::default);
        if newly_patched > 0 && !st.logged_build_active {
            st.logged_build_active = true;
            should_log_build = true;
        }
        if !pending_boosts.is_empty() && !st.logged_torch_boost {
            st.logged_torch_boost = true;
            should_log_torch = true;
        }
    }

    if should_log_build {
        crate::log(&format!(
            "buildfix: client placement parity active ({newly_patched} structure/CDO entries patched)"
        ));
    }
    if !pending_boosts.is_empty() {
        unsafe { apply_torch_boosts(f, &pending_boosts, &mut should_log_torch) };
    }
}

/// Clears all per-server caches on disconnect or payload hot-swap deactivation.
pub fn forget() {
    POINT_LIGHT_CLASS.store(0, Release);
    if let Ok(mut guard) = STATE.lock() {
        *guard = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_structure_filter_matches_server_rules() {
        for buildable in [
            "Floor_Wood_SM_C",
            "Floor_Stone_C",
            "Wall_Metal_C",
            "Ceiling_Tek_C",
            "StandingTorch_C",
            "WallTorch_C",
            "BP_Foundation_Stone_SPlus_C",
            "StorageBox_Smithy_C",
        ] {
            assert!(
                should_patch_client_structure(buildable, false),
                "expected '{buildable}' to be patched"
            );
            assert!(
                !should_patch_client_structure(buildable, true),
                "expected environment structure '{buildable}' to be skipped"
            );
        }

        for rejected in [
            "",
            "SupplyCrate_Level03_C",
            "HordeCrate_Base_C",
            "ArtifactCrate_1_C",
            "LootCrate_Dungeon_C",
            "MissionDispatcher_C",
            "Obelisk_Blue_C",
            "TributeTerminal_Blue_C",
            "BossTeleporter_Base_C",
            "RiftPortal_C",
            "ExplorerNote_Base_C",
            "DeathCache_C",
            "ItemCache_C",
        ] {
            assert!(
                !should_patch_client_structure(rejected, false),
                "expected '{rejected}' to be skipped"
            );
        }
    }

    #[test]
    fn torch_actor_name_matches_all_torch_variants_and_rejects_other_actors() {
        for torch in [
            "PrimalWeaponTorch",
            "WeapTorch_C",
            "StandingTorch_C",
            "WallTorch_C",
            "DroppedItemTorch_C",
            "SaddleTorch_C",
            "Structure_StandingTorch_C",
            "Structure_WallTorch_C",
            "BP_StandingTorch_SPlus_C",
            "TorchPointLight",
        ] {
            assert!(is_torch_actor_name(torch), "expected '{torch}' to match torch");
        }

        for non_torch in [
            "",
            "   ",
            "Campfire_C",
            "TekGenerator_C",
            "Rex_Character_BP_C",
            "PlayerPawnTest_Male_C",
            "TorchSpark_C",
            "OmniLamp_C",
            "Floor_Stone_C",
        ] {
            assert!(!is_torch_actor_name(non_torch), "expected '{non_torch}' NOT to match torch");
        }
    }

    #[test]
    fn compute_torch_boost_applies_145x_intensity_135x_radius_with_bounds_and_no_double_boost() {
        // Normal torch values -> 1.45x intensity, 1.35x radius
        let b = compute_torch_boost(10.0, 1000.0, false).expect("valid torch should boost");
        assert!((b.intensity.unwrap() - 14.5).abs() < 1e-4);
        assert!((b.radius.unwrap() - 1350.0).abs() < 1e-3);

        // Already boosted -> None (never compounds across ticks!)
        assert_eq!(compute_torch_boost(14.5, 1350.0, true), None);

        // Out-of-bounds / NaN / Inf / zero -> safely rejected
        assert_eq!(compute_torch_boost(0.0, 0.0, false), None);
        assert_eq!(compute_torch_boost(f32::NAN, f32::INFINITY, false), None);
        assert_eq!(compute_torch_boost(-5.0, 5.0, false), None);
        assert_eq!(compute_torch_boost(2_000_000.0, 50_000.0, false), None);

        // Partial valid (e.g. extinguished intensity 0.0 but valid radius) -> boosts only radius
        let r_only = compute_torch_boost(0.0, 800.0, false).expect("valid radius should still boost");
        assert_eq!(r_only.intensity, None);
        assert!((r_only.radius.unwrap() - 1080.0).abs() < 1e-3);
    }
}

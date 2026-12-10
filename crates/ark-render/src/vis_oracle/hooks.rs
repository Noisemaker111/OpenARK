//! Win64 FFI hooks connecting all 5 domains to the unified `vis_oracle` engine.
//! Every detour and vtable hook routes through `crate::host` (`LoaderHostV1`) for
//! atomic hot-swap detachment.

use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::vis_oracle::math::{MAX_SHADOW_FRUSTUMS, ShadowFrustum, read_permuted_planes};
use crate::vis_oracle::{
    GtFrameCache, MAX_ACCUM_DT_SECS, MovementDecision, MovementInputs, PROLOGUE_CHAR_MOVE_TICK,
    PROLOGUE_DRAW_DINO_HUD, PROLOGUE_GATHER_SHADOW_PRIMS, PROLOGUE_PARTICLE_SEND_DYN,
    PROLOGUE_PARTICLE_TICK, PROLOGUE_SKEL_TICK, PROLOGUE_SKINNED_SEND_DYN,
    PROLOGUE_STATIC_TEX_WANTED_MIPS, PROLOGUE_UPDATE_STENCIL, STATS, SYM_CHAR_MOVE_TICK,
    SYM_DRAW_DINO_HUD, SYM_G_USING_NULL_RHI, SYM_GATHER_SHADOW_PRIMS, SYM_GWORLD, SYM_IS_A,
    SYM_PARTICLE_SEND_DYN, SYM_PARTICLE_TICK, SYM_PRE_CLOTH_EXEC, SYM_PRE_CLOTH_VT,
    SYM_PRIMAL_CHAR_CLASS, SYM_PRIMAL_CHAR_VT, SYM_PRIMAL_DINO_VT, SYM_SHOOTER_CHAR_VT,
    SYM_SKEL_TICK, SYM_SKINNED_SEND_DYN, SYM_STATIC_TEX_WANTED_MIPS, SYM_UPDATE_IK_CHAR,
    SYM_UPDATE_IK_DINO, SYM_UPDATE_STENCIL, SYM_WEAK_PTR_GET, SYM_WEAK_PTR_IS_VALID,
    VisOracleDomains, VisState, clamp_unseen_static_texture_mips, classify_visibility,
    decide_movement_tick, is_bone_wake_miss, is_transform_wake_miss, publish_shadow_frustums,
    publish_wake_probe, read_snapshot,
};

// ---------------------------------------------------------------------------
// PDB-verified struct offsets (ShooterGame.pdb build 21291776)
// ---------------------------------------------------------------------------
const COMP_FLAGS_A8_OFF: usize = 0x00A8; // bit 0=bRegistered, bit 3=bRenderDynamicDataDirty
const COMP_HAS_CACHED_OWNER_OFF: usize = 0x00B8; // bit 0
const COMP_CACHED_OWNER_OFF: usize = 0x00C0; // AActor*

const SCENE_COMP_BOUNDS_OFF: usize = 0x0118; // FBoxSphereBounds { Origin[3], Extent[3], Radius }
const PRIM_FLAGS_1FC_OFF: usize = 0x01FC; // bit 12 = CastShadow
const PRIM_LAST_RENDER_IGNORE_SHADOW_OFF: usize = 0x0500; // f64

const SKINNED_FLAGS_73C_OFF: usize = 0x073C; // bit 5 = bLocalUpdatedBoneTransformsOnce
const SKINNED_FLAGS_758_OFF: usize = 0x0758; // bit 0 = bForceMeshObjectUpdate
const SKINNED_SKIPPED_DT_OFF: usize = 0x0790; // f32 SkippedTickDeltaTime
const SKEL_FLAGS_A1C_OFF: usize = 0x0A1C; // bit 0 = bBlendPhysics (ragdoll)
const SKEL_IGNORE_STAGGER_OFF: usize = 0x0C18; // u8 IgnoreStaggeredUpdatesThisTick

const MOVE_UPDATED_COMP_OFF: usize = 0x00D8; // UPrimitiveComponent*
const MOVE_VELOCITY_OFF: usize = 0x00E4; // FVector
const MOVE_CHAR_OWNER_OFF: usize = 0x0148; // ACharacter*
const MOVE_MODE_OFF: usize = 0x0180; // u8 EMovementMode (1 = MOVE_Walking)
const MOVE_FLAGS_244_OFF: usize = 0x0244; // bit 25 = bForceNextFloorCheck
const MOVE_ACCEL_OFF: usize = 0x02D4; // FVector
const MOVE_MAX_SIM_STEP_OFF: usize = 0x02E0; // f32 MaxSimulationTimeStep
const MOVE_MAX_SIM_ITER_OFF: usize = 0x02E4; // i32 MaxSimulationIterations
const MOVE_FLOOR_FLAGS_OFF: usize = 0x02F8; // FFindFloorResult bit 0=bBlockingHit, bit 2=bWalkableFloor
const MOVE_FLOOR_COMP_WEAK_OFF: usize = 0x02F8 + 0x10 + 0x68; // FFindFloorResult.HitResult.Component
const MOVE_FLAGS_3CC_OFF: usize = 0x03CC; // bit 1=bHasRequestedVelocity, bit 10=bForceNextTickUpdate
const MOVE_LOST_DT_OFF: usize = 0x0430; // f32 LostDeltaTime
const MOVE_PENDING_LAUNCH_OFF: usize = 0x0440; // FVector

const CHAR_MESH_OFF: usize = 0x0508; // ACharacter::Mesh (TSubobjectPtr<USkeletalMeshComponent>)

const PTCL_TEMPLATE_OFF: usize = 0x0680; // UParticleSystem*
const PTCL_FLAGS_6A8_OFF: usize = 0x06A8; // bit 0 = bWasCompleted
const PTCL_FLAGS_720_OFF: usize = 0x0720; // bit 0 = bWarmingUp
const PTCL_FLAGS_728_OFF: usize = 0x0728; // bit 0 = bAutoDestroy
const PTCL_ACCUM_TICK_OFF: usize = 0x073C; // f32 AccumTickTime
const PTCL_ON_FINISHED_OFF: usize = 0x0800; // FOnSystemFinished (FWeakObjectPtr at +0)
const PTCL_ASYNC_TASK_OFF: usize = 0x0830; // TRefCountPtr<FGraphEvent>

const ACTOR_OWNER_OFF: usize = 0x0098; // AActor*
const ACTOR_ROLE_OFF: usize = 0x0130; // u8 ENetRole (1=SimulatedProxy, 2=Autonomous, 3=Authority)
const ACTOR_INSTIGATOR_OFF: usize = 0x0220; // APawn*
const ACTOR_ROOT_COMP_OFF: usize = 0x0250; // USceneComponent*
const ACTOR_LAST_RENDER_IGNORE_SHADOW_OFF: usize = 0x0290; // f64

const PRIMAL_CHAR_FLAGS_8A6_OFF: usize = 0x08A6; // bit 0 = bForceAlwaysUpdateMesh
const PRIMAL_CHAR_FLAGS_8A7_OFF: usize = 0x08A7; // bit 4 = bIsCarried, bit 5 = bIsCarriedAsPassenger
const PRIMAL_CHAR_FLAGS_8E8_OFF: usize = 0x08E8; // bit 0 = bIsMounted
const PRIMAL_CHAR_FLAGS_969_OFF: usize = 0x0969; // bit 0 = bIsDraggingWithOffset, bit 1 = bIsDraggedWithOffset
const PRIMAL_CHAR_FLAGS_96B_OFF: usize = 0x096B; // bit 4 = bForceAlwaysUpdateMeshAndCollision
const PRIMAL_CHAR_MOUNTED_DINO_OFF: usize = 0x0BC0; // TWeakObjectPtr<APrimalDinoCharacter>

const WORLD_OWNING_GI_OFF: usize = 0x0298; // UGameInstance*
const GI_LOCAL_PLAYERS_OFF: usize = 0x0038; // TArray<ULocalPlayer*>
const LOCAL_PLAYER_PC_OFF: usize = 0x0030; // APlayerController*
const PC_PAWN_OFF: usize = 0x0498; // APawn*
const PC_ACK_PAWN_OFF: usize = 0x04E0; // APawn*
const PC_SPEC_PAWN_OFF: usize = 0x0780; // ASpectatorPawn*

const SHADOW_LIGHT_INFO_OFF: usize = 0x0010; // const FLightSceneInfo*
const SHADOW_PRE_TRANS_OFF: usize = 0x0074; // FVector PreShadowTranslation
const SHADOW_CASTER_PERMUTED_OFF: usize = 0x0190 + 0x0080; // CasterFrustum.PermutedPlanes
const SHADOW_FLAGS_594_OFF: usize = 0x0594; // bit 5 = bDirectionalLight
const LIGHT_INFO_PROXY_OFF: usize = 0x0030; // FLightSceneProxy*
const LIGHT_PROXY_WORLD_TO_LIGHT_OFF: usize = 0x0020; // FMatrix WorldToLight (col 0 = GetDirection())

const STREAM_TEX_RESIDENT_OFF: usize = 0x000C; // i32 ResidentMips
const STREAM_TEX_MIN_ALLOWED_OFF: usize = 0x001C; // i32 MinAllowedMips
const STREAM_TEX_LAST_RENDER_OFF: usize = 0x0078; // f64 LastRenderTime
const STREAM_TEX_FLAGS_OFF: usize = 0x00A0; // bit 0 = bForceFullyLoad

const TICK_FN_TARGET_OFF: usize = 0x0048; // FActorComponentTickFunction::Target

// ---------------------------------------------------------------------------
// Function pointer & trampoline storage
// ---------------------------------------------------------------------------
static ORIG_SKEL_TICK: AtomicUsize = AtomicUsize::new(0);
static ORIG_SKINNED_SEND_DYN: AtomicUsize = AtomicUsize::new(0);
static ORIG_PRE_CLOTH_EXEC: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_IK_CHAR: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_IK_DINO: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_STENCIL: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAW_DINO_HUD: AtomicUsize = AtomicUsize::new(0);
static ORIG_CHAR_MOVE_TICK: AtomicUsize = AtomicUsize::new(0);
static ORIG_PARTICLE_TICK: AtomicUsize = AtomicUsize::new(0);
static ORIG_PARTICLE_SEND_DYN: AtomicUsize = AtomicUsize::new(0);
static ORIG_GATHER_SHADOW_PRIMS: AtomicUsize = AtomicUsize::new(0);
static ORIG_STATIC_TEX_WANTED_MIPS: AtomicUsize = AtomicUsize::new(0);

static G_USING_NULL_RHI_ADDR: AtomicUsize = AtomicUsize::new(0);
static GWORLD_ADDR: AtomicUsize = AtomicUsize::new(0);
static PRIMAL_CHAR_CLASS_FN: AtomicUsize = AtomicUsize::new(0);
static PRIMAL_CHAR_CLASS_PTR: AtomicUsize = AtomicUsize::new(0);
static IS_A_FN: AtomicUsize = AtomicUsize::new(0);
static WEAK_PTR_IS_VALID_FN: AtomicUsize = AtomicUsize::new(0);
static WEAK_PTR_GET_FN: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static GT_CACHE: RefCell<GtFrameCache> = RefCell::new(GtFrameCache::new());
}

pub(crate) fn clear_thread_local() {
    let _ = GT_CACHE.try_with(|c| {
        let mut st = c.borrow_mut();
        st.frame = u32::MAX;
        st.skipped_comps.clear();
        st.visible_sim_audit.reset();
        st.frames_since_wake_pub = 0;
    });
}

#[inline]
pub fn using_null_rhi() -> bool {
    let addr = G_USING_NULL_RHI_ADDR.load(Ordering::Relaxed);
    if addr == 0 {
        return false;
    }
    unsafe { *(addr as *const u8) != 0 }
}

#[inline]
unsafe fn is_primal_character(actor: usize) -> bool {
    if actor < 0x10000 {
        return false;
    }
    let is_a = IS_A_FN.load(Ordering::Relaxed);
    if is_a == 0 {
        return false;
    }
    let mut cls = PRIMAL_CHAR_CLASS_PTR.load(Ordering::Relaxed);
    if cls == 0 {
        let fn_addr = PRIMAL_CHAR_CLASS_FN.load(Ordering::Relaxed);
        if fn_addr == 0 {
            return false;
        }
        let f: unsafe extern "system" fn() -> usize = unsafe { core::mem::transmute(fn_addr) };
        cls = unsafe { f() };
        if cls != 0 {
            PRIMAL_CHAR_CLASS_PTR.store(cls, Ordering::Relaxed);
        }
    }
    if cls == 0 {
        return false;
    }
    let f_is_a: unsafe extern "system" fn(usize, usize) -> u8 = unsafe { core::mem::transmute(is_a) };
    unsafe { f_is_a(actor, cls) != 0 }
}

#[inline]
unsafe fn weak_ptr_get(weak_addr: usize) -> usize {
    let fn_addr = WEAK_PTR_GET_FN.load(Ordering::Relaxed);
    if fn_addr == 0 || weak_addr < 0x10000 {
        return 0;
    }
    let f: unsafe extern "system" fn(usize) -> usize = unsafe { core::mem::transmute(fn_addr) };
    unsafe { f(weak_addr) }
}

#[inline]
unsafe fn weak_ptr_is_valid(weak_addr: usize) -> bool {
    let fn_addr = WEAK_PTR_IS_VALID_FN.load(Ordering::Relaxed);
    if fn_addr == 0 || weak_addr < 0x10000 {
        return false;
    }
    let f: unsafe extern "system" fn(usize, u8, u8) -> u8 = unsafe { core::mem::transmute(fn_addr) };
    unsafe { f(weak_addr, 0, 0) != 0 }
}

/// Refreshes the Game Thread per-frame cache (snapshot + per-domain opt flags + local player/mount
/// pointers + Layer-2 `VisibleSimAudit` / `WakeAudit` periodic publishers) once per frame.
#[inline]
fn with_gt_cache<R>(f: impl FnOnce(&mut GtFrameCache) -> R) -> R {
    let cur_frame = crate::ue::gframe_counter();
    let (res, sim_probe, pub_wake) = GT_CACHE.with(|cell| {
        let mut st = cell.borrow_mut();
        let mut sim_probe = None;
        let mut pub_wake = false;
        if st.frame != cur_frame {
            st.frame = cur_frame;
            st.snap = read_snapshot();
            st.domains = VisOracleDomains::from_registry();
            st.local_pc = 0;
            st.local_pawn = 0;
            st.ack_pawn = 0;
            st.spec_pawn = 0;
            st.mounted_dino = 0;
            let gw_addr = GWORLD_ADDR.load(Ordering::Relaxed);
            if gw_addr != 0 {
                let world = unsafe { *(gw_addr as *const usize) };
                if world != st.world {
                    st.world = world;
                    st.skipped_comps.clear();
                    st.visible_sim_audit.reset();
                }
                if world >= 0x10000 {
                    let gi = unsafe { *((world + WORLD_OWNING_GI_OFF) as *const usize) };
                    if gi >= 0x10000 {
                        let lp_data = unsafe { *((gi + GI_LOCAL_PLAYERS_OFF) as *const *const usize) };
                        let lp_num = unsafe { *((gi + GI_LOCAL_PLAYERS_OFF + 8) as *const i32) };
                        if !lp_data.is_null() && lp_num > 0 {
                            let lp = unsafe { *lp_data };
                            if lp >= 0x10000 {
                                let pc = unsafe { *((lp + LOCAL_PLAYER_PC_OFF) as *const usize) };
                                if pc >= 0x10000 {
                                    st.local_pc = pc;
                                    st.local_pawn = unsafe { *((pc + PC_PAWN_OFF) as *const usize) };
                                    st.ack_pawn = unsafe { *((pc + PC_ACK_PAWN_OFF) as *const usize) };
                                    st.spec_pawn = unsafe { *((pc + PC_SPEC_PAWN_OFF) as *const usize) };
                                    if st.local_pawn >= 0x10000 && unsafe { is_primal_character(st.local_pawn) } {
                                        st.mounted_dino = unsafe { weak_ptr_get(st.local_pawn + PRIMAL_CHAR_MOUNTED_DINO_OFF) };
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let (in_world, _) = crate::diag::world_frame_state();
            let snap = st.snap;
            sim_probe = st.visible_sim_audit.on_frame(in_world, &snap);
            st.frames_since_wake_pub = st.frames_since_wake_pub.saturating_add(1);
            if st.frames_since_wake_pub >= 60 {
                st.frames_since_wake_pub = 0;
                pub_wake = true;
            }
        }
        (f(&mut st), sim_probe, pub_wake)
    });
    if let Some(p) = sim_probe {
        crate::invariants::publish_visible_sim(p);
    }
    if pub_wake {
        publish_wake_probe();
    }
    res
}

/// Checks all hard correctness exemptions for an actor: local player pawn/PC/spectator,
/// mounted/ridden dino, carried/dragged/attached-to-local actors, or `bForceAlwaysUpdateMesh`.
#[inline]
unsafe fn is_actor_exempt(st: &GtFrameCache, actor: usize) -> bool {
    if actor < 0x10000 {
        return true;
    }
    if actor == st.local_pc
        || actor == st.local_pawn
        || actor == st.ack_pawn
        || actor == st.spec_pawn
        || (st.mounted_dino != 0 && actor == st.mounted_dino)
    {
        return true;
    }
    let owner = unsafe { *((actor + ACTOR_OWNER_OFF) as *const usize) };
    if owner != 0
        && (owner == st.local_pc
            || owner == st.local_pawn
            || owner == st.ack_pawn
            || (st.mounted_dino != 0 && owner == st.mounted_dino))
    {
        return true;
    }
    let instigator = unsafe { *((actor + ACTOR_INSTIGATOR_OFF) as *const usize) };
    if instigator != 0
        && (instigator == st.local_pawn
            || instigator == st.ack_pawn
            || (st.mounted_dino != 0 && instigator == st.mounted_dino))
    {
        return true;
    }
    if unsafe { is_primal_character(actor) } {
        let f8a6 = unsafe { *((actor + PRIMAL_CHAR_FLAGS_8A6_OFF) as *const u8) };
        let f8a7 = unsafe { *((actor + PRIMAL_CHAR_FLAGS_8A7_OFF) as *const u8) };
        let f8e8 = unsafe { *((actor + PRIMAL_CHAR_FLAGS_8E8_OFF) as *const u8) };
        let f969 = unsafe { *((actor + PRIMAL_CHAR_FLAGS_969_OFF) as *const u8) };
        let f96b = unsafe { *((actor + PRIMAL_CHAR_FLAGS_96B_OFF) as *const u8) };
        // Exempt if force-always-update, mounted, carried, passenger, dragging, or dragged!
        if (f8a6 & 0x01) != 0
            || (f8a7 & 0x30) != 0
            || (f8e8 & 0x01) != 0
            || (f969 & 0x03) != 0
            || (f96b & 0x10) != 0
        {
            return true;
        }
    }
    false
}

#[inline]
unsafe fn component_cached_owner(comp: usize) -> usize {
    if comp < 0x10000 {
        return 0;
    }
    if (unsafe { *((comp + COMP_HAS_CACHED_OWNER_OFF) as *const u8) } & 1) != 0 {
        unsafe { *((comp + COMP_CACHED_OWNER_OFF) as *const usize) }
    } else {
        0
    }
}

#[inline]
unsafe fn read_comp_bounds(comp: usize) -> ([f32; 3], [f32; 3], f32) {
    let origin = unsafe { *((comp + SCENE_COMP_BOUNDS_OFF) as *const [f32; 3]) };
    let extent = unsafe { *((comp + SCENE_COMP_BOUNDS_OFF + 12) as *const [f32; 3]) };
    let radius = unsafe { *((comp + SCENE_COMP_BOUNDS_OFF + 24) as *const f32) };
    (origin, extent, radius)
}

#[inline]
unsafe fn classify_primitive_component(
    st: &mut GtFrameCache,
    vis_comp: usize,
    actor: usize,
    wake_key: Option<usize>,
) -> VisState {
    let exempt = unsafe { is_actor_exempt(st, actor) };
    let (origin, extent, radius) = unsafe { read_comp_bounds(vis_comp) };
    let cast_shadow = (unsafe { *((vis_comp + PRIM_FLAGS_1FC_OFF) as *const u32) } & (1 << 12)) != 0;
    let last_render = unsafe { *((vis_comp + PRIM_LAST_RENDER_IGNORE_SHADOW_OFF) as *const f64) };
    let was_skipped = wake_key.is_some_and(|k| st.skipped_comps.contains(&k));

    let vis = classify_visibility(
        &st.snap,
        exempt,
        origin,
        radius,
        extent,
        cast_shadow,
        last_render,
        was_skipped,
    );
    if let Some(key) = wake_key {
        match vis {
            VisState::Unseen => st.mark_skipped(key),
            _ => {
                if was_skipped {
                    st.take_was_skipped(key);
                }
            }
        }
    }
    vis
}

#[inline]
unsafe fn classify_actor_only(st: &GtFrameCache, actor: usize, cast_shadow: bool) -> VisState {
    if unsafe { is_actor_exempt(st, actor) } {
        return VisState::Exempt;
    }
    let root = unsafe { *((actor + ACTOR_ROOT_COMP_OFF) as *const usize) };
    if root < 0x10000 {
        return VisState::Exempt;
    }
    let (origin, extent, radius) = unsafe { read_comp_bounds(root) };
    let last_render = unsafe { *((actor + ACTOR_LAST_RENDER_IGNORE_SHADOW_OFF) as *const f64) };
    classify_visibility(
        &st.snap,
        false,
        origin,
        radius,
        extent,
        cast_shadow,
        last_render,
        false,
    )
}

// ---------------------------------------------------------------------------
// Domain 1: ANIMATIONS Hooks
// ---------------------------------------------------------------------------

/// `USkeletalMeshComponent::TickComponent(float DeltaTime, ELevelTick TickType, FActorComponentTickFunction* ThisTickFunction)`
unsafe extern "system" fn hook_skeletal_tick(
    comp: usize,
    dt: f32,
    tick_type: i32,
    tf: usize,
) {
    let orig: unsafe extern "system" fn(usize, f32, i32, usize) =
        unsafe { core::mem::transmute(ORIG_SKEL_TICK.load(Ordering::Relaxed)) };
    if comp < 0x10000 || tick_type != 2 {
        unsafe { orig(comp, dt, tick_type, tf) };
        return;
    }
    // Never skip ragdolls (`bBlendPhysics`) or meshes that haven't completed their initial bone
    // transform update yet (`bLocalUpdatedBoneTransformsOnce`, guarantees zero T-poses on spawn!).
    // Note: `USkeletalMeshComponent::bAnimTreeInitialised` (+0xA58 bit 5) is dead UE3 legacy and
    // is never set anywhere in `ShooterGame.exe`.
    let initialized_once = (unsafe { *((comp + SKINNED_FLAGS_73C_OFF) as *const u32) } & (1 << 5)) != 0;
    let blend_physics = (unsafe { *((comp + SKEL_FLAGS_A1C_OFF) as *const u32) } & 1) != 0;
    if !initialized_once || blend_physics {
        unsafe { orig(comp, dt, tick_type, tf) };
        return;
    }

    let owner = unsafe { component_cached_owner(comp) };
    let vis = with_gt_cache(|st| unsafe {
        if !st.domains.animations {
            st.take_was_skipped(comp);
            return VisState::Exempt;
        }
        let v = classify_primitive_component(st, comp, owner, Some(comp));
        if v.is_direct_or_exempt() {
            st.visible_sim_audit.record_visible_tick(comp);
        }
        v
    });
    match vis {
        VisState::Unseen => {
            STATS.skel_skip.fetch_add(1, Ordering::Relaxed);
            let prev = unsafe { *((comp + SKINNED_SKIPPED_DT_OFF) as *const f32) };
            let next = if prev.is_finite() { (prev + dt).min(MAX_ACCUM_DT_SECS) } else { dt.min(MAX_ACCUM_DT_SECS) };
            unsafe { *((comp + SKINNED_SKIPPED_DT_OFF) as *mut f32) = next };
            return;
        }
        VisState::VisibleShadowOnly => {
            STATS.skel_shadow_kept.fetch_add(1, Ordering::Relaxed);
            unsafe { orig(comp, dt, tick_type, tf) };
        }
        VisState::VisibleDirect { just_woke: true } => {
            STATS.skel_wake.fetch_add(1, Ordering::Relaxed);
            // 0-frame wake: bypass LOD stagger and force fresh bone matrices & GPU upload THIS frame!
            unsafe {
                *((comp + SKEL_IGNORE_STAGGER_OFF) as *mut u8) = 1;
                let f758 = *((comp + SKINNED_FLAGS_758_OFF) as *const u32);
                *((comp + SKINNED_FLAGS_758_OFF) as *mut u32) = f758 | 1; // bForceMeshObjectUpdate
                let fa8 = *((comp + COMP_FLAGS_A8_OFF) as *const u32);
                *((comp + COMP_FLAGS_A8_OFF) as *mut u32) = fa8 | (1 << 3); // bRenderDynamicDataDirty
            }
            unsafe { orig(comp, dt, tick_type, tf) };
        }
        VisState::Exempt | VisState::VisibleDirect { just_woke: false } => {
            unsafe { orig(comp, dt, tick_type, tf) };
        }
    }
}

/// `USkinnedMeshComponent::SendRenderDynamicData_Concurrent()`
unsafe extern "system" fn hook_skinned_send_dynamic(comp: usize) {
    let orig: unsafe extern "system" fn(usize) =
        unsafe { core::mem::transmute(ORIG_SKINNED_SEND_DYN.load(Ordering::Relaxed)) };
    if comp < 0x10000 {
        unsafe { orig(comp) };
        return;
    }
    let initialized_once = (unsafe { *((comp + SKINNED_FLAGS_73C_OFF) as *const u32) } & (1 << 5)) != 0;
    let force_upd = (unsafe { *((comp + SKINNED_FLAGS_758_OFF) as *const u32) } & 1) != 0;
    if initialized_once && !force_upd {
        let owner = unsafe { component_cached_owner(comp) };
        let (vis, bone_wake_miss) = with_gt_cache(|st| unsafe {
            if !st.domains.animations {
                return (VisState::Exempt, false);
            }
            let was_skipped = st.skipped_comps.contains(&comp);
            let v = classify_primitive_component(st, comp, owner, None);
            let miss = is_bone_wake_miss(was_skipped, v, force_upd);
            if miss {
                st.take_was_skipped(comp);
            }
            (v, miss)
        });
        if bone_wake_miss {
            STATS.skel_wake.fetch_add(1, Ordering::Relaxed);
            STATS.wake_bone_miss.fetch_add(1, Ordering::Relaxed);
            publish_wake_probe();
        }
        if vis.is_unseen() {
            STATS.skin_dyn_skip.fetch_add(1, Ordering::Relaxed);
            // Clear `bRenderDynamicDataDirty` (+0xA8 bit 3) so UE4 doesn't re-queue every frame.
            unsafe {
                let fa8 = *((comp + COMP_FLAGS_A8_OFF) as *const u32);
                *((comp + COMP_FLAGS_A8_OFF) as *mut u32) = fa8 & !(1 << 3);
            }
            return;
        }
    }
    unsafe { orig(comp) };
}

/// `FSkeletalMeshComponentPreClothTickFunction::ExecuteTick` (vtable slot 1)
unsafe extern "system" fn hook_pre_cloth_exec(
    tf: usize,
    dt: f32,
    tick_type: i32,
    thread: i32,
    event: usize,
) {
    let orig: unsafe extern "system" fn(usize, f32, i32, i32, usize) =
        unsafe { core::mem::transmute(ORIG_PRE_CLOTH_EXEC.load(Ordering::Relaxed)) };
    if tf >= 0x10000 && tick_type == 2 {
        let comp = unsafe { *((tf + TICK_FN_TARGET_OFF) as *const usize) };
        if comp >= 0x10000 {
            let blend_physics = (unsafe { *((comp + SKEL_FLAGS_A1C_OFF) as *const u32) } & 1) != 0;
            if !blend_physics {
                let owner = unsafe { component_cached_owner(comp) };
                let vis = with_gt_cache(|st| unsafe {
                    if !st.domains.animations {
                        return VisState::Exempt;
                    }
                    classify_primitive_component(st, comp, owner, None)
                });
                if vis.is_unseen() {
                    STATS.cloth_skip.fetch_add(1, Ordering::Relaxed);
                    return;
                }
            }
        }
    }
    unsafe { orig(tf, dt, tick_type, thread, event) };
}

/// `APrimalCharacter::UpdateIK()` (vtable slot 589) — purely visual foot-placement IK traces.
unsafe extern "system" fn hook_update_ik_char(actor: usize) {
    let orig: unsafe extern "system" fn(usize) =
        unsafe { core::mem::transmute(ORIG_UPDATE_IK_CHAR.load(Ordering::Relaxed)) };
    if actor >= 0x10000 {
        let vis = with_gt_cache(|st| unsafe {
            if !st.domains.animations {
                return VisState::Exempt;
            }
            classify_actor_only(st, actor, false)
        });
        if !vis.is_direct_or_exempt() {
            STATS.ik_skip.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    unsafe { orig(actor) };
}

/// `APrimalDinoCharacter::UpdateIK()` (vtable slot 589) — 37.6 KB `/Od` dino leg IK traces.
unsafe extern "system" fn hook_update_ik_dino(actor: usize) {
    let orig: unsafe extern "system" fn(usize) =
        unsafe { core::mem::transmute(ORIG_UPDATE_IK_DINO.load(Ordering::Relaxed)) };
    if actor >= 0x10000 {
        let vis = with_gt_cache(|st| unsafe {
            if !st.domains.animations {
                return VisState::Exempt;
            }
            classify_actor_only(st, actor, false)
        });
        if !vis.is_direct_or_exempt() {
            STATS.ik_skip.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    unsafe { orig(actor) };
}

// ---------------------------------------------------------------------------
// Domain 2: POSITION Hooks
// ---------------------------------------------------------------------------

/// `UCharacterMovementComponent::TickComponent(float DeltaTime, ELevelTick TickType, FActorComponentTickFunction* ThisTickFunction)`
unsafe extern "system" fn hook_char_move_tick(
    comp: usize,
    dt: f32,
    tick_type: i32,
    tf: usize,
) {
    let orig: unsafe extern "system" fn(usize, f32, i32, usize) =
        unsafe { core::mem::transmute(ORIG_CHAR_MOVE_TICK.load(Ordering::Relaxed)) };
    if comp < 0x10000 || tick_type != 2 || !dt.is_finite() || dt <= 0.0 {
        unsafe { orig(comp, dt, tick_type, tf) };
        return;
    }
    let owner = unsafe { *((comp + MOVE_CHAR_OWNER_OFF) as *const usize) };
    let updated = unsafe { *((comp + MOVE_UPDATED_COMP_OFF) as *const usize) };
    if owner < 0x10000 || updated < 0x10000 {
        unsafe { orig(comp, dt, tick_type, tf) };
        return;
    }

    // Classify visibility against the character's rendered `ACharacter::Mesh` (+0x508) when present
    // (falling back to `UpdatedComponent` capsule), so we get real `CastShadow` protection AND real
    // GPU occlusion (`LastRenderTimeIgnoreShadow`) for dinos behind solid walls/mountains!
    let mesh = unsafe { *((owner + CHAR_MESH_OFF) as *const usize) };
    let vis_comp = if mesh >= 0x10000 { mesh } else { updated };
    let vis = with_gt_cache(|st| unsafe {
        if !st.domains.position {
            st.take_was_skipped(comp);
            return VisState::Exempt;
        }
        classify_primitive_component(st, vis_comp, owner, Some(comp))
    });
    let role = unsafe { *((owner + ACTOR_ROLE_OFF) as *const u8) };
    let movement_mode = unsafe { *((comp + MOVE_MODE_OFF) as *const u8) };
    let vel = unsafe { *((comp + MOVE_VELOCITY_OFF) as *const [f32; 3]) };
    let accel = unsafe { *((comp + MOVE_ACCEL_OFF) as *const [f32; 3]) };
    let launch = unsafe { *((comp + MOVE_PENDING_LAUNCH_OFF) as *const [f32; 3]) };
    let f244 = unsafe { *((comp + MOVE_FLAGS_244_OFF) as *const u32) };
    let f3cc = unsafe { *((comp + MOVE_FLAGS_3CC_OFF) as *const u32) };
    let floor_flags = unsafe { *((comp + MOVE_FLOOR_FLAGS_OFF) as *const u32) };
    let floor_valid = (floor_flags & 0x05) == 0x05
        && unsafe { weak_ptr_is_valid(comp + MOVE_FLOOR_COMP_WEAK_OFF) };
    let lost_dt_raw = unsafe { *((comp + MOVE_LOST_DT_OFF) as *const f32) };
    let lost_dt = if lost_dt_raw.is_finite() && lost_dt_raw >= 0.0 { lost_dt_raw } else { 0.0 };

    let inp = MovementInputs {
        role,
        movement_mode,
        velocity_sq: vel[0] * vel[0] + vel[1] * vel[1] + vel[2] * vel[2],
        accel_sq: accel[0] * accel[0] + accel[1] * accel[1] + accel[2] * accel[2],
        pending_launch_sq: launch[0] * launch[0] + launch[1] * launch[1] + launch[2] * launch[2],
        has_requested_vel: (f3cc & (1 << 1)) != 0,
        floor_valid_walkable: floor_valid,
        force_next_floor_check: (f244 & (1 << 25)) != 0,
        lost_dt,
        dt,
    };

    let decision = decide_movement_tick(vis, inp);
    if is_transform_wake_miss(vis, decision, lost_dt) {
        STATS.move_wake.fetch_add(1, Ordering::Relaxed);
        STATS.wake_transform_miss.fetch_add(1, Ordering::Relaxed);
        publish_wake_probe();
    }
    match decision {
        MovementDecision::Skip { new_lost_dt } => {
            unsafe { *((comp + MOVE_LOST_DT_OFF) as *mut f32) = new_lost_dt };
            if role == 1 {
                STATS.move_skip_sim.fetch_add(1, Ordering::Relaxed);
            } else if inp.movement_mode == 1 && inp.velocity_sq < 1.0 && inp.accel_sq < 1.0 && inp.floor_valid_walkable {
                STATS.move_skip_auth_idle.fetch_add(1, Ordering::Relaxed);
            } else {
                STATS.move_skip_auth_active.fetch_add(1, Ordering::Relaxed);
            }
        }
        MovementDecision::Run { effective_dt, force_next, single_substep } => {
            if lost_dt > 0.0 {
                unsafe { *((comp + MOVE_LOST_DT_OFF) as *mut f32) = 0.0 };
            }
            if force_next {
                STATS.move_wake.fetch_add(1, Ordering::Relaxed);
                unsafe {
                    *((comp + MOVE_FLAGS_3CC_OFF) as *mut u32) = f3cc | (1 << 10);
                }
            }
            if single_substep {
                let prev_step = unsafe { *((comp + MOVE_MAX_SIM_STEP_OFF) as *const f32) };
                let prev_iter = unsafe { *((comp + MOVE_MAX_SIM_ITER_OFF) as *const i32) };
                unsafe {
                    *((comp + MOVE_MAX_SIM_STEP_OFF) as *mut f32) = effective_dt.max(prev_step);
                    *((comp + MOVE_MAX_SIM_ITER_OFF) as *mut i32) = 1;
                }
                unsafe { orig(comp, effective_dt, tick_type, tf) };
                unsafe {
                    *((comp + MOVE_MAX_SIM_STEP_OFF) as *mut f32) = prev_step;
                    *((comp + MOVE_MAX_SIM_ITER_OFF) as *mut i32) = prev_iter;
                }
            } else {
                unsafe { orig(comp, effective_dt, tick_type, tf) };
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Domain 3: COMPUTATIONS Hooks
// ---------------------------------------------------------------------------

/// `UParticleSystemComponent::TickComponent(float DeltaTime, ELevelTick TickType, FActorComponentTickFunction* ThisTickFunction)`
unsafe extern "system" fn hook_particle_tick(
    comp: usize,
    dt: f32,
    tick_type: i32,
    tf: usize,
) {
    let orig: unsafe extern "system" fn(usize, f32, i32, usize) =
        unsafe { core::mem::transmute(ORIG_PARTICLE_TICK.load(Ordering::Relaxed)) };
    if comp < 0x10000 || tick_type != 2 {
        unsafe { orig(comp, dt, tick_type, tf) };
        return;
    }
    // Preserve warming-up, completed, auto-destroy, pending-async, or callback-bound one-shots!
    let tpl = unsafe { *((comp + PTCL_TEMPLATE_OFF) as *const usize) };
    let completed = (unsafe { *((comp + PTCL_FLAGS_6A8_OFF) as *const u32) } & 1) != 0;
    let warming = (unsafe { *((comp + PTCL_FLAGS_720_OFF) as *const u32) } & 1) != 0;
    let auto_destroy = (unsafe { *((comp + PTCL_FLAGS_728_OFF) as *const u32) } & 1) != 0;
    let async_pending = unsafe { *((comp + PTCL_ASYNC_TASK_OFF) as *const usize) } != 0;
    let on_finished_obj = unsafe { *((comp + PTCL_ON_FINISHED_OFF) as *const i32) };
    let on_finished_serial = unsafe { *((comp + PTCL_ON_FINISHED_OFF + 4) as *const i32) };
    let has_finished_cb = on_finished_obj >= 0 && on_finished_serial != 0;
    if tpl == 0 || completed || warming || auto_destroy || async_pending || has_finished_cb {
        unsafe { orig(comp, dt, tick_type, tf) };
        return;
    }

    let owner = unsafe { component_cached_owner(comp) };
    let vis = with_gt_cache(|st| unsafe {
        if !st.domains.computations {
            st.take_was_skipped(comp);
            return VisState::Exempt;
        }
        let v = classify_primitive_component(st, comp, owner, Some(comp));
        if v.is_direct_or_exempt() {
            st.visible_sim_audit.record_visible_tick(comp);
        }
        v
    });
    match vis {
        VisState::Unseen => {
            STATS.particle_skip.fetch_add(1, Ordering::Relaxed);
            let prev = unsafe { *((comp + PTCL_ACCUM_TICK_OFF) as *const f32) };
            let next = if prev.is_finite() { prev + dt } else { dt };
            unsafe { *((comp + PTCL_ACCUM_TICK_OFF) as *mut f32) = next };
            return;
        }
        VisState::VisibleDirect { just_woke: true } => {
            STATS.particle_wake.fetch_add(1, Ordering::Relaxed);
            unsafe { orig(comp, dt, tick_type, tf) };
        }
        _ => {
            unsafe { orig(comp, dt, tick_type, tf) };
        }
    }
}

/// `UParticleSystemComponent::SendRenderDynamicData_Concurrent()`
unsafe extern "system" fn hook_particle_send_dynamic(comp: usize) {
    let orig: unsafe extern "system" fn(usize) =
        unsafe { core::mem::transmute(ORIG_PARTICLE_SEND_DYN.load(Ordering::Relaxed)) };
    if comp >= 0x10000 {
        let async_pending = unsafe { *((comp + PTCL_ASYNC_TASK_OFF) as *const usize) } != 0;
        if !async_pending {
            let owner = unsafe { component_cached_owner(comp) };
            let vis = with_gt_cache(|st| unsafe {
                if !st.domains.computations {
                    return VisState::Exempt;
                }
                classify_primitive_component(st, comp, owner, None)
            });
            if vis.is_unseen() {
                STATS.particle_dyn_skip.fetch_add(1, Ordering::Relaxed);
                unsafe {
                    let fa8 = *((comp + COMP_FLAGS_A8_OFF) as *const u32);
                    *((comp + COMP_FLAGS_A8_OFF) as *mut u32) = fa8 & !(1 << 3);
                }
                return;
            }
        }
    }
    unsafe { orig(comp) };
}

/// `APrimalCharacter::UpdateStencilValues()` — camera-only outline stencil updates.
unsafe extern "system" fn hook_update_stencil(actor: usize) {
    let orig: unsafe extern "system" fn(usize) =
        unsafe { core::mem::transmute(ORIG_UPDATE_STENCIL.load(Ordering::Relaxed)) };
    if actor >= 0x10000 {
        let vis = with_gt_cache(|st| unsafe {
            if !st.domains.computations {
                return VisState::Exempt;
            }
            classify_actor_only(st, actor, false)
        });
        if !vis.is_direct_or_exempt() {
            STATS.stencil_skip.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    unsafe { orig(actor) };
}

/// `APrimalDinoCharacter::DrawDinoFloatingHUD(AShooterHUD*, bool)` — 45.9 KB `/Od` nameplate pass.
/// Only skips when strictly outside the camera frustum (preserves in-frustum nameplates even
/// when peeking over short walls!).
unsafe extern "system" fn hook_draw_dino_hud(actor: usize, hud: usize, b_draw: u8) {
    let orig: unsafe extern "system" fn(usize, usize, u8) =
        unsafe { core::mem::transmute(ORIG_DRAW_DINO_HUD.load(Ordering::Relaxed)) };
    if actor >= 0x10000 {
        let skip = with_gt_cache(|st| unsafe {
            if !st.domains.computations || !st.snap.valid || is_actor_exempt(st, actor) {
                return false;
            }
            let root = *((actor + ACTOR_ROOT_COMP_OFF) as *const usize);
            if root < 0x10000 {
                return false;
            }
            let (origin, extent, radius) = read_comp_bounds(root);
            if !origin[0].is_finite() || !radius.is_finite() || radius <= 0.0 {
                return false;
            }
            // Add generous 120 UU vertical headroom for floating nameplate above tall dinos!
            let padded_ext = [extent[0], extent[1], extent[2] + 120.0];
            !st.snap.in_camera_frustum(origin, radius + 120.0, padded_ext)
        });
        if skip {
            STATS.dino_hud_skip.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    unsafe { orig(actor, hud, b_draw) };
}

// ---------------------------------------------------------------------------
// Domain 4: GRAPHICS Shadow Frustum Publisher Hook
// ---------------------------------------------------------------------------

#[inline]
unsafe fn collect_shadow_array(
    arr_ptr: *const u8,
    out: &mut [ShadowFrustum; MAX_SHADOW_FRUSTUMS],
    count: &mut usize,
) {
    if arr_ptr.is_null() || *count >= MAX_SHADOW_FRUSTUMS {
        return;
    }
    let data = unsafe { *(arr_ptr as *const *const *const u8) };
    let num = unsafe { *(arr_ptr.add(8) as *const i32) };
    if data.is_null() || num <= 0 {
        return;
    }
    let n = (num as usize).min(64);
    for i in 0..n {
        if *count >= MAX_SHADOW_FRUSTUMS {
            break;
        }
        let shadow = unsafe { *data.add(i) };
        if shadow.is_null() {
            continue;
        }
        let pre_trans = unsafe { *(shadow.add(SHADOW_PRE_TRANS_OFF) as *const [f32; 3]) };
        let mut sf = ShadowFrustum::EMPTY;
        sf.pre_shadow_translation = pre_trans;
        sf.num_groups = unsafe { read_permuted_planes(shadow.add(SHADOW_CASTER_PERMUTED_OFF), &mut sf.groups) };
        if sf.num_groups > 0 {
            let flags594 = unsafe { *(shadow.add(SHADOW_FLAGS_594_OFF) as *const u32) };
            if (flags594 & (1 << 5)) != 0 {
                let light_info = unsafe { *(shadow.add(SHADOW_LIGHT_INFO_OFF) as *const *const u8) };
                if !light_info.is_null() {
                    let proxy = unsafe { *(light_info.add(LIGHT_INFO_PROXY_OFF) as *const *const u8) };
                    if !proxy.is_null() {
                        // FLightSceneProxy::GetDirection() = WorldToLight column 0 (M[0][0], M[1][0], M[2][0]),
                        // verified from FDirectionalLightSceneProxy::GetLightPositionForLightShafts (02a80e72).
                        let dx = unsafe { *(proxy.add(LIGHT_PROXY_WORLD_TO_LIGHT_OFF) as *const f32) };
                        let dy = unsafe { *(proxy.add(LIGHT_PROXY_WORLD_TO_LIGHT_OFF + 0x10) as *const f32) };
                        let dz = unsafe { *(proxy.add(LIGHT_PROXY_WORLD_TO_LIGHT_OFF + 0x20) as *const f32) };
                        let len_sq = dx * dx + dy * dy + dz * dz;
                        if len_sq.is_finite() && len_sq > 0.25 {
                            let inv = len_sq.sqrt().recip();
                            sf.is_directional = true;
                            sf.light_dir = [dx * inv, dy * inv, dz * inv];
                        }
                    }
                }
            }
            out[*count] = sf;
            *count += 1;
        }
    }
}

/// `FSceneRenderer::GatherShadowPrimitives(PreShadows, WholeSceneShadows, bStaticSceneOnly)`
/// Snapshots every active shadow's exact `CasterFrustum` into `vis_oracle` before running native gather.
unsafe extern "C" fn hook_gather_shadow_primitives(
    renderer: *mut u8,
    pre_shadows: *const u8,
    whole_scene_shadows: *const u8,
    b_static_only: u8,
) {
    if crate::opt_registry::is_enabled(crate::opt_registry::ids::VIS_ORACLE_GRAPHICS) {
        let mut buf = [ShadowFrustum::EMPTY; MAX_SHADOW_FRUSTUMS];
        let mut count = 0usize;
        unsafe {
            collect_shadow_array(whole_scene_shadows, &mut buf, &mut count);
            collect_shadow_array(pre_shadows, &mut buf, &mut count);
        }
        publish_shadow_frustums(&buf[..count]);
    }

    let orig: unsafe extern "C" fn(*mut u8, *const u8, *const u8, u8) =
        unsafe { core::mem::transmute(ORIG_GATHER_SHADOW_PRIMS.load(Ordering::Relaxed)) };
    unsafe { orig(renderer, pre_shadows, whole_scene_shadows, b_static_only) };
}

// ---------------------------------------------------------------------------
// Domain 5: DATA Texture Streaming Hook
// ---------------------------------------------------------------------------

/// `FStreamingHandlerTextureStatic::GetWantedMips(out_mip, mgr, tex, out_dist)`
/// Prevents unseen static textures from streaming up to 4K mips while off-screen/occluded,
/// without evicting or downgrading any visible texture.
unsafe extern "system" fn hook_static_tex_wanted_mips(
    this: *mut u8,
    out_mip: *mut f32,
    mgr: *mut u8,
    tex: *mut u8,
    out_dist: *mut f32,
) -> *mut f32 {
    let orig: unsafe extern "system" fn(*mut u8, *mut f32, *mut u8, *mut u8, *mut f32) -> *mut f32 =
        unsafe { core::mem::transmute(ORIG_STATIC_TEX_WANTED_MIPS.load(Ordering::Relaxed)) };
    let res = unsafe { orig(this, out_mip, mgr, tex, out_dist) };
    if !tex.is_null()
        && !out_mip.is_null()
        && crate::opt_registry::is_enabled(crate::opt_registry::ids::VIS_ORACLE_DATA)
    {
        let snap = read_snapshot();
        if snap.valid && snap.world_time > 0.0 {
            let flags = unsafe { *(tex.add(STREAM_TEX_FLAGS_OFF) as *const u32) };
            let force_load = (flags & 1) != 0;
            let last_render = unsafe { *(tex.add(STREAM_TEX_LAST_RENDER_OFF) as *const f64) };
            let resident = unsafe { *(tex.add(STREAM_TEX_RESIDENT_OFF) as *const i32) };
            let min_allowed = unsafe { *(tex.add(STREAM_TEX_MIN_ALLOWED_OFF) as *const i32) };
            let wanted = unsafe { *out_mip };
            if let Some(clamped) = clamp_unseen_static_texture_mips(
                snap.world_time,
                last_render,
                force_load,
                resident,
                min_allowed,
                wanted,
            ) {
                unsafe { *out_mip = clamped };
                STATS.tex_mip_clamped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    res
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------
pub(crate) fn install_all() {
    let Some(syms) = crate::symbols() else { return };
    let base = crate::exe_base();
    let at = |name: &str| syms.rva(name).map(|r| base + r as usize);

    if let Some(a) = at(SYM_G_USING_NULL_RHI) {
        G_USING_NULL_RHI_ADDR.store(a, Ordering::Relaxed);
    }
    if let Some(a) = at(SYM_GWORLD) {
        GWORLD_ADDR.store(a, Ordering::Relaxed);
    }
    if let Some(a) = at(SYM_PRIMAL_CHAR_CLASS) {
        PRIMAL_CHAR_CLASS_FN.store(a, Ordering::Relaxed);
    }
    if let Some(a) = at(SYM_IS_A) {
        IS_A_FN.store(a, Ordering::Relaxed);
    }
    if let Some(a) = at(SYM_WEAK_PTR_IS_VALID) {
        WEAK_PTR_IS_VALID_FN.store(a, Ordering::Relaxed);
    }
    if let Some(a) = at(SYM_WEAK_PTR_GET) {
        WEAK_PTR_GET_FN.store(a, Ordering::Relaxed);
    }

    let dom = VisOracleDomains::from_registry();
    let mut ok = 0usize;

    let detours: [(bool, &str, &str, &[u8], usize, &AtomicUsize); 8] = [
        (dom.animations, "USkeletalMeshComponent::TickComponent", SYM_SKEL_TICK, PROLOGUE_SKEL_TICK, hook_skeletal_tick as *const () as usize, &ORIG_SKEL_TICK),
        (dom.animations, "USkinnedMeshComponent::SendRenderDynamicData_Concurrent", SYM_SKINNED_SEND_DYN, PROLOGUE_SKINNED_SEND_DYN, hook_skinned_send_dynamic as *const () as usize, &ORIG_SKINNED_SEND_DYN),
        (dom.position, "UCharacterMovementComponent::TickComponent", SYM_CHAR_MOVE_TICK, PROLOGUE_CHAR_MOVE_TICK, hook_char_move_tick as *const () as usize, &ORIG_CHAR_MOVE_TICK),
        (dom.computations, "UParticleSystemComponent::TickComponent", SYM_PARTICLE_TICK, PROLOGUE_PARTICLE_TICK, hook_particle_tick as *const () as usize, &ORIG_PARTICLE_TICK),
        (dom.computations, "UParticleSystemComponent::SendRenderDynamicData_Concurrent", SYM_PARTICLE_SEND_DYN, PROLOGUE_PARTICLE_SEND_DYN, hook_particle_send_dynamic as *const () as usize, &ORIG_PARTICLE_SEND_DYN),
        (dom.computations, "APrimalDinoCharacter::DrawDinoFloatingHUD", SYM_DRAW_DINO_HUD, PROLOGUE_DRAW_DINO_HUD, hook_draw_dino_hud as *const () as usize, &ORIG_DRAW_DINO_HUD),
        (dom.graphics, "FSceneRenderer::GatherShadowPrimitives", SYM_GATHER_SHADOW_PRIMS, PROLOGUE_GATHER_SHADOW_PRIMS, hook_gather_shadow_primitives as *const () as usize, &ORIG_GATHER_SHADOW_PRIMS),
        (dom.data, "FStreamingHandlerTextureStatic::GetWantedMips", SYM_STATIC_TEX_WANTED_MIPS, PROLOGUE_STATIC_TEX_WANTED_MIPS, hook_static_tex_wanted_mips as *const () as usize, &ORIG_STATIC_TEX_WANTED_MIPS),
    ];

    for (enabled, label, sym, prologue, hook, orig_slot) in detours {
        if !enabled {
            crate::log(&format!("vis_oracle: {label} skipped (domain disabled in opt_registry)"));
            continue;
        }
        let Some(addr) = at(sym) else {
            crate::log(&format!("vis_oracle: {label} missing from PDB"));
            continue;
        };
        match unsafe { crate::host::hook_detour(addr, prologue, hook, orig_slot) } {
            Ok(_) => {
                ok += 1;
                crate::log(&format!("vis_oracle: hooked {label}"));
            }
            Err(e) => crate::log(&format!("vis_oracle: skipped {label} ({e})")),
        }
    }

    // RIP-relocated detour for APrimalCharacter::UpdateStencilValues (disp32 at 15..19, end 19).
    if dom.computations {
        if let Some(addr) = at(SYM_UPDATE_STENCIL) {
            match unsafe {
                crate::host::hook_detour_rip(
                    addr,
                    PROLOGUE_UPDATE_STENCIL,
                    15,
                    19,
                    hook_update_stencil as *const () as usize,
                    &ORIG_UPDATE_STENCIL,
                )
            } {
                Ok(_) => {
                    ok += 1;
                    crate::log("vis_oracle: hooked APrimalCharacter::UpdateStencilValues");
                }
                Err(e) => crate::log(&format!("vis_oracle: skipped UpdateStencilValues ({e})")),
            }
        }
    }

    // Vtable hook for FSkeletalMeshComponentPreClothTickFunction::ExecuteTick (slot 1).
    if dom.animations {
        if let (Some(vt), Some(orig_fn)) = (at(SYM_PRE_CLOTH_VT), at(SYM_PRE_CLOTH_EXEC)) {
            if unsafe {
                crate::host::hook_vtable(
                    vt,
                    16,
                    orig_fn,
                    hook_pre_cloth_exec as *const () as usize,
                    &ORIG_PRE_CLOTH_EXEC,
                )
            }
            .is_ok()
            {
                ok += 1;
                crate::log("vis_oracle: hooked FSkeletalMeshComponentPreClothTickFunction::ExecuteTick");
            }
        }

        // Vtable hooks for UpdateIK (slot 589) on APrimalCharacter, AShooterCharacter, APrimalDinoCharacter.
        if let Some(orig_char_ik) = at(SYM_UPDATE_IK_CHAR) {
            for vt_sym in [SYM_PRIMAL_CHAR_VT, SYM_SHOOTER_CHAR_VT] {
                if let Some(vt) = at(vt_sym) {
                    if unsafe {
                        crate::host::hook_vtable(
                            vt,
                            650,
                            orig_char_ik,
                            hook_update_ik_char as *const () as usize,
                            &ORIG_UPDATE_IK_CHAR,
                        )
                    }
                    .is_ok()
                    {
                        ok += 1;
                    }
                }
            }
            crate::log("vis_oracle: hooked APrimalCharacter/AShooterCharacter::UpdateIK");
        }
        if let (Some(vt), Some(orig_dino_ik)) = (at(SYM_PRIMAL_DINO_VT), at(SYM_UPDATE_IK_DINO)) {
            if unsafe {
                crate::host::hook_vtable(
                    vt,
                    650,
                    orig_dino_ik,
                    hook_update_ik_dino as *const () as usize,
                    &ORIG_UPDATE_IK_DINO,
                )
            }
            .is_ok()
            {
                ok += 1;
                crate::log("vis_oracle: hooked APrimalDinoCharacter::UpdateIK");
            }
        }
    }

    crate::log(&format!(
        "vis_oracle: unified 5-domain visibility engine active ({ok} hooks, anim={} pos={} comp={} gfx={} data={})",
        dom.animations, dom.position, dom.computations, dom.graphics, dom.data
    ));
}

//! Unified `[!CanSee] -> Zero Work` Visibility Oracle across all 5 domains:
//!   (1) Animations  - `USkeletalMeshComponent::TickComponent`, `SendRenderDynamicData_Concurrent`,
//!                     `APrimal[Dino]Character::UpdateIK`, `FSkeletalMeshComponentPreClothTickFunction`
//!   (2) Position    - `UCharacterMovementComponent::TickComponent` (unseen `ROLE_SimulatedProxy`
//!                     skip + unseen `ROLE_Authority` stationary skip / exact-dt `LostDeltaTime`)
//!   (3) Computations- `UParticleSystemComponent::TickComponent` + `SendRenderDynamicData_Concurrent`,
//!                     `APrimalCharacter::UpdateStencilValues`, `APrimalDinoCharacter::DrawDinoFloatingHUD`
//!   (4) Graphics    - Render-thread camera `ViewFrustum` (`visfix`) + active shadow `CasterFrustum`s
//!                     (`FSceneRenderer::GatherShadowPrimitives`) published lock-free every frame
//!   (5) Data        - `FStreamingHandlerTextureStatic::GetWantedMips` unseen mip-upgrade gate
//!
//! Hard correctness invariants (zero visual, shadow, animation, or gameplay downgrades):
//! - NEVER skips local player pawn/controller, mounted/ridden dinos, carried/dragged/attached-to-local
//!   actors, authoritative gameplay/damage/inventory/network state, or audible sound emitters.
//! - NEVER drops shadows from off-screen casters whose world bounds intersect any active shadow
//!   `CasterFrustum` (`VisibleShadowOnly` preserves animated shadow pose).
//! - Instant 0-frame wake (`WakeTracker`) on `Unseen -> VisibleDirect` transitions so players
//!   never see T-poses, frozen animations, or pop-in.
//!
//! Disable with `-noarkvisoracle` or `-noarkcpufix`.

pub mod hooks;
pub mod math;

use std::cell::UnsafeCell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};

use crate::vis_oracle::math::{
    MAX_CAMERA_PLANE_GROUPS, MAX_SHADOW_FRUSTUMS, PlaneGroup, ShadowFrustum,
    frustum_intersect_sphere_box,
};

// ---------------------------------------------------------------------------
// PDB-verified symbols and exact Windows x64 prologues (ShooterGame.exe)
// ---------------------------------------------------------------------------
pub const SYM_SKEL_TICK: &str =
    "?TickComponent@USkeletalMeshComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z";
pub const SYM_SKINNED_SEND_DYN: &str =
    "?SendRenderDynamicData_Concurrent@USkinnedMeshComponent@@MEAAXXZ";
pub const SYM_PRE_CLOTH_VT: &str =
    "??_7FSkeletalMeshComponentPreClothTickFunction@@6B@";
pub const SYM_PRE_CLOTH_EXEC: &str =
    "?ExecuteTick@FSkeletalMeshComponentPreClothTickFunction@@UEAAXMW4ELevelTick@@W4Type@ENamedThreads@@AEBV?$TRefCountPtr@VFGraphEvent@@@@@Z";
pub const SYM_UPDATE_IK_CHAR: &str = "?UpdateIK@APrimalCharacter@@UEAAXXZ";
pub const SYM_UPDATE_IK_DINO: &str = "?UpdateIK@APrimalDinoCharacter@@MEAAXXZ";
pub const SYM_PRIMAL_CHAR_VT: &str = "??_7APrimalCharacter@@6BAActor@@@";
pub const SYM_SHOOTER_CHAR_VT: &str = "??_7AShooterCharacter@@6BAActor@@@";
pub const SYM_PRIMAL_DINO_VT: &str = "??_7APrimalDinoCharacter@@6BAActor@@@";
pub const SYM_UPDATE_STENCIL: &str = "?UpdateStencilValues@APrimalCharacter@@UEAAXXZ";
pub const SYM_DRAW_DINO_HUD: &str =
    "?DrawDinoFloatingHUD@APrimalDinoCharacter@@UEAAXPEAVAShooterHUD@@_N@Z";
pub const SYM_CHAR_MOVE_TICK: &str =
    "?TickComponent@UCharacterMovementComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z";
pub const SYM_PARTICLE_TICK: &str =
    "?TickComponent@UParticleSystemComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z";
pub const SYM_PARTICLE_SEND_DYN: &str =
    "?SendRenderDynamicData_Concurrent@UParticleSystemComponent@@MEAAXXZ";
pub const SYM_GATHER_SHADOW_PRIMS: &str =
    "?GatherShadowPrimitives@FSceneRenderer@@IEAAXAEBV?$TArray@PEAVFProjectedShadowInfo@@VSceneRenderingAllocator@@@@0_N@Z";
pub const SYM_STATIC_TEX_WANTED_MIPS: &str =
    "?GetWantedMips@FStreamingHandlerTextureStatic@@UEAA?AVFFloatMipLevel@@AEAUFStreamingManagerTexture@@AEAUFStreamingTexture@@AEAM@Z";
pub const SYM_G_USING_NULL_RHI: &str = "?GUsingNullRHI@@3_NA";
pub const SYM_GWORLD: &str = "?GWorld@@3VUWorldProxy@@A";
pub const SYM_PRIMAL_CHAR_CLASS: &str = "?StaticClass@APrimalCharacter@@SAPEAVUClass@@XZ";
pub const SYM_AUDIO_COMP_CLASS: &str = "?StaticClass@UAudioComponent@@SAPEAVUClass@@XZ";
pub const SYM_IS_A: &str = "?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z";
pub const SYM_WEAK_PTR_IS_VALID: &str = "?IsValid@FWeakObjectPtr@@QEBA_N_N0@Z";
pub const SYM_WEAK_PTR_GET: &str = "?Get@FWeakObjectPtr@@QEBAPEAVUObject@@XZ";

// Exact Win64 prologues extracted from ShooterGame.exe (checked by `ark-render/tools/prologues.ts`):
pub const PROLOGUE_SKEL_TICK: &[u8] = &[
    0x44, 0x89, 0x44, 0x24, 0x18, 0x53, 0x57, 0x41, 0x55, 0x48, 0x81, 0xec, 0x80, 0x00, 0x00, 0x00,
];
pub const PROLOGUE_SKINNED_SEND_DYN: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x50, 0xf6, 0x81, 0xc8, 0x00, 0x00, 0x00, 0x01, 0x48, 0x8b, 0xd9,
];
pub const PROLOGUE_CHAR_MOVE_TICK: &[u8] = &[
    0x40, 0x55, 0x56, 0x57, 0x41, 0x56, 0x48, 0x8d, 0xac, 0x24, 0xd8, 0xfe, 0xff, 0xff, 0x48, 0x81,
    0xec, 0x28, 0x02, 0x00, 0x00,
];
pub const PROLOGUE_PARTICLE_TICK: &[u8] = &[
    0x40, 0x55, 0x53, 0x41, 0x55, 0x41, 0x57, 0x48, 0x8d, 0x6c, 0x24, 0xc1, 0x48, 0x81, 0xec, 0xf8,
    0x00, 0x00, 0x00,
];
pub const PROLOGUE_PARTICLE_SEND_DYN: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x83, 0xb9, 0x30, 0x08, 0x00, 0x00, 0x00, 0x48, 0x8b,
    0xd9,
];
pub const PROLOGUE_GATHER_SHADOW_PRIMS: &[u8] = &[
    0x44, 0x88, 0x4c, 0x24, 0x20, 0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48,
    0x89, 0x4c, 0x24, 0x08,
];
pub const PROLOGUE_STATIC_TEX_WANTED_MIPS: &[u8] = &[
    0x48, 0x8b, 0xc4, 0x55, 0x57, 0x41, 0x55, 0x41, 0x56, 0x48, 0x81, 0xec, 0x08, 0x01, 0x00, 0x00,
];
// `mov [rsp+8],rcx; sub rsp,1E8h; movzx eax, byte ptr [rip+disp32]` (disp32 at 15..19, end 19).
pub const PROLOGUE_UPDATE_STENCIL: &[u8] = &[
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0xe8, 0x01, 0x00, 0x00, 0x0f, 0xb6, 0x05, 0x09,
    0xfd, 0x66, 0x04,
];
pub const PROLOGUE_DRAW_DINO_HUD: &[u8] = &[
    0x44, 0x88, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56,
    0x57,
];

/// Grace window (seconds) before an in-frustum primitive whose `LastRenderTimeIgnoreShadow`
/// has stopped advancing is confirmed hardware/HZB-occluded behind solid geometry.
pub const OCCLUSION_GRACE_SECS: f64 = 0.18;

/// Maximum accumulated delta-time (seconds) flushed on 0-frame wake so animations/particles/
/// movement never experience a giant single-frame jump.
pub const MAX_ACCUM_DT_SECS: f32 = 0.25;

/// Target authoritative physics catch-up interval (seconds) for unseen, non-exempt moving/falling
/// `ROLE_Authority` actors so trajectories, landings, and penetration resolution stay 100% intact
/// without burning 160 Hz CPU off-screen.
pub const UNSEEN_AUTH_ACTIVE_DT_SECS: f32 = 0.10;

/// Conservative margin (UU = cm) added to bounding radius when testing frustum intersection on the
/// Game Thread to absorb 1 frame of fast camera rotation or actor velocity with zero pop-in.
pub const FRUSTUM_SAFETY_MARGIN_UU: f32 = 40.0;

/// Minimum close-range audible/near-field exemption radius (UU = cm) around the camera origin so
/// actors right behind the player's shoulders (touching, footsteps, instant turn-around) stay warm.
pub const NEAR_CAMERA_EXEMPT_RADIUS_SQ: f32 = 300.0 * 300.0;

/// Classification output from the unified visibility oracle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisState {
    /// Local player, local controller, mounted/ridden dino, carried/dragged/attached-to-local,
    /// near-camera shoulder radius, or oracle not yet initialized. NEVER skip.
    Exempt,
    /// Directly visible inside the camera frustum (and not confirmed occluded behind solid walls).
    /// `just_woke == true` on the exact frame transitioning from `Unseen` -> `VisibleDirect`
    /// (triggers 0-frame pose/transform/render-data catch-up).
    VisibleDirect { just_woke: bool },
    /// Outside camera frustum or occluded, BUT casts shadows into at least one active shadow
    /// `CasterFrustum`. MUST keep shadow-casting pose/geometry intact; may skip camera-only work
    /// (IK leg traces, HUD nameplates, stencil outlines, high-mip streaming).
    VisibleShadowOnly,
    /// Outside camera frustum (or confirmed occluded behind solid geometry) AND intersects NO
    /// active shadow `CasterFrustum`. Eligible for `[!CanSee] -> Zero Work`.
    Unseen,
}

impl VisState {
    #[inline]
    pub fn is_unseen(self) -> bool {
        matches!(self, VisState::Unseen)
    }

    #[inline]
    pub fn is_direct_or_exempt(self) -> bool {
        matches!(self, VisState::Exempt | VisState::VisibleDirect { .. })
    }
}

/// Lock-free snapshot of the current frame's camera frustum + active shadow caster frustums.
#[derive(Clone, Copy)]
pub struct VisibilitySnapshot {
    pub valid: bool,
    pub view_origin: [f32; 3],
    pub view_groups: [PlaneGroup; MAX_CAMERA_PLANE_GROUPS],
    pub num_view_groups: usize,
    pub world_time: f64,
    pub camera_cut: bool,
    pub using_null_rhi: bool,
    pub frame_gen: u64,
    pub shadow_frustums: [ShadowFrustum; MAX_SHADOW_FRUSTUMS],
    pub num_shadow_frustums: usize,
}

impl VisibilitySnapshot {
    pub const EMPTY: Self = Self {
        valid: false,
        view_origin: [0.0; 3],
        view_groups: [PlaneGroup::ZERO; MAX_CAMERA_PLANE_GROUPS],
        num_view_groups: 0,
        world_time: 0.0,
        camera_cut: false,
        using_null_rhi: false,
        frame_gen: 0,
        shadow_frustums: [ShadowFrustum::EMPTY; MAX_SHADOW_FRUSTUMS],
        num_shadow_frustums: 0,
    };

    /// Tests whether world bounds `(origin, radius, extent)` intersect the camera frustum
    /// (with a conservative `FRUSTUM_SAFETY_MARGIN_UU` pad for 0-frame rotation safety).
    #[inline]
    pub fn in_camera_frustum(&self, origin: [f32; 3], radius: f32, extent: [f32; 3]) -> bool {
        if !self.valid || self.num_view_groups == 0 {
            return true;
        }
        let padded_r = radius + FRUSTUM_SAFETY_MARGIN_UU;
        let padded_e = [
            extent[0] + FRUSTUM_SAFETY_MARGIN_UU,
            extent[1] + FRUSTUM_SAFETY_MARGIN_UU,
            extent[2] + FRUSTUM_SAFETY_MARGIN_UU,
        ];
        frustum_intersect_sphere_box(&self.view_groups[..self.num_view_groups], origin, padded_r, padded_e)
    }

    /// Tests whether world bounds can cast a visible shadow into the camera view via any active
    /// shadow's `CasterFrustum` (plus analytical directional shadow ray intersection for sun CSM).
    #[inline]
    pub fn in_any_shadow_frustum(&self, origin: [f32; 3], radius: f32, extent: [f32; 3]) -> bool {
        if !self.valid || self.num_shadow_frustums == 0 {
            return false;
        }
        let view_groups = &self.view_groups[..self.num_view_groups];
        for sf in &self.shadow_frustums[..self.num_shadow_frustums] {
            if sf.can_cast_visible_shadow(view_groups, origin, radius, extent) {
                return true;
            }
        }
        false
    }
}

/// Lock-free seqlock holding the live `VisibilitySnapshot` shared from Render Thread -> Game Thread.
/// Render Thread is the sole writer; Game Thread reads with zero locks (~15 ns).
struct SnapshotSeqlock {
    seq: AtomicU64,
    data: UnsafeCell<VisibilitySnapshot>,
}
unsafe impl Sync for SnapshotSeqlock {}

impl SnapshotSeqlock {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            data: UnsafeCell::new(VisibilitySnapshot::EMPTY),
        }
    }

    #[inline]
    fn write_with(&self, f: impl FnOnce(&mut VisibilitySnapshot)) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Release);
        fence(Ordering::AcqRel);
        unsafe { f(&mut *self.data.get()) };
        fence(Ordering::Release);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    #[inline]
    fn read(&self) -> VisibilitySnapshot {
        for _ in 0..8 {
            let s1 = self.seq.load(Ordering::Acquire);
            if (s1 & 1) != 0 {
                core::hint::spin_loop();
                continue;
            }
            let snap = unsafe { *self.data.get() };
            fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Acquire);
            if s1 == s2 {
                return snap;
            }
        }
        VisibilitySnapshot::EMPTY
    }
}

static SNAPSHOT: SnapshotSeqlock = SnapshotSeqlock::new();
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Lock-free read of the latest published camera + shadow frustum snapshot (~15 ns).
pub fn latest_snapshot() -> VisibilitySnapshot {
    SNAPSHOT.read()
}

/// Live per-domain enable mask backed by Layer-4 `opt_registry::is_enabled(...)` so `O(log N)`
/// bisection isolates each of the 5 `vis_oracle.*` domains independently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisOracleDomains {
    pub animations: bool,
    pub position: bool,
    pub computations: bool,
    pub graphics: bool,
    pub data: bool,
}

impl VisOracleDomains {
    #[inline]
    pub fn from_registry() -> Self {
        use crate::opt_registry::{ids, is_enabled};
        Self {
            animations: is_enabled(ids::VIS_ORACLE_ANIMATIONS),
            position: is_enabled(ids::VIS_ORACLE_POSITION),
            computations: is_enabled(ids::VIS_ORACLE_COMPUTATIONS),
            graphics: is_enabled(ids::VIS_ORACLE_GRAPHICS),
            data: is_enabled(ids::VIS_ORACLE_DATA),
        }
    }
}

/// Per-window Game Thread tracker for Layer-2 `VISIBLE_SIM_FROZEN` (`invariants::VisibleSimProbe`).
/// Tracks directly-visible simulation components (particles, skeletal meshes) across a 60-frame
/// active-world window with zero locks and zero hot-path atomics.
pub struct VisibleSimAudit {
    last_world_time: f64,
    world_motion_active: bool,
    observed_frames: u64,
    ticked_visible: HashSet<usize>,
    frozen_visible: HashSet<usize>,
}

impl VisibleSimAudit {
    pub fn new() -> Self {
        Self {
            last_world_time: 0.0,
            world_motion_active: false,
            observed_frames: 0,
            ticked_visible: HashSet::with_capacity(64),
            frozen_visible: HashSet::new(),
        }
    }

    pub fn reset(&mut self) {
        self.last_world_time = 0.0;
        self.world_motion_active = false;
        self.observed_frames = 0;
        self.ticked_visible.clear();
        self.frozen_visible.clear();
    }

    /// Advances the observation window by one Game Thread frame, returning a completed
    /// `VisibleSimProbe` every 60 active frames (well above `VISIBLE_SIM_MIN_FRAMES = 30`).
    pub fn on_frame(
        &mut self,
        in_world: bool,
        snap: &VisibilitySnapshot,
    ) -> Option<crate::invariants::VisibleSimProbe> {
        if !in_world || !snap.valid || snap.camera_cut || snap.world_time <= 0.0 {
            self.reset();
            return None;
        }
        if self.last_world_time > 0.0 {
            if snap.world_time < self.last_world_time {
                self.reset();
                self.last_world_time = snap.world_time;
                return None;
            }
            if snap.world_time > self.last_world_time + 1e-6 {
                self.world_motion_active = true;
                self.observed_frames += 1;
            }
        }
        self.last_world_time = snap.world_time;

        if self.observed_frames >= 60 {
            let probe = self.finish_window();
            return Some(probe);
        }
        None
    }

    #[inline]
    pub fn record_visible_tick(&mut self, comp: usize) {
        self.frozen_visible.remove(&comp);
        if self.ticked_visible.len() < 256 {
            self.ticked_visible.insert(comp);
        }
    }

    #[inline]
    pub fn record_visible_skipped(&mut self, comp: usize) {
        if !self.ticked_visible.contains(&comp) && self.frozen_visible.len() < 256 {
            self.frozen_visible.insert(comp);
        }
    }

    pub fn finish_window(&mut self) -> crate::invariants::VisibleSimProbe {
        let sims_with_zero_ticks = self.frozen_visible.len() as u64;
        let primary_visible_sims = self.ticked_visible.len() as u64 + sims_with_zero_ticks;
        let probe = crate::invariants::VisibleSimProbe {
            world_motion_active: self.world_motion_active,
            observed_frames: self.observed_frames,
            primary_visible_sims,
            sims_with_zero_ticks,
        };
        self.world_motion_active = false;
        self.observed_frames = 0;
        self.ticked_visible.clear();
        self.frozen_visible.clear();
        probe
    }
}

/// Pure Layer-2 wake-order check for `USkinnedMeshComponent::SendRenderDynamicData_Concurrent`:
/// returns `true` iff a previously skipped component entered `VisibleDirect` and reached render
/// dynamic-data upload without its bone refresh running (`!force_mesh_update`).
#[inline]
pub fn is_bone_wake_miss(was_skipped: bool, vis: VisState, force_mesh_update: bool) -> bool {
    was_skipped && matches!(vis, VisState::VisibleDirect { .. }) && !force_mesh_update
}

/// Pure Layer-2 wake-order check for `UCharacterMovementComponent::TickComponent`:
/// returns `true` iff a `VisibleDirect` actor was skipped or woke with stale `lost_dt > 0` without
/// forcing an immediate transform refresh (`force_next`).
#[inline]
pub fn is_transform_wake_miss(vis: VisState, decision: MovementDecision, lost_dt: f32) -> bool {
    if !matches!(vis, VisState::VisibleDirect { .. }) {
        return false;
    }
    match decision {
        MovementDecision::Skip { .. } => true,
        MovementDecision::Run { force_next, .. } => {
            matches!(vis, VisState::VisibleDirect { just_woke: true }) && lost_dt > 0.0 && !force_next
        }
    }
}

/// Per-frame Game Thread cache of the snapshot + local-player exemption pointers so we read the
/// seqlock and local-player chain ONCE per Game Thread frame rather than per component.
pub(crate) struct GtFrameCache {
    pub frame: u32,
    pub snap: VisibilitySnapshot,
    pub domains: VisOracleDomains,
    pub world: usize,
    pub local_pc: usize,
    pub local_pawn: usize,
    pub ack_pawn: usize,
    pub spec_pawn: usize,
    pub mounted_dino: usize,
    /// Components currently skipped as `Unseen` — removed immediately on frame 0 when visible
    /// to trigger instant 0-frame pose/transform/render-data wake!
    pub skipped_comps: HashSet<usize>,
    /// Per-window Layer-2 `VISIBLE_SIM_FROZEN` audit state (Game Thread only, 0 locks).
    pub visible_sim_audit: VisibleSimAudit,
    pub frames_since_wake_pub: u32,
}

impl GtFrameCache {
    fn new() -> Self {
        Self {
            frame: u32::MAX,
            snap: VisibilitySnapshot::EMPTY,
            domains: VisOracleDomains::from_registry(),
            world: 0,
            local_pc: 0,
            local_pawn: 0,
            ack_pawn: 0,
            spec_pawn: 0,
            mounted_dino: 0,
            skipped_comps: HashSet::with_capacity(512),
            visible_sim_audit: VisibleSimAudit::new(),
            frames_since_wake_pub: 0,
        }
    }

    /// Records a component as skipped (`Unseen`) so its next visible frame receives `just_woke = true`.
    #[inline]
    pub fn mark_skipped(&mut self, comp: usize) {
        // Bound growth across map travel / GC churn without affecting live actors.
        if self.skipped_comps.len() > 8192 {
            self.skipped_comps.clear();
        }
        self.skipped_comps.insert(comp);
    }

    /// Consumes the skipped flag for `comp`, returning `true` iff it was skipped on a prior frame.
    #[inline]
    pub fn take_was_skipped(&mut self, comp: usize) -> bool {
        self.skipped_comps.remove(&comp)
    }
}

/// Pure, unit-testable visibility classifier: combines exemptions, near-camera radius,
/// camera frustum, GPU/HZB occlusion (`last_render_ignore_shadow`), shadow `CasterFrustum`s,
/// and 0-frame wake state (`was_skipped`).
#[inline]
pub fn classify_visibility(
    snap: &VisibilitySnapshot,
    exempt: bool,
    origin: [f32; 3],
    radius: f32,
    extent: [f32; 3],
    cast_shadow: bool,
    last_render_ignore_shadow: f64,
    was_skipped: bool,
) -> VisState {
    if exempt || !snap.valid || snap.num_view_groups == 0 {
        return VisState::Exempt;
    }
    if !origin[0].is_finite()
        || !origin[1].is_finite()
        || !origin[2].is_finite()
        || !radius.is_finite()
        || radius <= 0.0
    {
        return VisState::Exempt;
    }

    // Near-camera shoulder exemption: anything touching or right behind the player stays warm
    // for zero-latency 180° flicks and close-quarters combat/audio.
    let dx = origin[0] - snap.view_origin[0];
    let dy = origin[1] - snap.view_origin[1];
    let dz = origin[2] - snap.view_origin[2];
    let eff_r = radius.max(0.0);
    let dist_sq = dx * dx + dy * dy + dz * dz;
    let near_thresh = eff_r + 300.0;
    if dist_sq <= near_thresh * near_thresh && dist_sq <= (eff_r + 300.0) * (eff_r + 300.0) {
        if dist_sq <= NEAR_CAMERA_EXEMPT_RADIUS_SQ || (dist_sq.sqrt() - eff_r) <= 150.0 {
            return VisState::Exempt;
        }
    }

    let in_cam = snap.in_camera_frustum(origin, radius, extent);
    if in_cam {
        // 0-frame instant wake: if the actor was previously skipped (entering frustum now) or
        // the camera just cut/teleported, wake immediately on THIS frame without waiting for GPU
        // occlusion readback!
        if was_skipped || snap.camera_cut {
            return VisState::VisibleDirect { just_woke: was_skipped };
        }
        // In headless (`GUsingNullRHI`), occlusion queries are not executed; frustum membership
        // is authoritative. On real D3D11/Vulkan, if `LastRenderTimeIgnoreShadow` has stopped
        // advancing for > OCCLUSION_GRACE_SECS while inside the frustum, hardware/HZB occlusion
        // has confirmed the object is hidden behind solid walls/mountains.
        if snap.using_null_rhi || snap.world_time <= 0.0 || last_render_ignore_shadow <= 0.0 {
            return VisState::VisibleDirect { just_woke: false };
        }
        let age = snap.world_time - last_render_ignore_shadow;
        if age <= OCCLUSION_GRACE_SECS {
            return VisState::VisibleDirect { just_woke: false };
        }
        // Confirmed occluded behind solid geometry: still check shadow caster frustums so an
        // occluded pillar/dino behind a wall whose shadow extends into view NEVER drops its shadow!
        if cast_shadow && snap.in_any_shadow_frustum(origin, radius, extent) {
            return VisState::VisibleShadowOnly;
        }
        return VisState::Unseen;
    }

    // Outside camera frustum: check active shadow `CasterFrustum`s before declaring Unseen.
    if cast_shadow && snap.in_any_shadow_frustum(origin, radius, extent) {
        return VisState::VisibleShadowOnly;
    }
    VisState::Unseen
}

/// Pure, unit-testable movement decision for `UCharacterMovementComponent::TickComponent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MovementDecision {
    /// Run native movement tick with `effective_dt` (clearing `LostDeltaTime`).
    /// When `single_substep` is true (unseen moving/falling authoritative actor stepping at 10 Hz),
    /// the caller caps `MaxSimulationIterations = 1` and `MaxSimulationTimeStep = effective_dt`
    /// for that single call so UE4 executes 1 continuous swept query instead of exploding into
    /// 3-5 PhysX substeps.
    Run { effective_dt: f32, force_next: bool, single_substep: bool },
    /// Skip this frame and store `new_lost_dt` into `LostDeltaTime` (`+0x430`).
    Skip { new_lost_dt: f32 },
}

/// Movement state inputs extracted from `UCharacterMovementComponent` for pure decision testing.
#[derive(Clone, Copy, Debug)]
pub struct MovementInputs {
    pub role: u8,                  // 1 = ROLE_SimulatedProxy, 2 = AutonomousProxy, 3 = Authority
    pub movement_mode: u8,         // 1 = MOVE_Walking, 3 = MOVE_Falling, 5 = MOVE_Flying, etc.
    pub velocity_sq: f32,
    pub accel_sq: f32,
    pub pending_launch_sq: f32,
    pub has_requested_vel: bool,
    pub floor_valid_walkable: bool,
    pub force_next_floor_check: bool,
    pub lost_dt: f32,
    pub dt: f32,
}

/// Decides whether an actor's `UCharacterMovementComponent::TickComponent` runs or defers cleanly.
#[inline]
pub fn decide_movement_tick(vis: VisState, inp: MovementInputs) -> MovementDecision {
    match vis {
        VisState::Exempt | VisState::VisibleShadowOnly | VisState::VisibleDirect { just_woke: false } => {
            MovementDecision::Run { effective_dt: inp.dt, force_next: false, single_substep: false }
        }
        VisState::VisibleDirect { just_woke: true } => {
            // 0-frame wake: run immediately with a single normal frame step (never dumping
            // 0.25s of accumulated lost_dt into a 5-substep PhysFalling spike on camera turn).
            let force_next = inp.lost_dt > 0.0;
            MovementDecision::Run {
                effective_dt: inp.dt.min(0.05),
                force_next,
                single_substep: false,
            }
        }
        VisState::Unseen => {
            // Multiplayer non-local simulated proxy (`ROLE_SimulatedProxy == 1`):
            // Server is authoritative; skip visual client-side simulation/floor sweeps while unseen
            // and snap cleanly on 0-frame wake.
            if inp.role == 1 {
                let new_lost = (inp.lost_dt + inp.dt).min(MAX_ACCUM_DT_SECS);
                return MovementDecision::Skip { new_lost_dt: new_lost };
            }
            // Authoritative (`ROLE_Authority == 3`, single-player / listen server):
            if inp.role == 3 {
                let stationary_grounded = inp.movement_mode == 1
                    && inp.velocity_sq < 1.0
                    && inp.accel_sq < 1.0
                    && inp.pending_launch_sq == 0.0
                    && !inp.has_requested_vel
                    && inp.floor_valid_walkable
                    && !inp.force_next_floor_check;
                if stationary_grounded {
                    // Physically at rest on a valid walkable floor and completely unseen:
                    // zero motion, zero forces -> 0 Hz until velocity, accel, floor, or visibility changes.
                    let new_lost = (inp.lost_dt + inp.dt).min(MAX_ACCUM_DT_SECS);
                    return MovementDecision::Skip { new_lost_dt: new_lost };
                }
                // Moving/falling/flying authoritative actor while unseen:
                // step at 10 Hz using ONE continuous swept query (`single_substep = true`) so
                // unseen actors advance with real wall-clock dt without multi-substep feedback loops.
                let accum = inp.lost_dt + inp.dt;
                if accum < UNSEEN_AUTH_ACTIVE_DT_SECS {
                    return MovementDecision::Skip { new_lost_dt: accum };
                }
                return MovementDecision::Run {
                    effective_dt: accum.min(0.15),
                    force_next: false,
                    single_substep: true,
                };
            }
            // AutonomousProxy (2) or unknown role: never skip.
            MovementDecision::Run { effective_dt: inp.dt, force_next: false, single_substep: false }
        }
    }
}

/// Pure, unit-testable texture streaming mip clamp for `FStreamingHandlerTextureStatic::GetWantedMips`.
/// Returns `Some(clamped_mips)` if the texture is confirmed unseen and tried to stream higher mips
/// than already resident, or `None` to preserve the engine's exact computed wanted mips.
#[inline]
pub fn clamp_unseen_static_texture_mips(
    world_time: f64,
    last_render_time: f64,
    force_fully_load: bool,
    resident_mips: i32,
    min_allowed_mips: i32,
    wanted_mips: f32,
) -> Option<f32> {
    if force_fully_load || world_time <= 0.0 || last_render_time <= 0.0 {
        return None;
    }
    // Only gate textures confirmed unrendered for > 1.0 s (leaves initial load & recently visible
    // textures 100% untouched).
    if (world_time - last_render_time) <= 1.0 {
        return None;
    }
    let cap = resident_mips.max(min_allowed_mips).max(1) as f32;
    if wanted_mips > cap {
        Some(cap)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Render Thread Publishers (called from `visfix/frustum.rs` & `hooks.rs`)
// ---------------------------------------------------------------------------

/// Publishes the primary game view's exact camera frustum, origin, and world time from
/// `visfix::frustum::hook_frustum_cull` (zero extra frustum math).
pub fn publish_camera_view(
    view_origin: [f32; 3],
    groups: &[PlaneGroup],
    world_time: f64,
    camera_cut: bool,
    using_null_rhi: bool,
) {
    if !crate::opt_registry::is_enabled(crate::opt_registry::ids::VIS_ORACLE_GRAPHICS) {
        if SNAPSHOT.read().valid {
            SNAPSHOT.write_with(|s| *s = VisibilitySnapshot::EMPTY);
        }
        return;
    }
    if groups.is_empty() {
        return;
    }
    STATS.cam_views_pub.fetch_add(1, Ordering::Relaxed);
    let n = groups.len().min(MAX_CAMERA_PLANE_GROUPS);
    SNAPSHOT.write_with(|s| {
        s.valid = true;
        s.view_origin = view_origin;
        s.view_groups[..n].copy_from_slice(&groups[..n]);
        s.num_view_groups = n;
        s.world_time = world_time;
        s.camera_cut = camera_cut;
        s.using_null_rhi = using_null_rhi;
        s.frame_gen = s.frame_gen.wrapping_add(1);
    });
}

/// Publishes the active shadow `CasterFrustum`s captured by `hook_gather_shadow_primitives`.
pub fn publish_shadow_frustums(frustums: &[ShadowFrustum]) {
    if !crate::opt_registry::is_enabled(crate::opt_registry::ids::VIS_ORACLE_GRAPHICS) {
        return;
    }
    let n = frustums.len().min(MAX_SHADOW_FRUSTUMS);
    STATS.shadow_frustums_pub.fetch_add(n as u64, Ordering::Relaxed);
    SNAPSHOT.write_with(|s| {
        s.shadow_frustums[..n].copy_from_slice(&frustums[..n]);
        s.num_shadow_frustums = n;
    });
}

/// Reads a consistent lock-free snapshot of the current camera & shadow frustums.
#[inline]
pub fn read_snapshot() -> VisibilitySnapshot {
    SNAPSHOT.read()
}

// ---------------------------------------------------------------------------
// Live 5-Domain Telemetry Counters
// ---------------------------------------------------------------------------
pub(crate) struct OracleStats {
    pub cam_views_pub: AtomicU64,
    pub shadow_frustums_pub: AtomicU64,
    pub skel_skip: AtomicU64,
    pub skel_shadow_kept: AtomicU64,
    pub skel_wake: AtomicU64,
    pub skin_dyn_skip: AtomicU64,
    pub ik_skip: AtomicU64,
    pub cloth_skip: AtomicU64,
    pub move_skip_sim: AtomicU64,
    pub move_skip_auth_idle: AtomicU64,
    pub move_skip_auth_active: AtomicU64,
    pub move_wake: AtomicU64,
    pub particle_skip: AtomicU64,
    pub particle_wake: AtomicU64,
    pub particle_dyn_skip: AtomicU64,
    pub stencil_skip: AtomicU64,
    pub dino_hud_skip: AtomicU64,
    pub tex_mip_clamped: AtomicU64,
    pub wake_bone_miss: AtomicU64,
    pub wake_transform_miss: AtomicU64,
}

impl OracleStats {
    const fn new() -> Self {
        Self {
            cam_views_pub: AtomicU64::new(0),
            shadow_frustums_pub: AtomicU64::new(0),
            skel_skip: AtomicU64::new(0),
            skel_shadow_kept: AtomicU64::new(0),
            skel_wake: AtomicU64::new(0),
            skin_dyn_skip: AtomicU64::new(0),
            ik_skip: AtomicU64::new(0),
            cloth_skip: AtomicU64::new(0),
            move_skip_sim: AtomicU64::new(0),
            move_skip_auth_idle: AtomicU64::new(0),
            move_skip_auth_active: AtomicU64::new(0),
            move_wake: AtomicU64::new(0),
            particle_skip: AtomicU64::new(0),
            particle_wake: AtomicU64::new(0),
            particle_dyn_skip: AtomicU64::new(0),
            stencil_skip: AtomicU64::new(0),
            dino_hud_skip: AtomicU64::new(0),
            tex_mip_clamped: AtomicU64::new(0),
            wake_bone_miss: AtomicU64::new(0),
            wake_transform_miss: AtomicU64::new(0),
        }
    }
}

pub(crate) static STATS: OracleStats = OracleStats::new();

/// Snapshot of live `VIS_ORACLE_WAKE_MISS` counters from lock-free atomics.
pub fn current_wake_probe() -> crate::invariants::VisOracleWakeProbe {
    let wake_transitions = STATS.skel_wake.load(Ordering::Relaxed)
        + STATS.move_wake.load(Ordering::Relaxed)
        + STATS.particle_wake.load(Ordering::Relaxed);
    crate::invariants::VisOracleWakeProbe {
        wake_transitions,
        rendered_before_bone_refresh: STATS.wake_bone_miss.load(Ordering::Relaxed),
        rendered_before_transform_refresh: STATS.wake_transform_miss.load(Ordering::Relaxed),
    }
}

/// Publishes the current `VIS_ORACLE_WAKE_MISS` atomic counters to Layer-2 `invariants`.
pub fn publish_wake_probe() {
    crate::invariants::publish_vis_wake(current_wake_probe());
}

pub fn stats_summary() -> String {
    if !INSTALLED.load(Ordering::Relaxed) {
        return String::new();
    }
    let cv = STATS.cam_views_pub.load(Ordering::Relaxed);
    let sf = STATS.shadow_frustums_pub.load(Ordering::Relaxed);
    let sk_s = STATS.skel_skip.load(Ordering::Relaxed);
    let sk_sh = STATS.skel_shadow_kept.load(Ordering::Relaxed);
    let sk_w = STATS.skel_wake.load(Ordering::Relaxed);
    let sd = STATS.skin_dyn_skip.load(Ordering::Relaxed);
    let ik = STATS.ik_skip.load(Ordering::Relaxed);
    let cl = STATS.cloth_skip.load(Ordering::Relaxed);
    let ms = STATS.move_skip_sim.load(Ordering::Relaxed);
    let mai = STATS.move_skip_auth_idle.load(Ordering::Relaxed);
    let maa = STATS.move_skip_auth_active.load(Ordering::Relaxed);
    let mw = STATS.move_wake.load(Ordering::Relaxed);
    let ps = STATS.particle_skip.load(Ordering::Relaxed);
    let pw = STATS.particle_wake.load(Ordering::Relaxed);
    let pd = STATS.particle_dyn_skip.load(Ordering::Relaxed);
    let st = STATS.stencil_skip.load(Ordering::Relaxed);
    let dh = STATS.dino_hud_skip.load(Ordering::Relaxed);
    let tm = STATS.tex_mip_clamped.load(Ordering::Relaxed);

    format!(
        "vis_oracle: views={cv} shadow_frustums={sf} | anim(skel_skip={sk_s} shadow_kept={sk_sh} wake={sk_w} dyn_skip={sd} ik_skip={ik} cloth_skip={cl}) | pos(sim_skip={ms} auth_idle={mai} auth_active={maa} wake={mw}) | comp(ptcl_skip={ps} ptcl_wake={pw} ptcl_dyn={pd} stencil_skip={st} dino_hud_skip={dh}) | data(tex_clamp={tm})"
    )
}

pub fn install() {
    if !crate::in_shootergame()
        || crate::has_switch("-noarkcpufix")
        || crate::has_switch("-noarkvisoracle")
    {
        crate::log("vis_oracle: disabled by -noarkvisoracle/-noarkcpufix");
        return;
    }
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    hooks::install_all();
}

pub fn on_deactivate() {
    publish_wake_probe();
    INSTALLED.store(false, Ordering::Release);
    SNAPSHOT.write_with(|s| *s = VisibilitySnapshot::EMPTY);
    hooks::clear_thread_local();
}

// ---------------------------------------------------------------------------
// Offline Unit Tests (proving all invariants before touching live ARK)
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use crate::vis_oracle::math::frustum_intersect_sphere_box_scalar;

    /// Builds a simple axis-aligned camera frustum looking along `+X` from origin `(0, 0, 0)`:
    /// inside when `x in [10, 5000]`, `|y| <= x`, `|z| <= x`.
    /// UE4 `FConvexVolume` outward-normal convention: point outside iff `dot(n, p) - w > 0`.
    fn make_forward_x_snapshot(world_time: f64, using_null_rhi: bool) -> VisibilitySnapshot {
        let inv_s2 = std::f32::consts::FRAC_1_SQRT_2;
        let g0 = PlaneGroup::from_planes(&[
            [-1.0, 0.0, 0.0, -10.0],     // near: -x - (-10) = 10 - x > 0 => x < 10
            [1.0, 0.0, 0.0, 5000.0],     // far:   x - 5000 > 0 => x > 5000
            [-inv_s2, inv_s2, 0.0, 0.0], // right: (-x + y)/sqrt2 > 0 => y > x
            [-inv_s2, -inv_s2, 0.0, 0.0], // left: (-x - y)/sqrt2 > 0 => y < -x
        ]);
        let g1 = PlaneGroup::from_planes(&[
            [-inv_s2, 0.0, inv_s2, 0.0],  // top:    z > x
            [-inv_s2, 0.0, -inv_s2, 0.0], // bottom: z < -x
        ]);
        let mut s = VisibilitySnapshot::EMPTY;
        s.valid = true;
        s.view_origin = [0.0, 0.0, 0.0];
        s.view_groups[0] = g0;
        s.view_groups[1] = g1;
        s.num_view_groups = 2;
        s.world_time = world_time;
        s.using_null_rhi = using_null_rhi;
        s
    }

    #[test]
    fn classifies_visible_behind_camera_occluded_and_shadow_caster() {
        let mut snap = make_forward_x_snapshot(100.0, false);

        // 1. Directly in front of camera, freshly rendered -> VisibleDirect (not waking).
        let vis = classify_visibility(&snap, false, [1000.0, 0.0, 0.0], 80.0, [50.0; 3], true, 99.98, false);
        assert_eq!(vis, VisState::VisibleDirect { just_woke: false });

        // 2. Behind camera at (-1000, 0, 0) with no shadow frustum -> Unseen.
        let behind = classify_visibility(&snap, false, [-1000.0, 0.0, 0.0], 80.0, [50.0; 3], true, 99.98, false);
        assert_eq!(behind, VisState::Unseen);

        // 3. Behind camera at (-1000, 0, 0) BUT sun shadow CasterFrustum covers [-1500..2000, -500..500, -500..500]!
        //    Shadow-casting object MUST be preserved as VisibleShadowOnly; non-shadow object stays Unseen!
        let mut sf = ShadowFrustum::EMPTY;
        sf.pre_shadow_translation = [0.0, 0.0, 0.0];
        sf.groups[0] = PlaneGroup::from_planes(&[
            [-1.0, 0.0, 0.0, 1500.0], // x < -1500 outside
            [1.0, 0.0, 0.0, 2000.0],  // x > 2000 outside
            [0.0, 1.0, 0.0, 500.0],
            [0.0, -1.0, 0.0, 500.0],
        ]);
        sf.groups[1] = PlaneGroup::from_planes(&[
            [0.0, 0.0, 1.0, 500.0],
            [0.0, 0.0, -1.0, 500.0],
        ]);
        sf.num_groups = 2;
        snap.shadow_frustums[0] = sf;
        snap.num_shadow_frustums = 1;

        let shadow_caster = classify_visibility(&snap, false, [-1000.0, 0.0, 0.0], 80.0, [50.0; 3], true, 90.0, false);
        assert_eq!(shadow_caster, VisState::VisibleShadowOnly);

        let non_shadow = classify_visibility(&snap, false, [-1000.0, 0.0, 0.0], 80.0, [50.0; 3], false, 90.0, false);
        assert_eq!(non_shadow, VisState::Unseen);

        // 4. Inside camera frustum at (2500, 0, 0), confirmed occluded behind a solid mountain
        //    (LastRenderTimeIgnoreShadow stale by 2.0 s > OCCLUSION_GRACE_SECS) and outside shadow frustum -> Unseen!
        let occluded = classify_visibility(&snap, false, [2500.0, 0.0, 0.0], 80.0, [50.0; 3], true, 98.0, false);
        assert_eq!(occluded, VisState::Unseen);

        // 5. Same occluded position, but inside shadow CasterFrustum (at x=1500) -> VisibleShadowOnly!
        let occluded_shadow = classify_visibility(&snap, false, [1500.0, 0.0, 0.0], 80.0, [50.0; 3], true, 98.0, false);
        assert_eq!(occluded_shadow, VisState::VisibleShadowOnly);
    }

    #[test]
    fn zero_frame_wake_and_exemptions_hold() {
        let snap = make_forward_x_snapshot(100.0, false);

        // Previously skipped actor enters camera frustum -> instant 0-frame wake EVEN BEFORE
        // LastRenderTimeIgnoreShadow catches up!
        let woke = classify_visibility(&snap, false, [1500.0, 0.0, 0.0], 80.0, [50.0; 3], true, 50.0, true);
        assert_eq!(woke, VisState::VisibleDirect { just_woke: true });

        // Local player / mounted dino / carried / audible exemption ALWAYS wins, even far behind camera.
        let exempt = classify_visibility(&snap, true, [-5000.0, 0.0, 0.0], 80.0, [50.0; 3], false, 0.0, false);
        assert_eq!(exempt, VisState::Exempt);

        // Near-camera shoulder exemption (within 300 UU behind player) stays warm.
        let shoulder = classify_visibility(&snap, false, [-150.0, 0.0, 0.0], 80.0, [50.0; 3], false, 0.0, false);
        assert_eq!(shoulder, VisState::Exempt);

        // Uninitialized snapshot never skips anything.
        let empty = classify_visibility(&VisibilitySnapshot::EMPTY, false, [-5000.0, 0.0, 0.0], 80.0, [50.0; 3], false, 0.0, false);
        assert_eq!(empty, VisState::Exempt);
    }

    #[test]
    fn movement_decision_preserves_authority_and_wakes_with_exact_dt() {
        let base_idle_auth = MovementInputs {
            role: 3, // ROLE_Authority
            movement_mode: 1, // MOVE_Walking
            velocity_sq: 0.0,
            accel_sq: 0.0,
            pending_launch_sq: 0.0,
            has_requested_vel: false,
            floor_valid_walkable: true,
            force_next_floor_check: false,
            lost_dt: 0.0,
            dt: 0.016,
        };

        // Unseen stationary grounded authority actor skips (0 Hz) while accumulating dt.
        assert_eq!(
            decide_movement_tick(VisState::Unseen, base_idle_auth),
            MovementDecision::Skip { new_lost_dt: 0.016 }
        );

        // Unseen falling authority actor skips sub-frames until 100 ms, then runs with EXACT accumulated dt!
        let mut falling = base_idle_auth;
        falling.movement_mode = 3; // MOVE_Falling
        assert_eq!(
            decide_movement_tick(VisState::Unseen, falling),
            MovementDecision::Skip { new_lost_dt: 0.016 }
        );
        falling.lost_dt = 0.090;
        match decide_movement_tick(VisState::Unseen, falling) {
            MovementDecision::Run { effective_dt, force_next, single_substep } => {
                assert!((effective_dt - 0.106).abs() < 1e-5, "got {effective_dt}");
                assert!(!force_next);
                assert!(single_substep, "unseen authority active step must use single_substep to avoid PhysFalling substep loops");
            }
            other => panic!("expected Run, got {other:?}"),
        }

        // Multiplayer SimulatedProxy (role=1) skips while unseen and wakes with force_next=true on frame 0!
        let mut sim = base_idle_auth;
        sim.role = 1;
        sim.lost_dt = 0.08;
        match decide_movement_tick(VisState::Unseen, sim) {
            MovementDecision::Skip { new_lost_dt } => {
                assert!((new_lost_dt - 0.096).abs() < 1e-5, "got {new_lost_dt}");
            }
            other => panic!("expected Skip, got {other:?}"),
        }
        match decide_movement_tick(VisState::VisibleDirect { just_woke: true }, sim) {
            MovementDecision::Run { effective_dt, force_next, single_substep } => {
                assert!((effective_dt - 0.016).abs() < 1e-5, "got {effective_dt}");
                assert!(force_next);
                assert!(!single_substep);
            }
            other => panic!("expected Run, got {other:?}"),
        }

        // VisibleShadowOnly ALWAYS runs full movement so cast shadows never freeze!
        assert_eq!(
            decide_movement_tick(VisState::VisibleShadowOnly, base_idle_auth),
            MovementDecision::Run { effective_dt: 0.016, force_next: false, single_substep: false }
        );
    }

    #[test]
    fn unseen_static_texture_mip_clamp_never_degrades_visible_textures() {
        // Visible recently -> untouched.
        assert_eq!(clamp_unseen_static_texture_mips(100.0, 99.8, false, 6, 4, 11.0), None);
        // Force-loaded -> untouched.
        assert_eq!(clamp_unseen_static_texture_mips(100.0, 50.0, true, 6, 4, 11.0), None);
        // Never rendered yet (map load) -> untouched.
        assert_eq!(clamp_unseen_static_texture_mips(100.0, 0.0, false, 6, 4, 11.0), None);
        // Unseen > 1s trying to stream up from 6 -> 11 mips: clamped at resident 6 (no eviction, no wasted upgrade).
        assert_eq!(clamp_unseen_static_texture_mips(100.0, 95.0, false, 6, 4, 11.0), Some(6.0));
        // Unseen > 1s already asking <= resident -> untouched.
        assert_eq!(clamp_unseen_static_texture_mips(100.0, 95.0, false, 6, 4, 5.0), None);
    }

    #[test]
    fn directional_shadow_ray_preserves_sunset_and_rejects_noon_behind_camera() {
        let mut snap = make_forward_x_snapshot(50.0, false);
        // Oversized CSM Cascade 3 box that wraps far behind the camera (-10000..+10000).
        let mut csm = ShadowFrustum::EMPTY;
        csm.groups[0] = PlaneGroup::from_planes(&[
            [-1.0, 0.0, 0.0, 10000.0],
            [1.0, 0.0, 0.0, 10000.0],
            [0.0, -1.0, 0.0, 10000.0],
            [0.0, 1.0, 0.0, 10000.0],
        ]);
        csm.num_groups = 1;
        csm.is_directional = true;

        // 1. Noon sun straight overhead (L = (0, 0, -1)): dino 2500 UU behind camera casts shadow
        //    straight down behind the camera -> provably Unseen!
        csm.light_dir = [0.0, 0.0, -1.0];
        snap.shadow_frustums[0] = csm;
        snap.num_shadow_frustums = 1;
        assert_eq!(
            classify_visibility(&snap, false, [-2500.0, 0.0, 0.0], 120.0, [80.0; 3], true, 0.0, false),
            VisState::Unseen
        );

        // 2. Sunset sun behind player casting forward into view (L = (+0.95, 0, -0.31)):
        //    dino 1200 UU behind camera projects its shadow into the camera frustum -> VisibleShadowOnly!
        csm.light_dir = [0.95, 0.0, -0.31];
        snap.shadow_frustums[0] = csm;
        assert_eq!(
            classify_visibility(&snap, false, [-1200.0, 0.0, 300.0], 120.0, [80.0; 3], true, 0.0, false),
            VisState::VisibleShadowOnly
        );

        // 3. Sun in front of player casting backward away from camera (L = (-0.95, 0, -0.31)):
        //    dino 1200 UU behind camera casts shadow even further behind -> Unseen!
        csm.light_dir = [-0.95, 0.0, -0.31];
        snap.shadow_frustums[0] = csm;
        assert_eq!(
            classify_visibility(&snap, false, [-1200.0, 0.0, 300.0], 120.0, [80.0; 3], true, 0.0, false),
            VisState::Unseen
        );
    }

    #[test]
    fn sse2_and_scalar_frustum_tests_match_across_1000_trials() {
        let mut seed: u64 = 0x1234_5678_9abc_def0;
        let mut next_f = || -> f32 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (((seed >> 33) as u32) as f32 / (u32::MAX as f32)) * 2.0 - 1.0
        };
        let snap = make_forward_x_snapshot(50.0, true);
        for _ in 0..1000 {
            let origin = [next_f() * 6000.0, next_f() * 6000.0, next_f() * 6000.0];
            let extent = [next_f().abs() * 300.0 + 1.0, next_f().abs() * 300.0 + 1.0, next_f().abs() * 300.0 + 1.0];
            let radius = (extent[0] * extent[0] + extent[1] * extent[1] + extent[2] * extent[2]).sqrt();
            let sse = frustum_intersect_sphere_box(&snap.view_groups[..snap.num_view_groups], origin, radius, extent);
            let sca = frustum_intersect_sphere_box_scalar(&snap.view_groups[..snap.num_view_groups], origin, radius, extent);
            assert_eq!(sse, sca, "mismatch at origin={origin:?} radius={radius} extent={extent:?}");
        }
    }

    #[test]
    fn per_domain_opt_registry_toggles_gate_all_five_domains_and_graphics_publisher() {
        use crate::opt_registry::{self, ids};

        struct OptRestore(&'static str);
        impl Drop for OptRestore {
            fn drop(&mut self) {
                opt_registry::set_enabled_live(self.0, true);
            }
        }

        let _lock = opt_registry::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _r = [
            OptRestore(ids::VIS_ORACLE),
            OptRestore(ids::VIS_ORACLE_ANIMATIONS),
            OptRestore(ids::VIS_ORACLE_POSITION),
            OptRestore(ids::VIS_ORACLE_COMPUTATIONS),
            OptRestore(ids::VIS_ORACLE_GRAPHICS),
            OptRestore(ids::VIS_ORACLE_DATA),
        ];

        // Default: every domain is enabled.
        let all = VisOracleDomains::from_registry();
        assert_eq!(
            all,
            VisOracleDomains { animations: true, position: true, computations: true, graphics: true, data: true }
        );

        // Disabling each leaf toggles ONLY that domain.
        for &(id, check) in &[
            (ids::VIS_ORACLE_ANIMATIONS, (false, true, true, true, true)),
            (ids::VIS_ORACLE_POSITION, (true, false, true, true, true)),
            (ids::VIS_ORACLE_COMPUTATIONS, (true, true, false, true, true)),
            (ids::VIS_ORACLE_GRAPHICS, (true, true, true, false, true)),
            (ids::VIS_ORACLE_DATA, (true, true, true, true, false)),
        ] {
            assert!(opt_registry::set_enabled_live(id, false));
            let d = VisOracleDomains::from_registry();
            assert_eq!((d.animations, d.position, d.computations, d.graphics, d.data), check, "failed for {id}");
            assert!(opt_registry::set_enabled_live(id, true));
        }

        // Disabling vis_oracle.graphics prevents camera/shadow snapshot publishing and clears live snapshot.
        let snap = make_forward_x_snapshot(12.0, false);
        publish_camera_view(snap.view_origin, &snap.view_groups[..snap.num_view_groups], 12.0, false, false);
        assert!(read_snapshot().valid);
        assert!(opt_registry::set_enabled_live(ids::VIS_ORACLE_GRAPHICS, false));
        publish_camera_view(snap.view_origin, &snap.view_groups[..snap.num_view_groups], 13.0, false, false);
        assert!(!read_snapshot().valid, "disabled vis_oracle.graphics must clear/block snapshot publishing");
        assert!(opt_registry::set_enabled_live(ids::VIS_ORACLE_GRAPHICS, true));

        // Disabling parent vis_oracle closes over all 5 leaves.
        assert!(opt_registry::set_enabled_live(ids::VIS_ORACLE, false));
        let off = VisOracleDomains::from_registry();
        assert_eq!(
            off,
            VisOracleDomains { animations: false, position: false, computations: false, graphics: false, data: false }
        );
        SNAPSHOT.write_with(|s| *s = VisibilitySnapshot::EMPTY);
    }

    #[test]
    fn visible_sim_audit_and_wake_order_feed_layer2_invariants_without_false_positives() {
        use crate::invariants::{InvariantCode, UniversalConservationProbes, evaluate_invariants};

        // 1. Healthy 60-frame window with ticking visible sims -> 0 traps.
        let mut audit = VisibleSimAudit::new();
        let mut last_probe = None;
        for f in 0..65u64 {
            let snap = make_forward_x_snapshot(10.0 + f as f64 * (1.0 / 60.0), false);
            audit.record_visible_tick(0x1000);
            audit.record_visible_tick(0x2000);
            if let Some(p) = audit.on_frame(true, &snap) {
                last_probe = Some(p);
            }
        }
        let healthy_sim = last_probe.expect("60 active frames must emit a VisibleSimProbe");
        assert!(healthy_sim.world_motion_active);
        assert_eq!(healthy_sim.primary_visible_sims, 2);
        assert_eq!(healthy_sim.sims_with_zero_ticks, 0);
        let mut probes = UniversalConservationProbes::EMPTY;
        probes.visible_sim = healthy_sim;
        assert!(evaluate_invariants(&probes).is_empty(), "healthy visible sims must emit 0 traps");

        // 2. Frozen visible sim across 60 active frames -> trips VISIBLE_SIM_FROZEN.
        let mut frozen_probe = None;
        for f in 65..130u64 {
            let snap = make_forward_x_snapshot(10.0 + f as f64 * (1.0 / 60.0), false);
            audit.record_visible_tick(0x1000);
            audit.record_visible_skipped(0x3000);
            if let Some(p) = audit.on_frame(true, &snap) {
                frozen_probe = Some(p);
            }
        }
        let fp = frozen_probe.expect("frozen window must emit a VisibleSimProbe");
        assert_eq!(fp.sims_with_zero_ticks, 1);
        probes.visible_sim = fp;
        let codes: Vec<InvariantCode> = evaluate_invariants(&probes).into_iter().map(|f| f.code).collect();
        assert_eq!(codes, vec![InvariantCode::VisibleSimFrozen]);

        // 3. Clean 0-frame wake vs stale bone/transform wake misses.
        assert!(!is_bone_wake_miss(false, VisState::VisibleDirect { just_woke: false }, false));
        assert!(!is_bone_wake_miss(true, VisState::VisibleDirect { just_woke: true }, true));
        assert!(!is_bone_wake_miss(true, VisState::Unseen, false));
        assert!(is_bone_wake_miss(true, VisState::VisibleDirect { just_woke: true }, false));

        assert!(!is_transform_wake_miss(
            VisState::VisibleDirect { just_woke: true },
            MovementDecision::Run { effective_dt: 0.016, force_next: true, single_substep: false },
            0.08,
        ));
        assert!(is_transform_wake_miss(
            VisState::VisibleDirect { just_woke: true },
            MovementDecision::Skip { new_lost_dt: 0.096 },
            0.08,
        ));
        assert!(is_transform_wake_miss(
            VisState::VisibleDirect { just_woke: true },
            MovementDecision::Run { effective_dt: 0.016, force_next: false, single_substep: false },
            0.08,
        ));

        // 4. Live publish_wake_probe round-trip through invariants::LIVE (serialized).
        let _inv_lock = crate::invariants::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::invariants::on_activate();
        STATS.skel_wake.store(0, Ordering::Relaxed);
        STATS.move_wake.store(0, Ordering::Relaxed);
        STATS.particle_wake.store(0, Ordering::Relaxed);
        STATS.wake_bone_miss.store(0, Ordering::Relaxed);
        STATS.wake_transform_miss.store(0, Ordering::Relaxed);

        STATS.skel_wake.fetch_add(4, Ordering::Relaxed);
        publish_wake_probe();
        assert!(evaluate_invariants(&crate::invariants::snapshot()).is_empty());

        STATS.wake_bone_miss.fetch_add(1, Ordering::Relaxed);
        publish_wake_probe();
        let wake_codes: Vec<InvariantCode> = evaluate_invariants(&crate::invariants::snapshot())
            .into_iter()
            .map(|f| f.code)
            .collect();
        assert_eq!(wake_codes, vec![InvariantCode::VisOracleWakeMiss]);

        STATS.skel_wake.store(0, Ordering::Relaxed);
        STATS.wake_bone_miss.store(0, Ordering::Relaxed);
        crate::invariants::on_activate();
    }
}

// hooks.rs — 36 binary-verified UE 5.8.3 subsystem hook specs (RVAs, prologues, vtable slots) for ArkAscended.exe (0x8B49AECB).

use crate::{OptTier, ReloadScope, SubsystemId};

/// A binary-verified hook/detour specification for `ArkAscended.exe` (`0x8B49AECB`).
/// Verified offline against `ArkAscended.exe` on disk and fail-closed at runtime before patching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubsystemHookSpec {
    /// Exact-Parity Layer 4 unique optimization/hook ID.
    pub id: &'static str,
    /// Verified UE 5.8.3 C++ symbol name.
    pub symbol: &'static str,
    /// Owning subsystem tier in the strangler-fig replacement bridge.
    pub subsystem: SubsystemId,
    /// Exact-Parity optimization tier (`Tier0Exact` / `Tier1Bounded` / `Tier2OptIn`).
    pub tier: OptTier,
    /// Live toggle vs cold-boot reload scope.
    pub reload_scope: ReloadScope,
    /// RVA of the function entry relative to `ArkAscended.exe` ImageBase (`0x140000000`).
    pub rva: u32,
    /// Exact expected leading machine-code bytes at `rva`.
    pub expected_prologue: &'static [u8],
    /// Optional `.rdata` vtable base RVA when `symbol` is a virtual method.
    pub vtable_rva: Option<u32>,
    /// Optional byte offset of the slot within `vtable_rva`.
    pub vtable_slot_offset: Option<u32>,
    /// Optional exact `.rdata` RVA storing the 8-byte function pointer (`ImageBase + rva`).
    pub vtable_entry_rva: Option<u32>,
    /// Role of this hook inside the 1-file drop-in replacement DLL.
    pub role: &'static str,
}

// ---------------------------------------------------------------------------
// Subsystem 1A — 3D Renderer Entry (Skip Nanite/Lumen/VSM/RDG cleanly)
// ---------------------------------------------------------------------------

pub const RENDERER_BEGIN_VIEW_FAMILY: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.renderer.begin_rendering_view_family",
    symbol: "FRendererModule::BeginRenderingViewFamily",
    subsystem: SubsystemId::Renderer3D,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x0402_6F90,
    expected_prologue: &[
        0x48, 0x83, 0xEC, 0x38, 0x48, 0x8D, 0x44, 0x24, 0x50, 0x4C, 0x89, 0x44, 0x24, 0x50, 0x48,
        0x89,
    ],
    vtable_rva: Some(0x0B68_18D0),
    vtable_slot_offset: Some(0x40),
    vtable_entry_rva: Some(0x0B68_1910),
    role: "Primary GameThread 3D intercept: redirect FSceneViewFamily to ark-vk-renderer and invoke PerFrameCleanupIfSkipRenderer.",
};

pub const RENDERER_BEGIN_VIEW_FAMILIES: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.renderer.begin_rendering_view_families",
    symbol: "FRendererModule::BeginRenderingViewFamilies",
    subsystem: SubsystemId::Renderer3D,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x0402_6FD0,
    expected_prologue: &[
        0x48, 0x89, 0x5C, 0x24, 0x08, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41,
        0x57,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "Multi-viewfamily entry invoked by BeginRenderingViewFamily; captures split-screen/scene-capture views.",
};

pub const RENDERER_PER_FRAME_CLEANUP_IF_SKIP: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.renderer.per_frame_cleanup_if_skip",
    symbol: "FRendererModule::PerFrameCleanupIfSkipRenderer",
    subsystem: SubsystemId::Renderer3D,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x0402_8230,
    expected_prologue: &[
        0x48, 0x83, 0xEC, 0x78, 0x48, 0x8B, 0x05, 0xC5, 0x96, 0x9B, 0x09, 0x48, 0x33, 0xC4, 0x48,
        0x89,
    ],
    vtable_rva: Some(0x0B68_18D0),
    vtable_slot_offset: Some(0x180),
    vtable_entry_rva: Some(0x0B68_1A50),
    role: "UE5 native skip-renderer housekeeping helper called when 3D RDG submission is bypassed so queues/allocators stay clean.",
};

pub const DEFERRED_SCENE_RENDERER_RENDER: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.renderer.deferred_scene_renderer_render",
    symbol: "FDeferredShadingSceneRenderer::Render",
    subsystem: SubsystemId::Renderer3D,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x03A7_D680,
    expected_prologue: &[
        0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41,
        0x57,
    ],
    vtable_rva: Some(0x0B58_E600),
    vtable_slot_offset: Some(0x58),
    vtable_entry_rva: Some(0x0B58_E658),
    role: "RenderThread entry for UE5 Nanite/Lumen/VSM/VolumetricCloud deferred passes (18,885 B); secondary swap/shadow-compare gate.",
};

pub const DEFERRED_SCENE_RENDERER_END: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.renderer.deferred_scene_renderer_end",
    symbol: "FDeferredShadingSceneRenderer::RenderThreadEnd",
    subsystem: SubsystemId::Renderer3D,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x0400_DE40,
    expected_prologue: &[
        0x48, 0x89, 0x5C, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18, 0x57, 0x48, 0x83, 0xEC, 0x20,
        0x48,
    ],
    vtable_rva: Some(0x0B58_E600),
    vtable_slot_offset: Some(0x60),
    vtable_entry_rva: Some(0x0B58_E660),
    role: "RenderThread frame-end boundary flushing GPUMessageManager and cross-GPU fences.",
};

pub const RDG_BUILDER_EXECUTE: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.renderer.rdg_builder_execute",
    symbol: "FRDGBuilder::Execute",
    subsystem: SubsystemId::Renderer3D,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x038C_ECD0,
    expected_prologue: &[
        0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D,
        0xAC,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "RenderGraph execution boundary (9,417 B) for per-pass GPU timestamp profiling and hybrid RDG/Vulkan interop.",
};

// ---------------------------------------------------------------------------
// Subsystem 1B — Slate UI & Viewport Split (Preserve native ARK HUD/menus/mods)
// ---------------------------------------------------------------------------

pub const GAME_VIEWPORT_CLIENT_DRAW: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.slate.game_viewport_client_draw",
    symbol: "UGameViewportClient::Draw",
    subsystem: SubsystemId::SlateUi,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x02F2_B120,
    expected_prologue: &[
        0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41,
        0x57,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: Some(0x0B29_9B20),
    role: "Top-level viewport draw splitting 3D ViewFamily submission (IRendererModule+0x40/+0x180) from HUD/Canvas overlay.",
};

pub const SLATE_RHI_RENDERER_DRAW_WINDOWS: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.slate.rhi_renderer_draw_windows",
    symbol: "FSlateRHIRenderer::DrawWindows",
    subsystem: SubsystemId::SlateUi,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x039D_9EC0,
    expected_prologue: &[0xE9, 0x5B, 0x01, 0x00, 0x00],
    vtable_rva: Some(0x0B57_A140),
    vtable_slot_offset: Some(0x58),
    vtable_entry_rva: Some(0x0B57_A198),
    role: "FSlateRenderer::DrawWindows virtual slot (+0x58) preserving native ARK menus, inventory, tribe log, and mod UI.",
};

pub const SLATE_RHI_RENDERER_DRAW_WINDOWS_PRIVATE: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.slate.rhi_renderer_draw_windows_private",
    symbol: "FSlateRHIRenderer::DrawWindows_Private",
    subsystem: SubsystemId::SlateUi,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x039D_A020,
    expected_prologue: &[
        0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41,
        0x57,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "Slate RHI draw-buffer submission (685 B) used to composite native Slate backbuffer cleanly over ark-vk-renderer output.",
};

// ---------------------------------------------------------------------------
// Subsystem 2 — Live Scene Extraction Anchors
// ---------------------------------------------------------------------------

pub const ENGINE_GET_CURRENT_PLAY_WORLD: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.scene.engine_get_current_play_world",
    symbol: "UEngine::GetCurrentPlayWorld",
    subsystem: SubsystemId::SceneExtraction,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x0386_FA40,
    expected_prologue: &[
        0x48, 0x8B, 0x91, 0xC0, 0x12, 0x00, 0x00, 0x45, 0x33, 0xC0, 0x48, 0x63, 0x81, 0xC8, 0x12,
        0x00,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "Canonical WorldList (+0x12C0) traversal returning live Game UWorld* without relying on mutable GWorld globals.",
};

pub const SCENE_RENDERER_CREATE_SCENE_RENDERERS: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.scene.create_scene_renderers",
    symbol: "FSceneRenderer::CreateSceneRenderers",
    subsystem: SubsystemId::SceneExtraction,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x03A4_0460,
    expected_prologue: &[
        0x40, 0x55, 0x57, 0x41, 0x55, 0x48, 0x8D, 0x6C, 0x24, 0xC9, 0x48, 0x81, 0xEC, 0x00, 0x01,
        0x00,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "Scene renderer construction boundary for read-only view/camera extraction and stock-vs-bridge parity snapshots.",
};

// ---------------------------------------------------------------------------
// Subsystem 3 — Animation & RigVM
// ---------------------------------------------------------------------------

pub const SKELETAL_MESH_REFRESH_BONE_TRANSFORMS: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.anim.skeletal_mesh_refresh_bone_transforms",
    symbol: "USkeletalMeshComponent::RefreshBoneTransforms",
    subsystem: SubsystemId::AnimationRigVm,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x02D2_28B0,
    expected_prologue: &[
        0x48, 0x89, 0x54, 0x24, 0x10, 0x57, 0x41, 0x54, 0x48, 0x81, 0xEC, 0xA8, 0x00, 0x00, 0x00,
        0xF6,
    ],
    vtable_rva: Some(0x0B1F_95E8),
    vtable_slot_offset: Some(0xC60),
    vtable_entry_rva: Some(0x0B1F_A248),
    role: "Primary skeletal bone-transform refresh (slot +0xC60); drives SIMD Rust pose evaluator and [!CanSee] skip.",
};

pub const SKELETAL_MESH_TICK_COMPONENT: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.anim.skeletal_mesh_tick_component",
    symbol: "USkeletalMeshComponent::TickComponent",
    subsystem: SubsystemId::AnimationRigVm,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x02D1_FEA0,
    expected_prologue: &[
        0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x48, 0x83, 0xEC, 0x50, 0x0F, 0x29, 0x7C, 0x24, 0x30,
        0x49,
    ],
    vtable_rva: Some(0x0B1F_95E8),
    vtable_slot_offset: Some(0x448),
    vtable_entry_rva: Some(0x0B1F_9A30),
    role: "Skeletal component tick entry (UActorComponent::TickComponent slot +0x448) for visibility-aware URO scheduling.",
};

pub const SKINNED_MESH_TICK_COMPONENT: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.anim.skinned_mesh_tick_component",
    symbol: "USkinnedMeshComponent::TickComponent",
    subsystem: SubsystemId::AnimationRigVm,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x02D3_5FF0,
    expected_prologue: &[
        0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x74, 0x24, 0x10, 0x57, 0x48, 0x83, 0xEC, 0x50,
        0xF6,
    ],
    vtable_rva: Some(0x0B1F_4CF0),
    vtable_slot_offset: Some(0x448),
    vtable_entry_rva: Some(0x0B1F_5138),
    role: "Base skinned-mesh component tick covering non-skeletal skinned proxies and leader-pose followers.",
};

pub const ANIM_INSTANCE_UPDATE_ANIMATION: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.anim.anim_instance_update_animation",
    symbol: "UAnimInstance::UpdateAnimation",
    subsystem: SubsystemId::AnimationRigVm,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x02A7_0110,
    expected_prologue: &[
        0x48, 0x8B, 0xC4, 0x44, 0x88, 0x48, 0x20, 0x44, 0x88, 0x40, 0x18, 0x55, 0x56, 0x57, 0x41,
        0x56,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "AnimGraph/Blueprint/Montage update entry (checks a.ParallelAnimUpdate) for worker-pool batching and unseen-actor culling.",
};

pub const CONTROLRIG_EVALUATE_ANY_THREAD: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.anim.controlrig_evaluate_any_thread",
    symbol: "FAnimNode_ControlRig::Evaluate_AnyThread",
    subsystem: SubsystemId::AnimationRigVm,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x073D_6560,
    expected_prologue: &[
        0x48, 0x89, 0x54, 0x24, 0x10, 0x53, 0x57, 0x41, 0x57, 0x48, 0x81, 0xEC, 0xB0, 0x00, 0x00,
        0x00,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: Some(0x0C54_9638),
    role: "Client ControlRig AnimNode pose evaluation; delegates to Base::Evaluate_AnyThread and writes post-IK bone curves.",
};

pub const CONTROLRIG_BASE_EVALUATE_ANY_THREAD: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.anim.controlrig_base_evaluate_any_thread",
    symbol: "FAnimNode_ControlRigBase::Evaluate_AnyThread",
    subsystem: SubsystemId::AnimationRigVm,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x073D_9590,
    expected_prologue: &[
        0x40, 0x55, 0x56, 0x57, 0x41, 0x55, 0x48, 0x8D, 0xAC, 0x24, 0xC8, 0xFE, 0xFF, 0xFF, 0x48,
        0x81,
    ],
    vtable_rva: Some(0x0C54_87C8),
    vtable_slot_offset: Some(0xC8),
    vtable_entry_rva: Some(0x0C54_8890),
    role: "Base ControlRig RigVM execution entry (vtable +0xC8); calls CanExecute (+0xB8) before RigVM dispatch.",
};

pub const CONTROLRIG_BASE_CAN_EXECUTE: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.anim.controlrig_base_can_execute",
    symbol: "FAnimNode_ControlRigBase::CanExecute",
    subsystem: SubsystemId::AnimationRigVm,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x073D_8770,
    expected_prologue: &[
        0x40, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x8B, 0xD9, 0x48, 0x8B, 0x0D, 0x60, 0x3F, 0xA1,
        0x06,
    ],
    vtable_rva: Some(0x0C54_87C8),
    vtable_slot_offset: Some(0xB8),
    vtable_entry_rva: Some(0x0C54_8880),
    role: "Zero-cost per-instance RigVM execution gate (checks ControlRig.DisableExecutionInAnimNode and -nocontrolrig).",
};

// ---------------------------------------------------------------------------
// Subsystem 4 — Physics & Client Movement
// ---------------------------------------------------------------------------

pub const CHAR_MOVE_TICK_COMPONENT: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.physics.char_move_tick_component",
    symbol: "UCharacterMovementComponent::TickComponent",
    subsystem: SubsystemId::PhysicsMovement,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x0381_E9E0,
    expected_prologue: &[
        0x48, 0x8B, 0xC4, 0x48, 0x89, 0x58, 0x18, 0x48, 0x89, 0x70, 0x20, 0x55, 0x57, 0x41, 0x56,
        0x48,
    ],
    vtable_rva: Some(0x0B52_6D28),
    vtable_slot_offset: Some(0x448),
    vtable_entry_rva: Some(0x0B52_7170),
    role: "Client character movement tick (slot +0x448) dispatching autonomous prediction and simulated proxy interpolation.",
};

pub const CHAR_MOVE_PERFORM_MOVEMENT: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.physics.char_move_perform_movement",
    symbol: "UCharacterMovementComponent::PerformMovement",
    subsystem: SubsystemId::PhysicsMovement,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x0382_F830,
    expected_prologue: &[
        0x40, 0x55, 0x57, 0x41, 0x55, 0x48, 0x8D, 0xAC, 0x24, 0x80, 0xFB, 0xFF, 0xFF, 0x48, 0x81,
        0xEC,
    ],
    vtable_rva: Some(0x0B52_6D28),
    vtable_slot_offset: Some(0x9F0),
    vtable_entry_rva: Some(0x0B52_7718),
    role: "Core movement integration (slot +0x9F0; overridden by UShooterCharacterMovement at 0x067ABC00).",
};

pub const CHAOS_SCENE_START_FRAME: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.physics.chaos_scene_start_frame",
    symbol: "FChaosScene::StartFrame",
    subsystem: SubsystemId::PhysicsMovement,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x0247_8B80,
    expected_prologue: &[
        0x41, 0x56, 0x48, 0x83, 0xEC, 0x50, 0x48, 0x8B, 0x05, 0xE3, 0x90, 0x92, 0x0B, 0x4C, 0x8B,
        0xF1,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "Chaos physics step kick-off called by FStartPhysicsTickFunction::ExecuteTick (0x033DFB10) on UWorld::PhysicsScene (+0x568).",
};

pub const CHAOS_SCENE_END_FRAME: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.physics.chaos_scene_end_frame",
    symbol: "FChaosScene::EndFrame",
    subsystem: SubsystemId::PhysicsMovement,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x0247_9740,
    expected_prologue: &[
        0x41, 0x57, 0x48, 0x81, 0xEC, 0x90, 0x00, 0x00, 0x00, 0x48, 0x8B, 0x05, 0xB0, 0x81, 0x56,
        0x0B,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "Chaos physics sync & transform write-back called by FEndPhysicsTickFunction::ExecuteTick (0x033DFC70 -> 0x033DFAF0).",
};

pub const CHAOS_GEOM_SWEEP_MULTI: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.physics.chaos_geom_sweep_multi",
    symbol: "FGenericPhysicsInterface::GeomSweepMulti",
    subsystem: SubsystemId::PhysicsMovement,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x02C1_1110,
    expected_prologue: &[
        0x4C, 0x8B, 0xDC, 0x53, 0x55, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x81, 0xEC, 0xE0, 0x01,
        0x00,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "Chaos multi-hit sweep/raycast dispatch (81 callers, reads UWorld::PhysicsScene +0x568) for BVH/broadphase acceleration.",
};

pub const CHAOS_GEOM_SWEEP_SINGLE: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.physics.chaos_geom_sweep_single",
    symbol: "FGenericPhysicsInterface::GeomSweepSingle",
    subsystem: SubsystemId::PhysicsMovement,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x02C1_1C50,
    expected_prologue: &[
        0x4C, 0x8B, 0xDC, 0x55, 0x53, 0x49, 0x8D, 0xAB, 0x58, 0xFE, 0xFF, 0xFF, 0x48, 0x81, 0xEC,
        0x98,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "Chaos single-hit sweep/raycast dispatch (48 callers) for movement floor checks, camera collision, and hitscan.",
};

// ---------------------------------------------------------------------------
// Subsystem 5 — Networking & Replication
// ---------------------------------------------------------------------------

pub const NET_DRIVER_TICK_DISPATCH: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.net.driver_tick_dispatch",
    symbol: "UNetDriver::TickDispatch",
    subsystem: SubsystemId::NetworkReplication,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x031F_C920,
    expected_prologue: &[
        0x40, 0x53, 0x55, 0x56, 0x57, 0x48, 0x83, 0xEC, 0x58, 0x48, 0x8B, 0xF9, 0xC7, 0x81, 0x38,
        0x03,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: Some(0x0B37_CE60),
    role: "Base UNetDriver inbound packet dispatch before per-connection bunch demultiplexing.",
};

pub const IP_NET_DRIVER_TICK_DISPATCH: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.net.ip_driver_tick_dispatch",
    symbol: "UIpNetDriver::TickDispatch",
    subsystem: SubsystemId::NetworkReplication,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x0543_D050,
    expected_prologue: &[
        0x4C, 0x8B, 0xDC, 0x55, 0x49, 0x8D, 0xAB, 0x58, 0xF8, 0xFF, 0xFF, 0x48, 0x81, 0xEC, 0xA0,
        0x08,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: Some(0x0BBC_1B00),
    role: "UDP socket RecvFrom pump & packet handler entry for batched/zero-copy client packet ingest.",
};

pub const NET_DRIVER_TICK_FLUSH: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.net.driver_tick_flush",
    symbol: "UNetDriver::TickFlush",
    subsystem: SubsystemId::NetworkReplication,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x031F_4B70,
    expected_prologue: &[
        0x48, 0x8B, 0xC4, 0x55, 0x53, 0x41, 0x54, 0x41, 0x55, 0x48, 0x8D, 0xA8, 0x08, 0xFF, 0xFF,
        0xFF,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: Some(0x0B37_CE70),
    role: "Outbound packet flush (1,504 B) where client moves/RPCs and server connection keepalives are transmitted.",
};

pub const ACTOR_CHANNEL_RECEIVED_BUNCH: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.net.actor_channel_received_bunch",
    symbol: "UActorChannel::ReceivedBunch",
    subsystem: SubsystemId::NetworkReplication,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x02DD_DBE0,
    expected_prologue: &[
        0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8B, 0xEC, 0x48,
        0x81,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "Actor channel inbound bunch gate dispatching into UActorChannel::ProcessBunch.",
};

pub const ACTOR_CHANNEL_PROCESS_BUNCH: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.net.actor_channel_process_bunch",
    symbol: "UActorChannel::ProcessBunch",
    subsystem: SubsystemId::NetworkReplication,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x02DD_E8F0,
    expected_prologue: &[
        0x4C, 0x8B, 0xDC, 0x55, 0x56, 0x41, 0x56, 0x49, 0x8D, 0xAB, 0x28, 0xFC, 0xFF, 0xFF, 0x48,
        0x81,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "Core actor replication deserialization (6,627 B total across chained body 0x02DDE92E) for actor spawns and subobject updates.",
};

pub const REP_LAYOUT_RECEIVE_PROPERTIES_BC: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.net.rep_layout_receive_properties_bc",
    symbol: "FRepLayout::ReceiveProperties_BackwardsCompatible",
    subsystem: SubsystemId::NetworkReplication,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x034D_3580,
    expected_prologue: &[
        0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41,
        0x57,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "FRepLayout inbound property reader (3,984 B) driving fast Rust struct delta ingestion.",
};

pub const REP_LAYOUT_UPDATE_CHANGELIST_MGR: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.net.rep_layout_update_changelist_mgr",
    symbol: "FRepLayout::UpdateChangelistMgr",
    subsystem: SubsystemId::NetworkReplication,
    tier: OptTier::Tier0Exact,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x034D_ADF0,
    expected_prologue: &[
        0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41,
        0x57,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "FRepLayout shadow-buffer comparison & changelist update (6,438 B) for low-overhead delta tracking.",
};

// ---------------------------------------------------------------------------
// Subsystem 6 — Niagara, Foliage/Resource Streaming & Audio
// ---------------------------------------------------------------------------

pub const NIAGARA_WORLD_MANAGER_EXECUTE_TICK: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.nfa.niagara_world_manager_execute_tick",
    symbol: "FNiagaraWorldManagerTickFunction::ExecuteTick",
    subsystem: SubsystemId::NiagaraFoliageAudio,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x053D_0A80,
    expected_prologue: &[
        0x40, 0x55, 0x53, 0x41, 0x54, 0x41, 0x55, 0x41, 0x57, 0x48, 0x8D, 0xAC, 0x24, 0x70, 0xF1,
        0xFF,
    ],
    vtable_rva: Some(0x0BBB_5850),
    vtable_slot_offset: Some(0x08),
    vtable_entry_rva: Some(0x0BBB_5858),
    role: "Niagara world tick-group dispatcher (1,553 B) governing all per-tick-group Niagara system simulations.",
};

pub const NIAGARA_WORLD_MANAGER_TICK: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.nfa.niagara_world_manager_tick",
    symbol: "FNiagaraWorldManager::Tick",
    subsystem: SubsystemId::NiagaraFoliageAudio,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x053D_6A90,
    expected_prologue: &[
        0x40, 0x53, 0x55, 0x56, 0x57, 0x48, 0x83, 0xEC, 0x68, 0x48, 0x8D, 0x99, 0x00, 0x20, 0x00,
        0x00,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "Niagara world simulation loop called by ExecuteTick; feeds visibility-gated particle culling and GPU sim replacement.",
};

pub const STREAMING_MANAGER_COLLECTION_UPDATE: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.nfa.streaming_manager_collection_update",
    symbol: "FStreamingManagerCollection::UpdateResourceStreaming",
    subsystem: SubsystemId::NiagaraFoliageAudio,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x0376_2620,
    expected_prologue: &[
        0x40, 0x53, 0x48, 0x83, 0xEC, 0x60, 0x48, 0x8B, 0x05, 0xD3, 0xF2, 0x27, 0x0A, 0x48, 0x33,
        0xC4,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: Some(0x0B4D_A768),
    role: "Top-level IStreamingManager collection tick driving texture, foliage/mesh, and animation stream budgets.",
};

pub const RENDER_ASSET_STREAMING_UPDATE: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.nfa.render_asset_streaming_update",
    symbol: "FRenderAssetStreamingManager::UpdateResourceStreaming",
    subsystem: SubsystemId::NiagaraFoliageAudio,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x0368_6840,
    expected_prologue: &[
        0x48, 0x8B, 0xC4, 0x53, 0x48, 0x83, 0xEC, 0x70, 0x48, 0x89, 0x68, 0x08, 0x48, 0x8D, 0x99,
        0xE8,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: Some(0x0B4B_1BC0),
    role: "Render-asset (texture/static-mesh/foliage) streaming manager update for hysteresis mip residency & zero-thrash VRAM control.",
};

pub const AUDIO_DEVICE_UPDATE: SubsystemHookSpec = SubsystemHookSpec {
    id: "bridge.nfa.audio_device_update",
    symbol: "FAudioDevice::Update",
    subsystem: SubsystemId::NiagaraFoliageAudio,
    tier: OptTier::Tier1Bounded,
    reload_scope: ReloadScope::HotToggle,
    rva: 0x02B6_9AE0,
    expected_prologue: &[
        0x40, 0x55, 0x56, 0x41, 0x55, 0x48, 0x8D, 0xAC, 0x24, 0x50, 0xF8, 0xFF, 0xFF, 0x48, 0x81,
        0xEC,
    ],
    vtable_rva: None,
    vtable_slot_offset: None,
    vtable_entry_rva: None,
    role: "Main audio device & mixer update (GameThread/AudioThread dispatch) for low-latency Rust/WASAPI spatializer swap.",
};

/// Complete table of all 36 binary-verified `ArkAscended.exe` (`0x8B49AECB`) subsystem hooks.
pub const ALL_HOOKS: &[SubsystemHookSpec] = &[
    // Subsystem 1A: 3D Renderer Entry (6)
    RENDERER_BEGIN_VIEW_FAMILY,
    RENDERER_BEGIN_VIEW_FAMILIES,
    RENDERER_PER_FRAME_CLEANUP_IF_SKIP,
    DEFERRED_SCENE_RENDERER_RENDER,
    DEFERRED_SCENE_RENDERER_END,
    RDG_BUILDER_EXECUTE,
    // Subsystem 1B: Slate UI Split (3)
    GAME_VIEWPORT_CLIENT_DRAW,
    SLATE_RHI_RENDERER_DRAW_WINDOWS,
    SLATE_RHI_RENDERER_DRAW_WINDOWS_PRIVATE,
    // Subsystem 2: Live Scene Extraction (2)
    ENGINE_GET_CURRENT_PLAY_WORLD,
    SCENE_RENDERER_CREATE_SCENE_RENDERERS,
    // Subsystem 3: Animation & RigVM (7)
    SKELETAL_MESH_REFRESH_BONE_TRANSFORMS,
    SKELETAL_MESH_TICK_COMPONENT,
    SKINNED_MESH_TICK_COMPONENT,
    ANIM_INSTANCE_UPDATE_ANIMATION,
    CONTROLRIG_EVALUATE_ANY_THREAD,
    CONTROLRIG_BASE_EVALUATE_ANY_THREAD,
    CONTROLRIG_BASE_CAN_EXECUTE,
    // Subsystem 4: Physics & Client Movement (6)
    CHAR_MOVE_TICK_COMPONENT,
    CHAR_MOVE_PERFORM_MOVEMENT,
    CHAOS_SCENE_START_FRAME,
    CHAOS_SCENE_END_FRAME,
    CHAOS_GEOM_SWEEP_MULTI,
    CHAOS_GEOM_SWEEP_SINGLE,
    // Subsystem 5: Networking & Replication (7)
    NET_DRIVER_TICK_DISPATCH,
    IP_NET_DRIVER_TICK_DISPATCH,
    NET_DRIVER_TICK_FLUSH,
    ACTOR_CHANNEL_RECEIVED_BUNCH,
    ACTOR_CHANNEL_PROCESS_BUNCH,
    REP_LAYOUT_RECEIVE_PROPERTIES_BC,
    REP_LAYOUT_UPDATE_CHANGELIST_MGR,
    // Subsystem 6: Niagara, Foliage & Audio (5)
    NIAGARA_WORLD_MANAGER_EXECUTE_TICK,
    NIAGARA_WORLD_MANAGER_TICK,
    STREAMING_MANAGER_COLLECTION_UPDATE,
    RENDER_ASSET_STREAMING_UPDATE,
    AUDIO_DEVICE_UPDATE,
];

/// Returns all verified hooks belonging to a given `SubsystemId`.
pub fn hooks_for_subsystem(subsystem: SubsystemId) -> impl Iterator<Item = &'static SubsystemHookSpec> {
    ALL_HOOKS.iter().filter(move |h| h.subsystem == subsystem)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn hook_ids_and_rvas_are_unique_and_non_empty() {
        let mut ids = HashSet::new();
        let mut rvas = HashSet::new();
        let mut vt_entries = HashSet::new();

        for h in ALL_HOOKS {
            assert!(ids.insert(h.id), "duplicate hook id: {}", h.id);
            assert!(rvas.insert(h.rva), "duplicate hook RVA: 0x{:08X}", h.rva);
            assert!(
                h.expected_prologue.len() >= 5,
                "hook {} prologue too short ({} B)",
                h.symbol,
                h.expected_prologue.len()
            );
            if let (Some(base), Some(off), Some(entry)) =
                (h.vtable_rva, h.vtable_slot_offset, h.vtable_entry_rva)
            {
                assert_eq!(
                    base + off,
                    entry,
                    "vtable math mismatch for {}",
                    h.symbol
                );
            }
            if let Some(entry) = h.vtable_entry_rva {
                assert!(
                    vt_entries.insert(entry),
                    "duplicate vtable entry RVA: 0x{:08X}",
                    entry
                );
            }
        }
        assert_eq!(ALL_HOOKS.len(), 36);
        assert_eq!(vt_entries.len(), 20);
    }
}

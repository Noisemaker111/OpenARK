// lib.rs — Binary-verified UE 5.8.3 (ArkAscended.exe 0x8B49AECB) bridge covering all 6 engine subsystems, Exact-Parity Layer 4 HotToggle registry, PE64 fail-closed verifier, and zero-allocation POD scene extractors.

pub mod extract;
pub mod hooks;
pub mod host_abi;
pub mod layout;
pub mod live_scene;
pub mod live_mesh;
pub mod pe_verify;

use std::sync::atomic::{AtomicBool, Ordering};

/// PE64 build identity for `ArkAscended.exe` (ARK 98.15, Steam BuildID 26821536, UE 5.8.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildFingerprint {
    pub binary_name: &'static str,
    pub engine_version: &'static str,
    pub ark_version: &'static str,
    pub steam_build_id: u32,
    pub timestamp: u32,
    pub size_of_image: u32,
    pub entry_rva: u32,
    pub image_base: u64,
}

/// Verified build fingerprint of the shipped `ArkAscended.exe` client binary.
pub const ARK_CLIENT_98_15: BuildFingerprint = BuildFingerprint {
    binary_name: "ArkAscended.exe",
    engine_version: "5.8.3",
    ark_version: "98.15",
    steam_build_id: 26_821_536,
    timestamp: 0x8B49_AECB,
    size_of_image: 0x0EE8_1000,
    entry_rva: 0x0A6E_388C,
    image_base: 0x0000_0001_4000_0000,
};

/// Default Steam install path to `ArkAscended.exe` (read-only offline verification).
pub const DEFAULT_STEAM_CLIENT_EXE: &str =
    r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe";

/// Explicit 3-tier optimization classification matching `docs/EXACT_PARITY_ARCHITECTURE.md` Layer 4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptTier {
    /// Mathematically equivalence-preserving replacement or transport. Default-on candidate.
    Tier0Exact,
    /// Measurable bounded-envelope replacement gated by differential oracle tolerances.
    Tier1Bounded,
    /// Explicit visible or behavioral feature change requiring user opt-in.
    Tier2OptIn,
}

impl OptTier {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tier0Exact => "Tier0",
            Self::Tier1Bounded => "Tier1",
            Self::Tier2OptIn => "Tier2OptIn",
        }
    }
}

/// Reload scope matching Exact-Parity Layer 4 (`HotToggle` enables same-binary A/B & `O(log N)` bisection).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReloadScope {
    HotToggle,
    BootOnly,
}

impl ReloadScope {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HotToggle => "HotToggle",
            Self::BootOnly => "BootOnly",
        }
    }
}

/// The 6 UE 5.8.3 engine subsystem domains (with 3D Renderer vs Slate UI split explicitly) mapped to Exact-Parity Layer 4 `HotToggle` tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SubsystemId {
    /// Subsystem 1A: 3D scene rendering (`BeginRenderingViewFamily`, `FDeferredShadingSceneRenderer::Render`, `FRDGBuilder::Execute`).
    Renderer3D = 0,
    /// Subsystem 1B: Native Slate HUD/menus/mod UI composition (`FSlateRHIRenderer::DrawWindows`, `UGameViewportClient::Draw`).
    SlateUi = 1,
    /// Subsystem 2: Live read-only scene extraction (`UWorld`, meshes, skeletons, ISM, lights, landscape).
    SceneExtraction = 2,
    /// Subsystem 3: Skeletal animation, `UAnimInstance`, and `ControlRig` / RigVM evaluation.
    AnimationRigVm = 3,
    /// Subsystem 4: Client character movement & Chaos physics step / scene-query dispatch.
    PhysicsMovement = 4,
    /// Subsystem 5: Networking (`UNetDriver` / `UIpNetDriver`), `UActorChannel`, and `FRepLayout`.
    NetworkReplication = 5,
    /// Subsystem 6: Niagara particle world tick, resource/foliage streaming, and `FAudioDevice` mixer.
    NiagaraFoliageAudio = 6,
}

impl SubsystemId {
    pub const COUNT: usize = 7;

    pub const ALL: [Self; Self::COUNT] = [
        Self::Renderer3D,
        Self::SlateUi,
        Self::SceneExtraction,
        Self::AnimationRigVm,
        Self::PhysicsMovement,
        Self::NetworkReplication,
        Self::NiagaraFoliageAudio,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline]
    pub const fn bit(self) -> u32 {
        1u32 << (self as u32)
    }

    #[inline]
    pub const fn opt_id(self) -> &'static str {
        match self {
            Self::Renderer3D => "bridge.subsystem.renderer_3d",
            Self::SlateUi => "bridge.subsystem.slate_ui",
            Self::SceneExtraction => "bridge.subsystem.scene_extraction",
            Self::AnimationRigVm => "bridge.subsystem.animation_rigvm",
            Self::PhysicsMovement => "bridge.subsystem.physics_movement",
            Self::NetworkReplication => "bridge.subsystem.network_replication",
            Self::NiagaraFoliageAudio => "bridge.subsystem.niagara_foliage_audio",
        }
    }

    #[inline]
    pub const fn default_tier(self) -> OptTier {
        match self {
            Self::SlateUi | Self::SceneExtraction | Self::NetworkReplication => OptTier::Tier0Exact,
            Self::Renderer3D
            | Self::AnimationRigVm
            | Self::PhysicsMovement
            | Self::NiagaraFoliageAudio => OptTier::Tier1Bounded,
        }
    }

    #[inline]
    pub const fn reload_scope(self) -> ReloadScope {
        ReloadScope::HotToggle
    }

    #[inline]
    pub const fn swap_phase(self) -> u8 {
        match self {
            Self::SceneExtraction => 1,
            Self::SlateUi => 2,
            Self::Renderer3D => 3,
            Self::NiagaraFoliageAudio => 4,
            Self::AnimationRigVm => 5,
            Self::PhysicsMovement => 6,
            Self::NetworkReplication => 7,
        }
    }
}

/// Lock-free Exact-Parity Layer 4 `HotToggle` switchboard for live A/B and `O(log N)` bisection across all subsystems.
pub struct HotToggleRegistry {
    enabled: [AtomicBool; SubsystemId::COUNT],
}

impl HotToggleRegistry {
    /// Creates a registry with all subsystem replacements disabled (stock UE 5.8.3 oracle mode).
    pub const fn all_stock() -> Self {
        Self {
            enabled: [
                AtomicBool::new(false),
                AtomicBool::new(false),
                AtomicBool::new(false),
                AtomicBool::new(false),
                AtomicBool::new(false),
                AtomicBool::new(false),
                AtomicBool::new(false),
            ],
        }
    }

    #[inline]
    pub fn is_enabled(&self, id: SubsystemId) -> bool {
        self.enabled[id.index()].load(Ordering::Acquire)
    }

    #[inline]
    pub fn set_enabled(&self, id: SubsystemId, on: bool) {
        self.enabled[id.index()].store(on, Ordering::Release);
    }

    /// Applies a bitmask (`bit i = SubsystemId::ALL[i]`) for deterministic Layer-4 bisection.
    pub fn apply_bisect_mask(&self, mask: u32) {
        for id in SubsystemId::ALL {
            self.set_enabled(id, (mask & id.bit()) != 0);
        }
    }

    /// Snapshots the active bitmask for telemetry JSONL logging.
    pub fn active_mask(&self) -> u32 {
        let mut mask = 0u32;
        for id in SubsystemId::ALL {
            if self.is_enabled(id) {
                mask |= id.bit();
            }
        }
        mask
    }
}

impl Default for HotToggleRegistry {
    fn default() -> Self {
        Self::all_stock()
    }
}

/// Verified `.data` / `.bss` global RVAs in `ArkAscended.exe` (`0x8B49AECB`).
pub mod globals {
    /// `UEngine* GEngine` (verified at `0x0433A152` and `0x063F26E1`).
    pub const GENGINE_RVA: u32 = 0x0DEF_5260;
    /// `GUObjectArray.ObjObjects.Objects` (`FUObjectItem**`, verified at `0x0381B302` and `0x053D1132`).
    pub const GUOBJECT_ARRAY_OBJECTS_RVA: u32 = 0x0DA3_F740;
    /// `GUObjectArray.ObjObjects.NumElements` (`i32`, verified at `0x0381B2ED` and `0x053D1119`).
    pub const GUOBJECT_ARRAY_NUM_ELEMENTS_RVA: u32 = 0x0DA3_F748;
    /// Cached `IRendererModule*` singleton returned by `GetRendererModule()` (`0x02E6FE84`).
    pub const RENDERER_MODULE_PTR_RVA: u32 = 0x0DED_B038;
    /// `ControlRig.DisableExecutionInAnimNode` `IConsoleVariable*` read by `FAnimNode_ControlRigBase::CanExecute` (`0x073D8779`).
    pub const CONTROLRIG_DISABLE_CVAR_PTR_RVA: u32 = 0x0DDE_C6E0;
    /// `p.AsyncCharacterMovement` `i32` CVar storage read by `UCharacterMovementComponent::TickComponent` (`0x0381EA12`).
    pub const ASYNC_CHAR_MOVE_CVAR_RVA: u32 = 0x0DEF_4FB0;
    /// `a.ParallelAnimUpdate` `TAutoConsoleVariable<int32>` storage (`0x010EA2D6` + `0x08`).
    pub const PARALLEL_ANIM_UPDATE_CVAR_RVA: u32 = 0x0DDA_6028;
    /// `net.ReportGameTickFlushTime` `bool` flag checked at top of `UNetDriver::TickFlush` (`0x031F4BC3`).
    pub const NET_REPORT_TICK_FLUSH_CVAR_RVA: u32 = 0x0DEE_5F29;
    /// `FNamePool` (`GNamePool`) global singleton (`0x01728E19`).
    pub const GNAME_POOL_RVA: u32 = 0x0DE0_01C0;
    /// `GPixelFormats` table (`FPixelFormatInfo[PF_MAX]`, stride `0x30`, `0x036BEF04`).
    pub const GPIXEL_FORMATS_RVA: u32 = 0x0D9E_3980;
    /// `UMaterial::StaticClass` cached pointer (`0x031571AF`).
    pub const CLASS_MATERIAL_RVA: u32 = 0x0DEE_2820;
    /// `UMaterialInstance::StaticClass` cached pointer (`0x0317812F`).
    pub const CLASS_MATERIAL_INSTANCE_RVA: u32 = 0x0DEE_3358;
}

pub use extract::{
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, MemoryReader, RawProcessMemory,
    SceneExtractor, SkeletalMeshPod, SliceMemory, StaticMeshInstancePod, TransformPod,
    WorldSnapshotHeader,
};
pub use hooks::{ALL_HOOKS, SubsystemHookSpec};
pub use layout::{CLIENT_98_15_LAYOUT, SceneExtractorLayout};
pub use pe_verify::{PeVerificationReport, PeVerifyError, verify_pe64_bytes, verify_pe64_file};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_toggle_registry_bisect_roundtrip() {
        let reg = HotToggleRegistry::all_stock();
        assert_eq!(reg.active_mask(), 0);
        for id in SubsystemId::ALL {
            assert!(!reg.is_enabled(id));
        }

        let mask = SubsystemId::Renderer3D.bit()
            | SubsystemId::SceneExtraction.bit()
            | SubsystemId::AnimationRigVm.bit();
        reg.apply_bisect_mask(mask);
        assert_eq!(reg.active_mask(), mask);
        assert!(reg.is_enabled(SubsystemId::Renderer3D));
        assert!(!reg.is_enabled(SubsystemId::SlateUi));
        assert!(reg.is_enabled(SubsystemId::SceneExtraction));
        assert!(reg.is_enabled(SubsystemId::AnimationRigVm));
        assert!(!reg.is_enabled(SubsystemId::PhysicsMovement));
    }

    #[test]
    fn every_subsystem_has_at_least_two_hooks() {
        for id in SubsystemId::ALL {
            let count = ALL_HOOKS.iter().filter(|h| h.subsystem == id).count();
            assert!(
                count >= 2,
                "Subsystem {:?} has only {} verified hooks (expected >= 2)",
                id,
                count
            );
        }
    }
}

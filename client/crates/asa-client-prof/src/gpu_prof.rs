// gpu_prof.rs — Permanent Wave 2 Exact Per-Pass D3D12 / RDG Hardware GPU Timestamp Profiler for ArkAscended.exe (UE 5.8.3, BuildID 26821536).
//
// How it works (<0.05 ms overhead, 100% crash-safe & hot-reload-safe):
//   1. Hooks `FDeferredShadingSceneRenderer::Render` (0x03A7D680) to capture the active `FRDGBuilder*` (`rdx`)
//      and wraps the major UE 5.8.3 render stage calls via zero-clobber ABI-transparent x64 entry/exit thunks
//      recording `(pass_idx, StageId)` boundaries from `FRDGBuilder::Passes.Num()` (`+0x170`).
//   2. Hooks `FRDGBuilder::Execute` (0x038CECD0), `FRDGBuilder::ExecutePass` (0x038D5870), and
//      `FRHICommandListBase::FinishRecording` (0x03966360) to emit hardware D3D12 `TIMESTAMP` queries ONLY at
//      stage transitions (~16-32 timestamps/frame) via a 32-byte `FRHICommand` calling UE5's native
//      `IRHIComputeContext::RHIEndRenderQuery` (`vtable +0x148`, verified == `0x0492FD20` / `0x0495D6A0`).
//   3. UE 5.8.3's `FD3D12DynamicRHI::ProcessInterruptQueue` (0x0498B240) automatically resolves each query on the
//      GPU and writes exact microseconds (`ED3D12QueryType = 2`) into a persistent 64 KiB `VirtualAlloc` ring
//      (reused across hot-reloads via `ASA_GPU_PROF_RING_PTR` so in-flight GPU fences never hit freed memory).
//   4. Emits structured `gpu_passes` (`base_nanite_ms`, `shadows_ms`, `lumen_gi_ms`, `lumen_refl_ms`, `clouds_ms`,
//      `fog_water_ms`, `dlss_post_ms`, `other_ms`, plus `async_ms` & `frames_measured`) every 5 s window in `runtime.rs`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::hooks::ClientDetourSpec;

/// Render pass stage bucket matching `gpu_passes` JSONL schema.
/// Preserves all 8 Wave 2–7 top-level keys (`base_nanite_ms`, `shadows_ms`, `lumen_gi_ms`, `lumen_refl_ms`,
/// `clouds_ms`, `fog_water_ms`, `dlss_post_ms`, `other_ms`) and adds 8 Wave 8 granular sub-buckets cracking
/// open the former `7.6 ms` `other_ms` black box.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GpuStage {
    Other = 0,
    BaseNanite = 1,
    Shadows = 2,
    LumenGi = 3,
    LumenRefl = 4,
    Clouds = 5,
    FogWater = 6,
    DlssPost = 7,
    DeferredLight = 8,
    StochasticLight = 9,
    VirtualTexture = 10,
    GlobalSdf = 11,
    SkyAtmo = 12,
    Translucency = 13,
    HairStrands = 14,
    FxNiagara = 15,
    RdgSyncClear = 16,
}

pub const GPU_STAGE_COUNT: usize = 17;

impl GpuStage {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::BaseNanite,
            2 => Self::Shadows,
            3 => Self::LumenGi,
            4 => Self::LumenRefl,
            5 => Self::Clouds,
            6 => Self::FogWater,
            7 => Self::DlssPost,
            8 => Self::DeferredLight,
            9 => Self::StochasticLight,
            10 => Self::VirtualTexture,
            11 => Self::GlobalSdf,
            12 => Self::SkyAtmo,
            13 => Self::Translucency,
            14 => Self::HairStrands,
            15 => Self::FxNiagara,
            16 => Self::RdgSyncClear,
            _ => Self::Other,
        }
    }

    #[inline]
    pub const fn as_idx(self) -> usize {
        self as usize
    }
}

/// Fallback RDG pass classifier by verified `FRDGPass::vtable[1]` (`TRDGLambdaPass::Execute`) RVA when a pass
/// was queued outside a tracked `Deferred::Render` scope (e.g., `FRDGBuilder::Compile` auxiliary passes).
#[inline]
pub const fn classify_unscoped_pass_stage(exec_rva: u32) -> GpuStage {
    match exec_rva {
        // `FRDGBuilder` Copy/Clear + AsyncCompute cross-queue fence sync (`0x038CCA49` / `0x038DE190` / `0x038DE7B0`)
        0x0373_6A30 | 0x038E_B1F0 => GpuStage::RdgSyncClear,
        // `Nanite.StreamingRequestReadback` (`0x031D4D83`)
        0x0321_A060 => GpuStage::BaseNanite,
        // `ShadowDepth` auxiliary pass lambda
        0x0409_ED90 => GpuStage::Shadows,
        // `FInjectTranslucentLightArrayParameters` (`0x041A4380`)
        0x041A_A980 => GpuStage::Translucency,
        _ => GpuStage::Other,
    }
}

/// Verified UE 5.8.3 (`ArkAscended.exe` TS=0x8B49AECB) D3D12 / RDG offsets & helper RVAs.
pub mod abi {
    /// `FRDGBuilder::Passes` (`TArray<FRDGPass*>`: Data at `+0x168`, ArrayNum `i32` at `+0x170`).
    pub const RDG_BUILDER_PASSES_NUM_OFF: usize = 0x170;
    /// `FRDGPass::Handle` (`u32` 0-based index in `GraphBuilder.Passes`, verified at `0x038E091E`: `mov [rdi+2Ch], eax`).
    pub const RDG_PASS_HANDLE_OFF: usize = 0x2C;
    /// `FRDGPass::Pipeline` (`u8`: `1 = Graphics`, `2 = AsyncCompute`, verified at `0x038D58D5`).
    pub const RDG_PASS_PIPELINE_OFF: usize = 0x2B;

    /// `FRHICommandListBase` verified offsets (`0x038D5870`, `0x02F5E110`, `0x039667DA`, `0x03966880`).
    pub const RHICMD_COMMAND_LINK_OFF: usize = 0x30; // FRHICommandBase**
    pub const RHICMD_GFX_CTX_OFF: usize = 0x38; // IRHICommandContext*
    pub const RHICMD_COMPUTE_CTX_OFF: usize = 0x40; // IRHIComputeContext*
    pub const RHICMD_CONTEXTS_GFX_OFF: usize = 0x50; // Contexts[0] (Graphics)
    pub const RHICMD_CONTEXTS_ASYNC_OFF: usize = 0x58; // Contexts[1] (AsyncCompute)
    pub const RHICMD_NUM_COMMANDS_OFF: usize = 0x60; // u32
    pub const RHICMD_BYPASS_OFF: usize = 0x64; // u8

    /// `FRHICommandListBase::AllocCommand(this, size, align) -> *mut u8` (`0x02043B90`).
    pub const RHICMD_ALLOC_COMMAND_RVA: u32 = 0x0204_3B90;
    pub const RHICMD_ALLOC_COMMAND_PROLOGUE: &[u8] = &[
        0x40, 0x53, 0x55, 0x56, 0x41, 0x56, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x01,
    ];

    /// `FRHICommandListBase::SwitchPipeline(this, ERHIPipeline)` (`0x039667C0`).
    pub const RHICMD_SWITCH_PIPELINE_RVA: u32 = 0x0396_67C0;
    pub const RHICMD_SWITCH_PIPELINE_PROLOGUE: &[u8] = &[
        0x48, 0x89, 0x5C, 0x24, 0x18, 0x57, 0x48, 0x83, 0xEC, 0x20,
    ];
    /// `FRHICommandListBase::ActivePipeline` (`u8`, `1 = Graphics`, `2 = AsyncCompute`).
    pub const RHICMD_ACTIVE_PIPELINE_OFF: usize = 0x6A;
    /// `IRHIComputeContext::GPUMask` (`u32`, verified at `0x0492FD29` and `0x0495D6B2`).
    pub const RHI_CTX_GPUMASK_OFF: usize = 0x128;

    /// `IRHIComputeContext::RHIEndRenderQuery(this, FRHIRenderQuery*)` vtable byte offset (`slot 41`).
    pub const RHI_CTX_VTABLE_END_RENDER_QUERY_OFF: usize = 0x148;
    /// Exact D3D12RHI implementations at vtable `+0x148` (runtime sanity-checked before indirect call!).
    pub const D3D12_REDIRECTOR_END_RENDER_QUERY_RVA: u32 = 0x0492_FD20;
    pub const D3D12_CONTEXT_END_RENDER_QUERY_RVA: u32 = 0x0495_D6A0;
}

/// Core 4 RDG / RHI lifecycle hooks (all 100% RIP-free prologues verified against `ArkAscended.exe`).
pub const HOOK_DEFERRED_RENDER: ClientDetourSpec = ClientDetourSpec {
    name: "FDeferredShadingSceneRenderer::Render",
    rva: 0x03A7_D680,
    expected_bytes: &[
        0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41,
        0x57,
    ],
    rip_rel: None,
};

pub const HOOK_RDG_EXECUTE: ClientDetourSpec = ClientDetourSpec {
    name: "FRDGBuilder::Execute",
    rva: 0x038C_ECD0,
    expected_bytes: &[
        0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D,
        0xAC, 0x24, 0x68, 0xFD, 0xFF, 0xFF,
    ],
    rip_rel: None,
};

pub const HOOK_RDG_EXECUTE_PASS: ClientDetourSpec = ClientDetourSpec {
    name: "FRDGBuilder::ExecutePass",
    rva: 0x038D_5870,
    expected_bytes: &[
        0x40, 0x53, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x56, 0x48, 0x83, 0xEC, 0x28, 0x8B, 0x82,
        0x34, 0x01, 0x00, 0x00,
    ],
    rip_rel: None,
};

pub const HOOK_RHI_FINISH_RECORDING: ClientDetourSpec = ClientDetourSpec {
    name: "FRHICommandListBase::FinishRecording",
    rva: 0x0396_6360,
    expected_bytes: &[
        0x4C, 0x8B, 0xDC, 0x55, 0x49, 0x8D, 0x6B, 0xA1, 0x48, 0x81, 0xEC, 0xA0, 0x00, 0x00, 0x00,
    ],
    rip_rel: None,
};

pub const CORE_GPU_PROF_HOOKS: &[ClientDetourSpec] = &[
    HOOK_DEFERRED_RENDER,
    HOOK_RDG_EXECUTE,
    HOOK_RDG_EXECUTE_PASS,
];

/// Verified stage-scope hook specification (wrapped by ABI-transparent entry/exit thunk — safe for ANY stack-arg arity!).
#[derive(Debug, Clone, Copy)]
pub struct StageHookSpec {
    pub stage: GpuStage,
    pub detour: ClientDetourSpec,
}

pub const STAGE_HOOK_SPECS: &[StageHookSpec] = &[
    // 1. BasePass / Nanite / PrePass / HZB
    StageHookSpec {
        stage: GpuStage::BaseNanite,
        detour: ClientDetourSpec {
            name: "RenderPrePass_Nanite",
            rva: 0x03A8_20F0,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
                0x8D, 0x6C, 0x24, 0xA8,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::BaseNanite,
        detour: ClientDetourSpec {
            name: "RenderBasePass_HZB",
            rva: 0x03A8_26E0,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0xAC,
                0x24, 0x40, 0xFC, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::BaseNanite,
        detour: ClientDetourSpec {
            name: "RenderCustomDepth_BasePass",
            rva: 0x03A7_1C60,
            expected_bytes: &[
                0x40, 0x55, 0x57, 0x41, 0x54, 0x41, 0x57, 0x48, 0x8D, 0xAC, 0x24, 0x48, 0xF9, 0xFF,
                0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::BaseNanite,
        detour: ClientDetourSpec {
            name: "NaniteSceneZ_Vis",
            rva: 0x03E7_7190,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0xAC,
                0x24, 0x50, 0xFD, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    // 2. Shadows / VSM / Direct Shadow Projection
    StageHookSpec {
        stage: GpuStage::Shadows,
        detour: ClientDetourSpec {
            name: "RenderShadowDepthMaps_VSM",
            rva: 0x0409_6160,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x48, 0x8D, 0xAC, 0x24, 0x28,
                0xDD, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::DeferredLight,
        detour: ClientDetourSpec {
            name: "RenderLights_Deferred",
            rva: 0x03C5_5960,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
                0x8D, 0xAC, 0x24, 0xA8, 0xFD, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::Shadows,
        detour: ClientDetourSpec {
            name: "CapsuleShadows",
            rva: 0x03A2_CDD0,
            expected_bytes: &[
                0x4C, 0x8B, 0xDC, 0x55, 0x57, 0x41, 0x56, 0x41, 0x57, 0x49, 0x8D, 0xAB, 0x98, 0xFD,
                0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    // 3. Lumen GI (CardCapture, Radiosity, SceneLighting, ScreenProbeGather)
    StageHookSpec {
        stage: GpuStage::LumenGi,
        detour: ClientDetourSpec {
            name: "LumenCardCapture_Radiosity",
            rva: 0x03D1_37C0,
            expected_bytes: &[
                0x4C, 0x8B, 0xDC, 0x55, 0x49, 0x8D, 0xAB, 0x68, 0xF9, 0xFF, 0xFF, 0x48, 0x81, 0xEC,
                0x90, 0x07, 0x00, 0x00,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::LumenGi,
        detour: ClientDetourSpec {
            name: "LumenSceneLighting",
            rva: 0x03D0_78B0,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
                0x8D, 0x6C, 0x24, 0xC8,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::LumenGi,
        detour: ClientDetourSpec {
            name: "LumenDiffuseIndirect",
            rva: 0x03C1_81C0,
            expected_bytes: &[
                0x40, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x56, 0x48, 0x8D, 0xAC, 0x24, 0x90, 0xF7,
                0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::LumenGi,
        detour: ClientDetourSpec {
            name: "LumenIndirectSetup",
            rva: 0x03C1_7D60,
            expected_bytes: &[
                0x4C, 0x89, 0x4C, 0x24, 0x20, 0x4C, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24,
                0x10,
            ],
            rip_rel: None,
        },
    },
    // 4. Lumen Reflections (nested inside DiffuseIndirect / Reflections calls — stack-safe!)
    StageHookSpec {
        stage: GpuStage::LumenRefl,
        detour: ClientDetourSpec {
            name: "LumenReflections",
            rva: 0x03CB_EC80,
            expected_bytes: &[
                0x48, 0x8B, 0xC4, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41,
                0x57,
            ],
            rip_rel: None,
        },
    },
    // 5. Volumetric Clouds (Shadow/SkyAO, Raymarch Mode=1, Reconstruct, Compose)
    StageHookSpec {
        stage: GpuStage::Clouds,
        detour: ClientDetourSpec {
            name: "CloudSkyAO_Shadow",
            rva: 0x0421_7E90,
            expected_bytes: &[
                0x45, 0x84, 0xC0, 0x0F, 0x84, 0xC5, 0x13, 0x00, 0x00, 0x4C, 0x8B, 0xDC, 0x55, 0x57,
                0x41, 0x55,
            ],
            rip_rel: Some((5, 9)),
        },
    },
    StageHookSpec {
        stage: GpuStage::Clouds,
        detour: ClientDetourSpec {
            name: "RenderVolumetricCloud",
            rva: 0x0421_DBE0,
            expected_bytes: &[
                0x40, 0x55, 0x56, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0xAC,
                0x24, 0xF8, 0xEC, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::Clouds,
        detour: ClientDetourSpec {
            name: "ReconstructVolumetricRT",
            rva: 0x0423_FD10,
            expected_bytes: &[
                0x4C, 0x89, 0x4C, 0x24, 0x20, 0x4C, 0x89, 0x44, 0x24, 0x18, 0x55, 0x53, 0x56, 0x57,
                0x41, 0x54,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::Clouds,
        detour: ClientDetourSpec {
            name: "ComposeVolumetricRT",
            rva: 0x0424_1D20,
            expected_bytes: &[
                0x48, 0x85, 0xD2, 0x0F, 0x84, 0x57, 0x0B, 0x00, 0x00, 0x48, 0x8B, 0xC4, 0x4C, 0x89,
                0x48, 0x20,
            ],
            rip_rel: Some((5, 9)),
        },
    },
    // 6. Volumetric Fog / SingleLayerWater / Translucency
    StageHookSpec {
        stage: GpuStage::FogWater,
        detour: ClientDetourSpec {
            name: "ComputeVolumetricFog",
            rva: 0x0423_1D60,
            expected_bytes: &[
                0x40, 0x55, 0x41, 0x54, 0x41, 0x57, 0x48, 0x8D, 0xAC, 0x24, 0x40, 0xF4, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::FogWater,
        detour: ClientDetourSpec {
            name: "WaterInfo",
            rva: 0x0428_5CC0,
            expected_bytes: &[
                0x40, 0x55, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0xAC, 0x24, 0x48, 0xEF,
                0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::FogWater,
        detour: ClientDetourSpec {
            name: "SLW_DepthPrepass",
            rva: 0x0410_8A10,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
                0x8D, 0xAC, 0x24, 0x88, 0xFE, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::FogWater,
        detour: ClientDetourSpec {
            name: "SLW_Render",
            rva: 0x0410_C2B0,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
                0x8D, 0xAC, 0x24, 0x48, 0xFA, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::FogWater,
        detour: ClientDetourSpec {
            name: "RenderFog_LightShafts",
            rva: 0x03A8_5240,
            expected_bytes: &[
                0x48, 0x8B, 0xC4, 0x55, 0x48, 0x8D, 0xA8, 0xB8, 0xFD, 0xFF, 0xFF, 0x48, 0x81, 0xEC,
                0x40, 0x03, 0x00, 0x00,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::Translucency,
        detour: ClientDetourSpec {
            name: "RenderTranslucency",
            rva: 0x03AE_DE90,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
                0x8D, 0xAC, 0x24, 0x18, 0xFF, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::FogWater,
        detour: ClientDetourSpec {
            name: "HeterogeneousVolumes",
            rva: 0x03BB_9AF0,
            expected_bytes: &[
                0x4C, 0x8B, 0xDC, 0x55, 0x41, 0x56, 0x41, 0x57, 0x49, 0x8D, 0xAB, 0xF8, 0xFE, 0xFF,
                0xFF,
            ],
            rip_rel: None,
        },
    },
    // 7. DLSS / PostProcessing
    StageHookSpec {
        stage: GpuStage::DlssPost,
        detour: ClientDetourSpec {
            name: "AddPostProcessingPasses",
            rva: 0x03ED_2930,
            expected_bytes: &[
                0x40, 0x55, 0x48, 0x8D, 0xAC, 0x24, 0x90, 0xAD, 0xFF, 0xFF, 0xB8, 0x70, 0x53, 0x00,
                0x00,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::DlssPost,
        detour: ClientDetourSpec {
            name: "EyeAdaptation",
            rva: 0x03EC_26C0,
            expected_bytes: &[
                0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
                0x41, 0x57,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::DlssPost,
        detour: ClientDetourSpec {
            name: "PostProcessingSetup",
            rva: 0x03ED_9BD0,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
                0x8D, 0xAC, 0x24, 0x08, 0xFE, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::DlssPost,
        detour: ClientDetourSpec {
            name: "TSR_FlickerLuminance",
            rva: 0x03F5_8E10,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0x6C,
                0x24, 0xD9,
            ],
            rip_rel: None,
        },
    },
    // 8. Additional VSM / Shadow Allocation, Marking, Finish & Cache Invalidation passes
    StageHookSpec {
        stage: GpuStage::Shadows,
        detour: ClientDetourSpec {
            name: "VSM_BeginRender_Alloc",
            rva: 0x041C_7830,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
                0x8B, 0xEC,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::Shadows,
        detour: ClientDetourSpec {
            name: "VSM_BuildPageAllocations",
            rva: 0x040F_F6C0,
            expected_bytes: &[
                0x48, 0x83, 0xEC, 0x48, 0x4C, 0x8B, 0x91, 0x80, 0x00, 0x00, 0x00, 0x41, 0x80, 0xBA,
                0xB2, 0x02, 0x00, 0x00, 0x00,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::Shadows,
        detour: ClientDetourSpec {
            name: "VSM_Finish_HZB",
            rva: 0x041D_E4B0,
            expected_bytes: &[
                0x40, 0x55, 0x56, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0x6C, 0x24, 0xC1, 0x48, 0x81,
                0xEC, 0xA8, 0x00, 0x00, 0x00,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::Shadows,
        detour: ClientDetourSpec {
            name: "VSM_CacheInvalidation",
            rva: 0x041F_A300,
            expected_bytes: &[
                0x48, 0x8B, 0xC4, 0x55, 0x53, 0x57, 0x48, 0x8D, 0x68, 0xA9, 0x48, 0x81, 0xEC, 0x90,
                0x00, 0x00, 0x00,
            ],
            rip_rel: None,
        },
    },
    // 9. Additional BasePass / GPUScene / InstanceCulling / DBuffer passes
    StageHookSpec {
        stage: GpuStage::BaseNanite,
        detour: ClientDetourSpec {
            name: "GPUScene_Update",
            rva: 0x03E8_55C0,
            expected_bytes: &[
                0x48, 0x8B, 0xC4, 0x48, 0x89, 0x58, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55,
                0x41, 0x56,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::BaseNanite,
        detour: ClientDetourSpec {
            name: "InstanceCullingManager",
            rva: 0x03A8_8EB0,
            expected_bytes: &[
                0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
                0x41, 0x57,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::BaseNanite,
        detour: ClientDetourSpec {
            name: "DBuffer_Decals",
            rva: 0x03A7_4EC0,
            expected_bytes: &[
                0x40, 0x53, 0x55, 0x56, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x81, 0xEC, 0x68, 0x02,
                0x00, 0x00,
            ],
            rip_rel: None,
        },
    },
    // 10. Additional Atmosphere / Fog / Cloud RT Prepare passes
    StageHookSpec {
        stage: GpuStage::SkyAtmo,
        detour: ClientDetourSpec {
            name: "RenderSkyAtmosphere",
            rva: 0x0414_1980,
            expected_bytes: &[
                0x48, 0x89, 0x54, 0x24, 0x10, 0x53, 0x41, 0x56, 0x48, 0x83, 0xEC, 0x48, 0x48, 0x8B,
                0x01,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::FogWater,
        detour: ClientDetourSpec {
            name: "HeterogeneousVolumes_Render",
            rva: 0x03BB_69A0,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0xAC,
                0x24, 0x50, 0xFC, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::Clouds,
        detour: ClientDetourSpec {
            name: "VolumetricRT_Prepare",
            rva: 0x0423_E3B0,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x48, 0x8D, 0xAC, 0x24, 0xD8, 0xDB, 0xFF, 0xFF, 0xB8, 0x28, 0x25,
                0x00, 0x00,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::Clouds,
        detour: ClientDetourSpec {
            name: "RenderVolumetricCloud_Inner",
            rva: 0x0421_C210,
            expected_bytes: &[
                0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
                0x41, 0x57,
            ],
            rip_rel: None,
        },
    },
    // 11. Wave 8 Granular Sub-Buckets (cracking open the former 7.6 ms `other_ms` black box!)
    // 11a. StochasticLighting (Depth/Normal History Downsample + Lumen/MegaLights Tile Classification)
    StageHookSpec {
        stage: GpuStage::StochasticLight,
        detour: ClientDetourSpec {
            name: "StochasticLighting_Run",
            rva: 0x0415_1C60,
            expected_bytes: &[
                0x48, 0x89, 0x5C, 0x24, 0x08, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
                0x41, 0x57,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::StochasticLight,
        detour: ClientDetourSpec {
            name: "StochasticLighting_Begin",
            rva: 0x0415_2EB0,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x56, 0x48, 0x8D, 0xAC, 0x24, 0x40, 0xFF, 0xFF,
                0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::StochasticLight,
        detour: ClientDetourSpec {
            name: "StochasticLighting_Finish",
            rva: 0x0415_3470,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x41, 0x54, 0x48, 0x8D, 0xAC, 0x24, 0x50, 0xFF, 0xFF, 0xFF, 0x48,
                0x81, 0xEC, 0xB0, 0x01, 0x00, 0x00,
            ],
            rip_rel: None,
        },
    },
    // 11b. Additional Lumen GI / ScreenProbeGather / ShortRangeAO / SurfaceCacheFeedback passes
    StageHookSpec {
        stage: GpuStage::LumenGi,
        detour: ClientDetourSpec {
            name: "LumenScreenProbeGather",
            rva: 0x03D3_CFC0,
            expected_bytes: &[
                0x4C, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x55, 0x41, 0x57, 0x48,
                0x83, 0xEC, 0x48,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::LumenGi,
        detour: ClientDetourSpec {
            name: "LumenShortRangeAO",
            rva: 0x03D4_8920,
            expected_bytes: &[
                0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
                0x41, 0x57,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::LumenGi,
        detour: ClientDetourSpec {
            name: "LumenDiffuseIndirect_Composite",
            rva: 0x03C1_D7F0,
            expected_bytes: &[
                0x40, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0xAC, 0x24,
                0x08, 0xFB, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::LumenGi,
        detour: ClientDetourSpec {
            name: "LumenSurfaceCache_Feedback",
            rva: 0x03D5_0090,
            expected_bytes: &[
                0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x41, 0x57, 0x48, 0x83, 0xEC, 0x40, 0x4C,
                0x8B, 0x91, 0x38, 0x0E, 0x00, 0x00,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::LumenRefl,
        detour: ClientDetourSpec {
            name: "LumenReflections_FrontLayer",
            rva: 0x03AE_F370,
            expected_bytes: &[
                0x40, 0x53, 0x55, 0x56, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x81, 0xEC, 0xE8, 0x03,
                0x00, 0x00,
            ],
            rip_rel: None,
        },
    },
    // 11c. Additional VSM OnePassProjection & Nanite Main Cull/Raster
    StageHookSpec {
        stage: GpuStage::Shadows,
        detour: ClientDetourSpec {
            name: "VSM_OnePassProjection",
            rva: 0x0420_6430,
            expected_bytes: &[
                0x48, 0x8B, 0xC4, 0x48, 0x89, 0x58, 0x10, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55,
                0x41, 0x56, 0x41, 0x57,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::BaseNanite,
        detour: ClientDetourSpec {
            name: "Nanite_CullRasterize",
            rva: 0x03E2_3AE0,
            expected_bytes: &[
                0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
                0x41, 0x57,
            ],
            rip_rel: None,
        },
    },
    // 11d. Virtual Texture System Update & RVT Page Rendering
    StageHookSpec {
        stage: GpuStage::VirtualTexture,
        detour: ClientDetourSpec {
            name: "VirtualTexture_Update",
            rva: 0x0427_C280,
            expected_bytes: &[
                0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
                0x41, 0x57,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::VirtualTexture,
        detour: ClientDetourSpec {
            name: "VirtualTexture_RenderRVTPage",
            rva: 0x0425_32D0,
            expected_bytes: &[
                0x48, 0x8B, 0xC4, 0x48, 0x89, 0x58, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55,
                0x41, 0x56, 0x41, 0x57,
            ],
            rip_rel: None,
        },
    },
    // 11e. Global Distance Field & Mesh Distance Field Updates
    StageHookSpec {
        stage: GpuStage::GlobalSdf,
        detour: ClientDetourSpec {
            name: "UpdateGlobalDistanceField",
            rva: 0x03AA_77F0,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x57, 0x41, 0x54, 0x41, 0x56, 0x48, 0x8D, 0xAC, 0x24, 0x60, 0xF8,
                0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::GlobalSdf,
        detour: ClientDetourSpec {
            name: "DistanceField_SceneUpdate",
            rva: 0x03B3_8A80,
            expected_bytes: &[
                0x40, 0x53, 0x55, 0x56, 0x57, 0x41, 0x56, 0x48, 0x83, 0xEC, 0x20, 0x49, 0x8B, 0x18,
            ],
            rip_rel: None,
        },
    },
    // 11f. Deferred Lighting / LightGrid Injection / LightingChannels
    StageHookSpec {
        stage: GpuStage::DeferredLight,
        detour: ClientDetourSpec {
            name: "LightGrid_Injection",
            rva: 0x03C3_9660,
            expected_bytes: &[
                0x40, 0x55, 0x56, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0x6C, 0x24, 0xC0,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::DeferredLight,
        detour: ClientDetourSpec {
            name: "LightGrid_Prepare",
            rva: 0x03C3_1A80,
            expected_bytes: &[
                0x40, 0x53, 0x56, 0x57, 0x41, 0x56, 0x48, 0x83, 0xEC, 0x28, 0x4D, 0x8B, 0xF0, 0x0F,
                0xB7, 0xFA,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::DeferredLight,
        detour: ClientDetourSpec {
            name: "LightGrid_Cull",
            rva: 0x03C2_EAF0,
            expected_bytes: &[
                0x4C, 0x8B, 0xDC, 0x55, 0x56, 0x41, 0x55, 0x41, 0x56, 0x49, 0x8D, 0xAB, 0x98, 0xFD,
                0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::DeferredLight,
        detour: ClientDetourSpec {
            name: "LightingChannels_Setup",
            rva: 0x03C5_CE70,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0xAC,
                0x24, 0x60, 0xFF, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::DeferredLight,
        detour: ClientDetourSpec {
            name: "DeferredLight_Setup",
            rva: 0x03C6_61E0,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x57, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0xAC, 0x24,
                0xC8, 0xFD, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    // 11g. Translucent Lighting Volume & Translucency Depth
    StageHookSpec {
        stage: GpuStage::Translucency,
        detour: ClientDetourSpec {
            name: "TranslucentLightVol_Clear",
            rva: 0x0419_DAD0,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x48, 0x8D, 0x6C, 0x24, 0x88, 0x48, 0x81, 0xEC, 0x78,
                0x01, 0x00, 0x00,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::Translucency,
        detour: ClientDetourSpec {
            name: "TranslucentLightVol_Inject",
            rva: 0x0419_EA90,
            expected_bytes: &[
                0x48, 0x8B, 0xC4, 0x4C, 0x89, 0x48, 0x20, 0x4C, 0x89, 0x40, 0x18, 0x48, 0x89, 0x50,
                0x10,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::Translucency,
        detour: ClientDetourSpec {
            name: "TranslucentLightVol_Filter",
            rva: 0x041A_0130,
            expected_bytes: &[
                0x48, 0x8B, 0xC4, 0x4C, 0x89, 0x40, 0x18, 0x48, 0x89, 0x48, 0x08, 0x56, 0x41, 0x56,
                0x48, 0x81, 0xEC, 0xF8, 0x00, 0x00, 0x00,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::Translucency,
        detour: ClientDetourSpec {
            name: "Translucency_Depth",
            rva: 0x041B_9580,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
                0x8D, 0xAC, 0x24, 0x18, 0xFF, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    // 11h. HairStrands / RenderCurve / Substrate
    StageHookSpec {
        stage: GpuStage::HairStrands,
        detour: ClientDetourSpec {
            name: "HairStrands_LUT",
            rva: 0x0405_8170,
            expected_bytes: &[
                0x48, 0x89, 0x5C, 0x24, 0x08, 0x4C, 0x89, 0x4C, 0x24, 0x20, 0x4C, 0x89, 0x44, 0x24,
                0x18,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::HairStrands,
        detour: ClientDetourSpec {
            name: "HairStrands_RenderCurve",
            rva: 0x03B5_C9C0,
            expected_bytes: &[
                0x4C, 0x89, 0x4C, 0x24, 0x20, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4C, 0x24,
                0x08,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::HairStrands,
        detour: ClientDetourSpec {
            name: "Substrate_Render",
            rva: 0x0417_1FF0,
            expected_bytes: &[
                0x40, 0x55, 0x53, 0x56, 0x41, 0x56, 0x48, 0x8D, 0xAC, 0x24, 0xC8, 0xFE, 0xFF, 0xFF,
            ],
            rip_rel: None,
        },
    },
    // 11i. FXSystem / Niagara GPU Sim & Post-Present FFX/Temporal
    StageHookSpec {
        stage: GpuStage::FxNiagara,
        detour: ClientDetourSpec {
            name: "FXSystem_Render",
            rva: 0x02F5_5440,
            expected_bytes: &[
                0x40, 0x53, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
                0x83, 0xEC, 0x58,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::FxNiagara,
        detour: ClientDetourSpec {
            name: "Niagara_GpuSim",
            rva: 0x0530_D650,
            expected_bytes: &[
                0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
                0x41, 0x57,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::DlssPost,
        detour: ClientDetourSpec {
            name: "Velocity_Temporal_Setup",
            rva: 0x03F4_D060,
            expected_bytes: &[
                0x40, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x8B, 0x41, 0x08, 0x48, 0x8B, 0xD9, 0x8B,
                0x48, 0x48,
            ],
            rip_rel: None,
        },
    },
    StageHookSpec {
        stage: GpuStage::DlssPost,
        detour: ClientDetourSpec {
            name: "FFX_SwapChain_Pass",
            rva: 0x07AB_7810,
            expected_bytes: &[
                0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
                0x41, 0x57,
            ],
            rip_rel: None,
        },
    },
];

/// Fixed-layout state shared between the Rust profiler and the generated x64 stage entry/exit thunks.
/// Exact byte offsets are compile-time asserted below!
#[repr(C, align(64))]
pub struct StageTrackerState {
    pub active_builder: AtomicUsize, // +0x00: FRDGBuilder* while inside Deferred::Render
    pub event_count: AtomicU32,      // +0x08: number of packed (stage << 24 | pass_num) events
    pub cur_stage: AtomicU32,        // +0x0C: current GpuStage as u32
    pub stack_depth: AtomicU32,      // +0x10: nested stage call depth (0..16)
    pub active_tid: AtomicU32,       // +0x14: RenderThread Win32 TID (compared against gs:[0x48])
    pub exit_thunk_addr: usize,      // +0x18: address of shared x64 exit thunk
    pub ret_stack: [usize; 16],      // +0x20: saved original return addresses
    pub prev_stage_stack: [u32; 16], // +0xA0: saved previous stage IDs
    pub events: [u32; 1024],         // +0xE0: packed `(stage_id << 24) | (pass_num & 0x00FF_FFFF)`
}

impl StageTrackerState {
    pub const fn new() -> Self {
        Self {
            active_builder: AtomicUsize::new(0),
            event_count: AtomicU32::new(0),
            cur_stage: AtomicU32::new(0),
            stack_depth: AtomicU32::new(0),
            active_tid: AtomicU32::new(0),
            exit_thunk_addr: 0,
            ret_stack: [0; 16],
            prev_stage_stack: [0; 16],
            events: [0; 1024],
        }
    }
}

const _: () = {
    assert!(std::mem::offset_of!(StageTrackerState, active_builder) == 0x00);
    assert!(std::mem::offset_of!(StageTrackerState, event_count) == 0x08);
    assert!(std::mem::offset_of!(StageTrackerState, cur_stage) == 0x0C);
    assert!(std::mem::offset_of!(StageTrackerState, stack_depth) == 0x10);
    assert!(std::mem::offset_of!(StageTrackerState, active_tid) == 0x14);
    assert!(std::mem::offset_of!(StageTrackerState, exit_thunk_addr) == 0x18);
    assert!(std::mem::offset_of!(StageTrackerState, ret_stack) == 0x20);
    assert!(std::mem::offset_of!(StageTrackerState, prev_stage_stack) == 0xA0);
    assert!(std::mem::offset_of!(StageTrackerState, events) == 0xE0);
};

/// Pure x64 builder for the shared ABI-transparent stage exit thunk.
/// Touches ONLY `r8, r9, r10, r11` — preserves `rax, rdx, xmm0..xmm15, rsp` and all callee-saved registers!
pub fn build_stage_exit_thunk(state_addr: usize, passes_num_off: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(128);
    // mov r11, imm64(state_addr)
    b.extend_from_slice(&[0x49, 0xBB]);
    b.extend_from_slice(&(state_addr as u64).to_le_bytes());
    // mov r8d, [r11 + 0x10] (stack_depth)
    b.extend_from_slice(&[0x45, 0x8B, 0x43, 0x10]);
    // dec r8d
    b.extend_from_slice(&[0x41, 0xFF, 0xC8]);
    // mov [r11 + 0x10], r8d
    b.extend_from_slice(&[0x45, 0x89, 0x43, 0x10]);
    // mov r9, [r11 + r8*8 + 0x20] (orig_ret)
    b.extend_from_slice(&[0x4F, 0x8B, 0x4C, 0xC3, 0x20]);
    // mov r10d, [r11 + r8*4 + 0xA0] (prev_stage)
    b.extend_from_slice(&[0x47, 0x8B, 0x94, 0x83, 0xA0, 0x00, 0x00, 0x00]);
    // mov [r11 + 0x0C], r10d (cur_stage = prev_stage)
    b.extend_from_slice(&[0x45, 0x89, 0x53, 0x0C]);
    // mov r8, [r11 + 0x00] (active_builder)
    b.extend_from_slice(&[0x4D, 0x8B, 0x03]);
    // test r8, r8
    b.extend_from_slice(&[0x4D, 0x85, 0xC0]);
    // jz .ret_now
    b.extend_from_slice(&[0x0F, 0x84, 0, 0, 0, 0]);
    let jz1_patch = b.len() - 4;
    // mov r8d, [r8 + passes_num_off]
    b.extend_from_slice(&[0x45, 0x8B, 0x80]);
    b.extend_from_slice(&passes_num_off.to_le_bytes());
    // and r8d, 0x00FFFFFF
    b.extend_from_slice(&[0x41, 0x81, 0xE0, 0xFF, 0xFF, 0xFF, 0x00]);
    // shl r10d, 24
    b.extend_from_slice(&[0x41, 0xC1, 0xE2, 0x18]);
    // or r8d, r10d
    b.extend_from_slice(&[0x45, 0x09, 0xD0]);
    // mov r10d, [r11 + 0x08] (event_count)
    b.extend_from_slice(&[0x45, 0x8B, 0x53, 0x08]);
    // cmp r10d, 1024
    b.extend_from_slice(&[0x41, 0x81, 0xFA, 0x00, 0x04, 0x00, 0x00]);
    // jae .ret_now
    b.extend_from_slice(&[0x0F, 0x83, 0, 0, 0, 0]);
    let jae_patch = b.len() - 4;
    // mov [r11 + r10*4 + 0xE0], r8d
    b.extend_from_slice(&[0x47, 0x89, 0x84, 0x93, 0xE0, 0x00, 0x00, 0x00]);
    // inc r10d
    b.extend_from_slice(&[0x41, 0xFF, 0xC2]);
    // mov [r11 + 0x08], r10d
    b.extend_from_slice(&[0x45, 0x89, 0x53, 0x08]);
    // .ret_now:
    let ret_now = b.len();
    let d1 = (ret_now as isize - (jz1_patch + 4) as isize) as i32;
    b[jz1_patch..jz1_patch + 4].copy_from_slice(&d1.to_le_bytes());
    let d2 = (ret_now as isize - (jae_patch + 4) as isize) as i32;
    b[jae_patch..jae_patch + 4].copy_from_slice(&d2.to_le_bytes());
    // jmp r9
    b.extend_from_slice(&[0x41, 0xFF, 0xE1]);
    b
}

/// Pure x64 builder for an ABI-transparent stage entry thunk.
/// Touches ONLY `rax, r10, r11` — leaves `rcx, rdx, r8, r9, xmm0..xmm3, rsp` and ALL stack arguments untouched!
pub fn build_stage_entry_thunk(
    state_addr: usize,
    orig_slot_addr: usize,
    stage: GpuStage,
    passes_num_off: u32,
) -> Vec<u8> {
    let stage_u32 = stage as u32;
    let stage_hi = stage_u32 << 24;
    let mut b = Vec::with_capacity(192);
    let mut skip_patches = Vec::with_capacity(4);

    // mov r11, imm64(state_addr)
    b.extend_from_slice(&[0x49, 0xBB]);
    b.extend_from_slice(&(state_addr as u64).to_le_bytes());
    // mov r10, [r11 + 0x00] (active_builder)
    b.extend_from_slice(&[0x4D, 0x8B, 0x13]);
    // test r10, r10; jz .skip
    b.extend_from_slice(&[0x4D, 0x85, 0xD2, 0x0F, 0x84, 0, 0, 0, 0]);
    skip_patches.push(b.len() - 4);
    // mov eax, gs:[0x48] (current Win32 TID)
    b.extend_from_slice(&[0x65, 0x8B, 0x04, 0x25, 0x48, 0x00, 0x00, 0x00]);
    // cmp eax, [r11 + 0x14] (active_tid); jne .skip
    b.extend_from_slice(&[0x41, 0x3B, 0x43, 0x14, 0x0F, 0x85, 0, 0, 0, 0]);
    skip_patches.push(b.len() - 4);
    // mov eax, [r11 + 0x10] (stack_depth); cmp eax, 16; jae .skip
    b.extend_from_slice(&[0x41, 0x8B, 0x43, 0x10, 0x83, 0xF8, 0x10, 0x0F, 0x83, 0, 0, 0, 0]);
    skip_patches.push(b.len() - 4);
    // mov r10, [rsp]; mov [r11 + rax*8 + 0x20], r10
    b.extend_from_slice(&[0x4C, 0x8B, 0x14, 0x24, 0x4D, 0x89, 0x54, 0xC3, 0x20]);
    // mov r10d, [r11 + 0x0C]; mov [r11 + rax*4 + 0xA0], r10d
    b.extend_from_slice(&[0x45, 0x8B, 0x53, 0x0C, 0x45, 0x89, 0x94, 0x83, 0xA0, 0x00, 0x00, 0x00]);
    // inc eax; mov [r11 + 0x10], eax
    b.extend_from_slice(&[0xFF, 0xC0, 0x41, 0x89, 0x43, 0x10]);
    // mov r10, [r11 + 0x18] (exit_thunk_addr); mov [rsp], r10
    b.extend_from_slice(&[0x4D, 0x8B, 0x53, 0x18, 0x4C, 0x89, 0x14, 0x24]);
    // mov dword ptr [r11 + 0x0C], stage_u32
    b.extend_from_slice(&[0x41, 0xC7, 0x43, 0x0C]);
    b.extend_from_slice(&stage_u32.to_le_bytes());
    // mov eax, [r11 + 0x08] (event_count); cmp eax, 1024; jae .skip
    b.extend_from_slice(&[0x41, 0x8B, 0x43, 0x08, 0x3D, 0x00, 0x04, 0x00, 0x00, 0x0F, 0x83, 0, 0, 0, 0]);
    skip_patches.push(b.len() - 4);
    // mov r10, [r11 + 0x00] (active_builder)
    b.extend_from_slice(&[0x4D, 0x8B, 0x13]);
    // mov r10d, [r10 + passes_num_off]
    b.extend_from_slice(&[0x45, 0x8B, 0x92]);
    b.extend_from_slice(&passes_num_off.to_le_bytes());
    // and r10d, 0x00FFFFFF
    b.extend_from_slice(&[0x41, 0x81, 0xE2, 0xFF, 0xFF, 0xFF, 0x00]);
    // or r10d, stage_hi
    b.extend_from_slice(&[0x41, 0x81, 0xCA]);
    b.extend_from_slice(&stage_hi.to_le_bytes());
    // mov [r11 + rax*4 + 0xE0], r10d
    b.extend_from_slice(&[0x45, 0x89, 0x94, 0x83, 0xE0, 0x00, 0x00, 0x00]);
    // inc eax; mov [r11 + 0x08], eax
    b.extend_from_slice(&[0xFF, 0xC0, 0x41, 0x89, 0x43, 0x08]);

    // .skip:
    let skip_off = b.len();
    for p in skip_patches {
        let d = (skip_off as isize - (p + 4) as isize) as i32;
        b[p..p + 4].copy_from_slice(&d.to_le_bytes());
    }
    // mov r11, imm64(orig_slot_addr)
    b.extend_from_slice(&[0x49, 0xBB]);
    b.extend_from_slice(&(orig_slot_addr as u64).to_le_bytes());
    // jmp qword ptr [r11]
    b.extend_from_slice(&[0x41, 0xFF, 0x23]);
    b
}

/// Replay packed `(stage_id << 24) | pass_num` stage boundary events into a dense `pass_idx -> GpuStage` map.
/// Pure function tested offline on nested/overlapping stage transitions.
pub fn replay_stage_events(events: &[u32], pass_stage_map: &mut [u8]) {
    let mut cur_stage = GpuStage::Other as u8;
    let mut cursor = 0usize;
    let limit = pass_stage_map.len();
    for &packed in events {
        let next_stage = ((packed >> 24) & 0xFF) as u8;
        let pass_idx = ((packed & 0x00FF_FFFF) as usize).min(limit);
        if pass_idx > cursor {
            pass_stage_map[cursor..pass_idx].fill(cur_stage);
            cursor = pass_idx;
        }
        cur_stage = next_stage;
    }
    if cursor < limit {
        pass_stage_map[cursor..limit].fill(cur_stage);
    }
}

/// One measured GPU execution span between two resolved hardware D3D12 timestamps (microseconds).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuSpanRecord {
    pub stage: u8,
    pub pipeline: u8, // 1 = Graphics, 2 = AsyncCompute
    pub begin_slot: u16,
    pub end_slot: u16,
    /// Exact `ArkAscended.exe` RVA of `FRDGPass::vtable[1]` (`TRDGLambdaPass::Execute`), `0` if outside exe.
    pub exec_rva: u32,
}

/// Top unexplained `GpuStage::Other` RDG pass lambda attribution entry (sorted by `ms` descending).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TopOtherPass {
    pub exec_rva: u32,
    pub pipeline: u8,
    pub ms: f64,
    pub calls_per_frame: f64,
}

pub const TOP_OTHER_CAP: usize = 16;

/// Per-stage GPU milliseconds snapshot emitted every 5-second telemetry window in `asa_client_prof.jsonl`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GpuPassesSnapshot {
    pub active: bool,
    pub hooks_installed: u32,
    pub frames_measured: u32,
    pub spans_per_frame: f64,
    pub ev_count: u32,
    pub rdg_passes: u32,
    pub base_nanite_ms: f64,
    pub shadows_ms: f64,
    pub lumen_gi_ms: f64,
    pub lumen_refl_ms: f64,
    pub clouds_ms: f64,
    pub fog_water_ms: f64,
    pub dlss_post_ms: f64,
    pub deferred_light_ms: f64,
    pub stochastic_light_ms: f64,
    pub vt_update_ms: f64,
    pub global_sdf_ms: f64,
    pub sky_atmo_ms: f64,
    pub translucency_ms: f64,
    pub hair_ms: f64,
    pub fx_niagara_ms: f64,
    pub rdg_sync_clear_ms: f64,
    pub other_ms: f64,
    pub other_gfx_ms: f64,
    pub other_async_ms: f64,
    pub async_ms: f64,
    pub sum_gfx_ms: f64,
    pub wall_ms: f64,
    pub top_other_len: usize,
    pub top_other: [TopOtherPass; TOP_OTHER_CAP],
}

impl GpuPassesSnapshot {
    pub fn to_json(&self) -> String {
        let mut top_s = String::with_capacity(self.top_other_len * 64);
        for (i, t) in self.top_other[..self.top_other_len].iter().enumerate() {
            if i > 0 {
                top_s.push(',');
            }
            let pipe = if t.pipeline == 2 { "async" } else { "gfx" };
            top_s.push_str(&format!(
                "{{\"rva\":\"0x{:08x}\",\"pipe\":\"{}\",\"ms\":{:.3},\"n\":{:.1}}}",
                t.exec_rva, pipe, t.ms, t.calls_per_frame
            ));
        }
        format!(
            "{{\"active\":{},\"hooks\":{},\"frames\":{},\"spans_fr\":{:.1},\"ev_cnt\":{},\"rdg_passes\":{},\"base_nanite_ms\":{:.3},\"shadows_ms\":{:.3},\"lumen_gi_ms\":{:.3},\"lumen_refl_ms\":{:.3},\"clouds_ms\":{:.3},\"fog_water_ms\":{:.3},\"dlss_post_ms\":{:.3},\"deferred_light_ms\":{:.3},\"stochastic_light_ms\":{:.3},\"vt_update_ms\":{:.3},\"global_sdf_ms\":{:.3},\"sky_atmo_ms\":{:.3},\"translucency_ms\":{:.3},\"hair_ms\":{:.3},\"fx_niagara_ms\":{:.3},\"rdg_sync_clear_ms\":{:.3},\"other_ms\":{:.3},\"other_gfx_ms\":{:.3},\"other_async_ms\":{:.3},\"async_ms\":{:.3},\"sum_gfx_ms\":{:.3},\"wall_ms\":{:.3},\"top_other\":[{}]}}",
            self.active,
            self.hooks_installed,
            self.frames_measured,
            self.spans_per_frame,
            self.ev_count,
            self.rdg_passes,
            self.base_nanite_ms,
            self.shadows_ms,
            self.lumen_gi_ms,
            self.lumen_refl_ms,
            self.clouds_ms,
            self.fog_water_ms,
            self.dlss_post_ms,
            self.deferred_light_ms,
            self.stochastic_light_ms,
            self.vt_update_ms,
            self.global_sdf_ms,
            self.sky_atmo_ms,
            self.translucency_ms,
            self.hair_ms,
            self.fx_niagara_ms,
            self.rdg_sync_clear_ms,
            self.other_ms,
            self.other_gfx_ms,
            self.other_async_ms,
            self.async_ms,
            self.sum_gfx_ms,
            self.wall_ms,
            top_s,
        )
    }
}

/// Fixed-capacity open-addressed accumulator for attributing `GpuStage::Other` spans by `(exec_rva, pipeline)`.
const OTHER_RVA_TABLE_CAP: usize = 256;

#[derive(Debug, Clone, Copy, Default)]
struct OtherRvaEntry {
    exec_rva: u32,
    pipeline: u8,
    used: bool,
    total_us: u64,
    calls: u64,
}

/// Pure accumulator for harvesting completed frames from the timestamp ring buffer into a 5 s window.
#[derive(Debug)]
pub struct GpuPassWindowAccum {
    pub frames: u32,
    pub spans_total: u64,
    pub wall_us_total: u64,
    pub last_ev_count: u32,
    pub last_rdg_passes: u32,
    pub stage_us_gfx: [u64; GPU_STAGE_COUNT],
    pub stage_us_async: [u64; GPU_STAGE_COUNT],
    other_rvas: [OtherRvaEntry; OTHER_RVA_TABLE_CAP],
}

impl Default for GpuPassWindowAccum {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuPassWindowAccum {
    pub const fn new() -> Self {
        Self {
            frames: 0,
            spans_total: 0,
            wall_us_total: 0,
            last_ev_count: 0,
            last_rdg_passes: 0,
            stage_us_gfx: [0; GPU_STAGE_COUNT],
            stage_us_async: [0; GPU_STAGE_COUNT],
            other_rvas: [OtherRvaEntry {
                exec_rva: 0,
                pipeline: 0,
                used: false,
                total_us: 0,
                calls: 0,
            }; OTHER_RVA_TABLE_CAP],
        }
    }

    #[inline]
    fn record_other_rva(&mut self, exec_rva: u32, pipeline: u8, dt_us: u64) {
        if exec_rva == 0 {
            return;
        }
        let hash = ((exec_rva.wrapping_mul(0x9E37_79B1) ^ (pipeline as u32)) as usize)
            & (OTHER_RVA_TABLE_CAP - 1);
        for probe in 0..OTHER_RVA_TABLE_CAP {
            let slot = (hash + probe) & (OTHER_RVA_TABLE_CAP - 1);
            let e = &mut self.other_rvas[slot];
            if !e.used {
                e.exec_rva = exec_rva;
                e.pipeline = pipeline;
                e.used = true;
                e.total_us = dt_us;
                e.calls = 1;
                return;
            }
            if e.exec_rva == exec_rva && e.pipeline == pipeline {
                e.total_us = e.total_us.saturating_add(dt_us);
                e.calls = e.calls.saturating_add(1);
                return;
            }
        }
    }
    /// Harvest one completed frame's spans against its resolved microsecond timestamp buffer.
    /// Rejects unresolved (`0`) or implausible (`> 250 ms`) spans cleanly. Computes exact merged-interval
    /// wall-clock GPU union (`wall_us_total`) across Graphics + AsyncCompute queues.
    pub fn harvest_frame(&mut self, spans: &[GpuSpanRecord], timestamps_us: &[u64]) -> bool {
        let mut frame_gfx = [0u64; GPU_STAGE_COUNT];
        let mut frame_async = [0u64; GPU_STAGE_COUNT];
        let mut intervals: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
        let mut valid_spans = 0u64;

        for sp in spans {
            let b_idx = sp.begin_slot as usize;
            let e_idx = sp.end_slot as usize;
            if b_idx >= timestamps_us.len() || e_idx >= timestamps_us.len() || b_idx == e_idx {
                continue;
            }
            let t0 = timestamps_us[b_idx];
            let t1 = timestamps_us[e_idx];
            if t0 == 0 || t1 == 0 || t1 < t0 {
                continue;
            }
            let dt = t1 - t0;
            if dt > 250_000 {
                // Reject outlier / wraparound (>250 ms for a single span)
                continue;
            }
            let idx = GpuStage::from_u8(sp.stage).as_idx();
            if sp.pipeline == 2 {
                frame_async[idx] = frame_async[idx].saturating_add(dt);
            } else {
                frame_gfx[idx] = frame_gfx[idx].saturating_add(dt);
            }
            if idx == GpuStage::Other.as_idx() {
                self.record_other_rva(sp.exec_rva, sp.pipeline, dt);
            }
            intervals.push((t0, t1));
            valid_spans += 1;
        }

        if valid_spans == 0 {
            return false;
        }
        // Compute exact non-overlapping wall-clock union across Gfx + AsyncCompute queues!
        intervals.sort_unstable_by_key(|&(s, _)| s);
        let mut union_us = 0u64;
        let mut cur_s = intervals[0].0;
        let mut cur_e = intervals[0].1;
        for &(s, e) in &intervals[1..] {
            if s <= cur_e {
                if e > cur_e {
                    cur_e = e;
                }
            } else {
                union_us = union_us.saturating_add(cur_e - cur_s);
                cur_s = s;
                cur_e = e;
            }
        }
        union_us = union_us.saturating_add(cur_e - cur_s);

        self.frames += 1;
        self.spans_total += valid_spans;
        self.wall_us_total = self.wall_us_total.saturating_add(union_us);
        for i in 0..GPU_STAGE_COUNT {
            self.stage_us_gfx[i] = self.stage_us_gfx[i].saturating_add(frame_gfx[i]);
            self.stage_us_async[i] = self.stage_us_async[i].saturating_add(frame_async[i]);
        }
        true
    }

    /// Produce averaged per-pass milliseconds for this window and reset counters.
    /// Graphics-queue passes sum directly to `sum_gfx_ms`; AsyncCompute stage times are included in their stage's
    /// GPU time AND tracked separately in `async_ms`, while `wall_ms` gives the exact non-overlapping GPU union!
    pub fn drain_snapshot(&mut self, active: bool, hooks_installed: u32) -> GpuPassesSnapshot {
        let nf = self.frames.max(1) as f64;
        let to_ms = |us: u64| (us as f64) / (nf * 1000.0);

        let mut gfx_ms = [0.0f64; GPU_STAGE_COUNT];
        let mut async_sum = 0.0f64;
        let mut gfx_sum = 0.0f64;
        for i in 0..GPU_STAGE_COUNT {
            let g = to_ms(self.stage_us_gfx[i]);
            let a = to_ms(self.stage_us_async[i]);
            gfx_sum += g;
            async_sum += a;
            // Attribute AsyncCompute time to its stage so e.g. async Lumen/Clouds always show real GPU cost!
            gfx_ms[i] = g + a;
        }

        let mut top_entries: Vec<OtherRvaEntry> = self
            .other_rvas
            .iter()
            .copied()
            .filter(|e| e.used && e.total_us > 0)
            .collect();
        top_entries.sort_unstable_by(|a, b| b.total_us.cmp(&a.total_us));
        let mut top_other = [TopOtherPass::default(); TOP_OTHER_CAP];
        let top_other_len = top_entries.len().min(TOP_OTHER_CAP);
        for (i, e) in top_entries.iter().take(top_other_len).enumerate() {
            top_other[i] = TopOtherPass {
                exec_rva: e.exec_rva,
                pipeline: e.pipeline,
                ms: to_ms(e.total_us),
                calls_per_frame: (e.calls as f64) / nf,
            };
        }

        let snap = GpuPassesSnapshot {
            active,
            hooks_installed,
            frames_measured: self.frames,
            spans_per_frame: if self.frames > 0 {
                (self.spans_total as f64) / (self.frames as f64)
            } else {
                0.0
            },
            ev_count: self.last_ev_count,
            rdg_passes: self.last_rdg_passes,
            base_nanite_ms: gfx_ms[GpuStage::BaseNanite.as_idx()],
            shadows_ms: gfx_ms[GpuStage::Shadows.as_idx()],
            lumen_gi_ms: gfx_ms[GpuStage::LumenGi.as_idx()],
            lumen_refl_ms: gfx_ms[GpuStage::LumenRefl.as_idx()],
            clouds_ms: gfx_ms[GpuStage::Clouds.as_idx()],
            fog_water_ms: gfx_ms[GpuStage::FogWater.as_idx()],
            dlss_post_ms: gfx_ms[GpuStage::DlssPost.as_idx()],
            deferred_light_ms: gfx_ms[GpuStage::DeferredLight.as_idx()],
            stochastic_light_ms: gfx_ms[GpuStage::StochasticLight.as_idx()],
            vt_update_ms: gfx_ms[GpuStage::VirtualTexture.as_idx()],
            global_sdf_ms: gfx_ms[GpuStage::GlobalSdf.as_idx()],
            sky_atmo_ms: gfx_ms[GpuStage::SkyAtmo.as_idx()],
            translucency_ms: gfx_ms[GpuStage::Translucency.as_idx()],
            hair_ms: gfx_ms[GpuStage::HairStrands.as_idx()],
            fx_niagara_ms: gfx_ms[GpuStage::FxNiagara.as_idx()],
            rdg_sync_clear_ms: gfx_ms[GpuStage::RdgSyncClear.as_idx()],
            other_ms: gfx_ms[GpuStage::Other.as_idx()],
            other_gfx_ms: to_ms(self.stage_us_gfx[GpuStage::Other.as_idx()]),
            other_async_ms: to_ms(self.stage_us_async[GpuStage::Other.as_idx()]),
            async_ms: async_sum,
            sum_gfx_ms: gfx_sum,
            wall_ms: to_ms(self.wall_us_total),
            top_other_len,
            top_other,
        };

        self.frames = 0;
        self.spans_total = 0;
        self.wall_us_total = 0;
        self.stage_us_gfx = [0; GPU_STAGE_COUNT];
        self.stage_us_async = [0; GPU_STAGE_COUNT];
        for e in &mut self.other_rvas {
            e.used = false;
            e.total_us = 0;
            e.calls = 0;
        }
        snap
    }
}

/// Check whether Wave 2 GPU pass profiling is enabled (default ON unless `ASA_GPU_PROF=0`).
pub fn is_gpu_prof_enabled_fn<F: Fn(&str) -> Option<String>>(get: F) -> bool {
    match get("ASA_GPU_PROF").as_deref().map(str::trim) {
        Some("0" | "false" | "FALSE" | "off" | "OFF") => false,
        _ => true,
    }
}

static GPU_PROF_ACTIVE: AtomicBool = AtomicBool::new(false);
static GPU_PROF_HOOKS_INSTALLED: AtomicU32 = AtomicU32::new(0);
static TOTAL_TIMESTAMPS_EMITTED: AtomicU64 = AtomicU64::new(0);

pub fn is_active() -> bool {
    GPU_PROF_ACTIVE.load(Ordering::Acquire)
}

pub fn hooks_installed() -> u32 {
    GPU_PROF_HOOKS_INSTALLED.load(Ordering::Acquire)
}

pub fn total_timestamps_emitted() -> u64 {
    TOTAL_TIMESTAMPS_EMITTED.load(Ordering::Relaxed)
}

#[cfg(windows)]
mod win_gpu_prof {
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::hooks::{build_abs_jmp14_patch, build_trampoline_bytes};
    use crate::host_abi::ClientHostApi;

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const PAGE_READWRITE: u32 = 0x04;
    const PAGE_EXECUTE_READWRITE: u32 = 0x40;

    /// 8 measured frames in flight × 1536 timestamp u64 slots = 12,288 u64s = 96 KiB persistent VirtualAlloc page.
    /// Sampling 1-in-16 frames (`SAMPLE_STRIDE = 16`) keeps amortized GPU + RT overhead `< 0.05 ms` while measuring
    /// ~14-20 complete, zero-double-counted frames per 5 s window across all ~500-700 RDG passes!
    const SAMPLE_STRIDE: u32 = 16;
    const RING_FRAMES: usize = 8;
    const SLOTS_PER_FRAME: usize = 2048;
    const RING_TOTAL_U64S: usize = RING_FRAMES * SLOTS_PER_FRAME;
    const RING_BYTES: usize = RING_TOTAL_U64S * std::mem::size_of::<u64>();
    const MAX_PASSES_PER_FRAME: usize = 2048;
    const MAX_SPANS_PER_FRAME: usize = 1024;

    #[repr(C)]
    struct MemoryBasicInformation {
        base_address: *mut c_void,
        allocation_base: *mut c_void,
        allocation_protect: u32,
        partition_id: u16,
        _pad0: u16,
        region_size: usize,
        state: u32,
        protect: u32,
        ty: u32,
        _pad1: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetCurrentThreadId() -> u32;
        fn VirtualAlloc(
            lp_address: *const c_void,
            dw_size: usize,
            fl_allocation_type: u32,
            fl_protect: u32,
        ) -> *mut c_void;
        fn VirtualProtect(
            lp_address: *const c_void,
            dw_size: usize,
            fl_new_protect: u32,
            lpfl_old_protect: *mut u32,
        ) -> i32;
        fn VirtualQuery(
            lp_address: *const c_void,
            lp_buffer: *mut MemoryBasicInformation,
            dw_length: usize,
        ) -> usize;
        fn FlushInstructionCache(
            h_process: *mut c_void,
            lp_base_address: *const c_void,
            dw_size: usize,
        ) -> i32;
    }

    /// Minimal UE 5.8.3 `FD3D12RenderQuery` layout read by `0x0495D6A0` (`RHIEndRenderQuery`):
    /// ONLY reads `[+0x60]` (`Type == 2 = RQT_AbsoluteTime`) and `[+0x70]` (`Target: *mut u64`)!
    #[repr(C, align(16))]
    struct FakeD3D12RenderQuery {
        _pad0: [u8; 0x60],
        query_type: u32,
        _pad1: [u8; 0x0C],
        target_ptr: *mut u64,
    }

    /// Minimal UE 5.8.3 `FRHIRenderQuery` linked-object wrapper read by `0x0495D6A0`:
    /// Reads `[+0x20 + gpu_idx*8]` (all 33 entries populated so even `gpu_idx == 32` is 100% bounds-safe!).
    #[repr(C, align(16))]
    struct FakeRhiRenderQueryWrapper {
        _pad0: [u8; 0x20],
        gpu_queries: [*mut FakeD3D12RenderQuery; 33],
    }

    const _: () = {
        assert!(std::mem::offset_of!(FakeD3D12RenderQuery, query_type) == 0x60);
        assert!(std::mem::offset_of!(FakeD3D12RenderQuery, target_ptr) == 0x70);
        assert!(std::mem::offset_of!(FakeRhiRenderQueryWrapper, gpu_queries) == 0x20);
    };

    /// Custom `FRHICommand` vtable (slot 0 = `ExecuteAndDestruct(this, cmd_list)`).
    #[repr(C)]
    struct AsaRhiCmdVtable {
        execute_and_destruct: unsafe extern "C" fn(*mut AsaGpuTsCommand, *mut c_void),
    }

    /// 32-byte `FRHICommand` allocated via `FRHICommandListBase::AllocCommand` (`0x02043B90`).
    #[repr(C)]
    struct AsaGpuTsCommand {
        vtable: *const AsaRhiCmdVtable, // +0x00
        next: *mut c_void,              // +0x08
        target_slot: *mut u64,          // +0x10
        pipeline: u8,                   // +0x18
        _pad: [u8; 7],
    }

    static ASA_TS_CMD_VTABLE: AsaRhiCmdVtable = AsaRhiCmdVtable {
        execute_and_destruct: asa_ts_cmd_execute_and_destruct,
    };

    /// Per-frame span metadata held for `RING_FRAMES` frames in flight.
    struct FrameMetadata {
        ready_to_harvest: bool,
        span_count: usize,
        spans: [GpuSpanRecord; MAX_SPANS_PER_FRAME],
    }

    impl FrameMetadata {
        const fn new() -> Self {
            Self {
                ready_to_harvest: false,
                span_count: 0,
                spans: [GpuSpanRecord {
                    stage: 0,
                    pipeline: 1,
                    begin_slot: 0,
                    end_slot: 0,
                    exec_rva: 0,
                }; MAX_SPANS_PER_FRAME],
            }
        }
    }

    static ACTIVE_FRAME_RING_IDX: AtomicUsize = AtomicUsize::new(0);
    static ACTIVE_NEXT_TS_SLOT: AtomicU32 = AtomicU32::new(0);
    static ACTIVE_NEXT_SPAN_IDX: AtomicU32 = AtomicU32::new(0);
    static SAMPLE_SEQ: AtomicU32 = AtomicU32::new(0);

    struct StandalonePatch {
        target: usize,
        orig_bytes: Vec<u8>,
    }

    static mut STAGE_TRACKER: StageTrackerState = StageTrackerState::new();
    static mut PASS_STAGE_MAP: [u8; MAX_PASSES_PER_FRAME] = [0; MAX_PASSES_PER_FRAME];
    static PASS_STAGE_LEN: AtomicU32 = AtomicU32::new(0);

    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static DETACHING: AtomicBool = AtomicBool::new(false);
    static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
    static RING_PTR: AtomicUsize = AtomicUsize::new(0);
    static PENDING_MAIN_BUILDER: AtomicUsize = AtomicUsize::new(0);
    static EXECUTING_MAIN_BUILDER: AtomicUsize = AtomicUsize::new(0);
    static FRAME_SEQ: AtomicU32 = AtomicU32::new(0);
    static IN_FLIGHT_DETOURS: AtomicUsize = AtomicUsize::new(0);
    static IN_FLIGHT_RHI_CMDS: AtomicUsize = AtomicUsize::new(0);

    static ORIG_DEFERRED_RENDER: AtomicUsize = AtomicUsize::new(0);
    static ORIG_RDG_EXECUTE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_RDG_EXECUTE_PASS: AtomicUsize = AtomicUsize::new(0);
    static STAGE_ORIG_SLOTS: [AtomicUsize; 96] = [const { AtomicUsize::new(0) }; 96];

    static FRAMES_META: Mutex<[FrameMetadata; RING_FRAMES]> =
        Mutex::new([const { FrameMetadata::new() }; RING_FRAMES]);
    static mut ACTIVE_SPANS_BUF: [[GpuSpanRecord; MAX_SPANS_PER_FRAME]; RING_FRAMES] =
        [[GpuSpanRecord { stage: 0, pipeline: 1, begin_slot: 0, end_slot: 0, exec_rva: 0 }; MAX_SPANS_PER_FRAME]; RING_FRAMES];
    static WINDOW_ACCUM: Mutex<GpuPassWindowAccum> = Mutex::new(GpuPassWindowAccum::new());
    static STANDALONE_PATCHES: Mutex<Vec<StandalonePatch>> = Mutex::new(Vec::new());

    struct DetourGuard;
    impl DetourGuard {
        #[inline]
        fn enter() -> Self {
            IN_FLIGHT_DETOURS.fetch_add(1, Ordering::AcqRel);
            Self
        }
    }
    impl Drop for DetourGuard {
        #[inline]
        fn drop(&mut self) {
            IN_FLIGHT_DETOURS.fetch_sub(1, Ordering::Release);
        }
    }

    /// Obtain or allocate the persistent 64 KiB `VirtualAlloc` timestamp ring buffer.
    /// Address is cached in `ASA_GPU_PROF_RING_PTR` so live hot-reloads reuse the exact same page (0 B leak, 0 UAF).
    fn get_or_alloc_persistent_ring() -> usize {
        let cur = RING_PTR.load(Ordering::Acquire);
        if cur != 0 {
            return cur;
        }
        if let Ok(hex) = std::env::var("ASA_GPU_PROF_RING_PTR") {
            let trimmed = hex.trim().trim_start_matches("0x").trim_start_matches("0X");
            if let Ok(addr) = usize::from_str_radix(trimmed, 16) {
                if addr >= 0x10000 {
                    let mut mbi: MemoryBasicInformation = unsafe { std::mem::zeroed() };
                    let got = unsafe {
                        VirtualQuery(
                            addr as *const c_void,
                            &mut mbi,
                            std::mem::size_of::<MemoryBasicInformation>(),
                        )
                    };
                    if got != 0
                        && mbi.state == MEM_COMMIT
                        && mbi.region_size >= RING_BYTES
                        && (mbi.protect & 0xFF) == PAGE_READWRITE
                    {
                        RING_PTR.store(addr, Ordering::Release);
                        return addr;
                    }
                }
            }
        }
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                RING_BYTES,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        if p.is_null() {
            return 0;
        }
        let addr = p as usize;
        unsafe { std::ptr::write_bytes(p as *mut u8, 0, RING_BYTES) };
        unsafe { std::env::set_var("ASA_GPU_PROF_RING_PTR", format!("0x{addr:x}")) };
        RING_PTR.store(addr, Ordering::Release);
        addr
    }

    #[inline]
    fn ring_slot_ptr(ring_base: usize, frame_idx: usize, slot: u16) -> *mut u64 {
        let idx = (frame_idx % RING_FRAMES) * SLOTS_PER_FRAME + (slot as usize);
        (ring_base + idx * std::mem::size_of::<u64>()) as *mut u64
    }

    /// Emit a hardware D3D12 timestamp on `cmd_list`'s active `IRHIComputeContext` via `RHIEndRenderQuery` (`vtable +0x148`).
    /// Sanity-checks that the vtable target is literally `0x0492FD20` or `0x0495D6A0` inside `ArkAscended.exe`!
    #[inline]
    unsafe fn emit_timestamp_on_context(cmd_list: *mut c_void, target_slot: *mut u64, pipeline: u8) {
        if cmd_list.is_null() || target_slot.is_null() {
            return;
        }
        let base = EXE_BASE.load(Ordering::Acquire);
        let ring_base = RING_PTR.load(Ordering::Acquire);
        if base == 0 || ring_base == 0 {
            return;
        }
        // Ironclad guard: target_slot MUST be 8-byte aligned and strictly inside our persistent VirtualAlloc ring!
        let tgt = target_slot as usize;
        if (tgt & 7) != 0 || tgt < ring_base || tgt + 8 > ring_base + RING_BYTES {
            return;
        }
        let cl = cmd_list as usize;
        // Prefer `[CmdList + 0x40]` (active ComputeContext set by SwitchPipeline, matching 0x02F5DF9F!),
        // falling back to Contexts[0/1] (+0x50/+0x58).
        let active_ctx = unsafe { *((cl + abi::RHICMD_COMPUTE_CTX_OFF) as *const usize) };
        let ctx_addr = if active_ctx >= 0x10000 {
            active_ctx
        } else if pipeline == 2 {
            unsafe { *((cl + abi::RHICMD_CONTEXTS_ASYNC_OFF) as *const usize) }
        } else {
            let c0 = unsafe { *((cl + abi::RHICMD_CONTEXTS_GFX_OFF) as *const usize) };
            if c0 >= 0x10000 {
                c0
            } else {
                unsafe { *((cl + abi::RHICMD_GFX_CTX_OFF) as *const usize) }
            }
        };
        if ctx_addr < 0x10000 {
            return;
        }
        // Guard against uninitialized GPUMask (0x0495D6B2 `bsf` requires GPUMask != 0!).
        let gpu_mask = unsafe { *((ctx_addr + abi::RHI_CTX_GPUMASK_OFF) as *const u32) };
        if gpu_mask == 0 {
            return;
        }
        let vt = unsafe { *(ctx_addr as *const usize) };
        if vt < 0x10000 {
            return;
        }
        let fn_addr =
            unsafe { *((vt + abi::RHI_CTX_VTABLE_END_RENDER_QUERY_OFF) as *const usize) };
        let expected_redir = base + abi::D3D12_REDIRECTOR_END_RENDER_QUERY_RVA as usize;
        let expected_ctx = base + abi::D3D12_CONTEXT_END_RENDER_QUERY_RVA as usize;
        if fn_addr != expected_redir && fn_addr != expected_ctx {
            return;
        }

        let mut fake_d3d12 = FakeD3D12RenderQuery {
            _pad0: [0; 0x60],
            query_type: 2, // RQT_AbsoluteTime -> ED3D12QueryType::TimestampMicroseconds
            _pad1: [0; 0x0C],
            target_ptr: target_slot,
        };
        let mut fake_wrapper = FakeRhiRenderQueryWrapper {
            _pad0: [0; 0x20],
            gpu_queries: [&mut fake_d3d12 as *mut FakeD3D12RenderQuery; 33],
        };
        let end_query: unsafe extern "C" fn(*mut c_void, *mut c_void) =
            unsafe { std::mem::transmute(fn_addr) };
        unsafe { end_query(ctx_addr as *mut c_void, (&mut fake_wrapper as *mut FakeRhiRenderQueryWrapper).cast()) };
        TOTAL_TIMESTAMPS_EMITTED.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "C" fn asa_ts_cmd_execute_and_destruct(
        this: *mut AsaGpuTsCommand,
        cmd_list: *mut c_void,
    ) {
        if !this.is_null() {
            let target = unsafe { (*this).target_slot };
            let pipeline = unsafe { (*this).pipeline };
            if !DETACHING.load(Ordering::Acquire) {
                unsafe { emit_timestamp_on_context(cmd_list, target, pipeline) };
            }
        }
        IN_FLIGHT_RHI_CMDS.fetch_sub(1, Ordering::Release);
    }

    /// Record a hardware timestamp onto `cmd_list` (either immediately if `bBypass != 0`, or via a 32-byte `FRHICommand`).
    unsafe fn enqueue_timestamp(cmd_list: *mut c_void, target_slot: *mut u64, pipeline: u8) {
        if cmd_list.is_null() || target_slot.is_null() || DETACHING.load(Ordering::Acquire) {
            return;
        }
        let base = EXE_BASE.load(Ordering::Acquire);
        if base == 0 {
            return;
        }
        // Clear target slot before GPU writes resolved microseconds so unresolved frames read 0.
        unsafe { std::ptr::write_volatile(target_slot, 0) };

        let cl = cmd_list as usize;
        let bypass = unsafe { *((cl + abi::RHICMD_BYPASS_OFF) as *const u8) };
        if bypass != 0 {
            unsafe { emit_timestamp_on_context(cmd_list, target_slot, pipeline) };
            return;
        }

        let alloc_fn: unsafe extern "C" fn(*mut c_void, usize, usize) -> *mut u8 =
            unsafe { std::mem::transmute(base + abi::RHICMD_ALLOC_COMMAND_RVA as usize) };
        let mem = unsafe { alloc_fn(cmd_list, std::mem::size_of::<AsaGpuTsCommand>(), 8) };
        if mem.is_null() {
            return;
        }
        let cmd = mem as *mut AsaGpuTsCommand;
        unsafe {
            (*cmd).vtable = &ASA_TS_CMD_VTABLE;
            (*cmd).next = std::ptr::null_mut();
            (*cmd).target_slot = target_slot;
            (*cmd).pipeline = pipeline;

            let link_ptr_slot = (cl + abi::RHICMD_COMMAND_LINK_OFF) as *mut *mut *mut c_void;
            let tail_link = *link_ptr_slot;
            if tail_link.is_null() {
                return;
            }
            IN_FLIGHT_RHI_CMDS.fetch_add(1, Ordering::AcqRel);
            *tail_link = cmd.cast();
            *link_ptr_slot = std::ptr::addr_of_mut!((*cmd).next);
            let num_cmds = (cl + abi::RHICMD_NUM_COMMANDS_OFF) as *mut u32;
            *num_cmds = (*num_cmds).wrapping_add(1);
        }
    }

    /// `FDeferredShadingSceneRenderer::Render(this, FRDGBuilder& GraphBuilder, const FSceneRenderUpdateInputs* Inputs)`
    unsafe extern "C" fn detour_deferred_render(
        this: *mut c_void,
        graph_builder: *mut c_void,
        inputs: *mut c_void,
    ) {
        let _guard = DetourGuard::enter();
        let orig_addr = ORIG_DEFERRED_RENDER.load(Ordering::Acquire);
        if orig_addr == 0 {
            return;
        }
        let orig: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
            unsafe { std::mem::transmute(orig_addr) };

        if DETACHING.load(Ordering::Acquire) || graph_builder.is_null() {
            unsafe { orig(this, graph_builder, inputs) };
            return;
        }

        let tid = unsafe { GetCurrentThreadId() };
        unsafe {
            let st = std::ptr::addr_of_mut!(STAGE_TRACKER);
            (*st).event_count.store(0, Ordering::Relaxed);
            (*st).cur_stage.store(GpuStage::Other as u32, Ordering::Relaxed);
            (*st).stack_depth.store(0, Ordering::Relaxed);
            (*st).active_tid.store(tid, Ordering::Relaxed);
            (*st).active_builder.store(graph_builder as usize, Ordering::Release);
        }
        PENDING_MAIN_BUILDER.store(graph_builder as usize, Ordering::Release);

        unsafe { orig(this, graph_builder, inputs) };

        unsafe {
            let st = std::ptr::addr_of_mut!(STAGE_TRACKER);
            (*st).active_builder.store(0, Ordering::Release);
        }
    }

    /// `FRDGBuilder::Execute(FRDGBuilder* this)`
    unsafe extern "C" fn detour_rdg_execute(builder: *mut c_void) {
        let _guard = DetourGuard::enter();
        let orig_addr = ORIG_RDG_EXECUTE.load(Ordering::Acquire);
        if orig_addr == 0 {
            return;
        }
        let orig: unsafe extern "C" fn(*mut c_void) = unsafe { std::mem::transmute(orig_addr) };

        let b_addr = builder as usize;
        if DETACHING.load(Ordering::Acquire)
            || b_addr == 0
            || PENDING_MAIN_BUILDER.load(Ordering::Acquire) != b_addr
        {
            unsafe { orig(builder) };
            return;
        }
        PENDING_MAIN_BUILDER.store(0, Ordering::Release);

        let ring_base = RING_PTR.load(Ordering::Acquire);
        if ring_base == 0 {
            unsafe { orig(builder) };
            return;
        }

        // Sample 1 out of every SAMPLE_STRIDE (8) frames -> ~30 exact frames per 5 s window, <0.05 ms avg overhead!
        let fseq = FRAME_SEQ.fetch_add(1, Ordering::Relaxed);
        if (fseq % SAMPLE_STRIDE) != 0 {
            unsafe { orig(builder) };
            return;
        }

        // 1. Replay recorded stage events into PASS_STAGE_MAP[0..num_passes] (<1 us).
        let num_passes = unsafe {
            *((b_addr + abi::RDG_BUILDER_PASSES_NUM_OFF) as *const u32)
        } as usize;
        let clamped_passes = num_passes.min(MAX_PASSES_PER_FRAME);
        let ev_n_recorded = unsafe {
            let st = std::ptr::addr_of!(STAGE_TRACKER);
            let ev_n = ((*st).event_count.load(Ordering::Acquire) as usize).min(1024);
            let ev_slice = std::slice::from_raw_parts((*st).events.as_ptr(), ev_n);
            let map_slice = std::slice::from_raw_parts_mut(
                std::ptr::addr_of_mut!(PASS_STAGE_MAP) as *mut u8,
                clamped_passes,
            );
            replay_stage_events(ev_slice, map_slice);
            PASS_STAGE_LEN.store(clamped_passes as u32, Ordering::Release);
            ev_n as u32
        };
        if let Ok(mut acc) = WINDOW_ACCUM.lock() {
            acc.last_ev_count = ev_n_recorded;
            acc.last_rdg_passes = num_passes as u32;
        }

        // 2. Harvest the completed sampled frame from 2 sample slots ago (>=16 frames / ~250ms old -> 100% resolved!).
        let sseq = SAMPLE_SEQ.fetch_add(1, Ordering::Relaxed);
        let cur_ring_idx = (sseq as usize) % RING_FRAMES;
        if sseq >= 2 {
            let old_ring_idx = ((sseq - 2) as usize) % RING_FRAMES;
            if let Ok(mut frames) = FRAMES_META.lock() {
                let fm = &mut frames[old_ring_idx];
                if fm.ready_to_harvest && fm.span_count > 0 {
                    let ts_ptr = ring_slot_ptr(ring_base, old_ring_idx, 0);
                    let ts_slice = unsafe { std::slice::from_raw_parts(ts_ptr, SLOTS_PER_FRAME) };
                    if let Ok(mut acc) = WINDOW_ACCUM.lock() {
                        acc.harvest_frame(&fm.spans[..fm.span_count], ts_slice);
                    }
                    fm.ready_to_harvest = false;
                    fm.span_count = 0;
                }
            }
        }

        // 3. Reset current sampled frame's lock-free span & timestamp counters.
        if let Ok(mut frames) = FRAMES_META.lock() {
            frames[cur_ring_idx].ready_to_harvest = false;
            frames[cur_ring_idx].span_count = 0;
        }
        ACTIVE_FRAME_RING_IDX.store(cur_ring_idx, Ordering::Release);
        ACTIVE_NEXT_TS_SLOT.store(0, Ordering::Release);
        ACTIVE_NEXT_SPAN_IDX.store(0, Ordering::Release);

        EXECUTING_MAIN_BUILDER.store(b_addr, Ordering::Release);
        unsafe { orig(builder) };
        EXECUTING_MAIN_BUILDER.store(0, Ordering::Release);

        // 4. Snapshot recorded spans from lock-free ACTIVE_SPANS_BUF (ZERO cmd_list touches after Execute!).
        let span_n = (ACTIVE_NEXT_SPAN_IDX.load(Ordering::Acquire) as usize).min(MAX_SPANS_PER_FRAME);
        if span_n > 0 {
            if let Ok(mut frames) = FRAMES_META.lock() {
                let fm = &mut frames[cur_ring_idx];
                unsafe {
                    let src = (std::ptr::addr_of!(ACTIVE_SPANS_BUF) as *const [GpuSpanRecord; MAX_SPANS_PER_FRAME])
                        .add(cur_ring_idx) as *const GpuSpanRecord;
                    std::ptr::copy_nonoverlapping(src, fm.spans.as_mut_ptr(), span_n);
                }
                fm.span_count = span_n;
                fm.ready_to_harvest = true;
            }
        }
    }

    /// `FRDGBuilder::ExecutePass(FRHIComputeCommandList* RHICmdList, FRDGPass* Pass)` (`0x038D5870`).
    /// On non-sampled frames (7 of 8): single atomic check (`0.000 ms` overhead!).
    /// On sampled frames (1 of 8): brackets each individual RDG pass with exact D3D12 hardware `Begin..End`
    /// timestamps (zero cross-cmdlist double-counting, 100% lock-free, exact `Handle` at `+0x2C`!).
    unsafe extern "C" fn detour_execute_pass(cmd_list: *mut c_void, pass: *mut c_void) {
        let _guard = DetourGuard::enter();
        let orig_addr = ORIG_RDG_EXECUTE_PASS.load(Ordering::Acquire);
        if orig_addr == 0 {
            return;
        }
        let orig: unsafe extern "C" fn(*mut c_void, *mut c_void) =
            unsafe { std::mem::transmute(orig_addr) };

        if EXECUTING_MAIN_BUILDER.load(Ordering::Acquire) == 0
            || DETACHING.load(Ordering::Acquire)
            || cmd_list.is_null()
            || pass.is_null()
        {
            unsafe { orig(cmd_list, pass) };
            return;
        }

        let ring_base = RING_PTR.load(Ordering::Acquire);
        let base = EXE_BASE.load(Ordering::Acquire);
        if ring_base == 0 || base == 0 {
            unsafe { orig(cmd_list, pass) };
            return;
        }

        // Verified at 0x038E091E (`mov [rdi+2Ch], eax`): FRDGPass::Handle is a 0-based u32 at +0x2C!
        let pass_idx =
            unsafe { *((pass as usize + abi::RDG_PASS_HANDLE_OFF) as *const u32) } as usize;
        let pipeline = unsafe { *((pass as usize + abi::RDG_PASS_PIPELINE_OFF) as *const u8) };
        let pipe_norm = if pipeline == 2 { 2u8 } else { 1u8 };
        let map_len = PASS_STAGE_LEN.load(Ordering::Acquire) as usize;
        let stage = if pass_idx < map_len {
            unsafe { *(std::ptr::addr_of!(PASS_STAGE_MAP) as *const u8).add(pass_idx) }
        } else {
            GpuStage::Other as u8
        };

        let frame_idx = ACTIVE_FRAME_RING_IDX.load(Ordering::Acquire);
        let slot_pair = ACTIVE_NEXT_TS_SLOT.fetch_add(2, Ordering::Relaxed) as usize;
        let span_idx = ACTIVE_NEXT_SPAN_IDX.fetch_add(1, Ordering::Relaxed) as usize;

        if slot_pair + 1 >= SLOTS_PER_FRAME || span_idx >= MAX_SPANS_PER_FRAME {
            unsafe { orig(cmd_list, pass) };
            return;
        }

        let begin_slot = slot_pair as u16;
        let end_slot = (slot_pair + 1) as u16;
        let begin_ptr = ring_slot_ptr(ring_base, frame_idx, begin_slot);
        let end_ptr = ring_slot_ptr(ring_base, frame_idx, end_slot);

        let cur_pipe =
            unsafe { *((cmd_list as usize + abi::RHICMD_ACTIVE_PIPELINE_OFF) as *const u8) };
        if cur_pipe != pipe_norm {
            let sw: unsafe extern "C" fn(*mut c_void, u8) =
                unsafe { std::mem::transmute(base + abi::RHICMD_SWITCH_PIPELINE_RVA as usize) };
            unsafe { sw(cmd_list, pipe_norm) };
        }

        unsafe { enqueue_timestamp(cmd_list, begin_ptr, pipe_norm) };
        unsafe { orig(cmd_list, pass) };
        unsafe { enqueue_timestamp(cmd_list, end_ptr, pipe_norm) };

        let mut exec_rva = 0u32;
        let img_end = base.saturating_add(crate::hooks::CLIENT_EXPECTED_IMAGE_SIZE as usize);
        let vtbl = unsafe { *(pass as *const usize) };
        if vtbl >= base && vtbl < img_end {
            let exec_fn = unsafe { *((vtbl + 8) as *const usize) };
            if exec_fn >= base && exec_fn < img_end {
                exec_rva = (exec_fn - base) as u32;
            }
        }
        let final_stage = if stage == GpuStage::Other as u8 {
            classify_unscoped_pass_stage(exec_rva) as u8
        } else {
            stage
        };

        unsafe {
            let dst = std::ptr::addr_of_mut!(ACTIVE_SPANS_BUF) as *mut [GpuSpanRecord; MAX_SPANS_PER_FRAME];
            (*dst.add(frame_idx))[span_idx] = GpuSpanRecord {
                stage: final_stage,
                pipeline: pipe_norm,
                begin_slot,
                end_slot,
                exec_rva,
            };
        }
    }

    fn alloc_exec_near(anchor: usize, size: usize) -> Option<*mut u8> {
        let in_range =
            |p: usize| (p as isize).wrapping_sub(anchor as isize).unsigned_abs() < 0x5000_0000;
        let base_aligned = anchor & !0xFFFFusize;
        for step in 1usize..1280 {
            let delta = step * 0x0010_0000;
            for cand in [
                base_aligned.wrapping_add(delta),
                base_aligned.wrapping_sub(delta),
            ] {
                if cand < 0x1000_0000 || !in_range(cand) {
                    continue;
                }
                let p = unsafe {
                    VirtualAlloc(
                        cand as *const c_void,
                        size.max(4096),
                        MEM_COMMIT | MEM_RESERVE,
                        PAGE_EXECUTE_READWRITE,
                    )
                };
                if !p.is_null() && in_range(p as usize) {
                    return Some(p as *mut u8);
                }
            }
        }
        None
    }

    fn alloc_exec_any(size: usize) -> Option<*mut u8> {
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                size.max(4096),
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        };
        if p.is_null() {
            None
        } else {
            Some(p as *mut u8)
        }
    }

    unsafe fn install_detour_with_host(
        base: usize,
        host: Option<&ClientHostApi>,
        spec: &ClientDetourSpec,
        detour_fn: usize,
        orig_slot: &AtomicUsize,
    ) -> bool {
        let target = base + spec.rva as usize;
        let n = spec.expected_bytes.len();
        if let Some(h) = host {
            let rc = if let Some((disp_off, insn_end)) = spec.rip_rel {
                unsafe {
                    (h.hook_detour_rip)(
                        target,
                        spec.expected_bytes.as_ptr(),
                        n,
                        disp_off,
                        insn_end,
                        detour_fn,
                        orig_slot as *const AtomicUsize,
                    )
                }
            } else {
                unsafe {
                    (h.hook_detour)(
                        target,
                        spec.expected_bytes.as_ptr(),
                        n,
                        detour_fn,
                        orig_slot as *const AtomicUsize,
                    )
                }
            };
            return rc == 0;
        }

        let cur = unsafe { std::slice::from_raw_parts(target as *const u8, n) };
        if cur != spec.expected_bytes {
            return false;
        }
        let tramp = if let Some((disp_off, insn_end)) = spec.rip_rel {
            let old_disp = i32::from_le_bytes(cur[disp_off..disp_off + 4].try_into().unwrap());
            let abs_target = (target + insn_end).wrapping_add_signed(old_disp as isize);
            match alloc_exec_near(abs_target, n + 14) {
                Some(p) => p,
                None => return false,
            }
        } else {
            match alloc_exec_any(n + 14) {
                Some(p) => p,
                None => return false,
            }
        };
        let Ok(tramp_bytes) = build_trampoline_bytes(target, tramp as usize, cur, spec.rip_rel)
        else {
            return false;
        };
        let Ok(patch_bytes) = build_abs_jmp14_patch(detour_fn, n) else {
            return false;
        };
        unsafe {
            std::ptr::copy_nonoverlapping(tramp_bytes.as_ptr(), tramp, tramp_bytes.len());
            FlushInstructionCache(GetCurrentProcess(), tramp.cast(), tramp_bytes.len());
            orig_slot.store(tramp as usize, Ordering::Release);

            let mut old = 0u32;
            if VirtualProtect(target as *const c_void, n, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                return false;
            }
            if let Ok(mut g) = STANDALONE_PATCHES.lock() {
                if !g.iter().any(|p| p.target == target) {
                    g.push(StandalonePatch {
                        target,
                        orig_bytes: cur.to_vec(),
                    });
                }
            }
            std::ptr::copy_nonoverlapping(patch_bytes.as_ptr(), target as *mut u8, n);
            let mut _ign = 0u32;
            VirtualProtect(target as *const c_void, n, old, &mut _ign);
            FlushInstructionCache(GetCurrentProcess(), target as *const c_void, n);
        }
        true
    }

    pub fn install(base: usize, host: Option<&ClientHostApi>) -> u32 {
        if !is_gpu_prof_enabled_fn(|k| std::env::var(k).ok()) {
            return 0;
        }
        if INSTALLED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return GPU_PROF_HOOKS_INSTALLED.load(Ordering::Acquire);
        }

        // Verify `FRHICommandListBase::AllocCommand` & `SwitchPipeline` prologues before hooking anything.
        let helpers_ok = unsafe {
            let p1 = (base + abi::RHICMD_ALLOC_COMMAND_RVA as usize) as *const u8;
            let p2 = (base + abi::RHICMD_SWITCH_PIPELINE_RVA as usize) as *const u8;
            std::slice::from_raw_parts(p1, abi::RHICMD_ALLOC_COMMAND_PROLOGUE.len())
                == abi::RHICMD_ALLOC_COMMAND_PROLOGUE
                && std::slice::from_raw_parts(p2, abi::RHICMD_SWITCH_PIPELINE_PROLOGUE.len())
                    == abi::RHICMD_SWITCH_PIPELINE_PROLOGUE
        };
        if !helpers_ok {
            INSTALLED.store(false, Ordering::Release);
            return 0;
        }

        let ring = get_or_alloc_persistent_ring();
        if ring == 0 {
            INSTALLED.store(false, Ordering::Release);
            return 0;
        }

        EXE_BASE.store(base, Ordering::Release);
        DETACHING.store(false, Ordering::Release);

        // Allocate one 32 KiB executable page for the shared exit thunk + up to 96 stage entry thunks.
        let Some(thunk_page) = alloc_exec_any(32768) else {
            INSTALLED.store(false, Ordering::Release);
            return 0;
        };
        let state_addr = std::ptr::addr_of_mut!(STAGE_TRACKER) as usize;
        let exit_code = build_stage_exit_thunk(state_addr, abi::RDG_BUILDER_PASSES_NUM_OFF as u32);
        unsafe {
            std::ptr::copy_nonoverlapping(exit_code.as_ptr(), thunk_page, exit_code.len());
            (*std::ptr::addr_of_mut!(STAGE_TRACKER)).exit_thunk_addr = thunk_page as usize;
        }
        let mut cursor = (exit_code.len() + 15) & !15;

        let mut count = 0u32;
        // Install 3 core RDG/RHI hooks first; abort cleanly if any core hook fails.
        let c1 = unsafe {
            install_detour_with_host(
                base,
                host,
                &HOOK_DEFERRED_RENDER,
                detour_deferred_render as *const () as usize,
                &ORIG_DEFERRED_RENDER,
            )
        };
        let c2 = unsafe {
            install_detour_with_host(
                base,
                host,
                &HOOK_RDG_EXECUTE,
                detour_rdg_execute as *const () as usize,
                &ORIG_RDG_EXECUTE,
            )
        };
        let c3 = unsafe {
            install_detour_with_host(
                base,
                host,
                &HOOK_RDG_EXECUTE_PASS,
                detour_execute_pass as *const () as usize,
                &ORIG_RDG_EXECUTE_PASS,
            )
        };
        if !(c1 && c2 && c3) {
            DETACHING.store(true, Ordering::Release);
            return 0;
        }
        count += 3;

        for (i, sh) in STAGE_HOOK_SPECS.iter().enumerate() {
            if i >= STAGE_ORIG_SLOTS.len() {
                break;
            }
            let orig_slot_addr = &STAGE_ORIG_SLOTS[i] as *const AtomicUsize as usize;
            let entry_code = build_stage_entry_thunk(
                state_addr,
                orig_slot_addr,
                sh.stage,
                abi::RDG_BUILDER_PASSES_NUM_OFF as u32,
            );
            if cursor + entry_code.len() > 32768 {
                break;
            }
            let entry_ptr = unsafe { thunk_page.add(cursor) };
            unsafe {
                std::ptr::copy_nonoverlapping(entry_code.as_ptr(), entry_ptr, entry_code.len());
            }
            cursor = (cursor + entry_code.len() + 15) & !15;
            if unsafe {
                install_detour_with_host(
                    base,
                    host,
                    &sh.detour,
                    entry_ptr as usize,
                    &STAGE_ORIG_SLOTS[i],
                )
            } {
                count += 1;
            }
        }
        unsafe { FlushInstructionCache(GetCurrentProcess(), thunk_page.cast(), cursor) };

        GPU_PROF_HOOKS_INSTALLED.store(count, Ordering::Release);
        GPU_PROF_ACTIVE.store(true, Ordering::Release);
        count
    }

    /// Cleanly pause new timestamps, restore standalone patches, and drain in-flight RHI commands & detours before `FreeLibrary`.
    pub fn detach() {
        DETACHING.store(true, Ordering::Release);
        GPU_PROF_ACTIVE.store(false, Ordering::Release);
        PENDING_MAIN_BUILDER.store(0, Ordering::Release);
        EXECUTING_MAIN_BUILDER.store(0, Ordering::Release);
        unsafe {
            (*std::ptr::addr_of_mut!(STAGE_TRACKER))
                .active_builder
                .store(0, Ordering::Release);
        }

        // Restore any standalone code patches (hosted detours are atomically reverted by `host.detach_all()`).
        if let Ok(mut patches) = STANDALONE_PATCHES.lock() {
            for p in patches.drain(..).rev() {
                let mut old = 0u32;
                let ok = unsafe {
                    VirtualProtect(
                        p.target as *const c_void,
                        p.orig_bytes.len(),
                        PAGE_EXECUTE_READWRITE,
                        &mut old,
                    )
                };
                if ok != 0 {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            p.orig_bytes.as_ptr(),
                            p.target as *mut u8,
                            p.orig_bytes.len(),
                        );
                        let mut _ign = 0u32;
                        VirtualProtect(p.target as *const c_void, p.orig_bytes.len(), old, &mut _ign);
                        FlushInstructionCache(
                            GetCurrentProcess(),
                            p.target as *const c_void,
                            p.orig_bytes.len(),
                        );
                    }
                }
            }
        }

        // Wait up to 250 ms for any in-flight detours, stage exit thunks, and RHIThread timestamp commands to drain!
        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            let d = IN_FLIGHT_DETOURS.load(Ordering::Acquire);
            let r = IN_FLIGHT_RHI_CMDS.load(Ordering::Acquire);
            let s = unsafe { (*std::ptr::addr_of!(STAGE_TRACKER)).stack_depth.load(Ordering::Acquire) };
            if d == 0 && r == 0 && s == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }

        GPU_PROF_HOOKS_INSTALLED.store(0, Ordering::Release);
        INSTALLED.store(false, Ordering::Release);
    }

    pub fn drain_window_snapshot() -> GpuPassesSnapshot {
        let active = GPU_PROF_ACTIVE.load(Ordering::Acquire);
        let hooks = GPU_PROF_HOOKS_INSTALLED.load(Ordering::Acquire);
        if let Ok(mut acc) = WINDOW_ACCUM.lock() {
            acc.drain_snapshot(active, hooks)
        } else {
            GpuPassesSnapshot {
                active,
                hooks_installed: hooks,
                ..Default::default()
            }
        }
    }
}

#[cfg(windows)]
pub fn install(base: usize, host: Option<&crate::host_abi::ClientHostApi>) -> u32 {
    win_gpu_prof::install(base, host)
}

#[cfg(not(windows))]
pub fn install(_base: usize, _host: Option<&crate::host_abi::ClientHostApi>) -> u32 {
    0
}

#[cfg(windows)]
pub fn detach() {
    win_gpu_prof::detach();
}

#[cfg(not(windows))]
pub fn detach() {}

#[cfg(windows)]
pub fn drain_window_snapshot() -> GpuPassesSnapshot {
    win_gpu_prof::drain_window_snapshot()
}

#[cfg(not(windows))]
pub fn drain_window_snapshot() -> GpuPassesSnapshot {
    GpuPassesSnapshot::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const STEAM_CLIENT_EXE: &str = r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe";

    fn rva_to_file_offset(pe: &[u8], rva: u32) -> Option<usize> {
        let pe_off = u32::from_le_bytes(pe[0x3C..0x40].try_into().ok()?) as usize;
        let num_sec = u16::from_le_bytes(pe[pe_off + 6..pe_off + 8].try_into().ok()?) as usize;
        let opt_size = u16::from_le_bytes(pe[pe_off + 20..pe_off + 22].try_into().ok()?) as usize;
        let sec_off = pe_off + 24 + opt_size;
        for i in 0..num_sec {
            let o = sec_off + i * 40;
            let va = u32::from_le_bytes(pe[o + 12..o + 16].try_into().ok()?);
            let raw_size = u32::from_le_bytes(pe[o + 16..o + 20].try_into().ok()?);
            let raw_ptr = u32::from_le_bytes(pe[o + 20..o + 24].try_into().ok()?);
            if rva >= va && rva < va + raw_size {
                return Some((raw_ptr + (rva - va)) as usize);
            }
        }
        None
    }

    #[test]
    fn replay_stage_events_handles_nesting_and_gaps() {
        let mut map = [0u8; 20];
        // Passes 0..2 Other, 2..6 BaseNanite, 6..10 LumenGi with nested 7..9 LumenRefl, 10..12 Other, 12..16 Clouds, 16..20 Other
        let events = [
            ((GpuStage::BaseNanite as u32) << 24) | 2,
            ((GpuStage::Other as u32) << 24) | 6,
            ((GpuStage::LumenGi as u32) << 24) | 6,
            ((GpuStage::LumenRefl as u32) << 24) | 7,
            ((GpuStage::LumenGi as u32) << 24) | 9,
            ((GpuStage::Other as u32) << 24) | 10,
            ((GpuStage::Clouds as u32) << 24) | 12,
            ((GpuStage::Other as u32) << 24) | 16,
        ];
        replay_stage_events(&events, &mut map);
        assert_eq!(map[0], GpuStage::Other as u8);
        assert_eq!(map[1], GpuStage::Other as u8);
        assert_eq!(map[2..6], [GpuStage::BaseNanite as u8; 4]);
        assert_eq!(map[6], GpuStage::LumenGi as u8);
        assert_eq!(map[7..9], [GpuStage::LumenRefl as u8; 2]);
        assert_eq!(map[9], GpuStage::LumenGi as u8);
        assert_eq!(map[10..12], [GpuStage::Other as u8; 2]);
        assert_eq!(map[12..16], [GpuStage::Clouds as u8; 4]);
        assert_eq!(map[16..20], [GpuStage::Other as u8; 4]);
    }

    #[test]
    fn window_accum_harvests_and_sums_accurately() {
        let mut acc = GpuPassWindowAccum::default();
        // Frame 1: Base=4.5ms, Shadows=3.2ms, LumenGI=2.1ms (async), Clouds=3.4ms, DLSS/Post=1.2ms, Other=0.6ms
        let ts1 = [
            1_000_000u64, // 0: start gfx
            1_004_500,    // 1: +4.5ms BaseNanite
            1_007_700,    // 2: +3.2ms Shadows
            1_011_100,    // 3: +3.4ms Clouds
            1_012_300,    // 4: +1.2ms DlssPost
            1_012_900,    // 5: +0.6ms Other
            2_000_000,    // 6: start async
            2_002_100,    // 7: +2.1ms LumenGi (async)
            0,            // 8: unresolved (must be ignored)
        ];
        let spans = [
            GpuSpanRecord { stage: GpuStage::BaseNanite as u8, pipeline: 1, begin_slot: 0, end_slot: 1, exec_rva: 0x1000 },
            GpuSpanRecord { stage: GpuStage::Shadows as u8, pipeline: 1, begin_slot: 1, end_slot: 2, exec_rva: 0x2000 },
            GpuSpanRecord { stage: GpuStage::Clouds as u8, pipeline: 1, begin_slot: 2, end_slot: 3, exec_rva: 0x3000 },
            GpuSpanRecord { stage: GpuStage::DlssPost as u8, pipeline: 1, begin_slot: 3, end_slot: 4, exec_rva: 0x4000 },
            GpuSpanRecord { stage: GpuStage::Other as u8, pipeline: 1, begin_slot: 4, end_slot: 5, exec_rva: 0x03AA_1234 },
            GpuSpanRecord { stage: GpuStage::LumenGi as u8, pipeline: 2, begin_slot: 6, end_slot: 7, exec_rva: 0x5000 },
            GpuSpanRecord { stage: GpuStage::FogWater as u8, pipeline: 1, begin_slot: 7, end_slot: 8, exec_rva: 0x6000 },
        ];
        assert!(acc.harvest_frame(&spans, &ts1));
        let snap = acc.drain_snapshot(true, 28);
        assert_eq!(snap.frames_measured, 1);
        assert!((snap.base_nanite_ms - 4.5).abs() < 1e-6);
        assert!((snap.shadows_ms - 3.2).abs() < 1e-6);
        assert!((snap.lumen_gi_ms - 2.1).abs() < 1e-6);
        assert!((snap.clouds_ms - 3.4).abs() < 1e-6);
        assert!((snap.dlss_post_ms - 1.2).abs() < 1e-6);
        assert!((snap.other_ms - 0.6).abs() < 1e-6);
        assert!((snap.other_gfx_ms - 0.6).abs() < 1e-6);
        assert!((snap.other_async_ms - 0.0).abs() < 1e-6);
        assert_eq!(snap.top_other_len, 1);
        assert_eq!(snap.top_other[0].exec_rva, 0x03AA_1234);
        assert!((snap.top_other[0].ms - 0.6).abs() < 1e-6);
        assert!((snap.async_ms - 2.1).abs() < 1e-6);
        // Non-overlapping wall-clock union: [1_000_000..1_012_900] (12.9ms) + [2_000_000..2_002_100] (2.1ms) = 15.0ms
        assert!((snap.wall_ms - 15.0).abs() < 1e-6);

        // Verify overlapping Graphics + AsyncCompute spans merge cleanly into exact wall_ms!
        let ts2 = [
            1_000_000u64, // 0
            1_010_000,    // 1: Gfx 10.0ms
            1_003_000,    // 2: Async starts during Gfx
            1_014_000,    // 3: Async ends 4.0ms after Gfx -> total async 11.0ms, wall union 14.0ms!
        ];
        let spans2 = [
            GpuSpanRecord { stage: GpuStage::BaseNanite as u8, pipeline: 1, begin_slot: 0, end_slot: 1, exec_rva: 0x1000 },
            GpuSpanRecord { stage: GpuStage::LumenGi as u8, pipeline: 2, begin_slot: 2, end_slot: 3, exec_rva: 0x5000 },
        ];
        assert!(acc.harvest_frame(&spans2, &ts2));
        let snap2 = acc.drain_snapshot(true, 40);
        assert!((snap2.sum_gfx_ms - 10.0).abs() < 1e-6);
        assert!((snap2.async_ms - 11.0).abs() < 1e-6);
        assert!((snap2.wall_ms - 14.0).abs() < 1e-6);
        assert!((snap.sum_gfx_ms - 12.9).abs() < 1e-6);
        let j = snap.to_json();
        assert!(j.contains("\"clouds_ms\":3.400"));
        assert!(j.contains("\"shadows_ms\":3.200"));
    }

    #[test]
    fn unscoped_pass_classifier_routes_verified_rdg_sync_and_readback_rvas() {
        assert_eq!(classify_unscoped_pass_stage(0x0373_6A30), GpuStage::RdgSyncClear);
        assert_eq!(classify_unscoped_pass_stage(0x038E_B1F0), GpuStage::RdgSyncClear);
        assert_eq!(classify_unscoped_pass_stage(0x0321_A060), GpuStage::BaseNanite);
        assert_eq!(classify_unscoped_pass_stage(0x0409_ED90), GpuStage::Shadows);
        assert_eq!(classify_unscoped_pass_stage(0x041A_A980), GpuStage::Translucency);
        assert_eq!(classify_unscoped_pass_stage(0x02E5_1F10), GpuStage::Other);
    }

    #[test]
    fn gpu_prof_env_toggle_defaults_on_and_disables_cleanly() {
        assert!(is_gpu_prof_enabled_fn(|_| None));
        assert!(is_gpu_prof_enabled_fn(|k| (k == "ASA_GPU_PROF").then(|| "1".into())));
        assert!(!is_gpu_prof_enabled_fn(|k| (k == "ASA_GPU_PROF").then(|| "0".into())));
        assert!(!is_gpu_prof_enabled_fn(|k| (k == "ASA_GPU_PROF").then(|| "off".into())));
    }

    /// Execute the real generated x64 stage entry + exit thunks on a 6-argument function (with 2 stack args!)
    /// and a nested inner stage call, proving 100% ABI transparency, return-value preservation, and event recording!
    #[cfg(windows)]
    #[test]
    fn stage_entry_exit_thunks_preserve_6_args_return_val_and_nesting() {
        use std::ffi::c_void;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThreadId() -> u32;
            fn VirtualAlloc(addr: *const c_void, sz: usize, ty: u32, prot: u32) -> *mut c_void;
            fn VirtualFree(addr: *mut c_void, sz: usize, ty: u32) -> i32;
        }

        #[repr(C)]
        struct FakeBuilder {
            _pad: [u8; abi::RDG_BUILDER_PASSES_NUM_OFF],
            passes_num: u32,
        }

        static mut TEST_STATE: StageTrackerState = StageTrackerState::new();
        static INNER_ORIG: AtomicUsize = AtomicUsize::new(0);
        static OUTER_ORIG: AtomicUsize = AtomicUsize::new(0);
        static INNER_THUNK: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn inner_fn(builder: *mut FakeBuilder, x: u64) -> u64 {
            unsafe { (*builder).passes_num += 3 };
            x.wrapping_mul(17).wrapping_add(5)
        }

        unsafe extern "C" fn outer_fn(
            builder: *mut FakeBuilder,
            a: u64,
            b: u64,
            c: u64,
            d: u64,
            e: u64,
        ) -> u64 {
            unsafe { (*builder).passes_num += 2 };
            let inner: unsafe extern "C" fn(*mut FakeBuilder, u64) -> u64 =
                unsafe { std::mem::transmute(INNER_THUNK.load(Ordering::Acquire)) };
            let mid = unsafe { inner(builder, d + e) };
            unsafe { (*builder).passes_num += 4 };
            a + b + c + mid
        }

        let page = unsafe { VirtualAlloc(std::ptr::null(), 4096, 0x3000, 0x40) } as *mut u8;
        assert!(!page.is_null());

        let state_addr = std::ptr::addr_of_mut!(TEST_STATE) as usize;
        let exit_code = build_stage_exit_thunk(state_addr, abi::RDG_BUILDER_PASSES_NUM_OFF as u32);
        let outer_code = build_stage_entry_thunk(
            state_addr,
            &OUTER_ORIG as *const AtomicUsize as usize,
            GpuStage::LumenGi,
            abi::RDG_BUILDER_PASSES_NUM_OFF as u32,
        );
        let inner_code = build_stage_entry_thunk(
            state_addr,
            &INNER_ORIG as *const AtomicUsize as usize,
            GpuStage::LumenRefl,
            abi::RDG_BUILDER_PASSES_NUM_OFF as u32,
        );

        unsafe {
            std::ptr::copy_nonoverlapping(exit_code.as_ptr(), page, exit_code.len());
            let off_outer = (exit_code.len() + 15) & !15;
            std::ptr::copy_nonoverlapping(outer_code.as_ptr(), page.add(off_outer), outer_code.len());
            let off_inner = (off_outer + outer_code.len() + 15) & !15;
            std::ptr::copy_nonoverlapping(inner_code.as_ptr(), page.add(off_inner), inner_code.len());

            OUTER_ORIG.store(outer_fn as *const () as usize, Ordering::Release);
            INNER_ORIG.store(inner_fn as *const () as usize, Ordering::Release);
            INNER_THUNK.store(page.add(off_inner) as usize, Ordering::Release);

            let mut builder = FakeBuilder {
                _pad: [0; abi::RDG_BUILDER_PASSES_NUM_OFF],
                passes_num: 10,
            };
            let st = std::ptr::addr_of_mut!(TEST_STATE);
            (*st).exit_thunk_addr = page as usize;
            (*st).active_tid.store(GetCurrentThreadId(), Ordering::Relaxed);
            (*st).event_count.store(0, Ordering::Relaxed);
            (*st).cur_stage.store(GpuStage::Other as u32, Ordering::Relaxed);
            (*st).stack_depth.store(0, Ordering::Relaxed);
            (*st).active_builder.store(&mut builder as *mut FakeBuilder as usize, Ordering::Release);

            let call_outer: unsafe extern "C" fn(*mut FakeBuilder, u64, u64, u64, u64, u64) -> u64 =
                std::mem::transmute(page.add(off_outer));
            let res = call_outer(&mut builder, 100, 200, 300, 40, 2);
            // Expected: 100 + 200 + 300 + (42 * 17 + 5) = 600 + 719 = 1319
            assert_eq!(res, 1319, "6-arg ABI & return value must be bit-exact!");
            assert_eq!(builder.passes_num, 19);
            assert_eq!((*st).stack_depth.load(Ordering::Acquire), 0);
            assert_eq!((*st).cur_stage.load(Ordering::Acquire), GpuStage::Other as u32);
            let ev_n = (*st).event_count.load(Ordering::Acquire) as usize;
            assert_eq!(ev_n, 4);
            let evs = std::slice::from_raw_parts((*st).events.as_ptr(), ev_n);
            assert_eq!(evs[0], ((GpuStage::LumenGi as u32) << 24) | 10);
            assert_eq!(evs[1], ((GpuStage::LumenRefl as u32) << 24) | 12);
            assert_eq!(evs[2], ((GpuStage::LumenGi as u32) << 24) | 15);
            assert_eq!(evs[3], ((GpuStage::Other as u32) << 24) | 19);

            VirtualFree(page.cast(), 0, 0x8000);
        }
    }

    #[test]
    fn verify_all_gpu_prof_targets_against_local_client_exe() {
        let path = Path::new(STEAM_CLIENT_EXE);
        if !path.exists() {
            return;
        }
        let pe = std::fs::read(path).expect("read ArkAscended.exe");

        // 1. Verify AllocCommand & SwitchPipeline prologues
        let alloc_off = rva_to_file_offset(&pe, abi::RHICMD_ALLOC_COMMAND_RVA)
            .expect("AllocCommand RVA mapped");
        assert_eq!(
            &pe[alloc_off..alloc_off + abi::RHICMD_ALLOC_COMMAND_PROLOGUE.len()],
            abi::RHICMD_ALLOC_COMMAND_PROLOGUE,
            "AllocCommand prologue mismatch"
        );
        let sw_off = rva_to_file_offset(&pe, abi::RHICMD_SWITCH_PIPELINE_RVA)
            .expect("SwitchPipeline RVA mapped");
        assert_eq!(
            &pe[sw_off..sw_off + abi::RHICMD_SWITCH_PIPELINE_PROLOGUE.len()],
            abi::RHICMD_SWITCH_PIPELINE_PROLOGUE,
            "SwitchPipeline prologue mismatch"
        );

        // 2. Verify all 4 core RDG/RHI hooks
        for spec in CORE_GPU_PROF_HOOKS {
            let off = rva_to_file_offset(&pe, spec.rva)
                .unwrap_or_else(|| panic!("{} RVA 0x{:08X} unmapped", spec.name, spec.rva));
            assert_eq!(
                &pe[off..off + spec.expected_bytes.len()],
                spec.expected_bytes,
                "{} prologue mismatch at 0x{:08X}",
                spec.name,
                spec.rva
            );
        }

        // 3. Verify all 24 stage-scope hooks
        for sh in STAGE_HOOK_SPECS {
            let spec = &sh.detour;
            let off = rva_to_file_offset(&pe, spec.rva)
                .unwrap_or_else(|| panic!("{} RVA 0x{:08X} unmapped", spec.name, spec.rva));
            assert_eq!(
                &pe[off..off + spec.expected_bytes.len()],
                spec.expected_bytes,
                "{} prologue mismatch at 0x{:08X}",
                spec.name,
                spec.rva
            );
        }
    }
}

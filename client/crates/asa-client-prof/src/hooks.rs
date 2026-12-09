// hooks.rs — -NoBattlEye-gated native UE 5.8.3 client hooks & live CVar enforcer for ArkAscended.exe (ARK 98.15, BuildID 26821536).
// Enforces: (1) Tensor-core DLSS Quality lock (defeats AShooterGameUserSettings::ApplySettings & SetDLSSMode spawn reset of r.ScreenPercentage),
// (2) binary-verified `[!CanSee] -> Zero Work` GPU/CPU CVars across all 5 domains with ZERO visual/feature downgrades,
// (3) 1 Hz GameThread watchdog & lock-free CVar telemetry snapshot for runtime.rs JSONL proof.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::visibility::{DomainTag, VerifiedCvarSpec, validate_zero_downgrade_cvars};

/// Verified PE64 identity of `ArkAscended.exe` (Steam BuildID 26821536, ARK 98.15, UE 5.8.3).
pub const CLIENT_EXPECTED_TIMESTAMP: u32 = 0x8B49_AECB;
pub const CLIENT_EXPECTED_IMAGE_SIZE: u32 = 0x0EE8_1000;
pub const CLIENT_EXPECTED_ENTRY_RVA: u32 = 0x0A6E_388C;

/// Verified engine helper RVAs & prologues in `ArkAscended.exe` (`98.15`).
pub mod helpers {
    /// `IConsoleVariable::Set(float, const FConsoleVariableSetByFlags&)`
    pub const CVAR_SET_FLOAT_RVA: u32 = 0x018A_FA40;
    pub const CVAR_SET_FLOAT_PROLOGUE: &[u8] = &[
        0x40, 0x53, 0x56, 0x57, 0x41, 0x56, 0x48, 0x83, 0xEC, 0x48,
    ];

    /// `IConsoleVariable::Set(int32, const FConsoleVariableSetByFlags&)`
    pub const CVAR_SET_INT_RVA: u32 = 0x019C_8080;
    pub const CVAR_SET_INT_PROLOGUE: &[u8] = &[
        0x40, 0x53, 0x56, 0x57, 0x41, 0x56, 0x48, 0x83, 0xEC, 0x48,
    ];

    /// `IConsoleVariable` vtable byte offsets (verified at `0x04C33990` & `0x034EFA1C`).
    pub const ICVAR_VTABLE_GET_INT_OFF: usize = 0xC8;
    pub const ICVAR_VTABLE_GET_FLOAT_OFF: usize = 0xD0;

    /// Offset of `IConsoleVariable*` inside both `TAutoConsoleVariable<T>` and `FAutoConsoleVariableRef`.
    pub const CVAR_WRAPPER_PTR_OFF: usize = 0x08;

    /// `UDLSSLibrary::IsDLSSSupported` cached flag (`0x04C14954`).
    pub const DLSS_SUPPORTED_FLAG_RVA: u32 = 0x0DF5_9A31;

    /// `ECVF_SetByConsole` priority (matches `0x06494EE0` & `0x04C339B3` so GameSetting/Scalability cannot override).
    pub const ECVF_SET_BY_CONSOLE: u32 = 0x0E00_0000;

    /// `UEngine::GetCurrentPlayWorld(UEngine* this) -> UWorld*` (iterates `WorldList` at `+0x12C0`).
    pub const ENGINE_GET_WORLD_RVA: u32 = 0x0386_FA40;
    pub const ENGINE_GET_WORLD_PROLOGUE: &[u8] = &[
        0x48, 0x8B, 0x91, 0xC0, 0x12, 0x00, 0x00, 0x45, 0x33, 0xC0, 0x48, 0x63, 0x81, 0xC8, 0x12,
        0x00, 0x00,
    ];

    /// `FOutputDeviceRedirector::Get() -> FOutputDevice*` (`*GLog`, verified at `0x0639DCEC`).
    pub const GET_GLOG_RVA: u32 = 0x016D_90B0;
    pub const GET_GLOG_PROLOGUE: &[u8] = &[
        0x48, 0x83, 0xEC, 0x28, 0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0xB9, 0x04,
        0x01,
    ];

    /// `UEngine::HandleOpenCommand(UEngine* this, const TCHAR* Cmd, FOutputDevice& Ar, UWorld* InWorld)`
    /// vtable byte offset verified at `0x03864BDA` (`call qword ptr [rax+4D0h]` under `L"OPEN"`).
    pub const UENGINE_VTABLE_HANDLE_OPEN_OFF: usize = 0x4D0;
}

/// Verified x64 inline detour specification checked offline (against `ArkAscended.exe`) and at runtime before patching.
#[derive(Debug, Clone, Copy)]
pub struct ClientDetourSpec {
    pub name: &'static str,
    pub rva: u32,
    pub expected_bytes: &'static [u8],
    /// Optional `(disp_offset, insn_end)` of a single RIP-relative 32-bit displacement inside `expected_bytes`.
    pub rip_rel: Option<(usize, usize)>,
}

/// `UShooterGameUserSettings::ApplySettings(this, bool bCheckForCommandLineOverrides)`
/// 16 RIP-free prologue bytes: `mov [rsp+18h],rbx; push rbp,rsi,rdi,r12,r13,r14,r15`.
pub const HOOK_APPLY_SETTINGS: ClientDetourSpec = ClientDetourSpec {
    name: "UShooterGameUserSettings::ApplySettings",
    rva: 0x0649_7AA0,
    expected_bytes: &[
        0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41,
        0x57,
    ],
    rip_rel: None,
};

/// `UShooterGameUserSettings::SetResolutionScaleNormalized(this, float Scale)`
/// 14 prologue bytes: `push rbx; sub rsp,40h; minss xmm1,[rip+0x06BB3D26]` (RIP-rel disp at bytes `10..14`).
pub const HOOK_SET_RES_SCALE: ClientDetourSpec = ClientDetourSpec {
    name: "UShooterGameUserSettings::SetResolutionScaleNormalized",
    rva: 0x0649_4E80,
    expected_bytes: &[
        0x40, 0x53, 0x48, 0x83, 0xEC, 0x40, 0xF3, 0x0F, 0x5D, 0x0D, 0x26, 0x3D, 0xBB, 0x06,
    ],
    rip_rel: Some((10, 14)),
};

/// `UDLSSLibrary::EnableDLSS(bool bEnabled)`
/// 16 RIP-free prologue bytes: `mov [rsp+18h],rdi; push rbp; mov rbp,rsp; sub rsp,60h; movzx edi,cl`.
pub const HOOK_ENABLE_DLSS: ClientDetourSpec = ClientDetourSpec {
    name: "UDLSSLibrary::EnableDLSS",
    rva: 0x04C1_3E50,
    expected_bytes: &[
        0x48, 0x89, 0x7C, 0x24, 0x18, 0x55, 0x48, 0x8B, 0xEC, 0x48, 0x83, 0xEC, 0x60, 0x0F, 0xB6,
        0xF9,
    ],
    rip_rel: None,
};

/// `UShooterEngine::Tick(this, float DeltaSeconds, bool bIdleMode)`
/// 15 RIP-free prologue bytes: `mov [rsp+8],rcx; push rbp,rbx,rsi,rdi,r13,r14,r15`.
pub const HOOK_ENGINE_TICK: ClientDetourSpec = ClientDetourSpec {
    name: "UShooterEngine::Tick",
    rva: 0x0639_D360,
    expected_bytes: &[
        0x48, 0x89, 0x4C, 0x24, 0x08, 0x55, 0x53, 0x56, 0x57, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57,
    ],
    rip_rel: None,
};

pub const ALL_CLIENT_HOOKS: &[ClientDetourSpec] = &[
    HOOK_APPLY_SETTINGS,
    HOOK_SET_RES_SCALE,
    HOOK_ENABLE_DLSS,
    HOOK_ENGINE_TICK,
];

/// `FNetworkVersion::IsNetworkCompatible(uint32 LocalVer, uint32 RemoteVer)` (`0x016D7150`, 99B).
/// Opt-in (`ASA_ALLOW_LOCAL_MP=1`) 3-byte patch (`B0 01 C3` = `mov al, 1; ret`) so the `98.15` slim
/// client accepts `98.28` Wave 9 dedicated server during local direct-IP `NMT_Hello` / `UPendingNetGame`.
pub const PATCH_IS_NETWORK_COMPATIBLE: ClientDetourSpec = ClientDetourSpec {
    name: "FNetworkVersion::IsNetworkCompatible",
    rva: 0x016D_7150,
    expected_bytes: &[
        0x48, 0x89, 0x5C, 0x24, 0x08, 0x57, 0x48, 0x83, 0xEC, 0x20, 0x83, 0x3D, 0xCF, 0x44, 0x99,
        0x0C, 0x00,
    ],
    rip_rel: None,
};

/// `UShooterEngine::Browse(this, FWorldContext&, FURL, FString& Error)` (`0x063A91E0`).
pub const HOOK_SHOOTER_BROWSE: ClientDetourSpec = ClientDetourSpec {
    name: "UShooterEngine::Browse",
    rva: 0x063A_91E0,
    expected_bytes: &[
        0x48, 0x89, 0x5C, 0x24, 0x10, 0x48, 0x89, 0x6C, 0x24, 0x18, 0x56, 0x57, 0x41, 0x56, 0x48,
        0x81, 0xEC, 0xB0, 0x00, 0x00, 0x00,
    ],
    rip_rel: None,
};

/// `UEngine::BroadcastTravelFailure(this, UWorld*, ETravelFailure::Type, const FString&)` (`0x0379D2E0`).
pub const HOOK_BROADCAST_TRAVEL_FAILURE: ClientDetourSpec = ClientDetourSpec {
    name: "UEngine::BroadcastTravelFailure",
    rva: 0x0379_D2E0,
    expected_bytes: &[
        0x40, 0x53, 0x55, 0x56, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x83, 0xEC, 0x38, 0x48, 0x8D,
        0xB9, 0x10, 0x10, 0x00, 0x00,
    ],
    rip_rel: None,
};

/// `UEngine::BroadcastNetworkFailure(this, UWorld*, UNetDriver*, ENetworkFailure::Type, const FString&)` (`0x038675A0`).
pub const HOOK_BROADCAST_NETWORK_FAILURE: ClientDetourSpec = ClientDetourSpec {
    name: "UEngine::BroadcastNetworkFailure",
    rva: 0x0386_75A0,
    expected_bytes: &[
        0x40, 0x53, 0x56, 0x57, 0x48, 0x83, 0xEC, 0x30, 0x4C, 0x89, 0x64, 0x24, 0x58, 0x48, 0x8D,
        0xB9, 0x28, 0x10, 0x00, 0x00,
    ],
    rip_rel: None,
};

/// `FNetCloseResult::FNetCloseResult(ENetCloseResult)` (`0x02BAA770`, 16 RIP-free prologue bytes).
pub const HOOK_NET_CLOSE_RESULT: ClientDetourSpec = ClientDetourSpec {
    name: "FNetCloseResult::ctor",
    rva: 0x02BA_A770,
    expected_bytes: &[
        0x40, 0x53, 0x55, 0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0xD9, 0x8B, 0xEA, 0xB1,
        0x01,
    ],
    rip_rel: None,
};

/// `UEOSIpNetConnection::InitRemoteConnection` (`0x054EDE80` + `0x1B8` = `0x054EE038`, 13 bytes):
/// `test rbx,rbx; jne +8; mov rcx,rdi; call UNetConnection::Close(14)`.
/// RedpointEOS closes IPv4-only direct connections when `RemoteAddr->EOSProductUserId == nullptr`.
/// Opt-in (`ASA_ALLOW_LOCAL_MP=1`) patches `75 08` -> `EB 08` (`jmp +8`) to keep local IPv4 connections open.
pub const PATCH_EOS_IP_CONN_SKIP_CLOSE: ClientDetourSpec = ClientDetourSpec {
    name: "UEOSIpNetConnection::InitRemoteConnection_SkipClose",
    rva: 0x054E_E038,
    expected_bytes: &[
        0x48, 0x85, 0xDB, 0x75, 0x08, 0x48, 0x8B, 0xCF, 0xE8, 0x5B, 0xFD, 0x6A, 0xFD,
    ],
    rip_rel: None,
};

pub const LOCAL_MP_COMPAT_PATCH: &[u8] = &[0xB0, 0x01, 0xC3];
pub const EOS_IP_CONN_JMP_PATCH: &[u8] = &[0xEB, 0x08];

pub fn is_local_mp_compat_requested(env_val: Option<&str>) -> bool {
    matches!(env_val, Some("1" | "true" | "TRUE" | "yes" | "YES"))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CvarValue {
    Int(i32),
    Float(f32),
}

/// Binary-verified `.data` CVar wrapper entry in `ArkAscended.exe` (`TS=0x8B49AECB`).
/// Every wrapper stores `IConsoleVariable*` at `exe_base + wrapper_rva + 0x08`.
#[derive(Debug, Clone, Copy)]
pub struct VerifiedClientCvar {
    pub domain: DomainTag,
    pub name: &'static str,
    pub wrapper_rva: u32,
    pub ctor_rva: u32,
    pub value: CvarValue,
    pub dlss_only: bool,
}

/// Direct `.data` wrapper RVAs for key CVars read into telemetry snapshots.
pub mod cvar_rvas {
    pub const SCREEN_PERCENTAGE: u32 = 0x0DDA_8A98;
    pub const NGX_DLSS_ENABLE: u32 = 0x0DDD_9F78;
    pub const FSR_ENABLE: u32 = 0x0DDD_A0B8;
    pub const FSR_FI_ENABLE: u32 = 0x0DDD_A4A8;
    pub const AA_METHOD: u32 = 0x0DDA_FFB8;
    pub const TAA_UPSCALER: u32 = 0x0DDC_AB98;
    pub const TAA_UPSAMPLING: u32 = 0x0DDB_00D8;
    pub const HZB_OCCLUSION: u32 = 0x0DDD_0050;
    pub const SCENE_DEPTH_HZB_ASYNC: u32 = 0x0DDB_FD00;
    pub const CLOUD_EMPTY_SPACE_SKIPPING: u32 = 0x0DDD_4420;
    pub const CLOUD_PREFER_ASYNC: u32 = 0x0DDD_4818;
    pub const CLOUD_APPLY_FOG_LATE: u32 = 0x0DDD_4180;
    pub const VOLFOG_CONSERVATIVE_DEPTH: u32 = 0x0DDD_4600;
    pub const LUMEN_ASYNC_COMPUTE: u32 = 0x0DDC_3A28;
    pub const LUMEN_DIFFUSE_ASYNC: u32 = 0x0DDC_3BB0;
    pub const LUMEN_REFL_ASYNC: u32 = 0x0DDC_4938;
    pub const LUMEN_LIGHTING_ASYNC: u32 = 0x0DDC_56E0;
    pub const LUMEN_CULL_UNDERGROUND: u32 = 0x0DDC_65A8;
    pub const LUMEN_MESHCARDS_CULL_FACES: u32 = 0x0DDC_3FD0;
    pub const LUMEN_FEEDBACK: u32 = 0x0DDC_6618;
    pub const LUMEN_TRANSLUCENCY_HZB: u32 = 0x0DDC_6700;
    pub const VSM_INVALIDATE_HZB: u32 = 0x0DDD_39D8;
    pub const VSM_CPU_CULL_LIGHT_RADIUS: u32 = 0x0DDD_3AE0;
    pub const VSM_NON_NANITE_HZB: u32 = 0x0DDD_3370;
    pub const VSM_CLIPMAP_WPO_DISABLE_DIST: u32 = 0x0DDD_3D68;
    pub const STREAMING_HIDDEN_PRIM_SCALE: u32 = 0x0DDB_2128;
    pub const STREAMING_POOL_MESHES: u32 = 0x0DDB_2080;
    pub const WP_FORCE_SPATIAL_Z_CULL: u32 = 0x0DDB_38D0;
    pub const NIAGARA_VIS_CULLING: u32 = 0x0DDE_0478;
    pub const NIAGARA_DYNAMIC_BOUNDS_CULL: u32 = 0x0DDE_0458;
    pub const ANIM_URO_ENABLE: u32 = 0x0DDA_61C0;
    pub const ANIM_BUDGET_ENABLED: u32 = 0x0DDE_A860;
    pub const ANIM_BUDGET_ZERO_SIG_NON_RENDERED: u32 = 0x0DDE_A880;
    pub const ANIM_BUDGET_MAINTAIN_OFFSCREEN: u32 = 0x0DDE_A870;
    pub const ANIM_BUDGET_FORCE_WAKE_TICK: u32 = 0x0DDE_A890;
}

/// Complete binary-verified UE 5.8.3 Zero-Downgrade `[!CanSee]` + DLSS Quality CVar enforcement table.
/// Every `wrapper_rva` & `ctor_rva` is verified directly from `ArkAscended.exe` (`asatool cvar client`).
/// Note: `r.EarlyZPassMovable` was removed in UE 5.8.3 and is intentionally excluded; Clouds, Lumen, VSM & Nanite stay 100% ON.
pub const CLIENT_CVAR_TABLE: &[VerifiedClientCvar] = &[
    // Domain 1: DATA (VRAM residency & zero PCIe spill)
    VerifiedClientCvar {
        domain: DomainTag::Data,
        name: "r.Streaming.HiddenPrimitiveScale",
        wrapper_rva: cvar_rvas::STREAMING_HIDDEN_PRIM_SCALE,
        ctor_rva: 0x0115_6310,
        value: CvarValue::Float(0.0),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Data,
        name: "r.Streaming.PoolSizeForMeshes",
        wrapper_rva: cvar_rvas::STREAMING_POOL_MESHES,
        ctor_rva: 0x0115_60C0,
        value: CvarValue::Int(768),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Data,
        name: "wp.Runtime.ForceRuntimeSpatialHashZCulling",
        wrapper_rva: cvar_rvas::WP_FORCE_SPATIAL_Z_CULL,
        ctor_rva: 0x0116_4FA0,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    // Domain 3: COMPUTATIONS (Lumen SurfaceCache, VSM invalidation, Niagara visibility)
    VerifiedClientCvar {
        domain: DomainTag::Computations,
        name: "r.LumenScene.SurfaceCache.CullUndergroundTexels",
        wrapper_rva: cvar_rvas::LUMEN_CULL_UNDERGROUND,
        ctor_rva: 0x011B_9780,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Computations,
        name: "r.LumenScene.SurfaceCache.MeshCardsCullFaces",
        wrapper_rva: cvar_rvas::LUMEN_MESHCARDS_CULL_FACES,
        ctor_rva: 0x011A_DB20,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Computations,
        name: "r.LumenScene.SurfaceCache.Feedback",
        wrapper_rva: cvar_rvas::LUMEN_FEEDBACK,
        ctor_rva: 0x011B_9940,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Computations,
        name: "r.Shadow.Virtual.Cache.InvalidateUseHZB",
        wrapper_rva: cvar_rvas::VSM_INVALIDATE_HZB,
        ctor_rva: 0x011F_54C0,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Computations,
        name: "r.Shadow.Virtual.Cache.CPUCullInvalidationsOutsideLightRadius",
        wrapper_rva: cvar_rvas::VSM_CPU_CULL_LIGHT_RADIUS,
        ctor_rva: 0x011F_5940,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Computations,
        name: "r.Shadow.Virtual.Clipmap.WPODisableDistance",
        wrapper_rva: cvar_rvas::VSM_CLIPMAP_WPO_DISABLE_DIST,
        ctor_rva: 0x011F_6580,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Computations,
        name: "fx.Niagara.Scalability.VisibilityCulling",
        wrapper_rva: cvar_rvas::NIAGARA_VIS_CULLING,
        ctor_rva: 0x012B_4150,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Computations,
        name: "fx.Niagara.AllowVisibilityCullingForDynamicBounds",
        wrapper_rva: cvar_rvas::NIAGARA_DYNAMIC_BOUNDS_CULL,
        ctor_rva: 0x012B_3F50,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    // Domain 4: GRAPHICS (Unified GPU HZB + Async Compute + DLSS Quality; Clouds/Lumen/VSM/Nanite ALL ON)
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.HZBOcclusion",
        wrapper_rva: cvar_rvas::HZB_OCCLUSION,
        ctor_rva: 0x011D_CE40,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.SceneDepthHZBAsyncCompute",
        wrapper_rva: cvar_rvas::SCENE_DEPTH_HZB_ASYNC,
        ctor_rva: 0x0118_D170,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.VolumetricCloud.EmptySpaceSkipping",
        wrapper_rva: cvar_rvas::CLOUD_EMPTY_SPACE_SKIPPING,
        ctor_rva: 0x011F_80E0,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.VolumetricRenderTarget.PreferAsyncCompute",
        wrapper_rva: cvar_rvas::CLOUD_PREFER_ASYNC,
        ctor_rva: 0x011F_A510,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.VolumetricCloud.ApplyFogLate",
        wrapper_rva: cvar_rvas::CLOUD_APPLY_FOG_LATE,
        ctor_rva: 0x011F_7660,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.VolumetricFog.ConservativeDepth",
        wrapper_rva: cvar_rvas::VOLFOG_CONSERVATIVE_DEPTH,
        ctor_rva: 0x011F_91B0,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.Lumen.AsyncCompute",
        wrapper_rva: cvar_rvas::LUMEN_ASYNC_COMPUTE,
        ctor_rva: 0x011A_B870,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.Lumen.DiffuseIndirect.AsyncCompute",
        wrapper_rva: cvar_rvas::LUMEN_DIFFUSE_ASYNC,
        ctor_rva: 0x011A_C110,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.Lumen.Reflections.AsyncCompute",
        wrapper_rva: cvar_rvas::LUMEN_REFL_ASYNC,
        ctor_rva: 0x011B_0860,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.LumenScene.Lighting.AsyncCompute",
        wrapper_rva: cvar_rvas::LUMEN_LIGHTING_ASYNC,
        ctor_rva: 0x011B_4BE0,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.Lumen.TranslucencyReflections.HZBOcclusionTest",
        wrapper_rva: cvar_rvas::LUMEN_TRANSLUCENCY_HZB,
        ctor_rva: 0x011B_9EA0,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.Shadow.Virtual.NonNanite.UseHZB",
        wrapper_rva: cvar_rvas::VSM_NON_NANITE_HZB,
        ctor_rva: 0x011F_3760,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    // Domain 5: ANIMATIONS (UE 5.8.3 Animation Budget Allocator + 0-frame wake)
    VerifiedClientCvar {
        domain: DomainTag::Animations,
        name: "a.URO.Enable",
        wrapper_rva: cvar_rvas::ANIM_URO_ENABLE,
        ctor_rva: 0x010E_A960,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Animations,
        name: "a.Budget.Enabled",
        wrapper_rva: cvar_rvas::ANIM_BUDGET_ENABLED,
        ctor_rva: 0x0138_DBB0,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Animations,
        name: "a.Budget.ComponentsWithZeroSigAreNonRendered",
        wrapper_rva: cvar_rvas::ANIM_BUDGET_ZERO_SIG_NON_RENDERED,
        ctor_rva: 0x0138_DD90,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Animations,
        name: "a.Budget.MaintainReduceWorkWhenOffScreen",
        wrapper_rva: cvar_rvas::ANIM_BUDGET_MAINTAIN_OFFSCREEN,
        ctor_rva: 0x0138_DCA0,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Animations,
        name: "a.Budget.ForceTickWhenComponentExitsOffScreen",
        wrapper_rva: cvar_rvas::ANIM_BUDGET_FORCE_WAKE_TICK,
        ctor_rva: 0x0138_DE80,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    // Tensor-core DLSS Quality lock (active when `dlss_quality_lock == true`)
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.NGX.DLSS.Enable",
        wrapper_rva: cvar_rvas::NGX_DLSS_ENABLE,
        ctor_rva: 0x0123_F010,
        value: CvarValue::Int(1),
        dlss_only: true,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.TemporalAA.Upscaler",
        wrapper_rva: cvar_rvas::TAA_UPSCALER,
        ctor_rva: 0x011D_3A10,
        value: CvarValue::Int(1),
        dlss_only: true,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.TemporalAA.Upsampling",
        wrapper_rva: cvar_rvas::TAA_UPSAMPLING,
        ctor_rva: 0x0114_6FE0,
        value: CvarValue::Int(1),
        dlss_only: true,
    },
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.ScreenPercentage",
        wrapper_rva: cvar_rvas::SCREEN_PERCENTAGE,
        ctor_rva: 0x0110_68D0,
        value: CvarValue::Float(66.7),
        dlss_only: true,
    },
];

/// Validate the entire compiled client CVar table against Jon's Zero-Downgrade Alignment Rule.
pub fn validate_client_cvar_table() -> Result<(), String> {
    let mut specs = Vec::with_capacity(CLIENT_CVAR_TABLE.len());
    for c in CLIENT_CVAR_TABLE {
        let val_str = match c.value {
            CvarValue::Int(0) => "0",
            CvarValue::Int(1) => "1",
            CvarValue::Int(_) => "nonzero",
            CvarValue::Float(v) if v == 0.0 => "0",
            CvarValue::Float(_) => "nonzero",
        };
        specs.push(VerifiedCvarSpec {
            domain: c.domain,
            name: c.name,
            stock_ue583_default: "",
            target_value: val_str,
            reason: "verified client cvar",
        });
    }
    validate_zero_downgrade_cvars(&specs)
}

/// Runtime hook configuration parsed from environment variables (safe defaults for A/B benchmarking).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HookConfig {
    /// Master switch (`ASA_CLIENT_HOOKS=0` disables all patches for pure read-only baseline).
    pub hooks_enabled: bool,
    /// Enable Tensor-core DLSS Quality lock (`ASA_CLIENT_DLSS=0` keeps native 100% while enforcing `[!CanSee]`).
    pub dlss_quality_lock: bool,
    /// Target `r.ScreenPercentage` when `dlss_quality_lock` is active (default `66.7` = DLSS Quality).
    pub target_screen_pct: f32,
}

impl Default for HookConfig {
    fn default() -> Self {
        Self {
            hooks_enabled: true,
            dlss_quality_lock: true,
            target_screen_pct: 66.7,
        }
    }
}

impl HookConfig {
    pub fn from_env_fn<F: Fn(&str) -> Option<String>>(get: F) -> Self {
        let parse_bool = |key: &str, default: bool| -> bool {
            match get(key).as_deref().map(str::trim) {
                Some("0") | Some("false") | Some("FALSE") | Some("off") | Some("OFF") => false,
                Some("1") | Some("true") | Some("TRUE") | Some("on") | Some("ON") => true,
                _ => default,
            }
        };
        let hooks_enabled = parse_bool("ASA_CLIENT_HOOKS", true);
        let dlss_quality_lock = hooks_enabled && parse_bool("ASA_CLIENT_DLSS", true);
        let target_screen_pct = get("ASA_SCREEN_PERCENTAGE")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(50.0, 100.0))
            .unwrap_or(66.7);
        Self {
            hooks_enabled,
            dlss_quality_lock,
            target_screen_pct,
        }
    }

    pub fn from_env() -> Self {
        Self::from_env_fn(|k| std::env::var(k).ok())
    }

    /// Verified multiplier in `0x06494E80` (`mulss xmm1, [0x0D04AF98]`), where `0x0D04AF98 == 85.0f`!
    pub const RES_SCALE_MULTIPLIER: f32 = 85.0;

    /// Compute the effective normalized scale passed to `SetResolutionScaleNormalized(this, scale)`.
    /// Because `0x06494E80` computes `r.screenpercentage = clamp(scale, 0.01, 1.0) * 85.0`,
    /// targeting `66.7%` requires passing `66.7 / 85.0 = 0.7847059`.
    #[inline]
    pub fn effective_resolution_scale(&self, requested_scale: f32) -> f32 {
        if self.dlss_quality_lock {
            (self.target_screen_pct / Self::RES_SCALE_MULTIPLIER).clamp(0.01, 1.0)
        } else {
            requested_scale
        }
    }

    /// Compute the effective `bEnabled` arg passed to `UDLSSLibrary::EnableDLSS(bool)`.
    /// Note: `EnableDLSS` (`0x04C13E50`) checks `IsDLSSSupported()` (`0x04C14950`) on entry and
    /// bails cleanly on non-RTX hardware, so upgrading `0 -> 1` when `dlss_quality_lock` is true
    /// is safe even before `[0x0DF59A31]` is cached.
    #[inline]
    pub fn effective_dlss_enable(&self, requested: bool) -> bool {
        if self.dlss_quality_lock {
            true
        } else {
            requested
        }
    }
}

/// Pure x64 trampoline byte builder (tested offline on every build, zero Win32 dependency).
/// Produces `prologue_bytes` (with optional single RIP-rel disp32 relocated) + 14-byte `FF 25 00 00 00 00 <resume_addr>`.
pub fn build_trampoline_bytes(
    orig_addr: usize,
    tramp_addr: usize,
    prologue: &[u8],
    rip_rel: Option<(usize, usize)>,
) -> Result<Vec<u8>, &'static str> {
    if prologue.len() < 14 {
        return Err("prologue shorter than 14 bytes");
    }
    let mut out = Vec::with_capacity(prologue.len() + 14);
    out.extend_from_slice(prologue);
    if let Some((disp_off, insn_end)) = rip_rel {
        if disp_off + 4 > insn_end || insn_end > prologue.len() {
            return Err("invalid RIP-relative bounds");
        }
        let old_disp = i32::from_le_bytes(prologue[disp_off..disp_off + 4].try_into().unwrap());
        let abs_target = (orig_addr + insn_end).wrapping_add_signed(old_disp as isize);
        let new_rip = tramp_addr + insn_end;
        let delta = (abs_target as isize).wrapping_sub(new_rip as isize);
        let new_disp = i32::try_from(delta).map_err(|_| "RIP-relative target out of +/-2GB range")?;
        out[disp_off..disp_off + 4].copy_from_slice(&new_disp.to_le_bytes());
    }
    let resume_addr = (orig_addr + prologue.len()) as u64;
    out.extend_from_slice(&[0xFF, 0x25, 0x00, 0x00, 0x00, 0x00]);
    out.extend_from_slice(&resume_addr.to_le_bytes());
    Ok(out)
}

/// Pure 14-byte absolute jump patch (`FF 25 00 00 00 00 <target>` padded with `0x90` to `patch_len`).
pub fn build_abs_jmp14_patch(target: usize, patch_len: usize) -> Result<Vec<u8>, &'static str> {
    if patch_len < 14 {
        return Err("patch_len shorter than 14 bytes");
    }
    let mut buf = vec![0x90u8; patch_len];
    buf[0] = 0xFF;
    buf[1] = 0x25;
    buf[2..6].copy_from_slice(&0u32.to_le_bytes());
    buf[6..14].copy_from_slice(&(target as u64).to_le_bytes());
    Ok(buf)
}

/// Lock-free live hook & CVar telemetry snapshot written on GameThread and read by `runtime.rs`.
#[derive(Debug, Clone, Copy)]
pub struct HookTelemetrySnapshot {
    pub hooks_installed: u32,
    pub dlss_lock_active: bool,
    pub apply_settings_calls: u64,
    pub res_scale_overrides: u64,
    pub dlss_disable_blocked: u64,
    pub cvar_enforcements: u64,
    pub live_screen_pct: f32,
    pub live_dlss_enable: i32,
    pub live_dlss_supported: bool,
    pub live_fsr_enable: i32,
    pub live_fsr_fi_enable: i32,
    pub live_aa_method: i32,
    pub live_hzb_occlusion: i32,
    pub live_cloud_ess: i32,
    pub live_cloud_async: i32,
    pub live_lumen_refl_async: i32,
    pub live_lumen_cull_ug: i32,
    pub live_anim_budget: i32,
    pub live_mesh_pool_mb: i32,
}

static HOOKS_INSTALLED_COUNT: AtomicU32 = AtomicU32::new(0);
static DLSS_LOCK_ACTIVE: AtomicBool = AtomicBool::new(false);
static APPLY_SETTINGS_CALLS: AtomicU64 = AtomicU64::new(0);
static RES_SCALE_OVERRIDES: AtomicU64 = AtomicU64::new(0);
static DLSS_DISABLE_BLOCKED: AtomicU64 = AtomicU64::new(0);
static CVAR_ENFORCEMENTS: AtomicU64 = AtomicU64::new(0);

static SNAP_SCREEN_PCT_BITS: AtomicU32 = AtomicU32::new(0);
static SNAP_DLSS_ENABLE: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_DLSS_SUPPORTED: AtomicBool = AtomicBool::new(false);
static SNAP_FSR_ENABLE: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_FSR_FI_ENABLE: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_AA_METHOD: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_HZB_OCCLUSION: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_CLOUD_ESS: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_CLOUD_ASYNC: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_LUMEN_REFL_ASYNC: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_LUMEN_CULL_UG: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_ANIM_BUDGET: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_MESH_POOL_MB: AtomicU32 = AtomicU32::new(u32::MAX);

pub fn read_telemetry_snapshot() -> HookTelemetrySnapshot {
    HookTelemetrySnapshot {
        hooks_installed: HOOKS_INSTALLED_COUNT.load(Ordering::Acquire),
        dlss_lock_active: DLSS_LOCK_ACTIVE.load(Ordering::Acquire),
        apply_settings_calls: APPLY_SETTINGS_CALLS.load(Ordering::Acquire),
        res_scale_overrides: RES_SCALE_OVERRIDES.load(Ordering::Acquire),
        dlss_disable_blocked: DLSS_DISABLE_BLOCKED.load(Ordering::Acquire),
        cvar_enforcements: CVAR_ENFORCEMENTS.load(Ordering::Acquire),
        live_screen_pct: f32::from_bits(SNAP_SCREEN_PCT_BITS.load(Ordering::Acquire)),
        live_dlss_enable: SNAP_DLSS_ENABLE.load(Ordering::Acquire) as i32,
        live_dlss_supported: SNAP_DLSS_SUPPORTED.load(Ordering::Acquire),
        live_fsr_enable: SNAP_FSR_ENABLE.load(Ordering::Acquire) as i32,
        live_fsr_fi_enable: SNAP_FSR_FI_ENABLE.load(Ordering::Acquire) as i32,
        live_aa_method: SNAP_AA_METHOD.load(Ordering::Acquire) as i32,
        live_hzb_occlusion: SNAP_HZB_OCCLUSION.load(Ordering::Acquire) as i32,
        live_cloud_ess: SNAP_CLOUD_ESS.load(Ordering::Acquire) as i32,
        live_cloud_async: SNAP_CLOUD_ASYNC.load(Ordering::Acquire) as i32,
        live_lumen_refl_async: SNAP_LUMEN_REFL_ASYNC.load(Ordering::Acquire) as i32,
        live_lumen_cull_ug: SNAP_LUMEN_CULL_UG.load(Ordering::Acquire) as i32,
        live_anim_budget: SNAP_ANIM_BUDGET.load(Ordering::Acquire) as i32,
        live_mesh_pool_mb: SNAP_MESH_POOL_MB.load(Ordering::Acquire) as i32,
    }
}

#[cfg(windows)]
mod win_hooks {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

    use super::*;

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const PAGE_EXECUTE_READWRITE: u32 = 0x40;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        fn GetCurrentProcess() -> *mut c_void;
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
        fn FlushInstructionCache(
            h_process: *mut c_void,
            lp_base_address: *const c_void,
            dw_size: usize,
        ) -> i32;
        fn RtlCaptureStackBackTrace(
            frames_to_skip: u32,
            frames_to_capture: u32,
            back_trace: *mut *mut c_void,
            back_trace_hash: *mut u32,
        ) -> u16;
    }

    /// Exact 28-byte UE 5.8.3 `FConsoleVariableSetByFlags` stack struct passed to `0x018AFA40` / `0x019C8080`.
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    struct UeSetFlags {
        set_by: u32,
        pad0: u32,
        pad1: u64,
        pad2: u32,
        mask_hi: u32,
        mask_lo: u32,
    }

    impl UeSetFlags {
        const fn console() -> Self {
            Self {
                set_by: helpers::ECVF_SET_BY_CONSOLE,
                pad0: 0,
                pad1: 0,
                pad2: 0,
                mask_hi: 0x1000_0000,
                mask_lo: 0x0100_0000,
            }
        }
    }

    static INSTALLED_ONCE: AtomicBool = AtomicBool::new(false);
    static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
    static TARGET_SCREEN_PCT_BITS: AtomicU32 = AtomicU32::new(66.7f32.to_bits());
    static HOOKS_ACTIVE: AtomicBool = AtomicBool::new(false);
    static TICK_COUNT: AtomicU64 = AtomicU64::new(0);

    static ORIG_APPLY_SETTINGS: AtomicUsize = AtomicUsize::new(0);
    static ORIG_SET_RES_SCALE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_ENABLE_DLSS: AtomicUsize = AtomicUsize::new(0);
    static ORIG_ENGINE_TICK: AtomicUsize = AtomicUsize::new(0);
    static ORIG_SHOOTER_BROWSE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_BROADCAST_TRAVEL_FAILURE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_BROADCAST_NETWORK_FAILURE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_NET_CLOSE_RESULT: AtomicUsize = AtomicUsize::new(0);

    fn verify_pe64_identity(base: usize) -> bool {
        if base == 0 {
            return false;
        }
        unsafe {
            let dos_sig = std::ptr::read_unaligned(base as *const u16);
            if dos_sig != 0x5A4D {
                return false;
            }
            let pe_off = std::ptr::read_unaligned((base + 0x3C) as *const u32) as usize;
            if pe_off == 0 || pe_off > 0x1000 {
                return false;
            }
            let pe_sig = std::ptr::read_unaligned((base + pe_off) as *const u32);
            if pe_sig != 0x0000_4550 {
                return false;
            }
            let ts = std::ptr::read_unaligned((base + pe_off + 8) as *const u32);
            let opt = base + pe_off + 24;
            let magic = std::ptr::read_unaligned(opt as *const u16);
            if magic != 0x020B {
                return false;
            }
            let ep = std::ptr::read_unaligned((opt + 16) as *const u32);
            let img_sz = std::ptr::read_unaligned((opt + 56) as *const u32);
            ts == CLIENT_EXPECTED_TIMESTAMP
                && img_sz == CLIENT_EXPECTED_IMAGE_SIZE
                && ep == CLIENT_EXPECTED_ENTRY_RVA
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

    unsafe fn install_detour(
        base: usize,
        spec: &ClientDetourSpec,
        detour_fn: usize,
        orig_slot: &AtomicUsize,
    ) -> bool {
        let target = base + spec.rva as usize;
        let n = spec.expected_bytes.len();
        let cur = unsafe { std::slice::from_raw_parts(target as *const u8, n) };
        if cur != spec.expected_bytes {
            return false;
        }
        let tramp = if spec.rip_rel.is_some() {
            let Some((disp_off, insn_end)) = spec.rip_rel else {
                return false;
            };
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
            std::ptr::copy_nonoverlapping(patch_bytes.as_ptr(), target as *mut u8, n);
            let mut _ign = 0u32;
            VirtualProtect(target as *const c_void, n, old, &mut _ign);
            FlushInstructionCache(GetCurrentProcess(), target as *const c_void, n);
        }
        true
    }

    #[inline]
    unsafe fn cvar_ptr(base: usize, wrapper_rva: u32) -> *mut c_void {
        let p = unsafe {
            std::ptr::read_volatile(
                (base + wrapper_rva as usize + helpers::CVAR_WRAPPER_PTR_OFF) as *const usize,
            )
        };
        if p < 0x10000 || p >= 0x0000_7FFF_FFFF_0000 {
            std::ptr::null_mut()
        } else {
            p as *mut c_void
        }
    }

    #[inline]
    unsafe fn cvar_get_int(icvar: *mut c_void) -> Option<i32> {
        if icvar.is_null() {
            return None;
        }
        let vt = unsafe { *(icvar as *const usize) };
        if vt < 0x10000 {
            return None;
        }
        let f_addr = unsafe { *((vt + helpers::ICVAR_VTABLE_GET_INT_OFF) as *const usize) };
        if f_addr < 0x10000 {
            return None;
        }
        let f: unsafe extern "C" fn(*mut c_void) -> i32 = unsafe { std::mem::transmute(f_addr) };
        Some(unsafe { f(icvar) })
    }

    #[inline]
    unsafe fn cvar_get_float(icvar: *mut c_void) -> Option<f32> {
        if icvar.is_null() {
            return None;
        }
        let vt = unsafe { *(icvar as *const usize) };
        if vt < 0x10000 {
            return None;
        }
        let f_addr = unsafe { *((vt + helpers::ICVAR_VTABLE_GET_FLOAT_OFF) as *const usize) };
        if f_addr < 0x10000 {
            return None;
        }
        let f: unsafe extern "C" fn(*mut c_void) -> f32 = unsafe { std::mem::transmute(f_addr) };
        Some(unsafe { f(icvar) })
    }

    #[inline]
    unsafe fn cvar_set_int(base: usize, icvar: *mut c_void, val: i32) {
        if icvar.is_null() {
            return;
        }
        let flags = UeSetFlags::console();
        let f: unsafe extern "C" fn(*mut c_void, i32, *const UeSetFlags) =
            unsafe { std::mem::transmute(base + helpers::CVAR_SET_INT_RVA as usize) };
        unsafe { f(icvar, val, &flags) };
    }

    #[inline]
    unsafe fn cvar_set_float(base: usize, icvar: *mut c_void, val: f32) {
        if icvar.is_null() {
            return;
        }
        let flags = UeSetFlags::console();
        let f: unsafe extern "C" fn(*mut c_void, f32, *const UeSetFlags) =
            unsafe { std::mem::transmute(base + helpers::CVAR_SET_FLOAT_RVA as usize) };
        unsafe { f(icvar, val, &flags) };
    }

    #[inline]
    unsafe fn is_dlss_supported_flag(base: usize) -> bool {
        unsafe { std::ptr::read_volatile((base + helpers::DLSS_SUPPORTED_FLAG_RVA as usize) as *const u8) != 0 }
    }

    /// GameThread-only CVar enforcement + live telemetry snapshot refresh.
    /// Fast-path reads current value first and only calls `IConsoleVariable::Set` if drifted.
    unsafe fn enforce_cvars_on_game_thread(force_all: bool) {
        let base = EXE_BASE.load(Ordering::Acquire);
        if base == 0 {
            return;
        }
        let hooks_on = HOOKS_ACTIVE.load(Ordering::Acquire);
        let dlss_lock = DLSS_LOCK_ACTIVE.load(Ordering::Acquire);
        let target_sp = f32::from_bits(TARGET_SCREEN_PCT_BITS.load(Ordering::Acquire));
        let dlss_sup = unsafe { is_dlss_supported_flag(base) };
        SNAP_DLSS_SUPPORTED.store(dlss_sup, Ordering::Release);

        if hooks_on {
            for spec in CLIENT_CVAR_TABLE {
                if spec.dlss_only && !dlss_lock {
                    continue;
                }
                let icvar = unsafe { cvar_ptr(base, spec.wrapper_rva) };
                if icvar.is_null() {
                    continue;
                }
                match spec.value {
                    CvarValue::Int(want) => {
                        let cur = unsafe { cvar_get_int(icvar) };
                        if force_all || cur != Some(want) {
                            unsafe { cvar_set_int(base, icvar, want) };
                            CVAR_ENFORCEMENTS.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    CvarValue::Float(default_want) => {
                        let want = if spec.wrapper_rva == cvar_rvas::SCREEN_PERCENTAGE {
                            target_sp
                        } else {
                            default_want
                        };
                        let cur = unsafe { cvar_get_float(icvar) };
                        let drifted = cur.map(|v| (v - want).abs() > 0.05).unwrap_or(true);
                        if force_all || drifted {
                            unsafe { cvar_set_float(base, icvar, want) };
                            CVAR_ENFORCEMENTS.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        }

        // Refresh lock-free telemetry snapshot on GameThread for runtime.rs JSONL emission.
        unsafe { refresh_cvar_snapshot_readonly_at(base) };
    }

    /// Read-only CVar telemetry snapshot (zero writes, zero code patches).
    /// Safe to invoke after engine startup even when `ASA_CLIENT_HOOKS=0` so stock A/B baselines
    /// emit live `screen_pct`, `dlss_en`, `hzb`, `cloud_ess`, `anim_budget`, and `mesh_pool_mb`.
    unsafe fn refresh_cvar_snapshot_readonly_at(base: usize) {
        if base == 0 {
            return;
        }
        unsafe {
            let dlss_sup = is_dlss_supported_flag(base);
            SNAP_DLSS_SUPPORTED.store(dlss_sup, Ordering::Release);
            if let Some(v) = cvar_get_float(cvar_ptr(base, cvar_rvas::SCREEN_PERCENTAGE)) {
                SNAP_SCREEN_PCT_BITS.store(v.to_bits(), Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::NGX_DLSS_ENABLE)) {
                SNAP_DLSS_ENABLE.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::FSR_ENABLE)) {
                SNAP_FSR_ENABLE.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::FSR_FI_ENABLE)) {
                SNAP_FSR_FI_ENABLE.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::AA_METHOD)) {
                SNAP_AA_METHOD.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::HZB_OCCLUSION)) {
                SNAP_HZB_OCCLUSION.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::CLOUD_EMPTY_SPACE_SKIPPING)) {
                SNAP_CLOUD_ESS.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::CLOUD_PREFER_ASYNC)) {
                SNAP_CLOUD_ASYNC.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::LUMEN_REFL_ASYNC)) {
                SNAP_LUMEN_REFL_ASYNC.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::LUMEN_CULL_UNDERGROUND)) {
                SNAP_LUMEN_CULL_UG.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::ANIM_BUDGET_ENABLED)) {
                SNAP_ANIM_BUDGET.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::STREAMING_POOL_MESHES)) {
                SNAP_MESH_POOL_MB.store(v as u32, Ordering::Release);
            }
        }
    }

    pub fn refresh_readonly_cvar_snapshot() {
        let base = EXE_BASE.load(Ordering::Acquire);
        if base != 0 {
            unsafe { refresh_cvar_snapshot_readonly_at(base) };
        }
    }

    unsafe extern "C" fn detour_apply_settings(this: *mut c_void, check_cmdline: u8) {
        let orig_addr = ORIG_APPLY_SETTINGS.load(Ordering::Acquire);
        if orig_addr != 0 {
            let orig: unsafe extern "C" fn(*mut c_void, u8) =
                unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(this, check_cmdline) };
        }
        APPLY_SETTINGS_CALLS.fetch_add(1, Ordering::Relaxed);
        unsafe { enforce_cvars_on_game_thread(true) };
    }

    unsafe extern "C" fn detour_set_res_scale(this: *mut c_void, scale: f32) {
        let dlss_lock = DLSS_LOCK_ACTIVE.load(Ordering::Acquire);
        let target_sp = f32::from_bits(TARGET_SCREEN_PCT_BITS.load(Ordering::Acquire));
        let mut effective = scale;
        if dlss_lock {
            let want = (target_sp / HookConfig::RES_SCALE_MULTIPLIER).clamp(0.01, 1.0);
            if (scale - want).abs() > 0.005 {
                effective = want;
                RES_SCALE_OVERRIDES.fetch_add(1, Ordering::Relaxed);
            }
        }
        let orig_addr = ORIG_SET_RES_SCALE.load(Ordering::Acquire);
        if orig_addr != 0 {
            let orig: unsafe extern "C" fn(*mut c_void, f32) =
                unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(this, effective) };
        }
        // If target_sp > 85.0 (clamped by 0x06494E80's *85.0 cap), enforce exact target directly.
        if dlss_lock && target_sp > HookConfig::RES_SCALE_MULTIPLIER {
            let base = EXE_BASE.load(Ordering::Acquire);
            if base != 0 {
                unsafe {
                    let icvar = cvar_ptr(base, cvar_rvas::SCREEN_PERCENTAGE);
                    cvar_set_float(base, icvar, target_sp);
                }
            }
        }
    }

    unsafe extern "C" fn detour_enable_dlss(enable: u8) {
        let base = EXE_BASE.load(Ordering::Acquire);
        let dlss_lock = DLSS_LOCK_ACTIVE.load(Ordering::Acquire);
        let mut effective = enable;
        if dlss_lock && enable == 0 {
            effective = 1;
            DLSS_DISABLE_BLOCKED.fetch_add(1, Ordering::Relaxed);
        }
        let orig_addr = ORIG_ENABLE_DLSS.load(Ordering::Acquire);
        if orig_addr != 0 {
            let orig: unsafe extern "C" fn(u8) = unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(effective) };
        }
        if dlss_lock && base != 0 {
            let target_sp = f32::from_bits(TARGET_SCREEN_PCT_BITS.load(Ordering::Acquire));
            unsafe {
                let icvar = cvar_ptr(base, cvar_rvas::SCREEN_PERCENTAGE);
                cvar_set_float(base, icvar, target_sp);
            }
        }
    }

    unsafe fn read_fstring(fstr_ptr: *const c_void) -> String {
        if fstr_ptr.is_null() {
            return String::new();
        }
        let data = unsafe { *(fstr_ptr as *const *const u16) };
        let num = unsafe { *((fstr_ptr as *const u8).add(8) as *const i32) };
        if data.is_null() || num <= 1 || num > 4096 {
            return String::new();
        }
        let slice = unsafe { std::slice::from_raw_parts(data, (num - 1) as usize) };
        String::from_utf16_lossy(slice)
    }

    unsafe extern "C" fn detour_shooter_browse(
        this: *mut c_void,
        world_ctx: *mut c_void,
        url: *const c_void,
        error: *mut c_void,
    ) -> i32 {
        let proto = if !url.is_null() { unsafe { read_fstring(url) } } else { String::new() };
        let host = if !url.is_null() { unsafe { read_fstring((url as *const u8).add(0x10).cast()) } } else { String::new() };
        let port = if !url.is_null() { unsafe { *((url as *const u8).add(0x20) as *const i32) } } else { 0 };
        let valid = if !url.is_null() { unsafe { *((url as *const u8).add(0x24) as *const i32) } } else { 0 };
        let map = if !url.is_null() { unsafe { read_fstring((url as *const u8).add(0x28).cast()) } } else { String::new() };
        let orig_addr = ORIG_SHOOTER_BROWSE.load(Ordering::Acquire);
        let rc = if orig_addr != 0 {
            let orig: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, *mut c_void) -> i32 =
                unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(this, world_ctx, url, error) }
        } else {
            1
        };
        let err = unsafe { read_fstring(error) };
        eprintln!(
            "[asa-client-prof] Browse(proto='{proto}', host='{host}', port={port}, valid={valid}, map='{map}') -> rc={rc} err='{err}'"
        );
        rc
    }

    unsafe extern "C" fn detour_broadcast_travel_failure(
        this: *mut c_void,
        world: *mut c_void,
        failure_type: i32,
        error: *const c_void,
    ) {
        let err = unsafe { read_fstring(error) };
        eprintln!(
            "[asa-client-prof] BroadcastTravelFailure(type={failure_type}, err='{err}')"
        );
        let orig_addr = ORIG_BROADCAST_TRAVEL_FAILURE.load(Ordering::Acquire);
        if orig_addr != 0 {
            let orig: unsafe extern "C" fn(*mut c_void, *mut c_void, i32, *const c_void) =
                unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(this, world, failure_type, error) };
        }
    }

    unsafe extern "C" fn detour_broadcast_network_failure(
        this: *mut c_void,
        world: *mut c_void,
        net_driver: *mut c_void,
        failure_type: i32,
        error: *const c_void,
    ) {
        let err = unsafe { read_fstring(error) };
        eprintln!(
            "[asa-client-prof] BroadcastNetworkFailure(type={failure_type}, net_driver={net_driver:p}, err='{err}')"
        );
        let orig_addr = ORIG_BROADCAST_NETWORK_FAILURE.load(Ordering::Acquire);
        if orig_addr != 0 {
            let orig: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                i32,
                *const c_void,
            ) = unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(this, world, net_driver, failure_type, error) };
        }
    }

    unsafe extern "C" fn detour_net_close_result(this: *mut c_void, reason: u32) -> *mut c_void {
        let base = EXE_BASE.load(Ordering::Acquire);
        let mut frames = [std::ptr::null_mut::<c_void>(); 6];
        let n = unsafe { RtlCaptureStackBackTrace(1, 6, frames.as_mut_ptr(), std::ptr::null_mut()) };
        let mut stack_s = String::new();
        for f in &frames[..n as usize] {
            let addr = *f as usize;
            if addr > base && addr - base < 0x1000_0000 {
                stack_s.push_str(&format!("0x{:x} ", addr - base));
            }
        }
        eprintln!("[asa-client-prof] FNetCloseResult(reason={reason}) callers=[{}]", stack_s.trim());
        let orig_addr = ORIG_NET_CLOSE_RESULT.load(Ordering::Acquire);
        if orig_addr != 0 {
            let orig: unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void =
                unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(this, reason) }
        } else {
            this
        }
    }

    static AUTO_CONNECT_SENT: AtomicBool = AtomicBool::new(false);
    static AUTO_CONNECT_HELPERS_OK: AtomicBool = AtomicBool::new(false);

    unsafe fn maybe_trigger_auto_connect(engine: *mut c_void, tick: u64) {
        // Wait until MainMenu is ticking stably (~600 ticks, ~7s after boot) so Steam/EOS & viewport are ready.
        if tick < 600 || !AUTO_CONNECT_HELPERS_OK.load(Ordering::Acquire) {
            return;
        }
        if AUTO_CONNECT_SENT.load(Ordering::Acquire) {
            return;
        }
        let target = match std::env::var("ASA_CONNECT_URL") {
            Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
            _ => {
                AUTO_CONNECT_SENT.store(true, Ordering::Release);
                return;
            }
        };
        let base = EXE_BASE.load(Ordering::Acquire);
        if base == 0 || engine.is_null() {
            return;
        }
        let get_world: unsafe extern "C" fn(*mut c_void) -> *mut c_void =
            unsafe { std::mem::transmute(base + helpers::ENGINE_GET_WORLD_RVA as usize) };
        let world = unsafe { get_world(engine) };
        if world.is_null() {
            if tick == 600 || (tick % 600) == 0 {
                eprintln!("[asa-client-prof] auto_connect waiting: tick={tick} world=null");
            }
            return;
        }
        if AUTO_CONNECT_SENT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let get_glog: unsafe extern "C" fn() -> *mut c_void =
            unsafe { std::mem::transmute(base + helpers::GET_GLOG_RVA as usize) };
        let glog = unsafe { get_glog() };
        if glog.is_null() {
            eprintln!("[asa-client-prof] auto_connect aborted: glog=null");
            return;
        }
        let vt = unsafe { *(engine as *const usize) };
        if vt == 0 {
            eprintln!("[asa-client-prof] auto_connect aborted: vt=0");
            return;
        }
        let handle_open_addr =
            unsafe { *((vt + helpers::UENGINE_VTABLE_HANDLE_OPEN_OFF) as *const usize) };
        if handle_open_addr == 0 {
            eprintln!("[asa-client-prof] auto_connect aborted: handle_open_addr=0");
            return;
        }
        let handle_open: unsafe extern "C" fn(
            *mut c_void,
            *const u16,
            *mut c_void,
            *mut c_void,
        ) -> u8 = unsafe { std::mem::transmute(handle_open_addr) };
        let mut wide: Vec<u16> = target.encode_utf16().collect();
        wide.push(0);
        let rva = handle_open_addr.saturating_sub(base);
        eprintln!(
            "[asa-client-prof] auto_connect invoking HandleOpenCommand(target='{target}', tick={tick}, world={world:p}, fn_rva=0x{rva:x})"
        );
        let rc = unsafe { handle_open(engine, wide.as_ptr(), glog, world) };
        eprintln!("[asa-client-prof] auto_connect HandleOpenCommand returned rc={rc}");
    }

    unsafe extern "C" fn detour_engine_tick(
        this: *mut c_void,
        delta_seconds: f32,
        idle_mode: u8,
    ) {
        let tick = TICK_COUNT.fetch_add(1, Ordering::Relaxed);
        // Enforce once on first tick and verify every 60 frames (~1 Hz) on the GameThread.
        if tick == 0 || (tick % 60) == 0 {
            unsafe { enforce_cvars_on_game_thread(tick == 0) };
        }
        let orig_addr = ORIG_ENGINE_TICK.load(Ordering::Acquire);
        if orig_addr != 0 {
            let orig: unsafe extern "C" fn(*mut c_void, f32, u8) =
                unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(this, delta_seconds, idle_mode) };
        }
        unsafe { maybe_trigger_auto_connect(this, tick) };
    }

    /// Install verified hooks once (outside DllMain loader lock, gated on `-NoBattlEye` + PE identity + zero-downgrade validation).
    pub fn ensure_hooks_installed() {
        if !crate::asa_client_prof_is_active_internal() {
            return;
        }
        if INSTALLED_ONCE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        if validate_client_cvar_table().is_err() {
            return;
        }
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        if !verify_pe64_identity(base) {
            return;
        }
        // Verify helper prologues before touching any code.
        unsafe {
            let sf = std::slice::from_raw_parts(
                (base + helpers::CVAR_SET_FLOAT_RVA as usize) as *const u8,
                helpers::CVAR_SET_FLOAT_PROLOGUE.len(),
            );
            let si = std::slice::from_raw_parts(
                (base + helpers::CVAR_SET_INT_RVA as usize) as *const u8,
                helpers::CVAR_SET_INT_PROLOGUE.len(),
            );
            if sf != helpers::CVAR_SET_FLOAT_PROLOGUE || si != helpers::CVAR_SET_INT_PROLOGUE {
                return;
            }
            let gw = std::slice::from_raw_parts(
                (base + helpers::ENGINE_GET_WORLD_RVA as usize) as *const u8,
                helpers::ENGINE_GET_WORLD_PROLOGUE.len(),
            );
            let gl = std::slice::from_raw_parts(
                (base + helpers::GET_GLOG_RVA as usize) as *const u8,
                helpers::GET_GLOG_PROLOGUE.len(),
            );
            let auto_ok = gw == helpers::ENGINE_GET_WORLD_PROLOGUE
                && gl == helpers::GET_GLOG_PROLOGUE;
            AUTO_CONNECT_HELPERS_OK.store(auto_ok, Ordering::Release);
            if std::env::var("ASA_CONNECT_URL").ok().as_deref().is_some_and(|s| !s.trim().is_empty()) {
                eprintln!("[asa-client-prof] auto_connect helpers_ok={auto_ok}");
            }
        }

        let cfg = HookConfig::from_env();
        EXE_BASE.store(base, Ordering::Release);
        HOOKS_ACTIVE.store(cfg.hooks_enabled, Ordering::Release);
        DLSS_LOCK_ACTIVE.store(cfg.dlss_quality_lock, Ordering::Release);
        TARGET_SCREEN_PCT_BITS.store(cfg.target_screen_pct.to_bits(), Ordering::Release);

        // Opt-in local direct-IP MP compat (`ASA_ALLOW_LOCAL_MP=1`): verify 17-byte prologue of
        // `FNetworkVersion::IsNetworkCompatible` (0x016D7150) and patch `mov al, 1; ret`.
        if is_local_mp_compat_requested(std::env::var("ASA_ALLOW_LOCAL_MP").ok().as_deref()) {
            unsafe {
                let target = base + PATCH_IS_NETWORK_COMPATIBLE.rva as usize;
                let cur = std::slice::from_raw_parts(
                    target as *const u8,
                    PATCH_IS_NETWORK_COMPATIBLE.expected_bytes.len(),
                );
                let matched = cur == PATCH_IS_NETWORK_COMPATIBLE.expected_bytes;
                let mut patched = false;
                if matched {
                    let mut old_prot = 0u32;
                    if VirtualProtect(
                        target as *const c_void,
                        LOCAL_MP_COMPAT_PATCH.len(),
                        PAGE_EXECUTE_READWRITE,
                        &mut old_prot,
                    ) != 0
                    {
                        std::ptr::copy_nonoverlapping(
                            LOCAL_MP_COMPAT_PATCH.as_ptr(),
                            target as *mut u8,
                            LOCAL_MP_COMPAT_PATCH.len(),
                        );
                        VirtualProtect(
                            target as *const c_void,
                            LOCAL_MP_COMPAT_PATCH.len(),
                            old_prot,
                            &mut old_prot,
                        );
                        FlushInstructionCache(
                            GetCurrentProcess(),
                            target as *const c_void,
                            LOCAL_MP_COMPAT_PATCH.len(),
                        );
                        patched = true;
                    }
                }
                eprintln!("[asa-client-prof] local_mp IsNetworkCompatible matched={matched} patched={patched}");
                let eos_target = base + PATCH_EOS_IP_CONN_SKIP_CLOSE.rva as usize;
                let eos_cur = std::slice::from_raw_parts(
                    eos_target as *const u8,
                    PATCH_EOS_IP_CONN_SKIP_CLOSE.expected_bytes.len(),
                );
                let eos_matched = eos_cur == PATCH_EOS_IP_CONN_SKIP_CLOSE.expected_bytes;
                let mut eos_patched = false;
                if eos_matched {
                    let jmp_addr = eos_target + 3;
                    let mut old_prot = 0u32;
                    if VirtualProtect(
                        jmp_addr as *const c_void,
                        EOS_IP_CONN_JMP_PATCH.len(),
                        PAGE_EXECUTE_READWRITE,
                        &mut old_prot,
                    ) != 0
                    {
                        std::ptr::copy_nonoverlapping(
                            EOS_IP_CONN_JMP_PATCH.as_ptr(),
                            jmp_addr as *mut u8,
                            EOS_IP_CONN_JMP_PATCH.len(),
                        );
                        VirtualProtect(
                            jmp_addr as *const c_void,
                            EOS_IP_CONN_JMP_PATCH.len(),
                            old_prot,
                            &mut old_prot,
                        );
                        FlushInstructionCache(
                            GetCurrentProcess(),
                            jmp_addr as *const c_void,
                            EOS_IP_CONN_JMP_PATCH.len(),
                        );
                        eos_patched = true;
                    }
                }
                eprintln!("[asa-client-prof] local_mp EosIpConnSkipClose matched={eos_matched} patched={eos_patched}");
                let browse_ok = install_detour(
                    base,
                    &HOOK_SHOOTER_BROWSE,
                    detour_shooter_browse as *const () as usize,
                    &ORIG_SHOOTER_BROWSE,
                );
                let tf_ok = install_detour(
                    base,
                    &HOOK_BROADCAST_TRAVEL_FAILURE,
                    detour_broadcast_travel_failure as *const () as usize,
                    &ORIG_BROADCAST_TRAVEL_FAILURE,
                );
                let nf_ok = install_detour(
                    base,
                    &HOOK_BROADCAST_NETWORK_FAILURE,
                    detour_broadcast_network_failure as *const () as usize,
                    &ORIG_BROADCAST_NETWORK_FAILURE,
                );
                let nc_ok = install_detour(
                    base,
                    &HOOK_NET_CLOSE_RESULT,
                    detour_net_close_result as *const () as usize,
                    &ORIG_NET_CLOSE_RESULT,
                );
                eprintln!("[asa-client-prof] local_mp hooks browse_ok={browse_ok} travel_fail_ok={tf_ok} net_fail_ok={nf_ok} net_close_ok={nc_ok}");
            }
        }

        // Even when `ASA_CLIENT_HOOKS=0` (clean A/B baseline), install only `UShooterEngine::Tick`
        // read-only observer if requested? No: for clean baseline keep ZERO code patches when `ASA_CLIENT_HOOKS=0`!
        if !cfg.hooks_enabled {
            return;
        }

        let mut installed = 0u32;
        unsafe {
            if install_detour(
                base,
                &HOOK_APPLY_SETTINGS,
                detour_apply_settings as *const () as usize,
                &ORIG_APPLY_SETTINGS,
            ) {
                installed += 1;
            }
            if install_detour(
                base,
                &HOOK_SET_RES_SCALE,
                detour_set_res_scale as *const () as usize,
                &ORIG_SET_RES_SCALE,
            ) {
                installed += 1;
            }
            if install_detour(
                base,
                &HOOK_ENABLE_DLSS,
                detour_enable_dlss as *const () as usize,
                &ORIG_ENABLE_DLSS,
            ) {
                installed += 1;
            }
            if install_detour(
                base,
                &HOOK_ENGINE_TICK,
                detour_engine_tick as *const () as usize,
                &ORIG_ENGINE_TICK,
            ) {
                installed += 1;
            }
        }
        HOOKS_INSTALLED_COUNT.store(installed, Ordering::Release);
    }
}

pub fn ensure_hooks_installed() {
    #[cfg(windows)]
    win_hooks::ensure_hooks_installed();
}

pub fn refresh_readonly_cvar_snapshot() {
    #[cfg(windows)]
    win_hooks::refresh_readonly_cvar_snapshot();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::fs::File;
    use std::io::{Read, Seek, SeekFrom};
    use std::path::PathBuf;

    #[test]
    fn client_cvar_table_passes_zero_downgrade_validator_and_has_unique_rv_as() {
        assert!(validate_client_cvar_table().is_ok());
        assert!(CLIENT_CVAR_TABLE.len() >= 30);

        let mut names = HashSet::new();
        let mut wrappers = HashSet::new();
        for c in CLIENT_CVAR_TABLE {
            assert!(
                !c.name.eq_ignore_ascii_case("r.EarlyZPassMovable"),
                "r.EarlyZPassMovable was removed in UE 5.8.3"
            );
            assert!(names.insert(c.name), "duplicate CVar name: {}", c.name);
            assert!(
                wrappers.insert(c.wrapper_rva),
                "duplicate wrapper RVA 0x{:08X} for {}",
                c.wrapper_rva,
                c.name
            );
            assert!(c.ctor_rva > 0x0100_0000);
        }
    }

    #[test]
    fn hook_config_parses_env_and_computes_dlss_overrides() {
        let def = HookConfig::from_env_fn(|_| None);
        assert!(def.hooks_enabled);
        assert!(def.dlss_quality_lock);
        assert!((def.target_screen_pct - 66.7).abs() < 1e-4);
        assert!((def.effective_resolution_scale(1.0) * 85.0 - 66.7).abs() < 1e-3);
        assert!(def.effective_dlss_enable(false));

        let mut env_native = HashMap::new();
        env_native.insert("ASA_CLIENT_HOOKS", "1".to_string());
        env_native.insert("ASA_CLIENT_DLSS", "0".to_string());
        let native = HookConfig::from_env_fn(|k| env_native.get(k).cloned());
        assert!(native.hooks_enabled);
        assert!(!native.dlss_quality_lock);
        assert!((native.effective_resolution_scale(1.0) - 1.0).abs() < 1e-6);
        assert!(!native.effective_dlss_enable(false));

        let mut env_off = HashMap::new();
        env_off.insert("ASA_CLIENT_HOOKS", "0".to_string());
        let off = HookConfig::from_env_fn(|k| env_off.get(k).cloned());
        assert!(!off.hooks_enabled);
        assert!(!off.dlss_quality_lock);

        let mut env_custom = HashMap::new();
        env_custom.insert("ASA_SCREEN_PERCENTAGE", "58.0".to_string());
        let custom = HookConfig::from_env_fn(|k| env_custom.get(k).cloned());
        assert!((custom.effective_resolution_scale(1.0) * 85.0 - 58.0).abs() < 1e-3);
    }

    #[test]
    fn trampoline_builder_relocates_rip_relative_set_res_scale_prologue_accurately() {
        let orig_addr: usize = 0x1_4649_4E80;
        let tramp_addr: usize = 0x1_3F00_0000; // within +/-2 GB of target 0x1_4D04_8BB4
        let tramp = build_trampoline_bytes(
            orig_addr,
            tramp_addr,
            HOOK_SET_RES_SCALE.expected_bytes,
            HOOK_SET_RES_SCALE.rip_rel,
        )
        .expect("trampoline build must succeed");
        assert_eq!(tramp.len(), HOOK_SET_RES_SCALE.expected_bytes.len() + 14);

        // Verify relocated disp32 resolves to exact original RIP target 0x1_4D04_8BB4.
        let new_disp = i32::from_le_bytes(tramp[10..14].try_into().unwrap());
        let resolved = (tramp_addr + 14).wrapping_add_signed(new_disp as isize);
        assert_eq!(resolved, 0x1_4D04_8BB4);

        // Verify trailing FF 25 00 00 00 00 <resume>
        assert_eq!(&tramp[14..20], &[0xFF, 0x25, 0, 0, 0, 0]);
        let resume = u64::from_le_bytes(tramp[20..28].try_into().unwrap());
        assert_eq!(resume, (orig_addr + 14) as u64);

        // Out-of-range trampoline (>2GB away) must fail cleanly instead of silently truncating.
        let far_err = build_trampoline_bytes(
            orig_addr,
            0x7FFF_0000_0000,
            HOOK_SET_RES_SCALE.expected_bytes,
            HOOK_SET_RES_SCALE.rip_rel,
        );
        assert!(far_err.is_err());
    }

    #[test]
    fn abs_jmp14_patch_pads_to_exact_prologue_len() {
        let p = build_abs_jmp14_patch(0x7FFE_1234_5678, 16).unwrap();
        assert_eq!(p.len(), 16);
        assert_eq!(&p[0..6], &[0xFF, 0x25, 0, 0, 0, 0]);
        assert_eq!(u64::from_le_bytes(p[6..14].try_into().unwrap()), 0x7FFE_1234_5678);
        assert_eq!(&p[14..16], &[0x90, 0x90]);
    }

    /// Minimal offline PE64 section mapper for verifying every RVA & prologue against the real shipped `ArkAscended.exe`.
    fn rva_to_file_offset(sections: &[(u32, u32, u32, u32)], rva: u32) -> Option<u64> {
        for &(va, vsz, raw_ptr, raw_sz) in sections {
            let span = vsz.max(raw_sz);
            if rva >= va && rva < va.saturating_add(span) {
                let off = rva - va;
                if off < raw_sz {
                    return Some((raw_ptr + off) as u64);
                }
            }
        }
        None
    }

    #[test]
    fn offline_verify_all_client_hook_prologues_and_cvar_ctors_against_arkascended_exe() {
        let candidate = std::env::var("ASA_CLIENT_EXE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                PathBuf::from(
                    r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe",
                )
            });
        if !candidate.is_file() {
            // Skip cleanly on machines without the local ASA install.
            return;
        }
        let mut f = File::open(&candidate).expect("open ArkAscended.exe");
        let mut hdr = [0u8; 0x1000];
        f.read_exact(&mut hdr).expect("read PE headers");
        assert_eq!(u16::from_le_bytes(hdr[0..2].try_into().unwrap()), 0x5A4D);
        let pe_off = u32::from_le_bytes(hdr[0x3C..0x40].try_into().unwrap()) as usize;
        assert_eq!(&hdr[pe_off..pe_off + 4], b"PE\0\0");

        let nsec = u16::from_le_bytes(hdr[pe_off + 6..pe_off + 8].try_into().unwrap()) as usize;
        let ts = u32::from_le_bytes(hdr[pe_off + 8..pe_off + 12].try_into().unwrap());
        let opt_sz = u16::from_le_bytes(hdr[pe_off + 20..pe_off + 22].try_into().unwrap()) as usize;
        let opt = pe_off + 24;
        let ep = u32::from_le_bytes(hdr[opt + 16..opt + 20].try_into().unwrap());
        let img_sz = u32::from_le_bytes(hdr[opt + 56..opt + 60].try_into().unwrap());

        assert_eq!(ts, CLIENT_EXPECTED_TIMESTAMP, "ArkAscended.exe TimeDateStamp mismatch");
        assert_eq!(img_sz, CLIENT_EXPECTED_IMAGE_SIZE, "ArkAscended.exe SizeOfImage mismatch");
        assert_eq!(ep, CLIENT_EXPECTED_ENTRY_RVA, "ArkAscended.exe EntryPointRVA mismatch");

        let sec_base = opt + opt_sz;
        let mut sections = Vec::with_capacity(nsec);
        for i in 0..nsec {
            let s = sec_base + i * 40;
            let vsz = u32::from_le_bytes(hdr[s + 8..s + 12].try_into().unwrap());
            let va = u32::from_le_bytes(hdr[s + 12..s + 16].try_into().unwrap());
            let rsz = u32::from_le_bytes(hdr[s + 16..s + 20].try_into().unwrap());
            let rptr = u32::from_le_bytes(hdr[s + 20..s + 24].try_into().unwrap());
            sections.push((va, vsz, rptr, rsz));
        }

        let mut read_at_rva = |rva: u32, len: usize| -> Vec<u8> {
            let off = rva_to_file_offset(&sections, rva)
                .unwrap_or_else(|| panic!("RVA 0x{rva:08X} not mapped in PE sections"));
            f.seek(SeekFrom::Start(off)).unwrap();
            let mut buf = vec![0u8; len];
            f.read_exact(&mut buf).unwrap();
            buf
        };

        // 1. Verify all 4 detour prologues + opt-in local-MP patches/hooks byte-for-byte.
        for h in ALL_CLIENT_HOOKS.iter().chain(
            [
                &PATCH_IS_NETWORK_COMPATIBLE,
                &PATCH_EOS_IP_CONN_SKIP_CLOSE,
                &HOOK_SHOOTER_BROWSE,
                &HOOK_BROADCAST_TRAVEL_FAILURE,
                &HOOK_BROADCAST_NETWORK_FAILURE,
                &HOOK_NET_CLOSE_RESULT,
            ]
            .into_iter(),
        ) {
            let actual = read_at_rva(h.rva, h.expected_bytes.len());
            assert_eq!(
                actual.as_slice(),
                h.expected_bytes,
                "hook prologue mismatch for {} @ 0x{:08X}",
                h.name,
                h.rva
            );
        }

        // 2. Verify IConsoleVariable::Set(float), Set(int32) helper prologues & 0x06494E80's 85.0f multiplier.
        assert_eq!(
            read_at_rva(helpers::CVAR_SET_FLOAT_RVA, helpers::CVAR_SET_FLOAT_PROLOGUE.len()),
            helpers::CVAR_SET_FLOAT_PROLOGUE
        );
        assert_eq!(
            read_at_rva(helpers::CVAR_SET_INT_RVA, helpers::CVAR_SET_INT_PROLOGUE.len()),
            helpers::CVAR_SET_INT_PROLOGUE
        );
        assert_eq!(
            read_at_rva(
                helpers::ENGINE_GET_WORLD_RVA,
                helpers::ENGINE_GET_WORLD_PROLOGUE.len()
            ),
            helpers::ENGINE_GET_WORLD_PROLOGUE
        );
        assert_eq!(
            read_at_rva(helpers::GET_GLOG_RVA, helpers::GET_GLOG_PROLOGUE.len()),
            helpers::GET_GLOG_PROLOGUE
        );
        let mul_bytes = read_at_rva(0x0D04_AF98, 4);
        let mul_f32 = f32::from_le_bytes(mul_bytes.try_into().unwrap());
        assert!(
            (mul_f32 - HookConfig::RES_SCALE_MULTIPLIER).abs() < 1e-4,
            "0x0D04AF98 multiplier mismatch: got {mul_f32}"
        );

        // 3. Verify EVERY CVar ctor function actually references its claimed `.data` wrapper_rva!
        // Scans the 256-byte ctor body for RIP-relative disp32 resolving to `wrapper_rva` (or `wrapper_rva + 8`).
        for c in CLIENT_CVAR_TABLE {
            let code = read_at_rva(c.ctor_rva, 256);
            let mut found = false;
            for pos in 0..code.len().saturating_sub(4) {
                let disp = i32::from_le_bytes(code[pos..pos + 4].try_into().unwrap());
                let target = (c.ctor_rva as i64) + (pos as i64) + 4 + (disp as i64);
                if target == c.wrapper_rva as i64 || target == (c.wrapper_rva as i64 + 8) {
                    found = true;
                    break;
                }
            }
            assert!(
                found,
                "CVar '{}' ctor @ 0x{:08X} does not reference wrapper_rva 0x{:08X}",
                c.name, c.ctor_rva, c.wrapper_rva
            );
        }
    }
}

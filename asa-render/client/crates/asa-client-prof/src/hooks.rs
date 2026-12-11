// hooks.rs — -NoBattlEye-gated native UE 5.8.3 client hooks & live CVar enforcer for ArkAscended.exe (ARK 98.15, BuildID 26821536).
// Enforces: (1) Tensor-core DLSS Quality lock (defeats AShooterGameUserSettings::ApplySettings & SetDLSSMode spawn reset of r.ScreenPercentage),
// (2) binary-verified `[!CanSee] -> Zero Work` GPU/CPU CVars across all 5 domains with ZERO visual/feature downgrades,
// (3) 1 Hz GameThread watchdog & lock-free CVar telemetry snapshot for runtime.rs JSONL proof.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::visibility::{DomainTag, VerifiedCvarSpec, validate_zero_downgrade_cvars};

/// Verified PE64 identity of `ArkAscended.exe` (Steam BuildID 26821536, ARK 98.15, UE 5.8.3).
/// Sourced directly from generated `asa_sdk` so any game patch triggers compile-time drift detection.
pub const CLIENT_EXPECTED_TIMESTAMP: u32 = asa_sdk::CLIENT_EXE_TIMESTAMP;
pub const CLIENT_EXPECTED_IMAGE_SIZE: u32 = asa_sdk::CLIENT_EXE_SIZE;
pub const CLIENT_EXPECTED_ENTRY_RVA: u32 = 0x0A6E_388C;

/// Verified engine helper RVAs & prologues in `ArkAscended.exe` (`98.15`).
pub mod helpers {
    /// `IConsoleVariable::Set(float, const FConsoleVariableSetByFlags&)`
    pub const CVAR_SET_FLOAT_RVA: u32 = 0x018A_FA40;
    pub const CVAR_SET_FLOAT_PROLOGUE: &[u8] = &[0x40, 0x53, 0x56, 0x57, 0x41, 0x56, 0x48, 0x83, 0xEC, 0x48];

    /// `IConsoleVariable::Set(int32, const FConsoleVariableSetByFlags&)`
    pub const CVAR_SET_INT_RVA: u32 = 0x019C_8080;
    pub const CVAR_SET_INT_PROLOGUE: &[u8] = &[0x40, 0x53, 0x56, 0x57, 0x41, 0x56, 0x48, 0x83, 0xEC, 0x48];

    /// `IConsoleVariable` vtable byte offsets (verified at `0x04C33990` & `0x034EFA1C`).
    pub const ICVAR_VTABLE_GET_INT_OFF: usize = 0xC8;
    pub const ICVAR_VTABLE_GET_FLOAT_OFF: usize = 0xD0;

    /// Offset of `IConsoleVariable*` inside both `TAutoConsoleVariable<T>` and `FAutoConsoleVariableRef`.
    pub const CVAR_WRAPPER_PTR_OFF: usize = 0x08;

    /// `UDLSSLibrary::IsDLSSSupported` cached-queried flag (`0x04C14A90`, 1 = queried, NOT support status!).
    pub const DLSS_SUPPORTED_FLAG_RVA: u32 = 0x0DF5_9A31;
    /// Actual `EDLSSSupport` enum (`0x04C14A3E`, `0 = Supported`, `1..7 = Unsupported/Driver/HW`).
    pub const DLSS_SUPPORT_ENUM_RVA: u32 = 0x0D9F_C8D1;
    /// Actual current `UDLSSMode` enum (`0x04C14757`).
    pub const DLSS_MODE_ENUM_RVA: u32 = 0x0D9F_C8B8;

    /// `ECVF_SetByConsole` priority (matches `0x06494EE0` & `0x04C339B3` so GameSetting/Scalability cannot override).
    pub const ECVF_SET_BY_CONSOLE: u32 = 0x0E00_0000;

    /// `UEngine::GetCurrentPlayWorld(UEngine* this) -> UWorld*` (iterates `WorldList` at `+0x12C0`).
    pub const ENGINE_GET_WORLD_RVA: u32 = 0x0386_FA40;
    pub const ENGINE_GET_WORLD_PROLOGUE: &[u8] = &[
        0x48, 0x8B, 0x91, 0xC0, 0x12, 0x00, 0x00, 0x45, 0x33, 0xC0, 0x48, 0x63, 0x81, 0xC8, 0x12, 0x00, 0x00,
    ];

    /// `FOutputDeviceRedirector::Get() -> FOutputDevice*` (`*GLog`, verified at `0x0639DCEC`).
    pub const GET_GLOG_RVA: u32 = 0x016D_90B0;
    pub const GET_GLOG_PROLOGUE: &[u8] = &[
        0x48, 0x83, 0xEC, 0x28, 0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0xB9, 0x04, 0x01,
    ];

    /// `UEngine::HandleOpenCommand(UEngine* this, const TCHAR* Cmd, FOutputDevice& Ar, UWorld* InWorld)`
    /// vtable byte offset verified at `0x03864BDA` (`call qword ptr [rax+4D0h]` under `L"OPEN"`).
    pub const UENGINE_VTABLE_HANDLE_OPEN_OFF: usize = 0x4D0;

    /// `IConsoleManager::Get() -> IConsoleManager*` (`0x01560A10`, 20B, 14,025 callers).
    pub const ICONSOLE_MANAGER_GET_RVA: u32 = 0x0156_0A10;
    pub const ICONSOLE_MANAGER_GET_PROLOGUE: &[u8] = &[
        0x48, 0x83, 0xEC, 0x38, 0x48, 0x8B, 0x05, 0xB5, 0x95, 0x7D, 0x0C, 0x48, 0x85, 0xC0,
    ];
    /// `IConsoleManager::FindConsoleVariable(const TCHAR* Name, bool bTrackFrequentCalls)` vtable offset (`0x04C0EF41`).
    pub const ICONSOLE_MANAGER_FIND_CVAR_VTABLE_OFF: usize = 0xE0;
    /// `GRHIVendorId` (`0x0DDBE7A8`, `0x10DE` = NVIDIA).
    pub const GRHI_VENDOR_ID_RVA: u32 = 0x0DDB_E7A8;
    /// `NGXD3D12RHI` Proton/Wine device QueryInterface flag (`0x0DF59079`).
    pub const NGX_PROTON_FLAG_RVA: u32 = 0x0DF5_9079;
    /// `GetDefault<UDLSSSettings>() -> UDLSSSettings*` (`0x04C102B0`; `+0x31` = `bEnableDLSSD3D12`).
    pub const GET_DLSS_SETTINGS_RVA: u32 = 0x04C1_02B0;
    /// `GTexturePoolSize` (`0x0DDBE890`, `i64` bytes — effective streaming pool size computed by UE 5.8.3).
    pub const GTEXTURE_POOL_SIZE_RVA: u32 = 0x0DDB_E890;
    /// `GAllocatedTexturePoolSize` (`0x0DDBE898`, `i64` bytes — current streaming pool allocation).
    pub const GTEXTURE_POOL_ALLOC_RVA: u32 = 0x0DDB_E898;
    /// `GPoolSizeVRAMPercentage` (`0x0DDBE8C0`, `i32` percent).
    pub const GPOOL_SIZE_VRAM_PCT_RVA: u32 = 0x0DDB_E8C0;
    /// `GAverageMS` (`0x0DEF5218`, `f32` ms — updated by UE5 AND by FSR 3.1 FI when `UpdateGlobalFrameTime=1`).
    pub const GAVERAGE_MS_RVA: u32 = 0x0DEF_5218;
    /// `GAverageFPS` (`0x0DEF5258`, `f32` fps — includes FSR 3.1 interpolated frames when `UpdateGlobalFrameTime=1`).
    pub const GAVERAGE_FPS_RVA: u32 = 0x0DEF_5258;
    /// `FFXFrameInterpolation` smoothed displayed FPS (`0x0DF59C10`, `f32`) & ms (`0x0DF59C14`, `f32`, verified at `0x04C18DB0`).
    pub const FFX_FI_AVG_FPS_RVA: u32 = 0x0DF5_9C10;
    pub const FFX_FI_AVG_MS_RVA: u32 = 0x0DF5_9C14;
    /// Active D3D12 barrier implementation written by `D3D12Adapter.cpp` at `0x049339B6` (`0 = Legacy`, `1 = Enhanced`).
    pub const D3D12_ACTIVE_BARRIER_MODE_RVA: u32 = 0x0D9F_AF98;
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
        0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57,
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
        0x48, 0x89, 0x7C, 0x24, 0x18, 0x55, 0x48, 0x8B, 0xEC, 0x48, 0x83, 0xEC, 0x60, 0x0F, 0xB6, 0xF9,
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

/// `SetFSRFIEnabled(bool bEnabled)` (`0x04C35240`, 18 RIP-free prologue bytes).
/// Blocks Wildcard's `EGFGSRManager` (`0x064A7490`) from resetting `r.FidelityFX.FI.Enabled` to `0`
/// ONLY when opt-in `ASA_FRAME_GEN=1` is active (default OFF!).
pub const HOOK_SET_FSR_FI_ENABLED: ClientDetourSpec = ClientDetourSpec {
    name: "SetFSRFIEnabled",
    rva: 0x04C3_5240,
    expected_bytes: &[
        0x40, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0x0F, 0xB6, 0xD9,
    ],
    rip_rel: None,
};

pub const ALL_CLIENT_HOOKS: &[ClientDetourSpec] = &[
    HOOK_APPLY_SETTINGS,
    HOOK_SET_RES_SCALE,
    HOOK_ENABLE_DLSS,
    HOOK_ENGINE_TICK,
];

/// Read-only counter-trampoline probes (zero register/stack clobber) proving live DLSS vs TSR execution.
/// `FDLSSSceneViewFamilyUpscaler::AddPasses` (`0x04C0CE90`, 15 RIP-free prologue bytes).
pub const PROBE_DLSS_ADD_PASSES: ClientDetourSpec = ClientDetourSpec {
    name: "FDLSSSceneViewFamilyUpscaler::AddPasses",
    rva: 0x04C0_CE90,
    expected_bytes: &[
        0x48, 0x8B, 0xC4, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57,
    ],
    rip_rel: None,
};

/// `NVSDK_NGX_D3D12_EvaluateFeature` (`0x0A3636F0`, 14 bytes, RIP-rel load of fn ptr `[0x0DD1B2F0]` at `10..14`).
pub const PROBE_NGX_EXEC_DLSS: ClientDetourSpec = ClientDetourSpec {
    name: "NVSDK_NGX_D3D12_EvaluateFeature",
    rva: 0x0A36_36F0,
    expected_bytes: &[
        0x48, 0x83, 0xEC, 0x38, 0x48, 0x8B, 0xC1, 0x48, 0x8B, 0x0D, 0xF2, 0x7B, 0x9B, 0x03,
    ],
    rip_rel: Some((10, 14)),
};

/// `AddTSRPasses` (`0x03F59D50`, 21 RIP-free prologue bytes — UE 5.8.3 Temporal Super Resolution shader upscaler).
pub const PROBE_TSR_ADD_PASSES: ClientDetourSpec = ClientDetourSpec {
    name: "AddTSRPasses",
    rva: 0x03F5_9D50,
    expected_bytes: &[
        0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0xAC, 0x24, 0x98,
        0xD4, 0xFF, 0xFF,
    ],
    rip_rel: None,
};

/// `FDLSSUpscalerViewExtension::IsActiveThisFrame_Internal` (`0x04C0C750`, 19 RIP-free prologue bytes).
pub const PROBE_DLSS_IS_ACTIVE: ClientDetourSpec = ClientDetourSpec {
    name: "FDLSSUpscalerViewExtension::IsActiveThisFrame",
    rva: 0x04C0_C750,
    expected_bytes: &[
        0x40, 0x53, 0x41, 0x54, 0x41, 0x57, 0x48, 0x83, 0xEC, 0x40, 0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0x00, 0x00,
        0x00,
    ],
    rip_rel: None,
};

/// `FDLSSUpscalerViewExtension::BeginRenderViewFamily` (`0x04C0C960`, 16 bytes, RIP-rel cookie load at `12..16`).
pub const PROBE_DLSS_BEGIN_VIEW: ClientDetourSpec = ClientDetourSpec {
    name: "FDLSSUpscalerViewExtension::BeginRenderViewFamily",
    rva: 0x04C0_C960,
    expected_bytes: &[
        0x40, 0x53, 0x48, 0x81, 0xEC, 0xC0, 0x00, 0x00, 0x00, 0x48, 0x8B, 0x05, 0x90, 0x4F, 0xDD, 0x08,
    ],
    rip_rel: Some((12, 16)),
};

pub const ALL_COUNTER_PROBES: &[ClientDetourSpec] = &[
    PROBE_DLSS_ADD_PASSES,
    PROBE_NGX_EXEC_DLSS,
    PROBE_TSR_ADD_PASSES,
    PROBE_DLSS_IS_ACTIVE,
    PROBE_DLSS_BEGIN_VIEW,
];

/// `NVSDK_NGX_D3D12_Init(AppId, AppDataPath, Device, Info, Version) -> u32` (`0x0A3637E0`, 15 RIP-free bytes).
pub const HOOK_NGX_D3D12_INIT: ClientDetourSpec = ClientDetourSpec {
    name: "NVSDK_NGX_D3D12_Init",
    rva: 0x0A36_37E0,
    expected_bytes: &[
        0x48, 0x89, 0x5C, 0x24, 0x10, 0x48, 0x89, 0x6C, 0x24, 0x18, 0x48, 0x89, 0x74, 0x24, 0x20,
    ],
    rip_rel: None,
};

/// `NVSDK_NGX_D3D12_Init_with_ProjectID(ProjId, EngineType, EngineVer, AppDataPath, Device, Info, Version) -> u32` (`0x0A363900`, 15 RIP-free bytes).
pub const HOOK_NGX_D3D12_INIT_PROJ: ClientDetourSpec = ClientDetourSpec {
    name: "NVSDK_NGX_D3D12_Init_with_ProjectID",
    rva: 0x0A36_3900,
    expected_bytes: &[
        0x48, 0x89, 0x5C, 0x24, 0x10, 0x48, 0x89, 0x6C, 0x24, 0x18, 0x56, 0x41, 0x54, 0x41, 0x55,
    ],
    rip_rel: None,
};

/// `dtNavMesh::init(dtNavMesh*, const dtNavMeshParams*)` (`0x04CEE1C0`, 19 RIP-free bytes).
pub const HOOK_DT_NAVMESH_INIT: ClientDetourSpec = ClientDetourSpec {
    name: "dtNavMesh::init",
    rva: crate::mem_fixes::DT_NAVMESH_INIT_RVA,
    expected_bytes: crate::mem_fixes::DT_NAVMESH_INIT_PROLOGUE,
    rip_rel: None,
};

/// `FNetworkVersion::IsNetworkCompatible(uint32 LocalVer, uint32 RemoteVer)` (`0x016D7150`, 99B).
/// Opt-in (`ASA_ALLOW_LOCAL_MP=1`) 3-byte patch (`B0 01 C3` = `mov al, 1; ret`) so the `98.15` slim
/// client accepts `98.28` Wave 9 dedicated server during local direct-IP `NMT_Hello` / `UPendingNetGame`.
pub const PATCH_IS_NETWORK_COMPATIBLE: ClientDetourSpec = ClientDetourSpec {
    name: "FNetworkVersion::IsNetworkCompatible",
    rva: 0x016D_7150,
    expected_bytes: &[
        0x48, 0x89, 0x5C, 0x24, 0x08, 0x57, 0x48, 0x83, 0xEC, 0x20, 0x83, 0x3D, 0xCF, 0x44, 0x99, 0x0C, 0x00,
    ],
    rip_rel: None,
};

/// `UShooterEngine::Browse(this, FWorldContext&, FURL, FString& Error)` (`0x063A91E0`).
pub const HOOK_SHOOTER_BROWSE: ClientDetourSpec = ClientDetourSpec {
    name: "UShooterEngine::Browse",
    rva: 0x063A_91E0,
    expected_bytes: &[
        0x48, 0x89, 0x5C, 0x24, 0x10, 0x48, 0x89, 0x6C, 0x24, 0x18, 0x56, 0x57, 0x41, 0x56, 0x48, 0x81, 0xEC, 0xB0,
        0x00, 0x00, 0x00,
    ],
    rip_rel: None,
};

/// `UEngine::BroadcastTravelFailure(this, UWorld*, ETravelFailure::Type, const FString&)` (`0x0379D2E0`).
pub const HOOK_BROADCAST_TRAVEL_FAILURE: ClientDetourSpec = ClientDetourSpec {
    name: "UEngine::BroadcastTravelFailure",
    rva: 0x0379_D2E0,
    expected_bytes: &[
        0x40, 0x53, 0x55, 0x56, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x83, 0xEC, 0x38, 0x48, 0x8D, 0xB9, 0x10, 0x10,
        0x00, 0x00,
    ],
    rip_rel: None,
};

/// `UEngine::BroadcastNetworkFailure(this, UWorld*, UNetDriver*, ENetworkFailure::Type, const FString&)` (`0x038675A0`).
pub const HOOK_BROADCAST_NETWORK_FAILURE: ClientDetourSpec = ClientDetourSpec {
    name: "UEngine::BroadcastNetworkFailure",
    rva: 0x0386_75A0,
    expected_bytes: &[
        0x40, 0x53, 0x56, 0x57, 0x48, 0x83, 0xEC, 0x30, 0x4C, 0x89, 0x64, 0x24, 0x58, 0x48, 0x8D, 0xB9, 0x28, 0x10,
        0x00, 0x00,
    ],
    rip_rel: None,
};

/// `FNetCloseResult::FNetCloseResult(ENetCloseResult)` (`0x02BAA770`, 16 RIP-free prologue bytes).
pub const HOOK_NET_CLOSE_RESULT: ClientDetourSpec = ClientDetourSpec {
    name: "FNetCloseResult::ctor",
    rva: 0x02BA_A770,
    expected_bytes: &[
        0x40, 0x53, 0x55, 0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0xD9, 0x8B, 0xEA, 0xB1, 0x01,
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

/// Compile-time Layer 1A Tier 0 CVar entry: ONLY constructible from `asa_sdk::CvarSpec<T, SchedulingOrCache>`.
/// Placing any `QualityOrScalability`, `PoolBudget`, `WorldTopology`, `Experimental`, or `WildcardControlled`
/// CVar inside `TIER0_CVAR_TABLE` fails `cargo check` at Rust compile time.
#[derive(Debug, Clone, Copy)]
pub struct Tier0CvarEntry {
    inner: VerifiedClientCvar,
    opt_id: &'static str,
}

impl Tier0CvarEntry {
    pub const fn int(
        domain: DomainTag,
        opt_id: &'static str,
        spec: asa_sdk::CvarSpec<i32, asa_sdk::SchedulingOrCache>,
        value: i32,
    ) -> Self {
        Self {
            inner: VerifiedClientCvar {
                domain,
                name: spec.name,
                wrapper_rva: spec.wrapper_rva,
                ctor_rva: spec.ctor_rva,
                value: CvarValue::Int(value),
                dlss_only: false,
            },
            opt_id,
        }
    }

    pub const fn bool_flag(
        domain: DomainTag,
        opt_id: &'static str,
        spec: asa_sdk::CvarSpec<bool, asa_sdk::SchedulingOrCache>,
        value: bool,
    ) -> Self {
        Self {
            inner: VerifiedClientCvar {
                domain,
                name: spec.name,
                wrapper_rva: spec.wrapper_rva,
                ctor_rva: spec.ctor_rva,
                value: CvarValue::Int(if value { 1 } else { 0 }),
                dlss_only: false,
            },
            opt_id,
        }
    }

    pub const fn float(
        domain: DomainTag,
        opt_id: &'static str,
        spec: asa_sdk::CvarSpec<f32, asa_sdk::SchedulingOrCache>,
        value: f32,
    ) -> Self {
        Self {
            inner: VerifiedClientCvar {
                domain,
                name: spec.name,
                wrapper_rva: spec.wrapper_rva,
                ctor_rva: spec.ctor_rva,
                value: CvarValue::Float(value),
                dlss_only: false,
            },
            opt_id,
        }
    }

    #[inline]
    pub const fn as_verified(&self) -> VerifiedClientCvar {
        self.inner
    }

    #[inline]
    pub const fn opt_id(&self) -> &'static str {
        self.opt_id
    }
}

/// Explicit Tier 1 (`Bounded`) CVar entry for bounded pool-stabilization, animation-budget, or
/// Wildcard-controller overrides with a documented safe envelope.
#[derive(Debug, Clone, Copy)]
pub struct Tier1BoundedCvarEntry {
    inner: VerifiedClientCvar,
    opt_id: &'static str,
    provenance: asa_sdk::CvarProvenanceClass,
    envelope: &'static str,
}

impl Tier1BoundedCvarEntry {
    pub const fn int<C: asa_sdk::CvarProvenance>(
        domain: DomainTag,
        opt_id: &'static str,
        spec: asa_sdk::CvarSpec<i32, C>,
        value: i32,
        envelope: &'static str,
    ) -> Self {
        Self {
            inner: VerifiedClientCvar {
                domain,
                name: spec.name,
                wrapper_rva: spec.wrapper_rva,
                ctor_rva: spec.ctor_rva,
                value: CvarValue::Int(value),
                dlss_only: false,
            },
            opt_id,
            provenance: C::CLASS,
            envelope,
        }
    }

    pub const fn float<C: asa_sdk::CvarProvenance>(
        domain: DomainTag,
        opt_id: &'static str,
        spec: asa_sdk::CvarSpec<f32, C>,
        value: f32,
        envelope: &'static str,
    ) -> Self {
        Self {
            inner: VerifiedClientCvar {
                domain,
                name: spec.name,
                wrapper_rva: spec.wrapper_rva,
                ctor_rva: spec.ctor_rva,
                value: CvarValue::Float(value),
                dlss_only: false,
            },
            opt_id,
            provenance: C::CLASS,
            envelope,
        }
    }

    #[inline]
    pub const fn as_verified(&self) -> VerifiedClientCvar {
        self.inner
    }

    #[inline]
    pub const fn opt_id(&self) -> &'static str {
        self.opt_id
    }

    #[inline]
    pub const fn provenance(&self) -> asa_sdk::CvarProvenanceClass {
        self.provenance
    }

    #[inline]
    pub const fn envelope(&self) -> &'static str {
        self.envelope
    }
}

/// Explicit Tier 2 (`OptIn`) CVar entry for user-requested upscaling/frame-generation features
/// (`ASA_CLIENT_DLSS` Quality 66.7%, `ASA_FRAME_GEN=1` FSR 3.1 FI + Reflex).
#[derive(Debug, Clone, Copy)]
pub struct Tier2OptInCvarEntry {
    inner: VerifiedClientCvar,
    opt_id: &'static str,
    provenance: asa_sdk::CvarProvenanceClass,
    opt_in_flag: &'static str,
}

impl Tier2OptInCvarEntry {
    pub const fn int<C: asa_sdk::CvarProvenance>(
        domain: DomainTag,
        opt_id: &'static str,
        spec: asa_sdk::CvarSpec<i32, C>,
        value: i32,
        dlss_only: bool,
        opt_in_flag: &'static str,
    ) -> Self {
        Self {
            inner: VerifiedClientCvar {
                domain,
                name: spec.name,
                wrapper_rva: spec.wrapper_rva,
                ctor_rva: spec.ctor_rva,
                value: CvarValue::Int(value),
                dlss_only,
            },
            opt_id,
            provenance: C::CLASS,
            opt_in_flag,
        }
    }

    pub const fn float<C: asa_sdk::CvarProvenance>(
        domain: DomainTag,
        opt_id: &'static str,
        spec: asa_sdk::CvarSpec<f32, C>,
        value: f32,
        dlss_only: bool,
        opt_in_flag: &'static str,
    ) -> Self {
        Self {
            inner: VerifiedClientCvar {
                domain,
                name: spec.name,
                wrapper_rva: spec.wrapper_rva,
                ctor_rva: spec.ctor_rva,
                value: CvarValue::Float(value),
                dlss_only,
            },
            opt_id,
            provenance: C::CLASS,
            opt_in_flag,
        }
    }

    #[inline]
    pub const fn as_verified(&self) -> VerifiedClientCvar {
        self.inner
    }

    #[inline]
    pub const fn opt_id(&self) -> &'static str {
        self.opt_id
    }

    #[inline]
    pub const fn provenance(&self) -> asa_sdk::CvarProvenanceClass {
        self.provenance
    }

    #[inline]
    pub const fn opt_in_flag(&self) -> &'static str {
        self.opt_in_flag
    }
}

/// Direct `.data` wrapper RVAs for key CVars read into telemetry snapshots.
/// Non-table telemetry constants pull directly from `asa_sdk::cvars::client::*`; table-referenced constants
/// keep literal mirrors required by `asatool lint cvar`'s static text parser and are compile-time asserted
/// bit-for-bit against `asa_sdk::cvars::client::*` below.
pub mod cvar_rvas {
    use asa_sdk::cvars::client as sdk_cvars;

    pub const SCREEN_PERCENTAGE: u32 = 0x0DDA_8A98;
    pub const NGX_ENABLE: u32 = sdk_cvars::R_NGX_ENABLE.wrapper_rva;
    pub const NGX_DLSS_ENABLE: u32 = 0x0DDD_9F78;
    pub const NGX_DLSS_PRESET: u32 = 0x0DDD_9F90;
    pub const STREAMING_POOL_SIZE: u32 = 0x0DDB_2008;
    pub const STREAMING_USE_FIXED_POOL_SIZE: u32 = sdk_cvars::R_STREAMING_USE_FIXED_POOL_SIZE.wrapper_rva;
    pub const STREAMING_FRAMES_FOR_FULL_UPDATE: u32 = sdk_cvars::R_STREAMING_FRAMES_FOR_FULL_UPDATE.wrapper_rva;
    pub const STREAMING_DROP_MIPS: u32 = sdk_cvars::R_STREAMING_DROP_MIPS.wrapper_rva;
    pub const STREAMING_MAX_TEMP_MB: u32 = sdk_cvars::R_STREAMING_MAX_TEMP_MEMORY_ALLOWED.wrapper_rva;
    pub const VT_POOL_SIZE_SCALE: u32 = 0x0DDB_2EA0;
    pub const NANITE_STREAMING_POOL_SIZE: u32 = 0x0DDA_F4F0;
    pub const FSR_ENABLE: u32 = 0x0DDD_A0B8;
    pub const FSR_FI_ENABLE: u32 = 0x0DDD_A4A8;
    pub const FSR_FI_OVERRIDE_SWAPCHAIN_DX12: u32 = 0x0DDD_A550;
    pub const FSR_FI_UPDATE_GLOBAL_FRAME_TIME: u32 = 0x0DDD_A4D8;
    pub const FSR_FI_ALLOW_ASYNC_WORKLOADS: u32 = 0x0DDD_A568;
    pub const REFLEX_ENABLE: u32 = 0x0DDD_A7B8;
    pub const REFLEX_MODE: u32 = 0x0DDD_A818;
    pub const AA_METHOD: u32 = sdk_cvars::R_ANTI_ALIASING_METHOD.wrapper_rva;
    pub const TAA_UPSCALER: u32 = 0x0DDC_AB98;
    pub const TAA_UPSAMPLING: u32 = 0x0DDB_00D8;
    pub const HZB_OCCLUSION: u32 = 0x0DDD_0050;
    pub const SCENE_DEPTH_HZB_ASYNC: u32 = 0x0DDB_FD00;
    pub const CLOUD_EMPTY_SPACE_SKIPPING: u32 = 0x0DDD_4420;
    pub const CLOUD_RT_MODE: u32 = 0x0DDD_47D0;
    pub const CLOUD_PREFER_ASYNC: u32 = 0x0DDD_4818;
    pub const CLOUD_APPLY_FOG_LATE: u32 = 0x0DDD_4180;
    pub const BLOOM_ASYNC_COMPUTE: u32 = 0x0DDC_9EF0;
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
    pub const VSM_CLIPMAP_WPO_DISABLE_DIST: u32 = sdk_cvars::R_SHADOW_VIRTUAL_CLIPMAP_WPO_DISABLE_DISTANCE.wrapper_rva;
    pub const VSM_FORCE_INVALIDATE_DIRECTIONAL: u32 = 0x0DDD_3BC0;
    pub const VSM_RECEIVER_MASK_LOCAL: u32 = 0x0DDD_3628;
    pub const LUMEN_RADIANCE_CACHE_SORT_TILES: u32 = 0x0DDC_4158;
    pub const STREAMING_HIDDEN_PRIM_SCALE: u32 = 0x0DDB_2128;
    pub const STREAMING_LIMIT_TO_VRAM: u32 = 0x0DDB_21B8;
    pub const D3D12_ADJUST_POOL_SIZE_BASED_ON_BUDGET: u32 = 0x0DDD_76F0;
    pub const STREAMING_POOL_MESHES: u32 = sdk_cvars::R_STREAMING_POOL_SIZE_FOR_MESHES.wrapper_rva;
    pub const IO_DISPATCHER_CACHE_MB: u32 = 0x0DD3_D3A0;
    pub const LUMEN_WAVE_OPS: u32 = 0x0DDC_3A40;
    pub const NIAGARA_VIS_CULLING: u32 = 0x0DDE_0478;
    pub const NIAGARA_DYNAMIC_BOUNDS_CULL: u32 = 0x0DDE_0458;
    pub const ANIM_URO_ENABLE: u32 = 0x0DDA_61C0;
    pub const ANIM_BUDGET_ENABLED: u32 = 0x0DDE_A860;
    pub const ANIM_BUDGET_ZERO_SIG_NON_RENDERED: u32 = 0x0DDE_A880;
    pub const ANIM_BUDGET_MAINTAIN_OFFSCREEN: u32 = 0x0DDE_A870;
    pub const ANIM_BUDGET_FORCE_WAKE_TICK: u32 = 0x0DDE_A890;
}

/// Compile-time lock asserting that EVERY `CLIENT_CVAR_TABLE`, `FRAME_GEN_CVAR_TABLE`, and telemetry CVar
/// present in generated `asa_sdk::cvars::client` matches its generated `wrapper_rva` bit-for-bit (35 wrapper
/// RVAs locked here + 8 direct `asa_sdk` constants in `cvar_rvas` + 2 PE identity constants = 45 SDK-backed constants).
const _: () = {
    use asa_sdk::cvars::client as s;
    assert!(cvar_rvas::SCREEN_PERCENTAGE == s::R_SCREEN_PERCENTAGE.wrapper_rva);
    assert!(cvar_rvas::NGX_DLSS_ENABLE == s::R_NGX_DLSS_ENABLE.wrapper_rva);
    assert!(cvar_rvas::NGX_DLSS_PRESET == s::R_NGX_DLSS_PRESET.wrapper_rva);
    assert!(cvar_rvas::STREAMING_POOL_SIZE == s::R_STREAMING_POOL_SIZE.wrapper_rva);
    assert!(cvar_rvas::VT_POOL_SIZE_SCALE == s::R_VT_POOL_SIZE_SCALE.wrapper_rva);
    assert!(cvar_rvas::NANITE_STREAMING_POOL_SIZE == s::R_NANITE_STREAMING_STREAMING_POOL_SIZE.wrapper_rva);
    assert!(cvar_rvas::FSR_FI_ENABLE == s::R_FIDELITY_FX_FI_ENABLED.wrapper_rva);
    assert!(cvar_rvas::TAA_UPSCALER == s::R_TEMPORAL_AA_UPSCALER.wrapper_rva);
    assert!(cvar_rvas::TAA_UPSAMPLING == s::R_TEMPORAL_AA_UPSAMPLING.wrapper_rva);
    assert!(cvar_rvas::HZB_OCCLUSION == s::R_HZB_OCCLUSION.wrapper_rva);
    assert!(cvar_rvas::SCENE_DEPTH_HZB_ASYNC == s::R_SCENE_DEPTH_HZB_ASYNC_COMPUTE.wrapper_rva);
    assert!(cvar_rvas::CLOUD_PREFER_ASYNC == s::R_VOLUMETRIC_RENDER_TARGET_PREFER_ASYNC_COMPUTE.wrapper_rva);
    assert!(cvar_rvas::CLOUD_APPLY_FOG_LATE == s::R_VOLUMETRIC_CLOUD_APPLY_FOG_LATE.wrapper_rva);
    assert!(cvar_rvas::LUMEN_ASYNC_COMPUTE == s::R_LUMEN_ASYNC_COMPUTE.wrapper_rva);
    assert!(cvar_rvas::LUMEN_DIFFUSE_ASYNC == s::R_LUMEN_DIFFUSE_INDIRECT_ASYNC_COMPUTE.wrapper_rva);
    assert!(cvar_rvas::LUMEN_REFL_ASYNC == s::R_LUMEN_REFLECTIONS_ASYNC_COMPUTE.wrapper_rva);
    assert!(cvar_rvas::LUMEN_LIGHTING_ASYNC == s::R_LUMEN_SCENE_LIGHTING_ASYNC_COMPUTE.wrapper_rva);
    assert!(cvar_rvas::LUMEN_CULL_UNDERGROUND == s::R_LUMEN_SCENE_SURFACE_CACHE_CULL_UNDERGROUND_TEXELS.wrapper_rva);
    assert!(cvar_rvas::LUMEN_MESHCARDS_CULL_FACES == s::R_LUMEN_SCENE_SURFACE_CACHE_MESH_CARDS_CULL_FACES.wrapper_rva);
    assert!(cvar_rvas::LUMEN_FEEDBACK == s::R_LUMEN_SCENE_SURFACE_CACHE_FEEDBACK.wrapper_rva);
    assert!(cvar_rvas::LUMEN_TRANSLUCENCY_HZB == s::R_LUMEN_TRANSLUCENCY_REFLECTIONS_HZB_OCCLUSION_TEST.wrapper_rva);
    assert!(cvar_rvas::VSM_INVALIDATE_HZB == s::R_SHADOW_VIRTUAL_CACHE_INVALIDATE_USE_HZB.wrapper_rva);
    assert!(
        cvar_rvas::VSM_CPU_CULL_LIGHT_RADIUS
            == s::R_SHADOW_VIRTUAL_CACHE_CPU_CULL_INVALIDATIONS_OUTSIDE_LIGHT_RADIUS.wrapper_rva
    );
    assert!(cvar_rvas::VSM_NON_NANITE_HZB == s::R_SHADOW_VIRTUAL_NON_NANITE_USE_HZB.wrapper_rva);
    assert!(cvar_rvas::LUMEN_RADIANCE_CACHE_SORT_TILES == s::R_LUMEN_RADIANCE_CACHE_SORT_TRACE_TILES.wrapper_rva);
    assert!(cvar_rvas::STREAMING_HIDDEN_PRIM_SCALE == s::R_STREAMING_HIDDEN_PRIMITIVE_SCALE.wrapper_rva);
    assert!(cvar_rvas::STREAMING_LIMIT_TO_VRAM == s::R_STREAMING_LIMIT_POOL_SIZE_TO_VRAM.wrapper_rva);
    assert!(
        cvar_rvas::D3D12_ADJUST_POOL_SIZE_BASED_ON_BUDGET
            == s::D3D12_ADJUST_TEXTURE_POOL_SIZE_BASED_ON_BUDGET.wrapper_rva
    );
    assert!(cvar_rvas::IO_DISPATCHER_CACHE_MB == s::S_IO_DISPATCHER_CACHE_SIZE_MB.wrapper_rva);
    assert!(cvar_rvas::LUMEN_WAVE_OPS == s::R_LUMEN_WAVE_OPS.wrapper_rva);
    assert!(cvar_rvas::ANIM_URO_ENABLE == s::A_URO_ENABLE.wrapper_rva);
    assert!(cvar_rvas::ANIM_BUDGET_ENABLED == s::A_BUDGET_ENABLED.wrapper_rva);
    assert!(
        cvar_rvas::ANIM_BUDGET_ZERO_SIG_NON_RENDERED
            == s::A_BUDGET_COMPONENTS_WITH_ZERO_SIG_ARE_NON_RENDERED.wrapper_rva
    );
    assert!(cvar_rvas::ANIM_BUDGET_MAINTAIN_OFFSCREEN == s::A_BUDGET_MAINTAIN_REDUCE_WORK_WHEN_OFF_SCREEN.wrapper_rva);
    assert!(
        cvar_rvas::ANIM_BUDGET_FORCE_WAKE_TICK == s::A_BUDGET_FORCE_TICK_WHEN_COMPONENT_EXITS_OFF_SCREEN.wrapper_rva
    );
};

/// Layer 1A Tier 0 (`Exact`) CVar table — COMPILE-TIME ENFORCED to accept ONLY
/// `asa_sdk::CvarSpec<T, SchedulingOrCache>`. Any scalability, quality, pool-budget,
/// world-topology, experimental, or Wildcard-controlled CVar fails `cargo check` here!
pub const TIER0_CVAR_TABLE: &[Tier0CvarEntry] = &[
    // Domain 1: DATA — pure I/O decompression cache (never evicts GPU resources)
    Tier0CvarEntry::int(
        DomainTag::Data,
        crate::opt_registry::ids::CVAR_TIER0_IO_CACHE,
        asa_sdk::cvars::client::S_IO_DISPATCHER_CACHE_SIZE_MB,
        64,
    ),
    // Domain 3: COMPUTATIONS — Lumen SurfaceCache culling & VSM HZB/cache invalidation
    Tier0CvarEntry::int(
        DomainTag::Computations,
        crate::opt_registry::ids::CVAR_TIER0_LUMEN_SURFACE_CULL,
        asa_sdk::cvars::client::R_LUMEN_SCENE_SURFACE_CACHE_CULL_UNDERGROUND_TEXELS,
        1,
    ),
    Tier0CvarEntry::int(
        DomainTag::Computations,
        crate::opt_registry::ids::CVAR_TIER0_LUMEN_SURFACE_CULL,
        asa_sdk::cvars::client::R_LUMEN_SCENE_SURFACE_CACHE_MESH_CARDS_CULL_FACES,
        1,
    ),
    Tier0CvarEntry::int(
        DomainTag::Computations,
        crate::opt_registry::ids::CVAR_TIER0_VSM_HZB_AND_CACHE,
        asa_sdk::cvars::client::R_SHADOW_VIRTUAL_CACHE_INVALIDATE_USE_HZB,
        1,
    ),
    Tier0CvarEntry::int(
        DomainTag::Computations,
        crate::opt_registry::ids::CVAR_TIER0_VSM_HZB_AND_CACHE,
        asa_sdk::cvars::client::R_SHADOW_VIRTUAL_CACHE_CPU_CULL_INVALIDATIONS_OUTSIDE_LIGHT_RADIUS,
        1,
    ),
    Tier0CvarEntry::int(
        DomainTag::Computations,
        crate::opt_registry::ids::CVAR_TIER0_VSM_HZB_AND_CACHE,
        asa_sdk::cvars::client::R_SHADOW_VIRTUAL_CACHE_FORCE_INVALIDATE_DIRECTIONAL,
        0,
    ),
    // Domain 4: GRAPHICS — HZB occlusion, Async Compute queues, WaveOps, VSM receiver mask, tile sort
    Tier0CvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_HZB,
        asa_sdk::cvars::client::R_HZB_OCCLUSION,
        1,
    ),
    Tier0CvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_HZB,
        asa_sdk::cvars::client::R_SCENE_DEPTH_HZB_ASYNC_COMPUTE,
        0,
    ),
    Tier0CvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_CLOUDS_ASYNC,
        asa_sdk::cvars::client::R_VOLUMETRIC_RENDER_TARGET_PREFER_ASYNC_COMPUTE,
        1,
    ),
    Tier0CvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_CLOUDS_ASYNC,
        asa_sdk::cvars::client::R_VOLUMETRIC_CLOUD_APPLY_FOG_LATE,
        1,
    ),
    Tier0CvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_LUMEN_ASYNC,
        asa_sdk::cvars::client::R_LUMEN_WAVE_OPS,
        1,
    ),
    Tier0CvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_LUMEN_ASYNC,
        asa_sdk::cvars::client::R_LUMEN_ASYNC_COMPUTE,
        1,
    ),
    Tier0CvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_LUMEN_ASYNC,
        asa_sdk::cvars::client::R_LUMEN_DIFFUSE_INDIRECT_ASYNC_COMPUTE,
        1,
    ),
    Tier0CvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_LUMEN_ASYNC,
        asa_sdk::cvars::client::R_LUMEN_REFLECTIONS_ASYNC_COMPUTE,
        1,
    ),
    Tier0CvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_LUMEN_ASYNC,
        asa_sdk::cvars::client::R_LUMEN_SCENE_LIGHTING_ASYNC_COMPUTE,
        1,
    ),
    Tier0CvarEntry::bool_flag(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_LUMEN_ASYNC,
        asa_sdk::cvars::client::R_LUMEN_TRANSLUCENCY_REFLECTIONS_HZB_OCCLUSION_TEST,
        true,
    ),
    Tier0CvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_VSM_HZB_AND_CACHE,
        asa_sdk::cvars::client::R_SHADOW_VIRTUAL_NON_NANITE_USE_HZB,
        1,
    ),
    Tier0CvarEntry::bool_flag(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_VSM_HZB_AND_CACHE,
        asa_sdk::cvars::client::R_SHADOW_VIRTUAL_USE_RECEIVER_MASK_LOCAL,
        true,
    ),
    Tier0CvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER0_LUMEN_ASYNC,
        asa_sdk::cvars::client::R_LUMEN_RADIANCE_CACHE_SORT_TRACE_TILES,
        1,
    ),
];

/// Layer 1A Tier 1 (`Bounded`) CVar table — explicitly separated from Tier 0 so pool-stabilization,
/// animation-budget, and Wildcard-controller overrides carry documented safe envelopes and can be
/// toggled independently via `opt_registry`.
pub const TIER1_BOUNDED_CVAR_TABLE: &[Tier1BoundedCvarEntry] = &[
    // Domain 1: DATA — VRAM pool stabilization (defeats 259 MB/s DXGI/VRAM sawtooth loop)
    Tier1BoundedCvarEntry::float(
        DomainTag::Data,
        crate::opt_registry::ids::CVAR_TIER1_STREAMING_POOL,
        asa_sdk::cvars::client::R_STREAMING_HIDDEN_PRIMITIVE_SCALE,
        0.5,
        "keep stock 0.5 hidden-primitive mip scale (avoids +50% off-screen VRAM inflation)",
    ),
    Tier1BoundedCvarEntry::int(
        DomainTag::Data,
        crate::opt_registry::ids::CVAR_TIER1_STREAMING_POOL,
        asa_sdk::cvars::client::R_STREAMING_POOL_SIZE,
        2600,
        "healthy >=2600 MB texture streaming pool (+870 MB headroom above ~1.73 GB live alloc)",
    ),
    Tier1BoundedCvarEntry::int(
        DomainTag::Data,
        crate::opt_registry::ids::CVAR_TIER1_STREAMING_POOL,
        asa_sdk::cvars::client::R_STREAMING_LIMIT_POOL_SIZE_TO_VRAM,
        0,
        "stock=0; prevents UpdateBudget 0x036702E3 from overriding PoolSize with oscillating free VRAM",
    ),
    Tier1BoundedCvarEntry::int(
        DomainTag::Data,
        crate::opt_registry::ids::CVAR_TIER1_STREAMING_POOL,
        asa_sdk::cvars::client::D3D12_ADJUST_TEXTURE_POOL_SIZE_BASED_ON_BUDGET,
        0,
        "prevents RHIGetTextureMemoryStats 0x04981199 -300MB/tick pool slash sawtooth loop",
    ),
    // Domain 3/4: Wildcard-controller-touched scheduling CVars
    Tier1BoundedCvarEntry::int(
        DomainTag::Computations,
        crate::opt_registry::ids::CVAR_TIER1_LUMEN_FEEDBACK,
        asa_sdk::cvars::client::R_LUMEN_SCENE_SURFACE_CACHE_FEEDBACK,
        1,
        "restores UE5 SurfaceCache feedback outside cutscene helper 0x0928E080",
    ),
    Tier1BoundedCvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::CVAR_TIER1_BLOOM_ASYNC,
        asa_sdk::cvars::client::R_BLOOM_ASYNC_COMPUTE,
        1,
        "restores UE5 stock async-compute FFT bloom (Wildcard 0x06492B70 forces 0)",
    ),
    // Domain 5: ANIMATIONS — UE 5.8.3 Animation Budget Allocator + 0-frame wake
    Tier1BoundedCvarEntry::int(
        DomainTag::Animations,
        crate::opt_registry::ids::CVAR_TIER1_ANIM_BUDGET,
        asa_sdk::cvars::client::A_URO_ENABLE,
        1,
        "bounded off-screen animation update-rate optimization",
    ),
    Tier1BoundedCvarEntry::int(
        DomainTag::Animations,
        crate::opt_registry::ids::CVAR_TIER1_ANIM_BUDGET,
        asa_sdk::cvars::client::A_BUDGET_ENABLED,
        1,
        "bounded UE 5.8.3 animation budget allocator",
    ),
    Tier1BoundedCvarEntry::int(
        DomainTag::Animations,
        crate::opt_registry::ids::CVAR_TIER1_ANIM_BUDGET,
        asa_sdk::cvars::client::A_BUDGET_COMPONENTS_WITH_ZERO_SIG_ARE_NON_RENDERED,
        1,
        "zero-significance off-screen skeletal components skip bone eval",
    ),
    Tier1BoundedCvarEntry::int(
        DomainTag::Animations,
        crate::opt_registry::ids::CVAR_TIER1_ANIM_BUDGET,
        asa_sdk::cvars::client::A_BUDGET_MAINTAIN_REDUCE_WORK_WHEN_OFF_SCREEN,
        1,
        "reduces off-screen skeletal work while preserving wake invariant",
    ),
    Tier1BoundedCvarEntry::int(
        DomainTag::Animations,
        crate::opt_registry::ids::CVAR_TIER1_ANIM_BUDGET,
        asa_sdk::cvars::client::A_BUDGET_FORCE_TICK_WHEN_COMPONENT_EXITS_OFF_SCREEN,
        1,
        "enforces 0-frame bone refresh on Unseen->PRIMARY wake transition",
    ),
];

/// Layer 1A Tier 2 (`OptIn`) Tensor-core DLSS Quality CVar table (active when `dlss_quality_lock == true`).
pub const TIER2_OPT_IN_CVAR_TABLE: &[Tier2OptInCvarEntry] = &[
    Tier2OptInCvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::HOOK_DLSS_QUALITY_LOCK,
        asa_sdk::cvars::client::R_NGX_DLSS_ENABLE,
        1,
        true,
        "ASA_CLIENT_DLSS",
    ),
    Tier2OptInCvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::HOOK_DLSS_QUALITY_LOCK,
        asa_sdk::cvars::client::R_NGX_DLSS_PRESET,
        3,
        true,
        "ASA_CLIENT_DLSS",
    ),
    Tier2OptInCvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::HOOK_DLSS_QUALITY_LOCK,
        asa_sdk::cvars::client::R_TEMPORAL_AA_UPSCALER,
        1,
        true,
        "ASA_CLIENT_DLSS",
    ),
    Tier2OptInCvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::HOOK_DLSS_QUALITY_LOCK,
        asa_sdk::cvars::client::R_TEMPORAL_AA_UPSAMPLING,
        1,
        true,
        "ASA_CLIENT_DLSS",
    ),
    Tier2OptInCvarEntry::float(
        DomainTag::Graphics,
        crate::opt_registry::ids::HOOK_DLSS_QUALITY_LOCK,
        asa_sdk::cvars::client::R_SCREEN_PERCENTAGE,
        66.7,
        true,
        "ASA_CLIENT_DLSS",
    ),
];

/// Opt-in Tier 2 FSR 3.1 Frame Generation + NVIDIA Streamline Reflex CVar table.
/// STRICTLY gated by `ASA_FRAME_GEN=1` (default OFF = `0` — NEVER enforced during native runs!).
pub const FRAME_GEN_CVAR_TABLE: &[Tier2OptInCvarEntry] = &[
    Tier2OptInCvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::HOOK_FSR_FRAME_GEN,
        asa_sdk::cvars::client::R_FIDELITY_FX_FI_ENABLED,
        1,
        false,
        "ASA_FRAME_GEN",
    ),
    Tier2OptInCvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::HOOK_FSR_FRAME_GEN,
        asa_sdk::cvars::client::R_FIDELITY_FX_FI_OVERRIDE_SWAP_CHAIN_DX12,
        1,
        false,
        "ASA_FRAME_GEN",
    ),
    Tier2OptInCvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::HOOK_FSR_FRAME_GEN,
        asa_sdk::cvars::client::R_FIDELITY_FX_FI_UPDATE_GLOBAL_FRAME_TIME,
        1,
        false,
        "ASA_FRAME_GEN",
    ),
    Tier2OptInCvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::HOOK_FSR_FRAME_GEN,
        asa_sdk::cvars::client::T_STREAMLINE_REFLEX_ENABLE,
        1,
        false,
        "ASA_FRAME_GEN",
    ),
    Tier2OptInCvarEntry::int(
        DomainTag::Graphics,
        crate::opt_registry::ids::HOOK_FSR_FRAME_GEN,
        asa_sdk::cvars::client::T_STREAMLINE_REFLEX_MODE,
        1,
        false,
        "ASA_FRAME_GEN",
    ),
];

/// Iterate all non-FrameGen CVar entries across Tier 0, Tier 1 Bounded, and Tier 2 DLSS tables
/// paired with their `opt_registry` ID.
pub fn iter_default_cvar_entries() -> impl Iterator<Item = (VerifiedClientCvar, &'static str)> {
    TIER0_CVAR_TABLE
        .iter()
        .map(|e| (e.as_verified(), e.opt_id()))
        .chain(TIER1_BOUNDED_CVAR_TABLE.iter().map(|e| (e.as_verified(), e.opt_id())))
        .chain(TIER2_OPT_IN_CVAR_TABLE.iter().map(|e| (e.as_verified(), e.opt_id())))
}

/// Validate all compiled client CVar tables against Jon's Zero-Downgrade Alignment Rule.
pub fn validate_client_cvar_table() -> Result<(), String> {
    let mut specs =
        Vec::with_capacity(TIER0_CVAR_TABLE.len() + TIER1_BOUNDED_CVAR_TABLE.len() + TIER2_OPT_IN_CVAR_TABLE.len());
    for (c, _opt_id) in iter_default_cvar_entries() {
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

/// Snapshot of a CVar's original stock value captured immediately BEFORE our payload first overrides it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SavedCvarEntry {
    pub name: &'static str,
    pub wrapper_rva: u32,
    pub icvar_ptr: usize,
    pub stock_value: CvarValue,
    pub target_value: CvarValue,
}

/// Pure, offline-testable backup ledger guaranteeing that every CVar overridden by the payload
/// is atomically restored to its original stock value on `asa_client_payload_detach`!
#[derive(Debug, Default)]
pub struct CvarStockBackup {
    entries: Vec<SavedCvarEntry>,
}

impl CvarStockBackup {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the original stock value ONCE (subsequent enforcements never clobber the true stock value).
    /// Updates `target_value` if the payload's desired target changes while preserving `stock_value`.
    pub fn save_once(
        &mut self,
        name: &'static str,
        wrapper_rva: u32,
        icvar_ptr: usize,
        stock_value: CvarValue,
        target_value: CvarValue,
    ) -> bool {
        if let Some(existing) = self.entries.iter_mut().find(|e| e.wrapper_rva == wrapper_rva) {
            existing.icvar_ptr = icvar_ptr;
            existing.target_value = target_value;
            return false;
        }
        self.entries.push(SavedCvarEntry {
            name,
            wrapper_rva,
            icvar_ptr,
            stock_value,
            target_value,
        });
        true
    }

    pub fn saved_count(&self) -> usize {
        self.entries.len()
    }

    pub fn entries(&self) -> &[SavedCvarEntry] {
        &self.entries
    }

    /// Atomically restore every overridden CVar back to its original stock value (LIFO) and clear the ledger.
    pub fn restore_all<F>(&mut self, mut restore_fn: F) -> usize
    where
        F: FnMut(&SavedCvarEntry),
    {
        let mut restored = 0usize;
        for entry in self.entries.iter().rev() {
            restore_fn(entry);
            restored += 1;
        }
        self.entries.clear();
        restored
    }
}

/// Summary returned by `detach_hooks_and_restore_cvars` for live hot-reload verification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DetachSummary {
    pub cvars_restored: usize,
    pub hooks_detached: usize,
}

/// Configuration for the Wave 10 GameThread VRAM budget hysteresis controller (`hook.vram_budget_hysteresis`).
/// Kills BOTH stock UE5's `382 MB` panic collapse (`259 MB/s` texture reload sawtooth) AND unconditional
/// `D3D12.AdjustTexturePoolSizeBasedOnBudget=0`'s `93.7%` WDDM paging cliff on 8 GB GPUs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VramHysteresisConfig {
    /// Hard floor for `r.Streaming.PoolSize` (MB) — prevents stock UE5's 382 MB collapse & reload thrash.
    pub min_pool_mb: i32,
    /// Ceiling for `r.Streaming.PoolSize` (MB) on <= 8 GB DXGI budgets (matches `TIER1_BOUNDED_CVAR_TABLE`).
    pub max_pool_mb: i32,
    /// Ceiling for `r.Streaming.PoolSize` (MB) on >= 10 GB DXGI budgets (12/16/24 GB cards).
    pub high_vram_max_pool_mb: i32,
    /// Target local VRAM occupancy ratio (`local_usage / local_budget`) centered inside the deadband.
    pub target_pressure: f64,
    /// Upper hysteresis threshold (`local_usage / local_budget`) — triggers smooth step-down before WDDM cliff.
    pub high_water_pressure: f64,
    /// Fast-response upper threshold (`local_usage / local_budget`) — larger bounded step-down to prevent stalls.
    pub panic_pressure: f64,
    /// Lower hysteresis threshold (`local_usage / local_budget`) — below this (after cooldown + confirm), gently grows pool.
    pub low_water_pressure: f64,
    /// Allowance (MB) for non-streaming textures counted inside UE5's `r.Streaming.PoolSize`.
    pub non_stream_tex_allowance_mb: f64,
    /// Quantization step (MB) so `r.Streaming.PoolSize` never jitters on small VRAM fluctuations.
    pub quantum_mb: i32,
    /// Minimum / maximum single-tick step-down (MB) in normal high-water vs panic zone.
    pub min_step_down_mb: i32,
    pub max_step_down_mb: i32,
    pub panic_max_step_down_mb: i32,
    /// Single-tick step-up (MB) once sustained low-water is confirmed.
    pub step_up_mb: i32,
    /// Consecutive low-water ticks required before growing the pool.
    pub grow_confirm_ticks: u32,
    /// Cooldown ticks after any shrink before growth is permitted (prevents sawtooth oscillation).
    pub grow_cooldown_ticks: u32,
}

impl VramHysteresisConfig {
    /// Single source of truth for the shipped tuning (used by `Default` and the GameThread static).
    pub const DEFAULT: Self = Self {
        min_pool_mb: 1200,
        max_pool_mb: 2600,
        high_vram_max_pool_mb: 3200,
        target_pressure: 0.83,
        high_water_pressure: 0.855,
        panic_pressure: 0.895,
        low_water_pressure: 0.77,
        non_stream_tex_allowance_mb: 192.0,
        quantum_mb: 64,
        min_step_down_mb: 128,
        max_step_down_mb: 384,
        panic_max_step_down_mb: 512,
        step_up_mb: 128,
        grow_confirm_ticks: 3,
        grow_cooldown_ticks: 5,
    };
}

impl Default for VramHysteresisConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VramHysteresisAction {
    Hold,
    Init,
    Shrink,
    Grow,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VramHysteresisDecision {
    pub action: VramHysteresisAction,
    pub target_pool_mb: i32,
    pub pressure_ratio: f64,
    pub budget_safe_pool_mb: i32,
}

#[inline]
fn quantize_pool_mb(raw_mb: f64, min_mb: i32, max_mb: i32, quantum_mb: i32) -> i32 {
    let lo = min_mb.min(max_mb);
    let hi = max_mb.max(min_mb);
    if !raw_mb.is_finite() {
        return hi;
    }
    if raw_mb <= lo as f64 {
        return lo;
    }
    if raw_mb >= hi as f64 {
        return hi;
    }
    let q = quantum_mb.max(1) as f64;
    let snapped = (raw_mb / q).round() * q;
    (snapped as i32).clamp(lo, hi)
}

/// Pure, deterministic, offline-testable GameThread VRAM budget hysteresis state machine.
/// Smoothly bounds `r.Streaming.PoolSize` in `[min_pool_mb, max_pool_mb]` using live DXGI
/// `local_usage_mb / local_budget_mb` and UE5's `GAllocatedTexturePoolSize`.
#[derive(Debug, Clone)]
pub struct VramBudgetHysteresisController {
    cfg: VramHysteresisConfig,
    target_pool_mb: Option<i32>,
    grow_cooldown: u32,
    low_streak: u32,
    shrink_count: u64,
    grow_count: u64,
    /// Sequence number of the last DXGI sample consumed by `step_sample` (0 = none yet).
    last_seq: u64,
}

impl Default for VramBudgetHysteresisController {
    fn default() -> Self {
        Self::new(VramHysteresisConfig::default())
    }
}

impl VramBudgetHysteresisController {
    pub const fn new(cfg: VramHysteresisConfig) -> Self {
        Self {
            cfg,
            target_pool_mb: None,
            grow_cooldown: 0,
            low_streak: 0,
            shrink_count: 0,
            grow_count: 0,
            last_seq: 0,
        }
    }

    pub fn reset(&mut self) {
        self.target_pool_mb = None;
        self.grow_cooldown = 0;
        self.low_streak = 0;
        self.shrink_count = 0;
        self.grow_count = 0;
        self.last_seq = 0;
    }

    #[inline]
    pub fn current_target_pool_mb(&self) -> i32 {
        self.target_pool_mb.unwrap_or(self.cfg.max_pool_mb)
    }

    #[inline]
    pub fn shrink_count(&self) -> u64 {
        self.shrink_count
    }

    #[inline]
    pub fn grow_count(&self) -> u64 {
        self.grow_count
    }

    /// Advance the controller only when `seq` is a DXGI sample it has not consumed yet.
    /// The GameThread enforces CVars every 60 frames (~0.5-2.5 Hz depending on FPS) while DXGI is
    /// sampled at 1 Hz, so re-stepping the same stale sample would double-shrink on one reading and
    /// make cooldown/confirm counts depend on FPS. A repeated `seq` returns `Hold` with no state change.
    pub fn step_sample(
        &mut self,
        seq: u64,
        local_usage_mb: f64,
        local_budget_mb: f64,
        alloc_tex_pool_mb: i64,
    ) -> VramHysteresisDecision {
        if seq != 0 && seq == self.last_seq {
            let cur = self.current_target_pool_mb();
            let pressure = if local_budget_mb.is_finite() && local_budget_mb > 0.0 && local_usage_mb.is_finite() {
                (local_usage_mb / local_budget_mb).clamp(0.0, 2.0)
            } else {
                0.0
            };
            return VramHysteresisDecision {
                action: VramHysteresisAction::Hold,
                target_pool_mb: cur,
                pressure_ratio: pressure,
                budget_safe_pool_mb: cur,
            };
        }
        self.last_seq = seq;
        self.step(local_usage_mb, local_budget_mb, alloc_tex_pool_mb)
    }

    /// Advance the hysteresis controller by one 1 Hz sample from live DXGI `QueryVideoMemoryInfo`.
    pub fn step(
        &mut self,
        local_usage_mb: f64,
        local_budget_mb: f64,
        alloc_tex_pool_mb: i64,
    ) -> VramHysteresisDecision {
        if !local_usage_mb.is_finite() || !local_budget_mb.is_finite() || local_budget_mb < 512.0 {
            let cur = self.current_target_pool_mb();
            return VramHysteresisDecision {
                action: VramHysteresisAction::Hold,
                target_pool_mb: cur,
                pressure_ratio: 0.0,
                budget_safe_pool_mb: cur,
            };
        }

        let effective_max = if local_budget_mb >= 10_000.0 {
            self.cfg.high_vram_max_pool_mb
        } else {
            self.cfg.max_pool_mb
        }
        .max(self.cfg.min_pool_mb);

        let pressure = (local_usage_mb / local_budget_mb).clamp(0.0, 2.0);
        let budget_safe_pool = if alloc_tex_pool_mb > 0 && local_usage_mb > 0.0 {
            let non_stream_mb = (local_usage_mb - (alloc_tex_pool_mb as f64)).max(0.0);
            let safe_vram_mb = local_budget_mb * self.cfg.target_pressure;
            let raw_safe = safe_vram_mb - non_stream_mb + self.cfg.non_stream_tex_allowance_mb;
            quantize_pool_mb(raw_safe, self.cfg.min_pool_mb, effective_max, self.cfg.quantum_mb)
        } else if pressure > self.cfg.high_water_pressure {
            self.cfg.min_pool_mb
        } else {
            effective_max
        };

        // 1. First valid DXGI sample: initialize proactively to the budget-safe ceiling so we NEVER
        //    overshoot into a WDDM paging cliff right after hot-reload or level load.
        let Some(cur) = self.target_pool_mb else {
            let init_target = if alloc_tex_pool_mb > 0 || pressure > self.cfg.high_water_pressure {
                budget_safe_pool
            } else {
                effective_max
            };
            self.target_pool_mb = Some(init_target);
            if init_target < effective_max {
                self.grow_cooldown = self.cfg.grow_cooldown_ticks;
            }
            return VramHysteresisDecision {
                action: VramHysteresisAction::Init,
                target_pool_mb: init_target,
                pressure_ratio: pressure,
                budget_safe_pool_mb: budget_safe_pool,
            };
        };

        // 2. Above high-water mark (> 85.5% DXGI budget): smoothly step pool down (faster if >= 89.5%),
        //    snapping off any unused slack above live texture allocations first so relief is immediate.
        if pressure > self.cfg.high_water_pressure {
            self.low_streak = 0;
            self.grow_cooldown = self.cfg.grow_cooldown_ticks;
            let excess_mb = (local_usage_mb - local_budget_mb * self.cfg.target_pressure).max(0.0);
            let max_step = if pressure >= self.cfg.panic_pressure {
                self.cfg.panic_max_step_down_mb
            } else {
                self.cfg.max_step_down_mb
            };
            let step_mb = (excess_mb * 0.65).clamp(self.cfg.min_step_down_mb as f64, max_step as f64);
            let anchor = if alloc_tex_pool_mb > 0 {
                let live_anchor = ((alloc_tex_pool_mb as f64) + self.cfg.non_stream_tex_allowance_mb).round() as i32;
                cur.min(live_anchor)
            } else {
                cur
            };
            let mut desired = quantize_pool_mb(
                (anchor as f64) - step_mb,
                self.cfg.min_pool_mb,
                effective_max,
                self.cfg.quantum_mb,
            );
            desired = desired.min(cur);
            if desired == cur && cur > self.cfg.min_pool_mb {
                desired = (cur - self.cfg.min_step_down_mb).max(self.cfg.min_pool_mb);
            }
            if desired < cur {
                self.target_pool_mb = Some(desired);
                self.shrink_count += 1;
                return VramHysteresisDecision {
                    action: VramHysteresisAction::Shrink,
                    target_pool_mb: desired,
                    pressure_ratio: pressure,
                    budget_safe_pool_mb: budget_safe_pool,
                };
            }
            return VramHysteresisDecision {
                action: VramHysteresisAction::Hold,
                target_pool_mb: cur,
                pressure_ratio: pressure,
                budget_safe_pool_mb: budget_safe_pool,
            };
        }

        // 3. Below low-water mark (< 77% DXGI budget): grow gently only after cooldown + sustained streak,
        //    and never above `budget_safe_pool` so we do not bounce back into high-water.
        if pressure < self.cfg.low_water_pressure {
            if self.grow_cooldown > 0 {
                self.grow_cooldown -= 1;
                self.low_streak = 0;
                return VramHysteresisDecision {
                    action: VramHysteresisAction::Hold,
                    target_pool_mb: cur,
                    pressure_ratio: pressure,
                    budget_safe_pool_mb: budget_safe_pool,
                };
            }
            self.low_streak = self.low_streak.saturating_add(1);
            if self.low_streak >= self.cfg.grow_confirm_ticks {
                let cap = budget_safe_pool.min(effective_max);
                if cur < cap {
                    let next = quantize_pool_mb(
                        ((cur + self.cfg.step_up_mb).min(cap)) as f64,
                        self.cfg.min_pool_mb,
                        cap,
                        self.cfg.quantum_mb,
                    );
                    if next > cur {
                        self.target_pool_mb = Some(next);
                        self.grow_count += 1;
                        self.low_streak = 0;
                        return VramHysteresisDecision {
                            action: VramHysteresisAction::Grow,
                            target_pool_mb: next,
                            pressure_ratio: pressure,
                            budget_safe_pool_mb: budget_safe_pool,
                        };
                    }
                }
            }
            return VramHysteresisDecision {
                action: VramHysteresisAction::Hold,
                target_pool_mb: cur,
                pressure_ratio: pressure,
                budget_safe_pool_mb: budget_safe_pool,
            };
        }

        // 4. Inside deadband [77%, 85.5%]: hold rock-steady (zero sawtooth!).
        //    Proactive anti-overshoot: if climbing past 82% while target still has >256 MB unused excess
        //    above `budget_safe_pool`, tighten smoothly before touching 85.5%.
        self.low_streak = 0;
        if self.grow_cooldown > 0 {
            self.grow_cooldown -= 1;
        }
        if pressure > 0.82 && alloc_tex_pool_mb > 0 && cur > budget_safe_pool + 256 {
            let next = (cur - self.cfg.max_step_down_mb).max(budget_safe_pool);
            if next < cur {
                self.target_pool_mb = Some(next);
                self.grow_cooldown = self.cfg.grow_cooldown_ticks;
                self.shrink_count += 1;
                return VramHysteresisDecision {
                    action: VramHysteresisAction::Shrink,
                    target_pool_mb: next,
                    pressure_ratio: pressure,
                    budget_safe_pool_mb: budget_safe_pool,
                };
            }
        }

        VramHysteresisDecision {
            action: VramHysteresisAction::Hold,
            target_pool_mb: cur,
            pressure_ratio: pressure,
            budget_safe_pool_mb: budget_safe_pool,
        }
    }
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
    /// Opt-in FSR 3.1 Frame Generation + NVIDIA Reflex (`ASA_FRAME_GEN=1`, strictly default `false`!).
    pub frame_gen_enabled: bool,
}

impl Default for HookConfig {
    fn default() -> Self {
        Self {
            hooks_enabled: true,
            dlss_quality_lock: true,
            target_screen_pct: 66.7,
            frame_gen_enabled: false,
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
        let frame_gen_enabled = hooks_enabled && parse_bool("ASA_FRAME_GEN", false);
        let target_screen_pct = get("ASA_SCREEN_PERCENTAGE")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(50.0, 100.0))
            .unwrap_or(66.7);
        Self {
            hooks_enabled,
            dlss_quality_lock,
            target_screen_pct,
            frame_gen_enabled,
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
        if self.dlss_quality_lock { true } else { requested }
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

/// Build an ABI-transparent x64 atomic counter trampoline (zero register/XMM/stack/EFLAGS clobber):
/// `pushfq; lock inc qword ptr [rip + disp32]; popfq; <prologue>; jmp resume_addr`.
/// The `u64` counter lives at `tramp_addr + counter_off` inside the same executable page.
pub fn build_counter_trampoline_bytes(
    orig_addr: usize,
    tramp_addr: usize,
    counter_off: usize,
    prologue: &[u8],
    rip_rel: Option<(usize, usize)>,
) -> Result<Vec<u8>, &'static str> {
    if prologue.len() < 14 {
        return Err("prologue shorter than 14 bytes");
    }
    const PREFIX_LEN: usize = 10; // 1 (pushfq) + 8 (lock inc [rip+disp32]) + 1 (popfq)
    if counter_off < PREFIX_LEN + prologue.len() + 14 || (counter_off & 7) != 0 {
        return Err("counter_off must be 8-byte aligned and past stub end");
    }
    let disp = i32::try_from((counter_off as isize) - 9).map_err(|_| "disp overflow")?;
    let mut out = Vec::with_capacity(PREFIX_LEN + prologue.len() + 14);
    out.push(0x9C); // pushfq
    out.extend_from_slice(&[0xF0, 0x48, 0xFF, 0x05]); // lock inc qword ptr [rip + disp32]
    out.extend_from_slice(&disp.to_le_bytes());
    out.push(0x9D); // popfq
    let inner = build_trampoline_bytes(orig_addr, tramp_addr + PREFIX_LEN, prologue, rip_rel)?;
    out.extend_from_slice(&inner);
    Ok(out)
}

/// Lock-free live hook & CVar telemetry snapshot written on GameThread and read by `runtime.rs`.
#[derive(Debug, Clone, Copy)]
pub struct HookTelemetrySnapshot {
    pub hooks_installed: u32,
    pub dlss_lock_active: bool,
    pub frame_gen_active: bool,
    pub apply_settings_calls: u64,
    pub res_scale_overrides: u64,
    pub dlss_disable_blocked: u64,
    pub fsr_fi_disable_blocked: u64,
    pub cvar_enforcements: u64,
    pub live_screen_pct: f32,
    pub live_dlss_enable: i32,
    pub live_dlss_supported: bool,
    pub live_fsr_enable: i32,
    pub live_fsr_fi_enable: i32,
    pub live_reflex_enable: i32,
    pub live_reflex_mode: i32,
    pub live_avg_fps_engine: f32,
    pub live_avg_ms_engine: f32,
    pub live_ffx_fi_fps: f32,
    pub live_ffx_fi_ms: f32,
    pub live_aa_method: i32,
    pub live_hzb_occlusion: i32,
    pub live_cloud_ess: i32,
    pub live_cloud_async: i32,
    pub live_lumen_refl_async: i32,
    pub live_lumen_cull_ug: i32,
    pub live_anim_budget: i32,
    pub live_mesh_pool_mb: i32,
    pub live_ngx_enable: i32,
    pub live_tex_pool_mb: i32,
    pub live_drop_mips: i32,
    pub live_hidden_prim_scale: f32,
    pub live_io_cache_mb: i32,
    pub live_limit_to_vram: i32,
    pub live_d3d12_adj_pool: i32,
    pub live_frames_full_upd: i32,
    pub live_fixed_pool: i32,
    pub live_vt_pool_scale: f32,
    pub live_nanite_pool_mb: i32,
    pub live_eff_tex_pool_mb: i64,
    pub live_alloc_tex_pool_mb: i64,
    pub live_pool_vram_pct: i32,
    pub live_dlss_support_enum: u8,
    pub live_dlss_mode_enum: u8,
    pub grhi_vendor_id: u32,
    pub d3d12_enhanced_barriers: u32,
    pub ngx_proton_flag: u8,
    pub dlss_d3d12_setting: u8,
    pub ngx_init_calls: u32,
    pub ngx_init_rc: u32,
    pub nvngx_core_loaded: bool,
    pub nvngx_dlss_loaded: bool,
    pub sl_interposer_loaded: bool,
    pub sl_dlss_loaded: bool,
    pub sl_reflex_loaded: bool,
    pub amd_ffx_fg_loaded: bool,
    pub dlss_is_active_calls: u64,
    pub dlss_begin_view_calls: u64,
    pub dlss_add_passes_calls: u64,
    pub ngx_exec_dlss_calls: u64,
    pub tsr_add_passes_calls: u64,
    pub vram_hyst_active: bool,
    pub vram_hyst_pool_mb: i32,
    pub vram_hyst_pressure_pct: f32,
    pub vram_hyst_shrinks: u64,
    pub vram_hyst_grows: u64,
}

static HOOKS_INSTALLED_COUNT: AtomicU32 = AtomicU32::new(0);
static DLSS_LOCK_ACTIVE: AtomicBool = AtomicBool::new(false);
static FRAME_GEN_ACTIVE: AtomicBool = AtomicBool::new(false);
static APPLY_SETTINGS_CALLS: AtomicU64 = AtomicU64::new(0);
static RES_SCALE_OVERRIDES: AtomicU64 = AtomicU64::new(0);
static DLSS_DISABLE_BLOCKED: AtomicU64 = AtomicU64::new(0);
static FSR_FI_DISABLE_BLOCKED: AtomicU64 = AtomicU64::new(0);
static CVAR_ENFORCEMENTS: AtomicU64 = AtomicU64::new(0);

static SNAP_SCREEN_PCT_BITS: AtomicU32 = AtomicU32::new(0);
static SNAP_DLSS_ENABLE: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_DLSS_SUPPORTED: AtomicBool = AtomicBool::new(false);
static SNAP_FSR_ENABLE: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_FSR_FI_ENABLE: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_REFLEX_ENABLE: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_REFLEX_MODE: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_AVG_FPS_ENGINE_BITS: AtomicU32 = AtomicU32::new(0);
static SNAP_AVG_MS_ENGINE_BITS: AtomicU32 = AtomicU32::new(0);
static SNAP_FFX_FI_FPS_BITS: AtomicU32 = AtomicU32::new(0);
static SNAP_FFX_FI_MS_BITS: AtomicU32 = AtomicU32::new(0);
static SNAP_AA_METHOD: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_HZB_OCCLUSION: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_CLOUD_ESS: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_CLOUD_ASYNC: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_LUMEN_REFL_ASYNC: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_LUMEN_CULL_UG: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_ANIM_BUDGET: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_MESH_POOL_MB: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_NGX_ENABLE: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_TEX_POOL_MB: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_DROP_MIPS: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_HIDDEN_PRIM_SCALE_BITS: AtomicU32 = AtomicU32::new(0);
static SNAP_IO_CACHE_MB: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_LIMIT_TO_VRAM: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_D3D12_ADJ_POOL: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_FRAMES_FULL_UPD: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_FIXED_POOL: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_VT_POOL_SCALE_BITS: AtomicU32 = AtomicU32::new(0);
static SNAP_NANITE_POOL_MB: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_EFF_TEX_POOL_MB: AtomicU64 = AtomicU64::new(0);
static SNAP_ALLOC_TEX_POOL_MB: AtomicU64 = AtomicU64::new(0);
static SNAP_POOL_VRAM_PCT: AtomicU32 = AtomicU32::new(u32::MAX);
static SNAP_DLSS_SUPPORT_ENUM: AtomicU32 = AtomicU32::new(0xFF);
static SNAP_DLSS_MODE_ENUM: AtomicU32 = AtomicU32::new(0xFF);
static SNAP_GRHI_VENDOR_ID: AtomicU32 = AtomicU32::new(0);
static SNAP_D3D12_ENHANCED_BARRIERS: AtomicU32 = AtomicU32::new(0);
static SNAP_NGX_PROTON_FLAG: AtomicU32 = AtomicU32::new(0xFF);
static SNAP_DLSS_D3D12_SETTING: AtomicU32 = AtomicU32::new(0xFF);
static SNAP_NGX_INIT_CALLS: AtomicU32 = AtomicU32::new(0);
static SNAP_NGX_INIT_RC: AtomicU32 = AtomicU32::new(0);
static SNAP_NVNGX_CORE_LOADED: AtomicBool = AtomicBool::new(false);
static SNAP_NVNGX_LOADED: AtomicBool = AtomicBool::new(false);
static SNAP_SL_INTERPOSER_LOADED: AtomicBool = AtomicBool::new(false);
static SNAP_SL_DLSS_LOADED: AtomicBool = AtomicBool::new(false);
static SNAP_SL_REFLEX_LOADED: AtomicBool = AtomicBool::new(false);
static SNAP_AMD_FFX_FG_LOADED: AtomicBool = AtomicBool::new(false);
static PROBE_DLSS_IS_ACTIVE_ADDR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PROBE_DLSS_BEGIN_VIEW_ADDR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PROBE_DLSS_COUNTER_ADDR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PROBE_NGX_COUNTER_ADDR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PROBE_TSR_COUNTER_ADDR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SNAP_VRAM_HYST_ACTIVE: AtomicBool = AtomicBool::new(false);
static SNAP_VRAM_HYST_POOL_MB: AtomicU32 = AtomicU32::new(0);
static SNAP_VRAM_HYST_PRESSURE_BITS: AtomicU32 = AtomicU32::new(0);
static SNAP_VRAM_HYST_SHRINKS: AtomicU64 = AtomicU64::new(0);
static SNAP_VRAM_HYST_GROWS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn read_probe_counter(addr: &std::sync::atomic::AtomicUsize) -> u64 {
    let p = addr.load(Ordering::Acquire);
    if p == 0 {
        0
    } else {
        unsafe { (*(p as *const AtomicU64)).load(Ordering::Relaxed) }
    }
}

pub fn read_telemetry_snapshot() -> HookTelemetrySnapshot {
    HookTelemetrySnapshot {
        hooks_installed: HOOKS_INSTALLED_COUNT.load(Ordering::Acquire),
        dlss_lock_active: DLSS_LOCK_ACTIVE.load(Ordering::Acquire),
        frame_gen_active: FRAME_GEN_ACTIVE.load(Ordering::Acquire),
        apply_settings_calls: APPLY_SETTINGS_CALLS.load(Ordering::Acquire),
        res_scale_overrides: RES_SCALE_OVERRIDES.load(Ordering::Acquire),
        dlss_disable_blocked: DLSS_DISABLE_BLOCKED.load(Ordering::Acquire),
        fsr_fi_disable_blocked: FSR_FI_DISABLE_BLOCKED.load(Ordering::Acquire),
        cvar_enforcements: CVAR_ENFORCEMENTS.load(Ordering::Acquire),
        live_screen_pct: f32::from_bits(SNAP_SCREEN_PCT_BITS.load(Ordering::Acquire)),
        live_dlss_enable: SNAP_DLSS_ENABLE.load(Ordering::Acquire) as i32,
        live_dlss_supported: SNAP_DLSS_SUPPORTED.load(Ordering::Acquire),
        live_fsr_enable: SNAP_FSR_ENABLE.load(Ordering::Acquire) as i32,
        live_fsr_fi_enable: SNAP_FSR_FI_ENABLE.load(Ordering::Acquire) as i32,
        live_reflex_enable: SNAP_REFLEX_ENABLE.load(Ordering::Acquire) as i32,
        live_reflex_mode: SNAP_REFLEX_MODE.load(Ordering::Acquire) as i32,
        live_avg_fps_engine: f32::from_bits(SNAP_AVG_FPS_ENGINE_BITS.load(Ordering::Acquire)),
        live_avg_ms_engine: f32::from_bits(SNAP_AVG_MS_ENGINE_BITS.load(Ordering::Acquire)),
        live_ffx_fi_fps: f32::from_bits(SNAP_FFX_FI_FPS_BITS.load(Ordering::Acquire)),
        live_ffx_fi_ms: f32::from_bits(SNAP_FFX_FI_MS_BITS.load(Ordering::Acquire)),
        live_aa_method: SNAP_AA_METHOD.load(Ordering::Acquire) as i32,
        live_hzb_occlusion: SNAP_HZB_OCCLUSION.load(Ordering::Acquire) as i32,
        live_cloud_ess: SNAP_CLOUD_ESS.load(Ordering::Acquire) as i32,
        live_cloud_async: SNAP_CLOUD_ASYNC.load(Ordering::Acquire) as i32,
        live_lumen_refl_async: SNAP_LUMEN_REFL_ASYNC.load(Ordering::Acquire) as i32,
        live_lumen_cull_ug: SNAP_LUMEN_CULL_UG.load(Ordering::Acquire) as i32,
        live_anim_budget: SNAP_ANIM_BUDGET.load(Ordering::Acquire) as i32,
        live_mesh_pool_mb: SNAP_MESH_POOL_MB.load(Ordering::Acquire) as i32,
        live_ngx_enable: SNAP_NGX_ENABLE.load(Ordering::Acquire) as i32,
        live_tex_pool_mb: SNAP_TEX_POOL_MB.load(Ordering::Acquire) as i32,
        live_drop_mips: SNAP_DROP_MIPS.load(Ordering::Acquire) as i32,
        live_hidden_prim_scale: f32::from_bits(SNAP_HIDDEN_PRIM_SCALE_BITS.load(Ordering::Acquire)),
        live_io_cache_mb: SNAP_IO_CACHE_MB.load(Ordering::Acquire) as i32,
        live_limit_to_vram: SNAP_LIMIT_TO_VRAM.load(Ordering::Acquire) as i32,
        live_d3d12_adj_pool: SNAP_D3D12_ADJ_POOL.load(Ordering::Acquire) as i32,
        live_frames_full_upd: SNAP_FRAMES_FULL_UPD.load(Ordering::Acquire) as i32,
        live_fixed_pool: SNAP_FIXED_POOL.load(Ordering::Acquire) as i32,
        live_vt_pool_scale: f32::from_bits(SNAP_VT_POOL_SCALE_BITS.load(Ordering::Acquire)),
        live_nanite_pool_mb: SNAP_NANITE_POOL_MB.load(Ordering::Acquire) as i32,
        live_eff_tex_pool_mb: SNAP_EFF_TEX_POOL_MB.load(Ordering::Acquire) as i64,
        live_alloc_tex_pool_mb: SNAP_ALLOC_TEX_POOL_MB.load(Ordering::Acquire) as i64,
        live_pool_vram_pct: SNAP_POOL_VRAM_PCT.load(Ordering::Acquire) as i32,
        live_dlss_support_enum: SNAP_DLSS_SUPPORT_ENUM.load(Ordering::Acquire) as u8,
        live_dlss_mode_enum: SNAP_DLSS_MODE_ENUM.load(Ordering::Acquire) as u8,
        grhi_vendor_id: SNAP_GRHI_VENDOR_ID.load(Ordering::Acquire),
        d3d12_enhanced_barriers: SNAP_D3D12_ENHANCED_BARRIERS.load(Ordering::Acquire),
        ngx_proton_flag: SNAP_NGX_PROTON_FLAG.load(Ordering::Acquire) as u8,
        dlss_d3d12_setting: SNAP_DLSS_D3D12_SETTING.load(Ordering::Acquire) as u8,
        ngx_init_calls: SNAP_NGX_INIT_CALLS.load(Ordering::Acquire),
        ngx_init_rc: SNAP_NGX_INIT_RC.load(Ordering::Acquire),
        nvngx_core_loaded: SNAP_NVNGX_CORE_LOADED.load(Ordering::Acquire),
        nvngx_dlss_loaded: SNAP_NVNGX_LOADED.load(Ordering::Acquire),
        sl_interposer_loaded: SNAP_SL_INTERPOSER_LOADED.load(Ordering::Acquire),
        sl_dlss_loaded: SNAP_SL_DLSS_LOADED.load(Ordering::Acquire),
        sl_reflex_loaded: SNAP_SL_REFLEX_LOADED.load(Ordering::Acquire),
        amd_ffx_fg_loaded: SNAP_AMD_FFX_FG_LOADED.load(Ordering::Acquire),
        dlss_is_active_calls: read_probe_counter(&PROBE_DLSS_IS_ACTIVE_ADDR),
        dlss_begin_view_calls: read_probe_counter(&PROBE_DLSS_BEGIN_VIEW_ADDR),
        dlss_add_passes_calls: read_probe_counter(&PROBE_DLSS_COUNTER_ADDR),
        ngx_exec_dlss_calls: read_probe_counter(&PROBE_NGX_COUNTER_ADDR),
        tsr_add_passes_calls: read_probe_counter(&PROBE_TSR_COUNTER_ADDR),
        vram_hyst_active: SNAP_VRAM_HYST_ACTIVE.load(Ordering::Acquire),
        vram_hyst_pool_mb: SNAP_VRAM_HYST_POOL_MB.load(Ordering::Acquire) as i32,
        vram_hyst_pressure_pct: f32::from_bits(SNAP_VRAM_HYST_PRESSURE_BITS.load(Ordering::Acquire)),
        vram_hyst_shrinks: SNAP_VRAM_HYST_SHRINKS.load(Ordering::Acquire),
        vram_hyst_grows: SNAP_VRAM_HYST_GROWS.load(Ordering::Acquire),
    }
}

#[cfg(windows)]
mod win_hooks {
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::host_abi::ClientHostApi;
    use crate::invariants::CvarDriftEvent;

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
        fn FlushInstructionCache(h_process: *mut c_void, lp_base_address: *const c_void, dw_size: usize) -> i32;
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

    struct StandalonePatch {
        target: usize,
        orig_bytes: Vec<u8>,
    }

    static INSTALLED_ONCE: AtomicBool = AtomicBool::new(false);
    static HOST_API_PTR: AtomicUsize = AtomicUsize::new(0);
    static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
    static TARGET_SCREEN_PCT_BITS: AtomicU32 = AtomicU32::new(66.7f32.to_bits());
    static HOOKS_ACTIVE: AtomicBool = AtomicBool::new(false);
    static TICK_COUNT: AtomicU64 = AtomicU64::new(0);
    static ENGINE_TICK_SEEN: AtomicBool = AtomicBool::new(false);
    static RESTORE_ON_TICK_PENDING: AtomicBool = AtomicBool::new(false);
    static RESTORE_ON_TICK_DONE: AtomicBool = AtomicBool::new(false);
    static IN_FLIGHT_DETOURS: AtomicUsize = AtomicUsize::new(0);

    static CVAR_BACKUP: Mutex<CvarStockBackup> = Mutex::new(CvarStockBackup { entries: Vec::new() });
    static CVAR_DRIFTS: Mutex<Vec<CvarDriftEvent>> = Mutex::new(Vec::new());
    static STANDALONE_PATCHES: Mutex<Vec<StandalonePatch>> = Mutex::new(Vec::new());
    static VRAM_HYSTERESIS: Mutex<VramBudgetHysteresisController> =
        Mutex::new(VramBudgetHysteresisController::new(VramHysteresisConfig::DEFAULT));

    struct InFlightGuard;
    impl InFlightGuard {
        #[inline]
        fn enter() -> Self {
            IN_FLIGHT_DETOURS.fetch_add(1, Ordering::AcqRel);
            Self
        }
    }
    impl Drop for InFlightGuard {
        #[inline]
        fn drop(&mut self) {
            IN_FLIGHT_DETOURS.fetch_sub(1, Ordering::Release);
        }
    }

    #[inline]
    fn host_api() -> Option<&'static ClientHostApi> {
        let p = HOST_API_PTR.load(Ordering::Acquire);
        if p == 0 {
            None
        } else {
            Some(unsafe { &*(p as *const ClientHostApi) })
        }
    }

    fn record_standalone_patch(target: usize, orig_bytes: &[u8]) {
        if let Ok(mut g) = STANDALONE_PATCHES.lock() {
            if !g.iter().any(|p| p.target == target) {
                g.push(StandalonePatch {
                    target,
                    orig_bytes: orig_bytes.to_vec(),
                });
            }
        }
    }

    static ORIG_APPLY_SETTINGS: AtomicUsize = AtomicUsize::new(0);
    static ORIG_SET_RES_SCALE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_ENABLE_DLSS: AtomicUsize = AtomicUsize::new(0);
    static ORIG_SET_FSR_FI_ENABLED: AtomicUsize = AtomicUsize::new(0);
    static ORIG_ENGINE_TICK: AtomicUsize = AtomicUsize::new(0);
    static ORIG_SHOOTER_BROWSE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_BROADCAST_TRAVEL_FAILURE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_BROADCAST_NETWORK_FAILURE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_NET_CLOSE_RESULT: AtomicUsize = AtomicUsize::new(0);
    static ORIG_DT_NAVMESH_INIT: AtomicUsize = AtomicUsize::new(0);
    static ORIG_NGX_D3D12_INIT: AtomicUsize = AtomicUsize::new(0);
    static ORIG_NGX_D3D12_INIT_PROJ: AtomicUsize = AtomicUsize::new(0);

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
            ts == CLIENT_EXPECTED_TIMESTAMP && img_sz == CLIENT_EXPECTED_IMAGE_SIZE && ep == CLIENT_EXPECTED_ENTRY_RVA
        }
    }

    fn alloc_exec_near(anchor: usize, size: usize) -> Option<*mut u8> {
        let in_range = |p: usize| (p as isize).wrapping_sub(anchor as isize).unsigned_abs() < 0x5000_0000;
        let base_aligned = anchor & !0xFFFFusize;
        for step in 1usize..1280 {
            let delta = step * 0x0010_0000;
            for cand in [base_aligned.wrapping_add(delta), base_aligned.wrapping_sub(delta)] {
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
        if p.is_null() { None } else { Some(p as *mut u8) }
    }

    unsafe fn install_detour(base: usize, spec: &ClientDetourSpec, detour_fn: usize, orig_slot: &AtomicUsize) -> bool {
        let target = base + spec.rva as usize;
        let n = spec.expected_bytes.len();
        // When hosted by `asa-client-loader` (`VERSION.dll`), route detours through the loader's
        // atomic indirect-jump stub registry so live hot-swaps never race on code bytes!
        if let Some(host) = host_api() {
            let rc = if let Some((disp_off, insn_end)) = spec.rip_rel {
                unsafe {
                    (host.hook_detour_rip)(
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
                    (host.hook_detour)(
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

        let Ok(tramp_bytes) = build_trampoline_bytes(target, tramp as usize, cur, spec.rip_rel) else {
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
            record_standalone_patch(target, cur);
            std::ptr::copy_nonoverlapping(patch_bytes.as_ptr(), target as *mut u8, n);
            let mut _ign = 0u32;
            VirtualProtect(target as *const c_void, n, old, &mut _ign);
            FlushInstructionCache(GetCurrentProcess(), target as *const c_void, n);
        }
        true
    }

    unsafe fn install_counter_probe(base: usize, spec: &ClientDetourSpec, counter_addr_slot: &AtomicUsize) -> bool {
        let target = base + spec.rva as usize;
        let n = spec.expected_bytes.len();
        let cur = unsafe { std::slice::from_raw_parts(target as *const u8, n) };
        if cur != spec.expected_bytes {
            return false;
        }
        let page = if let Some((disp_off, insn_end)) = spec.rip_rel {
            let old_disp = i32::from_le_bytes(cur[disp_off..disp_off + 4].try_into().unwrap());
            let abs_target = (target + insn_end).wrapping_add_signed(old_disp as isize);
            match alloc_exec_near(abs_target, 4096) {
                Some(p) => p,
                None => return false,
            }
        } else {
            match alloc_exec_any(4096) {
                Some(p) => p,
                None => return false,
            }
        };
        const COUNTER_OFF: usize = 128;
        let Ok(tramp_bytes) = build_counter_trampoline_bytes(target, page as usize, COUNTER_OFF, cur, spec.rip_rel)
        else {
            return false;
        };
        let Ok(patch_bytes) = build_abs_jmp14_patch(page as usize, n) else {
            return false;
        };
        unsafe {
            std::ptr::write_bytes(page, 0, 256);
            std::ptr::copy_nonoverlapping(tramp_bytes.as_ptr(), page, tramp_bytes.len());
            FlushInstructionCache(GetCurrentProcess(), page.cast(), tramp_bytes.len());
            counter_addr_slot.store((page as usize) + COUNTER_OFF, Ordering::Release);

            let mut old = 0u32;
            if VirtualProtect(target as *const c_void, n, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                return false;
            }
            record_standalone_patch(target, cur);
            std::ptr::copy_nonoverlapping(patch_bytes.as_ptr(), target as *mut u8, n);
            let mut _ign = 0u32;
            VirtualProtect(target as *const c_void, n, old, &mut _ign);
            FlushInstructionCache(GetCurrentProcess(), target as *const c_void, n);
        }
        true
    }

    unsafe fn find_cvar_by_name(base: usize, name: &str) -> *mut c_void {
        if base == 0 {
            return std::ptr::null_mut();
        }
        let get_mgr: unsafe extern "C" fn() -> *mut c_void =
            unsafe { std::mem::transmute(base + helpers::ICONSOLE_MANAGER_GET_RVA as usize) };
        let mgr = unsafe { get_mgr() };
        if mgr.is_null() {
            return std::ptr::null_mut();
        }
        let vt = unsafe { *(mgr as *const usize) };
        if vt < 0x10000 {
            return std::ptr::null_mut();
        }
        let find_fn_addr = unsafe { *((vt + helpers::ICONSOLE_MANAGER_FIND_CVAR_VTABLE_OFF) as *const usize) };
        if find_fn_addr < 0x10000 {
            return std::ptr::null_mut();
        }
        let find_fn: unsafe extern "C" fn(*mut c_void, *const u16, u8) -> *mut c_void =
            unsafe { std::mem::transmute(find_fn_addr) };
        let mut wide: Vec<u16> = name.encode_utf16().collect();
        wide.push(0);
        unsafe { find_fn(mgr, wide.as_ptr(), 1) }
    }

    fn is_module_loaded(dll_name: &str) -> bool {
        let mut wide: Vec<u16> = dll_name.encode_utf16().collect();
        wide.push(0);
        unsafe { !GetModuleHandleW(wide.as_ptr()).is_null() }
    }

    #[inline]
    unsafe fn cvar_ptr(base: usize, wrapper_rva: u32) -> *mut c_void {
        let p = unsafe {
            std::ptr::read_volatile((base + wrapper_rva as usize + helpers::CVAR_WRAPPER_PTR_OFF) as *const usize)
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

    fn record_cvar_drift(name: &str, expected: String, actual: String, reason: &str) {
        if let Ok(mut g) = CVAR_DRIFTS.lock() {
            if !g.iter().any(|e| e.name == name && e.actual == actual) && g.len() < 64 {
                g.push(CvarDriftEvent {
                    name: name.to_string(),
                    expected,
                    actual,
                    reason: reason.to_string(),
                });
            }
        }
    }

    /// Restore every CVar saved in `CVAR_BACKUP` back to its exact original stock value.
    unsafe fn restore_saved_cvars_now() -> usize {
        let base = EXE_BASE.load(Ordering::Acquire);
        let Ok(mut backup) = CVAR_BACKUP.lock() else {
            return 0;
        };
        if base == 0 {
            let n = backup.saved_count();
            backup.entries.clear();
            return n;
        }
        backup.restore_all(|entry| {
            let icvar = entry.icvar_ptr as *mut c_void;
            if icvar.is_null() {
                return;
            }
            match entry.stock_value {
                CvarValue::Int(orig) => unsafe { cvar_set_int(base, icvar, orig) },
                CvarValue::Float(orig) => unsafe { cvar_set_float(base, icvar, orig) },
            }
        })
    }

    /// GameThread-only CVar enforcement + stock backup capture + drift detection + live telemetry snapshot refresh.
    /// Fast-path reads current value first, saves original stock value BEFORE overriding, and only calls
    /// `IConsoleVariable::Set` if drifted.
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

        if hooks_on && crate::opt_registry::is_enabled(crate::opt_registry::ids::HOOKS_ROOT) {
            let gpu_opts_on = crate::gpu_opts::is_gpu_opts_enabled_runtime();
            // Wave 10 GameThread VRAM budget hysteresis controller (`hook.vram_budget_hysteresis`):
            // dynamically bounds `r.Streaming.PoolSize` in [1200, 2600/3200] MB from live DXGI
            // `QueryVideoMemoryInfo` so local VRAM stays below WDDM's ~90-93% paging cliff without
            // ever collapsing below 1,200 MB (which caused stock UE5's 259 MB/s sawtooth thrash).
            let vram_hyst_on = crate::opt_registry::is_enabled(crate::opt_registry::ids::HOOK_VRAM_BUDGET_HYSTERESIS);
            let hyst_pool_override: Option<i32> = if vram_hyst_on {
                let sample = crate::vram::latest_vram_sample().or_else(|| {
                    let snap = crate::vram::query_vram_snapshot().ok()?;
                    crate::vram::publish_vram_sample(&snap);
                    crate::vram::latest_vram_sample()
                });
                if let Some(s) = sample {
                    let alloc_pool_bytes = unsafe {
                        std::ptr::read_volatile((base + helpers::GTEXTURE_POOL_ALLOC_RVA as usize) as *const i64)
                    };
                    let alloc_pool_mb = (alloc_pool_bytes / (1024 * 1024)).max(0);
                    if let Ok(mut ctrl) = VRAM_HYSTERESIS.lock() {
                        let dec = ctrl.step_sample(s.seq, s.local_usage_mb, s.local_budget_mb, alloc_pool_mb);
                        SNAP_VRAM_HYST_ACTIVE.store(true, Ordering::Release);
                        SNAP_VRAM_HYST_POOL_MB.store(dec.target_pool_mb as u32, Ordering::Release);
                        SNAP_VRAM_HYST_PRESSURE_BITS
                            .store(((dec.pressure_ratio * 100.0) as f32).to_bits(), Ordering::Release);
                        SNAP_VRAM_HYST_SHRINKS.store(ctrl.shrink_count(), Ordering::Release);
                        SNAP_VRAM_HYST_GROWS.store(ctrl.grow_count(), Ordering::Release);
                        Some(dec.target_pool_mb)
                    } else {
                        None
                    }
                } else {
                    SNAP_VRAM_HYST_ACTIVE.store(true, Ordering::Release);
                    None
                }
            } else {
                SNAP_VRAM_HYST_ACTIVE.store(false, Ordering::Release);
                None
            };
            for (spec, opt_id) in iter_default_cvar_entries() {
                if !crate::opt_registry::is_enabled(opt_id) {
                    continue;
                }
                if spec.dlss_only && !dlss_lock {
                    continue;
                }
                if !gpu_opts_on
                    && matches!(
                        spec.wrapper_rva,
                        cvar_rvas::VSM_FORCE_INVALIDATE_DIRECTIONAL
                            | cvar_rvas::VSM_RECEIVER_MASK_LOCAL
                            | cvar_rvas::LUMEN_RADIANCE_CACHE_SORT_TILES
                            | cvar_rvas::BLOOM_ASYNC_COMPUTE
                    )
                {
                    continue;
                }
                let icvar = unsafe { cvar_ptr(base, spec.wrapper_rva) };
                if icvar.is_null() {
                    continue;
                }
                match spec.value {
                    CvarValue::Int(default_want) => {
                        let want = if spec.wrapper_rva == cvar_rvas::STREAMING_POOL_SIZE {
                            hyst_pool_override.unwrap_or(default_want)
                        } else {
                            default_want
                        };
                        let cur = unsafe { cvar_get_int(icvar) };
                        if force_all || cur != Some(want) {
                            if let Some(stock) = cur {
                                if let Ok(mut b) = CVAR_BACKUP.lock() {
                                    b.save_once(
                                        spec.name,
                                        spec.wrapper_rva,
                                        icvar as usize,
                                        CvarValue::Int(stock),
                                        CvarValue::Int(want),
                                    );
                                }
                            }
                            unsafe { cvar_set_int(base, icvar, want) };
                            CVAR_ENFORCEMENTS.fetch_add(1, Ordering::Relaxed);
                            if let Some(after) = unsafe { cvar_get_int(icvar) } {
                                if after != want {
                                    record_cvar_drift(
                                        spec.name,
                                        want.to_string(),
                                        after.to_string(),
                                        "readback mismatch immediately after IConsoleVariable::Set(int32)",
                                    );
                                }
                            }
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
                            if let Some(stock) = cur {
                                if let Ok(mut b) = CVAR_BACKUP.lock() {
                                    b.save_once(
                                        spec.name,
                                        spec.wrapper_rva,
                                        icvar as usize,
                                        CvarValue::Float(stock),
                                        CvarValue::Float(want),
                                    );
                                }
                            }
                            unsafe { cvar_set_float(base, icvar, want) };
                            CVAR_ENFORCEMENTS.fetch_add(1, Ordering::Relaxed);
                            if let Some(after) = unsafe { cvar_get_float(icvar) } {
                                if (after - want).abs() > 0.1 {
                                    record_cvar_drift(
                                        spec.name,
                                        format!("{want:.2}"),
                                        format!("{after:.2}"),
                                        "readback mismatch immediately after IConsoleVariable::Set(float)",
                                    );
                                }
                            }
                        }
                    }
                }
            }
            // Opt-in FSR 3.1 Frame Generation + NVIDIA Reflex (ONLY when `ASA_FRAME_GEN=1`!)
            if FRAME_GEN_ACTIVE.load(Ordering::Acquire) {
                for entry in FRAME_GEN_CVAR_TABLE {
                    let spec = entry.as_verified();
                    let icvar = unsafe { cvar_ptr(base, spec.wrapper_rva) };
                    if icvar.is_null() {
                        continue;
                    }
                    if let CvarValue::Int(want) = spec.value {
                        let cur = unsafe { cvar_get_int(icvar) };
                        if force_all || cur != Some(want) {
                            if let Some(stock) = cur {
                                if let Ok(mut b) = CVAR_BACKUP.lock() {
                                    b.save_once(
                                        spec.name,
                                        spec.wrapper_rva,
                                        icvar as usize,
                                        CvarValue::Int(stock),
                                        CvarValue::Int(want),
                                    );
                                }
                            }
                            unsafe { cvar_set_int(base, icvar, want) };
                            CVAR_ENFORCEMENTS.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        }
        if SNAP_DLSS_D3D12_SETTING.load(Ordering::Acquire) == 0xFF {
            let get_cfg: unsafe extern "C" fn() -> *const u8 =
                unsafe { std::mem::transmute(base + helpers::GET_DLSS_SETTINGS_RVA as usize) };
            let cfg_ptr = unsafe { get_cfg() };
            if !cfg_ptr.is_null() {
                let b_d3d12 = unsafe { std::ptr::read_volatile(cfg_ptr.add(0x31)) };
                SNAP_DLSS_D3D12_SETTING.store(b_d3d12 as u32, Ordering::Release);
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
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::REFLEX_ENABLE)) {
                SNAP_REFLEX_ENABLE.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::REFLEX_MODE)) {
                SNAP_REFLEX_MODE.store(v as u32, Ordering::Release);
            }
            let avg_ms = std::ptr::read_volatile((base + helpers::GAVERAGE_MS_RVA as usize) as *const f32);
            let avg_fps = std::ptr::read_volatile((base + helpers::GAVERAGE_FPS_RVA as usize) as *const f32);
            let fi_fps = std::ptr::read_volatile((base + helpers::FFX_FI_AVG_FPS_RVA as usize) as *const f32);
            let fi_ms = std::ptr::read_volatile((base + helpers::FFX_FI_AVG_MS_RVA as usize) as *const f32);
            if avg_ms.is_finite() {
                SNAP_AVG_MS_ENGINE_BITS.store(avg_ms.to_bits(), Ordering::Release);
            }
            if avg_fps.is_finite() {
                SNAP_AVG_FPS_ENGINE_BITS.store(avg_fps.to_bits(), Ordering::Release);
            }
            if fi_fps.is_finite() {
                SNAP_FFX_FI_FPS_BITS.store(fi_fps.to_bits(), Ordering::Release);
            }
            if fi_ms.is_finite() {
                SNAP_FFX_FI_MS_BITS.store(fi_ms.to_bits(), Ordering::Release);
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
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::NGX_ENABLE)) {
                SNAP_NGX_ENABLE.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::STREAMING_POOL_SIZE)) {
                SNAP_TEX_POOL_MB.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::STREAMING_DROP_MIPS)) {
                SNAP_DROP_MIPS.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_float(cvar_ptr(base, cvar_rvas::STREAMING_HIDDEN_PRIM_SCALE)) {
                SNAP_HIDDEN_PRIM_SCALE_BITS.store(v.to_bits(), Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::IO_DISPATCHER_CACHE_MB)) {
                SNAP_IO_CACHE_MB.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::STREAMING_LIMIT_TO_VRAM)) {
                SNAP_LIMIT_TO_VRAM.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::D3D12_ADJUST_POOL_SIZE_BASED_ON_BUDGET)) {
                SNAP_D3D12_ADJ_POOL.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::STREAMING_FRAMES_FOR_FULL_UPDATE)) {
                SNAP_FRAMES_FULL_UPD.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::STREAMING_USE_FIXED_POOL_SIZE)) {
                SNAP_FIXED_POOL.store(v as u32, Ordering::Release);
            }
            if let Some(v) = cvar_get_float(cvar_ptr(base, cvar_rvas::VT_POOL_SIZE_SCALE)) {
                SNAP_VT_POOL_SCALE_BITS.store(v.to_bits(), Ordering::Release);
            }
            if let Some(v) = cvar_get_int(cvar_ptr(base, cvar_rvas::NANITE_STREAMING_POOL_SIZE)) {
                SNAP_NANITE_POOL_MB.store(v as u32, Ordering::Release);
            }
            let eff_pool_bytes =
                std::ptr::read_volatile((base + helpers::GTEXTURE_POOL_SIZE_RVA as usize) as *const i64);
            let alloc_pool_bytes =
                std::ptr::read_volatile((base + helpers::GTEXTURE_POOL_ALLOC_RVA as usize) as *const i64);
            let pool_vram_pct =
                std::ptr::read_volatile((base + helpers::GPOOL_SIZE_VRAM_PCT_RVA as usize) as *const i32);
            SNAP_EFF_TEX_POOL_MB.store((eff_pool_bytes / (1024 * 1024)) as u64, Ordering::Release);
            SNAP_ALLOC_TEX_POOL_MB.store((alloc_pool_bytes / (1024 * 1024)) as u64, Ordering::Release);
            SNAP_POOL_VRAM_PCT.store(pool_vram_pct as u32, Ordering::Release);
            let sup_enum = std::ptr::read_volatile((base + helpers::DLSS_SUPPORT_ENUM_RVA as usize) as *const u8);
            let mode_enum = std::ptr::read_volatile((base + helpers::DLSS_MODE_ENUM_RVA as usize) as *const u8);
            let vendor = std::ptr::read_volatile((base + helpers::GRHI_VENDOR_ID_RVA as usize) as *const u32);
            let barrier_mode =
                std::ptr::read_volatile((base + helpers::D3D12_ACTIVE_BARRIER_MODE_RVA as usize) as *const u32);
            let proton = std::ptr::read_volatile((base + helpers::NGX_PROTON_FLAG_RVA as usize) as *const u8);
            SNAP_DLSS_SUPPORT_ENUM.store(sup_enum as u32, Ordering::Release);
            SNAP_DLSS_MODE_ENUM.store(mode_enum as u32, Ordering::Release);
            SNAP_GRHI_VENDOR_ID.store(vendor, Ordering::Release);
            SNAP_D3D12_ENHANCED_BARRIERS.store(barrier_mode, Ordering::Release);
            SNAP_NGX_PROTON_FLAG.store(proton as u32, Ordering::Release);
            SNAP_NVNGX_CORE_LOADED.store(is_module_loaded("_nvngx.dll"), Ordering::Release);
            SNAP_NVNGX_LOADED.store(is_module_loaded("nvngx_dlss.dll"), Ordering::Release);
            SNAP_SL_INTERPOSER_LOADED.store(is_module_loaded("sl.interposer.dll"), Ordering::Release);
            SNAP_SL_DLSS_LOADED.store(is_module_loaded("sl.dlss.dll"), Ordering::Release);
            SNAP_SL_REFLEX_LOADED.store(is_module_loaded("sl.reflex.dll"), Ordering::Release);
            SNAP_AMD_FFX_FG_LOADED.store(
                is_module_loaded("amd_fidelityfx_framegeneration_dx12.dll"),
                Ordering::Release,
            );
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
            let orig: unsafe extern "C" fn(*mut c_void, u8) = unsafe { std::mem::transmute(orig_addr) };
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
            let orig: unsafe extern "C" fn(*mut c_void, f32) = unsafe { std::mem::transmute(orig_addr) };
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

    unsafe extern "C" fn detour_set_fsr_fi_enabled(enable: u8) {
        let fg_on = FRAME_GEN_ACTIVE.load(Ordering::Acquire);
        let mut effective = enable;
        if fg_on && enable == 0 {
            effective = 1;
            FSR_FI_DISABLE_BLOCKED.fetch_add(1, Ordering::Relaxed);
        }
        let orig_addr = ORIG_SET_FSR_FI_ENABLED.load(Ordering::Acquire);
        if orig_addr != 0 {
            let orig: unsafe extern "C" fn(u8) = unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(effective) };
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
        let proto = if !url.is_null() {
            unsafe { read_fstring(url) }
        } else {
            String::new()
        };
        let host = if !url.is_null() {
            unsafe { read_fstring((url as *const u8).add(0x10).cast()) }
        } else {
            String::new()
        };
        let port = if !url.is_null() {
            unsafe { *((url as *const u8).add(0x20) as *const i32) }
        } else {
            0
        };
        let valid = if !url.is_null() {
            unsafe { *((url as *const u8).add(0x24) as *const i32) }
        } else {
            0
        };
        let map = if !url.is_null() {
            unsafe { read_fstring((url as *const u8).add(0x28).cast()) }
        } else {
            String::new()
        };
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
        eprintln!("[asa-client-prof] BroadcastTravelFailure(type={failure_type}, err='{err}')");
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
            let orig: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, i32, *const c_void) =
                unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(this, world, net_driver, failure_type, error) };
        }
    }

    unsafe extern "C" fn detour_ngx_d3d12_init(
        app_id: u64,
        app_data_path: *const u16,
        device: *mut c_void,
        info: *const c_void,
        version: u32,
    ) -> u32 {
        SNAP_NGX_INIT_CALLS.fetch_add(1, Ordering::Relaxed);
        let orig_addr = ORIG_NGX_D3D12_INIT.load(Ordering::Acquire);
        let rc = if orig_addr != 0 {
            let orig: unsafe extern "C" fn(u64, *const u16, *mut c_void, *const c_void, u32) -> u32 =
                unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(app_id, app_data_path, device, info, version) }
        } else {
            0xBAD0_FFFF
        };
        SNAP_NGX_INIT_RC.store(rc, Ordering::Release);
        rc
    }

    unsafe extern "C" fn detour_ngx_d3d12_init_proj(
        proj_id: *const u8,
        engine_type: i32,
        engine_ver: *const u8,
        app_data_path: *const u16,
        device: *mut c_void,
        info: *const c_void,
        version: u32,
    ) -> u32 {
        SNAP_NGX_INIT_CALLS.fetch_add(1, Ordering::Relaxed);
        let orig_addr = ORIG_NGX_D3D12_INIT_PROJ.load(Ordering::Acquire);
        let rc = if orig_addr != 0 {
            let orig: unsafe extern "C" fn(
                *const u8,
                i32,
                *const u8,
                *const u16,
                *mut c_void,
                *const c_void,
                u32,
            ) -> u32 = unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(proj_id, engine_type, engine_ver, app_data_path, device, info, version) }
        } else {
            0xBAD0_FFFF
        };
        SNAP_NGX_INIT_RC.store(rc, Ordering::Release);
        rc
    }

    unsafe extern "C" fn detour_dt_navmesh_init(
        this: *mut c_void,
        params: *const crate::mem_fixes::DtNavMeshParams,
    ) -> u32 {
        let orig_addr = ORIG_DT_NAVMESH_INIT.load(Ordering::Acquire);
        if orig_addr == 0 {
            return 0;
        }
        let orig: unsafe extern "C" fn(*mut c_void, *const crate::mem_fixes::DtNavMeshParams) -> u32 =
            unsafe { std::mem::transmute(orig_addr) };
        if params.is_null() {
            return unsafe { orig(this, params) };
        }
        let raw = unsafe { std::ptr::read_unaligned(params) };
        let (capped, changed) = crate::mem_fixes::cap_navmesh_params(raw);
        if changed {
            crate::mem_fixes::record_navmesh_cap();
            unsafe { orig(this, &capped) }
        } else {
            unsafe { orig(this, params) }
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
        eprintln!(
            "[asa-client-prof] FNetCloseResult(reason={reason}) callers=[{}]",
            stack_s.trim()
        );
        let orig_addr = ORIG_NET_CLOSE_RESULT.load(Ordering::Acquire);
        if orig_addr != 0 {
            let orig: unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void = unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(this, reason) }
        } else {
            this
        }
    }

    static AUTO_CONNECT_SENT: AtomicBool = AtomicBool::new(false);
    static AUTO_CONNECT_HELPERS_OK: AtomicBool = AtomicBool::new(false);
    static GPU_PROBE_ACTIVE: AtomicBool = AtomicBool::new(false);
    static GPU_PROBE_OVERRIDE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

    /// Opt-in (`ASA_GPU_PASS_PROBE=1`) diagnostic-only pass-cost profiler on GameThread.
    /// NEVER runs in production or A/B benchmarks; temporarily probes each render subsystem
    /// for 3.5 s and IMMEDIATELY restores its exact original value before advancing.
    mod gpu_pass_probe {
        use std::ffi::c_void;
        use std::fs::OpenOptions;
        use std::io::Write;
        use std::path::PathBuf;
        use std::sync::Mutex;
        use std::sync::atomic::Ordering;
        use std::time::Instant;

        use super::*;
        use crate::vram::query_vram_snapshot;

        // Verified read-only engine globals in ArkAscended.exe (matches runtime.rs)
        const RVA_GSECONDS_PER_CYCLE: usize = 0x0DE7_AE10;
        const RVA_GGAME_THREAD_TIME: usize = 0x0DEF_CCC0;
        const RVA_GRHI_THREAD_TIME: usize = 0x0DEF_CCC4;
        const RVA_GRENDER_THREAD_TIME: usize = 0x0DEF_CCC8;
        const RVA_GGPU_FRAME_TIME: usize = 0x0DEF_FBF0;
        const RVA_GNUM_DRAW_CALLS: usize = 0x0DEB_E058;
        const RVA_GNUM_PRIMS_DRAWN: usize = 0x0DEB_E068;

        #[derive(Clone, Copy)]
        #[allow(dead_code)]
        enum ProbeVal {
            None,
            Int(i32),
            Float(f32),
        }

        #[derive(Clone, Copy)]
        struct ProbeStep {
            label: &'static str,
            cvar: &'static str,
            val: ProbeVal,
        }

        /// Wave 9 Tier 0 probe set: ONLY queue-scheduling switches whose binary help text promises
        /// identical output (no resolution / ray / sample / pool / feature changes). Every candidate
        /// sits between two `BASE` steps so `tools/grind.ts --ab` pairs it against the base on both
        /// sides (cancels slow drift). Three rounds give a repeat check.
        /// Excluded on purpose: `r.SkyAtmosphereAsyncCompute=1` (help text: disables opaque shadow
        /// sampling on the atmosphere -> visible change), read-only `r.D3D12.AllowAsyncCompute`, and
        /// two measured losers from live run 3 (2026-12-09): `r.RDG.AsyncCompute=2` (+4.2 ms GPU,
        /// +27 ms RT) and `r.RDG.AsyncComputeTransientAliasing=0` (+2.9 / -2.3 ms: noise, more VRAM).
        const PROBE_STEPS: &[ProbeStep] = &[
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "Cloud_Async_0",
                cvar: "r.VolumetricRenderTarget.PreferAsyncCompute",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "Lumen_Async_0",
                cvar: "r.Lumen.AsyncCompute",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "Lumen_DiffAsync_0",
                cvar: "r.Lumen.DiffuseIndirect.AsyncCompute",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "Lumen_ReflAsync_0",
                cvar: "r.Lumen.Reflections.AsyncCompute",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "HZB_Occ_0",
                cvar: "r.HZBOcclusion",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "HZB_Async_0",
                cvar: "r.SceneDepthHZBAsyncCompute",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "StochLight_Async_0",
                cvar: "r.StochasticLighting.AsyncCompute",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "VSM_DynHZB_1",
                cvar: "r.Shadow.Virtual.DynamicHZB",
                val: ProbeVal::Int(1),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "Cloud_Async_0",
                cvar: "r.VolumetricRenderTarget.PreferAsyncCompute",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "Lumen_Async_0",
                cvar: "r.Lumen.AsyncCompute",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "Lumen_DiffAsync_0",
                cvar: "r.Lumen.DiffuseIndirect.AsyncCompute",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "Lumen_ReflAsync_0",
                cvar: "r.Lumen.Reflections.AsyncCompute",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "HZB_Occ_0",
                cvar: "r.HZBOcclusion",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "HZB_Async_0",
                cvar: "r.SceneDepthHZBAsyncCompute",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "StochLight_Async_0",
                cvar: "r.StochasticLighting.AsyncCompute",
                val: ProbeVal::Int(0),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
            ProbeStep {
                label: "VSM_DynHZB_1",
                cvar: "r.Shadow.Virtual.DynamicHZB",
                val: ProbeVal::Int(1),
            },
            ProbeStep {
                label: "BASE",
                cvar: "",
                val: ProbeVal::None,
            },
        ];

        struct ProbeState {
            boot_t: Instant,
            start_delay_sec: f64,
            out_path: PathBuf,
            step_idx: usize,
            step_started: Option<Instant>,
            saved_icvar: usize,
            saved_val: ProbeVal,
            frames: u64,
            gpu_sum: f64,
            gt_sum: f64,
            rt_sum: f64,
            rhi_sum: f64,
            draws_sum: u64,
            prims_sum: u64,
            dlss_start: u64,
            ngx_start: u64,
            tsr_start: u64,
            done: bool,
        }

        static STATE: Mutex<Option<ProbeState>> = Mutex::new(None);

        pub fn init_if_requested() {
            let want = matches!(
                crate::opt_registry::override_var("ASA_GPU_PASS_PROBE").as_deref(),
                Some("1" | "true" | "TRUE" | "yes" | "YES")
            );
            if !want {
                return;
            }
            let delay = crate::opt_registry::override_var("ASA_GPU_PASS_PROBE_START_SEC")
                .and_then(|s| s.trim().parse::<f64>().ok())
                .unwrap_or(38.0);
            let out_path = crate::opt_registry::override_var("ASA_GPU_PASS_PROBE_OUT")
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    std::env::var("ASA_PROF_OUT")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                        .map(|p| PathBuf::from(p).with_file_name("asa_gpu_pass_probe.jsonl"))
                        .unwrap_or_else(|| std::env::temp_dir().join("asa_gpu_pass_probe.jsonl"))
                });
            if let Ok(mut g) = STATE.lock() {
                *g = Some(ProbeState {
                    boot_t: Instant::now(),
                    start_delay_sec: delay,
                    out_path,
                    step_idx: 0,
                    step_started: None,
                    saved_icvar: 0,
                    saved_val: ProbeVal::None,
                    frames: 0,
                    gpu_sum: 0.0,
                    gt_sum: 0.0,
                    rt_sum: 0.0,
                    rhi_sum: 0.0,
                    draws_sum: 0,
                    prims_sum: 0,
                    dlss_start: 0,
                    ngx_start: 0,
                    tsr_start: 0,
                    done: false,
                });
                GPU_PROBE_ACTIVE.store(true, Ordering::Release);
            }
        }

        pub unsafe fn tick(base: usize) {
            if !GPU_PROBE_ACTIVE.load(Ordering::Acquire) {
                return;
            }
            let Ok(mut guard) = STATE.lock() else {
                return;
            };
            let Some(st) = guard.as_mut() else {
                return;
            };
            if st.done {
                return;
            }
            let now = Instant::now();
            if now.duration_since(st.boot_t).as_secs_f64() < st.start_delay_sec {
                return;
            }

            if st.step_started.is_none() {
                if st.step_idx >= PROBE_STEPS.len() {
                    st.done = true;
                    GPU_PROBE_OVERRIDE_IN_FLIGHT.store(false, Ordering::Release);
                    return;
                }
                let step = PROBE_STEPS[st.step_idx];
                st.saved_icvar = 0;
                st.saved_val = ProbeVal::None;
                if !step.cvar.is_empty() {
                    let icvar = unsafe { find_cvar_by_name(base, step.cvar) };
                    if !icvar.is_null() {
                        GPU_PROBE_OVERRIDE_IN_FLIGHT.store(true, Ordering::Release);
                        match step.val {
                            ProbeVal::Int(v) => {
                                if let Some(orig) = unsafe { cvar_get_int(icvar) } {
                                    st.saved_icvar = icvar as usize;
                                    st.saved_val = ProbeVal::Int(orig);
                                    unsafe { cvar_set_int(base, icvar, v) };
                                }
                            }
                            ProbeVal::Float(v) => {
                                if let Some(orig) = unsafe { cvar_get_float(icvar) } {
                                    st.saved_icvar = icvar as usize;
                                    st.saved_val = ProbeVal::Float(orig);
                                    unsafe { cvar_set_float(base, icvar, v) };
                                }
                            }
                            ProbeVal::None => {}
                        }
                    }
                } else {
                    GPU_PROBE_OVERRIDE_IN_FLIGHT.store(false, Ordering::Release);
                }
                st.step_started = Some(now);
                st.frames = 0;
                st.gpu_sum = 0.0;
                st.gt_sum = 0.0;
                st.rt_sum = 0.0;
                st.rhi_sum = 0.0;
                st.draws_sum = 0;
                st.prims_sum = 0;
                st.dlss_start = read_probe_counter(&PROBE_DLSS_COUNTER_ADDR);
                st.ngx_start = read_probe_counter(&PROBE_NGX_COUNTER_ADDR);
                st.tsr_start = read_probe_counter(&PROBE_TSR_COUNTER_ADDR);
                return;
            }

            let elapsed = now.duration_since(st.step_started.unwrap()).as_secs_f64();
            // Skip first 0.8s so the GPU pipeline settles after a CVar toggle; accumulate 0.8s..3.6s.
            if elapsed >= 0.8 {
                let spc = unsafe { std::ptr::read_volatile((base + RVA_GSECONDS_PER_CYCLE) as *const f64) };
                let cyc_to_ms = if spc.is_finite() && spc > 1e-12 && spc < 1e-3 {
                    spc * 1000.0
                } else {
                    0.0
                };
                let gt_c = unsafe { std::ptr::read_volatile((base + RVA_GGAME_THREAD_TIME) as *const u32) };
                let rhi_c = unsafe { std::ptr::read_volatile((base + RVA_GRHI_THREAD_TIME) as *const u32) };
                let rt_c = unsafe { std::ptr::read_volatile((base + RVA_GRENDER_THREAD_TIME) as *const u32) };
                let gpu_c = unsafe { std::ptr::read_volatile((base + RVA_GGPU_FRAME_TIME) as *const u32) };
                let draws = unsafe { std::ptr::read_volatile((base + RVA_GNUM_DRAW_CALLS) as *const u32) };
                let prims = unsafe { std::ptr::read_volatile((base + RVA_GNUM_PRIMS_DRAWN) as *const u32) };
                st.frames += 1;
                st.gpu_sum += (gpu_c as f64) * cyc_to_ms;
                st.gt_sum += (gt_c as f64) * cyc_to_ms;
                st.rt_sum += (rt_c as f64) * cyc_to_ms;
                st.rhi_sum += (rhi_c as f64) * cyc_to_ms;
                st.draws_sum += draws as u64;
                st.prims_sum += prims as u64;
            }

            if elapsed >= 3.6 {
                let step = PROBE_STEPS[st.step_idx];
                let nf = st.frames.max(1) as f64;
                let dlss_d = read_probe_counter(&PROBE_DLSS_COUNTER_ADDR).saturating_sub(st.dlss_start);
                let ngx_d = read_probe_counter(&PROBE_NGX_COUNTER_ADDR).saturating_sub(st.ngx_start);
                let tsr_d = read_probe_counter(&PROBE_TSR_COUNTER_ADDR).saturating_sub(st.tsr_start);
                let vram = query_vram_snapshot().ok();
                let (v_local, v_spill) = vram
                    .map(|v| (v.local_usage_mb, v.nonlocal_usage_mb))
                    .unwrap_or((0.0, 0.0));
                let orig_s = match st.saved_val {
                    ProbeVal::Int(v) => format!("{v}"),
                    ProbeVal::Float(v) => format!("{v:.2}"),
                    ProbeVal::None => "none".to_string(),
                };
                if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&st.out_path) {
                    let _ = writeln!(
                        f,
                        "{{\"event\":\"gpu_probe\",\"idx\":{},\"label\":\"{}\",\"cvar\":\"{}\",\"orig\":\"{}\",\"frames\":{},\"gpu_ms\":{:.3},\"gt_ms\":{:.3},\"rt_ms\":{:.3},\"rhi_ms\":{:.3},\"draws\":{},\"prims\":{},\"dlss_calls\":{},\"ngx_calls\":{},\"tsr_calls\":{},\"vram_local_mb\":{:.1},\"vram_spill_mb\":{:.1}}}",
                        st.step_idx,
                        step.label,
                        step.cvar,
                        orig_s,
                        st.frames,
                        st.gpu_sum / nf,
                        st.gt_sum / nf,
                        st.rt_sum / nf,
                        st.rhi_sum / nf,
                        st.draws_sum / st.frames.max(1),
                        st.prims_sum / st.frames.max(1),
                        dlss_d,
                        ngx_d,
                        tsr_d,
                        v_local,
                        v_spill,
                    );
                    let _ = f.flush();
                }

                // Restore original CVar value immediately!
                if st.saved_icvar != 0 {
                    let icvar = st.saved_icvar as *mut c_void;
                    match st.saved_val {
                        ProbeVal::Int(orig) => unsafe { cvar_set_int(base, icvar, orig) },
                        ProbeVal::Float(orig) => unsafe { cvar_set_float(base, icvar, orig) },
                        ProbeVal::None => {}
                    }
                }
                GPU_PROBE_OVERRIDE_IN_FLIGHT.store(false, Ordering::Release);
                st.step_idx += 1;
                st.step_started = None;
            }
        }
    }

    unsafe fn maybe_trigger_auto_connect(engine: *mut c_void, tick: u64) {
        // Wait until MainMenu is ticking stably (~600 ticks, ~7s after boot) so Steam/EOS & viewport are ready.
        if tick < 600 || !AUTO_CONNECT_HELPERS_OK.load(Ordering::Acquire) {
            return;
        }
        if AUTO_CONNECT_SENT.load(Ordering::Acquire) {
            return;
        }
        if std::env::var_os("ASA_AUTO_CONNECT_DONE").is_some() || crate::mem_audit::process_uptime_secs() > 45.0 {
            AUTO_CONNECT_SENT.store(true, Ordering::Release);
            unsafe { std::env::set_var("ASA_AUTO_CONNECT_DONE", "1") };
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
        let handle_open_addr = unsafe { *((vt + helpers::UENGINE_VTABLE_HANDLE_OPEN_OFF) as *const usize) };
        if handle_open_addr == 0 {
            eprintln!("[asa-client-prof] auto_connect aborted: handle_open_addr=0");
            return;
        }
        let handle_open: unsafe extern "C" fn(*mut c_void, *const u16, *mut c_void, *mut c_void) -> u8 =
            unsafe { std::mem::transmute(handle_open_addr) };
        let mut wide: Vec<u16> = target.encode_utf16().collect();
        wide.push(0);
        let rva = handle_open_addr.saturating_sub(base);
        eprintln!(
            "[asa-client-prof] auto_connect invoking HandleOpenCommand(target='{target}', tick={tick}, world={world:p}, fn_rva=0x{rva:x})"
        );
        let rc = unsafe { handle_open(engine, wide.as_ptr(), glog, world) };
        // Mark in the Win32 process environment so future live hot-reloads never re-travel an in-world player.
        unsafe { std::env::set_var("ASA_AUTO_CONNECT_DONE", "1") };
        eprintln!("[asa-client-prof] auto_connect HandleOpenCommand returned rc={rc}");
    }

    unsafe extern "C" fn detour_engine_tick(this: *mut c_void, delta_seconds: f32, idle_mode: u8) {
        let _guard = InFlightGuard::enter();
        ENGINE_TICK_SEEN.store(true, Ordering::Release);
        let tick = TICK_COUNT.fetch_add(1, Ordering::Relaxed);
        if RESTORE_ON_TICK_PENDING.load(Ordering::Acquire) {
            unsafe { restore_saved_cvars_now() };
            RESTORE_ON_TICK_PENDING.store(false, Ordering::Release);
            RESTORE_ON_TICK_DONE.store(true, Ordering::Release);
        } else if (tick == 0 || (tick % 60) == 0) && !GPU_PROBE_OVERRIDE_IN_FLIGHT.load(Ordering::Acquire) {
            // Enforce once on first tick and verify every 60 frames (~1 Hz) on the GameThread
            // (paused only while an opt-in diagnostic GPU pass probe is holding a temporary CVar toggle).
            unsafe { enforce_cvars_on_game_thread(tick == 0) };
        }
        let orig_addr = ORIG_ENGINE_TICK.load(Ordering::Acquire);
        if orig_addr != 0 {
            let orig: unsafe extern "C" fn(*mut c_void, f32, u8) = unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(this, delta_seconds, idle_mode) };
        }
        let base = EXE_BASE.load(Ordering::Acquire);
        if base != 0 && !RESTORE_ON_TICK_DONE.load(Ordering::Acquire) {
            unsafe { gpu_pass_probe::tick(base) };
        }
        if !RESTORE_ON_TICK_DONE.load(Ordering::Acquire) {
            unsafe { maybe_trigger_auto_connect(this, tick) };
        }
    }

    pub fn set_host_api(host: Option<&ClientHostApi>) {
        let ptr = host.map(|h| h as *const ClientHostApi as usize).unwrap_or(0);
        HOST_API_PTR.store(ptr, Ordering::Release);
    }

    pub fn take_cvar_drifts() -> Vec<CvarDriftEvent> {
        if let Ok(mut g) = CVAR_DRIFTS.lock() {
            std::mem::take(&mut *g)
        } else {
            Vec::new()
        }
    }

    /// Cleanly detach all hooks and atomically restore every overridden CVar back to its original stock value.
    /// Safe to invoke during live in-world hot-reload (`asa_payload_detach` -> `FreeLibrary` -> reload v2).
    pub fn detach_hooks_and_restore_cvars() -> DetachSummary {
        HOOKS_ACTIVE.store(false, Ordering::Release);
        DLSS_LOCK_ACTIVE.store(false, Ordering::Release);
        FRAME_GEN_ACTIVE.store(false, Ordering::Release);

        // 1. Restore every overridden CVar back to its saved stock value (preferring GameThread tick when live).
        let cvars_restored =
            if ENGINE_TICK_SEEN.load(Ordering::Acquire) && ORIG_ENGINE_TICK.load(Ordering::Acquire) != 0 {
                let before = CVAR_BACKUP.lock().map(|b| b.saved_count()).unwrap_or(0);
                RESTORE_ON_TICK_DONE.store(false, Ordering::Release);
                RESTORE_ON_TICK_PENDING.store(true, Ordering::Release);
                let deadline = Instant::now() + Duration::from_millis(250);
                while !RESTORE_ON_TICK_DONE.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(1));
                }
                if RESTORE_ON_TICK_DONE.load(Ordering::Acquire) {
                    before
                } else {
                    RESTORE_ON_TICK_PENDING.store(false, Ordering::Release);
                    unsafe { restore_saved_cvars_now() }
                }
            } else {
                unsafe { restore_saved_cvars_now() }
            };

        // 2. Detach Wave 2 GPU timestamp profiler, Wave 5 GPU opts, & all hosted atomic indirect-jump stubs AND standalone patches.
        crate::gpu_prof::detach();
        unsafe { crate::gpu_opts::detach_gpu_opts() };
        let mut hooks_detached = 0usize;
        if let Some(host) = host_api() {
            hooks_detached += (host.detach_all)();
        }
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
                        std::ptr::copy_nonoverlapping(p.orig_bytes.as_ptr(), p.target as *mut u8, p.orig_bytes.len());
                        let mut _ign = 0u32;
                        VirtualProtect(p.target as *const c_void, p.orig_bytes.len(), old, &mut _ign);
                        FlushInstructionCache(GetCurrentProcess(), p.target as *const c_void, p.orig_bytes.len());
                    }
                    hooks_detached += 1;
                }
            }
        }

        // 3. Wait briefly for any in-flight detour callbacks to return before `FreeLibrary`.
        let drain_deadline = Instant::now() + Duration::from_millis(100);
        while IN_FLIGHT_DETOURS.load(Ordering::Acquire) > 0 && Instant::now() < drain_deadline {
            std::thread::sleep(Duration::from_millis(1));
        }

        // 4. Reset generation state so a subsequent attach starts clean.
        HOOKS_INSTALLED_COUNT.store(0, Ordering::Release);
        INSTALLED_ONCE.store(false, Ordering::Release);
        ENGINE_TICK_SEEN.store(false, Ordering::Release);
        RESTORE_ON_TICK_PENDING.store(false, Ordering::Release);
        RESTORE_ON_TICK_DONE.store(false, Ordering::Release);
        TICK_COUNT.store(0, Ordering::Release);
        EXE_BASE.store(0, Ordering::Release);
        HOST_API_PTR.store(0, Ordering::Release);
        if let Ok(mut d) = CVAR_DRIFTS.lock() {
            d.clear();
        }
        if let Ok(mut ctrl) = VRAM_HYSTERESIS.lock() {
            ctrl.reset();
        }
        SNAP_VRAM_HYST_ACTIVE.store(false, Ordering::Release);
        SNAP_VRAM_HYST_POOL_MB.store(0, Ordering::Release);
        SNAP_VRAM_HYST_PRESSURE_BITS.store(0, Ordering::Release);
        SNAP_VRAM_HYST_SHRINKS.store(0, Ordering::Release);
        SNAP_VRAM_HYST_GROWS.store(0, Ordering::Release);
        crate::vram::reset_latest_vram_sample();

        DetachSummary {
            cvars_restored,
            hooks_detached,
        }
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
            let auto_ok = gw == helpers::ENGINE_GET_WORLD_PROLOGUE && gl == helpers::GET_GLOG_PROLOGUE;
            AUTO_CONNECT_HELPERS_OK.store(auto_ok, Ordering::Release);
            if std::env::var("ASA_CONNECT_URL")
                .ok()
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                eprintln!("[asa-client-prof] auto_connect helpers_ok={auto_ok}");
            }
        }

        let cfg = HookConfig::from_env();
        EXE_BASE.store(base, Ordering::Release);
        HOOKS_ACTIVE.store(cfg.hooks_enabled, Ordering::Release);
        DLSS_LOCK_ACTIVE.store(cfg.dlss_quality_lock, Ordering::Release);
        FRAME_GEN_ACTIVE.store(cfg.frame_gen_enabled, Ordering::Release);
        TARGET_SCREEN_PCT_BITS.store(cfg.target_screen_pct.to_bits(), Ordering::Release);

        // Opt-in diagnostic probes (`ASA_DLSS_PROBE=1` or `ASA_GPU_PASS_PROBE=1` or active hooks):
        // ABI-transparent atomic counters proving live DLSS vs TSR execution per frame.
        let want_dlss_probe = cfg.hooks_enabled
            || matches!(
                std::env::var("ASA_DLSS_PROBE").ok().as_deref(),
                Some("1" | "true" | "TRUE" | "yes" | "YES")
            )
            || matches!(
                crate::opt_registry::override_var("ASA_GPU_PASS_PROBE").as_deref(),
                Some("1" | "true" | "TRUE" | "yes" | "YES")
            );
        if want_dlss_probe {
            unsafe {
                let _ = install_counter_probe(base, &PROBE_DLSS_IS_ACTIVE, &PROBE_DLSS_IS_ACTIVE_ADDR);
                let _ = install_counter_probe(base, &PROBE_DLSS_BEGIN_VIEW, &PROBE_DLSS_BEGIN_VIEW_ADDR);
                let _ = install_counter_probe(base, &PROBE_DLSS_ADD_PASSES, &PROBE_DLSS_COUNTER_ADDR);
                let _ = install_counter_probe(base, &PROBE_NGX_EXEC_DLSS, &PROBE_NGX_COUNTER_ADDR);
                let _ = install_counter_probe(base, &PROBE_TSR_ADD_PASSES, &PROBE_TSR_COUNTER_ADDR);
                let _ = install_detour(
                    base,
                    &HOOK_NGX_D3D12_INIT,
                    detour_ngx_d3d12_init as *const () as usize,
                    &ORIG_NGX_D3D12_INIT,
                );
                let _ = install_detour(
                    base,
                    &HOOK_NGX_D3D12_INIT_PROJ,
                    detour_ngx_d3d12_init_proj as *const () as usize,
                    &ORIG_NGX_D3D12_INIT_PROJ,
                );
            }
        }
        gpu_pass_probe::init_if_requested();

        // Opt-in local direct-IP MP compat (`ASA_ALLOW_LOCAL_MP=1`): verify 17-byte prologue of
        // `FNetworkVersion::IsNetworkCompatible` (0x016D7150) and patch `mov al, 1; ret`.
        if is_local_mp_compat_requested(std::env::var("ASA_ALLOW_LOCAL_MP").ok().as_deref()) {
            unsafe {
                let target = base + PATCH_IS_NETWORK_COMPATIBLE.rva as usize;
                let cur =
                    std::slice::from_raw_parts(target as *const u8, PATCH_IS_NETWORK_COMPATIBLE.expected_bytes.len());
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
                eprintln!(
                    "[asa-client-prof] local_mp hooks browse_ok={browse_ok} travel_fail_ok={tf_ok} net_fail_ok={nf_ok} net_close_ok={nc_ok}"
                );
            }
        }

        // For clean `ASA_CLIENT_HOOKS=0` baseline keep ZERO code patches unless opt-in `ASA_GPU_PASS_PROBE=1`
        // needs GameThread tick scheduling to measure per-pass GPU costs.
        if !cfg.hooks_enabled {
            if GPU_PROBE_ACTIVE.load(Ordering::Acquire) {
                unsafe {
                    let _ = install_detour(
                        base,
                        &HOOK_ENGINE_TICK,
                        detour_engine_tick as *const () as usize,
                        &ORIG_ENGINE_TICK,
                    );
                }
            }
            if matches!(
                std::env::var("ASA_GPU_PROF").ok().as_deref().map(str::trim),
                Some("1" | "true" | "TRUE" | "on" | "ON")
            ) {
                let _ = crate::gpu_prof::install(base, host_api());
            }
            return;
        }

        // Install permanent Wave 2 exact per-pass D3D12/RDG hardware GPU timestamp profiler (<0.05 ms overhead).
        let _ = crate::gpu_prof::install(base, host_api());
        // Install Wave 5A VSM directional sun hysteresis snap & enable Wave 5B/6A zero-downgrade GPU opts (`ASA_GPU_OPTS`, default ON).
        unsafe {
            let _ = crate::gpu_opts::install_gpu_opts(base, crate::gpu_opts::GpuOptsConfig::from_env(), host_api());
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
            if cfg.frame_gen_enabled
                && install_detour(
                    base,
                    &HOOK_SET_FSR_FI_ENABLED,
                    detour_set_fsr_fi_enabled as *const () as usize,
                    &ORIG_SET_FSR_FI_ENABLED,
                )
            {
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
            if crate::mem_fixes::MemFixConfig::from_env().enabled
                && install_detour(
                    base,
                    &HOOK_DT_NAVMESH_INIT,
                    detour_dt_navmesh_init as *const () as usize,
                    &ORIG_DT_NAVMESH_INIT,
                )
            {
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

pub fn attach_with_host(host: Option<&crate::host_abi::ClientHostApi>) {
    #[cfg(windows)]
    {
        win_hooks::set_host_api(host);
        win_hooks::ensure_hooks_installed();
    }
    #[cfg(not(windows))]
    {
        let _ = host;
    }
}

pub fn detach_hooks_and_restore_cvars() -> DetachSummary {
    #[cfg(windows)]
    {
        win_hooks::detach_hooks_and_restore_cvars()
    }
    #[cfg(not(windows))]
    {
        DetachSummary::default()
    }
}

pub fn take_cvar_drifts() -> Vec<crate::invariants::CvarDriftEvent> {
    #[cfg(windows)]
    {
        win_hooks::take_cvar_drifts()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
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
        assert!(TIER0_CVAR_TABLE.len() >= 18);
        let all_cvars: Vec<VerifiedClientCvar> = iter_default_cvar_entries()
            .map(|(c, _)| c)
            .chain(FRAME_GEN_CVAR_TABLE.iter().map(|e| e.as_verified()))
            .collect();
        assert!(all_cvars.len() >= 35);

        // Explicitly prove removed visual-bug / experimental / quality-cut / biome-risk CVars stay OUT of all tables.
        let banned = [
            "r.EarlyZPassMovable",
            "r.VolumetricCloud.EmptySpaceSkipping",
            "r.VolumetricRenderTarget.Mode",
            "r.VolumetricFog.ConservativeDepth",
            "fx.Niagara.Scalability.VisibilityCulling",
            "fx.Niagara.AllowVisibilityCullingForDynamicBounds",
            "r.Shadow.Virtual.Clipmap.WPODisableDistance",
            "r.LumenScene.SurfaceCache.AtlasSize",
            "r.Shadow.Virtual.SMRT.RayCountDirectional",
            "r.VolumetricCloud.ViewRaySampleMaxCount",
            "r.VolumetricCloud.StepSizeOnZeroConservativeDensity",
            "r.VT.PoolSizeScale",
            "r.Nanite.Streaming.StreamingPoolSize",
            "r.Nanite.CoarseStreamingMeshMemoryPoolSizeInMB",
            "wp.Runtime.ForceRuntimeSpatialHashZCulling",
            "r.RenderTargetPoolMin",
            "r.LumenScene.GlobalSDF.Resolution",
            "r.AOGlobalDistanceField.NumClipmaps",
            "r.LumenScene.SurfaceCache.NumFramesToKeepUnusedPages",
            "r.Shadow.Virtual.Clipmap.WPODisableDistance.LodBias",
        ];

        let mut names = HashSet::new();
        let mut wrappers = HashSet::new();
        for c in &all_cvars {
            for b in banned {
                assert!(
                    !c.name.eq_ignore_ascii_case(b),
                    "CVar '{}' must NOT be in any client CVar table",
                    b
                );
            }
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
    fn cvar_stock_backup_saves_once_and_restores_exact_stock_values_on_detach() {
        // Simulate live CVar store: stock values before payload v1 attaches.
        let mut live_store: HashMap<u32, CvarValue> = HashMap::new();
        live_store.insert(cvar_rvas::HZB_OCCLUSION, CvarValue::Int(0));
        live_store.insert(cvar_rvas::SCREEN_PERCENTAGE, CvarValue::Float(100.0));
        live_store.insert(cvar_rvas::ANIM_BUDGET_ENABLED, CvarValue::Int(0));

        let mut backup = CvarStockBackup::new();

        // Payload v1 overrides all 3 CVars (first time captures stock values).
        let v1_overrides = [
            ("r.HZBOcclusion", cvar_rvas::HZB_OCCLUSION, CvarValue::Int(1)),
            (
                "r.ScreenPercentage",
                cvar_rvas::SCREEN_PERCENTAGE,
                CvarValue::Float(66.7),
            ),
            ("a.Budget.Enabled", cvar_rvas::ANIM_BUDGET_ENABLED, CvarValue::Int(1)),
        ];
        for (name, rva, want) in v1_overrides {
            let cur = live_store[&rva];
            assert!(backup.save_once(name, rva, 0x1000 + rva as usize, cur, want));
            live_store.insert(rva, want);
        }
        assert_eq!(backup.saved_count(), 3);

        // Subsequent 1 Hz enforcement ticks must NOT overwrite the captured stock value!
        assert!(!backup.save_once(
            "r.ScreenPercentage",
            cvar_rvas::SCREEN_PERCENTAGE,
            0x1000 + cvar_rvas::SCREEN_PERCENTAGE as usize,
            CvarValue::Float(66.7),
            CvarValue::Float(66.7),
        ));
        assert_eq!(live_store[&cvar_rvas::HZB_OCCLUSION], CvarValue::Int(1));
        assert_eq!(live_store[&cvar_rvas::SCREEN_PERCENTAGE], CvarValue::Float(66.7));
        assert_eq!(live_store[&cvar_rvas::ANIM_BUDGET_ENABLED], CvarValue::Int(1));

        // Payload v1 detaches -> EVERY overridden CVar is atomically restored to its stock value!
        let restored = backup.restore_all(|entry| {
            live_store.insert(entry.wrapper_rva, entry.stock_value);
        });
        assert_eq!(restored, 3);
        assert_eq!(backup.saved_count(), 0);
        assert_eq!(live_store[&cvar_rvas::HZB_OCCLUSION], CvarValue::Int(0));
        assert_eq!(live_store[&cvar_rvas::SCREEN_PERCENTAGE], CvarValue::Float(100.0));
        assert_eq!(live_store[&cvar_rvas::ANIM_BUDGET_ENABLED], CvarValue::Int(0));

        // Payload v2 attaches without `a.Budget.Enabled` -> it stays at stock `0`!
        let v2_overrides = [
            ("r.HZBOcclusion", cvar_rvas::HZB_OCCLUSION, CvarValue::Int(1)),
            (
                "r.ScreenPercentage",
                cvar_rvas::SCREEN_PERCENTAGE,
                CvarValue::Float(66.7),
            ),
        ];
        for (name, rva, want) in v2_overrides {
            let cur = live_store[&rva];
            assert!(backup.save_once(name, rva, 0x1000 + rva as usize, cur, want));
            live_store.insert(rva, want);
        }
        assert_eq!(live_store[&cvar_rvas::ANIM_BUDGET_ENABLED], CvarValue::Int(0));
        assert_eq!(live_store[&cvar_rvas::HZB_OCCLUSION], CvarValue::Int(1));
    }

    #[test]
    fn hook_config_parses_env_and_computes_dlss_overrides() {
        let def = HookConfig::from_env_fn(|_| None);
        assert!(def.hooks_enabled);
        assert!(def.dlss_quality_lock);
        assert!(!def.frame_gen_enabled, "ASA_FRAME_GEN must default OFF (0)");
        assert!((def.target_screen_pct - 66.7).abs() < 1e-4);
        assert!((def.effective_resolution_scale(1.0) * 85.0 - 66.7).abs() < 1e-3);
        assert!(def.effective_dlss_enable(false));

        let fg_on = HookConfig::from_env_fn(|k| (k == "ASA_FRAME_GEN").then(|| "1".into()));
        assert!(fg_on.frame_gen_enabled);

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
    fn counter_trampoline_encodes_pushfq_lock_inc_popfq_and_resume() {
        let orig_addr: usize = 0x1_44C0_CE90;
        let tramp_addr: usize = 0x1_3F00_0000;
        let counter_off: usize = 128;
        let bytes = build_counter_trampoline_bytes(
            orig_addr,
            tramp_addr,
            counter_off,
            PROBE_DLSS_ADD_PASSES.expected_bytes,
            None,
        )
        .expect("counter trampoline build");
        assert_eq!(bytes[0], 0x9C); // pushfq
        assert_eq!(&bytes[1..5], &[0xF0, 0x48, 0xFF, 0x05]); // lock inc [rip+disp32]
        let disp = i32::from_le_bytes(bytes[5..9].try_into().unwrap());
        assert_eq!((9isize + disp as isize) as usize, counter_off);
        assert_eq!(bytes[9], 0x9D); // popfq
        assert_eq!(&bytes[10..25], PROBE_DLSS_ADD_PASSES.expected_bytes);
        assert_eq!(&bytes[25..31], &[0xFF, 0x25, 0, 0, 0, 0]);
        let resume = u64::from_le_bytes(bytes[31..39].try_into().unwrap());
        assert_eq!(resume, (orig_addr + PROBE_DLSS_ADD_PASSES.expected_bytes.len()) as u64);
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
        assert_eq!(
            img_sz, CLIENT_EXPECTED_IMAGE_SIZE,
            "ArkAscended.exe SizeOfImage mismatch"
        );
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

        // 1. Verify all 4 detour prologues + 3 counter probes + opt-in local-MP patches/hooks byte-for-byte.
        for h in ALL_CLIENT_HOOKS.iter().chain(ALL_COUNTER_PROBES.iter()).chain(
            [
                &HOOK_SET_FSR_FI_ENABLED,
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
            read_at_rva(helpers::ENGINE_GET_WORLD_RVA, helpers::ENGINE_GET_WORLD_PROLOGUE.len()),
            helpers::ENGINE_GET_WORLD_PROLOGUE
        );
        assert_eq!(
            read_at_rva(helpers::GET_GLOG_RVA, helpers::GET_GLOG_PROLOGUE.len()),
            helpers::GET_GLOG_PROLOGUE
        );
        assert_eq!(
            read_at_rva(
                helpers::ICONSOLE_MANAGER_GET_RVA,
                helpers::ICONSOLE_MANAGER_GET_PROLOGUE.len()
            ),
            helpers::ICONSOLE_MANAGER_GET_PROLOGUE
        );
        let mul_bytes = read_at_rva(0x0D04_AF98, 4);
        let mul_f32 = f32::from_le_bytes(mul_bytes.try_into().unwrap());
        assert!(
            (mul_f32 - HookConfig::RES_SCALE_MULTIPLIER).abs() < 1e-4,
            "0x0D04AF98 multiplier mismatch: got {mul_f32}"
        );

        // 3. Verify EVERY CVar ctor function actually references its claimed `.data` wrapper_rva!
        // Scans the 256-byte ctor body for RIP-relative disp32 resolving to `wrapper_rva` (or `wrapper_rva + 8`).
        for c in iter_default_cvar_entries()
            .map(|(c, _)| c)
            .chain(FRAME_GEN_CVAR_TABLE.iter().map(|e| e.as_verified()))
        {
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

        // 4. Verify the two UE 5.8.3 pool-thrashing gate instructions in `ArkAscended.exe`:
        // - `0x036702E3`: `cmp byte ptr [r13+25Ch], 0` (`bLimitPoolSizeToVRAM` check in `UpdateBudget`)
        // - `0x04981091`: `cmp dword ptr [rip+...], 0` (`D3D12.AdjustTexturePoolSizeBasedOnBudget` in `RHIGetTextureMemoryStats`)
        assert_eq!(
            read_at_rva(0x0367_02E3, 8),
            [0x41, 0x80, 0xBD, 0x5C, 0x02, 0x00, 0x00, 0x00],
            "UpdateBudget bLimitPoolSizeToVRAM gate mismatch at 0x036702E3"
        );
        assert_eq!(
            read_at_rva(0x0498_1091, 7),
            [0x83, 0x3D, 0x4C, 0x9F, 0x07, 0x09, 0x00],
            "RHIGetTextureMemoryStats D3D12.AdjustTexturePoolSizeBasedOnBudget gate mismatch at 0x04981091"
        );
    }

    #[test]
    fn streaming_cvars_prevent_vram_budget_oscillation_thrash_loop() {
        let find = |name: &str| {
            iter_default_cvar_entries()
                .map(|(c, _)| c)
                .find(|c| c.name.eq_ignore_ascii_case(name))
        };
        assert_eq!(
            find("r.Streaming.LimitPoolSizeToVRAM").map(|c| c.value),
            Some(CvarValue::Int(0)),
            "LimitPoolSizeToVRAM must be 0 so UpdateBudget does not clamp PoolSize to oscillating free VRAM"
        );
        assert_eq!(
            find("D3D12.AdjustTexturePoolSizeBasedOnBudget").map(|c| c.value),
            Some(CvarValue::Int(0)),
            "D3D12.AdjustTexturePoolSizeBasedOnBudget must be 0 so 0x04981199 does not slash pool -300MB/tick at 90% budget"
        );
        assert!(
            find("r.Streaming.FramesForFullUpdate").is_none(),
            "FramesForFullUpdate must stay at stock 5 (setting 1 amplifies per-frame eviction churn 5x)"
        );
        assert!(
            find("r.Streaming.DropMips").is_none(),
            "DropMips must stay at stock 0 (never evict cached/hidden mips)"
        );
        match find("r.Streaming.PoolSize").map(|c| c.value) {
            Some(CvarValue::Int(mb)) if mb >= 2600 => {}
            other => panic!("r.Streaming.PoolSize must be >= 2600 MB, got {other:?}"),
        }
    }

    #[test]
    fn asa_sdk_cvar_specs_match_client_cvar_table_bit_for_bit() {
        let mut matched = 0usize;
        for c in iter_default_cvar_entries()
            .map(|(c, _)| c)
            .chain(FRAME_GEN_CVAR_TABLE.iter().map(|e| e.as_verified()))
        {
            if let Some(sdk) = asa_sdk::cvars::client::ALL
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(c.name))
            {
                assert_eq!(
                    c.wrapper_rva, sdk.wrapper_rva,
                    "wrapper_rva drift vs asa-sdk for {}",
                    c.name
                );
                assert_eq!(c.ctor_rva, sdk.ctor_rva, "ctor_rva drift vs asa-sdk for {}", c.name);
                matched += 1;
            }
        }
        assert!(
            matched >= 35,
            "expected >= 35 table CVars verified against asa-sdk, got {matched}"
        );
    }

    #[test]
    fn vram_hysteresis_kills_wddm_cliff_and_prevents_382mb_sawtooth_collapse() {
        let mut ctrl = VramBudgetHysteresisController::default();

        // 1. Reproduce exact Wave 9 Run 3 RTX 3070 B2 WDDM cliff state:
        //    vram_local = 6,512 MB / 6,913 MB (94.2%), alloc_tex_pool = 1,716 MB (non-stream = 4,796 MB).
        let d0 = ctrl.step(6512.0, 6913.0, 1716);
        assert_eq!(d0.action, VramHysteresisAction::Init);
        assert!(
            d0.target_pool_mb >= 1200 && d0.target_pool_mb <= 1408,
            "must immediately pull pool down below 1,408 MB while respecting 1,200 MB floor (got {})",
            d0.target_pool_mb
        );

        // 2. If VRAM stays above 85.5% while UE5 trims mips, controller steps smoothly down to >= 1,200 MB
        //    and NEVER collapses to stock UE5's 382 MB thrash floor!
        for _ in 0..10 {
            let d = ctrl.step(6250.0, 6913.0, 1400);
            assert!(
                d.target_pool_mb >= 1200,
                "hard 1,200 MB floor violated: {}",
                d.target_pool_mb
            );
        }
        assert_eq!(ctrl.current_target_pool_mb(), 1200);

        // 3. Once VRAM settles inside the deadband [77%, 85.5%] (e.g., 5,820 / 6,913 = 84.2%),
        //    50 consecutive ticks produce ZERO shrink/grow oscillation (zero sawtooth!).
        let shrinks_before = ctrl.shrink_count();
        let grows_before = ctrl.grow_count();
        for tick in 0..50 {
            let jitter = if tick % 2 == 0 { 5820.0 } else { 5650.0 };
            let d = ctrl.step(jitter, 6913.0, 1020);
            assert_eq!(d.action, VramHysteresisAction::Hold);
            assert_eq!(d.target_pool_mb, 1200);
        }
        assert_eq!(ctrl.shrink_count(), shrinks_before);
        assert_eq!(ctrl.grow_count(), grows_before);

        // 4. When player enters a lighter biome (VRAM drops to 4,600 / 6,913 = 66.5%, alloc = 900 MB,
        //    non-stream = 3,700 MB -> budget_safe = 2,230 MB), controller waits for cooldown + 3 confirm
        //    ticks and then grows smoothly in 128 MB steps (no abrupt spike!).
        let mut grew = false;
        for _ in 0..12 {
            let d = ctrl.step(4600.0, 6913.0, 900);
            if d.action == VramHysteresisAction::Grow {
                grew = true;
                assert!(
                    d.target_pool_mb <= 1344,
                    "first growth step must be smooth (+128 MB), got {}",
                    d.target_pool_mb
                );
                break;
            }
        }
        assert!(
            grew,
            "controller must gently recover pool size when VRAM drops below low-water"
        );
        assert!(ctrl.grow_count() >= 1);

        // 5. High-VRAM GPU (16 GB / 14,500 MB budget) stays at full 3,200 MB pool with zero throttling.
        let mut big_gpu = VramBudgetHysteresisController::default();
        let big = big_gpu.step(6500.0, 14500.0, 1730);
        assert_eq!(big.action, VramHysteresisAction::Init);
        assert_eq!(big.target_pool_mb, 3200);
        assert_eq!(big_gpu.shrink_count(), 0);

        // 6. Proactive attach right after Stock A (vram=5,500/6,900 = 79.7%, alloc=640 -> non-stream=4,860):
        //    initializes directly to 1,200 MB so Patched B never spikes to 2,600 -> 6,640 MB WDDM cliff!
        let mut fresh_b = VramBudgetHysteresisController::default();
        let b0 = fresh_b.step(5500.0, 6900.0, 640);
        assert_eq!(b0.action, VramHysteresisAction::Init);
        assert_eq!(b0.target_pool_mb, 1200);
    }

    #[test]
    fn vram_hysteresis_ignores_stale_dxgi_sample_so_fps_cannot_double_shrink() {
        // GameThread enforcement runs every 60 frames (~1.6 Hz at 100 FPS) but DXGI refreshes at 1 Hz:
        // the same high-pressure sample is seen twice and must shrink only once.
        let mut ctrl = VramBudgetHysteresisController::default();
        let init = ctrl.step_sample(1, 5000.0, 6913.0, 1500);
        assert_eq!(init.action, VramHysteresisAction::Init);
        let first = ctrl.step_sample(2, 6300.0, 6913.0, 1700);
        assert_eq!(first.action, VramHysteresisAction::Shrink);
        let after_first = ctrl.current_target_pool_mb();
        for _ in 0..5 {
            let again = ctrl.step_sample(2, 6300.0, 6913.0, 1700);
            assert_eq!(again.action, VramHysteresisAction::Hold);
            assert_eq!(again.target_pool_mb, after_first);
        }
        assert_eq!(ctrl.shrink_count(), 1);
        assert_eq!(
            ctrl.step_sample(3, 6300.0, 6913.0, 1700).action,
            VramHysteresisAction::Shrink
        );
        assert_eq!(ctrl.shrink_count(), 2);
    }

    #[test]
    fn vram_hysteresis_closed_loop_holds_rtx3070_under_88pct_without_pool_collapse() {
        // Closed-loop model of an 8 GB RTX 3070 (DXGI budget 6,913 MB): local usage = non-streaming
        // residents + streamed textures, where the streamer fills up to min(pool, demand) and UE5 needs
        // a few seconds to evict down to a newly lowered pool. Demand swings through a heavy biome
        // (redwoods + dinos, Wave 9 Run 3 cliff), a light biome and back.
        let budget = 6913.0_f64;
        let mut ctrl = VramBudgetHysteresisController::default();
        let mut streamed = 2300.0_f64;
        let mut max_settled_pressure = 0.0_f64;
        let mut min_pool = i32::MAX;
        let mut pool_changes = 0u32;
        let mut prev_pool = None;
        for sec in 0..600u64 {
            let (non_stream, demand): (f64, f64) = match sec {
                0..=179 => (4300.0, 2400.0),   // heavy biome: unbounded would sit at 6,700 / 6,913 = 96.9%
                180..=359 => (3500.0, 1100.0), // light biome
                _ => (4500.0, 2600.0),         // heavier return trip
            };
            let usage = non_stream + streamed;
            let d = ctrl.step_sample(sec + 1, usage, budget, streamed.round() as i64);
            let pool = d.target_pool_mb as f64;
            min_pool = min_pool.min(d.target_pool_mb);
            if prev_pool.is_some_and(|p| p != d.target_pool_mb) {
                pool_changes += 1;
            }
            prev_pool = Some(d.target_pool_mb);
            // Streamer: evicts toward the pool at <= 300 MB/s, streams in toward demand at <= 200 MB/s.
            let want = demand.min(pool);
            streamed = if want < streamed {
                (streamed - 300.0).max(want)
            } else {
                (streamed + 200.0).min(want)
            };
            // Ignore the 15 s transient after each biome change; steady state is what WDDM pages on.
            let settled = !matches!(sec % 180, 0..=14);
            if settled {
                max_settled_pressure = max_settled_pressure.max((non_stream + streamed) / budget);
            }
        }
        assert!(
            max_settled_pressure <= 0.88,
            "settled local VRAM must stay <= 88% of DXGI budget, got {:.1}%",
            max_settled_pressure * 100.0
        );
        assert!(
            min_pool >= 1200,
            "pool must never collapse below 1,200 MB (stock UE5 drops to 382 MB), got {min_pool}"
        );
        assert!(
            pool_changes <= 24,
            "pool must not sawtooth: {pool_changes} changes in 600 s"
        );
    }
}

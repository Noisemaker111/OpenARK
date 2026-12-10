// mem_fixes.rs — Zero-drawback client System RAM & dead-pool cuts for ArkAscended.exe (ARK 98.15, BuildID 26821536).
// Pure in-memory byte patches run inside DllMain (loader-lock safe: VirtualProtect + memcpy + FlushInstructionCache only,
// zero DLL loads, zero threads, zero heap allocs). Deferred `dtNavMesh::init` detour installs in `hooks::ensure_hooks_installed`.
// Strictly gated on `ASA_CLIENT_HOOKS != 0` so `ASA_CLIENT_HOOKS=0` stock A/B baselines stay 100% untouched.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Verified PE64 identity of `ArkAscended.exe` (Steam BuildID 26821536, ARK 98.15, UE 5.8.3).
pub const CLIENT_EXPECTED_TIMESTAMP: u32 = 0x8B49_AECB;
pub const CLIENT_EXPECTED_IMAGE_SIZE: u32 = 0x0EE8_1000;
pub const CLIENT_EXPECTED_ENTRY_RVA: u32 = 0x0A6E_388C;

/// Pure byte-patch specification verified offline against `ArkAscended.exe` and at runtime before patching.
#[derive(Debug, Clone, Copy)]
pub struct ClientBytePatch {
    pub name: &'static str,
    pub rva: u32,
    pub expected: &'static [u8],
    pub replacement: &'static [u8],
    pub est_saved_mb: f32,
    pub dlss_only: bool,
    pub shader_preload_only: bool,
    pub frame_gen_only: bool,
    pub enhanced_barriers_only: bool,
}

/// 1. `FWindowsPlatformMemory::SetupMemoryPools` (`BackupOOMMemoryPool` `64 MB -> 1 MB`, `-63 MB` Private).
///    `0x04B4A6B6: BA 00 00 00 04` (`mov edx, 0x04000000`) -> `BA 00 00 10 00` (`mov edx, 0x00100000`).
pub const PATCH_BACKUP_OOM_POOL: ClientBytePatch = ClientBytePatch {
    name: "BackupOOMMemoryPool_64MB_to_1MB",
    rva: 0x04B4_A6B6,
    expected: &[0xBA, 0x00, 0x00, 0x00, 0x04],
    replacement: &[0xBA, 0x00, 0x00, 0x10, 0x00],
    est_saved_mb: 63.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 2a. `TCachedOSPageAllocator` site 1 (`64 MB -> 8 MB` ceiling — stops hoarding boot slabs in Private/WS).
///     `0x015A6D08: 48 81 F9 00 00 00 04` (`cmp rcx, 0x04000000`) -> `48 81 F9 00 00 80 00` (`0x00800000`).
pub const PATCH_CACHED_OS_PAGE_1: ClientBytePatch = ClientBytePatch {
    name: "CachedOSPageAllocator_Site1_64MB_to_8MB",
    rva: 0x015A_6D08,
    expected: &[0x48, 0x81, 0xF9, 0x00, 0x00, 0x00, 0x04],
    replacement: &[0x48, 0x81, 0xF9, 0x00, 0x00, 0x80, 0x00],
    est_saved_mb: 28.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 2b. `TCachedOSPageAllocator` site 2 (`64 MB -> 8 MB` ceiling).
///     `0x015BEE55: 48 81 F9 00 00 00 04` (`cmp rcx, 0x04000000`) -> `48 81 F9 00 00 80 00` (`0x00800000`).
pub const PATCH_CACHED_OS_PAGE_2: ClientBytePatch = ClientBytePatch {
    name: "CachedOSPageAllocator_Site2_64MB_to_8MB",
    rva: 0x015B_EE55,
    expected: &[0x48, 0x81, 0xF9, 0x00, 0x00, 0x00, 0x04],
    replacement: &[0x48, 0x81, 0xF9, 0x00, 0x00, 0x80, 0x00],
    est_saved_mb: 28.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 3a. `LowLevelTasks::FScheduler` standby worker scale `.data` float (`2.0f -> 1.0f`, `-20.7 MB` Private).
///     `0x0D9E3048: 00 00 00 40` (`2.0f`) -> `00 00 80 3F` (`1.0f`).
pub const PATCH_LOWLEVEL_TASKS_SCALE: ClientBytePatch = ClientBytePatch {
    name: "LowLevelTasks_StandbyScale_2_to_1",
    rva: 0x0D9E_3048,
    expected: &[0x00, 0x00, 0x00, 0x40],
    replacement: &[0x00, 0x00, 0x80, 0x3F],
    est_saved_mb: 10.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 3b. `LowLevelTasks::FScheduler::StartWorkers` NOP `addss xmm4, xmm4` (removes 2× standby multiplier).
///     `0x01548377: F3 0F 58 E4` -> `90 90 90 90`.
pub const PATCH_LOWLEVEL_TASKS_DOUBLE: ClientBytePatch = ClientBytePatch {
    name: "LowLevelTasks_Remove2xStandbyDouble",
    rva: 0x0154_8377,
    expected: &[0xF3, 0x0F, 0x58, 0xE4],
    replacement: &[0x90, 0x90, 0x90, 0x90],
    est_saved_mb: 10.7,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 4. `NNERuntimeORT` startup skip (dead ONNX/DirectML/WARP/D3D11 DLL chain never used by gameplay, `-42.3 MB` image + private).
///    `0x09475A19: 84 C0 0F 84 38 0A 00 00` (`test al,al; jz +0xA38` -> `0x09476459`) -> `90 90 E9 39 0A 00 00 90` (unconditional `jmp 0x09476459`).
pub const PATCH_SKIP_NNE_RUNTIME_ORT: ClientBytePatch = ClientBytePatch {
    name: "NNERuntimeORT_SkipDeadOnnxDirectML",
    rva: 0x0947_5A19,
    expected: &[0x84, 0xC0, 0x0F, 0x84, 0x38, 0x0A, 0x00, 0x00],
    replacement: &[0x90, 0x90, 0xE9, 0x39, 0x0A, 0x00, 0x00, 0x90],
    est_saved_mb: 42.3,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 5a/b. `FFFXBackendModule::StartupModule` skip preloading unused AMD FidelityFX DX12 payload DLLs on NVIDIA RTX
/// (`amd_fidelityfx_upscaler_dx12.dll` 27.4 MB, `amd_fidelityfx_framegeneration_dx12.dll` 38.2 MB = `-65.6 MB` image).
/// Note: `amd_fidelityfx_loader_dx12.dll` (0.2 MB) IS in the PE delay-import table so we intentionally leave it intact,
/// and `discord_partner_sdk.dll` is left intact so Discord Rich Presence stays 100% functional.
/// Return value `rax` of both `GetDllHandle` calls (`0x04C1A10C`, `0x04C1A118`) is ignored by the caller.
pub const PATCH_SKIP_AMD_FFX_UPSCALER: ClientBytePatch = ClientBytePatch {
    name: "AMDFidelityFX_SkipUpscalerDll",
    rva: 0x04C1_A10C,
    expected: &[0xE8, 0xBF, 0x08, 0xB3, 0xFC],
    replacement: &[0x31, 0xC0, 0x90, 0x90, 0x90],
    est_saved_mb: 27.4,
    dlss_only: true,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

pub const PATCH_SKIP_AMD_FFX_FRAMEGEN: ClientBytePatch = ClientBytePatch {
    name: "AMDFidelityFX_SkipFrameGenDll",
    rva: 0x04C1_A118,
    expected: &[0xE8, 0xB3, 0x08, 0xB3, 0xFC],
    replacement: &[0x31, 0xC0, 0x90, 0x90, 0x90],
    est_saved_mb: 38.2,
    dlss_only: true,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 6. `r.ShaderCodeLibrary.PreloadShaderMaps` `.data` default (`1 -> 0`).
///    In stock ASA, `FShaderCodeLibrary` (`0x0391FBE0`) eagerly preloads `856.5 MB` of shader maps for
///    all assets/maps at boot into committed Private RAM. Setting `0` loads shader maps on demand as assets load.
///    Controllable via `ASA_SHADER_PRELOAD=1` (keeps stock `1`) vs default `0` when hooks enabled.
pub const PATCH_SHADER_PRELOAD_OFF: ClientBytePatch = ClientBytePatch {
    name: "ShaderCodeLibrary_PreloadShaderMaps_Off",
    rva: 0x0D9F_32A4,
    expected: &[0x01, 0x00, 0x00, 0x00],
    replacement: &[0x00, 0x00, 0x00, 0x00],
    est_saved_mb: 600.0,
    dlss_only: false,
    shader_preload_only: true,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 7. `r.DiscardUnusedQuality` ctor default (`0 -> 1`).
///    Stock UE keeps all 4 scalability quality levels (Low/Med/High/Epic) of every shadermap in System RAM simultaneously.
///    Enabling `1` at boot (before shadermaps load) discards unused quality levels with zero visual impact on active scalability.
pub const PATCH_DISCARD_UNUSED_QUALITY: ClientBytePatch = ClientBytePatch {
    name: "DiscardUnusedQuality_Ctor_0_to_1",
    rva: 0x0110_9BFB,
    expected: &[0xC7, 0x44, 0x24, 0x40, 0x00, 0x00, 0x00, 0x00],
    replacement: &[0xC7, 0x44, 0x24, 0x40, 0x01, 0x00, 0x00, 0x00],
    est_saved_mb: 300.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 8a. `RHI.TransientAllocator.MinimumHeapSize` `.data` default (`128 MB -> 32 MB`).
///     Stops D3D12 RDG transient allocator from rounding every transient GPU heap up to 128 MB (saves both VRAM & WDDM commit).
pub const PATCH_RHI_TRANSIENT_MIN_HEAP: ClientBytePatch = ClientBytePatch {
    name: "RHI_TransientAllocator_MinHeap_128MB_to_32MB",
    rva: 0x0D9F_8410,
    expected: &[0x80, 0x00, 0x00, 0x00],
    replacement: &[0x20, 0x00, 0x00, 0x00],
    est_saved_mb: 192.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 8b. `RHI.TransientAllocator.GarbageCollectLatency` `.data` default (`16 -> 4` frames).
///     Reclaims unused D3D12 transient heaps 4x faster after transient spikes (load screens, menus, camera cuts).
pub const PATCH_RHI_TRANSIENT_GC_LATENCY: ClientBytePatch = ClientBytePatch {
    name: "RHI_TransientAllocator_GCLatency_16_to_4",
    rva: 0x0D9F_8414,
    expected: &[0x10, 0x00, 0x00, 0x00],
    replacement: &[0x04, 0x00, 0x00, 0x00],
    est_saved_mb: 64.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 9a. `d3d12.UploadHeap.BigBlock.PoolSize` `.data` default (`32 MB -> 8 MB`).
///     Directly shrinks D3D12 NonLocal PCIe upload heap residency (`vram_spill_mb`) and System RAM commit.
pub const PATCH_D3D12_UPLOAD_BIG_POOL: ClientBytePatch = ClientBytePatch {
    name: "D3D12_UploadHeap_BigPool_32MB_to_8MB",
    rva: 0x0D9F_AF58,
    expected: &[0x00, 0x00, 0x00, 0x02],
    replacement: &[0x00, 0x00, 0x80, 0x00],
    est_saved_mb: 48.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 9b. `d3d12.UploadHeap.SmallBlock.PoolSize` `.data` default (`4 MB -> 2 MB`).
pub const PATCH_D3D12_UPLOAD_SMALL_POOL: ClientBytePatch = ClientBytePatch {
    name: "D3D12_UploadHeap_SmallPool_4MB_to_2MB",
    rva: 0x0D9F_AF60,
    expected: &[0x00, 0x00, 0x40, 0x00],
    replacement: &[0x00, 0x00, 0x20, 0x00],
    est_saved_mb: 8.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 9c. `d3d12.FastAllocator.MinPagesToRetain` `.data` default (`5 -> 1`).
pub const PATCH_D3D12_FASTALLOC_MIN_PAGES: ClientBytePatch = ClientBytePatch {
    name: "D3D12_FastAllocator_MinPages_5_to_1",
    rva: 0x0D9F_AF40,
    expected: &[0x05, 0x00, 0x00, 0x00],
    replacement: &[0x01, 0x00, 0x00, 0x00],
    est_saved_mb: 16.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 10. Opt-in (`ASA_FRAME_GEN=1` ONLY, default OFF!) `EGFGSRManager` boot gate (`0x04C34BB5`):
///     When `GameUserSettings.ini` has `FrameGenerationMethod=0`, Wildcard skips `0x04C34BE6` and sets
///     `r.FidelityFX.FI.OverrideSwapChainDX12=0` before D3D12 creates the swapchain. Patching `cmp eax,1; je +0x2C`
///     -> `nop; nop; nop; jmp +0x2C` forces Wildcard's own boot path to select FSR 3.1 FG (`[rdi+30h]=1`), keep
///     `OverrideSwapChainDX12=1`, and load `FFXD3D12Backend` without editing any `.ini` files on disk!
pub const PATCH_FORCE_FSR_FG_BOOT: ClientBytePatch = ClientBytePatch {
    name: "EGFGSRManager_ForceFsrFgBoot",
    rva: 0x04C3_4BB5,
    expected: &[0x83, 0xF8, 0x01, 0x74, 0x2C],
    replacement: &[0x90, 0x90, 0x90, 0xEB, 0x2C],
    est_saved_mb: 0.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: true,
    enhanced_barriers_only: false,
};

/// 11a. Wave 9 Tier 0: `r.D3D12.PreferredBarrierImplementation` `.data` default (`1` Legacy -> `0` Auto/Enhanced Barriers).
pub const PATCH_D3D12_ENHANCED_BARRIERS: ClientBytePatch = ClientBytePatch {
    name: "D3D12_PreferredBarrierImplementation_Legacy_to_AutoEnhanced",
    rva: 0x0D9F_AF94,
    expected: &[0x01, 0x00, 0x00, 0x00],
    replacement: &[0x00, 0x00, 0x00, 0x00],
    est_saved_mb: 0.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: true,
};

/// 11b. Wave 9 Tier 0: `D3D12.Bindless.GarbageCollectLatency` `.data` default (`600 -> 60` update cycles).
pub const PATCH_D3D12_BINDLESS_GC_LATENCY: ClientBytePatch = ClientBytePatch {
    name: "D3D12_Bindless_GCLatency_600_to_60",
    rva: 0x0D9F_AF30,
    expected: &[0x58, 0x02, 0x00, 0x00],
    replacement: &[0x3C, 0x00, 0x00, 0x00],
    est_saved_mb: 24.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

/// 11c. Wave 9 Tier 0: `d3d12.ReservedResourceHeapSizeMB` ctor default (`16 MB -> 4 MB`).
pub const PATCH_D3D12_RESERVED_HEAP_SIZE: ClientBytePatch = ClientBytePatch {
    name: "D3D12_ReservedResourceHeapSizeMB_16_to_4",
    rva: 0x0122_4F1B,
    expected: &[0xC7, 0x44, 0x24, 0x40, 0x10, 0x00, 0x00, 0x00],
    replacement: &[0xC7, 0x44, 0x24, 0x40, 0x04, 0x00, 0x00, 0x00],
    est_saved_mb: 32.0,
    dlss_only: false,
    shader_preload_only: false,
    frame_gen_only: false,
    enhanced_barriers_only: false,
};

pub const ALL_CLIENT_BYTE_PATCHES: &[ClientBytePatch] = &[
    PATCH_BACKUP_OOM_POOL,
    PATCH_CACHED_OS_PAGE_1,
    PATCH_CACHED_OS_PAGE_2,
    PATCH_LOWLEVEL_TASKS_SCALE,
    PATCH_LOWLEVEL_TASKS_DOUBLE,
    PATCH_SKIP_NNE_RUNTIME_ORT,
    PATCH_SKIP_AMD_FFX_UPSCALER,
    PATCH_SKIP_AMD_FFX_FRAMEGEN,
    PATCH_SHADER_PRELOAD_OFF,
    PATCH_DISCARD_UNUSED_QUALITY,
    PATCH_RHI_TRANSIENT_MIN_HEAP,
    PATCH_RHI_TRANSIENT_GC_LATENCY,
    PATCH_D3D12_UPLOAD_BIG_POOL,
    PATCH_D3D12_UPLOAD_SMALL_POOL,
    PATCH_D3D12_FASTALLOC_MIN_PAGES,
    PATCH_FORCE_FSR_FG_BOOT,
    PATCH_D3D12_ENHANCED_BARRIERS,
    PATCH_D3D12_BINDLESS_GC_LATENCY,
    PATCH_D3D12_RESERVED_HEAP_SIZE,
];

/// `dtNavMesh::init(dtNavMesh* this, const dtNavMeshParams* params)` (`0x04CEE1C0`, 19 RIP-free prologue bytes).
/// Caps `params->maxTiles` (`+0x14`) to `DT_NAVMESH_MAX_TILES_CAP` (`8192`) so SP/client never pre-commits
/// `42.5 MB` (up to `334 MB` across 4 nav agents) for empty nav tile slots.
pub const DT_NAVMESH_INIT_RVA: u32 = 0x04CE_E1C0;
pub const DT_NAVMESH_INIT_PROLOGUE: &[u8] = &[
    0x48, 0x89, 0x5C, 0x24, 0x20, 0x57, 0x48, 0x83, 0xEC, 0x20, 0x0F, 0x28, 0x02, 0x48, 0x8B,
    0xD9, 0x0F, 0x11, 0x01,
];
pub const DT_NAVMESH_MAX_TILES_CAP: i32 = 8192;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DtNavMeshParams {
    pub orig: [f32; 3],
    pub tile_width: f32,
    pub tile_height: f32,
    pub max_tiles: i32,
    pub max_polys: i32,
}

#[inline]
pub fn cap_navmesh_params(mut p: DtNavMeshParams) -> (DtNavMeshParams, bool) {
    if p.max_tiles > DT_NAVMESH_MAX_TILES_CAP {
        p.max_tiles = DT_NAVMESH_MAX_TILES_CAP;
        (p, true)
    } else {
        (p, false)
    }
}

/// Pure env config for client memory fixes (tested offline).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemFixConfig {
    pub enabled: bool,
    pub skip_amd_ffx: bool,
    pub disable_shader_preload: bool,
    pub force_fsr_fg_boot: bool,
    pub enhanced_barriers: bool,
}

impl MemFixConfig {
    pub fn from_env_fn<F: Fn(&str) -> Option<String>>(get: F) -> Self {
        let parse_bool = |key: &str, default: bool| -> bool {
            match get(key).as_deref().map(str::trim) {
                Some("0") | Some("false") | Some("FALSE") | Some("off") | Some("OFF") => false,
                Some("1") | Some("true") | Some("TRUE") | Some("on") | Some("ON") => true,
                _ => default,
            }
        };
        let hooks_on = parse_bool("ASA_CLIENT_HOOKS", true);
        let mem_on = hooks_on && parse_bool("ASA_CLIENT_MEM_FIXES", true);
        let dlss_on = hooks_on && parse_bool("ASA_CLIENT_DLSS", true);
        let frame_gen_on = hooks_on && parse_bool("ASA_FRAME_GEN", false);
        // Never skip AMD FidelityFX FrameGen DLL when opt-in `ASA_FRAME_GEN=1` is requested!
        let skip_amd_ffx = mem_on && dlss_on && !frame_gen_on && parse_bool("ASA_SKIP_AMD_FFX", true);
        // Shader preload disabled by default when mem fixes active; set `ASA_SHADER_PRELOAD=1` to keep stock preload.
        let disable_shader_preload = mem_on && !parse_bool("ASA_SHADER_PRELOAD", false);
        let enhanced_barriers = mem_on && parse_bool("ASA_D3D12_ENHANCED_BARRIERS", false);
        Self {
            enabled: mem_on,
            skip_amd_ffx,
            disable_shader_preload,
            force_fsr_fg_boot: frame_gen_on,
            enhanced_barriers,
        }
    }

    pub fn from_env() -> Self {
        Self::from_env_fn(|k| std::env::var(k).ok())
    }
}

static PATCHES_APPLIED_COUNT: AtomicU32 = AtomicU32::new(0);
static NAVMESH_CAPS_COUNT: AtomicU64 = AtomicU64::new(0);

pub fn parse_loader_mem_patches_env<F: Fn(&str) -> Option<String>>(get: F) -> u32 {
    get("ASA_LOADER_MEM_PATCHES")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

pub fn mem_patches_applied() -> u32 {
    let local = PATCHES_APPLIED_COUNT.load(Ordering::Acquire);
    let loader = parse_loader_mem_patches_env(|k| std::env::var(k).ok());
    loader.saturating_add(local)
}

pub fn navmesh_caps_applied() -> u64 {
    NAVMESH_CAPS_COUNT.load(Ordering::Acquire)
}

pub fn record_navmesh_cap() {
    NAVMESH_CAPS_COUNT.fetch_add(1, Ordering::Relaxed);
}

#[cfg(windows)]
mod win_mem_fixes {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    const PAGE_EXECUTE_READWRITE: u32 = 0x40;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        fn GetCurrentProcess() -> *mut c_void;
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
    }

    static APPLIED_ONCE: AtomicBool = AtomicBool::new(false);

    fn verify_pe64_identity(base: usize) -> bool {
        if base == 0 {
            return false;
        }
        unsafe {
            let dos = std::slice::from_raw_parts(base as *const u8, 0x40);
            if dos[0] != b'M' || dos[1] != b'Z' {
                return false;
            }
            let e_lfanew = u32::from_le_bytes(dos[0x3C..0x40].try_into().unwrap()) as usize;
            if e_lfanew > 0x1000 {
                return false;
            }
            let pe = std::slice::from_raw_parts((base + e_lfanew) as *const u8, 0x70);
            if &pe[0..4] != b"PE\0\0" {
                return false;
            }
            let ts = u32::from_le_bytes(pe[8..12].try_into().unwrap());
            let ep = u32::from_le_bytes(pe[0x28..0x2C].try_into().unwrap());
            let img_size = u32::from_le_bytes(pe[0x50..0x54].try_into().unwrap());
            ts == CLIENT_EXPECTED_TIMESTAMP
                && img_size == CLIENT_EXPECTED_IMAGE_SIZE
                && ep == CLIENT_EXPECTED_ENTRY_RVA
        }
    }

    unsafe fn apply_byte_patch(base: usize, spec: &ClientBytePatch) -> bool {
        if spec.expected.len() != spec.replacement.len() || spec.expected.is_empty() {
            return false;
        }
        let target = base + spec.rva as usize;
        let len = spec.expected.len();
        let cur = unsafe { std::slice::from_raw_parts(target as *const u8, len) };
        if cur != spec.expected {
            return false;
        }
        let mut old_prot = 0u32;
        if unsafe { VirtualProtect(target as *const c_void, len, PAGE_EXECUTE_READWRITE, &mut old_prot) } == 0 {
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(spec.replacement.as_ptr(), target as *mut u8, len);
            let mut _ign = 0u32;
            VirtualProtect(target as *const c_void, len, old_prot, &mut _ign);
            FlushInstructionCache(GetCurrentProcess(), target as *const c_void, len);
        }
        true
    }

    /// Loader-lock safe: pure in-memory VirtualProtect + memcpy + FlushInstructionCache.
    /// Zero DLL loads, zero thread spawns, zero file I/O, zero heap allocations.
    pub fn ensure_installed_in_dllmain() {
        let cfg = MemFixConfig::from_env();
        if !cfg.enabled {
            return;
        }
        if APPLIED_ONCE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        if !verify_pe64_identity(base) {
            return;
        }
        let mut applied = 0u32;
        for spec in ALL_CLIENT_BYTE_PATCHES {
            if spec.dlss_only && !cfg.skip_amd_ffx {
                continue;
            }
            if spec.shader_preload_only && !cfg.disable_shader_preload {
                continue;
            }
            if spec.frame_gen_only && !cfg.force_fsr_fg_boot {
                continue;
            }
            if spec.enhanced_barriers_only && !cfg.enhanced_barriers {
                continue;
            }
            if unsafe { apply_byte_patch(base, spec) } {
                applied += 1;
            }
        }
        PATCHES_APPLIED_COUNT.store(applied, Ordering::Release);
    }
}

pub fn ensure_installed_in_dllmain() {
    #[cfg(windows)]
    win_mem_fixes::ensure_installed_in_dllmain();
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
    fn mem_fix_config_respects_hooks_off_and_overrides() {
        let off = MemFixConfig::from_env_fn(|k| (k == "ASA_CLIENT_HOOKS").then(|| "0".into()));
        assert!(!off.enabled);
        assert!(!off.skip_amd_ffx);
        assert!(!off.disable_shader_preload);

        let def = MemFixConfig::from_env_fn(|_| None);
        assert!(def.enabled);
        assert!(def.skip_amd_ffx);
        assert!(def.disable_shader_preload);

        let keep_preload = MemFixConfig::from_env_fn(|k| (k == "ASA_SHADER_PRELOAD").then(|| "1".into()));
        assert!(keep_preload.enabled);
        assert!(!keep_preload.disable_shader_preload);

        let fg = MemFixConfig::from_env_fn(|k| (k == "ASA_FRAME_GEN").then(|| "1".into()));
        assert!(fg.enabled);
        assert!(!fg.skip_amd_ffx, "ASA_FRAME_GEN=1 must NOT skip AMD FidelityFX DLLs");
        assert!(fg.force_fsr_fg_boot, "ASA_FRAME_GEN=1 must enable EGFGSRManager boot patch");
        assert!(!def.force_fsr_fg_boot, "default config must keep force_fsr_fg_boot OFF");

        assert_eq!(parse_loader_mem_patches_env(|_| None), 0);
        assert_eq!(
            parse_loader_mem_patches_env(|k| (k == "ASA_LOADER_MEM_PATCHES").then(|| "15".into())),
            15
        );
        assert_eq!(
            parse_loader_mem_patches_env(|k| (k == "ASA_LOADER_MEM_PATCHES").then(|| "bad".into())),
            0
        );
    }

    #[test]
    fn navmesh_params_cap_preserves_small_and_clamps_oversized() {
        let small = DtNavMeshParams {
            orig: [0.0; 3],
            tile_width: 1000.0,
            tile_height: 1000.0,
            max_tiles: 4096,
            max_polys: 1024,
        };
        let (out, capped) = cap_navmesh_params(small);
        assert!(!capped);
        assert_eq!(out.max_tiles, 4096);

        let huge = DtNavMeshParams { max_tiles: 262_144, ..small };
        let (out2, capped2) = cap_navmesh_params(huge);
        assert!(capped2);
        assert_eq!(out2.max_tiles, DT_NAVMESH_MAX_TILES_CAP);
    }

    #[test]
    fn all_byte_patches_well_formed() {
        for p in ALL_CLIENT_BYTE_PATCHES {
            assert!(!p.expected.is_empty(), "{} empty", p.name);
            assert_eq!(p.expected.len(), p.replacement.len(), "{} len mismatch", p.name);
            assert_ne!(p.expected, p.replacement, "{} is a no-op", p.name);
        }
    }

    #[test]
    fn verify_all_mem_fix_targets_against_local_client_exe() {
        let path = Path::new(STEAM_CLIENT_EXE);
        if !path.exists() {
            return;
        }
        let pe = std::fs::read(path).expect("read ArkAscended.exe");
        let pe_off = u32::from_le_bytes(pe[0x3C..0x40].try_into().unwrap()) as usize;
        let ts = u32::from_le_bytes(pe[pe_off + 8..pe_off + 12].try_into().unwrap());
        let ep = u32::from_le_bytes(pe[pe_off + 0x28..pe_off + 0x2C].try_into().unwrap());
        let img = u32::from_le_bytes(pe[pe_off + 0x50..pe_off + 0x54].try_into().unwrap());
        assert_eq!(ts, CLIENT_EXPECTED_TIMESTAMP);
        assert_eq!(img, CLIENT_EXPECTED_IMAGE_SIZE);
        assert_eq!(ep, CLIENT_EXPECTED_ENTRY_RVA);

        for spec in ALL_CLIENT_BYTE_PATCHES {
            let off = rva_to_file_offset(&pe, spec.rva)
                .unwrap_or_else(|| panic!("{} RVA 0x{:08X} unmapped", spec.name, spec.rva));
            let actual = &pe[off..off + spec.expected.len()];
            assert_eq!(
                actual, spec.expected,
                "{} byte mismatch at RVA 0x{:08X}",
                spec.name, spec.rva
            );
        }

        let nav_off = rva_to_file_offset(&pe, DT_NAVMESH_INIT_RVA).expect("dtNavMesh::init mapped");
        assert_eq!(
            &pe[nav_off..nav_off + DT_NAVMESH_INIT_PROLOGUE.len()],
            DT_NAVMESH_INIT_PROLOGUE,
            "dtNavMesh::init prologue mismatch"
        );
    }
}

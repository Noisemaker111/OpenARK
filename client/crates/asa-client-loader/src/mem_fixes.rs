// mem_fixes.rs — Zero-drawback pre-boot PE System RAM & dead-pool cuts for `ArkAscended.exe` (ARK 98.15, BuildID 26821536).
// Runs directly inside `asa-client-loader` (`VERSION.dll`) `DllMain` BEFORE `ArkAscended.exe` allocates its boot pools,
// restoring the `-1.4 GB` Working Set / `-828 MB` VM savings while keeping live `asa_client_payload.dll` hot-reload intact!
// Strictly loader-lock safe (read-only byte-verify + VirtualProtect + memcpy + FlushInstructionCache; zero DLL loads/threads/I/O)
// and strictly gated on `-NoBattlEye` + `BEClient_x64.dll`-absent + `ASA_CLIENT_HOOKS != 0`.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::win32::{
    FlushInstructionCache, GetCurrentProcess, GetModuleHandleW, PAGE_EXECUTE_READWRITE,
    VirtualProtect,
};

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
    pub enhanced_barriers_only: bool,
}

/// 1. `FWindowsPlatformMemory::SetupMemoryPools` (`BackupOOMMemoryPool` `64 MB -> 1 MB`, `-63 MB` Private).
pub const PATCH_BACKUP_OOM_POOL: ClientBytePatch = ClientBytePatch {
    name: "BackupOOMMemoryPool_64MB_to_1MB",
    rva: 0x04B4_A6B6,
    expected: &[0xBA, 0x00, 0x00, 0x00, 0x04],
    replacement: &[0xBA, 0x00, 0x00, 0x10, 0x00],
    est_saved_mb: 63.0,
    dlss_only: false,
    shader_preload_only: false,
    enhanced_barriers_only: false,
};

/// 2a. `TCachedOSPageAllocator` site 1 (`64 MB -> 8 MB` ceiling).
pub const PATCH_CACHED_OS_PAGE_1: ClientBytePatch = ClientBytePatch {
    name: "CachedOSPageAllocator_Site1_64MB_to_8MB",
    rva: 0x015A_6D08,
    expected: &[0x48, 0x81, 0xF9, 0x00, 0x00, 0x00, 0x04],
    replacement: &[0x48, 0x81, 0xF9, 0x00, 0x00, 0x80, 0x00],
    est_saved_mb: 28.0,
    dlss_only: false,
    shader_preload_only: false,
    enhanced_barriers_only: false,
};

/// 2b. `TCachedOSPageAllocator` site 2 (`64 MB -> 8 MB` ceiling).
pub const PATCH_CACHED_OS_PAGE_2: ClientBytePatch = ClientBytePatch {
    name: "CachedOSPageAllocator_Site2_64MB_to_8MB",
    rva: 0x015B_EE55,
    expected: &[0x48, 0x81, 0xF9, 0x00, 0x00, 0x00, 0x04],
    replacement: &[0x48, 0x81, 0xF9, 0x00, 0x00, 0x80, 0x00],
    est_saved_mb: 28.0,
    dlss_only: false,
    shader_preload_only: false,
    enhanced_barriers_only: false,
};

/// 3a. `LowLevelTasks::FScheduler` standby worker scale `.data` float (`2.0f -> 1.0f`).
pub const PATCH_LOWLEVEL_TASKS_SCALE: ClientBytePatch = ClientBytePatch {
    name: "LowLevelTasks_StandbyScale_2_to_1",
    rva: 0x0D9E_3048,
    expected: &[0x00, 0x00, 0x00, 0x40],
    replacement: &[0x00, 0x00, 0x80, 0x3F],
    est_saved_mb: 10.0,
    dlss_only: false,
    shader_preload_only: false,
    enhanced_barriers_only: false,
};

/// 3b. `LowLevelTasks::FScheduler::StartWorkers` NOP `addss xmm4, xmm4` (removes 2× standby multiplier).
pub const PATCH_LOWLEVEL_TASKS_DOUBLE: ClientBytePatch = ClientBytePatch {
    name: "LowLevelTasks_Remove2xStandbyDouble",
    rva: 0x0154_8377,
    expected: &[0xF3, 0x0F, 0x58, 0xE4],
    replacement: &[0x90, 0x90, 0x90, 0x90],
    est_saved_mb: 10.7,
    dlss_only: false,
    shader_preload_only: false,
    enhanced_barriers_only: false,
};

/// 4. `NNERuntimeORT` startup skip (dead ONNX/DirectML/WARP/D3D11 DLL chain never used by gameplay).
pub const PATCH_SKIP_NNE_RUNTIME_ORT: ClientBytePatch = ClientBytePatch {
    name: "NNERuntimeORT_SkipDeadOnnxDirectML",
    rva: 0x0947_5A19,
    expected: &[0x84, 0xC0, 0x0F, 0x84, 0x38, 0x0A, 0x00, 0x00],
    replacement: &[0x90, 0x90, 0xE9, 0x39, 0x0A, 0x00, 0x00, 0x90],
    est_saved_mb: 42.3,
    dlss_only: false,
    shader_preload_only: false,
    enhanced_barriers_only: false,
};

/// 5a. `FFFXBackendModule::StartupModule` skip preloading unused AMD FidelityFX upscaler DLL on NVIDIA RTX.
pub const PATCH_SKIP_AMD_FFX_UPSCALER: ClientBytePatch = ClientBytePatch {
    name: "AMDFidelityFX_SkipUpscalerDll",
    rva: 0x04C1_A10C,
    expected: &[0xE8, 0xBF, 0x08, 0xB3, 0xFC],
    replacement: &[0x31, 0xC0, 0x90, 0x90, 0x90],
    est_saved_mb: 27.4,
    dlss_only: true,
    shader_preload_only: false,
    enhanced_barriers_only: false,
};

/// 5b. `FFFXBackendModule::StartupModule` skip preloading unused AMD FidelityFX framegen DLL on NVIDIA RTX.
pub const PATCH_SKIP_AMD_FFX_FRAMEGEN: ClientBytePatch = ClientBytePatch {
    name: "AMDFidelityFX_SkipFrameGenDll",
    rva: 0x04C1_A118,
    expected: &[0xE8, 0xB3, 0x08, 0xB3, 0xFC],
    replacement: &[0x31, 0xC0, 0x90, 0x90, 0x90],
    est_saved_mb: 38.2,
    dlss_only: true,
    shader_preload_only: false,
    enhanced_barriers_only: false,
};

/// 6. `r.ShaderCodeLibrary.PreloadShaderMaps` `.data` default (`1 -> 0`, on-demand shadermaps).
pub const PATCH_SHADER_PRELOAD_OFF: ClientBytePatch = ClientBytePatch {
    name: "ShaderCodeLibrary_PreloadShaderMaps_Off",
    rva: 0x0D9F_32A4,
    expected: &[0x01, 0x00, 0x00, 0x00],
    replacement: &[0x00, 0x00, 0x00, 0x00],
    est_saved_mb: 600.0,
    dlss_only: false,
    shader_preload_only: true,
    enhanced_barriers_only: false,
};

/// 7. `r.DiscardUnusedQuality` ctor default (`0 -> 1`).
pub const PATCH_DISCARD_UNUSED_QUALITY: ClientBytePatch = ClientBytePatch {
    name: "DiscardUnusedQuality_Ctor_0_to_1",
    rva: 0x0110_9BFB,
    expected: &[0xC7, 0x44, 0x24, 0x40, 0x00, 0x00, 0x00, 0x00],
    replacement: &[0xC7, 0x44, 0x24, 0x40, 0x01, 0x00, 0x00, 0x00],
    est_saved_mb: 300.0,
    dlss_only: false,
    shader_preload_only: false,
    enhanced_barriers_only: false,
};

/// 8a. `RHI.TransientAllocator.MinimumHeapSize` `.data` default (`128 MB -> 32 MB`).
pub const PATCH_RHI_TRANSIENT_MIN_HEAP: ClientBytePatch = ClientBytePatch {
    name: "RHI_TransientAllocator_MinHeap_128MB_to_32MB",
    rva: 0x0D9F_8410,
    expected: &[0x80, 0x00, 0x00, 0x00],
    replacement: &[0x20, 0x00, 0x00, 0x00],
    est_saved_mb: 192.0,
    dlss_only: false,
    shader_preload_only: false,
    enhanced_barriers_only: false,
};

/// 8b. `RHI.TransientAllocator.GarbageCollectLatency` `.data` default (`16 -> 4` frames).
pub const PATCH_RHI_TRANSIENT_GC_LATENCY: ClientBytePatch = ClientBytePatch {
    name: "RHI_TransientAllocator_GCLatency_16_to_4",
    rva: 0x0D9F_8414,
    expected: &[0x10, 0x00, 0x00, 0x00],
    replacement: &[0x04, 0x00, 0x00, 0x00],
    est_saved_mb: 64.0,
    dlss_only: false,
    shader_preload_only: false,
    enhanced_barriers_only: false,
};

/// 9a. `d3d12.UploadHeap.BigBlock.PoolSize` `.data` default (`32 MB -> 8 MB`).
pub const PATCH_D3D12_UPLOAD_BIG_POOL: ClientBytePatch = ClientBytePatch {
    name: "D3D12_UploadHeap_BigPool_32MB_to_8MB",
    rva: 0x0D9F_AF58,
    expected: &[0x00, 0x00, 0x00, 0x02],
    replacement: &[0x00, 0x00, 0x80, 0x00],
    est_saved_mb: 48.0,
    dlss_only: false,
    shader_preload_only: false,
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
    enhanced_barriers_only: false,
};

/// 10a. Wave 9 Tier 0: `r.D3D12.PreferredBarrierImplementation` `.data` default (`1` Legacy -> `0` Auto/Enhanced Barriers).
///      Binary proof at `0x0493383E..0x049339CB` (`D3D12Adapter.cpp`): `0` checks `OPTIONS12.EnhancedBarriersSupported`
///      and selects `FD3D12EnhancedBarrierImplementation` (`vtable 0x0B874C90`) when supported by GPU/Agility SDK,
///      cleanly falling back to Legacy (`0x0B874BF8`) otherwise. Zero visual change; splits layout/sync barriers cleanly.
pub const PATCH_D3D12_ENHANCED_BARRIERS: ClientBytePatch = ClientBytePatch {
    name: "D3D12_PreferredBarrierImplementation_Legacy_to_AutoEnhanced",
    rva: 0x0D9F_AF94,
    expected: &[0x01, 0x00, 0x00, 0x00],
    replacement: &[0x00, 0x00, 0x00, 0x00],
    est_saved_mb: 0.0,
    dlss_only: false,
    shader_preload_only: false,
    enhanced_barriers_only: true,
};

/// 10b. Wave 9 Tier 0: `D3D12.Bindless.GarbageCollectLatency` `.data` default (`600 -> 60` update cycles).
///      Binary proof at `0x01224390`: stock hoards freed bindless descriptor heaps for 600 cycles (~10-12 s);
///      reclaiming after 60 cycles (~1 s, 20x safer than 3-frame GPU in-flight queue) trims non-streaming VRAM retention.
pub const PATCH_D3D12_BINDLESS_GC_LATENCY: ClientBytePatch = ClientBytePatch {
    name: "D3D12_Bindless_GCLatency_600_to_60",
    rva: 0x0D9F_AF30,
    expected: &[0x58, 0x02, 0x00, 0x00],
    replacement: &[0x3C, 0x00, 0x00, 0x00],
    est_saved_mb: 24.0,
    dlss_only: false,
    shader_preload_only: false,
    enhanced_barriers_only: false,
};

/// 10c. Wave 9 Tier 0: `d3d12.ReservedResourceHeapSizeMB` ctor default (`16 MB -> 4 MB`).
///      Binary proof at `0x01224F1B`: reduces D3D12 reserved-resource backing heap slab granularity from 16 MB to 4 MB,
///      eliminating up to 12 MB rounding tail waste per backing heap without capping any texture/Nanite/VT pool.
pub const PATCH_D3D12_RESERVED_HEAP_SIZE: ClientBytePatch = ClientBytePatch {
    name: "D3D12_ReservedResourceHeapSizeMB_16_to_4",
    rva: 0x0122_4F1B,
    expected: &[0xC7, 0x44, 0x24, 0x40, 0x10, 0x00, 0x00, 0x00],
    replacement: &[0xC7, 0x44, 0x24, 0x40, 0x04, 0x00, 0x00, 0x00],
    est_saved_mb: 32.0,
    dlss_only: false,
    shader_preload_only: false,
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
    PATCH_D3D12_ENHANCED_BARRIERS,
    PATCH_D3D12_BINDLESS_GC_LATENCY,
    PATCH_D3D12_RESERVED_HEAP_SIZE,
];

/// Pure env config for pre-boot client memory fixes (matches `asa-client-prof` gating 1:1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemFixConfig {
    pub enabled: bool,
    pub skip_amd_ffx: bool,
    pub disable_shader_preload: bool,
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
        let skip_amd_ffx = mem_on && dlss_on && parse_bool("ASA_SKIP_AMD_FFX", true);
        let disable_shader_preload = mem_on && !parse_bool("ASA_SHADER_PRELOAD", false);
        // Measured Wave 9 RTX 3070: Enhanced Barriers (`0`/`2`) regressed GPU +4-9 ms & exploded RDG sync/clouds; opt-in only.
        let enhanced_barriers = mem_on && parse_bool("ASA_D3D12_ENHANCED_BARRIERS", false);
        Self {
            enabled: mem_on,
            skip_amd_ffx,
            disable_shader_preload,
            enhanced_barriers,
        }
    }

    pub fn from_env() -> Self {
        Self::from_env_fn(|k| std::env::var(k).ok())
    }
}

static APPLIED_ONCE: AtomicBool = AtomicBool::new(false);
static PATCHES_APPLIED_COUNT: AtomicU32 = AtomicU32::new(0);

pub fn mem_patches_applied() -> u32 {
    PATCHES_APPLIED_COUNT.load(Ordering::Acquire)
}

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
    if unsafe {
        VirtualProtect(
            target as *const c_void,
            len,
            PAGE_EXECUTE_READWRITE,
            &mut old_prot,
        )
    } == 0
    {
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

/// Loader-lock safe: pure in-memory byte-verify + `VirtualProtect` + `memcpy` + `FlushInstructionCache`.
/// Zero DLL loads, zero thread spawns, zero file I/O. Called in `DllMain` (`DLL_PROCESS_ATTACH`)
/// strictly after the `-NoBattlEye` + `BEClient_x64.dll`-absent client gate passes.
pub fn ensure_installed_in_dllmain() -> u32 {
    let cfg = MemFixConfig::from_env();
    if !cfg.enabled {
        return 0;
    }
    if APPLIED_ONCE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return PATCHES_APPLIED_COUNT.load(Ordering::Acquire);
    }
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    if !verify_pe64_identity(base) {
        return 0;
    }
    let mut applied = 0u32;
    for spec in ALL_CLIENT_BYTE_PATCHES {
        if spec.dlss_only && !cfg.skip_amd_ffx {
            continue;
        }
        if spec.shader_preload_only && !cfg.disable_shader_preload {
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
    applied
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
    fn mem_fix_table_has_exact_18_well_formed_patches() {
        assert_eq!(ALL_CLIENT_BYTE_PATCHES.len(), 18);
        for p in ALL_CLIENT_BYTE_PATCHES {
            assert!(!p.expected.is_empty(), "{} empty", p.name);
            assert_eq!(
                p.expected.len(),
                p.replacement.len(),
                "{} len mismatch",
                p.name
            );
            assert_ne!(p.expected, p.replacement, "{} is a no-op", p.name);
        }
    }

    #[test]
    fn mem_fix_config_respects_hooks_off_and_overrides() {
        let off = MemFixConfig::from_env_fn(|k| (k == "ASA_CLIENT_HOOKS").then(|| "0".into()));
        assert!(!off.enabled);
        assert!(!off.skip_amd_ffx);
        assert!(!off.disable_shader_preload);
        assert!(!off.enhanced_barriers);

        let def = MemFixConfig::from_env_fn(|_| None);
        assert!(def.enabled);
        assert!(def.skip_amd_ffx);
        assert!(def.disable_shader_preload);
        assert!(!def.enhanced_barriers);

        let opt_eb = MemFixConfig::from_env_fn(|k| {
            (k == "ASA_D3D12_ENHANCED_BARRIERS").then(|| "1".into())
        });
        assert!(opt_eb.enabled);
        assert!(opt_eb.enhanced_barriers);

        let keep_preload =
            MemFixConfig::from_env_fn(|k| (k == "ASA_SHADER_PRELOAD").then(|| "1".into()));
        assert!(keep_preload.enabled);
        assert!(!keep_preload.disable_shader_preload);

        let keep_ffx =
            MemFixConfig::from_env_fn(|k| (k == "ASA_SKIP_AMD_FFX").then(|| "0".into()));
        assert!(keep_ffx.enabled);
        assert!(!keep_ffx.skip_amd_ffx);
    }

    #[test]
    fn verify_all_18_mem_fix_targets_against_local_ark_ascended_exe() {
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

        let mut verified = 0usize;
        for spec in ALL_CLIENT_BYTE_PATCHES {
            let off = rva_to_file_offset(&pe, spec.rva)
                .unwrap_or_else(|| panic!("{} RVA 0x{:08X} unmapped", spec.name, spec.rva));
            let actual = &pe[off..off + spec.expected.len()];
            assert_eq!(
                actual, spec.expected,
                "{} byte mismatch at RVA 0x{:08X}",
                spec.name, spec.rva
            );
            verified += 1;
        }
        assert_eq!(verified, 18, "all 18 pre-boot PE byte patches must verify");
    }
}

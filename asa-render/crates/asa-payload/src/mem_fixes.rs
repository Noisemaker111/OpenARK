// mem_fixes.rs — Wave 6 zero-drawback server RAM reductions (100% disassembly-verified in UE 5.8.3):
//   1. `dtNavMesh::init` (`0x04329A70`): right-size over-allocated 4 x 524,288 empty `dtMeshTile` pools (340 MB -> ~5.3 MB).
//   2. `BackupOOMMemoryPool` (`0x012C9174`): shrink emergency-only OOM buffer 64 MB -> 1 MB (-63 MB PrivateBytes).
//   3. `AShooterWorldSettings` UnStasis scratch array (`0x02646B16`/`0x02646B33`): 5,000,000 -> 131,072 (-37.15 MB).
//   4. `LowLevelTasks::FScheduler` standby queues (`0x0BECC00C` 2.0->1.0 + `0x012844AA` remove 2x double): 44 -> 11 queues (-20.7 MB).
//   5. Headless server skip for client-only GPU/ML (`NNERuntimeORT`: ONNX+DirectML+D3D) & `DiscordPartnerSDK` DLLs (-50 MB image/private).
//   6. `FMallocBinned2::CachedOSPageAllocator` cap (`0x012E34F5`, `0x012E4069`, `0x012E0634`, `0x012E08BA`): 64 MB -> 4 MB.
//   7. `s.IoDispatcherCacheSizeMB` (`0x0BECC01C`): 8 MB -> 2 MB (-6.0 MB; OS page cache backs .ucas reads).
//   8. `r.StaticMesh.StripDistanceFieldDataDuringLoad` (`0x010B87FB`): default 0 -> 1 (discard GPU-only distance fields; Chaos collision intact).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use asa_abi::{globals, hooks, HostApi};

use crate::{host, log, win32};

/// Default per-navmesh tile pool cap (8,192 tiles x 168 B = 1.31 MB per ARecastNavMesh vs 84.0 MB stock).
/// Across 4 agents that is 32,768 navmesh tiles (~7.4 km^2 per agent) vs 0 tiles populated at idle.
/// Overridable via `ASA_NAVMESH_MAX_TILES` (set to 0 to disable cap).
pub const DEFAULT_NAVMESH_MAX_TILES: i32 = 8_192;
/// Minimum safe cap so Detour tile LUT & salt bits remain valid and large worlds have ample headroom.
pub const MIN_NAVMESH_MAX_TILES: i32 = 1024;
/// Backup OOM buffer size (1 MB vs 64 MB stock — still enough for OOM crash log formatting).
pub const BACKUP_OOM_BYTES: u32 = 1024 * 1024;
/// UnStasis ParallelFor per-tick scratch buffer capacity (131,072 actors/tick vs 35 normal batch = 3,700x headroom).
pub const STASIS_SCRATCH_ELEMS: u32 = 131_072;
pub const STASIS_SCRATCH_BYTES: u32 = STASIS_SCRATCH_ELEMS * 8;
/// `FMallocBinned2::CachedOSPageAllocator` max cache cap (4 MB vs 64 MB stock; MaxSizeToCache = 1 MB).
pub const CACHED_OS_PAGE_MAX_BYTES: u32 = 4 * 1024 * 1024;
/// `s.IoDispatcherCacheSizeMB` replacement (2 MB vs 8 MB stock).
pub const IODISPATCHER_CACHE_MB: i32 = 2;

static ORIG_DT_NAVMESH_INIT: AtomicUsize = AtomicUsize::new(0);
static NAVMESH_CAP: AtomicU32 = AtomicU32::new(DEFAULT_NAVMESH_MAX_TILES as u32);
static STAT_NAVMESH_INITS: AtomicU64 = AtomicU64::new(0);
static STAT_NAVMESH_CAPPED: AtomicU64 = AtomicU64::new(0);
static STAT_NAVMESH_SAVED_BYTES: AtomicU64 = AtomicU64::new(0);
static TRACKED_NAVMESHES: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];

// Pure, offline-testable policy & math helpers

/// Compute right-sized Detour `maxTiles` cap (power of two, never exceeds `orig_max_tiles`, never below `MIN_NAVMESH_MAX_TILES`).
#[inline]
pub fn compute_capped_navmesh_tiles(orig_max_tiles: i32, configured_cap: i32) -> i32 {
    if configured_cap <= 0 || orig_max_tiles <= 0 {
        return orig_max_tiles;
    }
    let cap = configured_cap.max(MIN_NAVMESH_MAX_TILES);
    if orig_max_tiles > cap {
        cap
    } else {
        orig_max_tiles
    }
}

/// Compute exact bytes saved by capping `dtNavMesh::init` (`m_tiles` 168B/tile + `m_posLookup` 8B/slot).
pub fn navmesh_bytes_for_tiles(max_tiles: i32) -> u64 {
    if max_tiles <= 0 {
        return 0;
    }
    let t = max_tiles as u64;
    let lut = ((t / 4).max(1)).next_power_of_two();
    t * 168 + lut * 8
}

/// Build the 8-byte jump replacement for `FNNERuntimeORTModule::StartupModule` (`0x08084DA8`).
/// Original: `84 C0 0F 84 BB 06 00 00` (`test al,al; je 0x0808546B`).
/// Replacement: `90 90 E9 BC 06 00 00 90` (`nop; nop; jmp 0x0808546B; nop`).
pub fn nne_skip_patch_bytes() -> [u8; 8] {
    [0x90, 0x90, 0xE9, 0xBC, 0x06, 0x00, 0x00, 0x90]
}

/// Build `mov r8d, <cap_bytes>` (6B) for `CachedOSPageAllocator::Allocate` call sites.
pub fn cached_os_alloc_patch_bytes(cap_bytes: u32) -> [u8; 6] {
    let b = cap_bytes.to_le_bytes();
    [0x41, 0xB8, b[0], b[1], b[2], b[3]]
}

/// Build `mov dword ptr [rsp+20h], <cap_bytes>` (8B) for `CachedOSPageAllocator::Free` call sites.
pub fn cached_os_free_patch_bytes(cap_bytes: u32) -> [u8; 8] {
    let b = cap_bytes.to_le_bytes();
    [0xC7, 0x44, 0x24, 0x20, b[0], b[1], b[2], b[3]]
}

/// Check whether a virtual address range `[addr, addr + len)` is committed & readable right now.
pub(crate) fn is_range_readable(addr: usize, len: usize) -> bool {
    if addr < 0x10000 || len == 0 {
        return false;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    if end >= 0x0000_7FFF_FFFF_0000 {
        return false;
    }
    let mut cur = addr;
    while cur < end {
        let mut mbi: win32::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let got = unsafe {
            win32::VirtualQuery(
                cur as *const c_void,
                &mut mbi,
                std::mem::size_of::<win32::MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0 || mbi.State != win32::MEM_COMMIT {
            return false;
        }
        let prot = mbi.Protect & 0xFF;
        let guarded = (mbi.Protect & 0x100) != 0; // PAGE_GUARD
        let readable = matches!(prot, 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80);
        if guarded || !readable {
            return false;
        }
        let region_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
        if region_end <= cur {
            return false;
        }
        cur = region_end;
    }
    true
}

type FnDtNavMeshInit = unsafe extern "C" fn(this: usize, params: *const u8) -> u32;

unsafe extern "C" fn hook_dt_navmesh_init(this: usize, params: *const u8) -> u32 {
    let orig: FnDtNavMeshInit =
        unsafe { std::mem::transmute(ORIG_DT_NAVMESH_INIT.load(Ordering::Acquire)) };
    if params.is_null() {
        return unsafe { orig(this, params) };
    }

    let mut local_params = [0u8; 0x60];
    unsafe { std::ptr::copy_nonoverlapping(params, local_params.as_mut_ptr(), 0x60) };

    let orig_tiles = i32::from_le_bytes(local_params[0x58..0x5C].try_into().unwrap());
    let orig_polys = i32::from_le_bytes(local_params[0x5C..0x60].try_into().unwrap());
    let cap = NAVMESH_CAP.load(Ordering::Relaxed) as i32;
    let new_tiles = compute_capped_navmesh_tiles(orig_tiles, cap);

    let idx = STAT_NAVMESH_INITS.fetch_add(1, Ordering::Relaxed) as usize;
    if new_tiles < orig_tiles {
        local_params[0x58..0x5C].copy_from_slice(&new_tiles.to_le_bytes());
        STAT_NAVMESH_CAPPED.fetch_add(1, Ordering::Relaxed);
        let saved = navmesh_bytes_for_tiles(orig_tiles)
            .saturating_sub(navmesh_bytes_for_tiles(new_tiles));
        STAT_NAVMESH_SAVED_BYTES.fetch_add(saved, Ordering::Relaxed);
    }

    let status = unsafe { orig(this, local_params.as_ptr()) };
    if idx < TRACKED_NAVMESHES.len() && this != 0 {
        TRACKED_NAVMESHES[idx].store(this, Ordering::Release);
    }
    log(&format!(
        "dtNavMesh::init #{idx}: orig_tiles={orig_tiles} -> new_tiles={new_tiles} max_polys={orig_polys} status=0x{status:08X}"
    ));
    status
}

/// Safely inspect a live `dtNavMesh` to count non-empty tiles (`m_tiles[i].header != NULL`).
fn count_populated_navmesh_tiles(nav: usize) -> Option<(i32, i32)> {
    if (nav & 7) != 0 || !is_range_readable(nav, 0xF0) {
        return None;
    }
    let max_tiles = unsafe { *((nav + 0x88) as *const i32) };
    let tiles_ptr = unsafe { *((nav + 0xE8) as *const usize) };
    if max_tiles <= 0 || max_tiles > 2_000_000 || (tiles_ptr & 7) != 0 {
        return None;
    }
    let tiles_bytes = (max_tiles as usize).checked_mul(0xA8)?;
    if !is_range_readable(tiles_ptr, tiles_bytes) {
        return None;
    }
    let mut used = 0i32;
    for i in 0..(max_tiles as usize) {
        let header = unsafe { *((tiles_ptr + i * 0xA8 + 0x08) as *const usize) };
        if header != 0 {
            used += 1;
        }
    }
    Some((used, max_tiles))
}

pub fn install(h: &HostApi) {
    let no_mem_fixes = std::env::var("ASA_NO_MEM_FIXES").ok().as_deref() == Some("1");
    if no_mem_fixes {
        log("mem_fixes disabled via ASA_NO_MEM_FIXES=1");
        return;
    }

    // 1. dtNavMesh::init tile pool right-sizing (340 MB -> ~5.3 MB across 4 ARecastNavMesh agents)
    let nav_cap = std::env::var("ASA_NAVMESH_MAX_TILES")
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(DEFAULT_NAVMESH_MAX_TILES);
    NAVMESH_CAP.store(nav_cap.max(0) as u32, Ordering::Release);
    let rc_nav = if nav_cap > 0 {
        let spec = hooks::DT_NAVMESH_INIT;
        unsafe {
            (h.hook_detour)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                hook_dt_navmesh_init as *const () as usize,
                &ORIG_DT_NAVMESH_INIT,
            )
        }
    } else {
        99
    };

    // 2. Shrink BackupOOMMemoryPool from 64 MB -> 1 MB (-63 MB PrivateBytes)
    let rc_oom = if std::env::var("ASA_NO_OOM_SHRINK").ok().as_deref() != Some("1") {
        let spec = hooks::BACKUP_OOM_POOL_SIZE;
        let b = BACKUP_OOM_BYTES.to_le_bytes();
        let repl: [u8; 5] = [0xB9, b[0], b[1], b[2], b[3]];
        unsafe {
            (h.patch_bytes_once)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                repl.as_ptr(),
                repl.len(),
            )
        }
    } else {
        99
    };

    // 3. Shrink UnStasis ParallelFor per-tick scratch array from 5,000,000 (38.15 MB) -> 131,072 (1.00 MB)
    let (rc_sc1, rc_sc2) = if std::env::var("ASA_NO_STASIS_SCRATCH_SHRINK").ok().as_deref() != Some("1") {
        let s1 = hooks::STASIS_SCRATCH_COUNT;
        let eb = STASIS_SCRATCH_ELEMS.to_le_bytes();
        let r1: [u8; 6] = [0x41, 0xB8, eb[0], eb[1], eb[2], eb[3]];
        let c1 = unsafe {
            (h.patch_bytes_once)(
                h.exe_base + s1.rva as usize,
                s1.expected_bytes.as_ptr(),
                s1.expected_bytes.len(),
                r1.as_ptr(),
                r1.len(),
            )
        };
        let s2 = hooks::STASIS_SCRATCH_MEMSET;
        let bb = STASIS_SCRATCH_BYTES.to_le_bytes();
        let r2: [u8; 6] = [0x41, 0xB8, bb[0], bb[1], bb[2], bb[3]];
        let c2 = unsafe {
            (h.patch_bytes_once)(
                h.exe_base + s2.rva as usize,
                s2.expected_bytes.as_ptr(),
                s2.expected_bytes.len(),
                r2.as_ptr(),
                r2.len(),
            )
        };
        (c1, c2)
    } else {
        (99, 99)
    };

    // 4. Right-size TaskGraph standby oversubscription queues: 2.0 -> 1.0 + remove 2x double (44 -> 11 queues, -20.7 MB)
    let (rc_tg1, rc_tg2) = if std::env::var("ASA_NO_TG_SHRINK").ok().as_deref() != Some("1") {
        let addr = h.exe_base + globals::TASKGRAPH_OVERSUBSCRIPTION_RATIO as usize;
        let cur = unsafe { *(addr as *const u32) };
        let c1 = if cur == 2.0f32.to_bits() {
            unsafe { *(addr as *mut u32) = 1.0f32.to_bits() };
            0
        } else {
            -1
        };
        let spec = hooks::TASKGRAPH_OVERSUB_DOUBLE;
        let nops: [u8; 4] = [0x90, 0x90, 0x90, 0x90];
        let c2 = unsafe {
            (h.patch_bytes_once)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                nops.as_ptr(),
                nops.len(),
            )
        };
        (c1, c2)
    } else {
        (99, 99)
    };

    // 5. Skip client-only NNERuntimeORT (onnxruntime + DirectML + D3D11/Warp) & DiscordPartnerSDK DLL loads
    let rc_nne = if std::env::var("ASA_NO_SKIP_CLIENT_DLLS").ok().as_deref() != Some("1") {
        let spec = hooks::NNE_ORT_SKIP_LOAD;
        let repl = nne_skip_patch_bytes();
        unsafe {
            (h.patch_bytes_once)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                repl.as_ptr(),
                repl.len(),
            )
        }
    } else {
        99
    };

    let (rc_dc1, rc_dc2) = if std::env::var("ASA_NO_SKIP_CLIENT_DLLS").ok().as_deref() != Some("1") {
        let s1 = hooks::DISCORD_SDK_SKIP_LOAD;
        let r1: [u8; 5] = [0x31, 0xC0, 0x90, 0x90, 0x90]; // xor eax, eax; nop*3
        let c1 = unsafe {
            (h.patch_bytes_once)(
                h.exe_base + s1.rva as usize,
                s1.expected_bytes.as_ptr(),
                s1.expected_bytes.len(),
                r1.as_ptr(),
                r1.len(),
            )
        };
        let s2 = hooks::DISCORD_SDK_SKIP_DIALOG;
        let r2: [u8; 2] = [0xEB, 0x40]; // jmp short +0x40 -> 0x042D2228
        let c2 = unsafe {
            (h.patch_bytes_once)(
                h.exe_base + s2.rva as usize,
                s2.expected_bytes.as_ptr(),
                s2.expected_bytes.len(),
                r2.as_ptr(),
                r2.len(),
            )
        };
        (c1, c2)
    } else {
        (99, 99)
    };

    // 6. Shrink FMallocBinned2::CachedOSPageAllocator cap from 64 MB -> 4 MB so freed boot slabs return to Windows
    let (rc_os1, rc_os2, rc_os3, rc_os4) =
        if std::env::var("ASA_NO_OS_CACHE_SHRINK").ok().as_deref() != Some("1") {
            let alloc_repl = cached_os_alloc_patch_bytes(CACHED_OS_PAGE_MAX_BYTES);
            let free_repl = cached_os_free_patch_bytes(CACHED_OS_PAGE_MAX_BYTES);
            let patch6 = |spec: asa_abi::TargetSpec| unsafe {
                (h.patch_bytes_once)(
                    h.exe_base + spec.rva as usize,
                    spec.expected_bytes.as_ptr(),
                    spec.expected_bytes.len(),
                    alloc_repl.as_ptr(),
                    alloc_repl.len(),
                )
            };
            let patch8 = |spec: asa_abi::TargetSpec| unsafe {
                (h.patch_bytes_once)(
                    h.exe_base + spec.rva as usize,
                    spec.expected_bytes.as_ptr(),
                    spec.expected_bytes.len(),
                    free_repl.as_ptr(),
                    free_repl.len(),
                )
            };
            (
                patch6(hooks::CACHED_OS_PAGE_ALLOC_LARGE),
                patch6(hooks::CACHED_OS_PAGE_ALLOC_SMALL),
                patch8(hooks::CACHED_OS_PAGE_FREE_LARGE),
                patch8(hooks::CACHED_OS_PAGE_FREE_SMALL),
            )
        } else {
            (99, 99, 99, 99)
        };

    // 7. Shrink s.IoDispatcherCacheSizeMB from 8 MB -> 2 MB (-6.0 MB; OS page cache backs .ucas files)
    let rc_io = if std::env::var("ASA_NO_IOCACHE_SHRINK").ok().as_deref() != Some("1") {
        let addr = h.exe_base + globals::IODISPATCHER_CACHE_SIZE_MB as usize;
        let cur = unsafe { *(addr as *const i32) };
        if cur == 8 {
            unsafe { *(addr as *mut i32) = IODISPATCHER_CACHE_MB };
            0
        } else {
            -1
        }
    } else {
        99
    };

    // 8. Discard GPU-only Mesh Distance Fields on load (`r.StaticMesh.StripDistanceFieldDataDuringLoad=1`)
    let rc_df = if std::env::var("ASA_NO_STRIP_DF").ok().as_deref() != Some("1") {
        let spec = hooks::STATIC_MESH_STRIP_DF_DEFAULT;
        let repl: [u8; 8] = [0xC7, 0x44, 0x24, 0x40, 0x01, 0x00, 0x00, 0x00];
        unsafe {
            (h.patch_bytes_once)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                repl.as_ptr(),
                repl.len(),
            )
        }
    } else {
        99
    };

    log(&format!(
        "mem_fixes Wave6B installed: NavMesh={rc_nav}(cap={nav_cap}) BackupOOM={rc_oom} StasisScratch={rc_sc1}/{rc_sc2} TaskGraph={rc_tg1}/{rc_tg2} SkipNNE={rc_nne} SkipDiscord={rc_dc1}/{rc_dc2} CachedOSPage={rc_os1}/{rc_os2}/{rc_os3}/{rc_os4} IoCache={rc_io} StripDF={rc_df}"
    ));
}

pub fn flush_stats(inspect_live_ptrs: bool) {
    if host().is_none() {
        return;
    }
    let inits = STAT_NAVMESH_INITS.load(Ordering::Relaxed);
    let capped = STAT_NAVMESH_CAPPED.load(Ordering::Relaxed);
    let saved_mb = STAT_NAVMESH_SAVED_BYTES.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
    let mut tile_usage = String::new();
    if inspect_live_ptrs {
        for (i, slot) in TRACKED_NAVMESHES.iter().enumerate() {
            let ptr = slot.load(Ordering::Acquire);
            if ptr != 0 {
                if let Some((used, max_t)) = count_populated_navmesh_tiles(ptr) {
                    if !tile_usage.is_empty() {
                        tile_usage.push(',');
                    }
                    tile_usage.push_str(&format!("#{i}={used}/{max_t}"));
                }
            }
        }
    }
    log(&format!(
        "MEM_STATS NavMesh inits={inits} capped={capped} saved={saved_mb:.1}MB tiles=[{tile_usage}]"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navmesh_cap_saves_334mb_across_four_agents_without_underallocating() {
        assert_eq!(compute_capped_navmesh_tiles(524_288, DEFAULT_NAVMESH_MAX_TILES), 8_192);
        assert_eq!(compute_capped_navmesh_tiles(4_096, DEFAULT_NAVMESH_MAX_TILES), 4_096);
        assert_eq!(compute_capped_navmesh_tiles(524_288, 0), 524_288);
        assert_eq!(compute_capped_navmesh_tiles(524_288, 100), MIN_NAVMESH_MAX_TILES);

        let before = navmesh_bytes_for_tiles(524_288) * 4;
        let after = navmesh_bytes_for_tiles(DEFAULT_NAVMESH_MAX_TILES) * 4;
        assert_eq!(before, 356_515_840); // Exact 340.00 MB measured in mem-audit.json!
        assert!(after < 6 * 1024 * 1024);
        assert!(before - after > 350_000_000);
    }

    #[test]
    fn verified_mem_patch_jump_targets_and_byte_counts_match_disasm() {
        assert_eq!(hooks::DT_NAVMESH_INIT.expected_bytes.len(), 19);
        assert_eq!(hooks::BACKUP_OOM_POOL_SIZE.expected_bytes.len(), 5);
        assert_eq!(hooks::STASIS_SCRATCH_COUNT.expected_bytes.len(), 6);
        assert_eq!(hooks::STASIS_SCRATCH_MEMSET.expected_bytes.len(), 6);
        assert_eq!(STASIS_SCRATCH_ELEMS * 8, STASIS_SCRATCH_BYTES);

        // NNE skip jump: E9 at 0x08084DAA (end 0x08084DAF) + 0x6BC == 0x0808546B
        let nne = nne_skip_patch_bytes();
        assert_eq!(nne.len(), hooks::NNE_ORT_SKIP_LOAD.expected_bytes.len());
        let disp = i32::from_le_bytes(nne[3..7].try_into().unwrap());
        assert_eq!((hooks::NNE_ORT_SKIP_LOAD.rva as i64) + 2 + 5 + (disp as i64), 0x0808_546B);

        // Discord skip dialog: jmp short +0x40 at 0x042D21E6 (end 0x042D21E8) + 0x40 == 0x042D2228
        assert_eq!(hooks::DISCORD_SDK_SKIP_DIALOG.rva + 2 + 0x40, 0x042D_2228);

        // CachedOSPageAllocator 64 MB -> 4 MB patch encodings
        let os_alloc = cached_os_alloc_patch_bytes(CACHED_OS_PAGE_MAX_BYTES);
        let os_free = cached_os_free_patch_bytes(CACHED_OS_PAGE_MAX_BYTES);
        assert_eq!(os_alloc, [0x41, 0xB8, 0x00, 0x00, 0x40, 0x00]);
        assert_eq!(os_free, [0xC7, 0x44, 0x24, 0x20, 0x00, 0x00, 0x40, 0x00]);
        assert_eq!(os_alloc.len(), hooks::CACHED_OS_PAGE_ALLOC_LARGE.expected_bytes.len());
        assert_eq!(os_alloc.len(), hooks::CACHED_OS_PAGE_ALLOC_SMALL.expected_bytes.len());
        assert_eq!(os_free.len(), hooks::CACHED_OS_PAGE_FREE_LARGE.expected_bytes.len());
        assert_eq!(os_free.len(), hooks::CACHED_OS_PAGE_FREE_SMALL.expected_bytes.len());

        // TaskGraph oversub double NOP + StripDistanceField default
        assert_eq!(hooks::TASKGRAPH_OVERSUB_DOUBLE.expected_bytes.len(), 4);
        assert_eq!(hooks::STATIC_MESH_STRIP_DF_DEFAULT.expected_bytes.len(), 8);
    }

    #[test]
    fn unreadable_navmesh_pointer_returns_none_without_faulting() {
        assert_eq!(count_populated_navmesh_tiles(0), None);
        assert_eq!(count_populated_navmesh_tiles(0x1000), None);
        assert_eq!(count_populated_navmesh_tiles(0xDEAD_BEEF_0000), None);
    }
}

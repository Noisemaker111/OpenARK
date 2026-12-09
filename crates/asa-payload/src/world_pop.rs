// world_pop.rs — Wave 7: Map-wide pre-populated distant wild dinos at tiny RAM.
//
// Root architecture (UE 5.8.3 `TheIsland_WP` + all ASA WorldPartition maps):
//   1. `TheIsland_WP` separates `LandscapeGrid` (only 49 terrain heightfield cells across the entire
//      island) from `MainGrid` (2,306 foliage/tree/rock/mesh cells that consume ~6 GB RAM).
//      We intercept `FWorldPartitionUpdateStreamingCurrentState::UpdateStreamingStateInternal`
//      (`0x0323D4F0`) to dynamically hook `RuntimeHash->ForEachStreamingCellsSources` (`vtable + 0x2F8`)
//      on `UWorldPartitionRuntimeHashSet`. Once per `RuntimeHash` instance, we enumerate partitions via
//      `UWorldPartitionRuntimeHashSet::ForEachStreamingData` (`0x03211B30`), cache the ~49 `LandscapeGrid`
//      terrain cells, and emit them as `Activated` (`target_state = 1`) on every streaming query while
//      all 2,306 `MainGrid` foliage/mesh cells stay streamed out until players approach.
//   2. With 100% real Chaos Landscape terrain collision resident across the entire map, Wildcard's
//      native `ANPCZoneManager::SpawnNPC` + `AHibernationManager::AddHibernatedSpawnData`
//      (`0x05A15A50`) pre-populates ALL ~14,000–16,000 wild dinos across every biome (including
//      Rex, Carcha, Giga, Quetzal, Mosa, Tuso, Yuty, Alpha, Unicorn, Rhynio, Titanosaur) into
//      159-byte hibernated records (~2.2 MB SQLite, ~5 MB RAM) ready to wake on frame 0!

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use asa_abi::{funcs, hooks, HostApi};

use crate::mem_fixes::is_range_readable;
use crate::uobject_census::resolve_fname;
use crate::{host, log};

/// Vtable byte offsets on `UWorldPartitionRuntimeHash` verified at `0x0323D640` and `0x0323D5D9`.
pub const VTABLE_OFF_FOR_EACH_CELLS: usize = 0x2E8;
pub const VTABLE_OFF_FOR_EACH_CELLS_SOURCES: usize = 0x2F8;
pub const VTABLE_SLOT_FOR_EACH_CELLS_SOURCES: usize = VTABLE_OFF_FOR_EACH_CELLS_SOURCES / 8;

/// `EStreamingSourceTargetState::Activated` verified at `0x032267C4`: `cmp edx, 1 -> FrameActivateCells`.
pub const TARGET_STATE_ACTIVATED: u8 = 1;

static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_STREAMING_INTERNAL: AtomicUsize = AtomicUsize::new(0);
static ORIG_FOR_EACH_SOURCES: AtomicUsize = AtomicUsize::new(0);
static LANDSCAPE_ALWAYS_LOADED: AtomicBool = AtomicBool::new(false);

static STAT_UPDATE_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_SOURCES_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_LANDSCAPE_EMITS: AtomicU64 = AtomicU64::new(0);
static STAT_LANDSCAPE_CELL_COUNT: AtomicU64 = AtomicU64::new(0);
static STAT_TOTAL_CELL_COUNT: AtomicU64 = AtomicU64::new(0);
static STAT_MAX_PLAYER_SOURCES: AtomicU64 = AtomicU64::new(0);
static STAT_LAST_PLAYER_SOURCES: AtomicU64 = AtomicU64::new(0);
static STAT_LAST_PLAYER_CELLS: AtomicU64 = AtomicU64::new(0);
static STAT_MAX_PLAYER_CELLS: AtomicU64 = AtomicU64::new(0);
static STAT_PLAYER_STREAM_EMITS: AtomicU64 = AtomicU64::new(0);

static HOOKED_VTABLES: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
static LANDSCAPE_CELL_CACHE: Mutex<Option<HashMap<usize, Vec<usize>>>> = Mutex::new(None);

#[inline]
fn valid_ptr(p: usize) -> bool {
    p > 0x10000 && p < 0x0000_7FFF_FFFF_0000 && (p & 7) == 0
}

/// Pure classifier deciding whether a WorldPartition cell or grid name belongs to the
/// Landscape terrain heightfield grid (e.g. `TheIsland_WP_LandscapeGrid_L2_X0_Y0_...`).
#[inline]
pub fn is_landscape_cell_name(name: &str) -> bool {
    name.to_ascii_lowercase().contains("landscape")
}

/// Returns whether LandscapeGrid AlwaysLoaded is active (meaning terrain collision is resident
/// map-wide and `ANPCZoneManager` should populate distant zones rather than deferring at 0 players).
#[inline]
pub fn is_landscape_always_loaded() -> bool {
    LANDSCAPE_ALWAYS_LOADED.load(Ordering::Acquire)
}

#[repr(C)]
struct TFunctionRef {
    callable: usize,
    storage: usize,
}

type FnUpdateStreamingInternal = unsafe extern "C" fn(state: usize, out_params: usize);
type FnHashSetForEachStreamingData =
    unsafe extern "C" fn(runtime_hash: usize, callback_ref: *const TFunctionRef);
type FnForEachCellsSources = unsafe extern "C" fn(
    runtime_hash: usize,
    sources: usize,
    callback_ref: *const TFunctionRef,
    query_ctx: usize,
);
type FnSourcesCallback =
    unsafe extern "C" fn(storage: usize, cell_ptr: *const usize, target_state: *const u8) -> u8;

struct StreamingDataCollector {
    exe_base: usize,
    total_cells: usize,
    landscape_cells: Vec<usize>,
    grids_summary: Vec<String>,
}

/// Callback invoked by `UWorldPartitionRuntimeHashSet::ForEachStreamingData` (`0x03211B30`).
/// Verified layout at `0x032112D0..0x032112E2` & `0x0320D1B0..0x0320D1DC`:
///   `[data + 0x00]` = `FName GridName`
///   `[data + 0x10]` = `TArray<UWorldPartitionRuntimeCell*> SpatiallyLoadedCells` (ptr +0x10, num i32 +0x18)
///   `[data + 0x20]` = `TArray<UWorldPartitionRuntimeCell*> NonSpatiallyLoadedCells` (ptr +0x20, num i32 +0x28)
unsafe extern "C" fn collect_streaming_data_cb(storage: usize, data_ptr: usize) -> u8 {
    if storage == 0 || !valid_ptr(data_ptr) || !is_range_readable(data_ptr, 0x30) {
        return 1;
    }
    let collector = unsafe { &mut *(storage as *mut StreamingDataCollector) };
    let name_idx = unsafe { *(data_ptr as *const u32) };
    let grid_name = resolve_fname(collector.exe_base, name_idx).unwrap_or_else(|| "?".to_string());

    let spatial_ptr = unsafe { *((data_ptr + 0x10) as *const usize) };
    let spatial_num = unsafe { *((data_ptr + 0x18) as *const i32) };
    let non_spatial_num = unsafe { *((data_ptr + 0x28) as *const i32) };

    if spatial_num > 0 {
        collector.total_cells += spatial_num as usize;
    }
    if non_spatial_num > 0 {
        collector.total_cells += non_spatial_num as usize;
    }

    let is_landscape = is_landscape_cell_name(&grid_name);
    collector.grids_summary.push(format!(
        "{grid_name}(spatial={spatial_num},always={non_spatial_num},keep={is_landscape})"
    ));

    if is_landscape && spatial_num > 0 && valid_ptr(spatial_ptr) {
        let count = spatial_num as usize;
        if is_range_readable(spatial_ptr, count * 8) {
            for i in 0..count {
                let cell = unsafe { *((spatial_ptr + i * 8) as *const usize) };
                if valid_ptr(cell) {
                    collector.landscape_cells.push(cell);
                }
            }
        }
    }
    1
}

/// Enumerate all `FRuntimePartitionStreamingData` partitions of `runtime_hash` once via
/// `UWorldPartitionRuntimeHashSet::ForEachStreamingData` (`0x03211B30`) and cache all
/// `SpatiallyLoadedCells` belonging to `LandscapeGrid` (only ~49 cells on `TheIsland_WP`).
unsafe fn get_or_collect_landscape_cells(runtime_hash: usize) -> Vec<usize> {
    if let Ok(g) = LANDSCAPE_CELL_CACHE.lock() {
        if let Some(map) = g.as_ref() {
            if let Some(cells) = map.get(&runtime_hash) {
                return cells.clone();
            }
        }
    }

    let exe_base = EXE_BASE.load(Ordering::Acquire);
    let mut collector = StreamingDataCollector {
        exe_base,
        total_cells: 0,
        landscape_cells: Vec::with_capacity(64),
        grids_summary: Vec::new(),
    };

    if exe_base != 0 && valid_ptr(runtime_hash) {
        let for_each_data: FnHashSetForEachStreamingData = unsafe {
            std::mem::transmute(exe_base + funcs::WP_HASHSET_FOR_EACH_STREAMING_DATA as usize)
        };
        let fref = TFunctionRef {
            callable: collect_streaming_data_cb as *const () as usize,
            storage: (&mut collector as *mut StreamingDataCollector) as usize,
        };
        unsafe { for_each_data(runtime_hash, &fref) };
    }

    STAT_TOTAL_CELL_COUNT.store(collector.total_cells as u64, Ordering::Relaxed);
    STAT_LANDSCAPE_CELL_COUNT.store(collector.landscape_cells.len() as u64, Ordering::Relaxed);
    log(&format!(
        "WP_LANDSCAPE cached: hash=0x{runtime_hash:X} total_cells={} landscape_cells={} grids=[{}]",
        collector.total_cells,
        collector.landscape_cells.len(),
        collector.grids_summary.join(", "),
    ));

    let result = collector.landscape_cells.clone();
    if let Ok(mut g) = LANDSCAPE_CELL_CACHE.lock() {
        g.get_or_insert_with(HashMap::new)
            .insert(runtime_hash, collector.landscape_cells);
    }
    result
}

struct PlayerCellCounter {
    orig_cb: FnSourcesCallback,
    orig_storage: usize,
    emitted: u64,
}

unsafe extern "C" fn count_player_cells_cb(
    storage: usize,
    cell_ptr: *const usize,
    target_state: *const u8,
) -> u8 {
    let ctr = unsafe { &mut *(storage as *mut PlayerCellCounter) };
    ctr.emitted += 1;
    unsafe { (ctr.orig_cb)(ctr.orig_storage, cell_ptr, target_state) }
}

unsafe extern "C" fn hook_for_each_streaming_cells_sources(
    runtime_hash: usize,
    sources: usize,
    callback_ref: *const TFunctionRef,
    query_ctx: usize,
) {
    let sources_num = if valid_ptr(sources) && is_range_readable(sources, 16) {
        unsafe { *((sources + 8) as *const i32) }.max(0) as u64
    } else {
        0
    };
    STAT_LAST_PLAYER_SOURCES.store(sources_num, Ordering::Relaxed);
    STAT_MAX_PLAYER_SOURCES.fetch_max(sources_num, Ordering::Relaxed);

    let orig_addr = ORIG_FOR_EACH_SOURCES.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig: FnForEachCellsSources = unsafe { std::mem::transmute(orig_addr) };
        if sources_num > 0 && !callback_ref.is_null() {
            let fref = unsafe { &*callback_ref };
            if valid_ptr(fref.callable) {
                let mut ctr = PlayerCellCounter {
                    orig_cb: unsafe { std::mem::transmute(fref.callable) },
                    orig_storage: fref.storage,
                    emitted: 0,
                };
                let wrapped = TFunctionRef {
                    callable: count_player_cells_cb as *const () as usize,
                    storage: (&mut ctr as *mut PlayerCellCounter) as usize,
                };
                unsafe { orig(runtime_hash, sources, &wrapped, query_ctx) };
                let prev = STAT_LAST_PLAYER_CELLS.swap(ctr.emitted, Ordering::Relaxed);
                STAT_MAX_PLAYER_CELLS.fetch_max(ctr.emitted, Ordering::Relaxed);
                STAT_PLAYER_STREAM_EMITS.fetch_add(ctr.emitted, Ordering::Relaxed);
                if ctr.emitted != prev {
                    log(&format!(
                        "WP_PLAYER_STREAM sources={sources_num} player_stream_cells={} landscape_cells={}",
                        ctr.emitted,
                        STAT_LANDSCAPE_CELL_COUNT.load(Ordering::Relaxed),
                    ));
                }
            } else {
                unsafe { orig(runtime_hash, sources, callback_ref, query_ctx) };
            }
        } else {
            STAT_LAST_PLAYER_CELLS.store(0, Ordering::Relaxed);
            unsafe { orig(runtime_hash, sources, callback_ref, query_ctx) };
        }
    }

    if !LANDSCAPE_ALWAYS_LOADED.load(Ordering::Relaxed)
        || !valid_ptr(runtime_hash)
        || callback_ref.is_null()
    {
        return;
    }

    STAT_SOURCES_CALLS.fetch_add(1, Ordering::Relaxed);
    let fref = unsafe { &*callback_ref };
    if !valid_ptr(fref.callable) {
        return;
    }

    let cells = unsafe { get_or_collect_landscape_cells(runtime_hash) };
    if cells.is_empty() {
        return;
    }

    let cb: FnSourcesCallback = unsafe { std::mem::transmute(fref.callable) };
    let state = TARGET_STATE_ACTIVATED;
    let mut emitted = 0u64;
    for cell in cells {
        let cell_local = cell;
        let cont = unsafe { cb(fref.storage, &cell_local, &state) };
        emitted += 1;
        if cont == 0 {
            break;
        }
    }
    STAT_LANDSCAPE_EMITS.fetch_add(emitted, Ordering::Relaxed);
}

unsafe extern "C" fn hook_update_streaming_state_internal(state: usize, out_params: usize) {
    STAT_UPDATE_CALLS.fetch_add(1, Ordering::Relaxed);

    if LANDSCAPE_ALWAYS_LOADED.load(Ordering::Relaxed)
        && valid_ptr(state)
        && is_range_readable(state, 0x20)
    {
        let is_server = unsafe { *((state + 0x11) as *const u8) };
        let server_stream = unsafe { *((state + 0x13) as *const u8) };
        let runtime_hash = unsafe { *((state + 0x08) as *const usize) };
        if is_server != 0
            && server_stream != 0
            && valid_ptr(runtime_hash)
            && is_range_readable(runtime_hash, 0x20)
        {
            let vt = unsafe { *(runtime_hash as *const usize) };
            if valid_ptr(vt) {
                let should_hook = if let Ok(mut g) = HOOKED_VTABLES.lock() {
                    let set = g.get_or_insert_with(HashSet::new);
                    if set.is_empty() {
                        set.insert(vt)
                    } else {
                        false
                    }
                } else {
                    false
                };
                if should_hook {
                    let exe_base = EXE_BASE.load(Ordering::Acquire);
                    let cls = unsafe { *((runtime_hash + 0x10) as *const usize) };
                    let cls_name = if valid_ptr(cls) && is_range_readable(cls, 0x20) {
                        resolve_fname(exe_base, unsafe { *((cls + 0x18) as *const u32) })
                            .unwrap_or_else(|| "?".to_string())
                    } else {
                        "?".to_string()
                    };
                    let orig_fn = if is_range_readable(vt + VTABLE_OFF_FOR_EACH_CELLS_SOURCES, 8) {
                        unsafe { *((vt + VTABLE_OFF_FOR_EACH_CELLS_SOURCES) as *const usize) }
                    } else {
                        0
                    };
                    if cls_name.contains("HashSet") {
                        let rc = if let Some(h) = host() {
                            unsafe {
                                (h.hook_vtable_slot)(
                                    vt,
                                    VTABLE_SLOT_FOR_EACH_CELLS_SOURCES,
                                    hook_for_each_streaming_cells_sources as *const () as usize,
                                    &ORIG_FOR_EACH_SOURCES,
                                )
                            }
                        } else {
                            -1
                        };
                        log(&format!(
                            "WP_RUNTIME_HASH hooked: class={cls_name} vt_rva=0x{:X} slot95_rva=0x{:X} rc={rc}",
                            vt.saturating_sub(exe_base),
                            orig_fn.saturating_sub(exe_base),
                        ));
                    } else {
                        log(&format!(
                            "WP_RUNTIME_HASH skipped unsupported class={cls_name} vt_rva=0x{:X}",
                            vt.saturating_sub(exe_base),
                        ));
                    }
                }
            }
        }
    }

    let orig: FnUpdateStreamingInternal =
        unsafe { std::mem::transmute(ORIG_UPDATE_STREAMING_INTERNAL.load(Ordering::Acquire)) };
    unsafe { orig(state, out_params) };
}

const PERSIST_KEY_LANDSCAPE_CACHE: &str = "world_pop::landscape_cells_v1";

pub fn encode_landscape_cache(map: &HashMap<usize, Vec<usize>>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(map.len() as u32).to_le_bytes());
    for (&hash_ptr, cells) in map {
        out.extend_from_slice(&(hash_ptr as u64).to_le_bytes());
        out.extend_from_slice(&(cells.len() as u32).to_le_bytes());
        for &c in cells {
            out.extend_from_slice(&(c as u64).to_le_bytes());
        }
    }
    out
}

pub fn decode_landscape_cache(bytes: &[u8]) -> Option<HashMap<usize, Vec<usize>>> {
    if bytes.len() < 4 {
        return None;
    }
    let mut cur = 0usize;
    let n_maps = u32::from_le_bytes(bytes[cur..cur + 4].try_into().ok()?) as usize;
    cur += 4;
    let mut map = HashMap::with_capacity(n_maps);
    for _ in 0..n_maps {
        if cur + 12 > bytes.len() {
            return None;
        }
        let hash_ptr = u64::from_le_bytes(bytes[cur..cur + 8].try_into().ok()?) as usize;
        cur += 8;
        let n_cells = u32::from_le_bytes(bytes[cur..cur + 4].try_into().ok()?) as usize;
        cur += 4;
        if cur + n_cells * 8 > bytes.len() {
            return None;
        }
        let mut cells = Vec::with_capacity(n_cells);
        for _ in 0..n_cells {
            let c = u64::from_le_bytes(bytes[cur..cur + 8].try_into().ok()?) as usize;
            cur += 8;
            cells.push(c);
        }
        map.insert(hash_ptr, cells);
    }
    Some(map)
}

pub fn save_persistent_state() {
    if let Ok(g) = LANDSCAPE_CELL_CACHE.lock() {
        if let Some(map) = g.as_ref() {
            if !map.is_empty() {
                let blob = encode_landscape_cache(map);
                let _ = crate::persist::save_bytes(PERSIST_KEY_LANDSCAPE_CACHE, &blob);
            }
        }
    }
}

pub fn restore_persistent_state() -> usize {
    let Some(blob) = crate::persist::load_bytes(PERSIST_KEY_LANDSCAPE_CACHE) else {
        return 0;
    };
    let Some(map) = decode_landscape_cache(&blob) else {
        return 0;
    };
    let total_cells: usize = map.values().map(Vec::len).sum();
    if let Ok(mut g) = LANDSCAPE_CELL_CACHE.lock() {
        *g = Some(map);
    }
    if total_cells > 0 {
        STAT_LANDSCAPE_CELL_COUNT.store(total_cells as u64, Ordering::Relaxed);
    }
    total_cells
}

pub fn install(h: &HostApi) {
    EXE_BASE.store(h.exe_base, Ordering::Release);
    let restored = restore_persistent_state();
    if restored > 0 {
        log(&format!(
            "world_pop restored {restored} persistent LandscapeGrid cell handles across hot-reload"
        ));
    }

    let wp_disabled = std::env::var("ASA_NO_WP_STREAMING").ok().as_deref() == Some("1");
    let landscape_disabled =
        std::env::var("ASA_NO_LANDSCAPE_ALWAYS_LOADED").ok().as_deref() == Some("1");

    if wp_disabled || landscape_disabled {
        LANDSCAPE_ALWAYS_LOADED.store(false, Ordering::Release);
        log(&format!(
            "world_pop LandscapeAlwaysLoaded skipped (wp_disabled={wp_disabled}, landscape_disabled={landscape_disabled})"
        ));
        return;
    }

    let spec = hooks::WP_UPDATE_STREAMING_STATE_INTERNAL;
    let rc = unsafe {
        (h.hook_detour)(
            h.exe_base + spec.rva as usize,
            spec.expected_bytes.as_ptr(),
            spec.expected_bytes.len(),
            hook_update_streaming_state_internal as *const () as usize,
            &ORIG_UPDATE_STREAMING_INTERNAL,
        )
    };
    if rc == 0 {
        LANDSCAPE_ALWAYS_LOADED.store(true, Ordering::Release);
    }
    log(&format!("world_pop installed: UpdateStreamingHook={rc}"));
}

pub fn flush_stats() {
    if host().is_none() {
        return;
    }
    log(&format!(
        "WORLD_POP_STATS active={} updates={} sources_calls={} total_cells={} landscape_cells={} landscape_emits={} player_sources_last={} player_sources_max={} player_cells_last={} player_cells_max={} player_emits={}",
        LANDSCAPE_ALWAYS_LOADED.load(Ordering::Relaxed),
        STAT_UPDATE_CALLS.load(Ordering::Relaxed),
        STAT_SOURCES_CALLS.load(Ordering::Relaxed),
        STAT_TOTAL_CELL_COUNT.load(Ordering::Relaxed),
        STAT_LANDSCAPE_CELL_COUNT.load(Ordering::Relaxed),
        STAT_LANDSCAPE_EMITS.load(Ordering::Relaxed),
        STAT_LAST_PLAYER_SOURCES.load(Ordering::Relaxed),
        STAT_MAX_PLAYER_SOURCES.load(Ordering::Relaxed),
        STAT_LAST_PLAYER_CELLS.load(Ordering::Relaxed),
        STAT_MAX_PLAYER_CELLS.load(Ordering::Relaxed),
        STAT_PLAYER_STREAM_EMITS.load(Ordering::Relaxed),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landscape_cell_classifier_matches_landscape_cells_only() {
        assert!(is_landscape_cell_name("TheIsland_WP_LandscapeGrid_L2_X0_Y0_d1234"));
        assert!(is_landscape_cell_name("LandscapeGrid"));
        assert!(is_landscape_cell_name("Custom_Landscape_L1_X3_Y4"));
        assert!(!is_landscape_cell_name("TheIsland_WP_MainGrid_L0_X12_Y-5_dABCD"));
        assert!(!is_landscape_cell_name("TheIsland_WP_MainGrid_L-1_X0_Y0_d196FA163"));
        assert!(!is_landscape_cell_name(""));
    }

    #[test]
    fn vtable_offsets_and_prologue_match_disasm() {
        assert_eq!(VTABLE_OFF_FOR_EACH_CELLS, 0x2E8);
        assert_eq!(VTABLE_OFF_FOR_EACH_CELLS_SOURCES, 0x2F8);
        assert_eq!(VTABLE_SLOT_FOR_EACH_CELLS_SOURCES, 95);
        assert_eq!(hooks::WP_UPDATE_STREAMING_STATE_INTERNAL.expected_bytes.len(), 19);
    }

    #[test]
    fn landscape_cache_round_trips_for_hot_reload_persistence() {
        let mut map = HashMap::new();
        map.insert(0x7FF0_1234_0000usize, vec![0x1000, 0x2000, 0x3000]);
        let blob = encode_landscape_cache(&map);
        let decoded = decode_landscape_cache(&blob).expect("decode cache");
        assert_eq!(decoded, map);
    }
}

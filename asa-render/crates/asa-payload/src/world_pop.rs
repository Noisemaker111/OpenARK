// world_pop.rs — Wave 7 + Layer 1C: Map-general WorldPartition spawn-floor residency for wild dinos.
//
// Root architecture (UE 5.8.3 across ALL ASA WorldPartition maps — The Island, Scorched Earth,
// Aberration caves, Extinction Sanctuary buildings, Gen2 Space asteroids, custom maps):
//   1. We intercept `FWorldPartitionUpdateStreamingCurrentState::UpdateStreamingStateInternal`
//      (`0x0323D4F0`) to dynamically hook `RuntimeHash->ForEachStreamingCellsSources` (`vtable + 0x2F8`)
//      on `UWorldPartitionRuntimeHashSet`. Once per `RuntimeHash` instance, we enumerate ALL
//      `FRuntimePartitionStreamingData` partitions via `UWorldPartitionRuntimeHashSet::ForEachStreamingData`
//      (`0x03211B30`) and classify which partitions hold spawner floor geometry using a general
//      topology-safe policy backed by Wildcard's reflected `ANPCZoneManager` floor metadata
//      (`DefaultZoneSpawnVolumeFloors`, `DefaultZoneSpawnVolumeFloorTags`,
//      `OnlyAllowSpawningOnActorTags` from `asa_sdk::classes::NPCZoneManager`) and partition structure.
//   2. Unlike the old `"landscape"` substring hack (which only worked on The Island's outdoor
//      heightfield), `select_spawn_floor_partitions`:
//        - Keeps any partition matching reflected `ANPCZoneManager` floor classes/tags or structural
//          floor/terrain/cave/asteroid/building/collision/subterranean/trench grids & DataLayers,
//        - Keeps compact structural floor grids while letting massive cosmetic/foliage `MainGrid`
//          (e.g. 2,306 foliage/prop cells on TheIsland_WP) and `HLOD` grids stay streamed out, and
//        - Falls back to preserving active spatial cells when a map has NO separate floor grid
//          (e.g. single-grid cave/space maps) so `ANPCZoneManager` spawners can NEVER starve!

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use asa_abi::{funcs, hooks, HostApi};
use asa_sdk::classes::NPCZoneManager as SdkNpcZoneManager;

use crate::mem_fixes::is_range_readable;
use crate::uobject_census::resolve_fname;
use crate::{host, log};

/// Vtable byte offsets on `UWorldPartitionRuntimeHash` verified at `0x0323D640` and `0x0323D5D9`.
pub const VTABLE_OFF_FOR_EACH_CELLS: usize = 0x2E8;
pub const VTABLE_OFF_FOR_EACH_CELLS_SOURCES: usize = 0x2F8;
pub const VTABLE_SLOT_FOR_EACH_CELLS_SOURCES: usize = VTABLE_OFF_FOR_EACH_CELLS_SOURCES / 8;

/// `EStreamingSourceTargetState::Activated` verified at `0x032267C4`: `cmp edx, 1 -> FrameActivateCells`.
pub const TARGET_STATE_ACTIVATED: u8 = 1;

/// Maximum cell count of a compact dedicated structural/floor grid when coexisting with a bulk foliage grid.
pub const COMPACT_FLOOR_GRID_MAX_CELLS: usize = 256;
/// Minimum cell count of a massive bulk foliage/prop grid (e.g. `TheIsland_WP` `MainGrid` = 2,306 cells).
pub const BULK_PROP_GRID_MIN_CELLS: usize = 512;

static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_STREAMING_INTERNAL: AtomicUsize = AtomicUsize::new(0);
static ORIG_FOR_EACH_SOURCES: AtomicUsize = AtomicUsize::new(0);
static FLOOR_ALWAYS_LOADED: AtomicBool = AtomicBool::new(false);

static STAT_UPDATE_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_SOURCES_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_FLOOR_EMITS: AtomicU64 = AtomicU64::new(0);
static STAT_FLOOR_CELL_COUNT: AtomicU64 = AtomicU64::new(0);
static STAT_TOTAL_CELL_COUNT: AtomicU64 = AtomicU64::new(0);
static STAT_TOPOLOGY_FALLBACK_ACTIVE: AtomicBool = AtomicBool::new(false);
static STAT_MAX_PLAYER_SOURCES: AtomicU64 = AtomicU64::new(0);
static STAT_LAST_PLAYER_SOURCES: AtomicU64 = AtomicU64::new(0);
static STAT_LAST_PLAYER_CELLS: AtomicU64 = AtomicU64::new(0);
static STAT_MAX_PLAYER_CELLS: AtomicU64 = AtomicU64::new(0);
static STAT_PLAYER_STREAM_EMITS: AtomicU64 = AtomicU64::new(0);

static HOOKED_VTABLES: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
static FLOOR_CELL_CACHE: Mutex<Option<HashMap<usize, Vec<usize>>>> = Mutex::new(None);
static REFLECTED_FLOOR_METADATA: Mutex<Option<SpawnFloorMetadata>> = Mutex::new(None);

#[inline]
fn valid_ptr(p: usize) -> bool {
    p > 0x10000 && p < 0x0000_7FFF_FFFF_0000 && (p & 7) == 0
}

// ============================================================================
// Layer 1C: General Topology-Safe Spawn-Floor Classifier (Zero Map Hardcoding)
// ============================================================================

/// Reflected `ANPCZoneManager` + `WorldPartition` floor metadata sourced from `asa_sdk::classes::NPCZoneManager`
/// (`DefaultZoneSpawnVolumeFloors` `+0x04B8`, `DefaultZoneSpawnVolumeFloorTags` `+0x04D8`,
/// `OnlyAllowSpawningOnActorTags` `+0x0528`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpawnFloorMetadata {
    /// Reflected floor actor/surface tags from `ANPCZoneManager::DefaultZoneSpawnVolumeFloorTags`
    /// and `OnlyAllowSpawningOnActorTags` (e.g. `"CaveFloor"`, `"SpaceAsteroid"`, `"CityBuilding"`).
    pub floor_tags: Vec<String>,
    /// Reflected floor class/asset hints from `ANPCZoneManager::DefaultZoneSpawnVolumeFloors`
    /// (e.g. `"Landscape"`, `"StaticMeshActor"`, `"AsteroidFloor"`).
    pub floor_classes: Vec<String>,
    /// DataLayer names known to host spawn-floor / biome geometry (e.g. from `world-atlas.json` or live world).
    pub floor_data_layers: Vec<String>,
}

impl SpawnFloorMetadata {
    /// Verified UE 5.8.3 reflection offsets on `ANPCZoneManager` from `asa-sdk`.
    pub const OFF_DEFAULT_FLOORS: usize = SdkNpcZoneManager::DEFAULT_ZONE_SPAWN_VOLUME_FLOORS;
    pub const OFF_DEFAULT_FLOOR_TAGS: usize =
        SdkNpcZoneManager::DEFAULT_ZONE_SPAWN_VOLUME_FLOOR_TAGS;
    pub const OFF_ONLY_ALLOW_ACTOR_TAGS: usize =
        SdkNpcZoneManager::ONLY_ALLOW_SPAWNING_ON_ACTOR_TAGS;
    pub const OFF_B_ENABLED: usize = SdkNpcZoneManager::B_ENABLED;
    pub const OFF_B_USES_MANUAL_SPAWNING: usize = SdkNpcZoneManager::B_USES_MANUAL_SPAWNING;

    /// Read reflected `FName` tags from a live `ANPCZoneManager*` pointer (`DefaultZoneSpawnVolumeFloorTags`
    /// and `OnlyAllowSpawningOnActorTags`) using null/readability guards.
    ///
    /// # Safety
    /// `zone_mgr_ptr` must be a valid readable `ANPCZoneManager` UObject pointer.
    pub unsafe fn ingest_live_npc_zone_manager(&mut self, exe_base: usize, zone_mgr_ptr: usize) {
        if exe_base == 0 || !valid_ptr(zone_mgr_ptr) {
            return;
        }
        if !is_range_readable(zone_mgr_ptr, Self::OFF_B_USES_MANUAL_SPAWNING + 8) {
            return;
        }
        let enabled = unsafe { SdkNpcZoneManager::b_enabled(zone_mgr_ptr as *const u8) }
            .unwrap_or(false);
        if !enabled {
            return;
        }
        for arr_off in [Self::OFF_DEFAULT_FLOOR_TAGS, Self::OFF_ONLY_ALLOW_ACTOR_TAGS] {
            if let Some(arr) = unsafe {
                asa_sdk::read_field::<asa_sdk::TArrayRaw>(zone_mgr_ptr as *const u8, arr_off)
            } {
                let count = arr.count.clamp(0, 64) as usize;
                let data_ptr = arr.data as usize;
                if count > 0 && valid_ptr(data_ptr) && is_range_readable(data_ptr, count * 8) {
                    for i in 0..count {
                        let name_idx = unsafe { *((data_ptr + i * 8) as *const u32) };
                        if let Some(tag) = resolve_fname(exe_base, name_idx) {
                            if !tag.is_empty()
                                && tag != "None"
                                && !self.floor_tags.iter().any(|t| t.eq_ignore_ascii_case(&tag))
                            {
                                self.floor_tags.push(tag);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Metadata describing one `FRuntimePartitionStreamingData` partition inside a `UWorldPartitionRuntimeHashSet`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionGridDesc {
    pub grid_name: String,
    pub spatial_cell_count: usize,
    pub non_spatial_cell_count: usize,
    /// Optional DataLayer names attached to cells in this partition.
    pub data_layers: Vec<String>,
    /// True if `bIs2D == false` (3D vertical/volumetric partition, e.g. caves, ocean trenches, Space).
    pub is_3d_grid: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionKeepReason {
    /// Matched reflected `ANPCZoneManager` floor tag, floor class, or floor DataLayer.
    ReflectedFloorMetadata,
    /// Dedicated structural/terrain/cave/asteroid/building/collision/floor grid (heightfield OR 3D mesh floor).
    StructuralFloorTopology,
    /// Compact non-cosmetic grid coexisting alongside a massive bulk foliage/prop grid.
    CompactNonCosmeticGrid,
    /// Zero-starvation safety fallback: map has no separate dedicated floor grid (e.g. single-grid cave/space/DLC map).
    ZeroStarvationFallback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionDecision {
    pub grid_name: String,
    pub keep: bool,
    pub reason: Option<PartitionKeepReason>,
}

/// True if `name` explicitly denotes a purely cosmetic/HLOD/editor-only partition that never owns
/// authoritative Chaos spawn-floor collision.
fn is_purely_cosmetic_or_hlod_grid(name_lower: &str) -> bool {
    name_lower.contains("hlod")
        || name_lower.contains("impostor")
        || name_lower.contains("editortool")
        || name_lower.contains("cosmetic")
        || name_lower.contains("foliageonly")
        || name_lower.contains("grassonly")
        || name_lower.contains("vfx")
        || name_lower.contains("audio")
        || name_lower.contains("sound")
}

/// True if `name` is a known structural/floor/terrain/cave/space/building/collision grid or DataLayer.
/// Covers ALL ARK map topologies: outdoor heightfields (Island/Scorched/Rag/Center/Valguero),
/// subterranean cave static meshes (Aberration/caves), urban structures (Extinction Sanctuary),
/// underwater trenches, and zero-G Space asteroids (Gen2).
fn matches_structural_floor_topology(name_lower: &str) -> bool {
    const FLOOR_TOPOLOGY_TOKENS: &[&str] = &[
        "landscape",
        "terrain",
        "heightfield",
        "ground",
        "floor",
        "cave",
        "subterranean",
        "underground",
        "biolum",
        "radiation",
        "trench",
        "abyss",
        "oceanfloor",
        "seabed",
        "space",
        "asteroid",
        "lunar",
        "sanctuary",
        "building",
        "city",
        "collision",
        "navmesh",
        "spawner",
        "zonefloor",
    ];
    FLOOR_TOPOLOGY_TOKENS
        .iter()
        .any(|tok| name_lower.contains(tok))
}

/// Match a partition (its grid name or any of its DataLayers) against reflected `ANPCZoneManager` metadata.
fn matches_reflected_floor_metadata(p: &PartitionGridDesc, meta: &SpawnFloorMetadata) -> bool {
    let grid_lower = p.grid_name.to_ascii_lowercase();
    let check_needle = |needle: &str| -> bool {
        let n = needle.trim().to_ascii_lowercase();
        if n.len() < 3 {
            return false;
        }
        if grid_lower.contains(&n) {
            return true;
        }
        p.data_layers
            .iter()
            .any(|dl| dl.to_ascii_lowercase().contains(&n))
    };

    meta.floor_tags.iter().any(|t| check_needle(t))
        || meta.floor_classes.iter().any(|c| check_needle(c))
        || meta.floor_data_layers.iter().any(|d| check_needle(d))
}

/// Pure, topology-safe partition selector replacing the old `"landscape"` substring hack.
/// Evaluates the ENTIRE partition table of a world together so:
/// - `TheIsland_WP` keeps its 49 `LandscapeGrid` cells while skipping 2,306 `MainGrid` foliage cells,
/// - Aberration caves, Extinction buildings, and Gen2 Space asteroids preserve their non-landscape
///   floor grids via reflected `ANPCZoneManager` metadata and structural/3D topology rules, and
/// - Any map with a single unified grid (no dedicated floor partition) triggers zero-starvation
///   fallback instead of returning 0 cells and starving every spawner.
pub fn select_spawn_floor_partitions(
    partitions: &[PartitionGridDesc],
    meta: &SpawnFloorMetadata,
) -> (Vec<PartitionDecision>, bool) {
    let has_bulk_prop_grid = partitions
        .iter()
        .any(|p| p.spatial_cell_count >= BULK_PROP_GRID_MIN_CELLS);

    let mut decisions: Vec<PartitionDecision> = partitions
        .iter()
        .map(|p| {
            let lower = p.grid_name.to_ascii_lowercase();
            let dl_matches_floor = p
                .data_layers
                .iter()
                .any(|dl| matches_structural_floor_topology(&dl.to_ascii_lowercase()));

            // 1. Explicit reflected ANPCZoneManager floor tag/class/DataLayer match always wins.
            if matches_reflected_floor_metadata(p, meta) {
                return PartitionDecision {
                    grid_name: p.grid_name.clone(),
                    keep: true,
                    reason: Some(PartitionKeepReason::ReflectedFloorMetadata),
                };
            }

            // 2. Purely cosmetic / HLOD / editor partitions never carry spawn-floor collision.
            if is_purely_cosmetic_or_hlod_grid(&lower) {
                return PartitionDecision {
                    grid_name: p.grid_name.clone(),
                    keep: false,
                    reason: None,
                };
            }

            // 3. Structural floor topology (heightfields, caves, subterranean, Extinction buildings,
            //    Space asteroids, trenches, collision/floor grids, or 3D partitions).
            if matches_structural_floor_topology(&lower) || dl_matches_floor || p.is_3d_grid {
                return PartitionDecision {
                    grid_name: p.grid_name.clone(),
                    keep: true,
                    reason: Some(PartitionKeepReason::StructuralFloorTopology),
                };
            }

            // 4. Compact non-cosmetic grid coexisting with a massive bulk foliage/prop grid
            //    (e.g. a map that names its floor partition `Floor_0` or `BaseCollision` alongside `MainGrid`).
            if has_bulk_prop_grid
                && p.spatial_cell_count > 0
                && p.spatial_cell_count <= COMPACT_FLOOR_GRID_MAX_CELLS
            {
                return PartitionDecision {
                    grid_name: p.grid_name.clone(),
                    keep: true,
                    reason: Some(PartitionKeepReason::CompactNonCosmeticGrid),
                };
            }

            PartitionDecision {
                grid_name: p.grid_name.clone(),
                keep: false,
                reason: None,
            }
        })
        .collect();

    // 5. Zero-starvation fallback: if NO partition with spatial cells was kept (and at least one
    //    non-cosmetic partition has spatial cells), keep non-cosmetic spatial partitions rather
    //    than starving ANPCZoneManager across an unfamiliar map/DLC topology!
    let kept_spatial_cells: usize = decisions
        .iter()
        .zip(partitions.iter())
        .filter(|(d, _)| d.keep)
        .map(|(_, p)| p.spatial_cell_count)
        .sum();
    let total_non_cosmetic_spatial: usize = partitions
        .iter()
        .filter(|p| !is_purely_cosmetic_or_hlod_grid(&p.grid_name.to_ascii_lowercase()))
        .map(|p| p.spatial_cell_count)
        .sum();

    let mut used_fallback = false;
    if kept_spatial_cells == 0 && total_non_cosmetic_spatial > 0 {
        used_fallback = true;
        for (d, p) in decisions.iter_mut().zip(partitions.iter()) {
            let lower = p.grid_name.to_ascii_lowercase();
            if !is_purely_cosmetic_or_hlod_grid(&lower) && p.spatial_cell_count > 0 {
                d.keep = true;
                d.reason = Some(PartitionKeepReason::ZeroStarvationFallback);
            }
        }
    }

    (decisions, used_fallback)
}

/// Register reflected `ANPCZoneManager` floor metadata discovered at runtime (or loaded from `world-atlas.json`).
pub fn set_reflected_floor_metadata(meta: SpawnFloorMetadata) {
    if let Ok(mut g) = REFLECTED_FLOOR_METADATA.lock() {
        *g = Some(meta);
    }
}

/// Returns whether map-wide spawn-floor AlwaysLoaded residency is active (meaning Chaos floor collision
/// is resident map-wide and `ANPCZoneManager` can pre-populate distant zones at 0 players).
#[inline]
pub fn is_landscape_always_loaded() -> bool {
    FLOOR_ALWAYS_LOADED.load(Ordering::Acquire)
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

struct CollectedPartition {
    desc: PartitionGridDesc,
    spatial_cells: Vec<usize>,
}

struct StreamingDataCollector {
    exe_base: usize,
    total_cells: usize,
    partitions: Vec<CollectedPartition>,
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
    let spatial_num = unsafe { *((data_ptr + 0x18) as *const i32) }.max(0) as usize;
    let non_spatial_num = unsafe { *((data_ptr + 0x28) as *const i32) }.max(0) as usize;

    collector.total_cells += spatial_num + non_spatial_num;

    let mut cells = Vec::new();
    if spatial_num > 0 && valid_ptr(spatial_ptr) && is_range_readable(spatial_ptr, spatial_num * 8)
    {
        cells.reserve(spatial_num);
        for i in 0..spatial_num {
            let cell = unsafe { *((spatial_ptr + i * 8) as *const usize) };
            if valid_ptr(cell) {
                cells.push(cell);
            }
        }
    }

    let is_3d_grid = grid_name.to_ascii_lowercase().contains("3d");
    collector.partitions.push(CollectedPartition {
        desc: PartitionGridDesc {
            grid_name,
            spatial_cell_count: spatial_num,
            non_spatial_cell_count: non_spatial_num,
            data_layers: Vec::new(),
            is_3d_grid,
        },
        spatial_cells: cells,
    });
    1
}

/// Enumerate all `FRuntimePartitionStreamingData` partitions of `runtime_hash` once via
/// `UWorldPartitionRuntimeHashSet::ForEachStreamingData` (`0x03211B30`) and select all spawn-floor
/// cells using the general topology-safe classifier (`select_spawn_floor_partitions`).
unsafe fn get_or_collect_floor_cells(runtime_hash: usize) -> Vec<usize> {
    if let Ok(g) = FLOOR_CELL_CACHE.lock() {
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
        partitions: Vec::with_capacity(8),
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

    let floor_meta = REFLECTED_FLOOR_METADATA
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_default();
    let descs: Vec<PartitionGridDesc> = collector
        .partitions
        .iter()
        .map(|p| p.desc.clone())
        .collect();
    let (decisions, used_fallback) = select_spawn_floor_partitions(&descs, &floor_meta);

    let mut kept_cells: Vec<usize> = Vec::with_capacity(64);
    let mut grids_summary: Vec<String> = Vec::with_capacity(decisions.len());
    for (part, dec) in collector.partitions.iter().zip(decisions.iter()) {
        grids_summary.push(format!(
            "{}(spatial={},always={},keep={},reason={:?})",
            part.desc.grid_name,
            part.desc.spatial_cell_count,
            part.desc.non_spatial_cell_count,
            dec.keep,
            dec.reason,
        ));
        if dec.keep {
            kept_cells.extend_from_slice(&part.spatial_cells);
        }
    }

    STAT_TOTAL_CELL_COUNT.store(collector.total_cells as u64, Ordering::Relaxed);
    STAT_FLOOR_CELL_COUNT.store(kept_cells.len() as u64, Ordering::Relaxed);
    STAT_TOPOLOGY_FALLBACK_ACTIVE.store(used_fallback, Ordering::Relaxed);
    log(&format!(
        "WP_SPAWN_FLOOR cached: hash=0x{runtime_hash:X} total_cells={} floor_cells={} fallback={used_fallback} grids=[{}]",
        collector.total_cells,
        kept_cells.len(),
        grids_summary.join(", "),
    ));

    let result = kept_cells.clone();
    if let Ok(mut g) = FLOOR_CELL_CACHE.lock() {
        g.get_or_insert_with(HashMap::new)
            .insert(runtime_hash, kept_cells);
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
                        "WP_PLAYER_STREAM sources={sources_num} player_stream_cells={} floor_cells={}",
                        ctr.emitted,
                        STAT_FLOOR_CELL_COUNT.load(Ordering::Relaxed),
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

    if !FLOOR_ALWAYS_LOADED.load(Ordering::Relaxed)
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

    let cells = unsafe { get_or_collect_floor_cells(runtime_hash) };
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
    STAT_FLOOR_EMITS.fetch_add(emitted, Ordering::Relaxed);
}

unsafe extern "C" fn hook_update_streaming_state_internal(state: usize, out_params: usize) {
    STAT_UPDATE_CALLS.fetch_add(1, Ordering::Relaxed);

    if FLOOR_ALWAYS_LOADED.load(Ordering::Relaxed)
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

const PERSIST_KEY_FLOOR_CACHE: &str = "world_pop::spawn_floor_cells_v2";
const PERSIST_KEY_LEGACY_LANDSCAPE_CACHE: &str = "world_pop::landscape_cells_v1";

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
    if let Ok(g) = FLOOR_CELL_CACHE.lock() {
        if let Some(map) = g.as_ref() {
            if !map.is_empty() {
                let blob = encode_landscape_cache(map);
                let _ = crate::persist::save_bytes(PERSIST_KEY_FLOOR_CACHE, &blob);
            }
        }
    }
}

pub fn restore_persistent_state() -> usize {
    let Some(blob) = crate::persist::load_bytes(PERSIST_KEY_FLOOR_CACHE)
        .or_else(|| crate::persist::load_bytes(PERSIST_KEY_LEGACY_LANDSCAPE_CACHE))
    else {
        return 0;
    };
    let Some(map) = decode_landscape_cache(&blob) else {
        return 0;
    };
    let total_cells: usize = map.values().map(Vec::len).sum();
    if let Ok(mut g) = FLOOR_CELL_CACHE.lock() {
        *g = Some(map);
    }
    if total_cells > 0 {
        STAT_FLOOR_CELL_COUNT.store(total_cells as u64, Ordering::Relaxed);
    }
    total_cells
}

pub fn install(h: &HostApi) {
    EXE_BASE.store(h.exe_base, Ordering::Release);
    let restored = restore_persistent_state();
    if restored > 0 {
        log(&format!(
            "world_pop restored {restored} persistent spawn-floor cell handles across hot-reload"
        ));
    }

    let wp_disabled = std::env::var("ASA_NO_WP_STREAMING").ok().as_deref() == Some("1");
    let floor_disabled =
        std::env::var("ASA_NO_LANDSCAPE_ALWAYS_LOADED").ok().as_deref() == Some("1");

    if wp_disabled || floor_disabled {
        FLOOR_ALWAYS_LOADED.store(false, Ordering::Release);
        log(&format!(
            "world_pop SpawnFloorAlwaysLoaded skipped (wp_disabled={wp_disabled}, floor_disabled={floor_disabled})"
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
        FLOOR_ALWAYS_LOADED.store(true, Ordering::Release);
    }
    log(&format!("world_pop installed: UpdateStreamingHook={rc}"));
}

pub fn flush_stats() {
    if host().is_none() {
        return;
    }
    log(&format!(
        "WORLD_POP_STATS active={} updates={} sources_calls={} total_cells={} floor_cells={} floor_emits={} fallback={} player_sources_last={} player_sources_max={} player_cells_last={} player_cells_max={} player_emits={}",
        FLOOR_ALWAYS_LOADED.load(Ordering::Relaxed),
        STAT_UPDATE_CALLS.load(Ordering::Relaxed),
        STAT_SOURCES_CALLS.load(Ordering::Relaxed),
        STAT_TOTAL_CELL_COUNT.load(Ordering::Relaxed),
        STAT_FLOOR_CELL_COUNT.load(Ordering::Relaxed),
        STAT_FLOOR_EMITS.load(Ordering::Relaxed),
        STAT_TOPOLOGY_FALLBACK_ACTIVE.load(Ordering::Relaxed),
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

    fn grid(name: &str, spatial: usize, always: usize, dls: &[&str], is_3d: bool) -> PartitionGridDesc {
        PartitionGridDesc {
            grid_name: name.to_string(),
            spatial_cell_count: spatial,
            non_spatial_cell_count: always,
            data_layers: dls.iter().map(|s| (*s).to_string()).collect(),
            is_3d_grid: is_3d,
        }
    }

    #[test]
    fn island_preserves_landscape_and_skips_bulk_foliage_and_hlod_grids() {
        let partitions = vec![
            grid("LandscapeGrid", 49, 0, &["Landscape"], false),
            grid("MainGrid", 2306, 12, &["MainMap_Near", "MainMap_Far"], false),
            grid("HLOD0_MainGrid", 180, 0, &[], false),
        ];
        let (decisions, fallback) =
            select_spawn_floor_partitions(&partitions, &SpawnFloorMetadata::default());
        assert!(!fallback);
        assert!(decisions[0].keep, "TheIsland LandscapeGrid must be preserved");
        assert!(!decisions[1].keep, "TheIsland bulk MainGrid foliage must stay streamed out");
        assert!(!decisions[2].keep, "HLOD grid must stay streamed out");
    }

    #[test]
    fn aberration_caves_preserve_static_mesh_cave_floors_without_landscape_name() {
        let partitions = vec![
            grid("AB_CaveMeshGrid_L1", 38, 2, &["BiolumZone", "RadiationCave"], true),
            grid("AB_SubterraneanFloor", 24, 0, &["CaveFloorMesh"], false),
            grid("MainGrid", 1900, 10, &["FoliageDecor"], false),
            grid("HLOD_Biolum", 120, 0, &[], false),
        ];
        let meta = SpawnFloorMetadata {
            floor_tags: vec!["CaveFloorMesh".into()],
            floor_classes: vec!["StaticMeshActor".into()],
            floor_data_layers: vec!["BiolumZone".into()],
        };
        let (decisions, fallback) = select_spawn_floor_partitions(&partitions, &meta);
        assert!(!fallback);
        assert!(decisions[0].keep, "Aberration cave mesh grid must be preserved");
        assert_eq!(decisions[0].reason, Some(PartitionKeepReason::ReflectedFloorMetadata));
        assert!(decisions[1].keep, "Aberration subterranean floor grid must be preserved");
        assert!(!decisions[2].keep, "bulk foliage decor grid stays streamed out");
        assert!(!decisions[3].keep, "HLOD grid stays streamed out");
    }

    #[test]
    fn extinction_buildings_and_gen2_space_asteroids_are_preserved() {
        // Extinction Sanctuary city buildings
        let ext_parts = vec![
            grid("Sanctuary_CityBuildingFloors", 64, 4, &["SanctuaryCity"], false),
            grid("Wasteland_Terrain", 40, 0, &[], false),
            grid("MainGrid", 2100, 8, &["Props"], false),
        ];
        let ext_meta = SpawnFloorMetadata {
            floor_tags: vec!["CityBuildingFloor".into()],
            floor_classes: vec![],
            floor_data_layers: vec!["SanctuaryCity".into()],
        };
        let (ext_dec, ext_fb) = select_spawn_floor_partitions(&ext_parts, &ext_meta);
        assert!(!ext_fb);
        assert!(ext_dec[0].keep, "Extinction Sanctuary building floors must be preserved");
        assert!(ext_dec[1].keep, "Extinction Wasteland terrain must be preserved");
        assert!(!ext_dec[2].keep, "Extinction bulk props grid stays streamed out");

        // Gen2 Space zero-G asteroids (ZERO "landscape" substring anywhere!)
        let space_parts = vec![
            grid("Gen2_Space_AsteroidField_3D", 44, 2, &["SpaceZeroG"], true),
            grid("MainGrid", 1800, 5, &["RingDecor"], false),
            grid("HLOD0_Space", 96, 0, &[], false),
        ];
        let space_meta = SpawnFloorMetadata {
            floor_tags: vec!["SpaceAsteroid".into()],
            floor_classes: vec![],
            floor_data_layers: vec!["SpaceZeroG".into()],
        };
        let (sp_dec, sp_fb) = select_spawn_floor_partitions(&space_parts, &space_meta);
        assert!(!sp_fb);
        assert!(sp_dec[0].keep, "Gen2 Space asteroid 3D grid must be preserved");
        assert!(!sp_dec[1].keep, "bulk ring decor stays streamed out");
        assert!(!sp_dec[2].keep, "HLOD stays streamed out");
    }

    #[test]
    fn unfamiliar_single_grid_map_triggers_zero_starvation_fallback() {
        let partitions = vec![
            grid("FutureDLC_MainGrid", 640, 4, &[], false),
            grid("HLOD0_FutureDLC", 80, 0, &[], false),
        ];
        let (decisions, fallback) =
            select_spawn_floor_partitions(&partitions, &SpawnFloorMetadata::default());
        assert!(fallback, "single-grid unfamiliar map must activate zero-starvation fallback");
        assert!(decisions[0].keep);
        assert_eq!(decisions[0].reason, Some(PartitionKeepReason::ZeroStarvationFallback));
        assert!(!decisions[1].keep, "HLOD stays excluded even in fallback");
    }

    #[test]
    fn reflected_npc_zone_manager_offsets_and_vtable_match_sdk() {
        assert_eq!(SpawnFloorMetadata::OFF_DEFAULT_FLOORS, 0x04B8);
        assert_eq!(SpawnFloorMetadata::OFF_DEFAULT_FLOOR_TAGS, 0x04D8);
        assert_eq!(SpawnFloorMetadata::OFF_ONLY_ALLOW_ACTOR_TAGS, 0x0528);
        assert_eq!(SpawnFloorMetadata::OFF_B_ENABLED, 0x0520);
        assert_eq!(SpawnFloorMetadata::OFF_B_USES_MANUAL_SPAWNING, 0x058A);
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

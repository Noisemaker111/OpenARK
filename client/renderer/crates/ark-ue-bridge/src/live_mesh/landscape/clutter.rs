//! Deterministic weightmap-driven beach/ground clutter scattering and
//! ISM/HISM clutter diagnostics.

use super::grass::{GrassScalingMode, GrassSurfaceFilter, LandscapeGrassVarietyDesc};
use std::collections::HashSet;

use super::heightfield::{
    build_aligned_yaw_frame, dist_xy, infer_mesh_grid_dims, read_landscape_proxy_foliage_components,
    resolve_landscape_render_component, sample_heightfield_mesh, transform_landscape_local_point,
    transform_landscape_normal,
};
use super::offsets;
use super::weightmap::{LandscapeLayerKind, LandscapeWeightmapTile};
use crate::extract::is_valid_user_range;
use crate::live_mesh::ism::read_object_name;
use crate::live_mesh::LandscapeMeshData;
use crate::{InstancedStaticMeshBatchPod, LandscapeTilePod, MemoryReader, SceneExtractor, CLIENT_98_15_LAYOUT};

/// Semantic category for beach/ground procedural clutter meshes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ClutterKind {
    BeachPebble = 0,
    Driftwood = 1,
    Twig = 2,
    ShorelineRock = 3,
    GrassTuft = 4,
    Fern = 5,
    Shell = 6,
    Custom = 7,
}

impl ClutterKind {
    /// Classifies a grass type or static mesh name into a ground-clutter archetype.
    pub fn from_name(name: &str) -> Self {
        let l = name.to_ascii_lowercase();
        if l.contains("pebble") || l.contains("gravel") || l.contains("smallrock") || l.contains("small_rock") {
            Self::BeachPebble
        } else if l.contains("driftwood") || l.contains("log") || l.contains("wood_beach") {
            Self::Driftwood
        } else if l.contains("twig") || l.contains("stick") || l.contains("branch") || l.contains("debris") {
            Self::Twig
        } else if l.contains("shell") || l.contains("clam") || l.contains("starfish") {
            Self::Shell
        } else if l.contains("fern") || l.contains("frond") || l.contains("bush") {
            Self::Fern
        } else if l.contains("rock") || l.contains("stone") || l.contains("boulder") {
            Self::ShorelineRock
        } else if l.contains("grass")
            || l.contains("reed")
            || l.contains("weed")
            || l.contains("clump")
            || l.contains("blade")
        {
            Self::GrassTuft
        } else {
            Self::Custom
        }
    }
}

/// Verified root-cause classification explaining why small beach pebbles, twigs,
/// driftwood, and grass tufts were previously dropped or unextracted from UE5 ISM/HISM scenes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClutterDropReason {
    /// `PerInstanceSMData.Num == 0` while `HISM::InstanceCountToRender > 0`
    /// (`bKeepInstanceBufferCPUCopy == false` on cooked GPU-instanced landscape grass).
    GpuOnlyEmptyCpuInstanceBuffer,
    /// Component is owned by `ALandscapeProxy::FoliageComponents` (`+0x06A8`) and not attached
    /// to `AActor::RootComponent` / `InstanceComponents`.
    UnattachedProxyFoliageComponent,
    /// Small clutter (`radius < 35 cm`) rejected by host `ISM_MIN_PROJ_RATIO_SQ = 0.011^2` at `~11 m`
    /// despite UE5 `EndCullDistance` permitting `40–80 m` visibility.
    AggressiveProjectedRadiusCull,
    /// `HISM::TranslatedInstanceSpaceOrigin` (`+0x0C70`) is non-zero; ignoring it shifts instances.
    TranslatedInstanceSpaceOriginOffset,
}

/// Diagnostic inspection result for a `UInstancedStaticMeshComponent` / `UHierarchicalInstancedStaticMeshComponent`
/// / `UFoliageInstancedStaticMeshComponent` ground-clutter candidate.
#[derive(Clone, Debug, PartialEq)]
pub struct IsmClutterDiagnostic {
    pub component_ptr: u64,
    pub static_mesh_ptr: u64,
    pub mesh_name: String,
    pub clutter_kind: ClutterKind,
    pub cpu_instance_count: u32,
    pub hism_render_count: i32,
    pub start_cull_cm: i32,
    pub end_cull_cm: i32,
    pub translated_origin: [f64; 3],
    pub drop_reasons: Vec<ClutterDropReason>,
}

/// Diagnoses a live ISM / HISM / `UFoliageInstancedStaticMeshComponent` to identify ground-clutter
/// extraction or culling traps (`bKeepInstanceBufferCPUCopy=false`, translated instance space, or
/// aggressive projected-radius culling on small `< 35 cm` pebbles/twigs/grass tufts).
pub fn diagnose_ism_clutter_component(
    reader: &impl MemoryReader,
    exe_base: u64,
    component_ptr: u64,
    mesh_radius_cm: f32,
) -> Option<IsmClutterDiagnostic> {
    let l = crate::CLIENT_98_15_LAYOUT;
    if !is_valid_user_range(component_ptr, (offsets::HISM_INSTANCE_COUNT_TO_RENDER + 4) as usize) {
        return None;
    }
    let static_mesh_ptr = reader.read_u64(component_ptr + l.static_mesh_asset as u64).unwrap_or(0);
    let inst_hdr = reader.read_tarray_header(component_ptr + l.ism_per_instance_data as u64);
    let cpu_instance_count = inst_hdr.map(|h| h.num).unwrap_or(0);
    let start_cull_cm = reader
        .read_i32(component_ptr + l.ism_instance_start_cull_distance as u64)
        .unwrap_or(0)
        .max(0);
    let end_cull_cm = reader
        .read_i32(component_ptr + l.ism_instance_end_cull_distance as u64)
        .unwrap_or(0)
        .max(0);
    let hism_render_count = reader
        .read_i32(component_ptr + offsets::HISM_INSTANCE_COUNT_TO_RENDER)
        .unwrap_or(0);
    let tx = reader
        .read_f64(component_ptr + offsets::HISM_TRANSLATED_INSTANCE_SPACE_ORIGIN)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let ty = reader
        .read_f64(component_ptr + offsets::HISM_TRANSLATED_INSTANCE_SPACE_ORIGIN + 8)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let tz = reader
        .read_f64(component_ptr + offsets::HISM_TRANSLATED_INSTANCE_SPACE_ORIGIN + 16)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);

    let mesh_name = if static_mesh_ptr != 0 {
        read_object_name(reader, exe_base, static_mesh_ptr).unwrap_or_default()
    } else {
        String::new()
    };
    let clutter_kind = ClutterKind::from_name(&mesh_name);

    let mut drop_reasons = Vec::new();
    if cpu_instance_count == 0 && hism_render_count > 0 {
        drop_reasons.push(ClutterDropReason::GpuOnlyEmptyCpuInstanceBuffer);
    }
    if tx.abs() > 1.0 || ty.abs() > 1.0 || tz.abs() > 1.0 {
        drop_reasons.push(ClutterDropReason::TranslatedInstanceSpaceOriginOffset);
    }
    // Host `ISM_MIN_PROJ_RATIO_SQ = 0.0110^2` at `ISM_PROJ_MIN_DIST_SQ = 1.2e6` (~10.95 m)
    // culls any prop with radius < 12 cm at 11 m and < 35 cm before 32 m.
    const HOST_ISM_MIN_PROJ_RATIO: f32 = 0.0110;
    let effective_end = if end_cull_cm > 100 { end_cull_cm as f32 } else { 4_200.0 };
    if mesh_radius_cm > 0.0
        && mesh_radius_cm < 45.0
        && (mesh_radius_cm / effective_end.min(2_500.0)) < HOST_ISM_MIN_PROJ_RATIO
    {
        drop_reasons.push(ClutterDropReason::AggressiveProjectedRadiusCull);
    }

    Some(IsmClutterDiagnostic {
        component_ptr,
        static_mesh_ptr,
        mesh_name,
        clutter_kind,
        cpu_instance_count,
        hism_render_count,
        start_cull_cm,
        end_cull_cm,
        translated_origin: [tx, ty, tz],
        drop_reasons,
    })
}

/// Per-proxy extraction counters for `ALandscapeProxy::FoliageComponents` HISM glue-in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LandscapeFoliageHismStats {
    /// Total pointers in the proxy `FoliageComponents` array.
    pub comps: u32,
    /// Components converted to CPU-readable ISM batches.
    pub added: u32,
    /// Components already known (actor-discovered ISM or repeated in the array).
    pub dup: u32,
    /// Components skipped: `PerInstanceSMData` empty while HISM renders on GPU
    /// (`bKeepInstanceBufferCPUCopy=false`) — not CPU-extractable, counted for telemetry.
    pub gpu_only: u32,
    /// Components whose `TranslatedInstanceSpaceOrigin` was baked into the batch transform.
    pub translated: u32,
    /// Sum of `instance_count` over added batches.
    pub total_inst: u32,
}

/// Resolves the distinct owning `ALandscapeProxy*` for each landscape tile via
/// `ULandscapeComponent::OuterPrivate` (`+0x20`, verified at `0x049F5365`), following the
/// collision component's `RenderComponentRef` when `tile._pad0 == 1`.
pub fn landscape_proxy_ptrs_for_tiles(reader: &impl MemoryReader, tiles: &[LandscapeTilePod]) -> Vec<u64> {
    let mut out = Vec::new();
    let mut seen: HashSet<u64> = HashSet::new();
    for tile in tiles {
        let outer_of = |comp: u64| {
            reader
                .read_u64(comp + offsets::UOBJECT_OUTER_PRIVATE)
                .filter(|&p| is_valid_user_range(p, 0x6B8))
                .unwrap_or(0)
        };
        let mut proxy = resolve_landscape_render_component(reader, tile).map_or(0, outer_of);
        if proxy == 0 {
            proxy = outer_of(tile.component_ptr);
        }
        if proxy != 0 && seen.insert(proxy) {
            out.push(proxy);
        }
    }
    out
}

/// Extracts CPU-readable ISM batches from one `ALandscapeProxy::FoliageComponents`
/// (`+0x06A8`) array, skipping components already in `known` (actor-discovered ISMs,
/// so nothing is ever double-drawn) and GPU-only HISM components with an empty CPU
/// instance buffer. A non-zero `TranslatedInstanceSpaceOrigin` (`+0x0C70`) is baked
/// into each batch's world translation — `SceneExtractor::read_ism_component` does
/// not apply it, and ignoring it shifts every instance by that vector.
pub fn read_landscape_foliage_hism_batches(
    reader: &impl MemoryReader,
    exe_base: u64,
    proxy_ptr: u64,
    known: &HashSet<u64>,
) -> (Vec<InstancedStaticMeshBatchPod>, LandscapeFoliageHismStats) {
    let mut stats = LandscapeFoliageHismStats::default();
    let mut out = Vec::new();
    let ex = SceneExtractor::client_98_15(reader);
    let mut seen: HashSet<u64> = HashSet::new();
    for comp in read_landscape_proxy_foliage_components(reader, proxy_ptr) {
        stats.comps = stats.comps.saturating_add(1);
        if known.contains(&comp) || !seen.insert(comp) {
            stats.dup = stats.dup.saturating_add(1);
            continue;
        }
        let Some(diag) = diagnose_ism_clutter_component(reader, exe_base, comp, 0.0) else {
            continue;
        };
        if diag
            .drop_reasons
            .contains(&ClutterDropReason::GpuOnlyEmptyCpuInstanceBuffer)
        {
            stats.gpu_only = stats.gpu_only.saturating_add(1);
            continue;
        }
        let Some(mut pod) = ex.read_ism_component(comp).filter(|p| {
            p.instance_count != 0
                && is_valid_user_range(p.static_mesh_ptr, 8)
                && is_valid_user_range(
                    p.instance_data_ptr,
                    p.instance_count as usize * CLIENT_98_15_LAYOUT.ism_instance_stride,
                )
        }) else {
            continue;
        };
        if diag.translated_origin.iter().all(|v| v.is_finite()) && diag.translated_origin.iter().any(|&v| v.abs() > 1.0)
        {
            for k in 0..3 {
                pod.transform.translation_xyz[k] += diag.translated_origin[k];
            }
            stats.translated = stats.translated.saturating_add(1);
        }
        stats.total_inst = stats.total_inst.saturating_add(pod.instance_count);
        stats.added = stats.added.saturating_add(1);
        out.push(pod);
    }
    (out, stats)
}

/// Weightmap mask selector for a clutter scatter rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClutterWeightMask {
    /// Match any layer classified as this semantic `LandscapeLayerKind`.
    Kind(LandscapeLayerKind),
    /// Match a specific layer by case-insensitive name (e.g., `"DrySand"`, `"Beach_Grass"`).
    LayerName(String),
    /// Match an explicit slot index inside `LandscapeWeightmapTile::layers`.
    LayerIndex(usize),
}

/// Minimum clutter visibility distance (cm): small beach pebbles, twigs, and
/// driftwood stay visible to at least 60 m regardless of a tiny/absent UE5
/// `EndCullDistance` (Stage 3H.2: live proof `clutter_drawn=0` with
/// `inst_dist=786` — a 255 m tile's instances were all beyond a ~15-42 m cull
/// radius from the spawn camera even though vanilla UE5 populates the beach
/// foreground and the shoreline across the cove).
pub const MIN_CLUTTER_END_CULL_CM: f32 = 6_000.0;

/// Configuration rule for scattering one clutter variety across a landscape tile.
#[derive(Clone, Debug, PartialEq)]
pub struct ClutterScatterRule {
    pub variety_id: u32,
    pub mesh_ptr: u64,
    pub clutter_kind: ClutterKind,
    pub weight_mask: ClutterWeightMask,
    /// UE5-compatible density: instances per `10 m x 10 m` (`100 m^2`) surface area.
    pub density_per_100m2: f32,
    /// Placement jitter inside each Halton/grid cell (`0.0 = regular grid`, `1.0 = full cell jitter`).
    pub placement_jitter: f32,
    /// Minimum and maximum weightmap mask values `[min_w, max_w]` required to spawn.
    pub allowed_weight_range: [f32; 2],
    /// Maximum surface slope in degrees (`0 = perfectly flat`, `90 = vertical cliff`).
    pub max_slope_deg: f32,
    /// Minimum elevation above `water_level_z` in cm (negative values allow shallow submerged pebbles).
    pub min_height_above_water_cm: f32,
    /// Maximum elevation above `water_level_z` in cm (`f32::INFINITY` = no upper elevation cap).
    pub max_height_above_water_cm: f32,
    pub start_cull_cm: f32,
    pub end_cull_cm: f32,
    pub scaling: GrassScalingMode,
    pub scale_x: [f32; 2],
    pub scale_y: [f32; 2],
    pub scale_z: [f32; 2],
    pub weight_attenuates_max_scale: bool,
    pub max_scale_weight_attenuation: f32,
    pub random_rotation: bool,
    pub align_to_surface: bool,
    pub surface_filter: GrassSurfaceFilter,
    /// Hard safety cap per tile for this rule (prevents runaway allocations on extreme density configs).
    pub max_instances_per_tile: usize,
}

impl ClutterScatterRule {
    /// Builds a `ClutterScatterRule` directly from a live UE5 `LandscapeGrassVarietyDesc`.
    pub fn from_grass_variety(variety: &LandscapeGrassVarietyDesc, weight_mask: ClutterWeightMask) -> Self {
        let max_slope_deg = match variety.clutter_kind {
            ClutterKind::Driftwood | ClutterKind::Shell => 24.0,
            ClutterKind::BeachPebble | ClutterKind::Twig => 34.0,
            ClutterKind::GrassTuft | ClutterKind::Fern => 42.0,
            ClutterKind::ShorelineRock | ClutterKind::Custom => 52.0,
        };
        let min_height_above_water_cm = match variety.clutter_kind {
            ClutterKind::BeachPebble | ClutterKind::ShorelineRock => -15.0,
            ClutterKind::Driftwood | ClutterKind::Twig | ClutterKind::Shell => 5.0,
            ClutterKind::GrassTuft | ClutterKind::Fern | ClutterKind::Custom => 35.0,
        };
        // Stage 3E.2: a degenerate `AllowedDensityRange` (e.g. the unset
        // `FFloatInterval` `[0, 0]` cooked into legacy ARK varieties) would gate
        // every sample to weight == 0 and scatter nothing. UE5 treats an unset
        // interval as ungated, so sanitize it to the full `[0, 1]` range.
        let allowed_weight_range = {
            let lo = variety.allowed_density_range[0].clamp(0.0, 1.0);
            let hi = variety.allowed_density_range[1].clamp(0.0, 1.0);
            if hi <= lo {
                [0.0, 1.0]
            } else {
                [lo, hi]
            }
        };
        // Stage 3H.2: floor every variety's end-cull at 60 m (tiny cooked
        // values like 1500 cm made the tile under the player's feet draw 0:
        // `tile_dist` passed only 1 of 83 tiles and all 786 of its in-range
        // instances failed `inst_dist`). Cap at 65 m like the host builder.
        let raw_end_cull = if variety.end_cull_distance > 100 {
            variety.end_cull_distance as f32
        } else {
            5_500.0
        };
        let end_cull = raw_end_cull.clamp(MIN_CLUTTER_END_CULL_CM, 6_500.0);
        let start_cull = if variety.start_cull_distance > 0 {
            (variety.start_cull_distance as f32).min(end_cull * 0.9)
        } else {
            end_cull * 0.75
        };
        Self {
            variety_id: variety.variety_index,
            mesh_ptr: variety.grass_mesh_ptr,
            clutter_kind: variety.clutter_kind,
            weight_mask,
            density_per_100m2: variety.grass_density.max(0.0),
            placement_jitter: variety.placement_jitter.clamp(0.0, 1.0),
            allowed_weight_range,
            max_slope_deg,
            min_height_above_water_cm,
            max_height_above_water_cm: f32::INFINITY,
            start_cull_cm: start_cull,
            end_cull_cm: end_cull,
            scaling: variety.scaling,
            scale_x: variety.scale_x,
            scale_y: variety.scale_y,
            scale_z: variety.scale_z,
            weight_attenuates_max_scale: variety.weight_attenuates_max_scale,
            max_scale_weight_attenuation: variety.max_scale_weight_attenuation,
            random_rotation: variety.random_rotation,
            align_to_surface: variety.align_to_surface,
            surface_filter: variety.surface_filter,
            max_instances_per_tile: 4_096,
        }
    }
}

/// Returns curated default beach & coastal ground-clutter rules matching The Island beaches:
/// beach pebbles on dry/wet sand, driftwood & twigs along the dry-sand strand line, shoreline
/// rocks near rock/wet-sand borders, and procedural grass tufts on grass weightmap masks.
pub fn default_beach_clutter_rules() -> Vec<ClutterScatterRule> {
    vec![
        // 0: Dry-sand beach pebbles
        ClutterScatterRule {
            variety_id: 0,
            mesh_ptr: 0,
            clutter_kind: ClutterKind::BeachPebble,
            weight_mask: ClutterWeightMask::Kind(LandscapeLayerKind::DrySand),
            density_per_100m2: 18.0,
            placement_jitter: 0.9,
            allowed_weight_range: [0.20, 1.0],
            max_slope_deg: 32.0,
            min_height_above_water_cm: -15.0,
            max_height_above_water_cm: 2_500.0,
            start_cull_cm: 2_800.0,
            end_cull_cm: 6_000.0,
            scaling: GrassScalingMode::Uniform,
            scale_x: [0.6, 1.5],
            scale_y: [0.6, 1.5],
            scale_z: [0.5, 1.2],
            weight_attenuates_max_scale: true,
            max_scale_weight_attenuation: 0.45,
            random_rotation: true,
            align_to_surface: true,
            surface_filter: GrassSurfaceFilter::UpFacing,
            max_instances_per_tile: 2_048,
        },
        // 1: Shoreline wet-sand pebbles & stones
        ClutterScatterRule {
            variety_id: 1,
            mesh_ptr: 0,
            clutter_kind: ClutterKind::ShorelineRock,
            weight_mask: ClutterWeightMask::Kind(LandscapeLayerKind::WetSand),
            density_per_100m2: 10.0,
            placement_jitter: 0.85,
            allowed_weight_range: [0.25, 1.0],
            max_slope_deg: 28.0,
            min_height_above_water_cm: -15.0,
            max_height_above_water_cm: 450.0,
            start_cull_cm: 3_200.0,
            end_cull_cm: 6_000.0,
            scaling: GrassScalingMode::Uniform,
            scale_x: [0.7, 1.8],
            scale_y: [0.7, 1.8],
            scale_z: [0.5, 1.3],
            weight_attenuates_max_scale: false,
            max_scale_weight_attenuation: 1.0,
            random_rotation: true,
            align_to_surface: true,
            surface_filter: GrassSurfaceFilter::UpFacing,
            max_instances_per_tile: 1_024,
        },
        // 2: Beach driftwood & twigs along dry sand
        ClutterScatterRule {
            variety_id: 2,
            mesh_ptr: 0,
            clutter_kind: ClutterKind::Driftwood,
            weight_mask: ClutterWeightMask::Kind(LandscapeLayerKind::DrySand),
            density_per_100m2: 3.5,
            placement_jitter: 0.95,
            allowed_weight_range: [0.35, 1.0],
            max_slope_deg: 22.0,
            min_height_above_water_cm: 25.0,
            max_height_above_water_cm: 1_200.0,
            start_cull_cm: 4_000.0,
            end_cull_cm: 6_000.0,
            scaling: GrassScalingMode::Free,
            scale_x: [0.75, 1.6],
            scale_y: [0.75, 1.4],
            scale_z: [0.7, 1.2],
            weight_attenuates_max_scale: false,
            max_scale_weight_attenuation: 1.0,
            random_rotation: true,
            align_to_surface: true,
            surface_filter: GrassSurfaceFilter::UpFacing,
            max_instances_per_tile: 512,
        },
        // 3: Twigs on dry sand & dirt transitions
        ClutterScatterRule {
            variety_id: 3,
            mesh_ptr: 0,
            clutter_kind: ClutterKind::Twig,
            weight_mask: ClutterWeightMask::Kind(LandscapeLayerKind::Dirt),
            density_per_100m2: 12.0,
            placement_jitter: 0.9,
            allowed_weight_range: [0.20, 1.0],
            max_slope_deg: 35.0,
            min_height_above_water_cm: 25.0,
            max_height_above_water_cm: f32::INFINITY,
            start_cull_cm: 2_500.0,
            end_cull_cm: 6_000.0,
            scaling: GrassScalingMode::Uniform,
            scale_x: [0.7, 1.4],
            scale_y: [0.7, 1.4],
            scale_z: [0.7, 1.3],
            weight_attenuates_max_scale: false,
            max_scale_weight_attenuation: 1.0,
            random_rotation: true,
            align_to_surface: true,
            surface_filter: GrassSurfaceFilter::UpFacing,
            max_instances_per_tile: 1_536,
        },
        // 4: Procedural grass tufts strictly on grass weightmap mask
        ClutterScatterRule {
            variety_id: 4,
            mesh_ptr: 0,
            clutter_kind: ClutterKind::GrassTuft,
            weight_mask: ClutterWeightMask::Kind(LandscapeLayerKind::Grass),
            density_per_100m2: 45.0,
            placement_jitter: 0.9,
            allowed_weight_range: [0.18, 1.0],
            max_slope_deg: 42.0,
            min_height_above_water_cm: 40.0,
            max_height_above_water_cm: f32::INFINITY,
            start_cull_cm: 4_500.0,
            end_cull_cm: 7_500.0,
            scaling: GrassScalingMode::LockXY,
            scale_x: [0.7, 1.35],
            scale_y: [0.7, 1.35],
            scale_z: [0.65, 1.45],
            weight_attenuates_max_scale: true,
            max_scale_weight_attenuation: 0.5,
            random_rotation: true,
            align_to_surface: true,
            surface_filter: GrassSurfaceFilter::UpFacing,
            max_instances_per_tile: 4_096,
        },
    ]
}

/// One placed clutter instance with exact world coordinates, terrain-aligned orientation,
/// scale, and GPU-ready 3x4 affine matrix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClutterInstance {
    pub variety_id: u32,
    pub mesh_ptr: u64,
    pub clutter_kind: ClutterKind,
    /// LWC double-precision world position (cm) seated directly on the heightfield surface.
    pub world_position: [f64; 3],
    /// Unit quaternion `[x, y, z, w]` (surface-aligned + optional random yaw).
    pub rotation_xyzw: [f32; 4],
    /// Non-uniform or uniform scale `[sx, sy, sz]`.
    pub scale_xyz: [f32; 3],
    /// Interpolated world-space terrain unit normal at `world_position`.
    pub surface_normal: [f32; 3],
    /// Weightmap layer weight `[0.0, 1.0]` at this placement point.
    pub layer_weight: f32,
    pub start_cull_cm: f32,
    pub end_cull_cm: f32,
    /// Row-major 3x4 local-to-tile-origin affine transform ready for GPU `LiveInstance`.
    pub tile_relative_rows: [[f32; 4]; 3],
}

/// Deterministic batch of ground-clutter instances scattered across one landscape tile.
#[derive(Clone, Debug)]
pub struct LandscapeClutterBatch {
    pub component_ptr: u64,
    pub section_base_x: i32,
    pub section_base_y: i32,
    pub tile_origin: [f64; 3],
    pub water_level_z: f64,
    pub instances: Vec<ClutterInstance>,
}

/// Deterministically scatters beach pebbles, driftwood, twigs, shoreline rocks, and grass tufts
/// across a landscape tile using the real heightfield surface (`mesh`) and real weightmap masks
/// (`weightmap`).
///
/// Uses a deterministic Halton(2, 3) / SplitMix64 jittered grid keyed by
/// `(seed, section_base_x, section_base_y, variety_id, cell_x, cell_y)` so placements are
/// 100% frame-stable, respect `GrassDensity`, `AllowedDensityRange`, slope threshold,
/// `water_level_z` cutoff, `StartCullDistance`/`EndCullDistance`, `AlignToSurface`, and exact
/// bilinearly interpolated heightfield positions and normals.
pub fn generate_landscape_clutter(
    tile: &LandscapeTilePod,
    mesh: &LandscapeMeshData,
    weightmap: &LandscapeWeightmapTile,
    rules: &[ClutterScatterRule],
    water_level_z: f64,
    seed: u64,
) -> Option<LandscapeClutterBatch> {
    let (nx, ny) = infer_mesh_grid_dims(mesh)?;
    let is_chaos = tile._pad0 == 1;

    // Measure tile world footprint along X and Y from the real heightfield corner vertices.
    let p00 = transform_landscape_local_point(tile, mesh.positions[0], is_chaos);
    let p10 = transform_landscape_local_point(tile, mesh.positions[nx - 1], is_chaos);
    let p01 = transform_landscape_local_point(tile, mesh.positions[(ny - 1) * nx], is_chaos);
    let span_x_cm = dist_xy(p00, p10);
    let span_y_cm = dist_xy(p00, p01);
    if !span_x_cm.is_finite() || !span_y_cm.is_finite() || span_x_cm < 1.0 || span_y_cm < 1.0 {
        return None;
    }

    let tile_origin = tile.transform.translation_xyz;
    let mut instances = Vec::new();

    for rule in rules {
        // Stage 3E.2: UE5 `EGrassSurfaceFilter::None` (0) means "no surface
        // filtering" (same acceptance as `All`), NOT "reject everything".
        // Legacy ARK beach varieties cook `None`; skipping them here zeroed
        // every rule on coastal tiles (`zero_inst=26`, Stage 3C.5 proof).
        if !rule.density_per_100m2.is_finite() || rule.density_per_100m2 <= 0.0 || rule.max_instances_per_tile == 0 {
            continue;
        }
        // UE5 density is instances per 100 m^2 = 1000 cm x 1000 cm.
        // Cap per-rule grid dims to 128x128 (16,384 cells) so multi-variety tiles scatter in <1 ms instead of 60+ s.
        let cell_cm = (1_000.0 / f64::from(rule.density_per_100m2).sqrt()).clamp(25.0, 5_000.0);
        let cells_x = ((span_x_cm / cell_cm).ceil() as usize).clamp(1, 128);
        let cells_y = ((span_y_cm / cell_cm).ceil() as usize).clamp(1, 128);
        let min_cos_slope = rule.max_slope_deg.clamp(0.0, 90.0).to_radians().cos();
        let jitter = rule.placement_jitter.clamp(0.0, 1.0) as f64;
        let min_w = rule.allowed_weight_range[0].clamp(0.0, 1.0);
        let max_w = rule.allowed_weight_range[1].clamp(min_w, 1.0);

        let mut spawned_for_rule = 0usize;
        let rule_seed = splitmix64(
            seed ^ (u64::from(rule.variety_id).wrapping_mul(0x9E37_79B9_7F4A_7C15))
                ^ ((tile.section_base_x as i64 as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9))
                ^ ((tile.section_base_y as i64 as u64).wrapping_mul(0x94D0_49BB_1331_11EB)),
        );

        'outer: for cy in 0..cells_y {
            for cx in 0..cells_x {
                if spawned_for_rule >= rule.max_instances_per_tile {
                    break 'outer;
                }
                let cell_idx = (cy * cells_x + cx) as u64;
                let h0 = splitmix64(rule_seed ^ cell_idx.wrapping_mul(0xD1B5_4A32_D192_ED03));
                let h1 = splitmix64(h0 ^ 0x517C_C1B7_2722_0A95);
                let h2 = splitmix64(h1 ^ 0x2545_F491_4F6C_DD1D);

                // Low-discrepancy Halton(2, 3) base offset blended with SplitMix64 Cranley-Patterson shift.
                let halton_x = halton_base2(cell_idx + 1);
                let halton_y = halton_base3(cell_idx + 1);
                let shift_x = u64_to_unit_f64(h0);
                let shift_y = u64_to_unit_f64(h1);
                let jx = ((halton_x + shift_x).fract() - 0.5) * jitter;
                let jy = ((halton_y + shift_y).fract() - 0.5) * jitter;

                let u = ((cx as f64 + 0.5 + jx) * cell_cm / span_x_cm) as f32;
                let v = ((cy as f64 + 0.5 + jy) * cell_cm / span_y_cm) as f32;
                if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
                    continue;
                }

                // 1. Evaluate real weightmap mask at (u, v).
                let weight = match &rule.weight_mask {
                    ClutterWeightMask::Kind(kind) => weightmap.sample_kind_weight(u, v, *kind),
                    ClutterWeightMask::LayerName(name) => weightmap.sample_layer_weight_by_name(u, v, name),
                    ClutterWeightMask::LayerIndex(idx) => {
                        let ws = weightmap.sample_weights_bilinear(u, v);
                        ws.get(*idx).copied().unwrap_or(0.0)
                    }
                };
                if weight < min_w || weight > max_w {
                    continue;
                }
                // Deterministic density thinning proportional to weight for natural feathering.
                let accept_roll = u64_to_unit_f32(h2);
                if accept_roll > weight {
                    continue;
                }

                // 2. Interpolate exact local heightfield position + normal, then map to world space.
                let (local_pos, local_normal) = sample_heightfield_mesh(mesh, nx, ny, u, v);
                let world_position = transform_landscape_local_point(tile, local_pos, is_chaos);
                let surface_normal = transform_landscape_normal(tile, local_normal);

                // 3. Water-level elevation cutoff.
                let above_water = (world_position[2] - water_level_z) as f32;
                if above_water < rule.min_height_above_water_cm || above_water > rule.max_height_above_water_cm {
                    continue;
                }

                // 4. Surface orientation filter + slope threshold.
                // Stage 3E.2: `None` (UE5 "no filtering") accepts any orientation,
                // exactly like `All` below; the per-kind slope gate still applies.
                match rule.surface_filter {
                    GrassSurfaceFilter::None | GrassSurfaceFilter::All => {
                        if surface_normal[2].abs() < min_cos_slope {
                            continue;
                        }
                    }
                    GrassSurfaceFilter::UpFacing => {
                        if surface_normal[2] < min_cos_slope {
                            continue;
                        }
                    }
                    GrassSurfaceFilter::DownFacing => {
                        if -surface_normal[2] < min_cos_slope {
                            continue;
                        }
                    }
                }

                // 5. Deterministic scale (respecting EGrassScaling and weight attenuation).
                let h3 = splitmix64(h2 ^ 0x94D0_49BB_1331_11EB);
                let h4 = splitmix64(h3 ^ 0xBF58_476D_1CE4_E5B9);
                let r_yaw = u64_to_unit_f32(h3);
                let r_sx = u64_to_unit_f32(h4);
                let r_sy = u64_to_unit_f32(h4.rotate_left(21));
                let r_sz = u64_to_unit_f32(h4.rotate_left(42));

                let scale_factor = if rule.weight_attenuates_max_scale {
                    let att = rule.max_scale_weight_attenuation.clamp(0.0, 1.0);
                    (1.0 - att) + att * weight
                } else {
                    1.0
                };
                let lerp_scale = |range: [f32; 2], t: f32| -> f32 {
                    let hi = range[0] + (range[1] - range[0]) * scale_factor;
                    (range[0] + (hi - range[0]) * t).max(0.05)
                };
                let scale_xyz = match rule.scaling {
                    GrassScalingMode::Uniform => {
                        let s = lerp_scale(rule.scale_x, r_sx);
                        [s, s, s]
                    }
                    GrassScalingMode::LockXY => {
                        let sxy = lerp_scale(rule.scale_x, r_sx);
                        let sz = lerp_scale(rule.scale_z, r_sz);
                        [sxy, sxy, sz]
                    }
                    GrassScalingMode::Free => [
                        lerp_scale(rule.scale_x, r_sx),
                        lerp_scale(rule.scale_y, r_sy),
                        lerp_scale(rule.scale_z, r_sz),
                    ],
                };

                // 6. Orthonormal basis aligned to terrain normal + optional random yaw.
                let yaw = if rule.random_rotation {
                    r_yaw * std::f32::consts::TAU
                } else {
                    0.0
                };
                let up = if rule.align_to_surface {
                    surface_normal
                } else {
                    [0.0, 0.0, 1.0]
                };
                let (rot_basis, rotation_xyzw) = build_aligned_yaw_frame(up, yaw);

                let rx = (world_position[0] - tile_origin[0]) as f32;
                let ry = (world_position[1] - tile_origin[1]) as f32;
                let rz = (world_position[2] - tile_origin[2]) as f32;
                let tile_relative_rows = [
                    [
                        rot_basis[0][0] * scale_xyz[0],
                        rot_basis[1][0] * scale_xyz[1],
                        rot_basis[2][0] * scale_xyz[2],
                        rx,
                    ],
                    [
                        rot_basis[0][1] * scale_xyz[0],
                        rot_basis[1][1] * scale_xyz[1],
                        rot_basis[2][1] * scale_xyz[2],
                        ry,
                    ],
                    [
                        rot_basis[0][2] * scale_xyz[0],
                        rot_basis[1][2] * scale_xyz[1],
                        rot_basis[2][2] * scale_xyz[2],
                        rz,
                    ],
                ];

                instances.push(ClutterInstance {
                    variety_id: rule.variety_id,
                    mesh_ptr: rule.mesh_ptr,
                    clutter_kind: rule.clutter_kind,
                    world_position,
                    rotation_xyzw,
                    scale_xyz,
                    surface_normal,
                    layer_weight: weight,
                    start_cull_cm: rule.start_cull_cm.min(rule.end_cull_cm.max(MIN_CLUTTER_END_CULL_CM)),
                    // Stage 3H.2: instance-level 60 m floor (see
                    // `MIN_CLUTTER_END_CULL_CM`) so no rule source can stamp
                    // a sub-60 m cull radius onto beach foreground clutter.
                    end_cull_cm: rule.end_cull_cm.max(MIN_CLUTTER_END_CULL_CM),
                    tile_relative_rows,
                });
                spawned_for_rule += 1;
            }
        }
    }

    Some(LandscapeClutterBatch {
        component_ptr: tile.component_ptr,
        section_base_x: tile.section_base_x,
        section_base_y: tile.section_base_y,
        tile_origin,
        water_level_z,
        instances,
    })
}

#[inline]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline]
fn u64_to_unit_f64(v: u64) -> f64 {
    ((v >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

#[inline]
fn u64_to_unit_f32(v: u64) -> f32 {
    ((v >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
}

#[inline]
fn halton_base2(index: u64) -> f64 {
    let rev = index.reverse_bits();
    (rev >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
}

#[inline]
fn halton_base3(mut index: u64) -> f64 {
    let mut f = 1.0f64;
    let mut r = 0.0f64;
    while index > 0 {
        f /= 3.0;
        r += f * (index % 3) as f64;
        index /= 3;
    }
    r
}
